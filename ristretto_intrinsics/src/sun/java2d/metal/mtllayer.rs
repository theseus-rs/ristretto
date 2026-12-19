use crate::sun::java2d::pipe::buffered_pipeline::{
    blit_layer_texture, create_layer, set_layer_insets, set_layer_opaque, set_layer_scale,
    validate_layer,
};
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classfile::{JAVA_17, JAVA_21};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method(
    "sun/java2d/metal/MTLLayer.blitTexture(J)V",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn blit_texture<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let layer_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    blit_layer_texture(vm.as_ref(), layer_ptr);
    Ok(None)
}

#[intrinsic_method(
    "sun/java2d/metal/MTLLayer.nativeCreateLayer()J",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn native_create_layer<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let ptr = create_layer(vm.as_ref())?;
    Ok(Some(Value::Long(ptr)))
}

#[intrinsic_method(
    "sun/java2d/metal/MTLLayer.nativeSetInsets(JII)V",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn native_set_insets<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let left = parameters.pop_int()?;
    let top = parameters.pop_int()?;
    let layer_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    set_layer_insets(vm.as_ref(), layer_ptr, top, left);
    Ok(None)
}

#[intrinsic_method(
    "sun/java2d/metal/MTLLayer.nativeSetOpaque(JZ)V",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn native_set_opaque<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let is_opaque = parameters.pop_bool()?;
    let layer_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    set_layer_opaque(vm.as_ref(), layer_ptr, is_opaque);
    Ok(None)
}

#[intrinsic_method(
    "sun/java2d/metal/MTLLayer.nativeSetScale(JD)V",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn native_set_scale<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let scale = parameters.pop_double()?;
    let layer_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    set_layer_scale(vm.as_ref(), layer_ptr, scale);
    Ok(None)
}

#[intrinsic_method(
    "sun/java2d/metal/MTLLayer.validate(JLsun/java2d/metal/MTLSurfaceData;)V",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn validate<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let surface_data = parameters.pop()?;
    let layer_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    validate_layer(vm.as_ref(), layer_ptr, &surface_data)?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_mtl_layer_lifecycle() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let Some(Value::Long(layer)) = native_create_layer(thread.clone(), Parameters::default())?
        else {
            panic!("expected layer handle");
        };
        assert_ne!(layer, 0);
        assert_eq!(
            native_set_insets(
                thread.clone(),
                Parameters::new(vec![Value::Long(layer), Value::Int(28), Value::Int(0)]),
            )?,
            None
        );
        assert_eq!(
            native_set_scale(
                thread.clone(),
                Parameters::new(vec![Value::Long(layer), Value::Double(2.0)]),
            )?,
            None
        );
        assert_eq!(
            native_set_opaque(
                thread.clone(),
                Parameters::new(vec![Value::Long(layer), Value::from(true)]),
            )?,
            None
        );
        assert_eq!(
            validate(
                thread.clone(),
                Parameters::new(vec![Value::Long(layer), Value::Object(None)]),
            )?,
            None
        );
        assert_eq!(
            blit_texture(thread, Parameters::new(vec![Value::Long(layer)]))?,
            None
        );
        Ok(())
    }
}
