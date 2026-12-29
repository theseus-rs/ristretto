use super::super::common::throw_unix_exception;
use super::helpers::read_native_path;
#[cfg(any(target_os = "android", target_os = "linux", target_os = "macos"))]
use super::helpers::{last_errno, to_cstring};
use ristretto_classfile::JAVA_17;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
#[cfg(any(target_os = "android", target_os = "linux", target_os = "macos"))]
use ristretto_types::Error::InternalError;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result, VM};
use std::sync::Arc;

#[intrinsic_method(
    "sun/nio/fs/UnixNativeDispatcher.fgetxattr0(IJJI)I",
    GreaterThanOrEqual(JAVA_17)
)]
pub async fn fgetxattr_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value_len = parameters.pop_int()?;
    let value_address = parameters.pop_long()?;
    let name_address = parameters.pop_long()?;
    let fd = parameters.pop_int()?;
    let vm = thread.vm()?;
    #[cfg_attr(not(target_family = "unix"), expect(unused_variables))]
    let name_str = read_native_path(&*vm, name_address)?;

    if value_len < 0 {
        return Err(throw_unix_exception(&thread, libc::EINVAL).await);
    }
    let value_len = usize::try_from(value_len)?;
    if value_len > 0
        && vm
            .native_memory()
            .try_read_bytes(value_address, value_len)
            .is_none()
    {
        return Err(throw_unix_exception(&thread, libc::EFAULT).await);
    }
    let mut value = vec![0u8; value_len];
    let value_pointer = if value_len == 0 {
        std::ptr::null_mut()
    } else {
        value.as_mut_ptr().cast::<libc::c_void>()
    };

    #[cfg(target_os = "macos")]
    {
        let c_name = to_cstring(&name_str)?;
        #[expect(unsafe_code)]
        // SAFETY: `c_name` is a valid CString and `value_pointer` is null or points to `value_len`
        // writable bytes.
        let result =
            unsafe { libc::fgetxattr(fd, c_name.as_ptr(), value_pointer, value_len, 0, 0) };
        if result < 0 {
            return Err(throw_unix_exception(&thread, last_errno()).await);
        }
        let result = usize::try_from(result)?;
        if value_len > 0
            && result > 0
            && !vm.native_memory().try_write_bytes(
                value_address,
                value.get(..result).ok_or_else(|| {
                    InternalError("fgetxattr returned more bytes than requested".to_string())
                })?,
            )
        {
            return Err(throw_unix_exception(&thread, libc::EFAULT).await);
        }
        Ok(Some(Value::Int(i32::try_from(result)?)))
    }
    #[cfg(any(target_os = "android", target_os = "linux"))]
    {
        let c_name = to_cstring(&name_str)?;
        #[expect(unsafe_code)]
        // SAFETY: `c_name` is a valid CString and `value_pointer` is null or points to `value_len`
        // writable bytes.
        let result = unsafe { libc::fgetxattr(fd, c_name.as_ptr(), value_pointer, value_len) };
        if result < 0 {
            return Err(throw_unix_exception(&thread, last_errno()).await);
        }
        let result = usize::try_from(result)?;
        if value_len > 0
            && result > 0
            && !vm.native_memory().try_write_bytes(
                value_address,
                value.get(..result).ok_or_else(|| {
                    InternalError("fgetxattr returned more bytes than requested".to_string())
                })?,
            )
        {
            return Err(throw_unix_exception(&thread, libc::EFAULT).await);
        }
        Ok(Some(Value::Int(i32::try_from(result)?)))
    }
    #[cfg(all(
        target_family = "unix",
        not(any(target_os = "android", target_os = "linux", target_os = "macos"))
    ))]
    {
        let _ = (fd, name_str, value_pointer, value);
        Err(throw_unix_exception(&thread, libc::ENOTSUP).await)
    }
    #[cfg(not(target_family = "unix"))]
    {
        let _ = (fd, value_address, value_len);
        Err(InternalError(
            "fgetxattr is not supported on this platform".to_string(),
        ))
    }
}

