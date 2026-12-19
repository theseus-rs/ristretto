use crate::sun::awt::display_state::AwtDisplayState;
use crate::sun::lwawt::macosx::lwctoolkit::MacOsAwtState;
use portable_atomic::Ordering;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method(
    "com/apple/eawt/_AppMiscHandlers.nativeDisableSuddenTermination()V",
    Any
)]
pub fn native_disable_sudden_termination<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    MacOsAwtState::for_vm(vm.as_ref())?
        .sudden_termination_disabled
        .store(true, Ordering::Release);
    Ok(None)
}

#[intrinsic_method(
    "com/apple/eawt/_AppMiscHandlers.nativeEnableSuddenTermination()V",
    Any
)]
pub fn native_enable_sudden_termination<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    MacOsAwtState::for_vm(vm.as_ref())?
        .sudden_termination_disabled
        .store(false, Ordering::Release);
    Ok(None)
}

#[intrinsic_method("com/apple/eawt/_AppMiscHandlers.nativeOpenHelpViewer()V", Any)]
pub fn native_open_help_viewer<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method("com/apple/eawt/_AppMiscHandlers.nativeRequestActivation(Z)V", Any)]
pub fn native_request_activation<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _all_windows = parameters.pop_bool()?;
    let vm = thread.vm()?;
    MacOsAwtState::for_vm(vm.as_ref())?
        .app_active
        .store(true, Ordering::Release);
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        && let Some(wid) = backend
            .focused_window()
            .or_else(|| backend.window_list().last().copied())
    {
        let _ = backend.to_front(wid);
        let _ = backend.focus_window(wid);
    }
    Ok(None)
}

#[intrinsic_method("com/apple/eawt/_AppMiscHandlers.nativeRequestUserAttention(Z)V", Any)]
pub fn native_request_user_attention<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _critical = parameters.pop_bool()?;
    let vm = thread.vm()?;
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
        backend.beep();
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_app_misc_handlers() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            native_disable_sudden_termination(thread.clone(), Parameters::default())?,
            None
        );
        assert_eq!(
            native_enable_sudden_termination(thread.clone(), Parameters::default())?,
            None
        );
        assert_eq!(
            native_open_help_viewer(thread.clone(), Parameters::default())?,
            None
        );
        assert_eq!(
            native_request_activation(thread.clone(), Parameters::new(vec![Value::from(true)]))?,
            None
        );
        assert_eq!(
            native_request_user_attention(thread, Parameters::new(vec![Value::from(false)]))?,
            None
        );
        Ok(())
    }
}
