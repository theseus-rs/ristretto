use super::super::common::throw_unix_exception;
use super::super::managed_files;
#[cfg(target_family = "unix")]
use super::super::native_resources;
use super::helpers::read_native_path;
#[cfg(target_family = "unix")]
use super::helpers::{last_errno, to_cstring};
#[cfg(target_os = "wasi")]
use super::helpers::{path_from_bytes, wasm_linux_errno};
use ristretto_classfile::VersionSpecification::Any;
#[cfg(target_family = "unix")]
use ristretto_classfile::VersionSpecification::{Equal, GreaterThanOrEqual, LessThanOrEqual};
#[cfg(target_family = "unix")]
use ristretto_classfile::{JAVA_8, JAVA_11, JAVA_17, JAVA_21};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result, VM};
use std::sync::Arc;

#[cfg(target_family = "unix")]
#[intrinsic_method("sun/nio/fs/UnixNativeDispatcher.close(I)V", Equal(JAVA_8))]
pub async fn close<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    close_0(thread, parameters).await
}

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "sun/nio/fs/UnixNativeDispatcher.close0(I)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn close_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let fd = parameters.pop_int()?;
    let vm = thread.vm()?;
    if !managed_files::close(vm.file_handles(), i64::from(fd)).await {
        return Err(throw_unix_exception(&thread, libc::EBADF).await);
    }
    Ok(None)
}

#[cfg(target_family = "unix")]
#[intrinsic_method("sun/nio/fs/UnixNativeDispatcher.dup(I)I", Any)]
pub async fn dup<T: Thread + 'static>(
    #[cfg_attr(not(target_family = "unix"), expect(unused_variables))] thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let fd = parameters.pop_int()?;

    #[cfg(target_family = "unix")]
    {
        let vm = thread.vm()?;
        match managed_files::try_clone(&*vm, i64::from(fd)).await {
            Ok(result) => Ok(Some(Value::Int(i32::try_from(result)?))),
            Err(error) => Err(throw_unix_exception(
                &thread,
                error.raw_os_error().unwrap_or(libc::EBADF),
            )
            .await),
        }
    }
    #[cfg(not(target_family = "unix"))]
    {
        let _ = fd;
        Err(InternalError(
            "dup is not supported on this platform".to_string(),
        ))
    }
}

#[cfg(target_family = "unix")]
#[intrinsic_method("sun/nio/fs/UnixNativeDispatcher.fclose(J)V", LessThanOrEqual(JAVA_11))]
pub async fn fclose_1<T: Thread + 'static>(
    #[cfg_attr(not(target_family = "unix"), expect(unused_variables))] thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let fp = parameters.pop_long()?;

    #[cfg(target_family = "unix")]
    {
        let vm = thread.vm()?;
        let Some(pointer) = native_resources::take_file(&*vm, fp)? else {
            return Err(throw_unix_exception(&thread, libc::EBADF).await);
        };
        #[expect(unsafe_code)]
        // SAFETY: `pointer` was removed from `native_resources`, transferring ownership to close it.
        let result = unsafe { libc::fclose(pointer as *mut libc::FILE) };
        if result != 0 {
            return Err(throw_unix_exception(&thread, last_errno()).await);
        }
    }
    #[cfg(not(target_family = "unix"))]
    {
        let _ = fp;
    }
    Ok(None)
}

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "sun/nio/fs/UnixNativeDispatcher.fopen0(JJ)J",
    LessThanOrEqual(JAVA_11)
)]
pub async fn fopen_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let mode_address = parameters.pop_long()?;
    let path_address = parameters.pop_long()?;
    let vm = thread.vm()?;
    #[cfg_attr(not(target_family = "unix"), expect(unused_variables))]
    let path_str = read_native_path(&*vm, path_address)?;
    #[cfg_attr(not(target_family = "unix"), expect(unused_variables))]
    let mode_str = read_native_path(&*vm, mode_address)?;

    #[cfg(target_family = "unix")]
    {
        let c_path = to_cstring(&path_str)?;
        let c_mode = to_cstring(&mode_str)?;
        #[expect(unsafe_code)]
        // SAFETY: `c_path` and `c_mode` are valid NUL-terminated CStrings.
        let fp = unsafe { libc::fopen(c_path.as_ptr(), c_mode.as_ptr()) };
        if fp.is_null() {
            return Err(throw_unix_exception(&thread, last_errno()).await);
        }
        Ok(Some(Value::Long(native_resources::insert_file(&*vm, fp)?)))
    }
    #[cfg(not(target_family = "unix"))]
    {
        Err(InternalError(
            "fopen is not supported on this platform".to_string(),
        ))
    }
}

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "sun/nio/fs/UnixNativeDispatcher.getlinelen(J)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn getlinelen<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let fp = parameters.pop_long()?;

    #[cfg(target_family = "unix")]
    {
        let vm = thread.vm()?;
        #[expect(unsafe_code)]
        let outcome = native_resources::with_file(&*vm, fp, |pointer| {
            // SAFETY: `pointer` is an active `FILE*` managed by `native_resources`; `getline`
            // allocates `line_buffer` (or leaves it null), which is freed via `libc::free`.
            unsafe {
                let mut line_buffer = std::ptr::null_mut::<libc::c_char>();
                let mut capacity = 0usize;
                let result = libc::getline(&raw mut line_buffer, &raw mut capacity, pointer);
                let error = last_errno();
                let eof = libc::feof(pointer) != 0;
                libc::free(line_buffer.cast::<libc::c_void>());
                (result, error, eof)
            }
        })?;
        let Some((result, error, eof)) = outcome else {
            return Err(throw_unix_exception(&thread, libc::EBADF).await);
        };
        if result < 0 {
            if eof {
                return Ok(Some(Value::Int(-1)));
            }
            return Err(throw_unix_exception(&thread, error).await);
        }
        let Ok(length) = i32::try_from(result) else {
            return Err(throw_unix_exception(&thread, libc::EOVERFLOW).await);
        };
        Ok(Some(Value::Int(length)))
    }
    #[cfg(not(target_family = "unix"))]
    {
        let _ = fp;
        Err(InternalError(
            "getlinelen is not supported on this platform".to_string(),
        ))
    }
}

