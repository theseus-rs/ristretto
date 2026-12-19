use crate::sun::awt::windows::wobjectpeer::{
    Win32AwtState, Win32MenuRecord, peer_pdata, set_peer_handles, target_string_field,
};
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::{Any, LessThanOrEqual};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method("sun/awt/windows/WMenuPeer.addSeparator()V", LessThanOrEqual(JAVA_11))]
pub fn add_separator<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let menu_id = peer_pdata(&this);
    if menu_id != 0 {
        let vm = thread.vm()?;
        let win_state = Win32AwtState::for_vm(vm.as_ref())?;
        let sep_id = win_state.next_handle();
        let mut menus = win_state.menus.write();
        menus.insert(
            sep_id,
            Win32MenuRecord {
                label: "-".to_string(),
                parent: menu_id,
                ..Win32MenuRecord::default()
            },
        );
        if let Some(m) = menus.get_mut(&menu_id) {
            m.children.push(sep_id);
        }
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/windows/WMenuPeer.createMenu(Lsun/awt/windows/WMenuBarPeer;)V",
    Any
)]
pub fn create_menu<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let menu_bar = parameters.pop()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let handle = win_state.next_handle();
    let parent_id = peer_pdata(&menu_bar);
    let label = target_string_field(&this, "label");
    {
        let mut menus = win_state.menus.write();
        menus.insert(
            handle,
            Win32MenuRecord {
                label,
                parent: parent_id,
                ..Win32MenuRecord::default()
            },
        );
        if parent_id != 0
            && let Some(p) = menus.get_mut(&parent_id)
        {
            p.children.push(handle);
        }
    }
    set_peer_handles(&this, handle);
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/windows/WMenuPeer.createSubMenu(Lsun/awt/windows/WMenuPeer;)V",
    Any
)]
pub fn create_sub_menu<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let menu = parameters.pop()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let handle = win_state.next_handle();
    let parent_id = peer_pdata(&menu);
    let label = target_string_field(&this, "label");
    {
        let mut menus = win_state.menus.write();
        menus.insert(
            handle,
            Win32MenuRecord {
                label,
                parent: parent_id,
                ..Win32MenuRecord::default()
            },
        );
        if parent_id != 0
            && let Some(p) = menus.get_mut(&parent_id)
        {
            p.children.push(handle);
        }
    }
    set_peer_handles(&this, handle);
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WMenuPeer.delItem(I)V", Any)]
pub fn del_item<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let index = parameters.pop_int()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let menu_id = peer_pdata(&this);
    if menu_id != 0 && index >= 0 {
        let idx = usize::try_from(index).unwrap_or(usize::MAX);
        let vm = thread.vm()?;
        if let Some(win_state) = Win32AwtState::try_for_vm(vm.as_ref())
            && let Some(m) = win_state.menus.write().get_mut(&menu_id)
            && idx < m.children.len()
        {
            m.children.remove(idx);
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_wmenupeer_methods() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(add_separator(thread.clone(), Parameters::default())?, None);
        assert_eq!(
            create_menu(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        assert_eq!(
            create_sub_menu(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        assert_eq!(
            del_item(thread, Parameters::new(vec![Value::Int(0)]))?,
            None
        );
        Ok(())
    }
}
