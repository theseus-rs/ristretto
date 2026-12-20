use crate::sun::awt::windows::wobjectpeer::{
    Win32AwtState, Win32WidgetKind, create_child_peer, paint_widget, peer_hwnd, target_int_field,
};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method(
    "sun/awt/windows/WScrollbarPeer.create(Lsun/awt/windows/WComponentPeer;)V",
    Any
)]
pub fn create<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let parent = parameters.pop()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let vm = thread.vm()?;
    let hwnd = create_child_peer(vm.as_ref(), &this, &parent, Win32WidgetKind::Scrollbar)?;
    let orient = target_int_field(&this, "orientation", 1);
    if let Some(win_state) = Win32AwtState::try_for_vm(vm.as_ref())
        && let Some(w) = win_state.widgets.write().get_mut(&hwnd)
    {
        w.orientation = orient;
    }
    paint_widget(vm.as_ref(), hwnd);
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WScrollbarPeer.getScrollbarSize(I)I", Any)]
pub fn get_scrollbar_size<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _orientation = parameters.pop_int()?;
    Ok(Some(Value::Int(17)))
}

#[intrinsic_method("sun/awt/windows/WScrollbarPeer.setLineIncrement(I)V", Any)]
pub fn set_line_increment<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let increment = parameters.pop_int()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 {
        let vm = thread.vm()?;
        if let Some(win_state) = Win32AwtState::try_for_vm(vm.as_ref())
            && let Some(w) = win_state.widgets.write().get_mut(&hwnd)
        {
            w.line_inc = increment;
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WScrollbarPeer.setPageIncrement(I)V", Any)]
pub fn set_page_increment<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let increment = parameters.pop_int()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 {
        let vm = thread.vm()?;
        if let Some(win_state) = Win32AwtState::try_for_vm(vm.as_ref())
            && let Some(w) = win_state.widgets.write().get_mut(&hwnd)
        {
            w.page_inc = increment;
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WScrollbarPeer.setValues(IIII)V", Any)]
pub fn set_values<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let maximum = parameters.pop_int()?;
    let minimum = parameters.pop_int()?;
    let visible = parameters.pop_int()?;
    let value = parameters.pop_int()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 {
        let vm = thread.vm()?;
        if let Some(win_state) = Win32AwtState::try_for_vm(vm.as_ref())
            && let Some(w) = win_state.widgets.write().get_mut(&hwnd)
        {
            w.scroll_value = value;
            w.scroll_visible = visible;
            w.scroll_min = minimum;
            w.scroll_max = maximum;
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
    async fn test_wscrollbarpeer_methods() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            create(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        assert_eq!(
            get_scrollbar_size(thread.clone(), Parameters::new(vec![Value::Int(0)]))?,
            Some(Value::Int(17))
        );
        assert_eq!(
            set_line_increment(thread.clone(), Parameters::new(vec![Value::Int(1)]))?,
            None
        );
        assert_eq!(
            set_page_increment(thread.clone(), Parameters::new(vec![Value::Int(10)]))?,
            None
        );
        assert_eq!(
            set_values(
                thread,
                Parameters::new(vec![
                    Value::Int(0),
                    Value::Int(10),
                    Value::Int(0),
                    Value::Int(100),
                ]),
            )?,
            None
        );
        Ok(())
    }
}
