use ristretto_classfile::JAVA_21;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::VM;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method(
    "java/lang/ref/Finalizer.isFinalizationEnabled()Z",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn is_finalization_enabled<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let enabled = thread.vm()?.finalization_enabled();
    Ok(Some(Value::from(enabled)))
}

#[intrinsic_method(
    "java/lang/ref/Finalizer.reportComplete(Ljava/lang/Object;)V",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn report_complete<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_is_finalization_enabled() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = is_finalization_enabled(thread, Parameters::default())?;
        assert_eq!(Some(Value::from(true)), result);
        Ok(())
    }

    #[tokio::test]
    async fn test_report_complete() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = report_complete(thread, Parameters::default())?;
        assert_eq!(None, result);
        Ok(())
    }
}
