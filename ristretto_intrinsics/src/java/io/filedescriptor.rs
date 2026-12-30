use crate::sun::nio::fs::managed_files;
#[cfg(target_os = "windows")]
use ristretto_classfile::JAVA_8;
#[cfg(target_os = "windows")]
use ristretto_classfile::VersionSpecification::Equal;
use ristretto_classfile::VersionSpecification::{
    Any, GreaterThan, GreaterThanOrEqual, LessThanOrEqual,
};
use ristretto_classfile::{JAVA_11, JAVA_17};
use ristretto_classloader::{BorrowedObject, FlatObjectView, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaError::{IoException, SyncFailedException};
use ristretto_types::Parameters;
use ristretto_types::Thread;
use ristretto_types::{Result, VM};
use std::sync::Arc;
#[cfg(not(target_family = "wasm"))]
use tokio::fs::File;
#[cfg(not(target_family = "wasm"))]
use tokio::io::AsyncWriteExt;

/// Zero-allocation synchronous descriptor lookup from a `FileInputStream`, `FileOutputStream`, or
/// `RandomAccessFile` receiver via its `fd` field. Returns `None` on Windows, null `fd`, or
/// unlinked layouts so callers fall back to the async path.
#[inline]
pub(crate) fn fd_from_stream_borrowed(stream_obj: BorrowedObject<'_>) -> Option<i64> {
    #[cfg(unix)]
    {
        let fd_obj = stream_obj.field_object_fast("fd")??;
        let fd = fd_obj.field_i32_fast("fd")?;
        Some(i64::from(fd))
    }
    #[cfg(not(unix))]
    {
        let _ = stream_obj;
        None
    }
}

/// Returns the file descriptor for a given Java `java.io.FileDescriptor` object taking into account
/// the Java version. For Java 11 and later, it uses the `handle` field for windows, while for
/// earlier versions, or on non-windows platforms, it uses the `fd` field.
pub(crate) fn file_descriptor_from_java_object<V: VM>(
    #[cfg_attr(not(target_os = "windows"), expect(unused_variables))] vm: &Arc<V>,
    file_descriptor: &Value,
) -> Result<i64> {
    let file_descriptor = file_descriptor.as_object_ref()?;

    #[cfg(not(target_os = "windows"))]
    let fd = {
        let fd = file_descriptor.value("fd")?.as_i32()?;
        i64::from(fd)
    };

    #[cfg(target_os = "windows")]
    let fd = if vm.java_class_file_version() >= &JAVA_11 {
        file_descriptor.value("handle")?.as_i64()?
    } else {
        // On Windows JDK 8, `FileDescriptor` has both `fd` (int) and `handle` (long) fields
        // initialized to -1. Real files populate both. Standard streams and descriptors
        // duplicated for mapping can populate only the handle.
        let fd_value = file_descriptor.value("fd")?.as_i32()?;
        if fd_value >= 0 {
            i64::from(fd_value)
        } else {
            file_descriptor.value("handle")?.as_i64()?
        }
    };

    Ok(fd)
}

/// Mirrors the managed descriptor into the fields used by the current JDK. On Windows, Java 8
/// reads the long handle directly when it duplicates a file descriptor for a mapped buffer.
pub(crate) fn set_file_descriptor<V: VM>(
    vm: &V,
    object: &mut FlatObjectView<'_>,
    fd: i64,
) -> Result<()> {
    object.set_value("fd", Value::Int(i32::try_from(fd)?))?;
    if cfg!(target_os = "windows") || vm.java_class_file_version() >= &JAVA_11 {
        object.set_value("handle", Value::Long(fd))?;
    }
    Ok(())
}

/// Per-VM counter for generating synthetic file descriptors on WebAssembly.
#[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
struct WasmFdCounter(portable_atomic::AtomicI64);

/// Returns a raw file descriptor for the current platform. On WebAssembly, it returns a negative
/// counter as WebAssembly does not support file descriptors in the same way as traditional
/// operating systems.
#[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
pub(crate) fn raw_file_descriptor(
    _file: &str,
    resource_manager: &ristretto_types::ResourceManager,
) -> Result<i64> {
    use std::sync::atomic::Ordering;
    let counter =
        resource_manager.get_or_init(|| WasmFdCounter(portable_atomic::AtomicI64::new(-1000)))?;
    Ok(counter.0.fetch_sub(1, Ordering::Relaxed))
}

/// Unix returns the lowest unused fd on open. A closed host stream may still
/// have a configured VM reader or writer, so keep 0, 1 and 2 reserved for Java.
#[cfg(unix)]
#[expect(unsafe_code)]
pub(crate) fn reserve_stdio<F: std::os::fd::AsRawFd + std::os::fd::FromRawFd>(
    file: F,
) -> std::io::Result<F> {
    let fd = file.as_raw_fd();
    if fd > libc::STDERR_FILENO {
        return Ok(file);
    }
    // SAFETY: file owns fd. F_DUPFD_CLOEXEC returns a new descriptor >= 3
    // referring to the same open file description, or -1 on failure.
    let new_fd = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) };
    if new_fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: transfer ownership of the new descriptor exactly once.
    Ok(unsafe { F::from_raw_fd(new_fd) })
}

