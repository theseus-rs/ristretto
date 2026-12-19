use crate::sun::java2d::pipe::buffered_pipeline::{MAX_TEXTURE_SIZE, create_config_info};
use ristretto_classfile::VersionSpecification::{Between, GreaterThanOrEqual};
use ristretto_classfile::{JAVA_17, JAVA_21};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method(
    "sun/java2d/metal/MTLGraphicsConfig.getMTLConfigInfo(ILjava/lang/String;)J",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn get_mtl_config_info<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _mtl_shaders_lib = parameters.pop_reference()?;
    let _display_id = parameters.pop_int()?;
    let vm = thread.vm()?;
    let info = create_config_info(vm.as_ref())?;
    Ok(Some(Value::Long(info)))
}

#[intrinsic_method(
    "sun/java2d/metal/MTLGraphicsConfig.isMetalFrameworkAvailable()Z",
    Between(JAVA_17, JAVA_21)
)]
pub fn is_metal_framework_available<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(true)))
}

#[intrinsic_method(
    "sun/java2d/metal/MTLGraphicsConfig.nativeGetMaxTextureSize()I",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn native_get_max_texture_size<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Int(MAX_TEXTURE_SIZE)))
}

#[intrinsic_method(
    "sun/java2d/metal/MTLGraphicsConfig.tryLoadMetalLibrary(ILjava/lang/String;)Z",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn try_load_metal_library<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _shaders_lib_name = parameters.pop_reference()?;
    let _display_id = parameters.pop_int()?;
    Ok(Some(Value::from(true)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_get_mtl_config_info() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let Some(Value::Long(info)) = get_mtl_config_info(
            thread,
            Parameters::new(vec![Value::Int(0), Value::Object(None)]),
        )?
        else {
            panic!("expected config info handle");
        };
        assert_ne!(info, 0);
        Ok(())
    }

    #[tokio::test]
    async fn test_is_metal_framework_available() -> Result<()> {
        let (_vm, thread) = crate::test::java21_thread().await?;
        assert_eq!(
            is_metal_framework_available(thread, Parameters::default())?,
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

    #[tokio::test]
    async fn test_try_load_metal_library() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            try_load_metal_library(
                thread,
                Parameters::new(vec![Value::Int(0), Value::Object(None)]),
            )?,
            Some(Value::from(true))
        );
        Ok(())
    }
}
