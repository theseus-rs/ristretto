use super::holder::{dispatch_holder_method, is_holder_class};
use super::lambda_form::get_object_class_name;
use crate::bounds;
use crate::java::lang::class::get_class_name;
use crate::java::lang::invoke::methodhandlenatives::{MemberNameFlags, member_field_offset};
use ristretto_classfile::{CONSTRUCTOR_NAME, JavaStr, ReferenceKind};
use ristretto_classloader::{Class, Object, ResolvedMethod, Value};
use ristretto_macros::async_method;
use ristretto_types::Error::InternalError;
use ristretto_types::JavaError::NullPointerException;
use ristretto_types::{Result, Thread, VM, method_resolution};
use std::sync::Arc;
use tracing::debug;

/// Finds a method in the class hierarchy, starting with the target class and falling back
/// to the receiver's class hierarchy if not found.
///
/// This is needed for lambda methods where MemberName.clazz may be Object but the actual
/// lambda method is defined in an interface (like Function.andThen).
async fn find_method_in_hierarchy<T: Thread + 'static>(
    thread: &Arc<T>,
    target_class: &Arc<Class>,
    receiver: &Value,
    method_name: &str,
    method_descriptor: &str,
) -> Result<ResolvedMethod> {
    let receiver_class = method_resolution::receiver_class(thread.as_ref(), receiver).await?;
    let target = target_class
        .resolve_method(method_name, method_descriptor)
        .or_else(|error| {
            // Synthetic lambda MemberNames may initially refer to Object.
            if method_name.starts_with("lambda$") && target_class.name() == "java/lang/Object" {
                receiver_class.resolve_method(method_name, method_descriptor)
            } else {
                Err(error)
            }
        })?;
    Ok(receiver_class.select_concrete_method(&target)?)
}

/// Searches for a method in a class's hierarchy, including interfaces.
fn search_class_hierarchy_for_method(
    class: &Arc<Class>,
    method_name: &str,
    method_descriptor: &str,
) -> Result<Option<ResolvedMethod>> {
    // Check the class itself
    if let Ok(method) = class.try_get_method(method_name, method_descriptor) {
        return Ok(Some(ResolvedMethod {
            declaring_class: class.clone(),
            method,
        }));
    }

    // Check interfaces
    if let Ok(interfaces) = class.interfaces() {
        for interface in interfaces {
            if let Ok(method) = interface.try_get_method(method_name, method_descriptor) {
                return Ok(Some(ResolvedMethod {
                    declaring_class: interface.clone(),
                    method,
                }));
            }
            // Recursively check super-interfaces
            if let Some(result) =
                search_class_hierarchy_for_method(&interface, method_name, method_descriptor)?
            {
                return Ok(Some(result));
            }
        }
    }

    // Check parent class
    if let Ok(Some(parent)) = class.parent()
        && let Some(result) =
            search_class_hierarchy_for_method(&parent, method_name, method_descriptor)?
    {
        return Ok(Some(result));
    }

    Ok(None)
}

/// Finds a static lambda method by searching the class hierarchy of the first argument.
///
/// This is used when a static lambda method (like those in interface default methods)
/// cannot be found on the specified target class.
fn find_static_lambda_method<T: Thread + 'static>(
    _thread: &Arc<T>,
    arguments: &[Value],
    method_name: &str,
    method_descriptor: &str,
) -> Option<ResolvedMethod> {
    // For static lambda methods, the first argument is often the captured 'this'
    // which is the interface instance. Search its class hierarchy.
    for arg in arguments {
        if let Ok(arg_obj) = arg.as_object_ref() {
            let arg_class = arg_obj.class().clone();
            if let Ok(Some(result)) =
                search_class_hierarchy_for_method(&arg_class, method_name, method_descriptor)
            {
                return Some(result);
            }
        }
    }
    None
}

/// `MethodType` is immutable, and the JDK caches its descriptor after the first request.
/// Reuse that value for every kind of method-handle target, retaining Java's implementation
/// for an empty cache or a JDK without the cache field. No class-loader or receiver is cached.
pub(super) async fn method_type_descriptor<T: Thread + 'static>(
    thread: &Arc<T>,
    method_type: &Value,
) -> Result<String> {
    let cached = method_type.as_object_ref()?.value("methodDescriptor").ok();
    if let Some(descriptor) = cached.filter(|value| !value.is_null()) {
        return Ok(descriptor.as_string()?);
    }
    thread
        .invoke(
            "java.lang.invoke.MethodType",
            "toMethodDescriptorString()Ljava/lang/String;",
            std::slice::from_ref(method_type),
        )
        .await?
        .ok_or_else(|| InternalError("Invalid MethodType".to_string()))?
        .as_string()
        .map_err(Into::into)
}

