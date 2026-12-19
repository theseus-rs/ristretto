use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{JavaObject, Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method(
    "sun/lwawt/macosx/CInputMethod.getNativeLocale()Ljava/util/Locale;",
    Any
)]
pub async fn get_native_locale<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let locale = thread
        .invoke("java/util/Locale", "getDefault()Ljava/util/Locale;", &[])
        .await?;
    Ok(locale)
}

#[intrinsic_method("sun/lwawt/macosx/CInputMethod.nativeEndComposition(J)V", Any)]
pub fn native_end_composition<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _native_peer = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    Ok(None)
}

#[intrinsic_method(
    "sun/lwawt/macosx/CInputMethod.nativeGetCurrentInputMethodInfo()Ljava/lang/String;",
    Any
)]
pub async fn native_get_current_input_method_info<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let info = "com.apple.keylayout.US".to_object(&thread).await?;
    Ok(Some(info))
}

#[intrinsic_method(
    "sun/lwawt/macosx/CInputMethod.nativeHandleEvent(Lsun/lwawt/LWComponentPeer;Ljava/awt/AWTEvent;)V",
    Any
)]
pub fn native_handle_event<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _event = parameters.pop()?;
    let _peer = parameters.pop()?;
    let _this = parameters.pop().ok();
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CInputMethod.nativeInit()V", Any)]
pub fn native_init<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method(
    "sun/lwawt/macosx/CInputMethod.nativeNotifyPeer(JLsun/lwawt/macosx/CInputMethod;)V",
    Any
)]
pub fn native_notify_peer<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _im_instance = parameters.pop()?;
    let _native_peer = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    Ok(None)
}

#[intrinsic_method(
    "sun/lwawt/macosx/CInputMethod.setNativeLocale(Ljava/lang/String;Z)Z",
    Any
)]
pub fn set_native_locale<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _is_activating = parameters.pop_bool()?;
    let _locale = parameters.pop()?;
    Ok(Some(Value::from(true)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_cinput_method() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(native_init(thread.clone(), Parameters::default())?, None);
        let loc = get_native_locale(thread.clone(), Parameters::default())
            .await?
            .expect("locale");
        assert!(!loc.is_null());
        let info = native_get_current_input_method_info(thread.clone(), Parameters::default())
            .await?
            .expect("info");
        assert_eq!(info.as_string()?, "com.apple.keylayout.US");
        assert_eq!(
            native_end_composition(thread.clone(), Parameters::new(vec![Value::Long(0)]))?,
            None
        );
        assert_eq!(
            native_handle_event(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), Value::Object(None)]),
            )?,
            None
        );
        assert_eq!(
            native_notify_peer(
                thread.clone(),
                Parameters::new(vec![Value::Long(0), Value::Object(None)]),
            )?,
            None
        );
        assert_eq!(
            set_native_locale(
                thread,
                Parameters::new(vec![Value::Object(None), Value::from(true)]),
            )?,
            Some(Value::from(true))
        );
        Ok(())
    }
}
