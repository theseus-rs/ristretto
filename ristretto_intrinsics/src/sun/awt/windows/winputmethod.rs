use crate::sun::awt::windows::wobjectpeer::{Win32AwtState, Win32ImeContext};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{JavaObject, Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method("sun/awt/windows/WInputMethod.createNativeContext()I", Any)]
pub fn create_native_context<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let id = win_state.next_ime_context_id();
    win_state
        .ime_contexts
        .write()
        .insert(id, Win32ImeContext::default());
    Ok(Some(Value::Int(id)))
}

#[intrinsic_method("sun/awt/windows/WInputMethod.destroyNativeContext(I)V", Any)]
pub fn destroy_native_context<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let context = parameters.pop_int()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    if let Some(ws) = Win32AwtState::try_for_vm(vm.as_ref()) {
        ws.ime_contexts.write().remove(&context);
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/windows/WInputMethod.disableNativeIME(Lsun/awt/windows/WComponentPeer;)V",
    Any
)]
pub fn disable_native_ime<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _peer = parameters.pop_reference()?;
    let _this = parameters.pop().ok();
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/windows/WInputMethod.enableNativeIME(Lsun/awt/windows/WComponentPeer;IZ)V",
    Any
)]
pub fn enable_native_ime<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _use_native_comp_window = parameters.pop_bool()?;
    let _context = parameters.pop_int()?;
    let _peer = parameters.pop_reference()?;
    let _this = parameters.pop().ok();
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WInputMethod.endCompositionNative(IZ)V", Any)]
pub fn end_composition_native<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _flag = parameters.pop_bool()?;
    let context = parameters.pop_int()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    if let Some(ws) = Win32AwtState::try_for_vm(vm.as_ref())
        && let Some(ctx) = ws.ime_contexts.write().get_mut(&context)
    {
        ctx.composition.clear();
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WInputMethod.getConversionStatus(I)I", Any)]
pub fn get_conversion_status<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let context = parameters.pop_int()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let mode = Win32AwtState::try_for_vm(vm.as_ref())
        .and_then(|ws| {
            ws.ime_contexts
                .read()
                .get(&context)
                .map(|c| c.conversion_mode)
        })
        .unwrap_or(0);
    Ok(Some(Value::Int(mode)))
}

#[intrinsic_method(
    "sun/awt/windows/WInputMethod.getNativeIMMDescription()Ljava/lang/String;",
    Any
)]
pub async fn get_native_immdescription<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    let desc = "Ristretto Windows Input Method".to_object(&thread).await?;
    Ok(Some(desc))
}

#[intrinsic_method(
    "sun/awt/windows/WInputMethod.getNativeLocale()Ljava/util/Locale;",
    Any
)]
pub async fn get_native_locale<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let tag = {
        let vm = thread.vm()?;
        Win32AwtState::try_for_vm(vm.as_ref())
            .map_or_else(|| "en-US".to_string(), |ws| ws.ime_locale.read().clone())
    };
    let tag_val = tag.to_object(&thread).await?;
    let locale = thread
        .invoke(
            "java/util/Locale",
            "forLanguageTag(Ljava/lang/String;)Ljava/util/Locale;",
            &[tag_val],
        )
        .await?;
    Ok(locale)
}

#[intrinsic_method("sun/awt/windows/WInputMethod.getOpenStatus(I)Z", Any)]
pub fn get_open_status<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let context = parameters.pop_int()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let open = Win32AwtState::try_for_vm(vm.as_ref())
        .and_then(|ws| ws.ime_contexts.read().get(&context).map(|c| c.open))
        .unwrap_or(false);
    Ok(Some(Value::from(open)))
}

#[intrinsic_method(
    "sun/awt/windows/WInputMethod.handleNativeIMEEvent(Lsun/awt/windows/WComponentPeer;Ljava/awt/AWTEvent;)V",
    Any
)]
pub fn handle_native_imeevent<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _event = parameters.pop_reference()?;
    let _peer = parameters.pop_reference()?;
    let _this = parameters.pop().ok();
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WInputMethod.isCompositionStringAvailable(I)Z", Any)]
pub fn is_composition_string_available<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let context = parameters.pop_int()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let avail = Win32AwtState::try_for_vm(vm.as_ref())
        .and_then(|ws| {
            ws.ime_contexts
                .read()
                .get(&context)
                .map(|c| !c.composition.is_empty())
        })
        .unwrap_or(false);
    Ok(Some(Value::from(avail)))
}

