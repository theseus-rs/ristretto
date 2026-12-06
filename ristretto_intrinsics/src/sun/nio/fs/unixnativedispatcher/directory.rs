use super::super::common::throw_unix_exception;
#[cfg(target_family = "unix")]
use super::super::native_resources;
#[cfg(target_os = "wasi")]
use super::helpers::wasm_linux_errno;
#[cfg(target_family = "unix")]
use super::helpers::{clear_errno, last_errno, to_cstring};
use super::helpers::{path_from_bytes, read_native_path};
use ristretto_classfile::VersionSpecification::{Any, GreaterThanOrEqual, LessThanOrEqual};
use ristretto_classfile::{JAVA_17, JAVA_21};
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result, VM};
use std::sync::Arc;

#[cfg(target_os = "wasi")]
#[derive(Debug, Default)]
struct WasiDirectories {
    entries: parking_lot::Mutex<std::collections::HashMap<i64, std::fs::ReadDir>>,
}

#[cfg(target_family = "unix")]
#[intrinsic_method("sun/nio/fs/UnixNativeDispatcher.closedir(J)V", Any)]
pub async fn closedir<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let dir = parameters.pop_long()?;

    #[cfg(target_family = "unix")]
    {
        let vm = thread.vm()?;
        let Some(pointer) = native_resources::take_directory(&*vm, dir)? else {
            return Err(throw_unix_exception(&thread, libc::EBADF).await);
        };
        #[expect(unsafe_code)]
        // SAFETY: `pointer` was removed from `native_resources`, transferring ownership to close it.
        let result = unsafe { libc::closedir(pointer as *mut libc::DIR) };
        if result < 0 {
            return Err(throw_unix_exception(&thread, last_errno()).await);
        }
        Ok(None)
    }
    #[cfg(not(target_family = "unix"))]
    {
        let _ = dir;
        Err(InternalError(
            "closedir is not supported on this platform".to_string(),
        ))
    }
}

#[cfg(target_os = "wasi")]
#[intrinsic_method("sun/nio/fs/UnixNativeDispatcher.closedir(J)V", Any)]
pub async fn closedir<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let handle = parameters.pop_long()?;
    let vm = thread.vm()?;
    let directories = vm
        .resource_manager()
        .get_or_init(WasiDirectories::default)?;
    let removed = directories.entries.lock().remove(&handle);
    if removed.is_none() {
        return Err(throw_unix_exception(&thread, 9).await);
    }
    Ok(None)
}

#[cfg(target_family = "unix")]
#[intrinsic_method("sun/nio/fs/UnixNativeDispatcher.fdopendir(I)J", Any)]
pub async fn fdopendir<T: Thread + 'static>(
    #[cfg_attr(not(target_family = "unix"), expect(unused_variables))] thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let fd = parameters.pop_int()?;

    #[cfg(target_family = "unix")]
    {
        let vm = thread.vm()?;
        #[expect(unsafe_code)]
        // SAFETY: `fdopendir` takes a scalar fd and returns null with errno if invalid; on success
        // ownership transfers to the returned `DIR*` stored in `native_resources`.
        let dir_pointer = unsafe { libc::fdopendir(fd) };
        if dir_pointer.is_null() {
            return Err(throw_unix_exception(&thread, last_errno()).await);
        }
        let dir_pointer = dir_pointer as usize;
        if let Some(handle) = vm.file_handles().remove(&i64::from(fd)).await {
            #[expect(
                clippy::mem_forget,
                reason = "fdopendir takes ownership of the underlying file descriptor"
            )]
            std::mem::forget(handle);
        }
        let handle = native_resources::insert_directory(&*vm, dir_pointer as *mut libc::DIR)?;
        Ok(Some(Value::Long(handle)))
    }
    #[cfg(not(target_family = "unix"))]
    {
        let _ = fd;
        Err(InternalError(
            "fdopendir is not supported on this platform".to_string(),
        ))
    }
}

