use crate::sun::awt::display_state::AwtDisplayState;
use crate::sun::lwawt::macosx::lwctoolkit::MacOsAwtState;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method("sun/lwawt/macosx/CFRetainedResource.nativeCFRelease(JZ)V", Any)]
pub fn native_cf_release<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _dispose_on_app_kit_thread = parameters.pop_bool()?;
    let ptr = parameters.pop_long()?;
    if ptr == 0 {
        return Ok(None);
    }
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref()) {
        mac.ns_views.write().remove(&ptr);
        mac.images.write().remove(&ptr);
        mac.menus.write().remove(&ptr);
        mac.dnd_handles.write().remove(&ptr);
        mac.print_infos.write().remove(&ptr);
        if let Some(tray) = mac.tray_icons.write().remove(&ptr)
            && tray.backend_id != 0
            && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        {
            let _ = backend.tray_remove(tray.backend_id);
        }
        if let Some(win) = mac.ns_windows.write().remove(&ptr)
            && let Some(wid) = win.backend_window
        {
            mac.backend_to_ns_window.write().remove(&wid);
            if let Some(awt) = AwtDisplayState::try_for_vm(vm.as_ref()) {
                awt.windows.write().remove(&ptr);
                awt.peer_windows.write().remove(&ptr);
                awt.backend_to_native.write().remove(&wid);
            }
            if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
                let _ = backend.destroy_window(wid);
            }
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_native_cf_release() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            native_cf_release(
                thread,
                Parameters::new(vec![Value::Long(0), Value::from(false)]),
            )?,
            None
        );
        Ok(())
    }
}
