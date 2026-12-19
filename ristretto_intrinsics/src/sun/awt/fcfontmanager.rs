use crate::sun::font::fontconfigmanager::discover_font_dirs;
use ristretto_classfile::JAVA_8;
#[cfg(any(target_os = "linux", target_family = "wasm"))]
use ristretto_classfile::JAVA_11;
#[cfg(any(target_os = "linux", target_family = "wasm"))]
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaObject;
use ristretto_types::Thread;
use ristretto_types::VM;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

async fn font_path_native<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _is_x11_ge = parameters.pop_bool()?;
    let _no_type1_fonts = parameters.pop_bool()?;
    let vm = thread.vm()?;
    let dirs = discover_font_dirs(vm.java_home());
    let joined = dirs
        .iter()
        .map(|dir| dir.to_string_lossy())
        .collect::<Vec<_>>()
        .join(":");
    let path = joined.to_object(&thread).await?;
    Ok(Some(path))
}

#[intrinsic_method(
    "sun/awt/FcFontManager.getFontPathNative(ZZ)Ljava/lang/String;",
    LessThanOrEqual(JAVA_8)
)]
pub async fn get_font_path_native<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    font_path_native(thread, parameters).await
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/awt/FcFontManager.getFontPathNative(ZZ)Ljava/lang/String;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_font_path_native_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    font_path_native(thread, parameters).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_get_font_path_native() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = get_font_path_native(
            thread,
            Parameters::new(vec![Value::from(false), Value::from(false)]),
        )
        .await?;
        assert!(result.is_some());
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_get_font_path_native_linux_ge_v11() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_font_path_native_linux_ge_v11(
            thread,
            Parameters::new(vec![Value::from(false), Value::from(false)]),
        )
        .await?;
        assert!(result.is_some());
        Ok(())
    }
}
