#[cfg(target_os = "windows")]
use super::clone_file;
use super::stdio::{self, StdioStream};
use ristretto_types::VM;

pub(crate) async fn lock<V: VM + ?Sized>(
    vm: &V,
    fd: i64,
    shared: bool,
    blocking: bool,
) -> std::io::Result<i32> {
    #[cfg(not(target_family = "wasm"))]
    {
        let Some(file_handle) = vm.file_handles().get(&fd).await else {
            if let Some(stream) = StdioStream::from_fd(fd) {
                if stream.is_redirected(vm) {
                    return Err(stdio::lock_unsupported());
                }
                let cloned = stdio::clone_file_handle(vm, stream)?;
                let std_file = cloned.file.into_std().await;
                return lock_std_file(std_file, shared, blocking).await;
            }
            return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"));
        };
        let std_file = file_handle.file.try_clone().await?.into_std().await;
        drop(file_handle);
        lock_std_file(std_file, shared, blocking).await
    }

    #[cfg(target_family = "wasm")]
    {
        let _ = (shared, blocking);
        if vm.file_handles().get(&fd).await.is_none() && StdioStream::from_fd(fd).is_some() {
            return Err(stdio::lock_unsupported());
        }
        Ok(0)
    }
}

#[cfg(not(target_family = "wasm"))]
async fn lock_std_file(
    std_file: std::fs::File,
    shared: bool,
    blocking: bool,
) -> std::io::Result<i32> {
    tokio::task::spawn_blocking(move || {
        if shared {
            if blocking {
                std_file.lock_shared().map(|()| 0i32)
            } else {
                match std_file.try_lock_shared() {
                    Ok(()) => Ok(0),
                    Err(_) => Ok(-1),
                }
            }
        } else if blocking {
            std_file.lock().map(|()| 0i32)
        } else {
            match std_file.try_lock() {
                Ok(()) => Ok(0),
                Err(_) => Ok(-1),
            }
        }
    })
    .await
    .map_err(std::io::Error::other)?
}

pub(crate) async fn unlock<V: VM + ?Sized>(vm: &V, fd: i64) -> std::io::Result<()> {
    #[cfg(not(target_family = "wasm"))]
    {
        let Some(file_handle) = vm.file_handles().get(&fd).await else {
            if let Some(stream) = StdioStream::from_fd(fd) {
                if stream.is_redirected(vm) {
                    return Err(stdio::lock_unsupported());
                }
                let cloned = stdio::clone_file_handle(vm, stream)?;
                let std_file = cloned.file.into_std().await;
                return tokio::task::spawn_blocking(move || std_file.unlock())
                    .await
                    .map_err(std::io::Error::other)?;
            }
            return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"));
        };
        let std_file = file_handle.file.try_clone().await?.into_std().await;
        drop(file_handle);
        tokio::task::spawn_blocking(move || std_file.unlock())
            .await
            .map_err(std::io::Error::other)?
    }

    #[cfg(target_family = "wasm")]
    {
        if vm.file_handles().get(&fd).await.is_none() && StdioStream::from_fd(fd).is_some() {
            return Err(stdio::lock_unsupported());
        }
        Ok(())
    }
}