/// Converts a `File` into its corresponding file descriptor, which is an integer value that
/// represents the file handle in the operating system.
#[cfg(target_os = "wasi")]
#[expect(clippy::unnecessary_wraps)]
pub(crate) fn raw_file_descriptor(file: &std::fs::File) -> Result<i64> {
    use std::os::fd::AsRawFd;
    let fd = file.as_raw_fd();
    Ok(i64::from(fd))
}

/// Converts a `File` into its corresponding file descriptor, which is an integer value that
/// represents the file handle in the operating system.
#[cfg(target_os = "windows")]
pub(crate) fn raw_file_descriptor(file: &File) -> Result<i64> {
    use std::os::windows::io::AsRawHandle;
    let fd = file.as_raw_handle() as usize;
    let file_descriptor = i64::try_from(fd)?;
    Ok(file_descriptor)
}

/// Converts a `File` into its corresponding file descriptor, which is an integer value that
/// represents the file handle in the operating system.
#[cfg(not(any(target_family = "wasm", target_os = "windows", target_os = "wasi")))]
#[expect(clippy::unnecessary_wraps)]
pub(crate) fn raw_file_descriptor(file: &File) -> Result<i64> {
    use std::os::unix::io::AsRawFd;
    let fd = file.as_raw_fd();
    let file_descriptor = i64::from(fd);
    Ok(file_descriptor)
}

#[intrinsic_method("java/io/FileDescriptor.close0()V", GreaterThanOrEqual(JAVA_11))]
pub async fn close_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let receiver = parameters.pop()?;
    let file_descriptor = {
        let object = receiver.as_object_ref()?;
        if object.class().name() == "java/io/FileDescriptor" {
            receiver.clone()
        } else {
            object.value("fd")?
        }
    };
    let vm = thread.vm()?;
    let file_handles = vm.file_handles();
    let fd = file_descriptor_from_java_object(&vm, &file_descriptor)?;

    {
        let mut file_descriptor = file_descriptor.as_object_mut()?;
        set_file_descriptor(vm.as_ref(), &mut file_descriptor, -1)?;
    }

    let Some(handle) = file_handles.remove(&fd).await else {
        managed_files::stdio::check_close(&*vm, fd)?;
        return Ok(None);
    };

    #[cfg(target_family = "wasm")]
    {
        let _ = handle;
    }

    #[cfg(not(target_family = "wasm"))]
    {
        if handle.mode != ristretto_types::handles::FileModeFlags::READ_ONLY {
            let mut file_handle: File = handle.try_into()?;
            file_handle.flush().await?;
        }
    }

    Ok(None)
}