#[cfg(target_family = "unix")]
#[intrinsic_method("sun/nio/fs/UnixNativeDispatcher.open0(JII)I", Any)]
pub async fn open_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let mode = parameters.pop_int()?;
    let flags = parameters.pop_int()?;
    let path_address = parameters.pop_long()?;

    let vm = thread.vm()?;
    let path_bytes = read_native_path(&*vm, path_address)?;
    let path_str = String::from_utf8_lossy(&path_bytes);
    let check_path = std::path::Path::new(path_str.as_ref());
    let access_mode = flags & libc::O_ACCMODE;
    if access_mode == libc::O_RDONLY && (flags & (libc::O_CREAT | libc::O_TRUNC)) == 0 {
        crate::sandbox::check_file_read(vm.as_ref(), check_path)?;
    } else {
        crate::sandbox::check_file_write(vm.as_ref(), check_path)?;
    }
    let path = to_cstring(&path_bytes)?;
    #[expect(unsafe_code)]
    // SAFETY: `path` is a valid NUL-terminated CString and `mode` is passed as `c_uint`.
    let fd = unsafe { libc::open(path.as_ptr(), flags, mode.cast_unsigned()) };
    if fd < 0 {
        return Err(throw_unix_exception(&thread, last_errno()).await);
    }
    match managed_files::adopt_raw_fd(vm.file_handles(), fd, flags).await {
        Ok(fd) => Ok(Some(Value::Int(i32::try_from(fd)?))),
        Err(error) => {
            Err(throw_unix_exception(&thread, error.raw_os_error().unwrap_or(libc::EIO)).await)
        }
    }
}

#[cfg(target_os = "wasi")]
#[intrinsic_method("sun/nio/fs/UnixNativeDispatcher.open0(JII)I", Any)]
pub async fn open_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let mode = parameters.pop_int()?;
    let flags = parameters.pop_int()?;
    let address = parameters.pop_long()?;
    let vm = thread.vm()?;
    let path = path_from_bytes(&read_native_path(&*vm, address)?);
    if (flags & (0x3 | 0x40 | 0x200)) == 0 {
        crate::sandbox::check_file_read(vm.as_ref(), &path)?;
    } else {
        crate::sandbox::check_file_write(vm.as_ref(), &path)?;
    }
    match managed_files::open_path(vm.file_handles(), vm.resource_manager(), &path, flags, mode)
        .await
    {
        Ok(fd) => Ok(Some(Value::Int(i32::try_from(fd)?))),
        Err(error) => Err(throw_unix_exception(&thread, wasm_linux_errno(&error)).await),
    }
}

