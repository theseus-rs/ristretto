mod dispatch;
mod holder;
mod lambda_form;
#[cfg(test)]
mod tests;

pub use dispatch::call_method_handle_target;
pub use holder::dispatch_holder_method;

use ristretto_classfile::VersionSpecification::{Any, GreaterThanOrEqual};
use ristretto_classfile::{CONSTRUCTOR_NAME, ClassAccessFlags, JAVA_17};
use ristretto_classloader::{Object, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::InternalError;
use ristretto_types::{ClassRegistry, Parameters, Result, Thread, VM};
use std::sync::Arc;

#[intrinsic_method(
    "java/lang/invoke/MethodHandle.invoke([Ljava/lang/Object;)Ljava/lang/Object;",
    Any
)]
pub async fn invoke<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    invoke_handle(thread, parameters, "invoke").await
}

/// Preserve the argument vector through `LambdaForm` dispatch. Its leading `MethodHandle` is
/// already the receiver expected by the entry point; only the direct-member fallback removes it.
#[expect(
    clippy::too_many_lines,
    reason = "dispatches DirectMethodHandle fast paths (constructors, accessors, static/special/virtual) and LambdaForm fallback"
)]
async fn invoke_handle<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
    operation: &str,
) -> Result<Option<Value>> {
    let call_site_type = parameters.call_site_type.take();
    let mut arguments = parameters.into_vec();
    let arg_count = arguments.len();
    let handle = arguments
        .first_mut()
        .ok_or_else(|| InternalError(format!("{operation} requires a method handle")))?;
    if let Some(site) = call_site_type {
        let actual = handle.as_object_ref()?.value("type")?;
        if !matches!((&actual, &site), (Value::Object(Some(a)), Value::Object(Some(b))) if a.ptr_eq(b))
        {
            if operation == "invokeExact" {
                return Err(ristretto_types::JavaError::WrongMethodTypeException(
                    "Expected exact MethodHandle type".into(),
                )
                .into());
            }
            *handle = thread
                .try_invoke(
                    "java/lang/invoke/MethodHandle",
                    "asType(Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                    &[handle.clone(), site],
                )
                .await?;
        }
    }
    let (direct_ctor, direct_member, form, member) = {
        let handle_ref = handle.as_object_ref()?;
        let cls_name = handle_ref.class().name();
        let member = handle_ref.value("member").ok();
        let direct_ctor = if cls_name == "java/lang/invoke/DirectMethodHandle$Constructor" {
            match (
                handle_ref.value("instanceClass").ok(),
                handle_ref.value("initMethod").ok(),
            ) {
                (Some(ic), Some(im)) if !ic.is_null() && !im.is_null() => Some((ic, im)),
                _ => None,
            }
        } else {
            None
        };
        // Fast-path `DirectMethodHandle` subclasses directly to their resolved `MemberName`,
        // skipping the 3-hop `DirectMethodHandle$Holder` -> `internalMemberName` -> `linkTo*`
        // (or `allocateInstance` / `fieldOffset` / `Unsafe`) bytecode trampoline.
        // For `DirectMethodHandle$Special`, only bypass when `caller` is confirmed non-interface
        // (interface special handles require `checkReceiver` -> `IncompatibleClassChangeError`).
        let special_caller_is_non_interface =
            if cls_name == "java/lang/invoke/DirectMethodHandle$Special" {
                handle_ref
                    .value("caller")
                    .ok()
                    .filter(|v| !v.is_null())
                    .and_then(|caller_mirror| {
                        let vm = thread.vm().ok()?;
                        let reg = ClassRegistry::for_vm(&*vm).ok()?;
                        let cls = reg.class(&caller_mirror)?;
                        Some(!cls.is_interface())
                    })
                    .unwrap_or(false)
            } else {
                false
            };
        let direct = if direct_ctor.is_some() {
            None
        } else if matches!(
            cls_name,
            "java/lang/invoke/DirectMethodHandle"
                | "java/lang/invoke/DirectMethodHandle$EnsureInitialized"
        ) || (cls_name == "java/lang/invoke/DirectMethodHandle$Special"
            && special_caller_is_non_interface)
            || (cls_name == "java/lang/invoke/DirectMethodHandle$Accessor" && arg_count == 2)
            || (cls_name == "java/lang/invoke/DirectMethodHandle$StaticAccessor" && arg_count == 1)
        {
            member.clone().filter(|value| !value.is_null())
        } else {
            None
        };
        let form = if direct_ctor.is_some() || direct.is_some() {
            None
        } else {
            handle_ref.value("form").ok()
        };
        (direct_ctor, direct, form, member)
    };

    if let Some((instance_class_mirror, init_member)) = direct_ctor {
        let vm = thread.vm()?;
        let reg = ClassRegistry::for_vm(&*vm).ok();
        let alloc_class = if let Some(cls) =
            reg.as_ref().and_then(|r| r.class(&instance_class_mirror))
        {
            cls
        } else {
            crate::java::lang::class::get_class_no_init(&*thread, &instance_class_mirror).await?
        };
        let (target_mirror, init_type, init_descriptor) = {
            let im_ref = init_member.as_object_ref()?;
            (
                im_ref.value("clazz")?,
                im_ref.value("type").ok(),
                im_ref.value("descriptor").ok(),
            )
        };
        let target_class = if let Some(cls) = reg.as_ref().and_then(|r| r.class(&target_mirror)) {
            cls
        } else {
            crate::java::lang::class::get_class_no_init(&*thread, &target_mirror).await?
        };
        if !alloc_class
            .class_file()
            .access_flags
            .contains(ClassAccessFlags::ABSTRACT)
            && !alloc_class.is_interface()
            && (Arc::ptr_eq(&alloc_class, &target_class)
                || dispatch::is_same_or_subclass_of(&alloc_class, &target_class)?)
            && let Ok(desc) = dispatch::resolve_member_name_descriptor(
                &thread,
                init_type.as_ref(),
                init_descriptor.as_ref(),
            )
            .await
        {
            let init_desc = if let Some((params, _)) = desc.rsplit_once(')') {
                [params, ")V"].concat()
            } else {
                desc
            };
            if let Ok(ctor_method) = target_class.try_get_method(CONSTRUCTOR_NAME, &init_desc)
                && ctor_method.parameters().len() + 1 == arguments.len()
            {
                if !alloc_class.is_initialized()? {
                    thread.resolve_class(&alloc_class, true).await?;
                }
                let gc = vm.garbage_collector();
                let instance =
                    Value::try_from_object_async(gc, Object::new_in_async(gc, alloc_class).await?)
                        .await?;
                if let Some(slot) = arguments.first_mut() {
                    *slot = instance.clone();
                }
                thread
                    .execute(&target_class, &ctor_method, &arguments)
                    .await?;
                return Ok(Some(instance));
            }
        }
        // Fallback to standard LambdaForm dispatch if constructor shape is unusual.
        let fallback_entry = {
            let form_fallback = arguments
                .first()
                .and_then(|v| v.as_object_ref().ok()?.value("form").ok());
            form_fallback
                .filter(|v| !v.is_null())
                .and_then(|form| form.as_object_ref().ok()?.value("vmentry").ok())
                .filter(|v| !v.is_null())
        };
        if let Some(entry) = fallback_entry {
            return call_method_handle_target(thread, &entry, arguments)
                .await
                .map(Some);
        }
    }

    if let Some(member) = direct_member {
        arguments.remove(0);
        return call_method_handle_target(thread, &member, arguments)
            .await
            .map(Some);
    }

    if let Some(form) = form.filter(|value| !value.is_null()) {
        let entry = form.as_object_ref()?.value("vmentry").ok();
        if let Some(entry) = entry.filter(|value| !value.is_null()) {
            return call_method_handle_target(thread, &entry, arguments)
                .await
                .map(Some);
        }
    }

    if let Some(member) = member.filter(|value| !value.is_null()) {
        arguments.remove(0);
        return call_method_handle_target(thread, &member, arguments)
            .await
            .map(Some);
    }

    Err(InternalError(
        "MethodHandle has neither vmentry nor member".to_string(),
    ))
}

