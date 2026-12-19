use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

/// Non-zero handle representing Aqua window background color (`#EEEEEE`).
const AQUA_WINDOW_BG_COLOR_HANDLE: i64 = 0xFF_EE_EE_EE;

#[intrinsic_method("com/apple/laf/AquaNativeResources.getWindowBackgroundColor()J", Any)]
pub fn get_window_background_color<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Long(AQUA_WINDOW_BG_COLOR_HANDLE)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_get_window_background_color() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            get_window_background_color(thread, Parameters::default())?,
            Some(Value::Long(AQUA_WINDOW_BG_COLOR_HANDLE))
        );
        Ok(())
    }
}
