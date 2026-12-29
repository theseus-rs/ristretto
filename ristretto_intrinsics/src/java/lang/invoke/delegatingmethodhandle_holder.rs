//! Intrinsic methods for `java/lang/invoke/DelegatingMethodHandle$Holder`.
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

/// Helper function for holder method implementations.
/// Dispatches the method call through the `LambdaForm` interpreter.
async fn holder_method_stub<T: Thread + 'static>(
    thread: Arc<T>,
    method_name: &str,
    parameters: Parameters,
) -> Result<Option<Value>> {
    let arguments: Vec<Value> = parameters.into_vec();
    let result = dispatch_holder_method(thread, method_name, arguments).await?;
    Ok(Some(result))
}

#[intrinsic_method(
    "java/lang/invoke/DelegatingMethodHandle$Holder.delegate([Ljava/lang/Object;)Ljava/lang/Object;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn delegate<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    holder_method_stub(thread, "delegate", parameters).await
}

#[intrinsic_method(
    "java/lang/invoke/DelegatingMethodHandle$Holder.reinvoke_L([Ljava/lang/Object;)Ljava/lang/Object;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn reinvoke_l<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    holder_method_stub(thread, "reinvoke_L", parameters).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_types::Error;

    #[tokio::test]
    async fn test_delegate_requires_method_handle() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = delegate(thread, Parameters::default()).await;
        // With no arguments, dispatch_holder_method should return an error
        assert!(matches!(result, Err(Error::InternalError(_))));
    }

    #[tokio::test]
    async fn test_reinvoke_l_requires_method_handle() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = reinvoke_l(thread.clone(), Parameters::default()).await;
        // With no arguments, dispatch_holder_method should return an error
        assert!(matches!(result, Err(Error::InternalError(_))));
        let ok = delegate(thread, Parameters::new(vec![Value::Int(11)]))
            .await
            .expect("ok");
        assert_eq!(ok, Some(Value::Int(11)));
    }
}