#[intrinsic_method(
    "java/lang/invoke/MethodHandle.invokeBasic([Ljava/lang/Object;)Ljava/lang/Object;",
    Any
)]
pub async fn invoke_basic<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    invoke_handle(thread, parameters, "invokeBasic").await
}

#[intrinsic_method(
    "java/lang/invoke/MethodHandle.invokeExact([Ljava/lang/Object;)Ljava/lang/Object;",
    Any
)]
pub async fn invoke_exact<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    invoke_handle(thread, parameters, "invokeExact").await
}

#[intrinsic_method(
    "java/lang/invoke/MethodHandle.linkToInterface([Ljava/lang/Object;)Ljava/lang/Object;",
    Any
)]
pub async fn link_to_interface<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    // For signature polymorphic methods, the parameters are passed as individual values
    // after being drained from the stack using the call site descriptor.
    // The last parameter is the MemberName.
    let mut arguments: Vec<Value> = parameters.into_vec();
    let Some(member) = arguments.pop() else {
        return Err(InternalError("Missing MemberName".to_string()));
    };
    let result = call_method_handle_target(thread, &member, arguments).await?;
    Ok(Some(result))
}

#[intrinsic_method(
    "java/lang/invoke/MethodHandle.linkToNative([Ljava/lang/Object;)Ljava/lang/Object;",
    GreaterThanOrEqual(JAVA_17)
)]
pub async fn link_to_native<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    // For signature polymorphic methods, the parameters are passed as individual values
    // after being drained from the stack using the call site descriptor.
    // The trailing parameter is either a `jdk.internal.foreign.abi.NativeEntryPoint` (FFM
    // downcall) or a `java.lang.invoke.MemberName` (legacy fallback).
    let mut arguments: Vec<Value> = parameters.into_vec();
    let Some(trailing) = arguments.pop() else {
        return Err(InternalError(
            "Missing NativeEntryPoint or MemberName".to_string(),
        ));
    };

    let trailing_class_name = trailing
        .as_object_ref()
        .ok()
        .map(|obj| obj.class().name().to_string());
    if trailing_class_name.as_deref() == Some("jdk/internal/foreign/abi/NativeEntryPoint") {
        let stub_handle = trailing
            .as_object_ref()?
            .value("downcallStubAddress")?
            .as_i64()?;
        let vm = thread.vm()?;
        let stub =
            crate::jdk::internal::foreign::abi::nativeentrypoint::downcall_stubs(vm.as_ref())?
                .get(stub_handle)
                .ok_or_else(|| {
                    InternalError(format!(
                        "Invalid or freed NativeEntryPoint downcall stub handle: {stub_handle}"
                    ))
                })?;
        return crate::jdk::internal::foreign::abi::native_call::invoke_downcall(
            &thread, &stub, &arguments,
        );
    }

    // JDK 17 incubating `NativeMethodHandle` passes `(fallbackMH, args..., jdk/internal/invoke/NativeEntryPoint)`.
    // Matching HotSpot's interpreter, invoke the leading fallback MethodHandle (`ProgrammableInvoker.invokeMoves`).
    if trailing_class_name.as_deref() == Some("jdk/internal/invoke/NativeEntryPoint") {
        return invoke_handle(thread, Parameters::new(arguments), "invokeBasic").await;
    }

    let result = call_method_handle_target(thread, &trailing, arguments).await?;
    Ok(Some(result))
}

