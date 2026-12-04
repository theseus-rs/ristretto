use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaObject;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

/// Core logical base font families expected by `CFontManager.setupLogicalFonts`.
const MACOS_LOGICAL_BASE_FONTS: &[(&str, &str)] = &[
    ("Lucida Grande", "Lucida Grande"),
    ("Lucida Grande Bold", "Lucida Grande"),
    ("Times", "Times"),
    ("Times Bold", "Times"),
    ("Times New Roman", "Times New Roman"),
    ("Times New Roman Bold", "Times New Roman"),
    ("Menlo Regular", "Menlo"),
    ("Menlo Bold", "Menlo"),
    ("Courier", "Courier"),
    ("Courier Bold", "Courier"),
    ("Helvetica", "Helvetica"),
    ("Helvetica Bold", "Helvetica"),
];

#[intrinsic_method("sun/font/CFontManager.loadNativeDirFonts(Ljava/lang/String;)V", Any)]
pub fn load_native_dir_fonts<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _filename = parameters.pop_reference()?;
    let _this = parameters.pop().ok();
    Ok(None)
}

#[intrinsic_method("sun/font/CFontManager.loadNativeFonts()V", Any)]
pub async fn load_native_fonts<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Ok(this) = parameters.pop() else {
        return Ok(None);
    };
    let class = thread.class("sun/font/CFontManager").await?;
    let register_font =
        class.try_get_method("registerFont", "(Ljava/lang/String;Ljava/lang/String;)V")?;
    for &(font_name, family_name) in MACOS_LOGICAL_BASE_FONTS {
        let font_name_obj = font_name.to_object(&thread).await?;
        let family_name_obj = family_name.to_object(&thread).await?;
        thread
            .execute(
                &class,
                &register_font,
                &[this.clone(), font_name_obj, family_name_obj],
            )
            .await?;
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_load_native_dir_fonts() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = load_native_dir_fonts(thread, Parameters::new(vec![Value::Object(None)]))?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_load_native_fonts() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = load_native_fonts(thread, Parameters::default()).await?;
        assert_eq!(result, None);
        Ok(())
    }
}
