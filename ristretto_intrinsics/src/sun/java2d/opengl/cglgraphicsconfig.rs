use crate::sun::java2d::pipe::buffered_pipeline::{
    MAX_TEXTURE_SIZE, SOFTWARE_OGL_CAPS, create_config_info,
};
use ristretto_classfile::VersionSpecification::{Any, GreaterThanOrEqual, LessThanOrEqual};
use ristretto_classfile::{JAVA_11, JAVA_17};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method(
    "sun/java2d/opengl/CGLGraphicsConfig.getCGLConfigInfo()J",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn get_cgl_config_info_0<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let info = create_config_info(vm.as_ref())?;
    Ok(Some(Value::Long(info)))
}

#[intrinsic_method(
    "sun/java2d/opengl/CGLGraphicsConfig.getCGLConfigInfo(III)J",
    LessThanOrEqual(JAVA_11)
)]
pub fn get_cgl_config_info_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _swap_interval = parameters.pop_int()?;
    let _pixfmt = parameters.pop_int()?;
    let _display_id = parameters.pop_int()?;
    let vm = thread.vm()?;
    let info = create_config_info(vm.as_ref())?;
    Ok(Some(Value::Long(info)))
}

#[intrinsic_method("sun/java2d/opengl/CGLGraphicsConfig.getOGLCapabilities(J)I", Any)]
pub fn get_ogl_capabilities<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _config_info = parameters.pop_long()?;
    Ok(Some(Value::Int(SOFTWARE_OGL_CAPS)))
}

#[intrinsic_method("sun/java2d/opengl/CGLGraphicsConfig.initCGL()Z", Any)]
pub fn init_cgl<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(true)))
}

#[intrinsic_method("sun/java2d/opengl/CGLGraphicsConfig.nativeGetMaxTextureSize()I", Any)]
pub fn native_get_max_texture_size<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Int(MAX_TEXTURE_SIZE)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_get_cgl_config_info_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let Some(Value::Long(info)) = get_cgl_config_info_0(thread, Parameters::default())? else {
            panic!("expected config info handle");
        };
        assert_ne!(info, 0);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_cgl_config_info_1() -> Result<()> {
        let (_vm, thread) = crate::test::java11_thread().await?;
        let Some(Value::Long(info)) = get_cgl_config_info_1(
            thread,
            Parameters::new(vec![Value::Int(1), Value::Int(0), Value::Int(0)]),
        )?
        else {
            panic!("expected config info handle");
        };
        assert_ne!(info, 0);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_ogl_capabilities() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            get_ogl_capabilities(thread, Parameters::new(vec![Value::Long(1)]))?,
            Some(Value::Int(SOFTWARE_OGL_CAPS))
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_init_cgl() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            init_cgl(thread, Parameters::default())?,
            Some(Value::from(true))
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_native_get_max_texture_size() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            native_get_max_texture_size(thread, Parameters::default())?,
            Some(Value::Int(MAX_TEXTURE_SIZE))
        );
        Ok(())
    }
}
