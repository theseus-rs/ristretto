use crate::java::lang::class::resolve_protection_domain_for_class;
use ristretto_classfile::VersionSpecification::{Between, LessThanOrEqual};
use ristretto_classfile::{JAVA_11, JAVA_17, JAVA_21, JavaStr};
use ristretto_classloader::{Class, Object, Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::{
    Assignable, Error, Frame, JavaObject, Parameters, PrivilegedFrameGuard, Result, Thread, VM,
    method_resolution,
};
use std::sync::Arc;

fn is_skipped_reflection_frame(class_name: &str) -> bool {
    class_name.starts_with("jdk/internal/reflect/")
        || class_name.starts_with("sun/reflect/")
        || class_name == "java/lang/reflect/Method"
}

async fn find_do_privileged_caller<T: Thread + 'static>(
    thread: &Arc<T>,
) -> Result<Option<Arc<Class>>> {
    let frames = thread.frames().await?;
    for frame in frames.iter().rev() {
        let class = frame.class();
        if is_skipped_reflection_frame(class.name()) {
            continue;
        }
        return Ok(Some(class.clone()));
    }
    Ok(None)
}

async fn has_security_manager<T: Thread + 'static>(thread: &Arc<T>) -> bool {
    let Ok(vm) = thread.vm() else {
        return false;
    };
    let root = vm.class_loader().read().await.clone();
    let Ok(system_name) = JavaStr::try_from_str("java/lang/System") else {
        return false;
    };
    let Some(system_class) = root.find_loaded(system_name).await else {
        return false;
    };
    system_class
        .static_value("security")
        .is_ok_and(|value| !value.is_null())
}

async fn create_innocuous_acc<T: Thread + 'static>(thread: &Arc<T>) -> Result<Value> {
    let _privileged = PrivilegedFrameGuard::enter(thread.as_ref(), None, None);
    let pd = thread
        .object(
            "java/security/ProtectionDomain",
            "Ljava/security/CodeSource;Ljava/security/PermissionCollection;",
            &[Value::Object(None), Value::Object(None)],
        )
        .await?;
    let pd_array_class = thread.class("[Ljava/security/ProtectionDomain;").await?;
    let vm = thread.vm()?;
    let pd_array = Value::try_new_object_async(
        vm.garbage_collector(),
        Reference::try_from((pd_array_class, vec![pd]))?,
    )
    .await?;
    thread
        .object(
            "java/security/AccessControlContext",
            "[Ljava/security/ProtectionDomain;",
            &[pd_array],
        )
        .await
}

/// Validates a caller-supplied `AccessControlContext` on Java <= 11 native `doPrivileged`,
/// matching `HotSpot`'s `JVM_DoPrivileged` / Java 17's `AccessController.checkContext` protection
/// against forged unauthorized contexts.
async fn check_context<T: Thread + 'static>(
    thread: &Arc<T>,
    context: Value,
    caller_class: Option<&Arc<Class>>,
) -> Result<Option<Value>> {
    if context.is_null() {
        return Ok(None);
    }
    if !has_security_manager(thread).await {
        return Ok(Some(context));
    }
    let is_authorized = context
        .as_object_ref()
        .ok()
        .and_then(|obj| obj.value("isAuthorized").ok())
        .and_then(|val| val.as_bool().ok())
        .unwrap_or(false);
    if is_authorized {
        return Ok(Some(context));
    }
    let Some(caller) = caller_class else {
        return Ok(Some(context));
    };
    let caller_pd = resolve_protection_domain_for_class(thread, caller).await?;
    if caller_pd.is_null() {
        return Ok(Some(context));
    }
    let implied = {
        let _privileged = PrivilegedFrameGuard::enter(thread.as_ref(), None, None);
        let perm_name = "createAccessControlContext"
            .to_object(thread.as_ref())
            .await?;
        let perm = thread
            .object(
                "java/security/SecurityPermission",
                "Ljava/lang/String;",
                &[perm_name],
            )
            .await?;
        thread
            .try_invoke(
                "java/security/ProtectionDomain",
                "implies(Ljava/security/Permission;)Z",
                &[caller_pd, perm],
            )
            .await?
            .as_bool()?
    };
    if implied {
        Ok(Some(context))
    } else {
        Ok(Some(create_innocuous_acc(thread).await?))
    }
}

async fn materialize_throwable<T: Thread + 'static>(
    thread: &T,
    error: Error,
) -> std::result::Result<Value, Error> {
    match error {
        Error::Throwable(cause) => Ok(cause),
        Error::JavaError(java_error) => {
            let class_name = java_error.class_name().replace('.', "/");
            let message = java_error.message();
            let cause = if message.is_empty() {
                thread.object(&class_name, "", &[]).await?
            } else {
                let message_value = thread.intern_string(&message).await?;
                thread
                    .object(&class_name, "Ljava/lang/String;", &[message_value])
                    .await?
            };
            Ok(cause)
        }
        other => Err(other),
    }
}

