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

    let mut cleanup_arguments = vec![thrown.clone().unwrap_or_else(Value::null)];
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

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_types::JavaObject;

    #[tokio::test]
    async fn test_try_finally_value_normal_and_exception() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let int_cls = thread.class("int").await?.to_object(&thread).await?;
        let throwable_cls = thread
            .class("java/lang/Throwable")
            .await?
            .to_object(&thread)
            .await?;
        let re_cls = thread
            .class("java/lang/RuntimeException")
            .await?
            .to_object(&thread)
            .await?;
        let cls_arr = thread.class("[Ljava/lang/Class;").await?;
        let obj_arr = thread.class("[Ljava/lang/Object;").await?;
        let mh_cls = "java/lang/invoke/MethodHandles";
        let drop_sig = "dropArguments(Ljava/lang/invoke/MethodHandle;I[Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;";

        let id_int = thread
            .try_invoke(
                mh_cls,
                "identity(Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
                std::slice::from_ref(&int_cls),
            )
            .await?;
        let cleanup_int = thread
            .try_invoke(
                mh_cls,
                drop_sig,
                &[
                    id_int.clone(),
                    Value::Int(0),
                    Value::new_object(
                        gc,
                        Reference::try_from((cls_arr.clone(), vec![throwable_cls]))?,
                    ),
                ],
            )
            .await?;
        let cleanup_ok = thread
            .try_invoke(
                mh_cls,
                drop_sig,
                &[
                    cleanup_int.clone(),
                    Value::Int(2),
                    Value::new_object(
                        gc,
                        Reference::try_from((cls_arr.clone(), vec![int_cls.clone()]))?,
                    ),
                ],
            )
            .await?;

        let arg42 = thread
            .object("java/lang/Integer", "I", &[Value::Int(42)])
            .await?;
        let args = Value::new_object(gc, Reference::try_from((obj_arr.clone(), vec![arg42]))?);
        let res = try_finally(
            thread.clone(),
            Parameters::new(vec![id_int, cleanup_ok, args]),
        )
        .await?
        .expect("result");
        assert_eq!(res.as_i32()?, 42);

        let throw_int = thread
            .try_invoke(
                mh_cls,
                "throwException(Ljava/lang/Class;Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
                &[int_cls, re_cls.clone()],
            )
            .await?;
        let cleanup_ex = thread
            .try_invoke(
                mh_cls,
                drop_sig,
                &[
                    cleanup_int,
                    Value::Int(2),
                    Value::new_object(gc, Reference::try_from((cls_arr, vec![re_cls]))?),
                ],
            )
            .await?;
        let ex = thread
            .object(
                "java/lang/RuntimeException",
                "Ljava/lang/String;",
                &["boom".to_object(&thread).await?],
            )
            .await?;
        let ex_args = Value::new_object(gc, Reference::try_from((obj_arr, vec![ex]))?);
        assert!(matches!(
            try_finally(
                thread,
                Parameters::new(vec![throw_int, cleanup_ex, ex_args])
            )
            .await,
            Err(Error::Throwable(_))
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_try_finally_void_normal_exception_and_error() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let void_cls = thread.class("void").await?.to_object(&thread).await?;
        let throwable_cls = thread
            .class("java/lang/Throwable")
            .await?
            .to_object(&thread)
            .await?;
        let re_cls = thread
            .class("java/lang/RuntimeException")
            .await?
            .to_object(&thread)
            .await?;
        let cls_arr = thread.class("[Ljava/lang/Class;").await?;
        let obj_arr = thread.class("[Ljava/lang/Object;").await?;

        // Void target normal path
        let void_noop = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "zero(Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
                std::slice::from_ref(&void_cls),
            )
            .await?;
        let void_cleanup = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "dropArguments(Ljava/lang/invoke/MethodHandle;I[Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
                &[
                    void_noop.clone(),
                    Value::Int(0),
                    Value::new_object(gc, Reference::try_from((cls_arr.clone(), vec![throwable_cls]))?),
                ],
            )
            .await?;
        let empty_args = Value::new_object(
            gc,
            Reference::try_from((obj_arr.clone(), Vec::<Value>::new()))?,
        );
        let ok = try_finally(
            thread.clone(),
            Parameters::new(vec![void_noop, void_cleanup.clone(), empty_args]),
        )
        .await?
        .expect("void result");
        assert!(ok.is_null());

        // Void target throwing exception path
        let throw_void = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "throwException(Ljava/lang/Class;Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
                &[void_cls, re_cls.clone()],
            )
            .await?;
        let void_cleanup_re = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "dropArguments(Ljava/lang/invoke/MethodHandle;I[Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
                &[
                    void_cleanup,
                    Value::Int(1),
                    Value::new_object(gc, Reference::try_from((cls_arr, vec![re_cls]))?),
                ],
            )
            .await?;
        let ex = thread
            .object("java/lang/RuntimeException", "", &[] as &[Value])
            .await?;
        let ex_args = Value::new_object(gc, Reference::try_from((obj_arr, vec![ex]))?);
        assert!(matches!(
            try_finally(
                thread.clone(),
                Parameters::new(vec![throw_void, void_cleanup_re, ex_args])
            )
            .await,
            Err(Error::Throwable(_))
        ));

        // Empty parameters -> error
        assert!(try_finally(thread, Parameters::default()).await.is_err());
        Ok(())
    }
}
