use super::holder::{dispatch_holder_method, is_holder_class};
use super::lambda_form::get_object_class_name;
use crate::bounds;
use crate::java::lang::class::get_class_name;
use crate::java::lang::invoke::methodhandlenatives::{MemberNameFlags, member_field_offset};
use ristretto_classfile::{CONSTRUCTOR_NAME, JAVA_8, JavaStr, ReferenceKind};
use ristretto_classloader::{Class, Object, ResolvedMethod, Value};
use ristretto_macros::async_method;
use ristretto_types::Error::{ContinuationPreempt, ContinuationYield, Exit, InternalError};
use ristretto_types::JavaError::{ClassCastException, NullPointerException};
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

/// Fast synchronous extraction of a `MethodType`'s JVM method descriptor string directly from
/// its cached `methodDescriptor` field or its `ptypes`/`rtype` mirrors (zero Java frames).
fn method_type_descriptor_sync(method_type: &Value) -> Option<String> {
    let mt = method_type.as_object_ref().ok()?;
    if let Ok(cached) = mt.value("methodDescriptor")
        && !cached.is_null()
        && let Ok(descriptor) = cached.as_string()
    {
        return Some(descriptor);
    }
    let rtype = mt.value("rtype").ok()?;
    if rtype.is_null() {
        return None;
    }
    let return_name = get_class_name(&*rtype.as_object_ref().ok()?).ok()?;
    let ptypes = mt.value("ptypes").ok()?;
    let mut descriptor = String::with_capacity(32);
    descriptor.push('(');
    if !ptypes.is_null() {
        let ptypes_ref = ptypes.as_reference().ok()?;
        let (_, elements) = ptypes_ref.as_class_vec_ref().ok()?;
        for element in elements {
            let param_name = get_class_name(&*element.as_object_ref().ok()?).ok()?;
            descriptor.push_str(&Class::convert_to_descriptor(&param_name));
        }
    }
    descriptor.push(')');
    descriptor.push_str(&Class::convert_to_descriptor(&return_name));
    Some(descriptor)
}

