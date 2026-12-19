use crate::sun::lwawt::macosx::lwctoolkit::MacOsAwtState;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method("sun/lwawt/macosx/CCheckboxMenuItem.nativeSetIsCheckbox(J)V", Any)]
pub fn native_set_is_checkbox<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let model_ptr = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref())
        && let Some(item) = mac.menus.write().get_mut(&model_ptr)
    {
        item.is_checkbox = true;
    }
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CCheckboxMenuItem.nativeSetState(JZ)V", Any)]
pub fn native_set_state<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let state = parameters.pop_bool()?;
    let model_ptr = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref())
        && let Some(item) = mac.menus.write().get_mut(&model_ptr)
    {
        item.checked = state;
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_checkbox_menu_item() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            native_set_is_checkbox(thread.clone(), Parameters::new(vec![Value::Long(0)]))?,
            None
        );
        assert_eq!(
            native_set_state(
                thread,
                Parameters::new(vec![Value::Long(0), Value::from(true)]),
            )?,
            None
        );
        Ok(())
    }
}