#[cfg(any(target_family = "unix", target_os = "wasi"))]
#[intrinsic_method("sun/nio/fs/UnixNativeDispatcher.mkdir0(JI)V", Any)]
pub async fn mkdir_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let mode = parameters.pop_int()?;
    let path_address = parameters.pop_long()?;
    let vm = thread.vm()?;
    let path_str = read_native_path(&*vm, path_address)?;

    #[cfg(target_family = "unix")]
    {
        let c_path = to_cstring(&path_str)?;
        #[expect(clippy::cast_sign_loss, unsafe_code)]
        #[cfg_attr(target_os = "macos", expect(clippy::cast_possible_truncation))]
        // SAFETY: `c_path` is a valid NUL-terminated CString.
        let result = unsafe { libc::mkdir(c_path.as_ptr(), mode as libc::mode_t) };
        if result < 0 {
            return Err(throw_unix_exception(&thread, last_errno()).await);
        }
        Ok(None)
    }
    #[cfg(not(target_family = "unix"))]
    {
        let _ = mode;
        #[expect(
            clippy::create_dir,
            reason = "POSIX mkdir must fail if parent directories are missing or the directory exists"
        )]
        if let Err(error) = std::fs::create_dir(path_from_bytes(&path_str)) {
            return Err(throw_unix_exception(&thread, wasm_linux_errno(&error)).await);
        }
        Ok(None)
    }
}

#[cfg(target_family = "unix")]
#[intrinsic_method("sun/nio/fs/UnixNativeDispatcher.opendir0(J)J", Any)]
pub async fn opendir_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let path_address = parameters.pop_long()?;
    let vm = thread.vm()?;
    #[cfg_attr(not(target_family = "unix"), expect(unused_variables))]
    let path_str = read_native_path(&*vm, path_address)?;

    #[cfg(target_family = "unix")]
    {
        let c_path = to_cstring(&path_str)?;
        #[expect(unsafe_code)]
        // SAFETY: `c_path` is a valid NUL-terminated CString.
        let dir = unsafe { libc::opendir(c_path.as_ptr()) };
        if dir.is_null() {
            return Err(throw_unix_exception(&thread, last_errno()).await);
        }
        Ok(Some(Value::Long(native_resources::insert_directory(
            &*vm, dir,
        )?)))
    }
    #[cfg(not(target_family = "unix"))]
    {
        Err(InternalError(
            "opendir is not supported on this platform".to_string(),
        ))
    }
}

#[cfg(target_os = "wasi")]
#[intrinsic_method("sun/nio/fs/UnixNativeDispatcher.opendir0(J)J", Any)]
pub async fn opendir_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let address = parameters.pop_long()?;
    let vm = thread.vm()?;
    let path = path_from_bytes(&read_native_path(&*vm, address)?);
    let entries = match std::fs::read_dir(path) {
        Ok(entries) => entries,
        Err(error) => return Err(throw_unix_exception(&thread, wasm_linux_errno(&error)).await),
    };
    let directories = vm
        .resource_manager()
        .get_or_init(WasiDirectories::default)?;
    let handle = i64::from(vm.next_nio_fd());
    directories.entries.lock().insert(handle, entries);
    Ok(Some(Value::Long(handle)))
}

#[cfg(any(target_family = "unix", target_os = "wasi"))]
#[intrinsic_method(
    "sun/nio/fs/UnixNativeDispatcher.readdir(J)[B",
    LessThanOrEqual(JAVA_17)
)]
pub async fn readdir<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    readdir_0(thread, parameters).await
}

