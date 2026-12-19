use crate::sun::awt::display_state::AwtDisplayState;
use crate::sun::lwawt::macosx::lwctoolkit::{MacMenuRecord, MacOsAwtState};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method("sun/lwawt/macosx/CMenuBar.nativeCreateMenuBar()J", Any)]
pub fn native_create_menu_bar<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let awt = AwtDisplayState::for_vm(vm.as_ref())?;
    let mac = MacOsAwtState::for_vm(vm.as_ref())?;
    let ptr = awt.next_handle();
    mac.menus.write().insert(
        ptr,
        MacMenuRecord {
            enabled: true,
            ..Default::default()
        },
    );
    Ok(Some(Value::Long(ptr)))
}

#[intrinsic_method("sun/lwawt/macosx/CMenuBar.nativeDelMenu(JI)V", Any)]
pub fn native_del_menu<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let index = parameters.pop_int()?;
    let menu_bar_ptr = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref())
        && let Ok(idx) = usize::try_from(index)
        && let Some(bar) = mac.menus.write().get_mut(&menu_bar_ptr)
        && idx < bar.items.len()
    {
        bar.items.remove(idx);
    }
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CMenuBar.nativeSetHelpMenu(JJ)V", Any)]
pub fn native_set_help_menu<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let menu_ptr = parameters.pop_long()?;
    let menu_bar_ptr = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref())
        && let Some(bar) = mac.menus.write().get_mut(&menu_bar_ptr)
    {
        bar.help_menu = menu_ptr;
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_cmenubar_lifecycle() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let Some(Value::Long(bar)) = native_create_menu_bar(thread.clone(), Parameters::default())?
        else {
            panic!("expected menubar ptr");
        };
        assert_ne!(bar, 0);
        assert_eq!(
            native_set_help_menu(
                thread.clone(),
                Parameters::new(vec![Value::Long(bar), Value::Long(0)]),
            )?,
            None
        );
        assert_eq!(
            native_del_menu(
                thread,
                Parameters::new(vec![Value::Long(bar), Value::Int(0)])
            )?,
            None
        );
        Ok(())
    }
}