/// Helper: Actually invokes the target referenced by a `MethodHandle`.
#[expect(clippy::too_many_lines)]
#[async_method]
pub async fn call_method_handle_target<T: Thread + 'static>(
    thread: Arc<T>,
    member: &Value,
    mut arguments: Vec<Value>,
) -> Result<Value> {
    let (member_class, member_type, member_name, member_descriptor, flags) = {
        let member = member.as_object_ref()?;
        let class = member.value("clazz")?;
        let member_type = member.value("type");
        let member_name = member.value("name")?.as_string()?;
        let member_descriptor = member.value("descriptor");
        let flags = member.value("flags")?.as_i32()?;
        (class, member_type, member_name, member_descriptor, flags)
    };
    let target_class_name = {
        let target_class_object = member_class.as_object_ref()?;
        get_class_name(&target_class_object)?
    };

    // Handle Holder classes and LambdaForm classes specially; these are synthetic entry points
    // that may have dynamically generated methods not present in the pre-compiled class files.
    // We use the LambdaForm interpreter to dispatch these methods.
    if is_holder_class(&target_class_name) {
        debug!(
            "call_method_handle_target: dispatching to holder method {target_class_name}::{member_name}"
        );
        return dispatch_holder_method(thread, &member_name, arguments).await;
    }

    debug!("call_method_handle_target: NOT a holder class: {target_class_name}");

    let target_class = match crate::java::lang::class::get_class(&*thread, &member_class).await {
        Ok(c) => c,
        Err(e) => {
            debug!(
                "call_method_handle_target: Failed to load class '{}': {:?}",
                target_class_name, e
            );
            return Err(e);
        }
    };

    debug!(
        "call_method_handle_target: target_class={}, member_name={}, args={}",
        target_class_name,
        member_name,
        arguments.len()
    );

    // Get flags to determine the kind of member and operation
    let reference_kind_value = (flags
        & (MemberNameFlags::REFERENCE_KIND_MASK.bits()
            << MemberNameFlags::REFERENCE_KIND_SHIFT.bits()))
        >> MemberNameFlags::REFERENCE_KIND_SHIFT.bits();
    let reference_kind_value = u8::try_from(reference_kind_value)?;
    let reference_kind = ReferenceKind::try_from(reference_kind_value)?;

    if matches!(
        reference_kind,
        ReferenceKind::GetField
            | ReferenceKind::PutField
            | ReferenceKind::GetStatic
            | ReferenceKind::PutStatic
    ) {
        let slot = usize::try_from(member_field_offset(&*thread, member).await?)?;
        return match reference_kind {
            ReferenceKind::GetStatic => Ok(target_class.static_value(slot)?),
            ReferenceKind::PutStatic => {
                target_class.set_static_value(
                    slot,
                    bounds::index(&arguments, 0, "static field value")?.clone(),
                )?;
                Ok(Value::Object(None))
            }
            _ => {
                let receiver = bounds::index(&arguments, 0, "field receiver")?;
                if receiver.is_null() {
                    return Err(NullPointerException(Some(format!(
                        "Null receiver for {target_class_name}.{member_name}"
                    )))
                    .into());
                }
                if reference_kind == ReferenceKind::GetField {
                    Ok(receiver.as_object_ref()?.value(slot)?)
                } else {
                    receiver
                        .as_object_mut()?
                        .set_value(slot, bounds::index(&arguments, 1, "field value")?.clone())?;
                    Ok(Value::Object(None))
                }
            }
        };
    }

    let member_descriptor = if let Ok(type_val) = &member_type {
        let type_class = get_object_class_name(type_val);

        if let Some(class_name) = type_class {
            if class_name == "java/lang/invoke/MethodType" {
                method_type_descriptor(&thread, type_val).await?
            } else {
                // Unknown type; try to use descriptor field
                if let Ok(descriptor) = member_descriptor.and_then(|value| value.as_string()) {
                    descriptor
                } else {
                    return Err(InternalError(
                        ["MemberName has unknown type class: ", &class_name].concat(),
                    ));
                }
            }
        } else if let Ok(descriptor) = member_descriptor.and_then(|value| value.as_string()) {
            descriptor
        } else {
            return Err(InternalError(
                "MemberName missing type/descriptor".to_string(),
            ));
        }
    } else if let Ok(descriptor) = member_descriptor.and_then(|value| value.as_string()) {
        descriptor
    } else {
        return Err(InternalError(
            "MemberName missing type/descriptor".to_string(),
        ));
    };

    debug!(
        "call_method_handle_target: class={}, name={}, descriptor={}, kind={:?}, args={}",
        target_class_name,
        member_name,
        member_descriptor,
        reference_kind,
        arguments.len()
    );

    match reference_kind {
        ReferenceKind::InvokeVirtual | ReferenceKind::InvokeInterface => {
            if arguments.is_empty() {
                return Err(InternalError(
                    [
                        "InvokeVirtual/Interface requires receiver: ",
                        &target_class_name,
                        ".",
                        &member_name,
                        &member_descriptor,
                    ]
                    .concat(),
                ));
            }
            let receiver = arguments.remove(0);

            // Check for null receiver; this is a NullPointerException
            if receiver.is_null() {
                return Err(NullPointerException(Some(
                    [
                        "Cannot invoke virtual method ",
                        &target_class_name,
                        ".",
                        &member_name,
                        &member_descriptor,
                        " on null",
                    ]
                    .concat(),
                ))
                .into());
            }

            // Try to find method on target class first, then on receiver's class if not found
            // This handles lambda methods where MemberName.clazz may be Object but the
            // lambda method is defined on the actual interface/class
            let target = find_method_in_hierarchy(
                &thread,
                &target_class,
                &receiver,
                &member_name,
                &member_descriptor,
            )
            .await?;

            let mut call_arguments = vec![receiver];
            call_arguments.extend(arguments);
            let result = thread
                .execute(&target.declaring_class, &target.method, &call_arguments)
                .await?;
            // For void methods, return null; otherwise return the result
            Ok(result.unwrap_or(Value::Object(None)))
        }
        ReferenceKind::InvokeStatic => {
            // For static methods (including static lambda methods), try the target class first
            // If not found and it's a lambda method, try to find it in arguments' class hierarchy
            let target = match target_class.resolve_method(&member_name, &member_descriptor) {
                Ok(target) => target,
                Err(_) if member_name.starts_with("lambda$") => {
                    // For lambda methods, try to find in argument's class hierarchy
                    find_static_lambda_method(&thread, &arguments, &member_name, &member_descriptor)
                        .ok_or_else(|| {
                            InternalError(
                                [
                                    "Static lambda method not found: ",
                                    &target_class_name,
                                    ".",
                                    &member_name,
                                    &member_descriptor,
                                ]
                                .concat(),
                            )
                        })?
                }
                Err(e) => return Err(e.into()),
            };
            let result = thread
                .execute(&target.declaring_class, &target.method, &arguments)
                .await?;
            Ok(result.unwrap_or(Value::Object(None)))
        }
        ReferenceKind::InvokeSpecial | ReferenceKind::NewInvokeSpecial => {
            invoke_special(
                thread,
                target_class,
                member_name,
                member_descriptor,
                arguments,
                matches!(reference_kind, ReferenceKind::NewInvokeSpecial),
            )
            .await
        }
        _ => Err(InternalError(format!(
            "Unexpected method reference kind {reference_kind}"
        ))),
    }
}

