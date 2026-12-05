use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method("sun/awt/SunToolkit.closeSplashScreen()V", Any)]
pub fn close_splash_screen<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_close_splash_screen() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = close_splash_screen(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }
}
