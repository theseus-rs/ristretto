use crate::sun::awt::display_state::AwtDisplayState;
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method(
    "sun/awt/X11/XTaskbarPeer.init(Ljava/lang/String;IZ)Z",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn init<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _verbose = parameters.pop_bool()?;
    let _version = parameters.pop_int()?;
    let _name = parameters.pop_reference()?;
    let vm = thread.vm()?;
    Ok(Some(Value::from(AwtDisplayState::is_headful(vm.as_ref()))))
}

#[intrinsic_method("sun/awt/X11/XTaskbarPeer.runloop()V", GreaterThanOrEqual(JAVA_11))]
pub fn runloop<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XTaskbarPeer.setBadge(JZ)V", GreaterThanOrEqual(JAVA_11))]
pub fn set_badge<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let visible = parameters.pop_bool()?;
    let value = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
        let label = visible.then(|| value.to_string());
        let _ = backend.taskbar_set_badge(label.as_deref());
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/X11/XTaskbarPeer.setNativeMenu([Ljava/awt/MenuItem;)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn set_native_menu<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _items = parameters.pop_reference()?;
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XTaskbarPeer.setUrgent(Z)V", GreaterThanOrEqual(JAVA_11))]
pub fn set_urgent<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _urgent = parameters.pop_bool()?;
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/X11/XTaskbarPeer.updateProgress(DZ)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn update_progress<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let visible = parameters.pop_bool()?;
    let value = parameters.pop_double()?;
    let vm = thread.vm()?;
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
        #[expect(clippy::cast_possible_truncation)]
        let pct = visible.then(|| (value * 100.0).round().clamp(0.0, 100.0) as i32);
        let _ = backend.taskbar_set_progress(pct);
    }
    Ok(None)
}
