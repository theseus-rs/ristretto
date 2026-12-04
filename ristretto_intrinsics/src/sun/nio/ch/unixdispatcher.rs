use ristretto_classfile::JAVA_21;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::VM;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

use crate::sun::nio::fs::managed_files;
use ristretto_types::Thread;

#[intrinsic_method(
    "sun/nio/ch/UnixDispatcher.close0(Ljava/io/FileDescriptor;)V",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn close_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let fd_value = parameters.pop()?;
    let fd = {
        let guard = fd_value.as_reference()?;
        let ristretto_classloader::FlatReference::Object(object) = &*guard else {
            return Ok(None);
        };
        object.value("fd")?.as_i32()?
    };
    let vm = thread.vm()?;
    managed_files::close(vm.file_handles(), i64::from(fd)).await;
    let _ = super::posix::close_descriptor(&*vm, fd)?;
    #[cfg(not(target_family = "wasm"))]
    vm.socket_handles().remove(&fd).await;
    Ok(None)
}

#[intrinsic_method("sun/nio/ch/UnixDispatcher.init()V", GreaterThanOrEqual(JAVA_21))]
pub fn init<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method(
    "sun/nio/ch/UnixDispatcher.preClose0(Ljava/io/FileDescriptor;)V",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn pre_close_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    #[cfg(not(target_family = "wasm"))]
    {
        let fd = parameters.pop().ok().and_then(|fd_value| {
            let guard = fd_value.as_reference().ok()?;
            let ristretto_classloader::FlatReference::Object(object) = &*guard else {
                return None;
            };
            object.value("fd").ok()?.as_i32().ok()
        });
        if let Some(fd) = fd {
            let vm = thread.vm()?;
            if let Some(socket_guard) = vm.socket_handles().get(&fd).await {
                let socket = crate::net_helpers::socket_from_type(&socket_guard.socket_type);
                let _ = socket.shutdown(std::net::Shutdown::Both);
            }
        }
    }
    #[cfg(target_family = "wasm")]
    let _ = (thread, &mut parameters);
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_close_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = close_0(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_init() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = init(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_pre_close_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = pre_close_0(thread, Parameters::default()).await;
        assert!(result.is_ok());
    }
}
