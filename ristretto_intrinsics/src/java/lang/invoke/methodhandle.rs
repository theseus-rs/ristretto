mod dispatch;
mod holder;
mod lambda_form;
#[cfg(test)]
mod tests;

pub use dispatch::call_method_handle_target;
pub use holder::dispatch_holder_method;

use ristretto_classfile::JAVA_17;
use ristretto_classfile::VersionSpecification::{Any, GreaterThanOrEqual};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::InternalError;
use ristretto_types::{Parameters, Result, Thread};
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
async fn invoke_handle<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
    operation: &str,
) -> Result<Option<Value>> {
    let call_site_type = parameters.call_site_type.take();
    let mut arguments = parameters.into_vec();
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
    let (form, member) = {
        let handle = handle.as_object_ref()?;
        (handle.value("form").ok(), handle.value("member").ok())
    };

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
