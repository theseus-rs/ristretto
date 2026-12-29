use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
#[cfg(not(target_os = "linux"))]
use ristretto_types::JavaError;
use ristretto_types::Thread;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use ristretto_types::VM;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use ristretto_types::handles::{FileHandle, FileModeFlags};
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[cfg(target_os = "linux")]
use super::common::throw_unix_exception;
#[cfg(target_os = "linux")]
use std::os::fd::FromRawFd;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::os::fd::OwnedFd;

/// Read native errno from the last OS error.
#[cfg(target_os = "linux")]
fn last_errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(5)
}

/// Register a raw Unix file descriptor in the VM `file_handles` map so it can be
/// read from / written to via `UnixNativeDispatcher.read`/`write`.
#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn register_raw_fd<T: Thread + 'static>(thread: &Arc<T>, file: OwnedFd) -> Result<i32> {
    use std::os::fd::AsRawFd;
    let std_file = std::fs::File::from(crate::java::io::filedescriptor::reserve_stdio(file)?);
    let raw_fd = std_file.as_raw_fd();
    let tokio_file = tokio::fs::File::from_std(std_file);
    let handle = FileHandle {
        file: tokio_file,
        append: false,
        mode: FileModeFlags::READ_WRITE,
    };
    let vm = thread.vm()?;
    let file_handles = vm.file_handles();
    file_handles
        .insert(i64::from(raw_fd), handle)
        .await
        .map_err(|error| {
            ristretto_types::Error::InternalError(format!(
                "Failed to register file descriptor {raw_fd}: {error}"
            ))
        })?;
    Ok(raw_fd)
}

#[intrinsic_method("sun/nio/fs/LinuxWatchService.configureBlocking(IZ)V", Any)]
pub async fn configure_blocking<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let blocking = parameters.pop_bool()?;
    let fd = parameters.pop_int()?;

    #[cfg(target_os = "linux")]
    {
        #[expect(unsafe_code)]
        // SAFETY: `fcntl(F_GETFL)` takes no pointers and returns `-1` with `EBADF` for invalid fds.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags < 0 {
            return Err(throw_unix_exception(&thread, last_errno()).await);
        }
        let new_flags = if blocking {
            flags & !libc::O_NONBLOCK
        } else {
            flags | libc::O_NONBLOCK
        };
        #[expect(unsafe_code)]
        // SAFETY: `fcntl(F_SETFL)` takes only scalar arguments and returns `-1` for invalid fds.
        let result = unsafe { libc::fcntl(fd, libc::F_SETFL, new_flags) };
        if result < 0 {
            return Err(throw_unix_exception(&thread, last_errno()).await);
        }
        Ok(None)
    }

    #[cfg(not(target_os = "linux"))]
    {
        let _ = (thread, fd, blocking);
        Err(JavaError::UnsatisfiedLinkError(
            "sun/nio/fs/LinuxWatchService.configureBlocking(IZ)V".to_string(),
        )
        .into())
    }
}

#[intrinsic_method("sun/nio/fs/LinuxWatchService.eventOffsets()[I", Any)]
pub async fn event_offsets<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    // struct inotify_event { __s32 wd; __u32 mask; __u32 cookie; __u32 len; char name[]; };
    // offsets: wd=0, mask=4, cookie=8, len=12, name=16
    let array: Box<[i32]> = vec![0i32, 4, 8, 12, 16].into_boxed_slice();
    Ok(Some(
        Value::try_new_object_async(
            thread.vm()?.garbage_collector(),
            Reference::IntArray(array.into()),
        )
        .await?,
    ))
}

#[intrinsic_method("sun/nio/fs/LinuxWatchService.eventSize()I", Any)]
pub fn event_size<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    // sizeof(struct inotify_event) without flexible array member = 16 bytes
    Ok(Some(Value::Int(16)))
}

