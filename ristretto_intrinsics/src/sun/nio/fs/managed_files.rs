mod io;
mod locking;
pub(crate) mod stdio;
#[cfg(test)]
mod tests;

#[cfg(any(test, not(target_os = "windows")))]
pub(crate) use io::metadata;
#[cfg(any(target_os = "linux", all(test, unix)))]
pub(crate) use io::transfer_regular;
#[cfg(not(target_os = "windows"))]
pub(crate) use io::try_seek_offset_sync;
pub(crate) use io::{
    available, is_other, is_regular_file, read, read_at, readv, seek, set_len, size, skip,
    sync_all, sync_data, sync_data_handle, try_available_sync, try_read_sync, try_seek_sync,
    try_write_all_random_access_sync, try_write_all_sync, write, write_all, write_at,
    write_at_handle, write_entry, writev,
};
#[cfg(target_os = "windows")]
pub(crate) use io::{read_at_file, write_at_file};
#[cfg(all(not(target_family = "wasm"), not(target_os = "windows")))]
pub(crate) use io::{
    try_pread_raw_ptr_sync, try_pwrite_raw_ptr_sync, try_read_raw_ptr_sync, try_write_raw_ptr_sync,
};
#[cfg(target_os = "windows")]
pub(crate) use locking::lock_range_file;
#[cfg(any(
    all(test, target_family = "unix"),
    not(any(target_family = "unix", target_os = "windows"))
))]
pub(crate) use locking::{lock, unlock};
#[cfg(any(target_family = "unix", target_os = "windows"))]
pub(crate) use locking::{lock_range, unlock_range};
pub(crate) use stdio::StdioStream;

use crate::java::io::filedescriptor::raw_file_descriptor;
#[cfg(unix)]
use crate::java::io::filedescriptor::reserve_stdio;
use ristretto_types::handles::{FileHandle, FileHandleManager, FileModeFlags};
use ristretto_types::{ResourceManager, VM};
#[cfg(not(target_family = "wasm"))]
use tokio::io::AsyncWriteExt;

pub(crate) async fn open(
    file_handles: &FileHandleManager,
    resource_manager: &ResourceManager,
    path: &str,
    flags: i32,
    mode: i32,
) -> std::io::Result<i64> {
    open_path(
        file_handles,
        resource_manager,
        std::path::Path::new(path),
        flags,
        mode,
    )
    .await
}

pub(crate) async fn open_path(
    file_handles: &FileHandleManager,
    resource_manager: &ResourceManager,
    path: &std::path::Path,
    flags: i32,
    mode: i32,
) -> std::io::Result<i64> {
    open_inner(file_handles, resource_manager, path, flags, mode, None).await
}

/// Opens a file using the sharing mode and flags supplied to Win32 `CreateFile`.
pub(crate) async fn open_with_windows_options(
    file_handles: &FileHandleManager,
    resource_manager: &ResourceManager,
    path: &str,
    flags: i32,
    mode: i32,
    share_mode: i32,
    flags_and_attributes: i32,
) -> std::io::Result<i64> {
    open_inner(
        file_handles,
        resource_manager,
        std::path::Path::new(path),
        flags,
        mode,
        Some((share_mode, flags_and_attributes)),
    )
    .await
}

async fn open_inner(
    file_handles: &FileHandleManager,
    resource_manager: &ResourceManager,
    path: &std::path::Path,
    flags: i32,
    mode: i32,
    windows_options: Option<(i32, i32)>,
) -> std::io::Result<i64> {
    // O_RDONLY=0, O_WRONLY=1, O_RDWR=2
    let access_mode = flags & 0x3;
    #[cfg(target_family = "unix")]
    let (create, exclusive, truncate, append) = (
        flags & libc::O_CREAT != 0,
        flags & libc::O_EXCL != 0,
        flags & libc::O_TRUNC != 0,
        flags & libc::O_APPEND != 0,
    );
    #[cfg(not(target_family = "unix"))]
    let (create, exclusive, truncate, append) = (
        flags & 0x40 != 0,  // O_CREAT
        flags & 0x80 != 0,  // O_EXCL
        flags & 0x200 != 0, // O_TRUNC
        flags & 0x400 != 0, // O_APPEND
    );

    #[cfg(not(target_family = "wasm"))]
    let mut open_options = tokio::fs::OpenOptions::new();
    #[cfg(target_family = "wasm")]
    let mut open_options = std::fs::OpenOptions::new();

    match access_mode {
        0 => {
            open_options.read(true);
        }
        1 => {
            open_options.write(true);
        }
        _ => {
            open_options.read(true).write(true);
        }
    }
    if create && exclusive {
        open_options.create_new(true);
        #[cfg(target_family = "unix")]
        {
            open_options.mode(mode.cast_unsigned());
        }
    } else if create {
        open_options.create(true);
        #[cfg(target_family = "unix")]
        {
            open_options.mode(mode.cast_unsigned());
        }
    }
    #[cfg(not(target_family = "unix"))]
    let _ = mode;
    if truncate {
        open_options.truncate(true);
    }
    if append {
        open_options.append(true);
    }

    #[cfg(target_os = "windows")]
    {
        let (share_mode, flags_and_attributes) = windows_options.unwrap_or((0x7, 0));
        // FILE_FLAG_BACKUP_SEMANTICS (0x02000000) allows opening directories via CreateFile.
        // It is benign for regular files.
        open_options.custom_flags(0x0200_0000 | flags_and_attributes.cast_unsigned());
        open_options.share_mode(share_mode.cast_unsigned());
    }
    #[cfg(not(target_os = "windows"))]
    let _ = windows_options;

    #[cfg(not(target_family = "wasm"))]
    let file = open_options.open(path).await?;
    #[cfg(unix)]
    let file = reserve_stdio(file)?;
    #[cfg(target_os = "wasi")]
    let file = open_options.open(path)?;
    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    let file = {
        let _ = open_options;
        path.to_string_lossy().into_owned()
    };

    let fd;
    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    {
        fd = raw_file_descriptor(&file, resource_manager)
            .map_err(|e| std::io::Error::other(e.to_string()))?;
    }
    #[cfg(not(all(target_family = "wasm", not(target_os = "wasi"))))]
    {
        let _ = resource_manager;
        fd = raw_file_descriptor(&file).map_err(|e| std::io::Error::other(e.to_string()))?;
    }

    let file_handle = FileHandle::new(
        file,
        append,
        if access_mode == 0 {
            FileModeFlags::READ_ONLY
        } else {
            FileModeFlags::READ_WRITE
        },
    );
    file_handles
        .insert(fd, file_handle)
        .await
        .map_err(|e| std::io::Error::other(e.to_string()))?;
    Ok(fd)
}

