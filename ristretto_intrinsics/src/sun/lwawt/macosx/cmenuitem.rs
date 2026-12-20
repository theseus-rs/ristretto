use crate::sun::awt::display_state::AwtDisplayState;
use crate::sun::lwawt::macosx::lwctoolkit::{MacMenuRecord, MacOsAwtState};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method("sun/lwawt/macosx/CMenuItem.nativeCreate(JZ)J", Any)]
pub fn native_create<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let is_separator = parameters.pop_bool()?;
    let parent_menu = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let awt = AwtDisplayState::for_vm(vm.as_ref())?;
    let mac = MacOsAwtState::for_vm(vm.as_ref())?;
    let ptr = awt.next_handle();
    let mut menus = mac.menus.write();
    menus.insert(
        ptr,
        MacMenuRecord {
            parent: parent_menu,
            enabled: true,
            is_separator,
            ..Default::default()
        },
    );
    if let Some(parent) = menus.get_mut(&parent_menu) {
        parent.items.push(ptr);
    }
    Ok(Some(Value::Long(ptr)))
}

#[intrinsic_method("sun/lwawt/macosx/CMenuItem.nativeSetEnabled(JZ)V", Any)]
pub fn native_set_enabled<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let enabled = parameters.pop_bool()?;
    let model_ptr = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref())
        && let Some(item) = mac.menus.write().get_mut(&model_ptr)
    {
        item.enabled = enabled;
    }
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CMenuItem.nativeSetImage(JJ)V", Any)]
pub fn native_set_image<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let image = parameters.pop_long()?;
    let model_ptr = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref())
        && let Some(item) = mac.menus.write().get_mut(&model_ptr)
    {
        item.image_ptr = image;
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/lwawt/macosx/CMenuItem.nativeSetLabel(JLjava/lang/String;CII)V",
    Any
)]
pub fn native_set_label<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let mods = parameters.pop_int()?;
    let shortcut_key_code = parameters.pop_int()?;
    let shortcut_key = parameters.pop_int()?;
    let label = parameters.pop()?;
    let menu_item_obj = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let text = if label.is_null() {
        String::new()
    } else {
        label.as_string()?
    };
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref())
        && let Some(item) = mac.menus.write().get_mut(&menu_item_obj)
    {
        item.label = text;
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        {
            item.shortcut_char = shortcut_key as u16;
        }
        item.shortcut_keycode = shortcut_key_code;
        item.shortcut_mods = mods;
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/lwawt/macosx/CMenuItem.nativeSetTooltip(JLjava/lang/String;)V",
    Any
)]
pub fn native_set_tooltip<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let tooltip = parameters.pop()?;
    let menu_item_obj = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let text = if tooltip.is_null() {
        String::new()
    } else {
        tooltip.as_string()?
    };
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref())
        && let Some(item) = mac.menus.write().get_mut(&menu_item_obj)
    {
        item.tooltip = text;
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_cmenuitem_lifecycle() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let Some(Value::Long(item)) = native_create(
            thread.clone(),
            Parameters::new(vec![Value::Long(0), Value::from(false)]),
        )?
        else {
            panic!("expected menu item ptr");
        };
        assert_ne!(item, 0);
        assert_eq!(
            native_set_enabled(
                thread.clone(),
                Parameters::new(vec![Value::Long(item), Value::from(true)]),
            )?,
            None
        );
        assert_eq!(
            native_set_image(
                thread.clone(),
                Parameters::new(vec![Value::Long(item), Value::Long(0)]),
            )?,
            None
        );
        assert_eq!(
            native_set_label(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(item),
                    Value::Object(None),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                ]),
            )?,
            None
        );
        assert_eq!(
            native_set_tooltip(
                thread,
                Parameters::new(vec![Value::Long(item), Value::Object(None)]),
            )?,
            None
        );
        Ok(())
    }
}
