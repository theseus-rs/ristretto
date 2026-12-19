use crate::sun::awt::windows::wobjectpeer::set_peer_handles;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method("sun/awt/windows/WLightweightFramePeer.overrideNativeHandle(J)V", Any)]
pub fn override_native_handle<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let hwnd = parameters.pop_long()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    if hwnd != 0 && !this.is_null() {
        set_peer_handles(&this, hwnd);
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_override_native_handle() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = override_native_handle(thread, Parameters::new(vec![Value::Long(0)]))?;
        assert_eq!(result, None);
        Ok(())
    }
}
