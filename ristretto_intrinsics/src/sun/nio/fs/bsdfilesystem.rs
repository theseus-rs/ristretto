use ristretto_classfile::JAVA_21;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::VM;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

use super::common::throw_unix_exception;
use super::managed_files;

#[intrinsic_method(
    "sun/nio/fs/BsdFileSystem.directCopy0(IIJ)I",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn direct_copy_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let cancel_address = parameters.pop_long()?;
    let src = parameters.pop_int()?;
    let dst = parameters.pop_int()?;

    let vm = thread.vm()?;
    if dst == 0 && vm.file_handles().get(&i64::from(dst)).await.is_none() {
        return Err(throw_unix_exception(&thread, libc::EBADF).await);
    }
    let mut buf = vec![0u8; 8192];

    loop {
        if cancel_address != 0 {
            let Some(cancelled) = vm.native_memory().read_i32(cancel_address) else {
                return Err(throw_unix_exception(&thread, libc::EFAULT).await);
            };
            if cancelled != 0 {
                return Err(throw_unix_exception(&thread, libc::ECANCELED).await);
            }
        }
        let n = match managed_files::read(&*vm, i64::from(src), &mut buf).await {
            Ok(n) => n,
            Err(e) => {
                let errno = e.raw_os_error().unwrap_or(5);
                return Err(throw_unix_exception(&thread, errno).await);
            }
        };
        if n == 0 {
            break;
        }
        let Some(bytes) = buf.get(..n) else {
            return Err(throw_unix_exception(&thread, 5).await);
        };
        if let Err(e) = managed_files::write_all(&*vm, i64::from(dst), bytes).await {
            let errno = e.raw_os_error().unwrap_or(5);
            return Err(throw_unix_exception(&thread, errno).await);
        }
    }

    Ok(Some(Value::Int(0)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_direct_copy_0_default_params() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = direct_copy_0(thread, Parameters::default()).await;
        assert!(matches!(
            result,
            Err(ristretto_types::Error::ParametersUnderflow)
        ));
    }

    #[tokio::test]
    async fn test_direct_copy_0_invalid_fds() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let mut params = Parameters::default();
        params.push_int(0); // dst
        params.push_int(0); // src
        params.push_long(0); // cancel address
        let result = direct_copy_0(thread, params).await;
        assert!(matches!(result, Err(ristretto_types::Error::Throwable(_))));
    }

    #[tokio::test]
    #[cfg(target_family = "unix")]
    async fn test_direct_copy_0_success() {
        let (vm, thread) = crate::test::thread().await.expect("thread");
        let directory = tempfile::tempdir().expect("temp directory");
        let src_path = directory.path().join("source");
        let dst_path = directory.path().join("destination");
        std::fs::write(&src_path, b"hello direct copy").unwrap();

        let file_handles = vm.file_handles();
        let resource_manager = vm.resource_manager();
        let src_fd = managed_files::open(
            file_handles,
            resource_manager,
            src_path.to_str().unwrap(),
            0, // O_RDONLY
            0,
        )
        .await
        .expect("open src");
        let dst_fd = managed_files::open(
            file_handles,
            resource_manager,
            dst_path.to_str().unwrap(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC,
            0o644,
        )
        .await
        .expect("open dst");

        let mut params = Parameters::default();
        #[expect(clippy::cast_possible_truncation)]
        {
            params.push_int(dst_fd as i32);
            params.push_int(src_fd as i32);
        }
        params.push_long(0); // cancel address

        let result = direct_copy_0(thread, params).await;
        assert!(result.is_ok());
        let value = result.unwrap();
        assert_eq!(value, Some(Value::Int(0)));
        assert_eq!(std::fs::read(&dst_path).unwrap(), b"hello direct copy");

        managed_files::close(file_handles, src_fd).await;
        managed_files::close(file_handles, dst_fd).await;
    }
}
