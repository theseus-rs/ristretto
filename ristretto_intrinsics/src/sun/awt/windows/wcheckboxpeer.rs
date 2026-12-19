use crate::sun::awt::display_state::AwtDisplayState;
use crate::sun::awt::windows::wobjectpeer::{
    Win32AwtState, Win32WidgetKind, create_child_peer, paint_widget, peer_hwnd,
};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method(
    "sun/awt/windows/WCheckboxPeer.create(Lsun/awt/windows/WComponentPeer;)V",
    Any
)]
pub fn create<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let parent = parameters.pop()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let vm = thread.vm()?;
    let hwnd = create_child_peer(vm.as_ref(), &this, &parent, Win32WidgetKind::Checkbox)?;
    paint_widget(vm.as_ref(), hwnd);
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WCheckboxPeer.getCheckMarkSize()I", Any)]
pub fn get_check_mark_size<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Int(13)))
}

#[intrinsic_method(
    "sun/awt/windows/WCheckboxPeer.setCheckboxGroup(Ljava/awt/CheckboxGroup;)V",
    Any
)]
pub fn set_checkbox_group<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let group = parameters.pop()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 {
        let vm = thread.vm()?;
        if let Some(win_state) = Win32AwtState::try_for_vm(vm.as_ref())
            && let Some(w) = win_state.widgets.write().get_mut(&hwnd)
        {
            w.is_radio = !group.is_null();
        }
        paint_widget(vm.as_ref(), hwnd);
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WCheckboxPeer.setLabel(Ljava/lang/String;)V", Any)]
pub fn set_label<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let label_val = parameters.pop()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let label = if label_val.is_null() {
        String::new()
    } else {
        label_val.as_string()?
    };
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 {
        let vm = thread.vm()?;
        if let Some(state) = AwtDisplayState::try_for_vm(vm.as_ref())
            && let Some(rec) = state.windows.write().get_mut(&hwnd)
        {
            rec.widget_label.clone_from(&label);
        }
        if let Some(win_state) = Win32AwtState::try_for_vm(vm.as_ref())
            && let Some(w) = win_state.widgets.write().get_mut(&hwnd)
        {
            w.label = label;
        }
        paint_widget(vm.as_ref(), hwnd);
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WCheckboxPeer.setState(Z)V", Any)]
pub fn set_state<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let checked = parameters.pop_bool()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 {
        let vm = thread.vm()?;
        if let Some(state) = AwtDisplayState::try_for_vm(vm.as_ref())
            && let Some(rec) = state.windows.write().get_mut(&hwnd)
        {
            rec.widget_checked = checked;
        }
        if let Some(win_state) = Win32AwtState::try_for_vm(vm.as_ref())
            && let Some(w) = win_state.widgets.write().get_mut(&hwnd)
        {
            w.checked = checked;
        }
        paint_widget(vm.as_ref(), hwnd);
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_wcheckboxpeer_methods() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            create(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        assert_eq!(
            get_check_mark_size(thread.clone(), Parameters::default())?,
            Some(Value::Int(13))
        );
        assert_eq!(
            set_checkbox_group(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        assert_eq!(
            set_label(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        assert_eq!(
            set_state(thread, Parameters::new(vec![Value::from(true)]))?,
            None
        );
        Ok(())
    }
}
