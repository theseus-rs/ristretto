use super::super::common::throw_unix_exception;
#[cfg(target_os = "wasi")]
use super::helpers::wasm_linux_errno;
#[cfg(target_family = "unix")]
use super::helpers::{last_errno, to_cstring};
use super::helpers::{path_from_bytes, read_native_path};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result, VM};
use std::sync::Arc;

#[cfg(target_family = "unix")]
#[intrinsic_method("sun/nio/fs/UnixNativeDispatcher.link0(JJ)V", Any)]
pub async fn link_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let new_address = parameters.pop_long()?;
    let existing_address = parameters.pop_long()?;
    let vm = thread.vm()?;
    let existing_path = read_native_path(&*vm, existing_address)?;
    let new_path = read_native_path(&*vm, new_address)?;

    if let Err(e) = std::fs::hard_link(path_from_bytes(&existing_path), path_from_bytes(&new_path))
    {
        let errno = e.raw_os_error().unwrap_or(5);
        return Err(throw_unix_exception(&thread, errno).await);
    }
    Ok(None)
}

#[cfg(target_family = "unix")]
#[intrinsic_method("sun/nio/fs/UnixNativeDispatcher.mknod0(JIJ)V", Any)]
pub async fn mknod_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let dev = parameters.pop_long()?;
    let mode = parameters.pop_int()?;
    let path_address = parameters.pop_long()?;
    let vm = thread.vm()?;
    #[cfg_attr(not(target_family = "unix"), expect(unused_variables))]
    let path_str = read_native_path(&*vm, path_address)?;

    #[cfg(target_family = "unix")]
    {
        let c_path = to_cstring(&path_str)?;
        #[expect(clippy::cast_sign_loss)]
        #[cfg_attr(target_os = "macos", expect(clippy::cast_possible_truncation))]
        #[expect(unsafe_code)]
        // SAFETY: `c_path` is a valid NUL-terminated CString.
        let result =
            unsafe { libc::mknod(c_path.as_ptr(), mode as libc::mode_t, dev as libc::dev_t) };
        if result < 0 {
            return Err(throw_unix_exception(&thread, last_errno()).await);
        }
        Ok(None)
    }
    #[cfg(not(target_family = "unix"))]
    {
        let _ = (mode, dev);
        Err(InternalError(
            "mknod is not supported on this platform".to_string(),
        ))
    }
}

#[cfg(any(target_family = "unix", target_os = "wasi"))]
#[intrinsic_method("sun/nio/fs/UnixNativeDispatcher.readlink0(J)[B", Any)]
pub async fn readlink_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let path_address = parameters.pop_long()?;
    let vm = thread.vm()?;
    let path_str = read_native_path(&*vm, path_address)?;

    let target = match std::fs::read_link(path_from_bytes(&path_str)) {
        Ok(t) => t,
        Err(e) => {
            #[cfg(target_os = "wasi")]
            let errno = wasm_linux_errno(&e);
            #[cfg(not(target_os = "wasi"))]
            let errno = e.raw_os_error().unwrap_or(22);
            return Err(throw_unix_exception(&thread, errno).await);
        }
    };

    let target_bytes = target.as_os_str().as_encoded_bytes().to_vec();
    let target_i8: &[i8] = zerocopy::transmute_ref!(target_bytes.as_slice());
    Ok(Some(
        Value::try_new_object_async(vm.garbage_collector(), Reference::from(target_i8.to_vec()))
            .await?,
    ))
}

#[cfg(any(target_family = "unix", target_os = "wasi"))]
#[intrinsic_method("sun/nio/fs/UnixNativeDispatcher.realpath0(J)[B", Any)]
pub async fn realpath_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let path_address = parameters.pop_long()?;

    let vm = thread.vm()?;
    let path_bytes = read_native_path(&*vm, path_address)?;

    let canonical = match std::fs::canonicalize(path_from_bytes(&path_bytes)) {
        Ok(c) => c,
        Err(error) => {
            #[cfg(target_family = "unix")]
            let errno = error.raw_os_error().unwrap_or(2);
            #[cfg(target_os = "wasi")]
            let errno = wasm_linux_errno(&error);
            return Err(throw_unix_exception(&thread, errno).await);
        }
    };

    let canonical_bytes = canonical.as_os_str().as_encoded_bytes().to_vec();
    let canonical_i8: &[i8] = zerocopy::transmute_ref!(canonical_bytes.as_slice());
    Ok(Some(
        Value::try_new_object_async(
            thread.vm()?.garbage_collector(),
            Reference::from(canonical_i8.to_vec()),
        )
        .await?,
    ))
}

