use crate::sun::awt::display_state::AwtDisplayState;
use crate::sun::lwawt::macosx::lwctoolkit::MacOsAwtState;
use portable_atomic::Ordering;
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::{Any, GreaterThanOrEqual};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method("com/apple/eawt/_AppDockIconHandler.nativeGetDockIconImage()J", Any)]
pub fn native_get_dock_icon_image<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let img = MacOsAwtState::for_vm(vm.as_ref())?
        .dock_icon_image
        .load(Ordering::Acquire);
    Ok(Some(Value::Long(img)))
}

#[intrinsic_method(
    "com/apple/eawt/_AppDockIconHandler.nativeSetDockIconBadge(Ljava/lang/String;)V",
    Any
)]
pub fn native_set_dock_icon_badge<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let badge_val = parameters.pop()?;
    let badge = if badge_val.is_null() {
        None
    } else {
        Some(badge_val.as_string()?)
    };
    let vm = thread.vm()?;
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
        let _ = backend.taskbar_set_badge(badge.as_deref());
    }
    Ok(None)
}

#[intrinsic_method("com/apple/eawt/_AppDockIconHandler.nativeSetDockIconImage(J)V", Any)]
pub fn native_set_dock_icon_image<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let image = parameters.pop_long()?;
    let vm = thread.vm()?;
    MacOsAwtState::for_vm(vm.as_ref())?
        .dock_icon_image
        .store(image, Ordering::Release);
    Ok(None)
}

#[intrinsic_method(
    "com/apple/eawt/_AppDockIconHandler.nativeSetDockIconProgress(I)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn native_set_dock_icon_progress<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value = parameters.pop_int()?;
    let vm = thread.vm()?;
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
        let progress = (0..=100).contains(&value).then_some(value);
        let _ = backend.taskbar_set_progress(progress);
    }
    Ok(None)
}

#[intrinsic_method("com/apple/eawt/_AppDockIconHandler.nativeSetDockMenu(J)V", Any)]
pub fn native_set_dock_menu<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let cmenu = parameters.pop_long()?;
    let vm = thread.vm()?;
    MacOsAwtState::for_vm(vm.as_ref())?
        .dock_menu
        .store(cmenu, Ordering::Release);
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_app_dock_icon_handler() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            native_set_dock_icon_image(thread.clone(), Parameters::new(vec![Value::Long(42)]))?,
            None
        );
        assert_eq!(
            native_get_dock_icon_image(thread.clone(), Parameters::default())?,
            Some(Value::Long(42))
        );
        assert_eq!(
            native_set_dock_icon_badge(thread.clone(), Parameters::new(vec![Value::Object(None)]),)?,
            None
        );
        assert_eq!(
            native_set_dock_icon_progress(thread.clone(), Parameters::new(vec![Value::Int(50)]))?,
            None
        );
        assert_eq!(
            native_set_dock_menu(thread, Parameters::new(vec![Value::Long(7)]))?,
            None
        );
        Ok(())
    }
}