async fn maybe_wrap_checked_exception<T: Thread + 'static>(thread: &T, error: Error) -> Error {
    let cause = match materialize_throwable(thread, error).await {
        Ok(cause) => cause,
        Err(other) => return other,
    };
    let Ok(cause_class) = cause.as_object_ref().map(|obj| obj.class().clone()) else {
        return Error::Throwable(cause);
    };
    let is_exception = match thread.class("java/lang/Exception").await {
        Ok(exception_class) => exception_class
            .is_assignable_from(thread, &cause_class)
            .await
            .unwrap_or(false),
        Err(_) => false,
    };
    if !is_exception {
        return Error::Throwable(cause);
    }
    let is_runtime_exception = match thread.class("java/lang/RuntimeException").await {
        Ok(runtime_class) => runtime_class
            .is_assignable_from(thread, &cause_class)
            .await
            .unwrap_or(false),
        Err(_) => false,
    };
    if is_runtime_exception {
        return Error::Throwable(cause);
    }
    match thread
        .object(
            "java/security/PrivilegedActionException",
            "Ljava/lang/Exception;",
            std::slice::from_ref(&cause),
        )
        .await
    {
        Ok(wrapper) => Error::Throwable(wrapper),
        Err(wrap_error) => wrap_error,
    }
}

/// The legacy native entry point validates a public, concrete instance run method before
/// calling it. Use shared hierarchy resolution while preserving that JDK-specific validation.
async fn run_action<T: Thread + 'static>(
    thread: &Arc<T>,
    object: Value,
    context: Option<Value>,
    wrap_checked_exceptions: bool,
) -> Result<Option<Value>> {
    let caller_class = find_do_privileged_caller(thread).await?;
    let validated_context = match context {
        Some(ctx) => check_context(thread, ctx, caller_class.as_ref()).await?,
        None => None,
    };
    let _privileged = PrivilegedFrameGuard::enter(thread.as_ref(), caller_class, validated_context);

    let class = method_resolution::receiver_class(thread.as_ref(), &object).await?;
    let resolved = class.resolve_method("run", "()Ljava/lang/Object;")?;
    let method = &resolved.method;
    if !method.is_public() || method.is_static() || method.is_abstract() {
        let message = "No run method".to_object(thread.as_ref()).await?;
        let exception = thread
            .object("java/lang/InternalError", "Ljava/lang/String;", &[message])
            .await?;
        return Err(Error::Throwable(exception));
    }
    let result = thread
        .execute(&resolved.declaring_class, method, &[object])
        .await;
    match result {
        Ok(value) => Ok(value),
        Err(error) if wrap_checked_exceptions => {
            Err(maybe_wrap_checked_exception(thread.as_ref(), error).await)
        }
        Err(error) => Err(error),
    }
}

#[intrinsic_method(
    "java/security/AccessController.doPrivileged(Ljava/security/PrivilegedAction;)Ljava/lang/Object;",
    LessThanOrEqual(JAVA_11)
)]
pub async fn do_privileged_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let object = parameters.pop()?;
    run_action(&thread, object, None, false).await
}

#[intrinsic_method(
    "java/security/AccessController.doPrivileged(Ljava/security/PrivilegedAction;Ljava/security/AccessControlContext;)Ljava/lang/Object;",
    LessThanOrEqual(JAVA_11)
)]
pub async fn do_privileged_2<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let context = parameters.pop()?;
    let object = parameters.pop()?;
    run_action(&thread, object, Some(context), false).await
}

#[intrinsic_method(
    "java/security/AccessController.doPrivileged(Ljava/security/PrivilegedExceptionAction;)Ljava/lang/Object;",
    LessThanOrEqual(JAVA_11)
)]
pub async fn do_privileged_3<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let object = parameters.pop()?;
    run_action(&thread, object, None, true).await
}

#[intrinsic_method(
    "java/security/AccessController.doPrivileged(Ljava/security/PrivilegedExceptionAction;Ljava/security/AccessControlContext;)Ljava/lang/Object;",
    LessThanOrEqual(JAVA_11)
)]
pub async fn do_privileged_4<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let context = parameters.pop()?;
    let object = parameters.pop()?;
    run_action(&thread, object, Some(context), true).await
}

#[intrinsic_method(
    "java/security/AccessController.ensureMaterializedForStackWalk(Ljava/lang/Object;)V",
    Between(JAVA_17, JAVA_21)
)]
pub fn ensure_materialized_for_stack_walk<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _value = parameters.pop().ok();
    Ok(None)
}

async fn current_inherited_acc<T: Thread + 'static>(thread: &Arc<T>) -> Value {
    let current_thread = thread.java_object().await;
    if let Ok(obj) = current_thread.as_object_ref()
        && let Ok(acc) = obj.value("inheritedAccessControlContext")
        && !acc.is_null()
    {
        return acc;
    }
    Value::Object(None)
}

