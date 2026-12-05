use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method("sun/java2d/windows/WindowsFlags.initNativeFlags()Z", Any)]
pub fn init_native_flags<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(true)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_init_native_flags() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = init_native_flags(thread, Parameters::default())?;
        assert_eq!(result, Some(Value::from(true)));
        Ok(())
    }
}
