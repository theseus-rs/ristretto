use crate::sun::awt::display_state::AwtDisplayState;
use crate::sun::lwawt::macosx::lwctoolkit::{MacMenuRecord, MacOsAwtState};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method("sun/lwawt/macosx/CPopupMenu.nativeCreatePopupMenu()J", Any)]
pub fn native_create_popup_menu<T: Thread + 'static>(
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

#[intrinsic_method("sun/lwawt/macosx/CPopupMenu.nativeShowPopupMenu(JII)J", Any)]
pub fn native_show_popup_menu<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _y = parameters.pop_int()?;
    let _x = parameters.pop_int()?;
    let model_ptr = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    Ok(Some(Value::Long(model_ptr)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_cpopupmenu() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let Some(Value::Long(ptr)) =
            native_create_popup_menu(thread.clone(), Parameters::default())?
        else {
            panic!("expected popup menu ptr");
        };
        assert_ne!(ptr, 0);
        assert_eq!(
            native_show_popup_menu(
                thread,
                Parameters::new(vec![Value::Long(ptr), Value::Int(10), Value::Int(20)]),
            )?,
            Some(Value::Long(ptr))
        );
        Ok(())
    }
}