/// Acquires a POSIX byte-range lock with `fcntl`.
#[cfg(target_family = "unix")]
#[expect(unsafe_code)]
pub(crate) async fn lock_range<V: VM + ?Sized>(
    vm: &V,
    fd: i64,
    position: u64,
    size: u64,
    shared: bool,
    blocking: bool,
) -> std::io::Result<i32> {
    use std::os::fd::AsRawFd;

    let file_handle = vm.file_handles().get(&fd).await;
    let raw_fd = if let Some(handle) = file_handle.as_ref() {
        handle.file.as_raw_fd()
    } else if let Some(stream) = StdioStream::from_fd(fd) {
        if stream.is_redirected(vm) {
            return Err(stdio::lock_unsupported());
        }
        stream.raw_fd()
    } else {
        return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"));
    };

    let start = libc::off_t::try_from(position)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "position too large"))?;
    let length = if size == i64::MAX.cast_unsigned() {
        0
    } else {
        libc::off_t::try_from(size)
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "size too large"))?
    };
    let lock_type = libc::c_short::try_from(if shared { libc::F_RDLCK } else { libc::F_WRLCK })
        .map_err(|_| std::io::Error::other("invalid platform lock type"))?;
    let seek_set = libc::c_short::try_from(libc::SEEK_SET)
        .map_err(|_| std::io::Error::other("invalid platform seek origin"))?;

    tokio::task::spawn_blocking(move || {
        let _guard = file_handle;
        #[expect(unsafe_code)]
        // SAFETY: flock is a plain C data structure and all semantically relevant fields are
        // assigned immediately below. Zero is valid for any platform-specific padding fields.
        let mut lock: libc::flock = unsafe { std::mem::zeroed() };
        lock.l_type = lock_type;
        lock.l_whence = seek_set;
        lock.l_start = start;
        lock.l_len = length;
        lock.l_pid = 0;
        let command = if blocking {
            libc::F_SETLKW
        } else {
            libc::F_SETLK
        };
        // SAFETY: `lock` is a properly initialized `libc::flock` passed by valid mutable pointer;
        // an invalid or closed `raw_fd` returns `-1` with `EBADF`.
        let result = unsafe { libc::fcntl(raw_fd, command, &raw mut lock) };
        if result == 0 {
            return Ok(0);
        }
        let error = std::io::Error::last_os_error();
        let errno = error.raw_os_error();
        if !blocking && (errno == Some(libc::EACCES) || errno == Some(libc::EAGAIN)) {
            Ok(-1)
        } else if error.kind() == std::io::ErrorKind::Interrupted {
            Ok(2)
        } else {
            Err(error)
        }
    })
    .await
    .map_err(std::io::Error::other)?
}

