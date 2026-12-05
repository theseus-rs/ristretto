use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaError;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method("sun/awt/X11/XlibWrapper.ExitSecondaryLoop()V", Any)]
pub fn exit_secondary_loop<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.ExitSecondaryLoop()V".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.IsKanaKeyboard(J)Z", Any)]
pub fn is_kana_keyboard<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.IsKanaKeyboard(J)Z".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.IsKeypadKey(J)Z", Any)]
pub fn is_keypad_key<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _keysym = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.IsKeypadKey(J)Z".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.IsSunKeyboard(J)Z", Any)]
pub fn is_sun_keyboard<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.IsSunKeyboard(J)Z".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.IsXsunKPBehavior(J)Z", Any)]
pub fn is_xsun_kpbehavior<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.IsXsunKPBehavior(J)Z".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XChangeActivePointerGrab(JIJJ)V", Any)]
pub fn xchange_active_pointer_grab<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _time = parameters.pop_long()?;
    let _cursor = parameters.pop_long()?;
    let _mask = parameters.pop_int()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XChangeActivePointerGrab(JIJJ)V".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XConvertCase(JJJ)V", Any)]
pub fn xconvert_case<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _keysym_uppercase = parameters.pop_long()?;
    let _keysym_lowercase = parameters.pop_long()?;
    let _keysym = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XConvertCase(JJJ)V".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XEventsQueued(JI)I", Any)]
pub fn xevents_queued<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _mode = parameters.pop_int()?;
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XEventsQueued(JI)I".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XFilterEvent(JJ)Z", Any)]
pub fn xfilter_event<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _window = parameters.pop_long()?;
    let _ptr = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XFilterEvent(JJ)Z".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XFreeModifiermap(J)V", Any)]
pub fn xfree_modifiermap<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _keymap = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XFreeModifiermap(J)V".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XGetInputFocus(J)J", Any)]
pub fn xget_input_focus<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XGetInputFocus(J)J".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XGetModifierMapping(J)J", Any)]
pub fn xget_modifier_mapping<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XGetModifierMapping(J)J".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XGetPointerMapping(JJI)I", Any)]
pub fn xget_pointer_mapping<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _button_number = parameters.pop_int()?;
    let _map = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XGetPointerMapping(JJI)I".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XGrabKeyboard(JJIIIJ)I", Any)]
pub fn xgrab_keyboard<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _time = parameters.pop_long()?;
    let _keyboard_mode = parameters.pop_int()?;
    let _pointer_mode = parameters.pop_int()?;
    let _owner_events = parameters.pop_int()?;
    let _grab_window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XGrabKeyboard(JJIIIJ)I".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XGrabPointer(JJIIIIJJJ)I", Any)]
pub fn xgrab_pointer<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _time = parameters.pop_long()?;
    let _cursor = parameters.pop_long()?;
    let _confine_to = parameters.pop_long()?;
    let _keyboard_mode = parameters.pop_int()?;
    let _pointer_mode = parameters.pop_int()?;
    let _event_mask = parameters.pop_int()?;
    let _owner_events = parameters.pop_int()?;
    let _grab_window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XGrabPointer(JJIIIIJJJ)I".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XKeycodeToKeysym(JII)J", Any)]
pub fn xkeycode_to_keysym<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _index = parameters.pop_int()?;
    let _keycode = parameters.pop_int()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XKeycodeToKeysym(JII)J".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XKeysymToKeycode(JJ)I", Any)]
pub fn xkeysym_to_keycode<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _keysym = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XKeysymToKeycode(JJ)I".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XMaskEvent(JJJ)V", Any)]
pub fn xmask_event<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _event_return = parameters.pop_long()?;
    let _event_mask = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XMaskEvent(JJJ)V".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XNextEvent(JJ)V", Any)]