#[cfg(target_family = "unix")]
#[intrinsic_method("sun/nio/fs/UnixNativeDispatcher.rename0(JJ)V", Any)]
pub async fn rename_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let to_address = parameters.pop_long()?;
    let from_address = parameters.pop_long()?;
    let vm = thread.vm()?;
    let from_path = read_native_path(&*vm, from_address)?;
    let to_path = read_native_path(&*vm, to_address)?;

    if let Err(e) = std::fs::rename(path_from_bytes(&from_path), path_from_bytes(&to_path)) {
        let errno = e.raw_os_error().unwrap_or(5);
        return Err(throw_unix_exception(&thread, errno).await);
    }
    Ok(None)
}

#[cfg(target_family = "unix")]
#[intrinsic_method("sun/nio/fs/UnixNativeDispatcher.renameat0(IJIJ)V", Any)]
pub async fn renameat_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let to_address = parameters.pop_long()?;
    let tofd = parameters.pop_int()?;
    let from_address = parameters.pop_long()?;
    let fromfd = parameters.pop_int()?;
    let vm = thread.vm()?;
    #[cfg_attr(not(target_family = "unix"), expect(unused_variables))]
    let from_path = read_native_path(&*vm, from_address)?;
    #[cfg_attr(not(target_family = "unix"), expect(unused_variables))]
    let to_path = read_native_path(&*vm, to_address)?;

    #[cfg(target_family = "unix")]
    {
        let c_from = to_cstring(&from_path)?;
        let c_to = to_cstring(&to_path)?;
        #[expect(unsafe_code)]
        // SAFETY: `c_from` and `c_to` are valid NUL-terminated CStrings.
        let result = unsafe { libc::renameat(fromfd, c_from.as_ptr(), tofd, c_to.as_ptr()) };
        if result < 0 {
            return Err(throw_unix_exception(&thread, last_errno()).await);
        }
        Ok(None)
    }
    #[cfg(not(target_family = "unix"))]
    {
        let _ = (fromfd, tofd);
        Err(InternalError(
            "renameat is not supported on this platform".to_string(),
        ))
    }
}

#[cfg(target_family = "unix")]
#[intrinsic_method("sun/nio/fs/UnixNativeDispatcher.symlink0(JJ)V", Any)]
pub async fn symlink_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let link_address = parameters.pop_long()?;
    let target_address = parameters.pop_long()?;
    let vm = thread.vm()?;
    #[cfg_attr(not(target_family = "unix"), expect(unused_variables))]
    let target_path = read_native_path(&*vm, target_address)?;
    #[cfg_attr(not(target_family = "unix"), expect(unused_variables))]
    let link_path = read_native_path(&*vm, link_address)?;

    #[cfg(target_family = "unix")]
    {
        if let Err(e) =
            std::os::unix::fs::symlink(path_from_bytes(&target_path), path_from_bytes(&link_path))
        {
            let errno = e.raw_os_error().unwrap_or(5);
            return Err(throw_unix_exception(&thread, errno).await);
        }
        Ok(None)
    }
    #[cfg(not(target_family = "unix"))]
    {
        Err(InternalError(
            "symlink is not supported on this platform".to_string(),
        ))
    }
}

#[cfg(target_family = "unix")]
#[intrinsic_method("sun/nio/fs/UnixNativeDispatcher.unlink0(J)V", Any)]
pub async fn unlink_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let path_address = parameters.pop_long()?;
    let vm = thread.vm()?;
    let path_str = read_native_path(&*vm, path_address)?;

    if let Err(e) = std::fs::remove_file(path_from_bytes(&path_str)) {
        let errno = e.raw_os_error().unwrap_or(5);
        return Err(throw_unix_exception(&thread, errno).await);
    }
    Ok(None)
}

#[cfg(target_family = "unix")]
#[intrinsic_method("sun/nio/fs/UnixNativeDispatcher.unlinkat0(IJI)V", Any)]
pub async fn unlinkat_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let flag = parameters.pop_int()?;
    let path_address = parameters.pop_long()?;
    let dfd = parameters.pop_int()?;
    let vm = thread.vm()?;
    #[cfg_attr(not(target_family = "unix"), expect(unused_variables))]
    let path_str = read_native_path(&*vm, path_address)?;

    #[cfg(target_family = "unix")]
    {
        let c_path = to_cstring(&path_str)?;
        #[expect(unsafe_code)]
        // SAFETY: `c_path` is a valid NUL-terminated CString.
        let result = unsafe { libc::unlinkat(dfd, c_path.as_ptr(), flag) };
        if result < 0 {
            return Err(throw_unix_exception(&thread, last_errno()).await);
        }
        Ok(None)
    }
    #[cfg(not(target_family = "unix"))]
    {
        let _ = (dfd, flag);
        Err(InternalError(
            "unlinkat is not supported on this platform".to_string(),
        ))
    }
}

