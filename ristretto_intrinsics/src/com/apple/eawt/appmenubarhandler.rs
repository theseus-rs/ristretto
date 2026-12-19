use crate::sun::lwawt::macosx::lwctoolkit::MacOsAwtState;
use portable_atomic::Ordering;
use ristretto_classfile::JAVA_17;
use ristretto_classfile::VersionSpecification::{Any, GreaterThanOrEqual};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method(
    "com/apple/eawt/_AppMenuBarHandler.nativeActivateDefaultMenuBar(J)V",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn native_activate_default_menu_bar<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let menu_bar_peer = parameters.pop_long()?;
    let vm = thread.vm()?;
    MacOsAwtState::for_vm(vm.as_ref())?
        .default_menu_bar
        .store(menu_bar_peer, Ordering::Release);
    Ok(None)
}

#[intrinsic_method("com/apple/eawt/_AppMenuBarHandler.nativeSetDefaultMenuBar(J)V", Any)]
pub fn native_set_default_menu_bar<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let menu_bar_peer = parameters.pop_long()?;
    let vm = thread.vm()?;
    MacOsAwtState::for_vm(vm.as_ref())?
        .default_menu_bar
        .store(menu_bar_peer, Ordering::Release);
    Ok(None)
}

#[intrinsic_method("com/apple/eawt/_AppMenuBarHandler.nativeSetMenuState(IZZ)V", Any)]
pub fn native_set_menu_state<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _enabled = parameters.pop_bool()?;
    let _visible = parameters.pop_bool()?;
    let _menu = parameters.pop_int()?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_app_menu_bar_handler() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            native_set_default_menu_bar(thread.clone(), Parameters::new(vec![Value::Long(10)]))?,
            None
        );
        assert_eq!(
            native_activate_default_menu_bar(
                thread.clone(),
                Parameters::new(vec![Value::Long(10)]),
            )?,
            None
        );
        assert_eq!(
            native_set_menu_state(
                thread,
                Parameters::new(vec![Value::Int(0), Value::from(true), Value::from(true)]),
            )?,
            None
        );
        Ok(())
    }
}