#[intrinsic_method("sun/nio/fs/LinuxWatchService.inotifyAddWatch(IJI)I", Any)]
pub async fn inotify_add_watch<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let mask = parameters.pop_int()?;
    let path_address = parameters.pop_long()?;
    let fd = parameters.pop_int()?;

    #[cfg(target_os = "linux")]
    {
        let vm = thread.vm()?;
        let path_bytes = vm
            .native_memory()
            .try_read_cstring(path_address)
            .ok_or_else(|| {
                ristretto_types::Error::InternalError(
                    "inotifyAddWatch: invalid path address".to_string(),
                )
            })?;
        let c_path = std::ffi::CString::new(path_bytes).map_err(|error| {
            ristretto_types::Error::InternalError(format!("Invalid path: {error}"))
        })?;
        #[expect(clippy::cast_sign_loss, unsafe_code)]
        // SAFETY: `c_path` is a valid NUL-terminated CString; invalid fds fail with errno.
        let wd = unsafe { libc::inotify_add_watch(fd, c_path.as_ptr(), mask as u32) };
        if wd < 0 {
            return Err(throw_unix_exception(&thread, last_errno()).await);
        }
        Ok(Some(Value::Int(wd)))
    }

    #[cfg(not(target_os = "linux"))]
    {
        let _ = (thread, fd, path_address, mask);
        Err(JavaError::UnsatisfiedLinkError(
            "sun/nio/fs/LinuxWatchService.inotifyAddWatch(IJI)I".to_string(),
        )
        .into())
    }
}

#[intrinsic_method("sun/nio/fs/LinuxWatchService.inotifyInit()I", Any)]
pub async fn inotify_init<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    #[cfg(target_os = "linux")]
    {
        #[expect(unsafe_code)]
        // SAFETY: `inotify_init1` takes only flag bits and has no pointer arguments.
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if fd < 0 {
            return Err(throw_unix_exception(&thread, last_errno()).await);
        }
        #[expect(unsafe_code)]
        // SAFETY: inotify_init returned a new owned descriptor.
        let owned = unsafe { OwnedFd::from_raw_fd(fd) };
        let fd = register_raw_fd(&thread, owned).await?;
        Ok(Some(Value::Int(fd)))
    }

    #[cfg(not(target_os = "linux"))]
    {
        let _ = thread;
        Err(JavaError::UnsatisfiedLinkError(
            "sun/nio/fs/LinuxWatchService.inotifyInit()I".to_string(),
        )
        .into())
    }
}

#[intrinsic_method("sun/nio/fs/LinuxWatchService.inotifyRmWatch(II)V", Any)]
pub async fn inotify_rm_watch<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let wd = parameters.pop_int()?;
    let fd = parameters.pop_int()?;

    #[cfg(target_os = "linux")]
    {
        #[expect(unsafe_code)]
        // SAFETY: `inotify_rm_watch` takes only scalar arguments and reports errors via errno.
        let result = unsafe { libc::inotify_rm_watch(fd, wd) };
        if result < 0 {
            return Err(throw_unix_exception(&thread, last_errno()).await);
        }
        Ok(None)
    }

    #[cfg(not(target_os = "linux"))]
    {
        let _ = (thread, fd, wd);
        Err(JavaError::UnsatisfiedLinkError(
            "sun/nio/fs/LinuxWatchService.inotifyRmWatch(II)V".to_string(),
        )
        .into())
    }
}