#[cfg(target_family = "unix")]
#[intrinsic_method("sun/nio/fs/UnixNativeDispatcher.openat0(IJII)I", Any)]
pub async fn openat_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let mode = parameters.pop_int()?;
    let flags = parameters.pop_int()?;
    let path_address = parameters.pop_long()?;
    let dfd = parameters.pop_int()?;
    let vm = thread.vm()?;
    #[cfg_attr(not(target_family = "unix"), expect(unused_variables))]
    let path_str = read_native_path(&*vm, path_address)?;

    #[cfg(target_family = "unix")]
    {
        let c_path = to_cstring(&path_str)?;
        #[expect(clippy::cast_sign_loss)]
        #[expect(unsafe_code)]
        // SAFETY: `c_path` is a valid NUL-terminated CString and `mode` is passed as `c_uint`.
        let result = unsafe { libc::openat(dfd, c_path.as_ptr(), flags, mode as libc::c_uint) };
        if result < 0 {
            return Err(throw_unix_exception(&thread, last_errno()).await);
        }
        match managed_files::adopt_raw_fd(vm.file_handles(), result, flags).await {
            Ok(fd) => Ok(Some(Value::Int(i32::try_from(fd)?))),
            Err(error) => {
                Err(throw_unix_exception(&thread, error.raw_os_error().unwrap_or(libc::EIO)).await)
            }
        }
    }
    #[cfg(not(target_family = "unix"))]
    {
        let _ = (dfd, flags, mode);
        Err(InternalError(
            "openat is not supported on this platform".to_string(),
        ))
    }
}

#[cfg(target_family = "unix")]
#[intrinsic_method("sun/nio/fs/UnixNativeDispatcher.read(IJI)I", LessThanOrEqual(JAVA_17))]
pub async fn read<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    read_0(thread, parameters).await
}

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "sun/nio/fs/UnixNativeDispatcher.read0(IJI)I",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn read_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let count = parameters.pop_int()?;
    let address = parameters.pop_long()?;
    let fd = parameters.pop_int()?;

    let Ok(count) = usize::try_from(count) else {
        return Err(throw_unix_exception(&thread, libc::EINVAL).await);
    };
    let vm = thread.vm()?;
    if count > 0 && !crate::foreign_memory::is_accessible_range(vm.native_memory(), address, count)
    {
        return Err(throw_unix_exception(&thread, libc::EFAULT).await);
    }
    let mut buf = Vec::new();
    if buf.try_reserve_exact(count).is_err() {
        return Err(throw_unix_exception(&thread, libc::ENOMEM).await);
    }
    buf.resize(count, 0);

    match managed_files::read(&*vm, i64::from(fd), &mut buf).await {
        Ok(n) => {
            if n > 0 {
                let Some(bytes) = buf.get(..n) else {
                    return Err(throw_unix_exception(&thread, 5).await);
                };
                if !crate::foreign_memory::try_write_bytes(vm.native_memory(), address, bytes) {
                    return Err(throw_unix_exception(&thread, libc::EFAULT).await);
                }
            }
            Ok(Some(Value::Int(i32::try_from(n)?)))
        }
        Err(error) => {
            let errno = error.raw_os_error().unwrap_or(5 /* EIO */);
            Err(throw_unix_exception(&thread, errno).await)
        }
    }
}

#[cfg(target_family = "unix")]
#[intrinsic_method("sun/nio/fs/UnixNativeDispatcher.rewind(J)V", Any)]
pub async fn rewind<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let stream = parameters.pop_long()?;

    #[cfg(target_family = "unix")]
    {
        let vm = thread.vm()?;
        #[expect(unsafe_code)]
        let found = native_resources::with_file(&*vm, stream, |pointer| {
            // SAFETY: `pointer` is an active `FILE*` managed by `native_resources`.
            unsafe {
                libc::rewind(pointer);
            }
        })?;
        if found.is_none() {
            return Err(throw_unix_exception(&thread, libc::EBADF).await);
        }
        Ok(None)
    }
    #[cfg(not(target_family = "unix"))]
    {
        let _ = stream;
        Err(InternalError(
            "rewind is not supported on this platform".to_string(),
        ))
    }
}

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "sun/nio/fs/UnixNativeDispatcher.write(IJI)I",
    LessThanOrEqual(JAVA_17)
)]
pub async fn write<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    write_0(thread, parameters).await
}

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "sun/nio/fs/UnixNativeDispatcher.write0(IJI)I",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn write_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let count = parameters.pop_int()?;
    let address = parameters.pop_long()?;
    let fd = parameters.pop_int()?;

    let Ok(count) = usize::try_from(count) else {
        return Err(throw_unix_exception(&thread, libc::EINVAL).await);
    };
    let vm = thread.vm()?;
    let Some(data) = crate::foreign_memory::try_read_bytes(vm.native_memory(), address, count)
    else {
        return Err(throw_unix_exception(&thread, libc::EFAULT).await);
    };

    match managed_files::write(&*vm, i64::from(fd), &data).await {
        Ok(n) => Ok(Some(Value::Int(i32::try_from(n)?))),
        Err(error) => {
            let errno = error.raw_os_error().unwrap_or(5 /* EIO */);
            Err(throw_unix_exception(&thread, errno).await)
        }
    }
}

