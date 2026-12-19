use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method("sun/awt/windows/WDefaultFontCharset.canConvert(C)Z", Any)]
pub fn can_convert<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let ch = parameters.pop_int()?;
    let _this = parameters.pop().ok();
    Ok(Some(Value::from((0..=0xFFFF).contains(&ch))))
}

#[intrinsic_method("sun/awt/windows/WDefaultFontCharset.initIDs()V", Any)]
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
    async fn test_wdefaultfontcharset_methods() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(init_ids(thread.clone(), Parameters::default())?, None);
        assert_eq!(
            can_convert(thread, Parameters::new(vec![Value::Int(i32::from(b'A'))]))?,
            Some(Value::from(true))
        );
        Ok(())
    }
}
