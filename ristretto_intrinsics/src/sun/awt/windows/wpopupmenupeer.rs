use crate::sun::awt::windows::wobjectpeer::{
    Win32AwtState, Win32MenuRecord, peer_hwnd, set_peer_handles, target_string_field,
};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method("sun/awt/windows/WPopupMenuPeer._show(Ljava/awt/Event;)V", Any)]
pub fn show<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _event = parameters.pop_reference()?;
    let _this = parameters.pop().ok();
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/windows/WPopupMenuPeer.createMenu(Lsun/awt/windows/WComponentPeer;)V",
    Any
)]
pub fn create_menu<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let parent = parameters.pop()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let handle = win_state.next_handle();
    let parent_hwnd = peer_hwnd(&parent);
    let label = target_string_field(&this, "label");
    win_state.menus.write().insert(
        handle,
        Win32MenuRecord {
            label,
            parent: parent_hwnd,
            ..Win32MenuRecord::default()
        },
    );
    set_peer_handles(&this, handle);
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_wpopupmenupeer_methods() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            create_menu(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        assert_eq!(
            show(thread, Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        Ok(())
    }
}
