use super::dispatch::{call_method_handle_target, is_same_or_subclass_of, method_type_descriptor};
use super::lambda_form::{get_object_class_name, interpret_lambda_form};
use crate::java::lang::class::get_class_name;
use crate::java::lang::invoke::methodhandlenatives::MemberNameFlags;
use ristretto_classfile::{CONSTRUCTOR_NAME, ReferenceKind};
use ristretto_classloader::{Class, Object, Value};
use ristretto_macros::async_method;
use ristretto_types::Error::InternalError;
use ristretto_types::{Result, Thread, VM};
use std::sync::Arc;
use tracing::debug;

pub(super) fn direct_constructor_instance_class(method_handle: &Value) -> Result<Option<Value>> {
    let method_handle = method_handle.as_object_ref()?;
    if method_handle.class().name() != "java/lang/invoke/DirectMethodHandle$Constructor" {
        return Ok(None);
    }
    let Ok(instance_class) = method_handle.value("instanceClass") else {
        return Ok(None);
    };
    if instance_class.is_null() {
        return Ok(None);
    }
    Ok(Some(instance_class))
}

pub(super) fn method_handle_return_class(method_handle: &Value) -> Result<Option<Value>> {
    let method_handle = method_handle.as_object_ref()?;
    let Ok(method_type) = method_handle.value("type") else {
        return Ok(None);
    };
    if method_type.is_null() {
        return Ok(None);
    }
    let method_type = method_type.as_object_ref()?;
    let Ok(return_type) = method_type.value("rtype") else {
        return Ok(None);
    };
    if return_type.is_null() {
        return Ok(None);
    }
    Ok(Some(return_type))
}

/// Checks if a class is a Holder class or similar class used for `LambdaForm` entry points.
/// These classes have dynamically generated methods that don't have real bytecode.
pub(super) fn is_holder_class(class_name: &str) -> bool {
    if !class_name.as_bytes().contains(&b'.') {
        return matches!(
            class_name,
            "java/lang/invoke/DirectMethodHandle$Holder"
                | "java/lang/invoke/DelegatingMethodHandle$Holder"
                | "java/lang/invoke/Invokers$Holder"
                | "java/lang/invoke/LambdaForm$Holder"
                | "java/lang/invoke/VarHandleGuards"
        ) || class_name.starts_with("java/lang/invoke/LambdaForm$");
    }
    let normalized = class_name.replace('.', "/");
    matches!(
        normalized.as_str(),
        "java/lang/invoke/DirectMethodHandle$Holder"
            | "java/lang/invoke/DelegatingMethodHandle$Holder"
            | "java/lang/invoke/Invokers$Holder"
            | "java/lang/invoke/LambdaForm$Holder"
            | "java/lang/invoke/VarHandleGuards"
    ) || normalized.starts_with("java/lang/invoke/LambdaForm$")
}