/// `MethodType` is immutable, and the JDK caches its descriptor after the first request.
/// Reuse that value for every kind of method-handle target, falling back to reading `ptypes`/`rtype`
/// directly and finally Java's implementation for unusual layouts.
pub(super) async fn method_type_descriptor<T: Thread + 'static>(
    thread: &Arc<T>,
    method_type: &Value,
) -> Result<String> {
    if let Some(descriptor) = method_type_descriptor_sync(method_type) {
        return Ok(descriptor);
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

/// Resolves a `MemberName`'s descriptor string from its `type` (`MethodType`, `String`, or
/// `OpenJDK`'s lazy `Object[]`/`Class[]` representation) or fallback `descriptor` field.
pub(super) async fn resolve_member_name_descriptor<T: Thread + 'static>(
    thread: &Arc<T>,
    member_type: Option<&Value>,
    member_descriptor: Option<&Value>,
) -> Result<String> {
    if let Some(type_val) = member_type {
        if let Some(class_name) = get_object_class_name(type_val) {
            if class_name == "java/lang/invoke/MethodType" {
                return method_type_descriptor(thread, type_val).await;
            }
            if class_name == "java/lang/String" {
                return Ok(type_val.as_string()?);
            }
            if let Some(desc_val) = member_descriptor
                && let Ok(descriptor) = desc_val.as_string()
            {
                return Ok(descriptor);
            }
            return Err(InternalError(
                ["MemberName has unknown type class: ", &class_name].concat(),
            ));
        }
        if let Ok(arr_ref) = type_val.as_reference()
            && let Ok((_, elements)) = arr_ref.as_class_vec_ref()
            && let Some(first) = elements.first()
        {
            let rname = get_class_name(&*first.as_object_ref()?)?;
            let mut desc = String::with_capacity(32);
            desc.push('(');
            if elements.len() == 2
                && let Some(second) = elements.get(1)
                && let Ok(second_ref) = second.as_reference()
                && let Ok((_, ptypes)) = second_ref.as_class_vec_ref()
            {
                for param in ptypes {
                    let pname = get_class_name(&*param.as_object_ref()?)?;
                    desc.push_str(&Class::convert_to_descriptor(&pname));
                }
            } else {
                for param in elements.iter().skip(1) {
                    let pname = get_class_name(&*param.as_object_ref()?)?;
                    desc.push_str(&Class::convert_to_descriptor(&pname));
                }
            }
            desc.push(')');
            desc.push_str(&Class::convert_to_descriptor(&rname));
            return Ok(desc);
        }
    }
    if let Some(desc_val) = member_descriptor
        && let Ok(descriptor) = desc_val.as_string()
    {
        return Ok(descriptor);
    }
    Err(InternalError(
        "MemberName missing type/descriptor".to_string(),
    ))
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

    // Fast ClassRegistry lookup avoids allocating/converting the Class mirror's name string
    // and avoids re-entering `thread.resolve_class` on every MethodHandle call.
    let cached_target_class = thread.vm().ok().and_then(|vm| {
        ristretto_types::ClassRegistry::for_vm(&*vm)
            .ok()?
            .class(&member_class)
    });
    let holder_class = if let Some(cls) = &cached_target_class {
        is_holder_class(cls.name())
    } else {
        let target_class_object = member_class.as_object_ref()?;
        let name = get_class_name(&target_class_object)?;
        is_holder_class(&name)
    };

    // Uncompiled LambdaForm interpreter entry points (`LambdaForm$LFI.interpret_*`):
    // interpret directly in Rust without boxing into `Object[]` on cold calls, while bumping
    // `invocationCounter` and compiling to bytecode once warm (`256` calls, avoiding ASM
    // compilation churn during cold startup while hot JIT sites are lowered directly).
    if holder_class && member_name.starts_with("interpret_") {
        const LAMBDA_FORM_COMPILE_THRESHOLD: i32 = 256;
        if let Some(mh_val) = arguments.first() {
            let should_compile = {
                mh_val
                    .as_object_ref()
                    .ok()
                    .and_then(|mh| mh.value("form").ok())
                    .filter(|f| !f.is_null())
                    .and_then(|form| {
                        let mut form_mut = form.as_object_mut().ok()?;
                        let compiled = form_mut
                            .value("isCompiled")
                            .ok()
                            .and_then(|v| v.as_bool().ok())
                            .unwrap_or(false);
                        if compiled {
                            return None;
                        }
                        let count = form_mut
                            .value("invocationCounter")
                            .ok()
                            .and_then(|v| v.as_i32().ok())?;
                        if count < LAMBDA_FORM_COMPILE_THRESHOLD {
                            let next = count + 1;
                            let _ = form_mut.set_value("invocationCounter", Value::Int(next));
                            (next >= LAMBDA_FORM_COMPILE_THRESHOLD).then_some(form.clone())
                        } else {
                            None
                        }
                    })
            };
            if let Some(form) = should_compile {
                let compile_method = if thread
                    .vm()
                    .is_ok_and(|vm| vm.java_class_file_version() <= &JAVA_8)
                {
                    "compileToBytecode()Ljava/lang/invoke/MemberName;"
                } else {
                    "compileToBytecode()V"
                };
                if let Err(err @ (Exit(_) | ContinuationYield | ContinuationPreempt { .. })) =
                    thread
                        .invoke("java/lang/invoke/LambdaForm", compile_method, &[form])
                        .await
                {
                    return Err(err);
                }
            }
        }
        return dispatch_holder_method(thread, &member_name, arguments).await;
    }

    // Get flags to determine the kind of member and operation
    let reference_kind_value = (flags
        & (MemberNameFlags::REFERENCE_KIND_MASK.bits()
            << MemberNameFlags::REFERENCE_KIND_SHIFT.bits()))
        >> MemberNameFlags::REFERENCE_KIND_SHIFT.bits();
    let reference_kind_value = u8::try_from(reference_kind_value)?;
    let reference_kind = ReferenceKind::try_from(reference_kind_value)?;

    let target_class = if let Some(cls) = cached_target_class {
        if matches!(
            reference_kind,
            ReferenceKind::InvokeStatic | ReferenceKind::GetStatic | ReferenceKind::PutStatic
        ) && !cls.is_initialized()?
        {
            thread.resolve_class(&cls, true).await?
        } else {
            cls
        }
    } else {
        match crate::java::lang::class::get_class(&*thread, &member_class).await {
            Ok(c) => c,
            Err(e) => {
                if holder_class {
                    debug!(
                        "call_method_handle_target: falling back to holder dispatch for {member_name}"
                    );
                    return dispatch_holder_method(thread, &member_name, arguments).await;
                }
                debug!(
                    "call_method_handle_target: Failed to load class for {member_name}: {:?}",
                    e
                );
                return Err(e);
            }
        }
    };
    let target_class_name = target_class.name();

    debug!(
        "call_method_handle_target: target_class={}, member_name={}, args={}",
        target_class_name,
        member_name,
        arguments.len()
    );

    if matches!(
        reference_kind,
        ReferenceKind::GetField
            | ReferenceKind::PutField
            | ReferenceKind::GetStatic
            | ReferenceKind::PutStatic
    ) {
        let is_static = matches!(
            reference_kind,
            ReferenceKind::GetStatic | ReferenceKind::PutStatic
        );
        let raw_offset = usize::try_from(member_field_offset(&*thread, member, is_static).await?)?;
        return match reference_kind {
            ReferenceKind::GetStatic => Ok(target_class.static_value(raw_offset)?),
            ReferenceKind::PutStatic => {
                target_class.set_static_value(
                    raw_offset,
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
                let slot = {
                    let recv_ref = receiver.as_object_ref()?;
                    let recv_cls = recv_ref.class();
                    if !Arc::ptr_eq(recv_cls, &target_class)
                        && !is_same_or_subclass_of(recv_cls, &target_class)?
                    {
                        return Err(ClassCastException {
                            source_class_name: recv_cls.name().to_string(),
                            target_class_name: target_class.name().to_string(),
                        }
                        .into());
                    }
                    recv_cls
                        .instance_layout()?
                        .slot_for_byte_offset(raw_offset)
                        .ok_or_else(|| {
                            InternalError(format!(
                                "Invalid instance field byte offset {raw_offset}"
                            ))
                        })?
                };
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

    let member_descriptor = match resolve_member_name_descriptor(
        &thread,
        member_type.as_ref().ok(),
        member_descriptor.as_ref().ok(),
    )
    .await
    {
        Ok(desc) => desc,
        Err(_) if holder_class => {
            return dispatch_holder_method(thread, &member_name, arguments).await;
        }
        Err(err) => return Err(err),
    };

    // For compiled `$Holder` / `LambdaForm$*` classes, execute the real JVM bytecode directly
    // whenever a matching non-native method exists; only fall back to the Rust holder/LambdaForm
    // interpreter when the target is a synthetic placeholder without bytecode.
    if holder_class {
        if reference_kind == ReferenceKind::InvokeStatic
            && let Ok(target) = target_class.resolve_method(&member_name, &member_descriptor)
            && target.method.is_static()
            && !target.method.is_native()
            && !target.method.is_abstract()
            && target.method.parameters().len() == arguments.len()
        {
            let result = thread
                .execute(&target.declaring_class, &target.method, &arguments)
                .await?;
            return Ok(result.unwrap_or_else(Value::null));
        }
        debug!(
            "call_method_handle_target: holder bytecode miss for {target_class_name}::{member_name}{member_descriptor}, using fallback"
        );
        return dispatch_holder_method(thread, &member_name, arguments).await;
    }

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
                        target_class_name,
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
                        target_class_name,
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
            Ok(result.unwrap_or_else(Value::null))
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
                                    target_class_name,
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
            Ok(result.unwrap_or_else(Value::null))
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
        Ok(result.unwrap_or_else(Value::null))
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
