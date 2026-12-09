mod io;
mod locking;
#[cfg(test)]
mod tests;

#[cfg(any(test, target_family = "unix"))]
pub(crate) use io::write_all;
#[cfg(any(test, not(all(target_family = "wasm", not(target_os = "wasi")))))]
pub(crate) use io::writev;
pub(crate) use io::{
    metadata, read, read_at, readv, seek, set_len, sync_all, sync_data, write, write_at,
};
#[cfg(target_os = "windows")]
pub(crate) use io::{read_at_file, write_at_file};
#[cfg(target_os = "windows")]
pub(crate) use locking::lock_range_file;
#[cfg(any(
    all(test, target_family = "unix"),
    not(any(target_family = "unix", target_os = "windows"))
))]
pub(crate) use locking::{lock, unlock};
#[cfg(any(target_family = "unix", target_os = "windows"))]
pub(crate) use locking::{lock_range, unlock_range};

use crate::java::io::filedescriptor::raw_file_descriptor;
use ristretto_types::ResourceManager;
use ristretto_types::handles::{FileHandle, FileModeFlags, HandleManager};
#[cfg(not(target_family = "wasm"))]
use tokio::io::AsyncWriteExt;

pub(crate) async fn open(
    file_handles: &HandleManager<i64, FileHandle>,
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
    file_handles: &HandleManager<i64, FileHandle>,
    resource_manager: &ResourceManager,
    path: &std::path::Path,
    flags: i32,
    mode: i32,
) -> std::io::Result<i64> {
    open_inner(file_handles, resource_manager, path, flags, mode, None).await
}

/// Opens a file using the sharing mode and flags supplied to Win32 `CreateFile`.
pub(crate) async fn open_with_windows_options(
    file_handles: &HandleManager<i64, FileHandle>,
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
    file_handles: &HandleManager<i64, FileHandle>,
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

    let file_handle = FileHandle {
        file,
        append,
        mode: if access_mode == 0 {
            FileModeFlags::READ_ONLY
        } else {
            FileModeFlags::READ_WRITE
        },
    };
    file_handles
        .insert(fd, file_handle)
        .await
        .map_err(|e| std::io::Error::other(e.to_string()))?;
    Ok(fd)
}

pub(crate) async fn close(file_handles: &HandleManager<i64, FileHandle>, fd: i64) -> bool {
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

/// Adopts ownership of an already-open Unix file descriptor and registers it with the VM.
///
/// The caller must not close `fd` after this succeeds. On insertion failure the constructed
/// `File` is dropped and closes the descriptor.
#[cfg(target_family = "unix")]
pub(crate) async fn adopt_raw_fd(
    file_handles: &HandleManager<i64, FileHandle>,
    fd: i32,
    flags: i32,
) -> std::io::Result<i64> {
    use std::os::fd::FromRawFd;

    if fd < 0 {
        return Err(std::io::Error::from_raw_os_error(libc::EBADF));
    }
    #[expect(unsafe_code)]
    // SAFETY: `fd` is non-negative and the caller transfers exclusive ownership to `File`.
    let file = unsafe { std::fs::File::from_raw_fd(fd) };
    let file = tokio::fs::File::from_std(file);
    let access_mode = flags & libc::O_ACCMODE;
    let file_handle = FileHandle {
        file,
        append: flags & libc::O_APPEND != 0,
        mode: if access_mode == libc::O_RDONLY {
            FileModeFlags::READ_ONLY
        } else {
            FileModeFlags::READ_WRITE
        },
    };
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
    file_handles: &HandleManager<i64, FileHandle>,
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
            FileHandle {
                file,
                append: false,
                mode: if writable {
                    FileModeFlags::READ_WRITE
                } else {
                    FileModeFlags::READ_ONLY
                },
            },
        )
        .await
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    Ok(handle)
}

pub(crate) async fn clone_file_handle(
    file_handles: &HandleManager<i64, FileHandle>,
    fd: i64,
) -> std::io::Result<FileHandle> {
    let file_handle = file_handles
        .get(&fd)
        .await
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"))?;

    #[cfg(not(target_family = "wasm"))]
    let cloned_file = file_handle.file.try_clone().await?;
    #[cfg(target_os = "wasi")]
    let cloned_file = file_handle.file.try_clone()?;
    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    let cloned_file = file_handle.file.clone();

    Ok(FileHandle {
        file: cloned_file,
        append: file_handle.append,
        mode: file_handle.mode,
    })
}

pub(crate) async fn try_clone(
    file_handles: &HandleManager<i64, FileHandle>,
    resource_manager: &ResourceManager,
    fd: i64,
) -> std::io::Result<i64> {
    let cloned_handle = clone_file_handle(file_handles, fd).await?;
    let new_fd;
    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    {
        new_fd = raw_file_descriptor("", resource_manager)
            .map_err(|e| std::io::Error::other(e.to_string()))?;
    }
    #[cfg(not(all(target_family = "wasm", not(target_os = "wasi"))))]
    {
        let _ = resource_manager;
        new_fd = raw_file_descriptor(&cloned_handle.file)
            .map_err(|e| std::io::Error::other(e.to_string()))?;
    }

    file_handles
        .insert(new_fd, cloned_handle)
        .await
        .map_err(|e| std::io::Error::other(e.to_string()))?;
    Ok(new_fd)
}

#[cfg(target_os = "windows")]
pub(crate) async fn clone_file(
    file_handles: &HandleManager<i64, FileHandle>,
    fd: i64,
) -> std::io::Result<tokio::fs::File> {
    let file_handle = file_handles
        .get(&fd)
        .await
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"))?;
    let file = file_handle.file.try_clone().await?;
    drop(file_handle);
    Ok(file)
}
