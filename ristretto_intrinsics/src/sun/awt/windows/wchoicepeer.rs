use crate::sun::awt::windows::wcomponentpeer::reshape_peer_handle;
use crate::sun::awt::windows::wobjectpeer::{
    Win32AwtState, Win32WidgetKind, create_child_peer, paint_widget, peer_hwnd,
};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

fn extract_string_array(val: &Value) -> Vec<String> {
    if val.is_null() {
        return Vec::new();
    }
    let Ok((_cls, elems)) = val.as_class_vec_ref() else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(elems.len());
    for elem in &*elems {
        if let Ok(s) = elem.as_string() {
            out.push(s);
        } else {
            out.push(String::new());
        }
    }
    out
}

#[intrinsic_method("sun/awt/windows/WChoicePeer.addItems([Ljava/lang/String;I)V", Any)]
pub fn add_items<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let index = parameters.pop_int()?;
    let items_val = parameters.pop()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 {
        let new_items = extract_string_array(&items_val);
        let vm = thread.vm()?;
        if let Some(win_state) = Win32AwtState::try_for_vm(vm.as_ref())
            && let Some(w) = win_state.widgets.write().get_mut(&hwnd)
        {
            let pos = usize::try_from(index.max(0))
                .unwrap_or(0)
                .min(w.items.len());
            for (offset, item) in new_items.into_iter().enumerate() {
                w.items.insert(pos + offset, item);
            }
            if w.selected.is_empty() && !w.items.is_empty() {
                w.selected.push(0);
            }
        }
        paint_widget(vm.as_ref(), hwnd);
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WChoicePeer.closeList()V", Any)]
pub fn close_list<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/windows/WChoicePeer.create(Lsun/awt/windows/WComponentPeer;)V",
    Any
)]
pub fn create<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let parent = parameters.pop()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let vm = thread.vm()?;
    let hwnd = create_child_peer(vm.as_ref(), &this, &parent, Win32WidgetKind::Choice)?;
    paint_widget(vm.as_ref(), hwnd);
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WChoicePeer.remove(I)V", Any)]
pub fn remove<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let index = parameters.pop_int()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 && index >= 0 {
        let idx = usize::try_from(index).unwrap_or(usize::MAX);
        let vm = thread.vm()?;
        if let Some(win_state) = Win32AwtState::try_for_vm(vm.as_ref())
            && let Some(w) = win_state.widgets.write().get_mut(&hwnd)
            && idx < w.items.len()
        {
            w.items.remove(idx);
            w.selected.retain(|&s| s < w.items.len());
            if w.selected.is_empty() && !w.items.is_empty() {
                w.selected.push(0);
            }
        }
        paint_widget(vm.as_ref(), hwnd);
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WChoicePeer.removeAll()V", Any)]
pub fn remove_all<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 {
        let vm = thread.vm()?;
        if let Some(win_state) = Win32AwtState::try_for_vm(vm.as_ref())
            && let Some(w) = win_state.widgets.write().get_mut(&hwnd)
        {
            w.items.clear();
            w.selected.clear();
        }
        paint_widget(vm.as_ref(), hwnd);
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WChoicePeer.reshape(IIII)V", Any)]
pub fn reshape<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let height = parameters.pop_int()?;
    let width = parameters.pop_int()?;
    let y = parameters.pop_int()?;
    let x = parameters.pop_int()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let vm = thread.vm()?;
    reshape_peer_handle(vm.as_ref(), &this, x, y, width, height);
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WChoicePeer.select(I)V", Any)]
pub fn select<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let index = parameters.pop_int()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 && index >= 0 {
        let idx = usize::try_from(index).unwrap_or(0);
        let vm = thread.vm()?;
        if let Some(win_state) = Win32AwtState::try_for_vm(vm.as_ref())
            && let Some(w) = win_state.widgets.write().get_mut(&hwnd)
        {
            w.selected = vec![idx];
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
    async fn test_wchoicepeer_methods() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            create(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        assert_eq!(
            add_items(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), Value::Int(0)]),
            )?,
            None
        );
        assert_eq!(close_list(thread.clone(), Parameters::default())?, None);
        assert_eq!(
            select(thread.clone(), Parameters::new(vec![Value::Int(0)]))?,
            None
        );
        assert_eq!(
            remove(thread.clone(), Parameters::new(vec![Value::Int(0)]))?,
            None
        );
        assert_eq!(remove_all(thread.clone(), Parameters::default())?, None);
        assert_eq!(
            reshape(
                thread,
                Parameters::new(vec![
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(100),
                    Value::Int(24),
                ]),
            )?,
            None
        );
        Ok(())
    }
}
