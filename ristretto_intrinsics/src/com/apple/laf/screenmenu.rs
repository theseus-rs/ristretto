use crate::sun::awt::display_state::AwtDisplayState;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method(
    "com/apple/laf/ScreenMenu.addMenuListeners(Lcom/apple/laf/ScreenMenu;J)J",
    Any
)]
pub fn add_menu_listeners<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _native_menu = parameters.pop_long()?;
    let _listener = parameters.pop()?;
    let vm = thread.vm()?;
    let awt = AwtDisplayState::for_vm(vm.as_ref())?;
    Ok(Some(Value::Long(awt.next_handle())))
}

#[intrinsic_method("com/apple/laf/ScreenMenu.removeMenuListeners(J)V", Any)]
pub fn remove_menu_listeners<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _model_ptr = parameters.pop_long()?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_screen_menu() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let Some(Value::Long(handle)) = add_menu_listeners(
            thread.clone(),
            Parameters::new(vec![Value::Object(None), Value::Long(0)]),
        )?
        else {
            panic!("expected listener handle");
        };
        assert_ne!(handle, 0);
        assert_eq!(
            remove_menu_listeners(thread, Parameters::new(vec![Value::Long(handle)]))?,
            None
        );
        Ok(())
    }
}