#[intrinsic_method(
    "sun/awt/windows/WInputMethod.openCandidateWindow(Lsun/awt/windows/WComponentPeer;II)V",
    Any
)]
pub fn open_candidate_window<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _y = parameters.pop_int()?;
    let _x = parameters.pop_int()?;
    let _peer = parameters.pop_reference()?;
    let _this = parameters.pop().ok();
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WInputMethod.setConversionStatus(II)V", Any)]
pub fn set_conversion_status<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let request = parameters.pop_int()?;
    let context = parameters.pop_int()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    if let Some(ws) = Win32AwtState::try_for_vm(vm.as_ref())
        && let Some(ctx) = ws.ime_contexts.write().get_mut(&context)
    {
        ctx.conversion_mode = request;
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/windows/WInputMethod.setNativeLocale(Ljava/lang/String;Z)Z",
    Any
)]
pub fn set_native_locale<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _on_activate = parameters.pop_bool()?;
    let locale_val = parameters.pop()?;
    if locale_val.is_null() {
        return Ok(Some(Value::from(false)));
    }
    let locale_str = locale_val.as_string()?.replace('_', "-");
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    *win_state.ime_locale.write() = locale_str;
    Ok(Some(Value::from(true)))
}

#[intrinsic_method("sun/awt/windows/WInputMethod.setOpenStatus(IZ)V", Any)]
pub fn set_open_status<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let flag = parameters.pop_bool()?;
    let context = parameters.pop_int()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    if let Some(ws) = Win32AwtState::try_for_vm(vm.as_ref())
        && let Some(ctx) = ws.ime_contexts.write().get_mut(&context)
    {
        ctx.open = flag;
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/windows/WInputMethod.setStatusWindowVisible(Lsun/awt/windows/WComponentPeer;Z)V",
    Any
)]
pub fn set_status_window_visible<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _visible = parameters.pop_bool()?;
    let _peer = parameters.pop_reference()?;
    let _this = parameters.pop().ok();
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_winputmethod_methods() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let ctx = create_native_context(thread.clone(), Parameters::default())?
            .expect("ctx")
            .as_i32()?;
        assert!(ctx > 0);
        assert_eq!(
            enable_native_ime(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Int(ctx),
                    Value::from(true)
                ]),
            )?,
            None
        );
        assert_eq!(
            set_open_status(
                thread.clone(),
                Parameters::new(vec![Value::Int(ctx), Value::from(true)]),
            )?,
            None
        );
        assert_eq!(
            get_open_status(thread.clone(), Parameters::new(vec![Value::Int(ctx)]))?,
            Some(Value::from(true))
        );
        assert_eq!(
            set_conversion_status(
                thread.clone(),
                Parameters::new(vec![Value::Int(ctx), Value::Int(1)]),
            )?,
            None
        );
        assert_eq!(
            get_conversion_status(thread.clone(), Parameters::new(vec![Value::Int(ctx)]))?,
            Some(Value::Int(1))
        );
        assert_eq!(
            is_composition_string_available(
                thread.clone(),
                Parameters::new(vec![Value::Int(ctx)]),
            )?,
            Some(Value::from(false))
        );
        assert_eq!(
            end_composition_native(
                thread.clone(),
                Parameters::new(vec![Value::Int(ctx), Value::from(false)]),
            )?,
            None
        );
        assert!(
            get_native_immdescription(thread.clone(), Parameters::default())
                .await?
                .is_some()
        );
        assert!(
            get_native_locale(thread.clone(), Parameters::default())
                .await?
                .is_some()
        );
        let loc = "en_US".to_object(&thread).await?;
        assert_eq!(
            set_native_locale(
                thread.clone(),
                Parameters::new(vec![loc, Value::from(true)]),
            )?,
            Some(Value::from(true))
        );
        assert_eq!(
            handle_native_imeevent(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), Value::Object(None)]),
            )?,
            None
        );
        assert_eq!(
            open_candidate_window(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), Value::Int(0), Value::Int(0)]),
            )?,
            None
        );
        assert_eq!(
            set_status_window_visible(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), Value::from(false)]),
            )?,
            None
        );
        assert_eq!(
            disable_native_ime(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        assert_eq!(
            destroy_native_context(thread, Parameters::new(vec![Value::Int(ctx)]))?,
            None
        );
        Ok(())
    }
}
