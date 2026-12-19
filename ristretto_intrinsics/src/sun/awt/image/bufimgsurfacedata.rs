use crate::sun::java2d::software::{BufImgRasterMeta, Java2DState};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method(
    "sun/awt/image/BufImgSurfaceData.initIDs(Ljava/lang/Class;Ljava/lang/Class;)V",
    Any
)]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/image/BufImgSurfaceData.initRaster(Ljava/lang/Object;IIIIIILjava/awt/image/IndexColorModel;)V",
    Any
)]
pub fn init_raster<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _icm = parameters.pop()?;
    let scan_str = parameters.pop_int()?;
    let pix_str = parameters.pop_int()?;
    let height = parameters.pop_int()?;
    let width = parameters.pop_int()?;
    let bit_offset = parameters.pop_int()?;
    let offset = parameters.pop_int()?;
    let _array = parameters.pop()?;
    let Ok(this_sd) = parameters.pop() else {
        return Ok(None);
    };
    if this_sd.is_null() {
        return Ok(None);
    }

    let vm = thread.vm()?;
    let state = Java2DState::for_vm(vm.as_ref())?;
    let handle = state.next_handle();
    state.surfaces.write().insert(
        handle,
        BufImgRasterMeta {
            offset,
            bit_offset,
            width,
            height,
            pix_stride: pix_str,
            scan_stride: scan_str,
        },
    );
    state.register_surface_object(handle, this_sd.clone());
    this_sd
        .as_object_mut()?
        .set_value("pData", Value::Long(handle))?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_init_ids() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = init_ids(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_init_raster() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = init_raster(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Int(0),
                Value::Int(0),
                Value::Int(16),
                Value::Int(16),
                Value::Int(4),
                Value::Int(64),
                Value::Object(None),
            ]),
        )?;
        assert_eq!(result, None);
        Ok(())
    }
}
