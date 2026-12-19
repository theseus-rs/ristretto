use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method("java/awt/Insets.initIDs()V", Any)]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_init_ids() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = init_ids(thread.clone(), Parameters::default())?;
        assert_eq!(result, None);
        #[cfg(not(target_family = "wasm"))]
        {
            let insets = thread
                .object(
                    "java/awt/Insets",
                    "IIII",
                    &[Value::Int(1), Value::Int(2), Value::Int(3), Value::Int(4)],
                )
                .await?;
            assert!(!insets.is_null());
        }
        Ok(())
    }
}
