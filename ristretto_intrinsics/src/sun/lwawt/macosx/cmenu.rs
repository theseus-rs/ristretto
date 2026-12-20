use crate::sun::awt::display_state::AwtDisplayState;
use crate::sun::lwawt::macosx::lwctoolkit::{MacMenuRecord, MacOsAwtState};
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::{Any, LessThanOrEqual};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method(
    "sun/lwawt/macosx/CMenu.nativeAddSeparator(J)V",
    LessThanOrEqual(JAVA_11)
)]
pub fn native_add_separator<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let menu_ptr = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let awt = AwtDisplayState::for_vm(vm.as_ref())?;
    let mac = MacOsAwtState::for_vm(vm.as_ref())?;
    let sep = awt.next_handle();
    let mut menus = mac.menus.write();
    menus.insert(
        sep,
        MacMenuRecord {
            parent: menu_ptr,
            is_separator: true,
            ..Default::default()
        },
    );
    if let Some(parent) = menus.get_mut(&menu_ptr) {
        parent.items.push(sep);
    }
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CMenu.nativeCreateMenu(JZI)J", Any)]
pub fn native_create_menu<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let insertion_location = parameters.pop_int()?;
    let is_help_menu = parameters.pop_bool()?;
    let parent_menu_ptr = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let awt = AwtDisplayState::for_vm(vm.as_ref())?;
    let mac = MacOsAwtState::for_vm(vm.as_ref())?;
    let ptr = awt.next_handle();
    let mut menus = mac.menus.write();
    menus.insert(
        ptr,
        MacMenuRecord {
            parent: parent_menu_ptr,
            enabled: true,
            ..Default::default()
        },
    );
    if let Some(parent) = menus.get_mut(&parent_menu_ptr) {
        if insertion_location >= 0 {
            let idx = usize::try_from(insertion_location)
                .unwrap_or(parent.items.len())
                .min(parent.items.len());
            parent.items.insert(idx, ptr);
        } else {
            parent.items.push(ptr);
        }
        if is_help_menu {
            parent.help_menu = ptr;
        }
    }
    Ok(Some(Value::Long(ptr)))
}

#[intrinsic_method("sun/lwawt/macosx/CMenu.nativeCreateSubMenu(J)J", Any)]
pub fn native_create_sub_menu<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let parent_menu_ptr = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let awt = AwtDisplayState::for_vm(vm.as_ref())?;
    let mac = MacOsAwtState::for_vm(vm.as_ref())?;
    let ptr = awt.next_handle();
    let mut menus = mac.menus.write();
    menus.insert(
        ptr,
        MacMenuRecord {
            parent: parent_menu_ptr,
            enabled: true,
            ..Default::default()
        },
    );
    if let Some(parent) = menus.get_mut(&parent_menu_ptr) {
        parent.items.push(ptr);
    }
    Ok(Some(Value::Long(ptr)))
}

#[intrinsic_method("sun/lwawt/macosx/CMenu.nativeDeleteItem(JI)V", Any)]
pub fn native_delete_item<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let index = parameters.pop_int()?;
    let menu_ptr = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref())
        && let Ok(idx) = usize::try_from(index)
        && let Some(parent) = mac.menus.write().get_mut(&menu_ptr)
        && idx < parent.items.len()
    {
        parent.items.remove(idx);
    }
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CMenu.nativeGetNSMenu(J)J", Any)]
pub fn native_get_ns_menu<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let menu_ptr = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    Ok(Some(Value::Long(menu_ptr)))
}

#[intrinsic_method("sun/lwawt/macosx/CMenu.nativeSetMenuTitle(JLjava/lang/String;)V", Any)]
pub fn native_set_menu_title<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let label = parameters.pop()?;
    let menu_object = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let title = if label.is_null() {
        String::new()
    } else {
        label.as_string()?
    };
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref())
        && let Some(rec) = mac.menus.write().get_mut(&menu_object)
    {
        rec.label = title;
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_cmenu_lifecycle() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let Some(Value::Long(menu)) = native_create_menu(
            thread.clone(),
            Parameters::new(vec![Value::Long(0), Value::from(false), Value::Int(-1)]),
        )?
        else {
            panic!("expected menu ptr");
        };
        assert_ne!(menu, 0);
        assert_eq!(
            native_get_ns_menu(thread.clone(), Parameters::new(vec![Value::Long(menu)]))?,
            Some(Value::Long(menu))
        );
        let Some(Value::Long(sub)) =
            native_create_sub_menu(thread.clone(), Parameters::new(vec![Value::Long(menu)]))?
        else {
            panic!("expected submenu ptr");
        };
        assert_ne!(sub, 0);
        assert_eq!(
            native_set_menu_title(
                thread.clone(),
                Parameters::new(vec![Value::Long(menu), Value::Object(None)]),
            )?,
            None
        );
        assert_eq!(
            native_delete_item(
                thread,
                Parameters::new(vec![Value::Long(menu), Value::Int(0)])
            )?,
            None
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_native_add_separator() -> Result<()> {
        let (_vm, thread) = crate::test::java11_thread().await?;
        assert_eq!(
            native_add_separator(thread, Parameters::new(vec![Value::Long(0)]))?,
            None
        );
        Ok(())
    }
}
