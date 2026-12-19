use crate::sun::awt::display_state::AwtDisplayState;
use crate::sun::awt::windows::wobjectpeer::Win32AwtState;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method("sun/awt/Win32GraphicsEnvironment.getDefaultScreen()I", Any)]
pub fn get_default_screen<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let idx = AwtDisplayState::backend(vm.as_ref())
        .and_then(|b| {
            let pos = b.screens().iter().position(|s| s.is_primary)?;
            i32::try_from(pos).ok()
        })
        .unwrap_or(0);
    Ok(Some(Value::Int(idx)))
}

#[intrinsic_method("sun/awt/Win32GraphicsEnvironment.getNumScreens()I", Any)]
pub fn get_num_screens<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let count = AwtDisplayState::backend(vm.as_ref())
        .map_or(1, |b| i32::try_from(b.screens().len().max(1)).unwrap_or(1));
    Ok(Some(Value::Int(count)))
}

#[intrinsic_method("sun/awt/Win32GraphicsEnvironment.getXResolution()I", Any)]
pub fn get_xresolution<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let screen = AwtDisplayState::primary_screen(vm.as_ref());
    let dpi = i32::try_from(screen.dpi).unwrap_or(96).max(72);
    Ok(Some(Value::Int(dpi)))
}

#[intrinsic_method("sun/awt/Win32GraphicsEnvironment.getYResolution()I", Any)]
pub fn get_yresolution<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let screen = AwtDisplayState::primary_screen(vm.as_ref());
    let dpi = i32::try_from(screen.dpi).unwrap_or(96).max(72);
    Ok(Some(Value::Int(dpi)))
}

#[intrinsic_method("sun/awt/Win32GraphicsEnvironment.initDisplay()V", Any)]
pub fn init_display<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let _ = AwtDisplayState::for_vm(vm.as_ref())?;
    let _ = Win32AwtState::for_vm(vm.as_ref())?;
    Ok(None)
}

#[intrinsic_method("sun/awt/Win32GraphicsEnvironment.isVistaOS()Z", Any)]
pub fn is_vista_os<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(true)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_get_default_screen() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_default_screen(thread, Parameters::default())?;
        assert_eq!(result, Some(Value::Int(0)));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_num_screens() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_num_screens(thread, Parameters::default())?;
        assert_eq!(result, Some(Value::Int(1)));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_xresolution() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_xresolution(thread, Parameters::default())?;
        assert_eq!(result, Some(Value::Int(96)));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_yresolution() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_yresolution(thread, Parameters::default())?;
        assert_eq!(result, Some(Value::Int(96)));
        Ok(())
    }

    #[tokio::test]
    async fn test_init_display() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = init_display(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_is_vista_os() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = is_vista_os(thread, Parameters::default())?;
        assert_eq!(result, Some(Value::from(true)));
        Ok(())
    }
}
