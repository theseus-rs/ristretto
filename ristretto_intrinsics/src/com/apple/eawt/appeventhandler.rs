use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method("com/apple/eawt/_AppEventHandler.nativeOpenCocoaAboutWindow()V", Any)]
pub fn native_open_cocoa_about_window<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method(
    "com/apple/eawt/_AppEventHandler.nativeRegisterForNotification(I)V",
    Any
)]
pub fn native_register_for_notification<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _notification = parameters.pop_int()?;
    Ok(None)
}

#[intrinsic_method(
    "com/apple/eawt/_AppEventHandler.nativeReplyToAppShouldTerminate(Z)V",
    Any
)]
pub fn native_reply_to_app_should_terminate<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _should_terminate = parameters.pop_bool()?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_app_event_handler() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            native_open_cocoa_about_window(thread.clone(), Parameters::default())?,
            None
        );
        assert_eq!(
            native_register_for_notification(thread.clone(), Parameters::new(vec![Value::Int(0)]))?,
            None
        );
        assert_eq!(
            native_reply_to_app_should_terminate(thread, Parameters::new(vec![Value::from(true)]),)?,
            None
        );
        Ok(())
    }
}
