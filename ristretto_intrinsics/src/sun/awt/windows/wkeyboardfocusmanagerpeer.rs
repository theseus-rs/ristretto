use crate::sun::awt::display_state::AwtDisplayState;
use crate::sun::awt::windows::wobjectpeer::{
    Win32AwtState, backend_window_for_hwnd, peer_hwnd, peer_target,
};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method(
    "sun/awt/windows/WKeyboardFocusManagerPeer.getNativeFocusOwner()Ljava/awt/Component;",
    Any
)]
pub fn get_native_focus_owner<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    if let Some(ws) = Win32AwtState::try_for_vm(vm.as_ref()) {
        let hwnd = *ws.focus_owner_hwnd.read();
        if hwnd != 0
            && let Some(peer) = ws.peers.read().get(&hwnd)
            && let Some(target) = peer_target(peer)
        {
            return Ok(Some(target));
        }
    }
    Ok(Some(Value::Object(None)))
}

#[intrinsic_method(
    "sun/awt/windows/WKeyboardFocusManagerPeer.getNativeFocusedWindow()Ljava/awt/Window;",
    Any
)]
pub fn get_native_focused_window<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    if let Some(ws) = Win32AwtState::try_for_vm(vm.as_ref()) {
        let hwnd = *ws.focused_window_hwnd.read();
        if hwnd != 0
            && let Some(peer) = ws.peers.read().get(&hwnd)
            && let Some(target) = peer_target(peer)
        {
            return Ok(Some(target));
        }
    }
    Ok(Some(Value::Object(None)))
}

#[intrinsic_method(
    "sun/awt/windows/WKeyboardFocusManagerPeer.setNativeFocusOwner(Ljava/awt/peer/ComponentPeer;)V",
    Any
)]
pub fn set_native_focus_owner<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let comp_peer = parameters.pop()?;
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let hwnd = peer_hwnd(&comp_peer);
    *win_state.focus_owner_hwnd.write() = hwnd;
    *state.focused_native.write() = hwnd;
    if hwnd != 0
        && let Some(wid) = backend_window_for_hwnd(&state, hwnd)
    {
        if let Some(top_hwnd) = state.native_handle_for_backend(wid) {
            *win_state.focused_window_hwnd.write() = top_hwnd;
        }
        if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
            let _ = backend.focus_window(wid);
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_wkeyboardfocusmanagerpeer_methods() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            set_native_focus_owner(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        assert_eq!(
            get_native_focus_owner(thread.clone(), Parameters::default())?,
            Some(Value::Object(None))
        );
        assert_eq!(
            get_native_focused_window(thread, Parameters::default())?,
            Some(Value::Object(None))
        );
        Ok(())
    }
}
