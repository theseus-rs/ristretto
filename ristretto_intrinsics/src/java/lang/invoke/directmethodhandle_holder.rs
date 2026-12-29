//! Intrinsic methods for `java/lang/invoke/DirectMethodHandle$Holder`.
//!
//! These methods are used for dynamic method invocation in the JVM.

use super::methodhandle::dispatch_holder_method;
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

/// Dispatches a `DirectMethodHandle$Holder` synthetic method through the `LambdaForm` /
/// `MethodHandle` runtime dispatcher.
///
/// Accepts both signature-polymorphic argument lists (`[mh, arg0, ...]`) and a single
/// `Object[]` argument matching the declared `([Ljava/lang/Object;)Ljava/lang/Object;` descriptor.
async fn holder_method_stub<T: Thread + 'static>(
    thread: Arc<T>,
    method_name: &str,
    parameters: Parameters,
) -> Result<Option<Value>> {
    let mut arguments: Vec<Value> = parameters.into_vec();
    let unwrapped = if arguments.len() == 1
        && let Some(first) = arguments.first()
        && let Ok((class, elements)) = first.as_class_vec_ref()
        && class.name() == "[Ljava/lang/Object;"
    {
        Some(elements)
    } else {
        None
    };
    if let Some(unwrapped) = unwrapped {
        arguments = unwrapped;
    }
    let result = dispatch_holder_method(thread, method_name, arguments).await?;
    Ok(Some(result))
}

#[intrinsic_method(
    "java/lang/invoke/DirectMethodHandle$Holder.getReference([Ljava/lang/Object;)Ljava/lang/Object;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_reference<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    holder_method_stub(thread, "getReference", parameters).await
}

#[intrinsic_method(
    "java/lang/invoke/DirectMethodHandle$Holder.invokeInterface([Ljava/lang/Object;)Ljava/lang/Object;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn invoke_interface<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    holder_method_stub(thread, "invokeInterface", parameters).await
}

#[intrinsic_method(
    "java/lang/invoke/DirectMethodHandle$Holder.invokeSpecial([Ljava/lang/Object;)Ljava/lang/Object;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn invoke_special<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    holder_method_stub(thread, "invokeSpecial", parameters).await
}

#[intrinsic_method(
    "java/lang/invoke/DirectMethodHandle$Holder.invokeStatic([Ljava/lang/Object;)Ljava/lang/Object;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn invoke_static<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    holder_method_stub(thread, "invokeStatic", parameters).await
}

#[intrinsic_method(
    "java/lang/invoke/DirectMethodHandle$Holder.invokeVirtual([Ljava/lang/Object;)Ljava/lang/Object;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn invoke_virtual<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    holder_method_stub(thread, "invokeVirtual", parameters).await
}

pub use get_reference as get_reference_ge_v11;

pub use invoke_interface as invoke_interface_ge_v11;

pub use invoke_special as invoke_special_ge_v11;

pub use invoke_static as invoke_static_ge_v11;

pub use invoke_virtual as invoke_virtual_ge_v11;

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_types::Error;

    #[tokio::test]
    async fn test_get_reference_requires_method_handle() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_reference(thread, Parameters::default()).await;
        assert!(matches!(result, Err(Error::InternalError(_))));
    }

    #[tokio::test]
    async fn test_invoke_interface_requires_method_handle() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = invoke_interface(thread, Parameters::default()).await;
        assert!(matches!(result, Err(Error::InternalError(_))));
    }

    #[tokio::test]
    async fn test_invoke_special_requires_method_handle() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = invoke_special(thread, Parameters::default()).await;
        assert!(matches!(result, Err(Error::InternalError(_))));
    }

    #[tokio::test]
    async fn test_invoke_static_requires_method_handle() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = invoke_static(thread, Parameters::default()).await;
        assert!(matches!(result, Err(Error::InternalError(_))));
    }

    #[tokio::test]
    async fn test_invoke_virtual_requires_method_handle() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = invoke_virtual(thread, Parameters::default()).await;
        assert!(matches!(result, Err(Error::InternalError(_))));
    }

    #[tokio::test]
    async fn test_holder_method_stub_unwraps_object_array() -> Result<()> {
        use ristretto_classloader::Reference;
        use ristretto_types::{JavaObject, VM};
        let (vm, thread) = crate::test::thread().await?;
        let obj_arr_cls = thread.class("[Ljava/lang/Object;").await?;
        let int_cls = thread.class("int").await?.to_object(&thread).await?;
        let boxed = thread
            .object("java/lang/Integer", "I", &[Value::Int(42)])
            .await?;
        let const_mh = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "constant(Ljava/lang/Class;Ljava/lang/Object;)Ljava/lang/invoke/MethodHandle;",
                &[int_cls, boxed.clone()],
            )
            .await?;
        let arr = Value::new_object(
            vm.garbage_collector(),
            Reference::try_from((obj_arr_cls, vec![const_mh]))?,
        );
        let res = invoke_static(thread.clone(), Parameters::new(vec![arr]))
            .await?
            .expect("result");
        assert_eq!(res, Value::Int(42));
        let non_array = invoke_static(thread, Parameters::new(vec![boxed])).await;
        assert!(non_array.is_err());
        Ok(())
    }
}
