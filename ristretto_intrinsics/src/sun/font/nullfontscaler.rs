use crate::sun::font::engine::NULL_SCALER_CONTEXT_HANDLE;
use crate::sun::font::strikecache;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method("sun/font/NullFontScaler.getGlyphImage(JI)J", Any)]
pub fn get_glyph_image<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _glyph_code = parameters.pop_int()?;
    let _p_scaler_context = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let ptr = strikecache::invisible_glyph_pointer(vm.as_ref())?;
    Ok(Some(Value::Long(ptr)))
}

#[intrinsic_method("sun/font/NullFontScaler.getNullScalerContext()J", Any)]
pub fn get_null_scaler_context<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Long(NULL_SCALER_CONTEXT_HANDLE)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_get_glyph_image() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_glyph_image(thread, Parameters::new(vec![Value::Long(0), Value::Int(0)]))?;
        assert!(matches!(result, Some(Value::Long(ptr)) if ptr != 0));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_null_scaler_context() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_null_scaler_context(thread, Parameters::default())?;
        assert_eq!(result, Some(Value::Long(NULL_SCALER_CONTEXT_HANDLE)));
        Ok(())
    }
}
