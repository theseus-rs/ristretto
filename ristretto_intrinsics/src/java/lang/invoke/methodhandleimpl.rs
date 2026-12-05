use crate::java::lang::class::get_class_name;
use ristretto_classfile::JAVA_8;
use ristretto_classfile::VersionSpecification::GreaterThan;
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::{Error, Parameters, Result, Thread, VM};
use std::sync::Arc;

/// The generated try-finally form passes the return type's zero value to cleanup
/// when the target throws. The Java fallback passes null even for primitive returns.
#[intrinsic_method(
    "java/lang/invoke/MethodHandleImpl.tryFinally(Ljava/lang/invoke/MethodHandle;Ljava/lang/invoke/MethodHandle;[Ljava/lang/Object;)Ljava/lang/Object;",
    GreaterThan(JAVA_8)
)]
pub async fn try_finally<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    const INVOKE: &str = "invokeWithArguments([Ljava/lang/Object;)Ljava/lang/Object;";
    const HANDLE: &str = "java/lang/invoke/MethodHandle";
    const WRAPPER: &str = "sun/invoke/util/Wrapper";
    let arguments = parameters.pop()?;
    let cleanup = parameters.pop()?;
    let target = parameters.pop()?;
    let method_type = target.as_object_ref()?.value("type")?;
    let return_type = method_type.as_object_ref()?.value("rtype")?;
    let has_result = {
        let mirror = return_type.as_object_ref()?;
        get_class_name(&mirror)? != "void"
    };
    let (thrown, result) = match thread
        .try_invoke(HANDLE, INVOKE, &[target, arguments.clone()])
        .await
    {
        Ok(result) => (None, result),
        Err(Error::Throwable(thrown)) => {
            let zero = if has_result {
                let wrapper = thread
                    .try_invoke(
                        WRAPPER,
                        "forBasicType(Ljava/lang/Class;)Lsun/invoke/util/Wrapper;",
                        &[return_type],
                    )
                    .await?;
                thread
                    .try_invoke(WRAPPER, "zero()Ljava/lang/Object;", &[wrapper])
                    .await?
            } else {
                Value::Object(None)
            };
            (Some(thrown), zero)
        }
        Err(error) => return Err(error),
    };

    let mut cleanup_arguments = vec![thrown.clone().unwrap_or(Value::Object(None))];
    if has_result {
        cleanup_arguments.push(result);
    }
    cleanup_arguments.extend(arguments.as_class_vec_ref()?.1);
    let object_array = thread.class("[Ljava/lang/Object;").await?;
    let arguments = Value::try_new_object_async(
        thread.vm()?.garbage_collector(),
        Reference::try_from((object_array, cleanup_arguments))?,
    )
    .await?;
    let result = thread
        .try_invoke(HANDLE, INVOKE, &[cleanup, arguments])
        .await?;
    match thrown {
        Some(thrown) => Err(Error::Throwable(thrown)),
        None => Ok(Some(result)),
    }
}