/// Helper: Invokes a special method (constructor, private method, or super call).
///
/// # Errors
///
/// Returns an error if the method cannot be found or executed.
async fn invoke_special<T: Thread + 'static>(
    thread: Arc<T>,
    target_class: Arc<Class>,
    method_name: String,
    method_descriptor: String,
    mut arguments: Vec<Value>,
    is_constructor: bool,
) -> Result<Value> {
    // For constructor invocations (<init> methods):
    // - NewInvokeSpecial (is_constructor=true): Always allocate + invoke
    // - InvokeSpecial with <init>: If arguments is empty, treat as NewInvokeSpecial
    //   This handles the case where MethodHandle machinery uses InvokeSpecial for constructors
    let is_constructor_invocation =
        is_constructor || (method_name == CONSTRUCTOR_NAME && arguments.is_empty());

    if is_constructor_invocation {
        // Allocate object and invoke constructor
        let after_open = method_descriptor
            .split_once('(')
            .map_or(method_descriptor.as_str(), |(_, rest)| rest);
        let descriptor = after_open
            .rsplit_once(')')
            .map_or(after_open, |(params, _)| params);

        if let Some(allocation_class_name) = object_return_class_name(&method_descriptor)
            && allocation_class_name != target_class.name()
        {
            let allocation_class = thread
                .load_referenced_class(
                    &target_class,
                    &JavaStr::cow_from_str(&allocation_class_name),
                )
                .await?;
            let allocation_class = thread.resolve_class(&allocation_class, true).await?;
            if is_same_or_subclass_of(&allocation_class, &target_class)? {
                let instance = Value::try_from_object_async(
                    thread.vm()?.garbage_collector(),
                    Object::new_in_async(thread.vm()?.garbage_collector(), allocation_class)
                        .await?,
                )
                .await?;
                let constructor_descriptor = ["(", descriptor, ")V"].concat();
                let method = target_class.try_get_method(&method_name, &constructor_descriptor)?;
                let mut call_arguments = vec![instance.clone()];
                call_arguments.extend(arguments);
                thread
                    .execute(&target_class, &method, &call_arguments)
                    .await?;
                return Ok(instance);
            }
        }

        let instance = thread
            .object(target_class.name(), descriptor, arguments.as_slice())
            .await?;
        Ok(instance)
    } else if method_name == CONSTRUCTOR_NAME {
        // InvokeSpecial with <init> and a receiver; complete initialization of existing object
        let receiver = arguments.remove(0);
        let method = target_class.try_get_method(method_name, method_descriptor)?;
        let mut call_arguments = vec![receiver.clone()];
        call_arguments.extend(arguments);
        thread
            .execute(&target_class, &method, &call_arguments)
            .await?;
        Ok(receiver)
    } else {
        // Regular special invocation (private methods, super calls)
        if arguments.is_empty() {
            let class_name = target_class.name();
            return Err(InternalError(
                [
                    "InvokeSpecial requires receiver: ",
                    class_name,
                    ".",
                    &method_name,
                    &method_descriptor,
                ]
                .concat(),
            ));
        }
        let receiver = arguments.remove(0);
        if receiver.is_null() {
            return Err(NullPointerException(None).into());
        }
        let target = target_class.resolve_method(&method_name, &method_descriptor)?;
        let target = target_class.select_special_method(&target_class, &target)?;
        let mut call_arguments = vec![receiver];
        call_arguments.extend(arguments);
        let result = thread
            .execute(&target.declaring_class, &target.method, &call_arguments)
            .await?;
        Ok(result.unwrap_or(Value::Object(None)))
    }
}

