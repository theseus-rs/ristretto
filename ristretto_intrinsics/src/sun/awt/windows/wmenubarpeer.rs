use crate::sun::awt::windows::wobjectpeer::{
    Win32AwtState, Win32MenuRecord, paint_menubar_for_frame, peer_hwnd, peer_pdata,
    set_peer_handles,
};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method("sun/awt/windows/WMenuBarPeer.addMenu(Ljava/awt/Menu;)V", Any)]
pub fn add_menu<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let menu = parameters.pop()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let mb_id = peer_pdata(&this);
    if mb_id != 0 {
        let vm = thread.vm()?;
        let win_state = Win32AwtState::for_vm(vm.as_ref())?;
        let menu_label = if !menu.is_null()
            && let Ok(obj) = menu.as_object_ref()
            && let Ok(v) = obj.value("label")
            && !v.is_null()
        {
            v.as_string().unwrap_or_default()
        } else {
            String::new()
        };
        let menu_id = win_state.next_handle();
        let frame_hwnd = {
            let mut menus = win_state.menus.write();
            menus.insert(
                menu_id,
                Win32MenuRecord {
                    label: menu_label,
                    parent: mb_id,
                    ..Win32MenuRecord::default()
                },
            );
            if let Some(mb) = menus.get_mut(&mb_id) {
                mb.children.push(menu_id);
                mb.parent
            } else {
                0
            }
        };
        if frame_hwnd != 0 {
            paint_menubar_for_frame(vm.as_ref(), frame_hwnd);
        }
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/windows/WMenuBarPeer.create(Lsun/awt/windows/WFramePeer;)V",
    Any
)]
pub fn create<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let frame = parameters.pop()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let handle = win_state.next_handle();
    let frame_hwnd = peer_hwnd(&frame);
    win_state.menus.write().insert(
        handle,
        Win32MenuRecord {
            parent: frame_hwnd,
            ..Win32MenuRecord::default()
        },
    );
    set_peer_handles(&this, handle);
    if frame_hwnd != 0 {
        win_state.window_menubar.write().insert(frame_hwnd, handle);
        paint_menubar_for_frame(vm.as_ref(), frame_hwnd);
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WMenuBarPeer.delMenu(I)V", Any)]
pub fn del_menu<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let index = parameters.pop_int()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let mb_id = peer_pdata(&this);
    if mb_id != 0 && index >= 0 {
        let idx = usize::try_from(index).unwrap_or(usize::MAX);
        let vm = thread.vm()?;
        if let Some(win_state) = Win32AwtState::try_for_vm(vm.as_ref()) {
            let frame_hwnd = {
                let mut menus = win_state.menus.write();
                if let Some(mb) = menus.get_mut(&mb_id) {
                    if idx < mb.children.len() {
                        mb.children.remove(idx);
                    }
                    mb.parent
                } else {
                    0
                }
            };
            if frame_hwnd != 0 {
                paint_menubar_for_frame(vm.as_ref(), frame_hwnd);
            }
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_wmenubarpeer_methods() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            create(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        assert_eq!(
            add_menu(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        assert_eq!(
            del_menu(thread, Parameters::new(vec![Value::Int(0)]))?,
            None
        );
        Ok(())
    }
}
