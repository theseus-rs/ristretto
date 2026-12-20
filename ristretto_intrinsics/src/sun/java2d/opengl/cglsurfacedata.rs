use crate::sun::java2d::pipe::buffered_pipeline::{
    clear_window as clear_window_impl, create_config_info, init_surface_ops,
    validate_cgl_window_surface,
};
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::{Any, LessThanOrEqual};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method("sun/java2d/opengl/CGLSurfaceData.clearWindow()V", Any)]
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
    "sun/java2d/opengl/CGLSurfaceData.createCGLContextOnSurface(Lsun/java2d/opengl/CGLSurfaceData;J)J",
    LessThanOrEqual(JAVA_11)
)]
pub fn create_cgl_context_on_surface<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _shared_context = parameters.pop_long()?;
    let _sd = parameters.pop()?;
    let vm = thread.vm()?;
    let ctx = create_config_info(vm.as_ref())?;
    Ok(Some(Value::Long(ctx)))
}

#[intrinsic_method(
    "sun/java2d/opengl/CGLSurfaceData.destroyCGLContext(J)V",
    LessThanOrEqual(JAVA_11)
)]
pub fn destroy_cgl_context<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _ctx = parameters.pop_long()?;
    Ok(None)
}

#[intrinsic_method(
    "sun/java2d/opengl/CGLSurfaceData.initOps(Lsun/java2d/opengl/OGLGraphicsConfig;JJJIIZ)V",
    Any
)]
pub fn init_ops<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let is_opaque = parameters.pop_bool()?;
    let yoff = parameters.pop_int()?;
    let xoff = parameters.pop_int()?;
    let layer_ptr = parameters.pop_long()?;
    let p_peer_data = parameters.pop_long()?;
    let p_config_info = parameters.pop_long()?;
    let _gc = parameters.pop()?;
    let this = parameters.pop().unwrap_or(Value::Object(None));
    let vm = thread.vm()?;
    let _ = init_surface_ops(
        vm.as_ref(),
        &this,
        p_config_info,
        p_peer_data,
        layer_ptr,
        xoff,
        yoff,
        is_opaque,
    )?;
    Ok(None)
}

#[intrinsic_method(
    "sun/java2d/opengl/CGLSurfaceData.makeCGLContextCurrentOnSurface(Lsun/java2d/opengl/CGLSurfaceData;J)Z",
    LessThanOrEqual(JAVA_11)
)]
pub fn make_cgl_context_current_on_surface<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _ctx = parameters.pop_long()?;
    let _sd = parameters.pop()?;
    Ok(Some(Value::from(true)))
}

#[intrinsic_method(
    "sun/java2d/opengl/CGLSurfaceData.validate(IIIIZ)V",
    LessThanOrEqual(JAVA_11)
)]
pub fn validate<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let is_opaque = parameters.pop_bool()?;
    let height = parameters.pop_int()?;
    let width = parameters.pop_int()?;
    let yoff = parameters.pop_int()?;
    let xoff = parameters.pop_int()?;
    let this = parameters.pop().unwrap_or(Value::Object(None));
    let vm = thread.vm()?;
    validate_cgl_window_surface(vm.as_ref(), &this, xoff, yoff, width, height, is_opaque)?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_clear_window() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(clear_window(thread, Parameters::default())?, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_create_and_destroy_cgl_context() -> Result<()> {
        let (_vm, thread) = crate::test::java11_thread().await?;
        let Some(Value::Long(ctx)) = create_cgl_context_on_surface(
            thread.clone(),
            Parameters::new(vec![Value::Object(None), Value::Long(0)]),
        )?
        else {
            panic!("expected context handle");
        };
        assert_ne!(ctx, 0);
        assert_eq!(
            make_cgl_context_current_on_surface(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), Value::Long(ctx)]),
            )?,
            Some(Value::from(true))
        );
        assert_eq!(
            destroy_cgl_context(thread, Parameters::new(vec![Value::Long(ctx)]))?,
            None
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_init_ops() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            init_ops(
                thread,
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
        Ok(())
    }

    #[tokio::test]
    async fn test_validate() -> Result<()> {
        let (_vm, thread) = crate::test::java11_thread().await?;
        assert_eq!(
            validate(
                thread,
                Parameters::new(vec![
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(64),
                    Value::Int(64),
                    Value::from(true),
                ]),
            )?,
            None
        );
        Ok(())
    }
}
