use crate::sun::awt::windows::wobjectpeer::{Win32WidgetKind, create_child_peer};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method(
    "sun/awt/windows/WCanvasPeer.create(Lsun/awt/windows/WComponentPeer;)V",
    Any
)]
pub fn create<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let parent = parameters.pop()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let vm = thread.vm()?;
    let _ = create_child_peer(vm.as_ref(), &this, &parent, Win32WidgetKind::Canvas)?;
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WCanvasPeer.setNativeBackgroundErase(ZZ)V", Any)]
pub fn set_native_background_erase<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _do_erase_on_resize = parameters.pop_bool()?;
    let _do_erase = parameters.pop_bool()?;
    let _this = parameters.pop().ok();
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_wcanvaspeer_methods() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            create(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        assert_eq!(
            set_native_background_erase(
                thread,
                Parameters::new(vec![Value::from(true), Value::from(false)]),
            )?,
            None
        );
        Ok(())
    }
}
