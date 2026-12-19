use crate::sun::awt::windows::wobjectpeer::{
    Win32AwtState, Win32WidgetKind, create_child_peer, paint_widget, peer_hwnd,
};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

fn extract_items(val: &Value) -> Vec<String> {
    if val.is_null() {
        return Vec::new();
    }
    let Ok((_cls, elems)) = val.as_class_vec_ref() else {
        return Vec::new();
    };
    elems
        .iter()
        .map(|elem| elem.as_string().unwrap_or_default())
        .collect()
}

#[intrinsic_method("sun/awt/windows/WListPeer.addItems([Ljava/lang/String;II)V", Any)]
pub fn add_items<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _width = parameters.pop_int()?;
    let index = parameters.pop_int()?;
    let items_val = parameters.pop()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 {
        let new_items = extract_items(&items_val);
        let vm = thread.vm()?;
        if let Some(win_state) = Win32AwtState::try_for_vm(vm.as_ref())
            && let Some(w) = win_state.widgets.write().get_mut(&hwnd)
        {
            let pos = if index < 0 {
                w.items.len()
            } else {
                usize::try_from(index).unwrap_or(0).min(w.items.len())
            };
            for (offset, item) in new_items.into_iter().enumerate() {
                w.items.insert(pos + offset, item);
            }
        }
        paint_widget(vm.as_ref(), hwnd);
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/windows/WListPeer.create(Lsun/awt/windows/WComponentPeer;)V",
    Any
)]
pub fn create<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let parent = parameters.pop()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let vm = thread.vm()?;
    let hwnd = create_child_peer(vm.as_ref(), &this, &parent, Win32WidgetKind::List)?;
    paint_widget(vm.as_ref(), hwnd);
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WListPeer.delItems(II)V", Any)]
pub fn del_items<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let end = parameters.pop_int()?;
    let start = parameters.pop_int()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 && start >= 0 && end >= start {
        let vm = thread.vm()?;
        if let Some(win_state) = Win32AwtState::try_for_vm(vm.as_ref())
            && let Some(w) = win_state.widgets.write().get_mut(&hwnd)
        {
            let s = usize::try_from(start).unwrap_or(0).min(w.items.len());
            let e = usize::try_from(end.saturating_add(1))
                .unwrap_or(w.items.len())
                .min(w.items.len());
            if s < e {
                w.items.drain(s..e);
                w.selected.retain(|&idx| idx < w.items.len());
            }
        }
        paint_widget(vm.as_ref(), hwnd);
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WListPeer.deselect(I)V", Any)]
pub fn deselect<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let pos = parameters.pop_int()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 && pos >= 0 {
        let idx = usize::try_from(pos).unwrap_or(usize::MAX);
        let vm = thread.vm()?;
        if let Some(win_state) = Win32AwtState::try_for_vm(vm.as_ref())
            && let Some(w) = win_state.widgets.write().get_mut(&hwnd)
        {
            w.selected.retain(|&s| s != idx);
        }
        paint_widget(vm.as_ref(), hwnd);
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WListPeer.getMaxWidth()I", Any)]
pub fn get_max_width<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    let vm = thread.vm()?;
    let max_w = if hwnd != 0
        && let Some(win_state) = Win32AwtState::try_for_vm(vm.as_ref())
        && let Some(w) = win_state.widgets.read().get(&hwnd)
    {
        w.items
            .iter()
            .map(|s| i32::try_from(s.chars().count()).unwrap_or(0) * 7 + 12)
            .max()
            .unwrap_or(0)
    } else {
        0
    };
    Ok(Some(Value::Int(max_w)))
}

#[intrinsic_method("sun/awt/windows/WListPeer.isSelected(I)Z", Any)]
pub fn is_selected<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let index = parameters.pop_int()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    let selected = if hwnd != 0 && index >= 0 {
        let idx = usize::try_from(index).unwrap_or(usize::MAX);
        let vm = thread.vm()?;
        Win32AwtState::try_for_vm(vm.as_ref())
            .and_then(|ws| {
                ws.widgets
                    .read()
                    .get(&hwnd)
                    .map(|w| w.selected.contains(&idx))
            })
            .unwrap_or(false)
    } else {
        false
    };
    Ok(Some(Value::from(selected)))
}

#[intrinsic_method("sun/awt/windows/WListPeer.makeVisible(I)V", Any)]
pub fn make_visible<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _pos = parameters.pop_int()?;
    let _this = parameters.pop().ok();
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WListPeer.select(I)V", Any)]
pub fn select<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let pos = parameters.pop_int()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 && pos >= 0 {
        let idx = usize::try_from(pos).unwrap_or(0);
        let vm = thread.vm()?;
        if let Some(win_state) = Win32AwtState::try_for_vm(vm.as_ref())
            && let Some(w) = win_state.widgets.write().get_mut(&hwnd)
        {
            if w.multiple_select {
                if !w.selected.contains(&idx) {
                    w.selected.push(idx);
                }
            } else {
                w.selected = vec![idx];
            }
        }
        paint_widget(vm.as_ref(), hwnd);
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WListPeer.setMultipleSelections(Z)V", Any)]
pub fn set_multiple_selections<T: Thread + 'static>(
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
            w.multiple_select = on;
            if !on && w.selected.len() > 1 {
                w.selected.truncate(1);
            }
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WListPeer.updateMaxItemWidth()V", Any)]
pub fn update_max_item_width<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_wlistpeer_methods() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            create(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        assert_eq!(
            add_items(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), Value::Int(0), Value::Int(0)]),
            )?,
            None
        );
        assert_eq!(
            del_items(
                thread.clone(),
                Parameters::new(vec![Value::Int(0), Value::Int(0)]),
            )?,
            None
        );
        assert_eq!(
            select(thread.clone(), Parameters::new(vec![Value::Int(0)]))?,
            None
        );
        assert_eq!(
            deselect(thread.clone(), Parameters::new(vec![Value::Int(0)]))?,
            None
        );
        assert_eq!(
            get_max_width(thread.clone(), Parameters::default())?,
            Some(Value::Int(0))
        );
        assert_eq!(
            is_selected(thread.clone(), Parameters::new(vec![Value::Int(0)]))?,
            Some(Value::from(false))
        );
        assert_eq!(
            make_visible(thread.clone(), Parameters::new(vec![Value::Int(0)]))?,
            None
        );
        assert_eq!(
            set_multiple_selections(thread.clone(), Parameters::new(vec![Value::from(true)]))?,
            None
        );
        assert_eq!(update_max_item_width(thread, Parameters::default())?, None);
        Ok(())
    }
}