pub(crate) async fn close(file_handles: &FileHandleManager, fd: i64) -> bool {
    #[cfg_attr(
        all(target_family = "wasm", not(target_os = "wasi")),
        expect(unused_variables, unused_mut)
    )]
    let Some(mut handle) = file_handles.remove(&fd).await else {
        return false;
    };
    #[cfg(not(target_family = "wasm"))]
    {
        if handle.mode != FileModeFlags::READ_ONLY {
            let _ = handle.file.flush().await;
        }
    }
    #[cfg(target_os = "wasi")]
    {
        use std::io::Write;
        if handle.mode != FileModeFlags::READ_ONLY {
            let _ = handle.file.flush();
        }
    }
    true
}

/// Acquires exclusive access to `fd` and flushes any pending asynchronous writes if it is
/// registered as a writable managed file handle, returning the active per-handle guard so callers
/// can perform raw-handle syscalls (`futimes`, `futimens`, `SetFileTime`) without releasing the
/// handle to concurrent close or descriptor reuse.
///
/// `tokio::fs::File::write` dispatches OS writes onto Tokio's blocking thread pool and may return
/// before the kernel write completes. Flushing ensures subsequent raw-handle timestamp updates
/// observe the completed write instead of being clobbered by an in-flight background write.
#[cfg(any(target_family = "unix", target_os = "windows"))]
pub(crate) async fn flush_and_lease(
    file_handles: &FileHandleManager,
    fd: i64,
) -> std::io::Result<Option<impl std::ops::DerefMut<Target = FileHandle> + 'static>> {
    use std::future::poll_fn;
    use tokio::io::AsyncWrite;

    let Some(mut handle) = file_handles.get_mut(&fd).await else {
        return Ok(None);
    };
    if handle.mode != FileModeFlags::READ_ONLY {
        poll_fn(|cx| std::pin::Pin::new(&mut handle.file).poll_flush(cx)).await?;
    }
    Ok(Some(handle))
}

/// Flushes any pending asynchronous writes for `fd` if it is currently registered as a writable
/// managed file handle.
#[cfg(any(target_family = "unix", target_os = "windows"))]
pub(crate) async fn flush_if_open(
    file_handles: &FileHandleManager,
    fd: i64,
) -> std::io::Result<()> {
    let _lease = flush_and_lease(file_handles, fd).await?;
    Ok(())
}

/// Adopts ownership of an already-open Unix file descriptor and registers it with the VM.
///
/// The caller must not close `fd` after this succeeds. On insertion failure the constructed
/// `File` is dropped and closes the descriptor.
#[cfg(target_family = "unix")]
pub(crate) async fn adopt_raw_fd(
    file_handles: &FileHandleManager,
    fd: i32,
    flags: i32,
) -> std::io::Result<i64> {
    use std::os::fd::{AsRawFd, FromRawFd};

    if fd < 0 {
        return Err(std::io::Error::from_raw_os_error(libc::EBADF));
    }
    #[expect(unsafe_code)]
    // SAFETY: `fd` is non-negative and the caller transfers exclusive ownership to `File`.
    let file = unsafe { std::fs::File::from_raw_fd(fd) };
    let file = reserve_stdio(tokio::fs::File::from_std(file))?;
    let fd = file.as_raw_fd();
    let access_mode = flags & libc::O_ACCMODE;
    let file_handle = FileHandle::new(
        file,
        flags & libc::O_APPEND != 0,
        if access_mode == libc::O_RDONLY {
            FileModeFlags::READ_ONLY
        } else {
            FileModeFlags::READ_WRITE
        },
    );
    let fd = i64::from(fd);
    file_handles
        .insert(fd, file_handle)
        .await
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    Ok(fd)
}

