use ristretto_classfile::JAVA_21;
use ristretto_classfile::VersionSpecification::{Any, LessThanOrEqual};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method(
    "sun/font/FileFontStrike._getGlyphImageFromWindows(Ljava/lang/String;IIIZI)J",
    Any
)]
pub fn get_glyph_image_from_windows<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _font_data_size = parameters.pop_int()?;
    let _use_fractional_metrics = parameters.pop_bool()?;
    let _glyph_code = parameters.pop_int()?;
    let _size = parameters.pop_int()?;
    let _style = parameters.pop_int()?;
    let _family = parameters.pop()?;
    let _this = parameters.pop().ok();
    // Returning 0 causes FileFontStrike.getGlyphImageFromWindows to delegate to
    // FileFont.getGlyphImage -> FreetypeFontScaler.getGlyphImageNative.
    Ok(Some(Value::Long(0)))
}

#[intrinsic_method("sun/font/FileFontStrike.initNative()Z", LessThanOrEqual(JAVA_21))]
pub fn init_native<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    // Disable legacy Windows GDI bitmap path so Windows uses FreetypeFontScaler consistently.
    Ok(Some(Value::from(false)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_get_glyph_image_from_windows() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_glyph_image_from_windows(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::from(false),
                Value::Int(0),
            ]),
        )?;
        assert_eq!(result, Some(Value::Long(0)));
        Ok(())
    }

    #[tokio::test]
    async fn test_init_native() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = init_native(thread, Parameters::default())?;
        assert_eq!(result, Some(Value::from(false)));
        Ok(())
    }
}
