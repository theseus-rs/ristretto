use crate::java::nio::mapped_regions::MappedRegions;
use crate::sun::nio::fs::managed_files;
use ristretto_classfile::JAVA_21;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::VM;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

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
    if let Ok(regions) = vm.resource_manager().get_or_init(MappedRegions::new) {
        regions.detach_fd(i64::from(fd));
    }
    managed_files::close(vm.file_handles(), i64::from(fd)).await;
    #[cfg(target_family = "unix")]
    if fd > 2 {
        let _ = super::posix::close_descriptor(&*vm, fd)?;
    }
    #[cfg(not(target_family = "wasm"))]
    vm.socket_handles().remove(&fd).await;
    managed_files::stdio::check_close(&*vm, i64::from(fd))?;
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
    #[cfg_attr(not(target_family = "unix"), expect(unused_variables))] thread: Arc<T>,
    #[cfg_attr(not(target_family = "unix"), expect(unused_variables))] parameters: Parameters,
) -> Result<Option<Value>> {
    #[cfg(target_family = "unix")]
    {
        super::filedispatcherimpl::pre_close_0(thread, parameters).await
    }
    #[cfg(not(target_family = "unix"))]
    {
        Ok(None)
    }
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
