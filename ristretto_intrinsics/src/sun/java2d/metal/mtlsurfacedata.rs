use crate::sun::java2d::pipe::buffered_pipeline::{
    clear_window as clear_window_impl, get_texture_id, init_flip_backbuffer as init_flip_impl,
    init_surface_backing, init_surface_ops,
};
use ristretto_classfile::JAVA_17;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method(
    "sun/java2d/metal/MTLSurfaceData.clearWindow()V",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn clear_window<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this = parameters.pop().unwrap_or(Value::Object(None));
    let vm = thread.vm()?;
    clear_window_impl(vm.as_ref(), &this)?;
    Ok(None)
}

#[intrinsic_method(
    "sun/java2d/metal/MTLSurfaceData.getMTLTexturePointer(J)J",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn get_mtl_texture_pointer<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let p_data = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let tex_id = i64::from(get_texture_id(vm.as_ref(), p_data));
    Ok(Some(Value::Long(tex_id)))
}

#[intrinsic_method(
    "sun/java2d/metal/MTLSurfaceData.initFlipBackbuffer(J)Z",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn init_flip_backbuffer<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let p_data = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    Ok(Some(Value::from(init_flip_impl(p_data))))
}

#[intrinsic_method(
    "sun/java2d/metal/MTLSurfaceData.initOps(Lsun/java2d/metal/MTLGraphicsConfig;JJJIIZ)V",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn init_ops<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let is_opaque = parameters.pop_bool()?;
    let y_offset = parameters.pop_int()?;
    let x_offset = parameters.pop_int()?;
    let layer_ptr = parameters.pop_long()?;
    let p_peer_data = parameters.pop_long()?;
    let p_config_info = parameters.pop_long()?;
    let _graphics_config = parameters.pop()?;
    let this = parameters.pop().unwrap_or(Value::Object(None));
    let vm = thread.vm()?;
    let _ = init_surface_ops(
        vm.as_ref(),
        &this,
        p_config_info,
        p_peer_data,
        layer_ptr,
        x_offset,
        y_offset,
        is_opaque,
    )?;
    Ok(None)
}

#[intrinsic_method(
    "sun/java2d/metal/MTLSurfaceData.initRTexture(JZII)Z",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn init_r_texture<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let height = parameters.pop_int()?;
    let width = parameters.pop_int()?;
    let is_opaque = parameters.pop_bool()?;
    let p_data = parameters.pop_long()?;
    let this = parameters.pop().unwrap_or(Value::Object(None));
    let vm = thread.vm()?;
    let ok = init_surface_backing(vm.as_ref(), &this, p_data, is_opaque, width, height)?;
    Ok(Some(Value::from(ok)))
}

#[intrinsic_method(
    "sun/java2d/metal/MTLSurfaceData.initTexture(JZII)Z",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn init_texture<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let height = parameters.pop_int()?;
    let width = parameters.pop_int()?;
    let is_opaque = parameters.pop_bool()?;
    let p_data = parameters.pop_long()?;
    let this = parameters.pop().unwrap_or(Value::Object(None));
    let vm = thread.vm()?;
    let ok = init_surface_backing(vm.as_ref(), &this, p_data, is_opaque, width, height)?;
    Ok(Some(Value::from(ok)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_mtl_surface_data_ops() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(clear_window(thread.clone(), Parameters::default())?, None);
        assert_eq!(
            get_mtl_texture_pointer(thread.clone(), Parameters::new(vec![Value::Long(0)]))?,
            Some(Value::Long(0))
        );
        assert_eq!(
            init_flip_backbuffer(thread.clone(), Parameters::new(vec![Value::Long(0)]))?,
            Some(Value::from(false))
        );
        assert_eq!(
            init_ops(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Long(1),
                    Value::Long(0),
                    Value::Long(0),
                    Value::Int(0),
                    Value::Int(0),
                    Value::from(true),
                ]),
            )?,
            None
        );
        assert_eq!(
            init_r_texture(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(1),
                    Value::from(true),
                    Value::Int(32),
                    Value::Int(32),
                ]),
            )?,
            Some(Value::from(true))
        );
        assert_eq!(
            init_texture(
                thread,
                Parameters::new(vec![
                    Value::Long(1),
                    Value::from(false),
                    Value::Int(16),
                    Value::Int(16),
                ]),
            )?,
            Some(Value::from(true))
        );
        Ok(())
    }
}