pub fn xnext_event<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _ptr = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XNextEvent(JJ)V".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XNextSecondaryLoopEvent(JJ)Z", Any)]
pub fn xnext_secondary_loop_event<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _ptr = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XNextSecondaryLoopEvent(JJ)Z".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XPeekEvent(JJ)V", Any)]
pub fn xpeek_event<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _ptr = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XPeekEvent(JJ)V".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XPutBackEvent(JJ)V", Any)]
pub fn xput_back_event<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _event = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XPutBackEvent(JJ)V".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XQueryKeymap(JJ)V", Any)]
pub fn xquery_keymap<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _vector = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XQueryKeymap(JJ)V".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XQueryPointer(JJJJJJJJJ)Z", Any)]
pub fn xquery_pointer<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _mask_return = parameters.pop_long()?;
    let _win_y_return = parameters.pop_long()?;
    let _win_x_return = parameters.pop_long()?;
    let _root_y_return = parameters.pop_long()?;
    let _root_x_return = parameters.pop_long()?;
    let _child_return = parameters.pop_long()?;
    let _root_return = parameters.pop_long()?;
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XQueryPointer(JJJJJJJJJ)Z".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XRefreshKeyboardMapping(J)V", Any)]
pub fn xrefresh_keyboard_mapping<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _event = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XRefreshKeyboardMapping(J)V".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XSelectInput(JJJ)V", Any)]
pub fn xselect_input<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _event_mask = parameters.pop_long()?;
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XSelectInput(JJJ)V".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XSendEvent(JJZJJ)I", Any)]
pub fn xsend_event<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _event = parameters.pop_long()?;
    let _event_mask = parameters.pop_long()?;
    let _propagate = parameters.pop_bool()?;
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XSendEvent(JJZJJ)I".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XSetInputFocus(JJ)V", Any)]
pub fn xset_input_focus<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XSetInputFocus(JJ)V".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XSetInputFocus2(JJJ)V", Any)]
pub fn xset_input_focus2<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _time = parameters.pop_long()?;
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XSetInputFocus2(JJJ)V".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XUngrabKeyboard(JJ)V", Any)]
pub fn xungrab_keyboard<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _time = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XUngrabKeyboard(JJ)V".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XUngrabPointer(JJ)V", Any)]
pub fn xungrab_pointer<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _time = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XUngrabPointer(JJ)V".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XWindowEvent(JJJJ)V", Any)]
pub fn xwindow_event<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _event_return = parameters.pop_long()?;
    let _event_mask = parameters.pop_long()?;
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XWindowEvent(JJJJ)V".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XkbFreeKeyboard(JJZ)V", Any)]
pub fn xkb_free_keyboard<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _free_all = parameters.pop_bool()?;
    let _which = parameters.pop_long()?;
    let _xkb = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XkbFreeKeyboard(JJZ)V".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XkbGetEffectiveGroup(J)I", Any)]
pub fn xkb_get_effective_group<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XkbGetEffectiveGroup(J)I".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XkbGetMap(JJJ)J", Any)]
pub fn xkb_get_map<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _device_spec = parameters.pop_long()?;
    let _which = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XkbGetMap(JJJ)J".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XkbGetUpdatedMap(JJJ)J", Any)]
pub fn xkb_get_updated_map<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _xkb = parameters.pop_long()?;
    let _which = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XkbGetUpdatedMap(JJJ)J".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XkbKeycodeToKeysym(JIII)J", Any)]
pub fn xkb_keycode_to_keysym<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _level = parameters.pop_int()?;
    let _group = parameters.pop_int()?;
    let _keycode = parameters.pop_int()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XkbKeycodeToKeysym(JIII)J".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XkbLibraryVersion(JJ)Z", Any)]
pub fn xkb_library_version<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _lib_minor_in_out = parameters.pop_long()?;
    let _lib_major_in_out = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XkbLibraryVersion(JJ)Z".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XkbQueryExtension(JJJJJJ)Z", Any)]
pub fn xkb_query_extension<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _minor_in_out = parameters.pop_long()?;
    let _major_in_out = parameters.pop_long()?;
    let _error_rtrn = parameters.pop_long()?;
    let _event_rtrn = parameters.pop_long()?;
    let _opcode_rtrn = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XkbQueryExtension(JJJJJJ)Z".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XkbSelectEventDetails(JJJJJ)V", Any)]
pub fn xkb_select_event_details<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _values_for_bits = parameters.pop_long()?;
    let _bits_to_change = parameters.pop_long()?;
    let _event_type = parameters.pop_long()?;
    let _device = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XkbSelectEventDetails(JJJJJ)V".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XkbSelectEvents(JJJJ)V", Any)]
pub fn xkb_select_events<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _values_for_bits = parameters.pop_long()?;
    let _bits_to_change = parameters.pop_long()?;
    let _device = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XkbSelectEvents(JJJJ)V".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XkbSetDetectableAutoRepeat(JZ)V", Any)]
