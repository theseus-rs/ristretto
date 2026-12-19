use crate::sun::java2d::pipe::buffered_pipeline::{
    GL_TEXTURE_2D, get_texture_id as get_texture_id_impl, init_flip_backbuffer as init_flip_impl,
    init_surface_backing,
};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method("sun/java2d/opengl/OGLSurfaceData.getTextureID(J)I", Any)]
pub fn get_texture_id<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let p_data = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    Ok(Some(Value::Int(get_texture_id_impl(vm.as_ref(), p_data))))
}

#[intrinsic_method("sun/java2d/opengl/OGLSurfaceData.getTextureTarget(J)I", Any)]
pub fn get_texture_target<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _p_data = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    Ok(Some(Value::Int(GL_TEXTURE_2D)))
}

#[intrinsic_method("sun/java2d/opengl/OGLSurfaceData.initFBObject(JZZZII)Z", Any)]
pub fn init_fb_object<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let height = parameters.pop_int()?;
    let width = parameters.pop_int()?;
    let _tex_rect = parameters.pop_bool()?;
    let _tex_non_pow2 = parameters.pop_bool()?;
    let is_opaque = parameters.pop_bool()?;
    let p_data = parameters.pop_long()?;
    let this = parameters.pop().unwrap_or(Value::Object(None));
    let vm = thread.vm()?;
    let ok = init_surface_backing(vm.as_ref(), &this, p_data, is_opaque, width, height)?;
    Ok(Some(Value::from(ok)))
}

#[intrinsic_method("sun/java2d/opengl/OGLSurfaceData.initFlipBackbuffer(J)Z", Any)]
pub fn init_flip_backbuffer<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let p_data = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    Ok(Some(Value::from(init_flip_impl(p_data))))
}

#[intrinsic_method("sun/java2d/opengl/OGLSurfaceData.initTexture(JZZZII)Z", Any)]
pub fn init_texture<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let height = parameters.pop_int()?;
    let width = parameters.pop_int()?;
    let _tex_rect = parameters.pop_bool()?;
    let _tex_non_pow2 = parameters.pop_bool()?;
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
    async fn test_ogl_surface_data_ops() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            get_texture_id(thread.clone(), Parameters::new(vec![Value::Long(0)]))?,
            Some(Value::Int(0))
        );
        assert_eq!(
            get_texture_target(thread.clone(), Parameters::new(vec![Value::Long(1)]))?,
            Some(Value::Int(GL_TEXTURE_2D))
        );
        assert_eq!(
            init_flip_backbuffer(thread.clone(), Parameters::new(vec![Value::Long(0)]))?,
            Some(Value::from(false))
        );
        assert_eq!(
            init_fb_object(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(1),
                    Value::from(true),
                    Value::from(true),
                    Value::from(false),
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
                    Value::from(true),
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