#[intrinsic_method(
    "java/security/AccessController.getInheritedAccessControlContext()Ljava/security/AccessControlContext;",
    LessThanOrEqual(JAVA_21)
)]
pub async fn get_inherited_access_control_context<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(current_inherited_acc(&thread).await))
}

#[intrinsic_method(
    "java/security/AccessController.getProtectionDomain(Ljava/lang/Class;)Ljava/security/ProtectionDomain;",
    Between(JAVA_17, JAVA_21)
)]
pub async fn get_protection_domain<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Some(caller) = parameters.pop_reference()? else {
        return Ok(Some(Value::Object(None)));
    };
    crate::java::lang::class::get_protection_domain_0(
        thread,
        Parameters::new(vec![Value::Object(Some(caller))]),
    )
    .await
}

fn push_unique_domain(domains: &mut Vec<Value>, pd: Value) {
    let Value::Object(Some(candidate)) = &pd else {
        return;
    };
    let already_present = domains.iter().any(|existing| {
        matches!(existing, Value::Object(Some(existing_obj)) if existing_obj.ptr_eq(candidate))
    });
    if !already_present {
        domains.push(pd);
    }
}

async fn construct_access_control_context<T: Thread + 'static>(
    thread: &Arc<T>,
    domains: Vec<Value>,
    is_privileged: bool,
    privileged_context: Option<Value>,
) -> Result<Value> {
    let vm = thread.vm()?;
    let context_array = if domains.is_empty() {
        Value::Object(None)
    } else {
        let pd_array_class = thread.class("[Ljava/security/ProtectionDomain;").await?;
        Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::try_from((pd_array_class, domains))?,
        )
        .await?
    };

    let acc_class = thread.class("java/security/AccessControlContext").await?;
    let mut acc = Object::new_in_async(vm.garbage_collector(), acc_class).await?;
    acc.set_value("context", context_array)?;
    acc.set_value("isPrivileged", Value::from(is_privileged))?;
    acc.set_value("isAuthorized", Value::from(true))?;
    acc.set_value(
        "privilegedContext",
        privileged_context.unwrap_or(Value::Object(None)),
    )?;
    Ok(Value::try_from_object_async(vm.garbage_collector(), acc).await?)
}

/// Returns the `AccessControlContext` for the current call stack, matching `HotSpot`'s
/// `JVM_GetStackAccessControlContext`.
#[intrinsic_method(
    "java/security/AccessController.getStackAccessControlContext()Ljava/security/AccessControlContext;",
    LessThanOrEqual(JAVA_21)
)]
pub async fn get_stack_access_control_context<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let stack = thread.access_control_stack()?;
    let mut domains = Vec::new();
    for class in &stack.classes {
        let pd = resolve_protection_domain_for_class(&thread, class).await?;
        push_unique_domain(&mut domains, pd);
    }
    if let Some(Value::Object(Some(caller_mirror))) = stack.privileged_caller_mirror
        && let Some(pd) = crate::java::lang::class::get_protection_domain_0(
            thread.clone(),
            Parameters::new(vec![Value::Object(Some(caller_mirror))]),
        )
        .await?
    {
        push_unique_domain(&mut domains, pd);
    }

    if domains.is_empty() {
        if stack.is_privileged && stack.privileged_context.is_none() {
            return Ok(Some(Value::Object(None)));
        }
        if !stack.is_privileged {
            let inherited = current_inherited_acc(&thread).await;
            if inherited.is_null() {
                return Ok(Some(Value::Object(None)));
            }
            let acc = construct_access_control_context(&thread, Vec::new(), false, None).await?;
            return Ok(Some(acc));
        }
    }

    let acc = construct_access_control_context(
        &thread,
        domains,
        stack.is_privileged,
        stack.privileged_context,
    )
    .await?;
    Ok(Some(acc))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_ensure_materialized_for_stack_walk() -> Result<()> {
        let (_vm, thread) = crate::test::java21_thread().await?;
        let result = ensure_materialized_for_stack_walk(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_inherited_access_control_context() -> Result<()> {
        let (_vm, thread) = crate::test::java21_thread().await?;
        let result = get_inherited_access_control_context(thread, Parameters::default()).await?;
        assert_eq!(Some(Value::Object(None)), result);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_protection_domain() -> Result<()> {
        let (_vm, thread) = crate::test::java21_thread().await?;
        let null_result =
            get_protection_domain(thread.clone(), Parameters::new(vec![Value::Object(None)]))
                .await?;
        assert_eq!(Some(Value::Object(None)), null_result);

        let object_class = thread
            .class("java.lang.Object")
            .await?
            .to_object(&thread)
            .await?;
        let boot_result =
            get_protection_domain(thread, Parameters::new(vec![object_class])).await?;
        assert_eq!(Some(Value::Object(None)), boot_result);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_stack_access_control_context() -> Result<()> {
        let (_vm, thread) = crate::test::java21_thread().await?;
        let result = get_stack_access_control_context(thread, Parameters::default()).await?;
        assert_eq!(result, Some(Value::Object(None)));
        Ok(())
    }
}