/// Adopts an owned Win32 file handle and registers it under its native numeric value.
#[cfg(target_os = "windows")]
pub(crate) async fn adopt_raw_handle(
    file_handles: &FileHandleManager,
    raw_handle: usize,
    writable: bool,
) -> std::io::Result<i64> {
    use std::os::windows::io::FromRawHandle;

    if raw_handle == 0
        || raw_handle == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE as usize
    {
        return Err(std::io::Error::from_raw_os_error(6));
    }
    #[expect(unsafe_code)]
    // SAFETY: `raw_handle` is a non-null, valid owned Win32 file handle whose ownership transfers
    // to `File`.
    let file =
        unsafe { std::fs::File::from_raw_handle(raw_handle as std::os::windows::io::RawHandle) };
    let file = tokio::fs::File::from_std(file);
    #[expect(
        clippy::cast_possible_wrap,
        reason = "preserve the native HANDLE bit pattern in Java long"
    )]
    let handle = raw_handle as i64;
    file_handles
        .insert(
            handle,
            FileHandle::new(
                file,
                false,
                if writable {
                    FileModeFlags::READ_WRITE
                } else {
                    FileModeFlags::READ_ONLY
                },
            ),
        )
        .await
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    Ok(handle)
}

pub(crate) async fn clone_file_handle<V: VM + ?Sized>(
    vm: &V,
    fd: i64,
) -> std::io::Result<FileHandle> {
    if let Some(file_handle) = vm.file_handles().get(&fd).await {
        #[cfg(not(target_family = "wasm"))]
        let cloned_file = file_handle.file.try_clone().await?;
        #[cfg(target_os = "wasi")]
        let cloned_file = file_handle.file.try_clone()?;
        #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
        let cloned_file = file_handle.file.clone();

        return Ok(FileHandle::new(
            cloned_file,
            file_handle.append,
            file_handle.mode,
        ));
    }

    if let Some(stream) = StdioStream::from_fd(fd) {
        #[cfg(not(target_family = "wasm"))]
        {
            return stdio::clone_file_handle(vm, stream);
        }
        #[cfg(target_family = "wasm")]
        {
            let _ = stream;
            return Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "cannot duplicate standard stream on this platform",
            ));
        }
    }

    Err(std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"))
}

pub(crate) async fn try_clone<V: VM + ?Sized>(vm: &V, fd: i64) -> std::io::Result<i64> {
    let cloned_handle = clone_file_handle(vm, fd).await?;
    #[cfg(unix)]
    let cloned_handle = FileHandle {
        file: reserve_stdio(cloned_handle.file)?,
        ..cloned_handle
    };
    let new_fd;
    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    {
        new_fd = raw_file_descriptor("", vm.resource_manager())
            .map_err(|e| std::io::Error::other(e.to_string()))?;
    }
    #[cfg(not(all(target_family = "wasm", not(target_os = "wasi"))))]
    {
        new_fd = raw_file_descriptor(&cloned_handle.file)
            .map_err(|e| std::io::Error::other(e.to_string()))?;
    }

    vm.file_handles()
        .insert(new_fd, cloned_handle)
        .await
        .map_err(|e| std::io::Error::other(e.to_string()))?;
    Ok(new_fd)
}

#[cfg(target_os = "windows")]
pub(crate) async fn clone_file<V: VM + ?Sized>(
    vm: &V,
    fd: i64,
) -> std::io::Result<tokio::fs::File> {
    if let Some(file_handle) = vm.file_handles().get(&fd).await {
        let file = file_handle.file.try_clone().await?;
        drop(file_handle);
        return Ok(file);
    }
    if let Some(stream) = StdioStream::from_fd(fd) {
        return stdio::clone_file(vm, stream);
    }
    Err(std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"))
}

/// Borrow a live Unix descriptor for synchronous operations without dup/close.
#[cfg(unix)]
#[expect(unsafe_code)]
pub(crate) async fn with_file<V: VM + ?Sized, R>(
    vm: &V,
    fd: i64,
    operation: impl FnOnce(&std::fs::File) -> std::io::Result<R>,
) -> std::io::Result<R> {
    use std::os::fd::{AsRawFd, FromRawFd};
    let handle = vm.file_handles().get(&fd).await;
    let raw = if let Some(handle) = handle.as_ref() {
        handle.file.as_raw_fd()
    } else if let Some(stream) = StdioStream::from_fd(fd)
        && !stream.is_redirected(vm)
    {
        stream.raw_fd()
    } else {
        return Err(stdio::bad_file_descriptor());
    };
    // SAFETY: the handle guard (or the host for standard streams) keeps
    // raw open until operation returns. ManuallyDrop prevents closing it.
    let file = std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(raw) });
    operation(&file)
}
