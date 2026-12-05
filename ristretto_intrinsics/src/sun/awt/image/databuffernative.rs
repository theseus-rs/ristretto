use crate::sun::java2d::software::SurfaceDesc;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method(
    "sun/awt/image/DataBufferNative.getElem(IILsun/java2d/SurfaceData;)I",
    Any
)]
pub fn get_elem<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let s_data = parameters.pop()?;
    let y = parameters.pop_int()?;
    let x = parameters.pop_int()?;
    let _this = parameters.pop().ok();

    let vm = thread.vm()?;
    let Some(desc) = SurfaceDesc::from_surface_data(vm.as_ref(), &s_data)? else {
        return Ok(Some(Value::Int(0)));
    };
    let val = desc.read_pixel_raw(x, y)?;
    Ok(Some(Value::Int(val)))
}

#[intrinsic_method(
    "sun/awt/image/DataBufferNative.setElem(IIILsun/java2d/SurfaceData;)V",
    Any
)]
pub fn set_elem<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let s_data = parameters.pop()?;
    let val = parameters.pop_int()?;
    let y = parameters.pop_int()?;
    let x = parameters.pop_int()?;
    let _this = parameters.pop().ok();

    let vm = thread.vm()?;
    if let Some(desc) = SurfaceDesc::from_surface_data(vm.as_ref(), &s_data)? {
        desc.write_pixel_raw(x, y, val)?;
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_get_elem() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_elem(
            thread,
            Parameters::new(vec![Value::Int(0), Value::Int(0), Value::Object(None)]),
        )?;
        assert_eq!(result, Some(Value::Int(0)));
        Ok(())
    }

    #[tokio::test]
    async fn test_set_elem() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = set_elem(
            thread,
            Parameters::new(vec![
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Object(None),
            ]),
        )?;
        assert_eq!(result, None);
        Ok(())
    }
}
