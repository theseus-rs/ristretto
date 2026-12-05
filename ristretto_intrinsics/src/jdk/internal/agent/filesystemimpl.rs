use crate::management::fs;
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method(
    "jdk/internal/agent/FileSystemImpl.isAccessUserOnly0(Ljava/lang/String;)Z",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn is_access_user_only_0<T: Thread + 'static>(
    _thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    fs::is_access_user_only_0(parameters)
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "jdk/internal/agent/FileSystemImpl.init0()V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn init0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "jdk/internal/agent/FileSystemImpl.isSecuritySupported0(Ljava/lang/String;)Z",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn is_security_supported0<T: Thread + 'static>(
    _thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    fs::is_security_supported_0(parameters)
}

#[cfg(target_os = "windows")]
pub use init0 as init0_windows_ge_v11;

#[cfg(target_os = "windows")]
pub use is_security_supported0 as is_security_supported0_windows_ge_v11;

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use ristretto_types::JavaObject;

    #[tokio::test]
    async fn test_is_access_user_only_0_null_throws() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = is_access_user_only_0(thread, Parameters::new(vec![Value::Object(None)]));
        assert!(result.is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_is_access_user_only_0_permissions() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let (_vm, thread) = crate::test::thread().await?;
        let file = tempfile::NamedTempFile::new().expect("temp file");
        let path_str = file.path().to_string_lossy().into_owned();

        std::fs::set_permissions(file.path(), std::fs::Permissions::from_mode(0o600))
            .expect("chmod 0600");
        let path_val = path_str.as_str().to_object(&thread).await?;
        let user_only = is_access_user_only_0(thread.clone(), Parameters::new(vec![path_val]))?
            .expect("bool")
            .as_bool()?;
        assert!(user_only);

        std::fs::set_permissions(file.path(), std::fs::Permissions::from_mode(0o644))
            .expect("chmod 0644");
        let path_val = path_str.as_str().to_object(&thread).await?;
        let user_only = is_access_user_only_0(thread, Parameters::new(vec![path_val]))?
            .expect("bool")
            .as_bool()?;
        assert!(!user_only);
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_windows_init0_and_security_supported() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert!(init0(thread.clone(), Parameters::default())?.is_none());
        assert!(init0_windows_ge_v11(thread.clone(), Parameters::default())?.is_none());
        assert!(
            is_security_supported0(thread.clone(), Parameters::new(vec![Value::Object(None)]))
                .is_err()
        );
        assert!(
            is_security_supported0_windows_ge_v11(
                thread,
                Parameters::new(vec![Value::Object(None)]),
            )
            .is_err()
        );
        Ok(())
    }
}
