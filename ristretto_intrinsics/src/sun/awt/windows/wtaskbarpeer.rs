use crate::sun::awt::display_state::AwtDisplayState;
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method(
    "sun/awt/windows/WTaskbarPeer.flashWindow(J)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn flash_window<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _window = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/windows/WTaskbarPeer.nativeInit()Z",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn native_init<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    Ok(Some(Value::from(AwtDisplayState::is_headful(vm.as_ref()))))
}

#[intrinsic_method(
    "sun/awt/windows/WTaskbarPeer.setOverlayIcon(J[III)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn set_overlay_icon<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _h = parameters.pop_int()?;
    let _w = parameters.pop_int()?;
    let _buf = parameters.pop_reference()?;
    let _window = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/windows/WTaskbarPeer.setProgressState(JLjava/awt/Taskbar$State;)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn set_progress_state<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let state = parameters.pop()?;
    let _window = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
        let is_off = state.is_null()
            || state
                .as_object_ref()
                .ok()
                .and_then(|o| o.value("name").ok())
                .and_then(|v| v.as_string().ok())
                .is_some_and(|n| n == "OFF");
        if is_off {
            let _ = backend.taskbar_set_progress(None);
        }
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/windows/WTaskbarPeer.setProgressValue(JI)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn set_progress_value<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value = parameters.pop_int()?;
    let _window = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
        let pct = (value >= 0).then(|| value.clamp(0, 100));
        let _ = backend.taskbar_set_progress(pct);
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_wtaskbarpeer_methods() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            native_init(thread.clone(), Parameters::default())?,
            Some(Value::from(false))
        );
        assert_eq!(
            flash_window(thread.clone(), Parameters::new(vec![Value::Long(0)]))?,
            None
        );
        assert_eq!(
            set_overlay_icon(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(0),
                    Value::Object(None),
                    Value::Int(0),
                    Value::Int(0),
                ]),
            )?,
            None
        );
        assert_eq!(
            set_progress_state(
                thread.clone(),
                Parameters::new(vec![Value::Long(0), Value::Object(None)]),
            )?,
            None
        );
        assert_eq!(
            set_progress_value(
                thread,
                Parameters::new(vec![Value::Long(0), Value::Int(50)]),
            )?,
            None
        );
        Ok(())
    }
}
