use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaObject;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::env;
use std::path::PathBuf;
use std::sync::Arc;

#[intrinsic_method(
    "sun/awt/Win32FontManager.deRegisterFontWithPlatform(Ljava/lang/String;)V",
    Any
)]
pub fn de_register_font_with_platform<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _font_name = parameters.pop_reference()?;
    Ok(None)
}

#[intrinsic_method("sun/awt/Win32FontManager.getEUDCFontFile()Ljava/lang/String;", Any)]
pub fn get_eudcfont_file<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Object(None)))
}

#[intrinsic_method("sun/awt/Win32FontManager.getFontPath(Z)Ljava/lang/String;", Any)]
pub async fn get_font_path<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _no_type1 = parameters.pop_bool()?;
    let _this = parameters.pop().ok();
    let system_root = env::var("SystemRoot")
        .or_else(|_| env::var("WINDIR"))
        .unwrap_or_else(|_| "C:\\Windows".to_string());
    let fonts_dir = PathBuf::from(system_root).join("Fonts");
    let path = fonts_dir
        .to_string_lossy()
        .as_ref()
        .to_object(&thread)
        .await?;
    Ok(Some(path))
}

#[intrinsic_method(
    "sun/awt/Win32FontManager.populateFontFileNameMap0(Ljava/util/HashMap;Ljava/util/HashMap;Ljava/util/HashMap;Ljava/util/Locale;)V",
    Any
)]
pub fn populate_font_file_name_map0<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _locale = parameters.pop_reference()?;
    let _family_to_font_list_map = parameters.pop_reference()?;
    let _font_to_family_map = parameters.pop_reference()?;
    let _font_to_file_map = parameters.pop_reference()?;
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/Win32FontManager.registerFontWithPlatform(Ljava/lang/String;)V",
    Any
)]
pub fn register_font_with_platform<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _font_name = parameters.pop_reference()?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_de_register_font_with_platform() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result =
            de_register_font_with_platform(thread, Parameters::new(vec![Value::Object(None)]))?;
        assert_eq!(result, None);
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_get_eudcfont_file() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_eudcfont_file(thread, Parameters::default())?;
        assert_eq!(result, Some(Value::Object(None)));
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_get_font_path() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_font_path(thread, Parameters::new(vec![Value::from(false)])).await?;
        assert!(result.is_some());
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_populate_font_file_name_map0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = populate_font_file_name_map0(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
            ]),
        )?;
        assert_eq!(result, None);
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_register_font_with_platform() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result =
            register_font_with_platform(thread, Parameters::new(vec![Value::Object(None)]))?;
        assert_eq!(result, None);
        Ok(())
    }
}
