use ristretto_classfile::JAVA_21;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method("jdk/internal/vm/Continuation.doYield()I", GreaterThanOrEqual(JAVA_21))]
pub fn do_yield<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let pinned_reason = thread.continuation_do_yield()?;
    Ok(Some(Value::Int(pinned_reason)))
}

#[intrinsic_method(
    "jdk/internal/vm/Continuation.enterSpecial(Ljdk/internal/vm/Continuation;ZZ)V",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn enter_special<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let is_virtual_thread = parameters.pop_bool()?;
    let is_continue = parameters.pop_bool()?;
    let continuation = parameters.pop()?;
    thread
        .continuation_enter_special(continuation, is_continue, is_virtual_thread)
        .await?;
    Ok(None)
}

#[intrinsic_method(
    "jdk/internal/vm/Continuation.isPinned0(Ljdk/internal/vm/ContinuationScope;)I",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn is_pinned_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let scope = parameters.pop()?;
    let reason = thread.continuation_is_pinned(&scope);
    Ok(Some(Value::Int(reason)))
}

#[intrinsic_method("jdk/internal/vm/Continuation.pin()V", GreaterThanOrEqual(JAVA_21))]
pub fn pin<T: Thread + 'static>(thread: Arc<T>, _parameters: Parameters) -> Result<Option<Value>> {
    thread.continuation_pin()?;
    Ok(None)
}

#[intrinsic_method(
    "jdk/internal/vm/Continuation.registerNatives()V",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn register_natives<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method("jdk/internal/vm/Continuation.unpin()V", GreaterThanOrEqual(JAVA_21))]
pub fn unpin<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    thread.continuation_unpin()?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_do_yield() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = do_yield(thread, Parameters::default());
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_enter_special() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = enter_special(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::from(false),
                Value::from(false),
            ]),
        )
        .await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_is_pinned_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = is_pinned_0(thread, Parameters::new(vec![Value::Object(None)]))?;
        assert_eq!(result, Some(Value::Int(0)));
        Ok(())
    }

    #[tokio::test]
    async fn test_pin_and_unpin() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(pin(thread.clone(), Parameters::default())?, None);
        assert_eq!(unpin(thread.clone(), Parameters::default())?, None);
        // Unpinning outside a mounted continuation is a no-op (matching HotSpot).
        assert_eq!(unpin(thread, Parameters::default())?, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_register_natives() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = register_natives(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }
}
