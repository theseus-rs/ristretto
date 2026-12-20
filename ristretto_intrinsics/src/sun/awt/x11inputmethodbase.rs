use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method(
    "sun/awt/X11InputMethodBase.disposeXIC()V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn dispose_xic<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method("sun/awt/X11InputMethodBase.initIDs()V", GreaterThanOrEqual(JAVA_11))]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/X11InputMethodBase.isCompositionEnabledNative()Z",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn is_composition_enabled_native<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(false)))
}

#[intrinsic_method(
    "sun/awt/X11InputMethodBase.resetXIC()Ljava/lang/String;",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn reset_xic<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Object(None)))
}

#[intrinsic_method(
    "sun/awt/X11InputMethodBase.setCompositionEnabledNative(Z)Z",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn set_composition_enabled_native<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _enable = parameters.pop_bool()?;
    Ok(Some(Value::from(false)))
}

#[intrinsic_method(
    "sun/awt/X11InputMethodBase.turnoffStatusWindow()V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn turnoff_status_window<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}