#[intrinsic_method(
    "sun/nio/fs/UnixNativeDispatcher.flistxattr(IJI)I",
    GreaterThanOrEqual(JAVA_17)
)]
pub async fn flistxattr<T: Thread + 'static>(
    #[cfg_attr(not(target_family = "unix"), expect(unused_variables))] thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let size = parameters.pop_int()?;
    let list_address = parameters.pop_long()?;
    let fd = parameters.pop_int()?;
    let vm = thread.vm()?;

    if size < 0 {
        return Err(throw_unix_exception(&thread, libc::EINVAL).await);
    }
    let size = usize::try_from(size)?;
    if size > 0
        && vm
            .native_memory()
            .try_read_bytes(list_address, size)
            .is_none()
    {
        return Err(throw_unix_exception(&thread, libc::EFAULT).await);
    }
    let mut list = vec![0u8; size];
    let list_pointer = if size == 0 {
        std::ptr::null_mut()
    } else {
        list.as_mut_ptr().cast::<libc::c_char>()
    };

    #[cfg(target_os = "macos")]
    {
        #[expect(unsafe_code)]
        // SAFETY: `list_pointer` is null when `size == 0` or points to `size` writable bytes.
        let result = unsafe { libc::flistxattr(fd, list_pointer, size, 0) };
        if result < 0 {
            return Err(throw_unix_exception(&thread, last_errno()).await);
        }
        let result = usize::try_from(result)?;
        if size > 0
            && result > 0
            && !vm.native_memory().try_write_bytes(
                list_address,
                list.get(..result).ok_or_else(|| {
                    InternalError("flistxattr returned more bytes than requested".to_string())
                })?,
            )
        {
            return Err(throw_unix_exception(&thread, libc::EFAULT).await);
        }
        Ok(Some(Value::Int(i32::try_from(result)?)))
    }
    #[cfg(any(target_os = "android", target_os = "linux"))]
    {
        #[expect(unsafe_code)]
        // SAFETY: `list_pointer` is null when `size == 0` or points to `size` writable bytes.
        let result = unsafe { libc::flistxattr(fd, list_pointer, size) };
        if result < 0 {
            return Err(throw_unix_exception(&thread, last_errno()).await);
        }
        let result = usize::try_from(result)?;
        if size > 0
            && result > 0
            && !vm.native_memory().try_write_bytes(
                list_address,
                list.get(..result).ok_or_else(|| {
                    InternalError("flistxattr returned more bytes than requested".to_string())
                })?,
            )
        {
            return Err(throw_unix_exception(&thread, libc::EFAULT).await);
        }
        Ok(Some(Value::Int(i32::try_from(result)?)))
    }
    #[cfg(all(
        target_family = "unix",
        not(any(target_os = "android", target_os = "linux", target_os = "macos"))
    ))]
    {
        let _ = (fd, list_pointer, list);
        Err(throw_unix_exception(&thread, libc::ENOTSUP).await)
    }
    #[cfg(not(target_family = "unix"))]
    {
        let _ = (fd, list_address, size);
        Err(InternalError(
            "flistxattr is not supported on this platform".to_string(),
        ))
    }
}

#[intrinsic_method(
    "sun/nio/fs/UnixNativeDispatcher.fremovexattr0(IJ)V",
    GreaterThanOrEqual(JAVA_17)
)]
pub async fn fremovexattr_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let name_address = parameters.pop_long()?;
    let fd = parameters.pop_int()?;
    let vm = thread.vm()?;
    #[cfg_attr(not(target_family = "unix"), expect(unused_variables))]
    let name_str = read_native_path(&*vm, name_address)?;

    #[cfg(target_os = "macos")]
    {
        let c_name = to_cstring(&name_str)?;
        #[expect(unsafe_code)]
        // SAFETY: `c_name` is a valid NUL-terminated CString.
        let result = unsafe { libc::fremovexattr(fd, c_name.as_ptr(), 0) };
        if result < 0 {
            return Err(throw_unix_exception(&thread, last_errno()).await);
        }
        Ok(None)
    }
    #[cfg(any(target_os = "android", target_os = "linux"))]
    {
        let c_name = to_cstring(&name_str)?;
        #[expect(unsafe_code)]
        // SAFETY: `c_name` is a valid NUL-terminated CString.
        let result = unsafe { libc::fremovexattr(fd, c_name.as_ptr()) };
        if result < 0 {
            return Err(throw_unix_exception(&thread, last_errno()).await);
        }
        Ok(None)
    }
    #[cfg(all(
        target_family = "unix",
        not(any(target_os = "android", target_os = "linux", target_os = "macos"))
    ))]
    {
        let _ = (fd, name_str);
        Err(throw_unix_exception(&thread, libc::ENOTSUP).await)
    }
    #[cfg(not(target_family = "unix"))]
    {
        let _ = fd;
        Err(InternalError(
            "fremovexattr is not supported on this platform".to_string(),
        ))
    }
}

