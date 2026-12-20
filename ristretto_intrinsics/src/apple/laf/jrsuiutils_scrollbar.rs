use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method("apple/laf/JRSUIUtils$ScrollBar.shouldUseScrollToClick()Z", Any)]
pub fn should_use_scroll_to_click<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(true)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_should_use_scroll_to_click() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            should_use_scroll_to_click(thread, Parameters::default())?,
            Some(Value::from(true))
        );
        Ok(())
    }
}