/// Dispatches a Holder method call to the actual target.
///
/// Holder methods are entry points for `LambdaForms`. The first argument is typically
/// the `MethodHandle` itself, which contains the actual target in its `member` field.
///
/// `depth` is used to prevent infinite recursion in complex method handle chains.
#[expect(clippy::too_many_lines)]
#[async_method]
async fn dispatch_holder_method_internal<T: Thread + 'static>(
    thread: Arc<T>,
    method_name: &str,
    mut arguments: Vec<Value>,
    depth: usize,
) -> Result<Value> {
    const MAX_DEPTH: usize = 50;
    if depth > MAX_DEPTH {
        return Err(InternalError(format!(
            "Maximum method handle chain depth ({MAX_DEPTH}) exceeded for {method_name}"
        )));
    }

    debug!(
        "dispatch_holder_method: method_name={}, args={}, depth={}",
        method_name,
        arguments.len(),
        depth
    );

    // The first argument should be the MethodHandle
    if arguments.is_empty() {
        return Err(InternalError(
            [
                "Holder method ",
                method_name,
                " requires at least a MethodHandle argument",
            ]
            .concat(),
        ));
    }

    let method_handle = arguments.remove(0);

    // For constant_* methods, extract the constant from the MethodHandle's bound arguments.
    // When used as a vmentry, the first arg is the carrier BoundMethodHandle whose LambdaForm's
    // vmentry is constant_* itself - its bound field contains the constant. When called from
    // LambdaForm interpretation with a BoundMethodHandle that IS the constant value (not a
    // carrier), we must return it as-is. We distinguish by checking whether the BMH's own
    // form vmentry is a constant_* method.
    if method_name.starts_with("constant_") {
        let extracted = {
            if let Ok(mh_obj) = method_handle.as_object_ref() {
                let mh_class = mh_obj.class().name().to_string();
                if mh_class.starts_with("java/lang/invoke/BoundMethodHandle") {
                    // Check if this BMH is a constant-carrier (its own vmentry is constant_*)
                    let is_constant_carrier = mh_obj
                        .value("form")
                        .ok()
                        .filter(|f| !f.is_null())
                        .and_then(|form| {
                            let form_ref = form.as_object_ref().ok()?;
                            let vmentry =
                                form_ref.value("vmentry").ok().filter(|v| !v.is_null())?;
                            let vmentry_ref = vmentry.as_object_ref().ok()?;
                            let name = vmentry_ref.value("name").ok()?.as_string().ok()?;
                            Some(name.starts_with("constant_"))
                        })
                        .unwrap_or(false);

                    if is_constant_carrier {
                        let field = match method_name {
                            "constant_I" => "argI0",
                            "constant_J" => "argJ0",
                            "constant_F" => "argF0",
                            "constant_D" => "argD0",
                            _ => "argL0",
                        };
                        mh_obj.value(field).ok()
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            }
        };

        if let Some(value) = extracted {
            return Ok(value);
        }
        // Not a constant-carrier BMH; the value IS the constant
        return Ok(method_handle);
    }

    // For newInvokeSpecial, we need to create a new instance and invoke the constructor
    // The MethodHandle contains the constructor target
    if method_name == "newInvokeSpecial" {
        let (mh_class, member_info, form_opt) = {
            let mh_ref = method_handle.as_object_ref()?;
            let mh_class = mh_ref.class().name().to_string();

            // Get the member info
            let member_info = if let Ok(member) = mh_ref.value("member")
                && !member.is_null()
            {
                let member_ref = member.as_object_ref()?;
                let member_clazz = member_ref.value("clazz").ok();
                let target_class_name = if let Some(clazz) = &member_clazz
                    && !clazz.is_null()
                {
                    clazz
                        .as_object_ref()
                        .ok()
                        .and_then(|c| get_class_name(&c).ok())
                } else {
                    None
                };
                Some((member.clone(), target_class_name))
            } else {
                None
            };

            let form_opt = mh_ref.value("form").ok().filter(|v| !v.is_null());

            (mh_class, member_info, form_opt)
        };

        debug!("newInvokeSpecial: mh_class={}", mh_class);

        // Check if member points to a real constructor
        if let Some((member, target_class_name)) = member_info
            && let Some(class_name) = &target_class_name
        {
            if is_holder_class(class_name) {
                debug!("newInvokeSpecial: member points to holder class, skipping");
            } else {
                let mirror = member.as_object_ref()?.value("clazz")?;
                let target_class = crate::java::lang::class::get_class(&*thread, &mirror).await?;
                let allocation_mirror = match direct_constructor_instance_class(&method_handle)? {
                    Some(mirror) => Some(mirror),
                    None => method_handle_return_class(&method_handle)?,
                };
                if let Some(allocation_mirror) = allocation_mirror {
                    let allocation_class =
                        crate::java::lang::class::get_class(&*thread, &allocation_mirror).await?;
                    let can_initialize_with_target_constructor =
                        is_same_or_subclass_of(&allocation_class, &target_class)?;
                    if !can_initialize_with_target_constructor {
                        return call_method_handle_target(thread, &member, arguments).await;
                    }
                    let instance = Value::try_from_object_async(
                        thread.vm()?.garbage_collector(),
                        Object::new_in_async(thread.vm()?.garbage_collector(), allocation_class)
                            .await?,
                    )
                    .await?;

                    let member_type = {
                        let member_ref = member.as_object_ref()?;
                        member_ref.value("type").ok()
                    };
                    let method_descriptor = if let Some(type_value) = member_type
                        && get_object_class_name(&type_value).as_deref()
                            == Some("java/lang/invoke/MethodType")
                    {
                        let descriptor = method_type_descriptor(&thread, &type_value).await?;
                        if let Some((params, _)) = descriptor.rsplit_once(')') {
                            [params, ")V"].concat()
                        } else {
                            [descriptor.as_str(), "V"].concat()
                        }
                    } else {
                        "()V".to_string()
                    };

                    let method =
                        target_class.try_get_method(CONSTRUCTOR_NAME, &method_descriptor)?;
                    let mut call_arguments = vec![instance.clone()];
                    call_arguments.extend(arguments);
                    thread
                        .execute(&target_class, &method, &call_arguments)
                        .await?;
                    return Ok(instance);
                }
                // The member points to a real constructor; use it
                return call_method_handle_target(thread, &member, arguments).await;
            }
        }

        // For DirectMethodHandle$Constructor, the target is in the form's names
        if let Some(form) = form_opt {
            debug!("newInvokeSpecial: has form, trying LambdaForm interpretation");
            let mut input_args = Vec::with_capacity(arguments.len() + 1);
            input_args.push(method_handle.clone());
            input_args.extend(arguments.clone());

            // Try LambdaForm interpretation; this should handle newInvokeSpecial correctly
            match interpret_lambda_form(thread.clone(), &form, input_args).await {
                Ok(result) => return Ok(result),
                Err(
                    error @ (ristretto_types::Error::Throwable(_)
                    | ristretto_types::Error::JavaError(_)
                    | ristretto_types::Error::Exit(_)
                    | ristretto_types::Error::ContinuationYield
                    | ristretto_types::Error::ContinuationPreempt { .. }),
                ) => return Err(error),
                Err(e) => {
                    debug!(
                        "newInvokeSpecial: LambdaForm interpretation failed: {:?}",
                        e
                    );
                }
            }
        }

        debug!("newInvokeSpecial: falling through to default handling");
    }

    // Handle special cases where the "MethodHandle" might not be a proper MethodHandle
    // This can happen with dynamically generated holder methods
    let is_object = method_handle.as_object_ref().is_ok();
    if !is_object {
        // Not an object; might be a primitive value or null
        debug!(
            "dispatch_holder_method: first arg is not an object for {}",
            method_name
        );
        return Ok(method_handle);
    }

    let mh_class = method_handle.as_object_ref()?.class().name().to_string();

    // Try to use LambdaForm interpretation first
    // This properly handles the argument layout that compiled LambdaForms expect
    // Extract form before await
    let form_opt = {
        let mh_ref = method_handle.as_object_ref()?;
        mh_ref.value("form").ok().filter(|v| !v.is_null())
    };

    if let Some(form) = form_opt {
        // Build input args: [MethodHandle, ...remaining_arguments]
        let mut input_args = Vec::with_capacity(arguments.len() + 1);
        input_args.push(method_handle.clone());
        input_args.extend(arguments.clone());

        match interpret_lambda_form(thread.clone(), &form, input_args).await {
            Ok(result) => {
                return Ok(result);
            }
            Err(e) => {
                // If the error is a Java exception (Throwable/JavaError) or VM control-flow
                // signal (Exit, ContinuationYield, ContinuationPreempt), propagate it rather than
                // falling through to the fallback path. The fallback can corrupt arguments
                // by prepending BMH carrier objects as method arguments. Only VM internal
                // errors should trigger the fallback dispatch.
                if matches!(
                    e,
                    ristretto_types::Error::Throwable(_)
                        | ristretto_types::Error::JavaError(_)
                        | ristretto_types::Error::Exit(_)
                        | ristretto_types::Error::ContinuationYield
                        | ristretto_types::Error::ContinuationPreempt { .. }
                ) {
                    return Err(e);
                }
                // Fall through to direct dispatch for VM internal errors only
            }
        }
    }

    // Fallback: For DirectMethodHandle, use the member directly
    if mh_class == "java/lang/invoke/DirectMethodHandle"
        || mh_class.starts_with("java/lang/invoke/DirectMethodHandle$")
    {
        // Extract member before await
        let member_opt = {
            let mh_ref = method_handle.as_object_ref()?;
            mh_ref.value("member").ok().filter(|v| !v.is_null())
        };

        if let Some(member) = member_opt {
            return call_method_handle_target(thread, &member, arguments).await;
        }
    }

    // Navigate through the MethodHandle chain to find the ultimate target and collect bound arguments
    let handle_class = thread.class("java/lang/invoke/MethodHandle").await?;
    let (target_member, mut bound_args) =
        extract_target_and_bound_args(&method_handle, &handle_class, depth, MAX_DEPTH)?;

    // For NewInvokeSpecial, the bound args from the MH chain are internal state (carriers,
    // constant values), NOT constructor arguments. The original `arguments` already contain
    // the actual constructor parameters. Only prepend bound args for other reference kinds
    // where they represent real method arguments (e.g., a bound receiver for InvokeVirtual).
    let is_new_invoke_special = target_member
        .as_object_ref()
        .ok()
        .and_then(|m| m.value("flags").ok())
        .and_then(|f| f.as_i32().ok())
        .is_some_and(|flags| {
            let ref_kind = (flags
                & (MemberNameFlags::REFERENCE_KIND_MASK.bits()
                    << MemberNameFlags::REFERENCE_KIND_SHIFT.bits()))
                >> MemberNameFlags::REFERENCE_KIND_SHIFT.bits();
            u8::try_from(ref_kind)
                .ok()
                .and_then(|v| ReferenceKind::try_from(v).ok())
                .is_some_and(|k| matches!(k, ReferenceKind::NewInvokeSpecial))
        });

    if is_new_invoke_special {
        // For constructors, only pass the actual arguments
        call_method_handle_target(thread, &target_member, arguments).await
    } else {
        // For other reference kinds, prepend bound arguments
        bound_args.append(&mut arguments);
        let result = call_method_handle_target(thread, &target_member, bound_args).await?;
        Ok(result)
    }
}

/// Extract the ultimate target `MemberName` and all bound arguments from a `MethodHandle` chain.
///
/// This recursively traverses `BoundMethodHandle` wrappers to find the `DirectMethodHandle`
/// at the bottom and collect all bound arguments along the way.
pub(super) fn extract_target_and_bound_args(
    method_handle: &Value,
    handle_class: &Class,
    depth: usize,
    max_depth: usize,
) -> Result<(Value, Vec<Value>)> {
    if depth > max_depth {
        return Err(InternalError(
            "Maximum depth exceeded in MethodHandle chain".to_string(),
        ));
    }

    let mh_ref = method_handle.as_object_ref()?;

    // First check if this MethodHandle has a direct member field (DirectMethodHandle)
    if let Ok(member) = mh_ref.value("member")
        && !member.is_null()
    {
        return Ok((member, Vec::new()));
    }

    let mh_class_name = mh_ref.class().name();
    let mut bound_args = Vec::new();
    if mh_class_name.starts_with("java/lang/invoke/BoundMethodHandle") {
        let mut target = None;
        // Species fields are declared in capture order. Their numeric suffix spans all
        // types, so a long following two references is argJ2.
        for field in mh_ref.class().object_fields() {
            let name = field.name();
            if !name.starts_with("arg") {
                continue;
            }
            let argument = mh_ref.value(name)?;
            if name == "argL0"
                && let Ok(inner) = argument.as_object_ref()
                && inner.class().is_subclass_of(handle_class)?
            {
                let (inner_target, captures) =
                    extract_target_and_bound_args(&argument, handle_class, depth + 1, max_depth)?;
                target = Some(inner_target);
                bound_args = captures;
            } else {
                bound_args.push(argument);
            }
        }
        if let Some(target) = target {
            return Ok((target, bound_args));
        }
    }

    if let Ok(form) = mh_ref.value("form")
        && !form.is_null()
        && let Ok(vmentry) = form.as_object_ref()?.value("vmentry")
        && !vmentry.is_null()
    {
        return Ok((vmentry, bound_args));
    }

    Err(InternalError(
        [
            "Could not find target in MethodHandle of class ",
            mh_class_name,
        ]
        .concat(),
    ))
}

/// Wrapper for `dispatch_holder_method_internal` that starts with depth=0.
///
/// # Errors
/// Returns an error if the method dispatch fails.
pub async fn dispatch_holder_method<T: Thread + 'static>(
    thread: Arc<T>,
    method_name: &str,
    arguments: Vec<Value>,
) -> Result<Value> {
    dispatch_holder_method_internal(thread, method_name, arguments, 0).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_is_holder_class_variants() {
        assert!(is_holder_class(
            "java/lang/invoke/DirectMethodHandle$Holder"
        ));
        assert!(is_holder_class(
            "java.lang.invoke.DelegatingMethodHandle$Holder"
        ));
        assert!(is_holder_class("java/lang/invoke/Invokers$Holder"));
        assert!(is_holder_class("java/lang/invoke/LambdaForm$Holder"));
        assert!(is_holder_class("java/lang/invoke/VarHandleGuards"));
        assert!(is_holder_class("java/lang/invoke/LambdaForm$MH/0x1234"));
        assert!(!is_holder_class("java/lang/String"));
    }

    #[tokio::test]
    async fn test_holder_helpers_and_dispatch_error_paths() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let obj = thread
            .object("java/lang/Object", "", &[] as &[Value])
            .await?;

        assert_eq!(direct_constructor_instance_class(&obj)?, None);
        assert_eq!(method_handle_return_class(&obj)?, None);

        // `DirectMethodHandle$Constructor` with null `instanceClass` and `MethodType` with null `rtype`.
        let vm = thread.vm()?;
        let ctor_mh_cls = thread
            .class("java/lang/invoke/DirectMethodHandle$Constructor")
            .await?;
        let ctor_mh = Value::from_object(
            vm.garbage_collector(),
            Object::new_in(vm.garbage_collector(), ctor_mh_cls)?,
        );
        assert_eq!(direct_constructor_instance_class(&ctor_mh)?, None);
        assert_eq!(method_handle_return_class(&ctor_mh)?, None);

        let mt_cls = thread.class("java/lang/invoke/MethodType").await?;
        let empty_mt = Value::from_object(
            vm.garbage_collector(),
            Object::new_in(vm.garbage_collector(), mt_cls)?,
        );
        ctor_mh.as_object_mut()?.set_value("type", empty_mt)?;
        assert_eq!(method_handle_return_class(&ctor_mh)?, None);

        // Depth limit exceeded, empty arguments, non-object arg, and constant_* non-BMH passthrough.
        assert!(
            dispatch_holder_method_internal(thread.clone(), "invoke", vec![], 51)
                .await
                .is_err()
        );
        assert!(
            dispatch_holder_method(thread.clone(), "invoke", vec![])
                .await
                .is_err()
        );
        assert_eq!(
            dispatch_holder_method(thread.clone(), "invoke", vec![Value::Int(42)]).await?,
            Value::Int(42)
        );
        assert_eq!(
            dispatch_holder_method(thread.clone(), "constant_I", vec![Value::Int(7)]).await?,
            Value::Int(7)
        );
        assert!(
            dispatch_holder_method(thread, "newInvokeSpecial", vec![ctor_mh])
                .await
                .is_err()
        );
        Ok(())
    }
}
