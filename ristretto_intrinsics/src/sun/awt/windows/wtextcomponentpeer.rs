use crate::sun::awt::display_state::AwtDisplayState;
use crate::sun::awt::windows::wobjectpeer::{Win32AwtState, paint_widget, peer_hwnd};
use ristretto_classfile::JAVA_21;
use ristretto_classfile::VersionSpecification::{Any, LessThanOrEqual};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{JavaObject, Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method("sun/awt/windows/WTextComponentPeer.enableEditing(Z)V", Any)]
pub fn enable_editing<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let on = parameters.pop_bool()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 {
        let vm = thread.vm()?;
        if let Some(win_state) = Win32AwtState::try_for_vm(vm.as_ref())
            && let Some(w) = win_state.widgets.write().get_mut(&hwnd)
        {
            w.editable = on;
        }
        paint_widget(vm.as_ref(), hwnd);
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WTextComponentPeer.getSelectionEnd()I", Any)]
pub fn get_selection_end<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    let vm = thread.vm()?;
    let end = if hwnd != 0
        && let Some(win_state) = Win32AwtState::try_for_vm(vm.as_ref())
        && let Some(w) = win_state.widgets.read().get(&hwnd)
    {
        w.sel_end
    } else {
        0
    };
    Ok(Some(Value::Int(end)))
}

#[intrinsic_method("sun/awt/windows/WTextComponentPeer.getSelectionStart()I", Any)]
pub fn get_selection_start<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    let vm = thread.vm()?;
    let start = if hwnd != 0
        && let Some(win_state) = Win32AwtState::try_for_vm(vm.as_ref())
        && let Some(w) = win_state.widgets.read().get(&hwnd)
    {
        w.sel_start
    } else {
        0
    };
    Ok(Some(Value::Int(start)))
}

#[intrinsic_method("sun/awt/windows/WTextComponentPeer.getText()Ljava/lang/String;", Any)]
pub async fn get_text<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    let text = {
        let vm = thread.vm()?;
        if hwnd != 0
            && let Some(win_state) = Win32AwtState::try_for_vm(vm.as_ref())
            && let Some(w) = win_state.widgets.read().get(&hwnd)
        {
            w.label.clone()
        } else {
            String::new()
        }
    };
    let s = text.to_object(&thread).await?;
    Ok(Some(s))
}

#[intrinsic_method(
    "sun/awt/windows/WTextComponentPeer.initIDs()V",
    LessThanOrEqual(JAVA_21)
)]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WTextComponentPeer.select(II)V", Any)]
pub fn select<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let end = parameters.pop_int()?;
    let start = parameters.pop_int()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 {
        let vm = thread.vm()?;
        if let Some(win_state) = Win32AwtState::try_for_vm(vm.as_ref())
            && let Some(w) = win_state.widgets.write().get_mut(&hwnd)
        {
            let max_len = i32::try_from(w.label.chars().count()).unwrap_or(0);
            let s = start.clamp(0, max_len);
            let e = end.clamp(s, max_len);
            w.sel_start = s;
            w.sel_end = e;
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WTextComponentPeer.setText(Ljava/lang/String;)V", Any)]
pub fn set_text<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let text_val = parameters.pop()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let text = if text_val.is_null() {
        String::new()
    } else {
        text_val.as_string()?
    };
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 {
        let vm = thread.vm()?;
        if let Some(state) = AwtDisplayState::try_for_vm(vm.as_ref())
            && let Some(rec) = state.windows.write().get_mut(&hwnd)
        {
            rec.widget_label.clone_from(&text);
        }
        if let Some(win_state) = Win32AwtState::try_for_vm(vm.as_ref())
            && let Some(w) = win_state.widgets.write().get_mut(&hwnd)
        {
            let len = i32::try_from(text.chars().count()).unwrap_or(0);
            w.label = text;
            w.sel_start = w.sel_start.min(len);
            w.sel_end = w.sel_end.min(len);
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
    async fn test_wtextcomponentpeer_methods() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(init_ids(thread.clone(), Parameters::default())?, None);
        assert_eq!(
            enable_editing(thread.clone(), Parameters::new(vec![Value::from(true)]))?,
            None
        );
        assert_eq!(
            get_selection_start(thread.clone(), Parameters::default())?,
            Some(Value::Int(0))
        );
        assert_eq!(
            get_selection_end(thread.clone(), Parameters::default())?,
            Some(Value::Int(0))
        );
        assert!(
            get_text(thread.clone(), Parameters::default())
                .await?
                .is_some()
        );
        assert_eq!(
            select(
                thread.clone(),
                Parameters::new(vec![Value::Int(0), Value::Int(0)]),
            )?,
            None
        );
        assert_eq!(
            set_text(thread, Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        Ok(())
    }
}