#[intrinsic_method(
    "sun/nio/fs/UnixNativeDispatcher.fsetxattr0(IJJI)V",
    GreaterThanOrEqual(JAVA_17)
)]
pub async fn fsetxattr_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value_len = parameters.pop_int()?;
    let value_address = parameters.pop_long()?;
    let name_address = parameters.pop_long()?;
    let fd = parameters.pop_int()?;
    let vm = thread.vm()?;
    #[cfg_attr(not(target_family = "unix"), expect(unused_variables))]
    let name_str = read_native_path(&*vm, name_address)?;
    if value_len < 0 {
        return Err(throw_unix_exception(&thread, libc::EINVAL).await);
    }
    let value_len = usize::try_from(value_len)?;
    let value = if value_len == 0 {
        Vec::new()
    } else if let Some(value) = vm.native_memory().try_read_bytes(value_address, value_len) {
        value
    } else {
        return Err(throw_unix_exception(&thread, libc::EFAULT).await);
    };
    let value_pointer = if value_len == 0 {
        std::ptr::null()
    } else {
        value.as_ptr().cast::<libc::c_void>()
    };

    #[cfg(target_os = "macos")]
    {
        let c_name = to_cstring(&name_str)?;
        #[expect(unsafe_code)]
        // SAFETY: `c_name` is a valid CString and `value_pointer` is null or points to `value_len`
        // readable bytes.
        let result =
            unsafe { libc::fsetxattr(fd, c_name.as_ptr(), value_pointer, value_len, 0, 0) };
        if result < 0 {
            return Err(throw_unix_exception(&thread, last_errno()).await);
        }
        Ok(None)
    }
    #[cfg(any(target_os = "android", target_os = "linux"))]
    {
        let c_name = to_cstring(&name_str)?;
        #[expect(unsafe_code)]
        // SAFETY: `c_name` is a valid CString and `value_pointer` is null or points to `value_len`
        // readable bytes.
        let result = unsafe { libc::fsetxattr(fd, c_name.as_ptr(), value_pointer, value_len, 0) };
        if result < 0 {
            return Err(throw_unix_exception(&thread, last_errno()).await);
        }
        Ok(None)
    }
    #[cfg(all(
        target_family = "unix",
        not(any(target_os = "android", target_os = "linux", target_os = "macos"))
    ))]
    {
        let _ = (fd, name_str, value_pointer, value);
        Err(throw_unix_exception(&thread, libc::ENOTSUP).await)
    }
    #[cfg(not(target_family = "unix"))]
    {
        let _ = (fd, value_address, value_len);
        Err(InternalError(
            "fsetxattr is not supported on this platform".to_string(),
        ))
    }
}

