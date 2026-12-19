use crate::sun::awt::display_state::{AwtDisplayState, SurfaceTarget};
use crate::sun::awt::windows::wobjectpeer::peer_hwnd;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method(
    "sun/java2d/windows/GDIWindowSurfaceData.initIDs(Ljava/lang/Class;)V",
    Any
)]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _xor_comp = parameters.pop_reference()?;
    Ok(None)
}

#[intrinsic_method(
    "sun/java2d/windows/GDIWindowSurfaceData.initOps(Lsun/awt/windows/WComponentPeer;IIIII)V",
    Any
)]
pub fn init_ops<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _screen = parameters.pop_int()?;
    let _blue_mask = parameters.pop_int()?;
    let _green_mask = parameters.pop_int()?;
    let _red_mask = parameters.pop_int()?;
    let _depth = parameters.pop_int()?;
    let peer = parameters.pop()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);

    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let hwnd = peer_hwnd(&peer);

    if !this.is_null() {
        let existing_p_data = this
            .as_object_ref()?
            .value("pData")
            .ok()
            .and_then(|v| v.as_i64().ok())
            .unwrap_or(0);
        let p_data = if existing_p_data != 0 {
            existing_p_data
        } else {
            state.next_handle()
        };
        if hwnd != 0 {
            state
                .surfaces
                .write()
                .insert(p_data, SurfaceTarget::Window { handle: hwnd });
        } else {
            let pix = state.create_pixmap(1, 1, 32);
            state
                .surfaces
                .write()
                .insert(p_data, SurfaceTarget::Pixmap { id: pix });
        }
        let mut obj = this.as_object_mut()?;
        let _ = obj.set_value("pData", Value::Long(p_data));
        let _ = obj.set_value("valid", Value::from(true));
    }
    Ok(None)
}

#[intrinsic_method("sun/java2d/windows/GDIWindowSurfaceData.invalidateSD()V", Any)]
pub fn invalidate_sd<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    if !this.is_null() {
        let p_data = this
            .as_object_ref()?
            .value("pData")
            .ok()
            .and_then(|v| v.as_i64().ok())
            .unwrap_or(0);
        let vm = thread.vm()?;
        if p_data != 0
            && let Some(state) = AwtDisplayState::try_for_vm(vm.as_ref())
        {
            state.surfaces.write().remove(&p_data);
        }
        let mut obj = this.as_object_mut()?;
        let _ = obj.set_value("pData", Value::Long(0));
        let _ = obj.set_value("valid", Value::from(false));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_init_ids() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = init_ids(thread, Parameters::new(vec![Value::Object(None)]))?;
        assert_eq!(result, None);
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_init_ops() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = init_ops(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Int(24),
                Value::Int(0x00FF_0000),
                Value::Int(0x0000_FF00),
                Value::Int(0x0000_00FF),
                Value::Int(0),
            ]),
        )?;
        assert_eq!(result, None);
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_invalidate_sd() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = invalidate_sd(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }
}
