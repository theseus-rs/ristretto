use crate::sun::awt::windows::wtoolkit::run_secondary_event_loop;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method(
    "sun/awt/windows/WToolkitThreadBlockedHandler.startSecondaryEventLoop()V",
    Any
)]
pub async fn start_secondary_event_loop<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    run_secondary_event_loop(&thread).await?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_start_secondary_event_loop() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = start_secondary_event_loop(thread, Parameters::default()).await?;
        assert_eq!(result, None);
        Ok(())
    }
}
