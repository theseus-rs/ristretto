use crate::sun::awt::display_state::AwtDisplayState;
use crate::sun::awt::windows::wobjectpeer::{backend_window_for_hwnd, peer_hwnd};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method("sun/awt/windows/WPrintDialogPeer._show()Z", Any)]
pub fn show<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    crate::sandbox::check_print(vm.as_ref())?;
    // No native print dialog is displayed; return false (dialog canceled cleanly).
    Ok(Some(Value::from(false)))
}

#[intrinsic_method("sun/awt/windows/WPrintDialogPeer.initIDs()V", Any)]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WPrintDialogPeer.toBack()V", Any)]
pub fn to_back<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 {
        let vm = thread.vm()?;
        if let Some(state) = AwtDisplayState::try_for_vm(vm.as_ref())
            && let Some(wid) = backend_window_for_hwnd(&state, hwnd)
            && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        {
            let _ = backend.to_back(wid);
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WPrintDialogPeer.toFront()V", Any)]
pub fn to_front<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 {
        let vm = thread.vm()?;
        if let Some(state) = AwtDisplayState::try_for_vm(vm.as_ref())
            && let Some(wid) = backend_window_for_hwnd(&state, hwnd)
            && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        {
            let _ = backend.to_front(wid);
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_show() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = show(thread, Parameters::default()).expect("show");
        assert_eq!(result, Some(Value::from(false)));
    }

    #[tokio::test]
    async fn test_init_ids() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = init_ids(thread, Parameters::default()).expect("init_ids");
        assert_eq!(result, None);
    }

    #[tokio::test]
    async fn test_to_back() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = to_back(thread, Parameters::default()).expect("to_back");
        assert_eq!(result, None);
    }

    #[tokio::test]
    async fn test_to_front() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = to_front(thread, Parameters::default()).expect("to_front");
        assert_eq!(result, None);
    }
}