#[intrinsic_method("java/io/FileDescriptor.getAppend(I)Z", GreaterThanOrEqual(JAVA_11))]
pub async fn get_append<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let handle = parameters.pop_int()?;
    let vm = thread.vm()?;
    if let Some(file) = vm.file_handles().get(&i64::from(handle)).await {
        return Ok(Some(Value::from(file.append)));
    }
    if let Some(stream) = managed_files::stdio::StdioStream::from_fd(i64::from(handle)) {
        #[cfg(not(target_family = "wasm"))]
        let append = managed_files::stdio::append(&*vm, stream);
        #[cfg(target_family = "wasm")]
        let append = {
            let _ = stream;
            false
        };
        return Ok(Some(Value::from(append)));
    }
    // InheritedChannel constructs a FileDescriptor around a duplicated Unix socket.
    #[cfg(unix)]
    if vm.socket_handles().get(&handle).await.is_some() {
        return Ok(Some(Value::from(false)));
    }
    Err(IoException(format!("File handle not found: {handle}")).into())
}

#[intrinsic_method("java/io/FileDescriptor.getHandle(I)J", GreaterThanOrEqual(JAVA_11))]
pub fn get_handle<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let handle = parameters.pop_int()?;
    let handle = i64::from(handle);
    Ok(Some(Value::Long(handle)))
}

#[intrinsic_method("java/io/FileDescriptor.initIDs()V", Any)]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method("java/io/FileDescriptor.sync()V", LessThanOrEqual(JAVA_17))]
pub async fn sync<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    sync_0(thread, parameters).await
}

#[intrinsic_method("java/io/FileDescriptor.sync0()V", GreaterThan(JAVA_17))]
pub async fn sync_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let file_descriptor = parameters.pop()?;
    let vm = thread.vm()?;
    let fd = file_descriptor_from_java_object(&vm, &file_descriptor)?;
    // Only -1 denotes a closed descriptor. Bare WebAssembly registers
    // synthetic files under other negative keys.
    if fd == -1 {
        return Err(SyncFailedException("sync failed".to_string()).into());
    }

    let result = managed_files::sync_all(&*vm, fd).await;
    // OpenJDK's Windows handleSync ignores ERROR_ACCESS_DENIED from
    // FlushFileBuffers on read-only handles, including inherited NUL input.
    #[cfg(windows)]
    if let Err(error) = &result
        && error.raw_os_error()
            == Some(windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED.cast_signed())
        && !managed_files::StdioStream::from_fd(fd).is_some_and(|stream| stream.is_redirected(&*vm))
    {
        return Ok(None);
    }
    result.map_err(|_| SyncFailedException("sync failed".to_string()))?;

    Ok(None)
}