#[cfg(all(test, target_family = "unix", not(target_family = "wasm")))]
mod tests {
    use super::super::helpers::write_cstring_to_native;
    use super::*;
    use zerocopy::transmute_ref;

    #[tokio::test]
    async fn test_link_0_default_params() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = link_0(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    async fn test_link_0_success() -> Result<()> {
        let (vm, thread) = crate::test::thread().await.expect("thread");
        let src = std::env::current_dir().unwrap().join("_test_link_src.tmp");
        let dst = std::env::current_dir().unwrap().join("_test_link_dst.tmp");
        std::fs::write(&src, b"link test").unwrap();
        let _ = std::fs::remove_file(&dst);

        let src_addr = write_cstring_to_native(&*vm, src.to_str().unwrap());
        let dst_addr = write_cstring_to_native(&*vm, dst.to_str().unwrap());
        let mut params = Parameters::new(vec![]);
        params.push_long(src_addr);
        params.push_long(dst_addr);
        let result = link_0(thread, params).await?;
        assert_eq!(result, None);
        assert!(dst.exists());

        let _ = std::fs::remove_file(&src);
        let _ = std::fs::remove_file(&dst);
        Ok(())
    }

    #[tokio::test]
    async fn test_mknod_0_default_params() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = mknod_0(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    async fn test_readlink_0_default_params() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = readlink_0(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    #[cfg(target_family = "unix")]
    async fn test_symlink_readlink_success() -> Result<()> {
        let (vm, thread) = crate::test::thread().await.expect("thread");
        let target = std::env::current_dir()
            .unwrap()
            .join("_test_symlink_target.tmp");
        let link = std::env::current_dir()
            .unwrap()
            .join("_test_symlink_link.tmp");
        std::fs::write(&target, b"symlink test").unwrap();
        let _ = std::fs::remove_file(&link);

        let target_addr = write_cstring_to_native(&*vm, target.to_str().unwrap());
        let link_addr = write_cstring_to_native(&*vm, link.to_str().unwrap());
        let mut params = Parameters::new(vec![]);
        params.push_long(target_addr);
        params.push_long(link_addr);
        let result = symlink_0(thread.clone(), params).await?;
        assert_eq!(result, None);
        assert!(link.exists());

        // readlink
        let link_addr2 = write_cstring_to_native(&*vm, link.to_str().unwrap());
        let mut params = Parameters::new(vec![]);
        params.push_long(link_addr2);
        let result = readlink_0(thread, params).await?;
        let bytes = result.expect("readlink result");
        let bytes = bytes.as_byte_vec_ref()?;
        let bytes: &[u8] = transmute_ref!(&*bytes);
        let read_target = String::from_utf8_lossy(bytes);
        assert_eq!(read_target, target.to_str().unwrap());

        let _ = std::fs::remove_file(&link);
        let _ = std::fs::remove_file(&target);
        Ok(())
    }

    #[tokio::test]
    async fn test_realpath_0_default_params() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = realpath_0(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    async fn test_realpath_0_success() -> Result<()> {
        let (vm, thread) = crate::test::thread().await.expect("thread");
        let path_addr = write_cstring_to_native(&*vm, "/");
        let mut params = Parameters::new(vec![]);
        params.push_long(path_addr);
        let result = realpath_0(thread, params).await?;
        let bytes = result.expect("realpath result");
        let bytes = bytes.as_byte_vec_ref()?;
        let bytes: &[u8] = transmute_ref!(&*bytes);
        let resolved = String::from_utf8_lossy(bytes);
        assert!(
            resolved.starts_with('/'),
            "resolved path should be absolute, got {resolved}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_rename_0_default_params() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = rename_0(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    async fn test_renameat_0_default_params() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = renameat_0(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    async fn test_symlink_0_default_params() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = symlink_0(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    async fn test_unlink_0_default_params() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = unlink_0(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    async fn test_unlinkat_0_default_params() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = unlinkat_0(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    #[cfg(target_family = "unix")]
    async fn test_rename() -> Result<()> {
        let (vm, thread) = crate::test::thread().await.expect("thread");
        let from = std::env::current_dir()
            .unwrap()
            .join("_test_rename_from.tmp");
        let to = std::env::current_dir().unwrap().join("_test_rename_to.tmp");
        std::fs::write(&from, b"test").unwrap();
        let _ = std::fs::remove_file(&to);

        let from_addr = write_cstring_to_native(&*vm, from.to_str().unwrap());
        let to_addr = write_cstring_to_native(&*vm, to.to_str().unwrap());
        let mut params = Parameters::new(vec![]);
        params.push_long(from_addr);
        params.push_long(to_addr);
        rename_0(thread, params).await?;

        assert!(!from.exists());
        assert!(to.exists());
        let _ = std::fs::remove_file(&to);
        Ok(())
    }

    #[tokio::test]
    #[cfg(target_family = "unix")]
    async fn test_unlink() -> Result<()> {
        let (vm, thread) = crate::test::thread().await.expect("thread");
        let path = std::env::current_dir().unwrap().join("_test_unlink_0.tmp");
        std::fs::write(&path, b"test").unwrap();

        let path_addr = write_cstring_to_native(&*vm, path.to_str().unwrap());
        let mut params = Parameters::new(vec![]);
        params.push_long(path_addr);
        unlink_0(thread, params).await?;
        assert!(!path.exists());
        Ok(())
    }

    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_path_mknod_renameat_unlinkat_and_errors() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let dir = tempfile::tempdir()?;
        let missing = write_cstring_to_native(&*vm, "/nonexistent_path_ops_xyz");

        // Error paths
        assert!(
            link_0(
                thread.clone(),
                Parameters::new(vec![Value::Long(missing), Value::Long(missing)]),
            )
            .await
            .is_err()
        );
        assert!(
            readlink_0(thread.clone(), Parameters::new(vec![Value::Long(missing)]))
                .await
                .is_err()
        );
        assert!(
            realpath_0(thread.clone(), Parameters::new(vec![Value::Long(missing)]))
                .await
                .is_err()
        );
        assert!(
            rename_0(
                thread.clone(),
                Parameters::new(vec![Value::Long(missing), Value::Long(missing)]),
            )
            .await
            .is_err()
        );
        assert!(
            symlink_0(
                thread.clone(),
                Parameters::new(vec![Value::Long(missing), Value::Long(missing)]),
            )
            .await
            .is_err()
        );
        assert!(
            unlink_0(thread.clone(), Parameters::new(vec![Value::Long(missing)]))
                .await
                .is_err()
        );

        // mknod_0 (FIFO + error)
        let fifo_path = dir.path().join("test.fifo");
        let fifo_addr = write_cstring_to_native(&*vm, fifo_path.to_str().expect("fifo path"));
        #[expect(clippy::cast_possible_wrap)]
        let fifo_mode = (libc::S_IFIFO | 0o600) as i32;
        mknod_0(
            thread.clone(),
            Parameters::new(vec![
                Value::Long(fifo_addr),
                Value::Int(fifo_mode),
                Value::Long(0),
            ]),
        )
        .await?;
        assert!(fifo_path.exists());
        // Creating the same FIFO again fails with EEXIST
        assert!(
            mknod_0(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(fifo_addr),
                    Value::Int(fifo_mode),
                    Value::Long(0),
                ]),
            )
            .await
            .is_err()
        );

        // renameat_0 & unlinkat_0 (success + error)
        let f1 = dir.path().join("a.txt");
        let f2 = dir.path().join("b.txt");
        std::fs::write(&f1, b"abc")?;
        let f1_addr = write_cstring_to_native(&*vm, f1.to_str().expect("f1"));
        let f2_addr = write_cstring_to_native(&*vm, f2.to_str().expect("f2"));
        renameat_0(
            thread.clone(),
            Parameters::new(vec![
                Value::Int(libc::AT_FDCWD),
                Value::Long(f1_addr),
                Value::Int(libc::AT_FDCWD),
                Value::Long(f2_addr),
            ]),
        )
        .await?;
        assert!(!f1.exists() && f2.exists());
        assert!(
            renameat_0(
                thread.clone(),
                Parameters::new(vec![
                    Value::Int(libc::AT_FDCWD),
                    Value::Long(missing),
                    Value::Int(libc::AT_FDCWD),
                    Value::Long(f2_addr),
                ]),
            )
            .await
            .is_err()
        );

        unlinkat_0(
            thread.clone(),
            Parameters::new(vec![
                Value::Int(libc::AT_FDCWD),
                Value::Long(f2_addr),
                Value::Int(0),
            ]),
        )
        .await?;
        assert!(!f2.exists());
        assert!(
            unlinkat_0(
                thread,
                Parameters::new(vec![
                    Value::Int(libc::AT_FDCWD),
                    Value::Long(missing),
                    Value::Int(0),
                ]),
            )
            .await
            .is_err()
        );
        Ok(())
    }
}