#[cfg(all(test, target_family = "unix", not(target_family = "wasm")))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_fgetxattr_0_default_params() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = fgetxattr_0(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    async fn test_flistxattr_default_params() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = flistxattr(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    async fn test_fremovexattr_0_default_params() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = fremovexattr_0(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    async fn test_fsetxattr_0_default_params() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = fsetxattr_0(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_xattr_roundtrip_and_validation_errors() -> Result<()> {
        use std::os::fd::AsRawFd;

        let (vm, thread) = crate::test::thread().await?;
        let file =
            tempfile::NamedTempFile::new_in(".").or_else(|_| tempfile::NamedTempFile::new())?;
        let fd = file.as_file().as_raw_fd();

        let attr_name = b"user.ristretto_xattr_test\0";
        let name_addr = vm.native_memory().allocate(attr_name.len()).expect("name");
        vm.native_memory().write_bytes(name_addr, attr_name);
        let val_addr = vm.native_memory().allocate(32).expect("val");
        vm.native_memory().write_bytes(val_addr, b"hello");
        let list_addr = vm.native_memory().allocate(256).expect("list");

        // Validation errors: negative lengths and invalid native addresses
        assert!(
            fsetxattr_0(
                thread.clone(),
                Parameters::new(vec![
                    Value::Int(fd),
                    Value::Long(name_addr),
                    Value::Long(val_addr),
                    Value::Int(-1),
                ]),
            )
            .await
            .is_err()
        );
        assert!(
            fsetxattr_0(
                thread.clone(),
                Parameters::new(vec![
                    Value::Int(fd),
                    Value::Long(name_addr),
                    Value::Long(0),
                    Value::Int(4),
                ]),
            )
            .await
            .is_err()
        );
        assert!(
            fgetxattr_0(
                thread.clone(),
                Parameters::new(vec![
                    Value::Int(fd),
                    Value::Long(name_addr),
                    Value::Long(val_addr),
                    Value::Int(-1),
                ]),
            )
            .await
            .is_err()
        );
        assert!(
            fgetxattr_0(
                thread.clone(),
                Parameters::new(vec![
                    Value::Int(fd),
                    Value::Long(name_addr),
                    Value::Long(0),
                    Value::Int(4),
                ]),
            )
            .await
            .is_err()
        );
        assert!(
            flistxattr(
                thread.clone(),
                Parameters::new(vec![Value::Int(fd), Value::Long(list_addr), Value::Int(-1)]),
            )
            .await
            .is_err()
        );
        assert!(
            flistxattr(
                thread.clone(),
                Parameters::new(vec![Value::Int(fd), Value::Long(0), Value::Int(16)]),
            )
            .await
            .is_err()
        );

        // Full set -> query size -> get -> list size -> list -> empty set -> remove -> remove missing
        if fsetxattr_0(
            thread.clone(),
            Parameters::new(vec![
                Value::Int(fd),
                Value::Long(name_addr),
                Value::Long(val_addr),
                Value::Int(5),
            ]),
        )
        .await
        .is_ok()
        {
            let size = fgetxattr_0(
                thread.clone(),
                Parameters::new(vec![
                    Value::Int(fd),
                    Value::Long(name_addr),
                    Value::Long(0),
                    Value::Int(0),
                ]),
            )
            .await?;
            assert_eq!(size, Some(Value::Int(5)));

            let read_buf = vm.native_memory().allocate(16).expect("read_buf");
            let read_len = fgetxattr_0(
                thread.clone(),
                Parameters::new(vec![
                    Value::Int(fd),
                    Value::Long(name_addr),
                    Value::Long(read_buf),
                    Value::Int(16),
                ]),
            )
            .await?;
            assert_eq!(read_len, Some(Value::Int(5)));
            assert_eq!(
                vm.native_memory().try_read_bytes(read_buf, 5),
                Some(b"hello".to_vec())
            );
            vm.native_memory().free(read_buf);

            let list_sz = flistxattr(
                thread.clone(),
                Parameters::new(vec![Value::Int(fd), Value::Long(0), Value::Int(0)]),
            )
            .await?
            .expect("list_sz")
            .as_i32()?;
            assert!(list_sz >= 0);
            let list_got = flistxattr(
                thread.clone(),
                Parameters::new(vec![
                    Value::Int(fd),
                    Value::Long(list_addr),
                    Value::Int(256),
                ]),
            )
            .await?
            .expect("list_got")
            .as_i32()?;
            assert!(list_got >= 0);

            // Set zero-length value
            fsetxattr_0(
                thread.clone(),
                Parameters::new(vec![
                    Value::Int(fd),
                    Value::Long(name_addr),
                    Value::Long(0),
                    Value::Int(0),
                ]),
            )
            .await?;

            // Remove then removing again fails with ENODATA
            fremovexattr_0(
                thread.clone(),
                Parameters::new(vec![Value::Int(fd), Value::Long(name_addr)]),
            )
            .await?;
            assert!(
                fremovexattr_0(
                    thread.clone(),
                    Parameters::new(vec![Value::Int(fd), Value::Long(name_addr)]),
                )
                .await
                .is_err()
            );
        }

        // Bad fd error path for flistxattr and fgetxattr_0
        assert!(
            flistxattr(
                thread.clone(),
                Parameters::new(vec![Value::Int(-1), Value::Long(0), Value::Int(0)]),
            )
            .await
            .is_err()
        );
        assert!(
            fgetxattr_0(
                thread,
                Parameters::new(vec![
                    Value::Int(-1),
                    Value::Long(name_addr),
                    Value::Long(0),
                    Value::Int(0),
                ]),
            )
            .await
            .is_err()
        );

        for ptr in [name_addr, val_addr, list_addr] {
            vm.native_memory().free(ptr);
        }
        Ok(())
    }
}
