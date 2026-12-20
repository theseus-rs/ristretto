use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method("sun/awt/X11/XInputMethod.adjustStatusWindow(J)V", Any)]
pub fn adjust_status_window<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _window = parameters.pop_long()?;
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XInputMethod.createXICNative(J)Z", Any)]
pub fn create_xicnative<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _window = parameters.pop_long()?;
    Ok(Some(Value::from(false)))
}

#[intrinsic_method("sun/awt/X11/XInputMethod.openXIMNative(J)Z", Any)]
pub fn open_ximnative<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _display = parameters.pop_long()?;
    Ok(Some(Value::from(false)))
}

#[intrinsic_method("sun/awt/X11/XInputMethod.setXICFocusNative(JZZ)V", Any)]
pub fn set_xicfocus_native<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _active = parameters.pop_bool()?;
    let _value = parameters.pop_bool()?;
    let _window = parameters.pop_long()?;
    Ok(None)
}