#[cfg(target_os = "windows")]
#[intrinsic_method("java/io/FileDescriptor.set(I)J", Equal(JAVA_8))]
pub fn set<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    // On JDK 8 Windows, `FileDescriptor.standardStream(int fd)` calls `set(fd)` and stores the
    // returned value in the `handle` field. The real OS HANDLE returned by `GetStdHandle` is not
    // useful to us because all I/O on these descriptors is intercepted by our intrinsics and
    // routed through `vm.stdin`/`stdout`/`stderr`. Returning the canonical fd (0/1/2) lets
    // `file_descriptor_from_java_object` resolve std streams correctly on JDK 8.
    let fd = parameters.pop_int()?;
    match fd {
        0..=2 => Ok(Some(Value::Long(i64::from(fd)))),
        _ => Ok(Some(Value::Long(-1))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_get_append() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let file_handles = [0, 1, 2];

        for handle in file_handles {
            let result =
                get_append(thread.clone(), Parameters::new(vec![Value::Int(handle)])).await?;
            assert_eq!(Some(Value::from(false)), result);
        }

        Ok(())
    }

    #[tokio::test]
    async fn test_init_ids() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = init_ids(thread, Parameters::default())?;
        assert_eq!(None, result);
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_set() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = set(thread.clone(), Parameters::new(vec![Value::Int(0)]))?;
        assert!(matches!(result, Some(Value::Long(_))));
        let result = set(thread.clone(), Parameters::new(vec![Value::Int(1)]))?;
        assert!(matches!(result, Some(Value::Long(_))));
        let result = set(thread.clone(), Parameters::new(vec![Value::Int(2)]))?;
        assert!(matches!(result, Some(Value::Long(_))));
        let result = set(thread, Parameters::new(vec![Value::Int(99)]))?;
        assert_eq!(Some(Value::Long(-1)), result);
        Ok(())
    }

    async fn create_stdio_fd(thread: &Arc<ristretto_vm::Thread>, fd: i32) -> Result<Value> {
        let vm = thread.vm()?;
        let class = thread.class("java/io/FileDescriptor").await?;
        let mut object = ristretto_classloader::Object::new(class)?;
        object.set_value("fd", Value::Int(fd))?;
        if cfg!(target_os = "windows") || vm.java_class_file_version() >= &JAVA_11 {
            object.set_value("handle", Value::Long(i64::from(fd)))?;
        }
        Ok(Value::new_object(
            vm.garbage_collector(),
            ristretto_classloader::Reference::Object(object),
        ))
    }

    #[tokio::test]
    async fn test_sync_0_stdio_redirected() -> Result<()> {
        let (_vm, thread, _stdio) = crate::test::version_thread_with_stdio(
            ristretto_classloader::JAVA_25_VERSION,
            Vec::new(),
        )
        .await?;
        for fd in [0, 1, 2] {
            let descriptor = create_stdio_fd(&thread, fd).await?;
            let result = sync_0(thread.clone(), Parameters::new(vec![descriptor])).await?;
            assert_eq!(None, result);
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_sync_java17_stdio_redirected() -> Result<()> {
        let (_vm, thread, _stdio) = crate::test::version_thread_with_stdio(
            ristretto_classloader::JAVA_17_VERSION,
            Vec::new(),
        )
        .await?;
        for fd in [0, 1, 2] {
            let descriptor = create_stdio_fd(&thread, fd).await?;
            let result = sync(thread.clone(), Parameters::new(vec![descriptor])).await?;
            assert_eq!(None, result);
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_sync_synthetic_fd_until_closed() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
        let fd = managed_files::open(vm.file_handles(), vm.resource_manager(), "synthetic", 0, 0)
            .await?;
        // Exercise the same descriptor lookup on hosts that can run the VM tests.
        #[cfg(any(not(target_family = "wasm"), target_os = "wasi"))]
        let fd = {
            ristretto_test_util::init_wasi_tempdir();
            let file = tempfile::tempfile()?;
            #[cfg(not(target_family = "wasm"))]
            let file = File::from_std(file);
            vm.file_handles()
                .insert(-1000, (file, false).into())
                .await?;
            -1000
        };
        assert!(fd <= -1000);
        let descriptor = create_stdio_fd(&thread, i32::try_from(fd)?).await?;
        let params = || Parameters::new(vec![descriptor.clone()]);
        assert_eq!(sync_0(thread.clone(), params()).await?, None);
        assert!(managed_files::close(vm.file_handles(), fd).await);
        assert!(matches!(
            sync_0(thread, params()).await,
            Err(ristretto_types::Error::JavaError(SyncFailedException(_)))
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_sync_0_invalid_fd_throws_sync_failed_exception() -> Result<()> {
        let (_vm, thread, _stdio) = crate::test::version_thread_with_stdio(
            ristretto_classloader::JAVA_25_VERSION,
            Vec::new(),
        )
        .await?;
        let descriptor = create_stdio_fd(&thread, -1).await?;
        let error = sync_0(thread, Parameters::new(vec![descriptor]))
            .await
            .expect_err("invalid fd sync should fail");
        assert!(
            matches!(
                &error,
                ristretto_types::Error::JavaError(java_error)
                    if java_error.class_name() == "java.io.SyncFailedException"
            ),
            "expected SyncFailedException, got {error:?}"
        );
        Ok(())
    }
}
