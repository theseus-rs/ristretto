use crate::sun::font::engine::FontEngine;
use ahash::AHashSet;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaObject;
use ristretto_types::{Parameters, Result, Thread, VM};
use std::path::Path;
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
pub async fn load_native_dir_fonts<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let font_path_val = parameters.pop()?;
    let Ok(this) = parameters.pop() else {
        return Ok(None);
    };
    if font_path_val.is_null() || this.is_null() {
        return Ok(None);
    }
    let font_path = font_path_val.as_string()?;
    let vm = thread.vm()?;
    let engine = FontEngine::for_vm(vm.as_ref())?;
    let faces = engine.register_extra_font_file(Path::new(&font_path));
    if faces.is_empty() {
        return Ok(None);
    }
    let class = thread.class("sun/font/CFontManager").await?;
    let register_font =
        class.try_get_method("registerFont", "(Ljava/lang/String;Ljava/lang/String;)V")?;
    let mut seen = AHashSet::new();
    for face in faces {
        if face.family_name.starts_with('.') || face.full_name.starts_with('.') {
            continue;
        }
        if !seen.insert((face.full_name.clone(), face.family_name.clone())) {
            continue;
        }
        let font_name_obj = face.full_name.as_str().to_object(&thread).await?;
        let family_name_obj = face.family_name.as_str().to_object(&thread).await?;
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

#[intrinsic_method("sun/font/CFontManager.loadNativeFonts()V", Any)]
pub async fn load_native_fonts<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Ok(this) = parameters.pop() else {
        return Ok(None);
    };
    if this.is_null() {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let engine = FontEngine::for_vm(vm.as_ref())?;
    let catalog = engine.os_catalog(Some(vm.java_home()));

    let class = thread.class("sun/font/CFontManager").await?;
    let register_font =
        class.try_get_method("registerFont", "(Ljava/lang/String;Ljava/lang/String;)V")?;

    let mut seen = AHashSet::new();
    let mut to_register: Vec<(String, String)> = Vec::new();

    for face in &catalog.faces {
        if face.family_name.starts_with('.') || face.full_name.starts_with('.') {
            continue;
        }
        let key = (
            face.full_name.to_ascii_lowercase(),
            face.family_name.to_ascii_lowercase(),
        );
        if seen.insert(key) {
            to_register.push((face.full_name.clone(), face.family_name.clone()));
        }
    }

    // Ensure logical base fonts expected by CFontManager.setupLogicalFonts are always registered.
    for &(font_name, family_name) in MACOS_LOGICAL_BASE_FONTS {
        let key = (
            font_name.to_ascii_lowercase(),
            family_name.to_ascii_lowercase(),
        );
        if seen.insert(key) {
            to_register.push((font_name.to_string(), family_name.to_string()));
        }
    }

    for (font_name, family_name) in to_register {
        let font_name_obj = font_name.as_str().to_object(&thread).await?;
        let family_name_obj = family_name.as_str().to_object(&thread).await?;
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
        let result =
            load_native_dir_fonts(thread, Parameters::new(vec![Value::Object(None)])).await?;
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