#[cfg(target_os = "windows")]
pub(crate) async fn lock_range<V: VM + ?Sized>(
    vm: &V,
    fd: i64,
    position: u64,
    size: u64,
    shared: bool,
    blocking: bool,
) -> std::io::Result<i32> {
    if vm.file_handles().get(&fd).await.is_some() {
        let file = clone_file(vm, fd).await?;
        return lock_range_file(&file, position, size, shared, blocking).await;
    }
    if let Some(stream) = StdioStream::from_fd(fd) {
        if stream.is_redirected(vm) {
            return Err(stdio::lock_unsupported());
        }
        return lock_range_windows_stdio(stream, position, size, shared, blocking).await;
    }
    Err(std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"))
}

#[cfg(target_os = "windows")]
#[expect(clippy::cast_possible_truncation, unsafe_code)]
async fn lock_range_windows_stdio(
    stream: StdioStream,
    position: u64,
    size: u64,
    shared: bool,
    blocking: bool,
) -> std::io::Result<i32> {
    use windows_sys::Win32::Foundation::ERROR_LOCK_VIOLATION;
    use windows_sys::Win32::Storage::FileSystem::{
        LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx,
    };
    use windows_sys::Win32::System::IO::{OVERLAPPED, OVERLAPPED_0, OVERLAPPED_0_0};

    tokio::task::spawn_blocking(move || {
        let handle = stream.host_handle()?;
        let mut flags = if shared { 0 } else { LOCKFILE_EXCLUSIVE_LOCK };
        if !blocking {
            flags |= LOCKFILE_FAIL_IMMEDIATELY;
        }
        let mut overlapped = OVERLAPPED {
            Internal: 0,
            InternalHigh: 0,
            Anonymous: OVERLAPPED_0 {
                Anonymous: OVERLAPPED_0_0 {
                    Offset: position as u32,
                    OffsetHigh: (position >> 32) as u32,
                },
            },
            hEvent: std::ptr::null_mut(),
        };
        // SAFETY: `handle` is a validated host standard handle and `overlapped` is initialized.
        let result = unsafe {
            LockFileEx(
                handle,
                flags,
                0,
                size as u32,
                (size >> 32) as u32,
                &raw mut overlapped,
            )
        };
        if result != 0 {
            return Ok(0);
        }
        let error = std::io::Error::last_os_error();
        if !blocking && error.raw_os_error() == Some(ERROR_LOCK_VIOLATION.cast_signed()) {
            Ok(-1)
        } else {
            Err(error)
        }
    })
    .await
    .map_err(std::io::Error::other)?
}

#[cfg(target_os = "windows")]
#[expect(clippy::cast_possible_truncation, unsafe_code)]
pub(crate) async fn lock_range_file(
    file: &tokio::fs::File,
    position: u64,
    size: u64,
    shared: bool,
    blocking: bool,
) -> std::io::Result<i32> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::ERROR_LOCK_VIOLATION;
    use windows_sys::Win32::Storage::FileSystem::{
        LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx,
    };
    use windows_sys::Win32::System::IO::{OVERLAPPED, OVERLAPPED_0, OVERLAPPED_0_0};

    let std_file = file.try_clone().await?.into_std().await;
    tokio::task::spawn_blocking(move || {
        let mut flags = if shared { 0 } else { LOCKFILE_EXCLUSIVE_LOCK };
        if !blocking {
            flags |= LOCKFILE_FAIL_IMMEDIATELY;
        }
        let mut overlapped = OVERLAPPED {
            Internal: 0,
            InternalHigh: 0,
            Anonymous: OVERLAPPED_0 {
                Anonymous: OVERLAPPED_0_0 {
                    Offset: position as u32,
                    OffsetHigh: (position >> 32) as u32,
                },
            },
            hEvent: std::ptr::null_mut(),
        };
        // SAFETY: `std_file` is a valid open file handle and `overlapped` is an initialized
        // `OVERLAPPED` structure.
        let result = unsafe {
            LockFileEx(
                std_file.as_raw_handle(),
                flags,
                0,
                size as u32,
                (size >> 32) as u32,
                &raw mut overlapped,
            )
        };
        if result != 0 {
            return Ok(0);
        }
        let error = std::io::Error::last_os_error();
        if !blocking && error.raw_os_error() == Some(ERROR_LOCK_VIOLATION.cast_signed()) {
            Ok(-1)
        } else {
            Err(error)
        }
    })
    .await
    .map_err(std::io::Error::other)?
}

/// Releases an exact POSIX byte range previously locked with [`lock_range`].
#[cfg(target_family = "unix")]
#[expect(unsafe_code)]
pub(crate) async fn unlock_range<V: VM + ?Sized>(
    vm: &V,
    fd: i64,
    position: u64,
    size: u64,
) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;

    let file_handle = vm.file_handles().get(&fd).await;
    let raw_fd = if let Some(handle) = file_handle.as_ref() {
        handle.file.as_raw_fd()
    } else if let Some(stream) = StdioStream::from_fd(fd) {
        if stream.is_redirected(vm) {
            return Err(stdio::lock_unsupported());
        }
        stream.raw_fd()
    } else {
        return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"));
    };

    let start = libc::off_t::try_from(position)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "position too large"))?;
    let length = if size == i64::MAX.cast_unsigned() {
        0
    } else {
        libc::off_t::try_from(size)
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "size too large"))?
    };
    let unlock_type = libc::c_short::try_from(libc::F_UNLCK)
        .map_err(|_| std::io::Error::other("invalid platform unlock type"))?;
    let seek_set = libc::c_short::try_from(libc::SEEK_SET)
        .map_err(|_| std::io::Error::other("invalid platform seek origin"))?;

    tokio::task::spawn_blocking(move || {
        let _guard = file_handle;
        #[expect(unsafe_code)]
        // SAFETY: flock is a plain C data structure and all semantically relevant fields are
        // assigned immediately below. Zero is valid for any platform-specific padding fields.
        let mut lock: libc::flock = unsafe { std::mem::zeroed() };
        lock.l_type = unlock_type;
        lock.l_whence = seek_set;
        lock.l_start = start;
        lock.l_len = length;
        lock.l_pid = 0;
        // SAFETY: `lock` is a properly initialized `libc::flock` passed by valid mutable pointer;
        // an invalid or closed `raw_fd` returns `-1` with `EBADF`.
        let result = unsafe { libc::fcntl(raw_fd, libc::F_SETLK, &raw mut lock) };
        if result == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    })
    .await
    .map_err(std::io::Error::other)?
}