#[cfg(all(test, target_family = "unix", not(target_family = "wasm")))]
mod tests {
    use super::super::helpers::write_cstring_to_native;
    use super::*;

    #[tokio::test]
    async fn test_close_default_params() {
        let (_vm, thread) = crate::test::java8_thread().await.expect("thread");
        let result = close(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    async fn test_close_0_default_params() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = close_0(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    async fn test_close_0_invalid_fd() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let mut params = Parameters::new(vec![]);
        params.push_int(99999);
        let result = close_0(thread, params).await;
        assert!(matches!(result, Err(ristretto_types::Error::Throwable(_))));
    }

    #[tokio::test]
    #[cfg(target_family = "unix")]
    async fn test_dup() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let mut parameters = Parameters::new(vec![]);
        parameters.push_int(99999);
        let result = dup(thread, parameters).await;
        assert!(matches!(result, Err(ristretto_types::Error::Throwable(_))));
    }

    #[tokio::test]
    #[cfg(target_family = "unix")]
    async fn test_dup_stdio_host() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let duplicated = dup(thread.clone(), Parameters::new(vec![Value::Int(1)]))
            .await?
            .expect("duplicated fd")
            .as_i32()?;
        assert!(duplicated > 2);
        close_0(thread, Parameters::new(vec![Value::Int(duplicated)])).await?;
        Ok(())
    }

    #[tokio::test]
    async fn test_fclose_1_null_fp() {
        let (_vm, thread) = crate::test::java11_thread().await.expect("thread");
        let mut parameters = Parameters::new(vec![]);
        parameters.push_long(0);
        let result = fclose_1(thread, parameters).await;
        assert!(matches!(result, Err(ristretto_types::Error::Throwable(_))));
    }

