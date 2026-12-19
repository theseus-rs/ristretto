use crate::sun::awt::windows::wobjectpeer::{
    Win32AwtState, Win32MenuRecord, peer_pdata, set_peer_handles, target_bool_field,
    target_string_field,
};
use ristretto_classfile::VersionSpecification::{Any, Equal, LessThanOrEqual};
use ristretto_classfile::{JAVA_21, JAVA_25};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method("sun/awt/windows/WMenuItemPeer._dispose()V", Any)]
pub fn dispose<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let id = peer_pdata(&this);
    if id != 0 {
        let vm = thread.vm()?;
        if let Some(win_state) = Win32AwtState::try_for_vm(vm.as_ref()) {
            let mut menus = win_state.menus.write();
            if let Some(rec) = menus.remove(&id)
                && let Some(p) = menus.get_mut(&rec.parent)
            {
                p.children.retain(|&c| c != id);
            }
        }
        set_peer_handles(&this, 0);
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WMenuItemPeer._setFont(Ljava/awt/Font;)V", Any)]
pub fn set_font<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _font = parameters.pop_reference()?;
    let _this = parameters.pop().ok();
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WMenuItemPeer._setLabel()V", Equal(JAVA_25))]
pub fn set_label<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let id = peer_pdata(&this);
    if id != 0 {
        let label = target_string_field(&this, "label");
        let vm = thread.vm()?;
        if let Some(win_state) = Win32AwtState::try_for_vm(vm.as_ref())
            && let Some(m) = win_state.menus.write().get_mut(&id)
        {
            m.label = label;
        }
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/windows/WMenuItemPeer._setLabel(Ljava/lang/String;)V",
    LessThanOrEqual(JAVA_21)
)]
pub fn set_label_windows_le_v21<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let label_val = parameters.pop()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let id = peer_pdata(&this);
    if id != 0 {
        let label = if label_val.is_null() {
            String::new()
        } else {
            label_val.as_string()?
        };
        let vm = thread.vm()?;
        if let Some(win_state) = Win32AwtState::try_for_vm(vm.as_ref())
            && let Some(m) = win_state.menus.write().get_mut(&id)
        {
            m.label = label;
        }
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/windows/WMenuItemPeer.create(Lsun/awt/windows/WMenuPeer;)V",
    Any
)]
pub fn create<T: Thread + 'static>(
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
    let enabled = target_bool_field(&this, "enabled", true);
    let is_checkbox = !this.is_null()
        && this
            .as_object_ref()
            .ok()
            .and_then(|o| o.value("isCheckbox").ok())
            .and_then(|v| v.as_bool().ok())
            .unwrap_or(false);
    {
        let mut menus = win_state.menus.write();
        menus.insert(
            handle,
            Win32MenuRecord {
                label,
                enabled,
                checked: false,
                is_checkbox,
                parent: parent_id,
                children: Vec::new(),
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

#[intrinsic_method("sun/awt/windows/WMenuItemPeer.enable(Z)V", Any)]
pub fn enable<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let on = parameters.pop_bool()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let id = peer_pdata(&this);
    if id != 0 {
        let vm = thread.vm()?;
        if let Some(win_state) = Win32AwtState::try_for_vm(vm.as_ref())
            && let Some(m) = win_state.menus.write().get_mut(&id)
        {
            m.enabled = on;
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WMenuItemPeer.initIDs()V", Any)]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_wmenuitempeer_methods() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(init_ids(thread.clone(), Parameters::default())?, None);
        assert_eq!(
            create(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        assert_eq!(
            set_font(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        assert_eq!(set_label(thread.clone(), Parameters::default())?, None);
        assert_eq!(
            set_label_windows_le_v21(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        assert_eq!(
            enable(thread.clone(), Parameters::new(vec![Value::from(true)]))?,
            None
        );
        assert_eq!(dispose(thread, Parameters::default())?, None);
        Ok(())
    }
}
