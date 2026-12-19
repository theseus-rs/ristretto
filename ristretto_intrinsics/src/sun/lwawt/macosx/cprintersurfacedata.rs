use crate::sun::awt::display_state::AwtDisplayState;
use crate::sun::lwawt::macosx::lwctoolkit::{MacOsAwtState, OsxSurfaceBuffers};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method("sun/lwawt/macosx/CPrinterSurfaceData._flush()V", Any)]
pub fn flush<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    Ok(None)
}

#[intrinsic_method(
    "sun/lwawt/macosx/CPrinterSurfaceData.initOps(JLjava/nio/ByteBuffer;[Ljava/lang/Object;II)V",
    Any
)]
pub fn init_ops<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let height = parameters.pop_int()?;
    let width = parameters.pop_int()?;
    let j_graphics_state_object = parameters.pop()?;
    let j_graphics_state = parameters.pop()?;
    let _ns_ref = parameters.pop_long()?;
    let this = parameters.pop().ok().unwrap_or(Value::Object(None));

    let vm = thread.vm()?;
    let awt = AwtDisplayState::for_vm(vm.as_ref())?;
    let mac = MacOsAwtState::for_vm(vm.as_ref())?;
    let w = u32::try_from(width.max(1)).unwrap_or(1);
    let h = u32::try_from(height.max(1)).unwrap_or(1);
    let pix = awt.create_pixmap(w, h, 32);
    let p_data = awt.register_surface_for_drawable(pix);
    mac.osx_surfaces.write().insert(
        p_data,
        OsxSurfaceBuffers {
            graphics_states: j_graphics_state,
            graphics_states_object: j_graphics_state_object,
            image_info: Value::Object(None),
        },
    );
    if !this.is_null() {
        let mut obj = this.as_object_mut()?;
        let _ = obj.set_value("pData", Value::Long(p_data));
        let _ = obj.set_value("valid", Value::from(true));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_cprinter_surface_data() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(flush(thread.clone(), Parameters::default())?, None);
        assert_eq!(
            init_ops(
                thread,
                Parameters::new(vec![
                    Value::Long(0),
                    Value::Object(None),
                    Value::Object(None),
                    Value::Int(100),
                    Value::Int(100),
                ]),
            )?,
            None
        );
        Ok(())
    }
}