    #[tokio::test]
    async fn test_fopen_0_default_params() {
        let (_vm, thread) = crate::test::java11_thread().await.expect("thread");
        let result = fopen_0(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    #[cfg(target_family = "unix")]
    async fn file_line_lengths_track_stream_position_and_rewind_after_eof() -> Result<()> {
        let (vm, thread) = crate::test::java11_thread().await?;
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("lines");
        std::fs::write(&path, b"first\n\nlast")?;
        let path_address = write_cstring_to_native(&*vm, &path.to_string_lossy());
        let mode_address = write_cstring_to_native(&*vm, "r");
        let handle = fopen_0(
            thread.clone(),
            Parameters::new(vec![path_address.into(), mode_address.into()]),
        )
        .await?
        .expect("open stream");
        for expected in [6, 1, 4, -1, -1] {
            assert_eq!(
                getlinelen(thread.clone(), Parameters::new(vec![handle.clone()])).await?,
                Some(Value::Int(expected))
            );
        }
        rewind(thread.clone(), Parameters::new(vec![handle.clone()])).await?;
        assert_eq!(
            getlinelen(thread.clone(), Parameters::new(vec![handle.clone()])).await?,
            Some(Value::Int(6))
        );
        assert_eq!(
            fclose_1(thread.clone(), Parameters::new(vec![handle.clone()])).await?,
            None
        );
        let error = getlinelen(thread, Parameters::new(vec![handle]))
            .await
            .expect_err("closed stream");
        assert!(error.to_string().contains("UnixException"), "{error}");
        Ok(())
    }

    #[tokio::test]
    async fn test_getlinelen_default_params() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = getlinelen(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    async fn test_open_0_default_params() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = open_0(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    async fn test_openat_0_default_params() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = openat_0(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    async fn test_read_default_params() {
        let (_vm, thread) = crate::test::java17_thread().await.expect("thread");
        let result = read(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    async fn test_read_0_default_params() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = read_0(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    async fn test_read_0_rejects_invalid_range_before_allocating() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let mut parameters = Parameters::default();
        parameters.push_int(0);
        parameters.push_long(0);
        parameters.push_int(i32::MAX);

        let result = read_0(thread, parameters).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::Throwable(_))),
            "expected UnixException, got {result:?}"
        );
    }

    #[tokio::test]
    async fn test_write_default_params() {
        let (_vm, thread) = crate::test::java17_thread().await.expect("thread");
        let result = write(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    async fn test_write_0_default_params() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = write_0(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    async fn test_open_read_write_close_lifecycle() -> Result<()> {
        let (vm, thread) = crate::test::thread().await.expect("thread");
        let temp_file = std::env::current_dir()
            .unwrap()
            .join("_test_open_rw_close.tmp");
        let _ = std::fs::remove_file(&temp_file);

        // O_CREAT | O_RDWR | O_TRUNC (macOS flags)
        #[cfg(target_os = "macos")]
        let flags = 0x0202 | 0x0400; // O_RDWR | O_CREAT | O_TRUNC
        #[cfg(not(target_os = "macos"))]
        let flags = 0x02 | 0x40 | 0x200; // O_RDWR | O_CREAT | O_TRUNC

        let path_addr = write_cstring_to_native(&*vm, temp_file.to_str().unwrap());
        let mut params = Parameters::new(vec![]);
        params.push_long(path_addr);
        params.push_int(flags);
        params.push_int(0o644);
        let result = open_0(thread.clone(), params).await?;
        let Some(Value::Int(fd)) = result else {
            panic!("expected Int fd from open_0")
        };
        assert!(fd >= 0);

        // Write data
        let test_data = b"hello ristretto";
        let buf_addr = vm
            .native_memory()
            .allocate(test_data.len())
            .expect("native memory allocation");
        vm.native_memory().write_bytes(buf_addr, test_data);
        let mut params = Parameters::new(vec![]);
        params.push_int(fd);
        params.push_long(buf_addr);
        #[expect(clippy::cast_possible_wrap, clippy::cast_possible_truncation)]
        params.push_int(test_data.len() as i32);
        let result = write_0(thread.clone(), params).await?;
        #[expect(clippy::cast_possible_wrap, clippy::cast_possible_truncation)]
        let expected_written = test_data.len() as i32;
        assert_eq!(result, Some(Value::Int(expected_written)));

        // Close and reopen for reading
        let mut params = Parameters::new(vec![]);
        params.push_int(fd);
        close_0(thread.clone(), params).await?;

        let path_addr2 = write_cstring_to_native(&*vm, temp_file.to_str().unwrap());
        let mut params = Parameters::new(vec![]);
        params.push_long(path_addr2);
        params.push_int(0); // O_RDONLY
        params.push_int(0);
        let result = open_0(thread.clone(), params).await?;
        let Some(Value::Int(read_fd)) = result else {
            panic!("expected Int fd from open_0")
        };

        // Read data back
        let read_buf_addr = vm
            .native_memory()
            .allocate(test_data.len())
            .expect("native memory allocation");
        let mut params = Parameters::new(vec![]);
        params.push_int(read_fd);
        params.push_long(read_buf_addr);
        #[expect(clippy::cast_possible_wrap, clippy::cast_possible_truncation)]
        params.push_int(test_data.len() as i32);
        let result = read_0(thread.clone(), params).await?;
        assert_eq!(result, Some(Value::Int(expected_written)));
        let read_back = vm
            .native_memory()
            .read_bytes(read_buf_addr, test_data.len());
        assert_eq!(&read_back, test_data);

        // Close
        let mut params = Parameters::new(vec![]);
        params.push_int(read_fd);
        close_0(thread, params).await?;

        let _ = std::fs::remove_file(&temp_file);
        Ok(())
    }

    #[tokio::test]
    async fn test_rewind_default_params() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = rewind(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_fopen_getlinelen_rewind_openat_and_io_errors() -> Result<()> {
        let (vm, thread) = crate::test::java11_thread().await?;
        let temp = tempfile::NamedTempFile::new()?;
        std::fs::write(temp.path(), b"line1\nline2\n")?;
        let path_addr = write_cstring_to_native(&*vm, temp.path().to_str().expect("path"));
        let mode_addr = write_cstring_to_native(&*vm, "r");
        let missing_addr = write_cstring_to_native(&*vm, "/nonexistent_io_test_xyz");

        // fopen_0 (ok + ENOENT), getlinelen (line1, line2, EOF -1, EBADF), rewind (ok + EBADF), fclose_1
        assert!(
            fopen_0(
                thread.clone(),
                Parameters::new(vec![Value::Long(missing_addr), Value::Long(mode_addr)]),
            )
            .await
            .is_err()
        );
        let fp = fopen_0(
            thread.clone(),
            Parameters::new(vec![Value::Long(path_addr), Value::Long(mode_addr)]),
        )
        .await?
        .expect("fp")
        .as_i64()?;
        assert_eq!(
            getlinelen(thread.clone(), Parameters::new(vec![Value::Long(fp)])).await?,
            Some(Value::Int(6))
        );
        assert_eq!(
            getlinelen(thread.clone(), Parameters::new(vec![Value::Long(fp)])).await?,
            Some(Value::Int(6))
        );
        assert_eq!(
            getlinelen(thread.clone(), Parameters::new(vec![Value::Long(fp)])).await?,
            Some(Value::Int(-1))
        );
        rewind(thread.clone(), Parameters::new(vec![Value::Long(fp)])).await?;
        assert_eq!(
            getlinelen(thread.clone(), Parameters::new(vec![Value::Long(fp)])).await?,
            Some(Value::Int(6))
        );
        fclose_1(thread.clone(), Parameters::new(vec![Value::Long(fp)])).await?;
        assert!(
            getlinelen(thread.clone(), Parameters::new(vec![Value::Long(fp)]))
                .await
                .is_err()
        );
        assert!(
            rewind(thread.clone(), Parameters::new(vec![Value::Long(fp)]))
                .await
                .is_err()
        );

        // openat_0 (ok + ENOENT), read/write wrappers + negative/EFAULT/EBADF errors, close (Java 8)
        assert!(
            open_0(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(missing_addr),
                    Value::Int(0),
                    Value::Int(0)
                ]),
            )
            .await
            .is_err()
        );
        assert!(
            openat_0(
                thread.clone(),
                Parameters::new(vec![
                    Value::Int(libc::AT_FDCWD),
                    Value::Long(missing_addr),
                    Value::Int(0),
                    Value::Int(0),
                ]),
            )
            .await
            .is_err()
        );
        let fd = openat_0(
            thread.clone(),
            Parameters::new(vec![
                Value::Int(libc::AT_FDCWD),
                Value::Long(path_addr),
                Value::Int(libc::O_RDWR),
                Value::Int(0),
            ]),
        )
        .await?
        .expect("fd")
        .as_i32()?;

        let buf = vm.native_memory().allocate(8).expect("buf");
        vm.native_memory().write_bytes(buf, b"ABCD");
        assert_eq!(
            write(
                thread.clone(),
                Parameters::new(vec![Value::Int(fd), Value::Long(buf), Value::Int(4)]),
            )
            .await?,
            Some(Value::Int(4))
        );
        assert_eq!(
            read(
                thread.clone(),
                Parameters::new(vec![Value::Int(fd), Value::Long(buf), Value::Int(4)]),
            )
            .await?,
            Some(Value::Int(4))
        );
        // Invalid count / invalid native address / invalid fd
        assert!(
            read_0(
                thread.clone(),
                Parameters::new(vec![Value::Int(fd), Value::Long(buf), Value::Int(-1)]),
            )
            .await
            .is_err()
        );
        assert!(
            read_0(
                thread.clone(),
                Parameters::new(vec![Value::Int(fd), Value::Long(0), Value::Int(4)]),
            )
            .await
            .is_err()
        );
        assert!(
            read_0(
                thread.clone(),
                Parameters::new(vec![Value::Int(99999), Value::Long(buf), Value::Int(4)]),
            )
            .await
            .is_err()
        );
        assert!(
            write_0(
                thread.clone(),
                Parameters::new(vec![Value::Int(fd), Value::Long(buf), Value::Int(-1)]),
            )
            .await
            .is_err()
        );
        assert!(
            write_0(
                thread.clone(),
                Parameters::new(vec![Value::Int(fd), Value::Long(0), Value::Int(4)]),
            )
            .await
            .is_err()
        );
        assert!(
            write_0(
                thread.clone(),
                Parameters::new(vec![Value::Int(99999), Value::Long(buf), Value::Int(4)]),
            )
            .await
            .is_err()
        );
        close(thread, Parameters::new(vec![Value::Int(fd)])).await?;
        Ok(())
    }
}