#[cfg(target_os = "wasi")]
#[intrinsic_method(
    "sun/nio/fs/UnixNativeDispatcher.readdir0(J)[B",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn readdir_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let handle = parameters.pop_long()?;
    let vm = thread.vm()?;
    let directories = vm
        .resource_manager()
        .get_or_init(WasiDirectories::default)?;
    let entry = directories
        .entries
        .lock()
        .get_mut(&handle)
        .map(Iterator::next);
    let Some(entry) = entry else {
        return Err(throw_unix_exception(&thread, 9).await);
    };
    match entry {
        None => Ok(Some(Value::Object(None))),
        Some(Err(error)) => Err(throw_unix_exception(&thread, wasm_linux_errno(&error)).await),
        Some(Ok(entry)) => {
            let name = entry.file_name();
            let bytes: &[i8] = zerocopy::transmute_ref!(name.as_encoded_bytes());
            Ok(Some(
                Value::try_new_object_async(
                    vm.garbage_collector(),
                    Reference::from(bytes.to_vec()),
                )
                .await?,
            ))
        }
    }
}

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "sun/nio/fs/UnixNativeDispatcher.readdir0(J)[B",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn readdir_0<T: Thread + 'static>(
    #[cfg_attr(not(target_family = "unix"), expect(unused_variables))] thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let dir = parameters.pop_long()?;

    #[cfg(target_family = "unix")]
    {
        let vm = thread.vm()?;
        #[expect(unsafe_code)]
        let entry = native_resources::with_directory(&*vm, dir, |dir_pointer| {
            // SAFETY: `dir_pointer` is an active `DIR*` managed by `native_resources`; when
            // `readdir` returns non-null, `d_name` is a valid NUL-terminated C string.
            unsafe {
                clear_errno();
                let entry = libc::readdir(dir_pointer);
                if entry.is_null() {
                    let error = last_errno();
                    if error == 0 { Ok(None) } else { Err(error) }
                } else {
                    Ok(Some(
                        std::ffi::CStr::from_ptr((*entry).d_name.as_ptr())
                            .to_bytes()
                            .to_vec(),
                    ))
                }
            }
        })?;
        let Some(name_bytes) = entry else {
            return Err(throw_unix_exception(&thread, libc::EBADF).await);
        };
        let name_bytes = match name_bytes {
            Ok(name) => name,
            Err(error) => return Err(throw_unix_exception(&thread, error).await),
        };
        let Some(name_bytes) = name_bytes else {
            return Ok(Some(Value::Object(None)));
        };
        let name_i8: &[i8] = zerocopy::transmute_ref!(name_bytes.as_slice());
        Ok(Some(
            Value::try_new_object_async(vm.garbage_collector(), Reference::from(name_i8.to_vec()))
                .await?,
        ))
    }
    #[cfg(not(target_family = "unix"))]
    {
        let _ = dir;
        Err(InternalError(
            "readdir is not supported on this platform".to_string(),
        ))
    }
}

#[cfg(target_family = "unix")]
#[intrinsic_method("sun/nio/fs/UnixNativeDispatcher.rmdir0(J)V", Any)]
pub async fn rmdir_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let path_address = parameters.pop_long()?;
    let vm = thread.vm()?;
    let path_str = read_native_path(&*vm, path_address)?;

    if let Err(e) = std::fs::remove_dir(path_from_bytes(&path_str)) {
        let errno = e.raw_os_error().unwrap_or(5);
        return Err(throw_unix_exception(&thread, errno).await);
    }
    Ok(None)
}

#[cfg(all(test, target_family = "unix", not(target_family = "wasm")))]
mod tests {
    use super::super::helpers::write_cstring_to_native;
    use super::super::io::{close_0, dup, open_0};
    use super::*;
    use ristretto_classloader::FlatReference;
    use ristretto_types::Error::InternalError;