pub(super) fn object_return_class_name(method_descriptor: &str) -> Option<String> {
    let return_descriptor = method_descriptor.rsplit_once(')')?.1;
    let return_descriptor = return_descriptor.strip_prefix('L')?;
    let class_name = return_descriptor.strip_suffix(';')?;
    Some(class_name.to_string())
}

pub(super) fn is_same_or_subclass_of(class: &Arc<Class>, target_class: &Class) -> Result<bool> {
    if std::ptr::eq(class.as_ref(), target_class) {
        return Ok(true);
    }
    let mut parent = class.parent()?;
    while let Some(parent_class) = parent {
        if std::ptr::eq(parent_class.as_ref(), target_class) {
            return Ok(true);
        }
        parent = parent_class.parent()?;
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_types::JavaObject;

    #[test]
    fn test_object_return_class_name_variants() {
        assert_eq!(
            object_return_class_name("(I)Ljava/lang/String;").as_deref(),
            Some("java/lang/String")
        );
        assert_eq!(object_return_class_name("()V"), None);
        assert_eq!(object_return_class_name("no_paren"), None);
    }

    #[tokio::test]
    async fn test_hierarchy_lookup_and_subclass_helpers() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let obj_cls = thread.class("java/lang/Object").await?;
        let str_cls = thread.class("java/lang/String").await?;
        let ois_cls = thread.class("java/io/ObjectInputStream").await?;
        let str_val = "abc".to_object(&thread).await?;

        assert!(is_same_or_subclass_of(&str_cls, &str_cls)?);
        assert!(is_same_or_subclass_of(&str_cls, &obj_cls)?);
        assert!(!is_same_or_subclass_of(&obj_cls, &str_cls)?);

        // Class itself, parent class, super-interface (`ObjectInputStream` -> `ObjectInput` -> `DataInput.readInt`), and missing.
        assert!(search_class_hierarchy_for_method(&str_cls, "length", "()I")?.is_some());
        assert!(search_class_hierarchy_for_method(&str_cls, "hashCode", "()I")?.is_some());
        assert!(search_class_hierarchy_for_method(&ois_cls, "readInt", "()I")?.is_some());
        assert!(search_class_hierarchy_for_method(&str_cls, "noSuchMethod", "()V")?.is_none());

        // `find_static_lambda_method` hit and miss.
        assert!(
            find_static_lambda_method(&thread, std::slice::from_ref(&str_val), "length", "()I")
                .is_some()
        );
        assert!(
            find_static_lambda_method(&thread, &[Value::Int(1), str_val.clone()], "missing", "()V")
                .is_none()
        );

        // `find_method_in_hierarchy` fallback for `lambda$` vs non-lambda error.
        assert!(
            find_method_in_hierarchy(&thread, &obj_cls, &str_val, "lambda$missing", "()V")
                .await
                .is_err()
        );
        assert!(
            find_method_in_hierarchy(&thread, &obj_cls, &str_val, "notFound", "()V")
                .await
                .is_err()
        );
        Ok(())
    }
}