#[cfg(target_os = "windows")]
pub(crate) async fn unlock_range<V: VM + ?Sized>(
    vm: &V,
    fd: i64,
    position: u64,
    size: u64,
) -> std::io::Result<()> {
    if vm.file_handles().get(&fd).await.is_some() {
        let file = clone_file(vm, fd).await?;
        return unlock_range_file(&file, position, size).await;
    }
    if let Some(stream) = StdioStream::from_fd(fd) {
        if stream.is_redirected(vm) {
            return Err(stdio::lock_unsupported());
        }
        return unlock_range_windows_stdio(stream, position, size).await;
    }
    Err(std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"))
}

#[cfg(target_os = "windows")]
#[expect(clippy::cast_possible_truncation, unsafe_code)]
async fn unlock_range_windows_stdio(
    stream: StdioStream,
    position: u64,
    size: u64,
) -> std::io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::UnlockFileEx;
    use windows_sys::Win32::System::IO::{OVERLAPPED, OVERLAPPED_0, OVERLAPPED_0_0};

    tokio::task::spawn_blocking(move || {
        let handle = stream.host_handle()?;
        let mut overlapped = OVERLAPPED {
            Internal: 0,
            InternalHigh: 0,
            Anonymous: OVERLAPPED_0 {
                Anonymous: OVERLAPPED_0_0 {
                    Offset: position as u32,
                    OffsetHigh: (position >> 32) as u32,
                },
            },
            hEvent: std::ptr::null_mut(),
        };
        // SAFETY: `handle` is a validated host standard handle and `overlapped` is initialized.
        let result = unsafe {
            UnlockFileEx(
                handle,
                0,
                size as u32,
                (size >> 32) as u32,
                &raw mut overlapped,
            )
        };
        if result == 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(())
        }
    })
    .await
    .map_err(std::io::Error::other)?
}

#[cfg(target_os = "windows")]
#[expect(clippy::cast_possible_truncation, unsafe_code)]
pub(crate) async fn unlock_range_file(
    file: &tokio::fs::File,
    position: u64,
    size: u64,
) -> std::io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::UnlockFileEx;
    use windows_sys::Win32::System::IO::{OVERLAPPED, OVERLAPPED_0, OVERLAPPED_0_0};

    let std_file = file.try_clone().await?.into_std().await;
    tokio::task::spawn_blocking(move || {
        let mut overlapped = OVERLAPPED {
            Internal: 0,
            InternalHigh: 0,
            Anonymous: OVERLAPPED_0 {
                Anonymous: OVERLAPPED_0_0 {
                    Offset: position as u32,
                    OffsetHigh: (position >> 32) as u32,
                },
            },
            hEvent: std::ptr::null_mut(),
        };
        // SAFETY: `std_file` is a valid open file handle and `overlapped` is an initialized
        // `OVERLAPPED` structure.
        let result = unsafe {
            UnlockFileEx(
                std_file.as_raw_handle(),
                0,
                size as u32,
                (size >> 32) as u32,
                &raw mut overlapped,
            )
        };
        if result == 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(())
        }
    })
    .await
    .map_err(std::io::Error::other)?
}