#[intrinsic_method("sun/nio/fs/LinuxWatchService.poll(II)I", Any)]
pub async fn poll<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let fd2 = parameters.pop_int()?;
    let fd1 = parameters.pop_int()?;

    #[cfg(target_os = "linux")]
    {
        let result = tokio::task::spawn_blocking(move || {
            let mut fds = [
                libc::pollfd {
                    fd: fd1,
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: fd2,
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            loop {
                #[expect(unsafe_code)]
                // SAFETY: `fds` is a valid mutable 2-element `libc::pollfd` array matching count 2.
                let n = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
                if n < 0 {
                    let err = last_errno();
                    if err == libc::EINTR {
                        continue;
                    }
                    return Err(err);
                }
                return Ok(n);
            }
        })
        .await
        .map_err(|error| {
            ristretto_types::Error::InternalError(format!("poll task failed: {error}"))
        })?;

        match result {
            Ok(n) => Ok(Some(Value::Int(n))),
            Err(errno) => Err(throw_unix_exception(&thread, errno).await),
        }
    }

    #[cfg(not(target_os = "linux"))]
    {
        let _ = (thread, fd1, fd2);
        Err(
            JavaError::UnsatisfiedLinkError("sun/nio/fs/LinuxWatchService.poll(II)I".to_string())
                .into(),
        )
    }
}

#[intrinsic_method("sun/nio/fs/LinuxWatchService.socketpair([I)V", Any)]
pub async fn socketpair<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let sv_ref = parameters.pop_reference()?;

    #[cfg(target_os = "linux")]
    {
        let array = sv_ref.ok_or_else(|| {
            ristretto_types::Error::InternalError("socketpair: null int[]".to_string())
        })?;
        let array_value = Value::from(array);
        {
            let int_vec = array_value.as_int_vec_ref()?;
            if int_vec.len() < 2 {
                return Err(ristretto_types::Error::InternalError(
                    "socketpair: int[] too small".to_string(),
                ));
            }
        }

        let mut sv: [i32; 2] = [0; 2];
        #[expect(unsafe_code)]
        // SAFETY: `sv` is a valid mutable 2-element `i32` array as required by `socketpair`.
        let result = unsafe {
            libc::socketpair(
                libc::AF_UNIX,
                libc::SOCK_STREAM | libc::SOCK_CLOEXEC,
                0,
                sv.as_mut_ptr(),
            )
        };
        if result < 0 {
            return Err(throw_unix_exception(&thread, last_errno()).await);
        }
        #[expect(unsafe_code)]
        // SAFETY: both ends of the new socketpair are owned, including on early return.
        let [first, second] = sv.map(|fd| unsafe { OwnedFd::from_raw_fd(fd) });
        let first_fd = register_raw_fd(&thread, first).await?;
        let second_fd = match register_raw_fd(&thread, second).await {
            Ok(fd) => fd,
            Err(error) => {
                let vm = thread.vm()?;
                super::managed_files::close(vm.file_handles(), i64::from(first_fd)).await;
                return Err(error);
            }
        };
        // Write the two fds into the int[] argument.
        let assigned = {
            let mut int_vec = array_value.as_int_vec_mut()?;
            if let Some([first_value, second_value]) = int_vec.get_mut(..2) {
                *first_value = first_fd;
                *second_value = second_fd;
                true
            } else {
                false
            }
        };
        if !assigned {
            let vm = thread.vm()?;
            super::managed_files::close(vm.file_handles(), i64::from(first_fd)).await;
            super::managed_files::close(vm.file_handles(), i64::from(second_fd)).await;
            return Err(ristretto_types::Error::InternalError(
                "socketpair: int[] became too small".to_string(),
            ));
        }
        Ok(None)
    }

    #[cfg(not(target_os = "linux"))]
    {
        let _ = (thread, sv_ref);
        Err(JavaError::UnsatisfiedLinkError(
            "sun/nio/fs/LinuxWatchService.socketpair([I)V".to_string(),
        )
        .into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_event_offsets() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = event_offsets(thread, Parameters::default()).await.unwrap();
        assert!(result.is_some());
    }

    #[tokio::test]
    async fn test_event_size() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = event_size(thread, Parameters::default()).unwrap();
        assert_eq!(Some(Value::Int(16)), result);
    }

    #[cfg(not(target_os = "linux"))]
    #[tokio::test]
    async fn test_inotify_init_unsupported() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = inotify_init(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_linux_watch_service_inotify_socketpair_and_poll() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let inotify_fd = inotify_init(thread.clone(), Parameters::default())
            .await?
            .expect("inotify fd")
            .as_i32()?;
        assert!(inotify_fd >= 3);

        // configureBlocking true/false + invalid fd error
        configure_blocking(
            thread.clone(),
            Parameters::new(vec![Value::Int(inotify_fd), Value::from(true)]),
        )
        .await?;
        configure_blocking(
            thread.clone(),
            Parameters::new(vec![Value::Int(inotify_fd), Value::from(false)]),
        )
        .await?;
        assert!(
            configure_blocking(
                thread.clone(),
                Parameters::new(vec![Value::Int(-1), Value::from(false)]),
            )
            .await
            .is_err()
        );

        // Add watch on tempdir, trigger event, then poll & remove watch
        let dir = tempfile::tempdir()?;
        let mut path_bytes = dir.path().to_string_lossy().as_bytes().to_vec();
        path_bytes.push(0);
        let path_addr = vm
            .native_memory()
            .allocate(path_bytes.len())
            .expect("alloc path");
        vm.native_memory().write_bytes(path_addr, &path_bytes);

        let wd = inotify_add_watch(
            thread.clone(),
            Parameters::new(vec![
                Value::Int(inotify_fd),
                Value::Long(path_addr),
                Value::Int(i32::try_from(libc::IN_CREATE | libc::IN_MODIFY).unwrap_or(0x102)),
            ]),
        )
        .await?
        .expect("wd")
        .as_i32()?;
        assert!(wd >= 0);

        // Invalid path address & invalid fd errors for add/rm watch
        assert!(
            inotify_add_watch(
                thread.clone(),
                Parameters::new(vec![Value::Int(inotify_fd), Value::Long(0), Value::Int(1)]),
            )
            .await
            .is_err()
        );
        assert!(
            inotify_add_watch(
                thread.clone(),
                Parameters::new(vec![Value::Int(-1), Value::Long(path_addr), Value::Int(1),]),
            )
            .await
            .is_err()
        );

        // socketpair error paths (null, int[1]) and success path (int[2])
        assert!(
            socketpair(thread.clone(), Parameters::new(vec![Value::Object(None)]))
                .await
                .is_err()
        );
        let small =
            Value::try_new_object_async(vm.garbage_collector(), Reference::IntArray(vec![0i32; 1]))
                .await?;
        assert!(
            socketpair(thread.clone(), Parameters::new(vec![small]))
                .await
                .is_err()
        );

        let sv =
            Value::try_new_object_async(vm.garbage_collector(), Reference::IntArray(vec![0i32; 2]))
                .await?;
        socketpair(thread.clone(), Parameters::new(vec![sv.clone()])).await?;
        let (sv0, sv1) = {
            let ints = sv.as_int_vec_ref()?;
            (*ints.first().expect("sv0"), *ints.get(1).expect("sv1"))
        };
        assert!(sv0 >= 3 && sv1 >= 3);

        // Create a file in the watched directory so inotify_fd becomes immediately readable
        std::fs::write(dir.path().join("trigger.txt"), b"x")?;
        let ready = poll(
            thread.clone(),
            Parameters::new(vec![Value::Int(inotify_fd), Value::Int(sv0)]),
        )
        .await?
        .expect("poll")
        .as_i32()?;
        assert!(ready >= 1);

        // Remove watch + invalid wd error
        inotify_rm_watch(
            thread.clone(),
            Parameters::new(vec![Value::Int(inotify_fd), Value::Int(wd)]),
        )
        .await?;
        assert!(
            inotify_rm_watch(
                thread,
                Parameters::new(vec![Value::Int(inotify_fd), Value::Int(-999)]),
            )
            .await
            .is_err()
        );

        vm.native_memory().free(path_addr);
        super::super::managed_files::close(vm.file_handles(), i64::from(inotify_fd)).await;
        super::super::managed_files::close(vm.file_handles(), i64::from(sv0)).await;
        super::super::managed_files::close(vm.file_handles(), i64::from(sv1)).await;
        Ok(())
    }
}