#[intrinsic_method(
    "java/lang/invoke/MethodHandle.linkToSpecial([Ljava/lang/Object;)Ljava/lang/Object;",
    Any
)]
pub async fn link_to_special<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    // For signature polymorphic methods, the parameters are passed as individual values
    // after being drained from the stack using the call site descriptor.
    // The last parameter is the MemberName.
    let mut arguments: Vec<Value> = parameters.into_vec();
    let Some(member) = arguments.pop() else {
        return Err(InternalError("Missing MemberName".to_string()));
    };
    let result = call_method_handle_target(thread, &member, arguments).await?;
    Ok(Some(result))
}

#[intrinsic_method(
    "java/lang/invoke/MethodHandle.linkToStatic([Ljava/lang/Object;)Ljava/lang/Object;",
    Any
)]
pub async fn link_to_static<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    // For signature polymorphic methods, the parameters are passed as individual values
    // after being drained from the stack using the call site descriptor.
    // The last parameter is the MemberName.
    let mut arguments: Vec<Value> = parameters.into_vec();
    let Some(member) = arguments.pop() else {
        return Err(InternalError("Missing MemberName".to_string()));
    };
    let result = call_method_handle_target(thread, &member, arguments).await?;
    Ok(Some(result))
}

#[intrinsic_method(
    "java/lang/invoke/MethodHandle.linkToVirtual([Ljava/lang/Object;)Ljava/lang/Object;",
    Any
)]
pub async fn link_to_virtual<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    // For signature polymorphic methods, the parameters are passed as individual values
    // after being drained from the stack using the call site descriptor.
    // The last parameter is the MemberName.
    let mut arguments: Vec<Value> = parameters.into_vec();
    let Some(member) = arguments.pop() else {
        return Err(InternalError("Missing MemberName".to_string()));
    };
    let result = call_method_handle_target(thread, &member, arguments).await?;
    Ok(Some(result))
}
