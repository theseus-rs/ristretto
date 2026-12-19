#[cfg(any(target_os = "macos", target_os = "windows"))]
use crate::sun::awt::display_state::AwtDisplayState;
#[cfg(target_os = "macos")]
use ristretto_classfile::JAVA_17;
#[cfg(target_os = "windows")]
use ristretto_classfile::JAVA_25;
#[cfg(target_os = "windows")]
use ristretto_classfile::VersionSpecification::Equal;
#[cfg(target_os = "macos")]
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
#[cfg(any(target_os = "macos", target_os = "windows"))]
use ristretto_classloader::Value;
#[cfg(any(target_os = "macos", target_os = "windows"))]
use ristretto_macros::intrinsic_method;
#[cfg(any(target_os = "macos", target_os = "windows"))]
use ristretto_types::Thread;
#[cfg(any(target_os = "macos", target_os = "windows"))]
use ristretto_types::{Parameters, Result};
#[cfg(any(target_os = "macos", target_os = "windows"))]
use std::sync::Arc;

#[cfg(target_os = "macos")]
#[intrinsic_method(
    "sun/awt/PlatformGraphicsInfo.isInAquaSession()Z",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn is_in_aqua_session<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    Ok(Some(Value::from(AwtDisplayState::is_headful(vm.as_ref()))))
}

#[cfg(target_os = "windows")]
#[intrinsic_method("sun/awt/PlatformGraphicsInfo.hasDisplays0()Z", Equal(JAVA_25))]
pub fn has_displays0<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    Ok(Some(Value::from(AwtDisplayState::is_headful(vm.as_ref()))))
}

#[cfg(all(
    test,
    any(target_os = "macos", target_os = "windows"),
    not(target_family = "wasm")
))]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn test_is_in_aqua_session() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = is_in_aqua_session(thread, Parameters::default())?;
        assert_eq!(result, Some(Value::from(false)));
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_has_displays0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = has_displays0(thread, Parameters::default())?;
        assert_eq!(result, Some(Value::from(false)));
        Ok(())
    }
}
