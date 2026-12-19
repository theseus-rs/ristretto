use crate::sun::awt::windows::wobjectpeer::screen_info_for_index;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method("sun/awt/Win32GraphicsConfig.getBounds(I)Ljava/awt/Rectangle;", Any)]
pub async fn get_bounds<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let screen = parameters.pop_int()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let s = screen_info_for_index(vm.as_ref(), screen);
    let rect = thread
        .object(
            "java/awt/Rectangle",
            "IIII",
            &[
                Value::Int(s.x),
                Value::Int(s.y),
                Value::Int(s.width.cast_signed()),
                Value::Int(s.height.cast_signed()),
            ],
        )
        .await?;
    Ok(Some(rect))
}

#[intrinsic_method("sun/awt/Win32GraphicsConfig.initIDs()V", Any)]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_get_bounds() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_bounds(thread, Parameters::new(vec![Value::Int(0)])).await?;
        assert!(result.is_some());
        Ok(())
    }

    #[tokio::test]
    async fn test_init_ids() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = init_ids(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }
}
