use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method("sun/lwawt/macosx/CPrinterPageDialog.showDialog()Z", Any)]
pub fn show_dialog<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    Ok(Some(Value::from(false)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_show_dialog() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            show_dialog(thread, Parameters::default())?,
            Some(Value::from(false))
        );
        Ok(())
    }
}