    #[tokio::test]
    #[cfg(target_family = "unix")]
    async fn test_closedir() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let mut parameters = Parameters::new(vec![]);
        parameters.push_long(0);
        let result = closedir(thread, parameters).await;
        assert!(matches!(result, Err(ristretto_types::Error::Throwable(_))));
    }

    #[tokio::test]
    async fn test_fdopendir_default_params() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = fdopendir(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    #[cfg(target_family = "unix")]
    async fn test_fdopendir_bad_fd() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let mut params = Parameters::new(vec![]);
        params.push_int(-1);
        let result = fdopendir(thread, params).await;
        assert!(
            matches!(
                result,
                Err(ristretto_types::Error::Throwable(_) | InternalError(_))
            ),
            "expected Throwable or InternalError, got {result:?}"
        );
    }

    #[tokio::test]
    async fn test_mkdir_0_default_params() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = mkdir_0(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    async fn test_opendir_0_default_params() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = opendir_0(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    async fn test_readdir_default_params() {
        let (_vm, thread) = crate::test::java17_thread().await.expect("thread");
        let result = readdir(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    async fn test_readdir_0_default_params() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = readdir_0(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    async fn test_rmdir_0_default_params() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = rmdir_0(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    #[cfg(target_family = "unix")]
    async fn test_opendir_readdir_closedir() -> Result<()> {
        let (vm, thread) = crate::test::thread().await.expect("thread");
        let path_addr = write_cstring_to_native(&*vm, "/");

        // Open directory
        let mut params = Parameters::new(vec![]);
        params.push_long(path_addr);
        let result = opendir_0(thread.clone(), params).await?;
        let Some(Value::Long(dir_ptr)) = result else {
            panic!("expected long")
        };
        assert_ne!(dir_ptr, 0);

        // Read at least one entry
        let mut params = Parameters::new(vec![]);
        params.push_long(dir_ptr);
        let result = readdir_0(thread.clone(), params).await?;
        assert!(result.is_some());

        // Close directory
        let mut params = Parameters::new(vec![]);
        params.push_long(dir_ptr);
        closedir(thread, params).await?;
        Ok(())
    }

    #[tokio::test]
    #[cfg(target_family = "unix")]
    async fn test_open_dup_fdopendir_readdir_closedir() -> Result<()> {
        let (vm, thread) = crate::test::java8_thread().await.expect("thread");
        let directory = std::env::current_dir()
            .unwrap()
            .join("_test_fdopendir_readdir_tmp");
        let child = directory.join("child");
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&child)?;

        let path_addr = write_cstring_to_native(&*vm, directory.to_str().unwrap());
        let mut params = Parameters::new(vec![]);
        params.push_long(path_addr);
        params.push_int(libc::O_RDONLY);
        params.push_int(0);
        let Some(Value::Int(directory_fd)) = open_0(thread.clone(), params).await? else {
            panic!("expected directory fd")
        };

        let mut params = Parameters::new(vec![]);
        params.push_int(directory_fd);
        let Some(Value::Int(duplicate_fd)) = dup(thread.clone(), params).await? else {
            panic!("expected duplicate fd")
        };

        let mut params = Parameters::new(vec![]);
        params.push_int(directory_fd);
        let Some(Value::Long(directory_handle)) = fdopendir(thread.clone(), params).await? else {
            panic!("expected directory handle")
        };

        let mut saw_child = false;
        for _ in 0..16 {
            let mut params = Parameters::new(vec![]);
            params.push_long(directory_handle);
            match readdir(thread.clone(), params).await? {
                Some(Value::Object(Some(reference))) => {
                    let reference = reference.as_reference()?;
                    let FlatReference::ByteArray(name) = reference else {
                        panic!("expected byte array")
                    };
                    let name: Vec<u8> = name.iter().map(|byte| byte.cast_unsigned()).collect();
                    saw_child |= name == b"child";
                }
                Some(Value::Object(None)) => break,
                value => panic!("unexpected readdir value: {value:?}"),
            }
        }
        assert!(saw_child, "fdopendir missed the child entry");

        let mut params = Parameters::new(vec![]);
        params.push_long(directory_handle);
        closedir(thread.clone(), params).await?;
        let mut params = Parameters::new(vec![]);
        params.push_int(duplicate_fd);
        close_0(thread, params).await?;
        std::fs::remove_dir_all(directory)?;
        Ok(())
    }

    #[tokio::test]
    #[cfg(target_family = "unix")]
    async fn test_mkdir_rmdir() -> Result<()> {
        let (vm, thread) = crate::test::thread().await.expect("thread");
        let dir_path = std::env::current_dir()
            .unwrap()
            .join("_test_mkdir_rmdir_tmp");
        let _ = std::fs::remove_dir(&dir_path);
        let path_addr = write_cstring_to_native(&*vm, dir_path.to_str().unwrap());

        // mkdir
        let mut params = Parameters::new(vec![]);
        params.push_long(path_addr);
        params.push_int(0o755);
        mkdir_0(thread.clone(), params).await?;
        assert!(dir_path.exists());

        // rmdir
        let path_addr2 = write_cstring_to_native(&*vm, dir_path.to_str().unwrap());
        let mut params = Parameters::new(vec![]);
        params.push_long(path_addr2);
        rmdir_0(thread, params).await?;
        assert!(!dir_path.exists());
        Ok(())
    }
}