pub fn xkb_set_detectable_auto_repeat<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _detectable = parameters.pop_bool()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XkbSetDetectableAutoRepeat(JZ)V".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XkbTranslateKeyCode(JIJJJ)Z", Any)]
pub fn xkb_translate_key_code<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _keysym_rtrn = parameters.pop_long()?;
    let _mods_rtrn = parameters.pop_long()?;
    let _mods = parameters.pop_long()?;
    let _keycode = parameters.pop_int()?;
    let _xkb = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XkbTranslateKeyCode(JIJJJ)Z".to_string(),
    )
    .into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_exit_secondary_loop() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = exit_secondary_loop(thread, Parameters::default());
        assert_eq!(
            "sun/awt/X11/XlibWrapper.ExitSecondaryLoop()V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_is_kana_keyboard() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = is_kana_keyboard(thread, Parameters::new(vec![Value::Long(0)]));
        assert_eq!(
            "sun/awt/X11/XlibWrapper.IsKanaKeyboard(J)Z",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_is_keypad_key() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = is_keypad_key(thread, Parameters::new(vec![Value::Long(0)]));
        assert_eq!(
            "sun/awt/X11/XlibWrapper.IsKeypadKey(J)Z",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_is_sun_keyboard() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = is_sun_keyboard(thread, Parameters::new(vec![Value::Long(0)]));
        assert_eq!(
            "sun/awt/X11/XlibWrapper.IsSunKeyboard(J)Z",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_is_xsun_kpbehavior() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = is_xsun_kpbehavior(thread, Parameters::new(vec![Value::Long(0)]));
        assert_eq!(
            "sun/awt/X11/XlibWrapper.IsXsunKPBehavior(J)Z",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xchange_active_pointer_grab() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xchange_active_pointer_grab(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Int(0),
                Value::Long(0),
                Value::Long(0),
            ]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XChangeActivePointerGrab(JIJJ)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xconvert_case() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xconvert_case(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XConvertCase(JJJ)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xevents_queued() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xevents_queued(thread, Parameters::new(vec![Value::Long(0), Value::Int(0)]));
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XEventsQueued(JI)I",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xfilter_event() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xfilter_event(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XFilterEvent(JJ)Z",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xfree_modifiermap() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xfree_modifiermap(thread, Parameters::new(vec![Value::Long(0)]));
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XFreeModifiermap(J)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xget_input_focus() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xget_input_focus(thread, Parameters::new(vec![Value::Long(0)]));
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XGetInputFocus(J)J",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xget_modifier_mapping() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xget_modifier_mapping(thread, Parameters::new(vec![Value::Long(0)]));
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XGetModifierMapping(J)J",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xget_pointer_mapping() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xget_pointer_mapping(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0), Value::Int(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XGetPointerMapping(JJI)I",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xgrab_keyboard() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xgrab_keyboard(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Long(0),
            ]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XGrabKeyboard(JJIIIJ)I",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xgrab_pointer() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xgrab_pointer(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
            ]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XGrabPointer(JJIIIIJJJ)I",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xkeycode_to_keysym() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xkeycode_to_keysym(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Int(0), Value::Int(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XKeycodeToKeysym(JII)J",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xkeysym_to_keycode() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xkeysym_to_keycode(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XKeysymToKeycode(JJ)I",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xmask_event() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xmask_event(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XMaskEvent(JJJ)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xnext_event() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xnext_event(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XNextEvent(JJ)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xnext_secondary_loop_event() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xnext_secondary_loop_event(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XNextSecondaryLoopEvent(JJ)Z",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xpeek_event() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xpeek_event(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XPeekEvent(JJ)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xput_back_event() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xput_back_event(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XPutBackEvent(JJ)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xquery_keymap() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xquery_keymap(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XQueryKeymap(JJ)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xquery_pointer() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xquery_pointer(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
            ]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XQueryPointer(JJJJJJJJJ)Z",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xrefresh_keyboard_mapping() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xrefresh_keyboard_mapping(thread, Parameters::new(vec![Value::Long(0)]));
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XRefreshKeyboardMapping(J)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xselect_input() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xselect_input(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XSelectInput(JJJ)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xsend_event() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xsend_event(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(0),
                Value::from(false),
                Value::Long(0),
                Value::Long(0),
            ]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XSendEvent(JJZJJ)I",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xset_input_focus() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xset_input_focus(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XSetInputFocus(JJ)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xset_input_focus2() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xset_input_focus2(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XSetInputFocus2(JJJ)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xungrab_keyboard() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xungrab_keyboard(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XUngrabKeyboard(JJ)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xungrab_pointer() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xungrab_pointer(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XUngrabPointer(JJ)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xwindow_event() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xwindow_event(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
            ]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XWindowEvent(JJJJ)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xkb_free_keyboard() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xkb_free_keyboard(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0), Value::from(false)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XkbFreeKeyboard(JJZ)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xkb_get_effective_group() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xkb_get_effective_group(thread, Parameters::new(vec![Value::Long(0)]));
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XkbGetEffectiveGroup(J)I",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xkb_get_map() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xkb_get_map(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XkbGetMap(JJJ)J",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xkb_get_updated_map() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xkb_get_updated_map(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XkbGetUpdatedMap(JJJ)J",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xkb_keycode_to_keysym() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xkb_keycode_to_keysym(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
            ]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XkbKeycodeToKeysym(JIII)J",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xkb_library_version() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xkb_library_version(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XkbLibraryVersion(JJ)Z",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xkb_query_extension() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xkb_query_extension(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
            ]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XkbQueryExtension(JJJJJJ)Z",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xkb_select_event_details() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xkb_select_event_details(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
            ]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XkbSelectEventDetails(JJJJJ)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xkb_select_events() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xkb_select_events(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
            ]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XkbSelectEvents(JJJJ)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xkb_set_detectable_auto_repeat() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xkb_set_detectable_auto_repeat(
            thread,
            Parameters::new(vec![Value::Long(0), Value::from(false)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XkbSetDetectableAutoRepeat(JZ)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xkb_translate_key_code() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xkb_translate_key_code(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Int(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
            ]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XkbTranslateKeyCode(JIJJJ)Z",
            result.unwrap_err().to_string()
        );
    }
}
