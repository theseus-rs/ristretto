use crate::java::io::filedescriptor::raw_file_descriptor;
use ristretto_types::ResourceManager;
use ristretto_types::handles::{FileHandle, FileModeFlags, HandleManager};
#[cfg(target_os = "wasi")]
use std::io::{Read, Seek, Write};
#[cfg(not(target_family = "wasm"))]
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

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

#[cfg_attr(
    all(target_family = "wasm", not(target_os = "wasi")),
    expect(
        clippy::needless_pass_by_ref_mut,
        reason = "shared cross-platform read signature takes &mut [u8] for non-wasm backends"
    )
)]
pub(crate) async fn read(
    file_handles: &HandleManager<i64, FileHandle>,
    fd: i64,
    buf: &mut [u8],
) -> std::io::Result<usize> {
    #[cfg_attr(
        all(target_family = "wasm", not(target_os = "wasi")),
        expect(unused_mut)
    )]
    let mut file_handle = file_handles
        .get_mut(&fd)
        .await
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"))?;

    #[cfg(not(target_family = "wasm"))]
    {
        file_handle.file.read(buf).await
    }

    #[cfg(target_os = "wasi")]
    {
        file_handle.file.read(buf)
    }

    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    {
        drop(file_handle);
        let _ = buf;
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "file I/O not supported on this platform",
        ))
    }
}

pub(crate) async fn write(
    file_handles: &HandleManager<i64, FileHandle>,
    fd: i64,
    buf: &[u8],
) -> std::io::Result<usize> {
    #[cfg_attr(
        all(target_family = "wasm", not(target_os = "wasi")),
        expect(unused_mut)
    )]
    let mut file_handle = file_handles
        .get_mut(&fd)
        .await
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"))?;

    #[cfg(not(target_family = "wasm"))]
    {
        file_handle.file.write(buf).await
    }

    #[cfg(target_os = "wasi")]
    {
        file_handle.file.write(buf)
    }

    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    {
        drop(file_handle);
        let _ = buf;
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "file I/O not supported on this platform",
        ))
    }
}

pub(crate) async fn write_all(
    file_handles: &HandleManager<i64, FileHandle>,
    fd: i64,
    buf: &[u8],
) -> std::io::Result<()> {
    #[cfg_attr(
        all(target_family = "wasm", not(target_os = "wasi")),
        expect(unused_mut)
    )]
    let mut file_handle = file_handles
        .get_mut(&fd)
        .await
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"))?;

    #[cfg(not(target_family = "wasm"))]
    {
        file_handle.file.write_all(buf).await
    }

    #[cfg(target_os = "wasi")]
    {
        use std::io::Write;
        file_handle.file.write_all(buf)
    }

    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    {
        drop(file_handle);
        let _ = buf;
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "file I/O not supported on this platform",
        ))
    }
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

pub(crate) async fn metadata(
    file_handles: &HandleManager<i64, FileHandle>,
    fd: i64,
) -> std::io::Result<std::fs::Metadata> {
    #[cfg_attr(
        all(target_family = "wasm", not(target_os = "wasi")),
        expect(unused_mut)
    )]
    let mut file_handle = file_handles
        .get_mut(&fd)
        .await
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"))?;

    #[cfg(not(target_family = "wasm"))]
    {
        // Tokio may accept a write into its internal buffer before the backing
        // file's metadata reflects the new length. Java FileChannel.size must
        // observe all writes completed through this managed handle.
        if file_handle.mode != FileModeFlags::READ_ONLY {
            file_handle.file.flush().await?;
        }
        file_handle.file.metadata().await
    }

    #[cfg(target_os = "wasi")]
    {
        if file_handle.mode != FileModeFlags::READ_ONLY {
            file_handle.file.flush()?;
        }
        file_handle.file.metadata()
    }

    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    {
        drop(file_handle);
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "file I/O not supported on this platform",
        ))
    }
}

pub(crate) async fn seek(
    file_handles: &HandleManager<i64, FileHandle>,
    fd: i64,
    pos: std::io::SeekFrom,
) -> std::io::Result<u64> {
    #[cfg_attr(
        all(target_family = "wasm", not(target_os = "wasi")),
        expect(unused_mut)
    )]
    let mut file_handle = file_handles
        .get_mut(&fd)
        .await
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"))?;

    #[cfg(not(target_family = "wasm"))]
    {
        file_handle.file.seek(pos).await
    }

    #[cfg(target_os = "wasi")]
    {
        file_handle.file.seek(pos)
    }

    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    {
        drop(file_handle);
        let _ = pos;
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "file I/O not supported on this platform",
        ))
    }
}

pub(crate) async fn sync_all(
    file_handles: &HandleManager<i64, FileHandle>,
    fd: i64,
) -> std::io::Result<()> {
    let file_handle = file_handles
        .get(&fd)
        .await
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"))?;

    #[cfg(not(target_family = "wasm"))]
    {
        file_handle.file.sync_all().await
    }

    #[cfg(target_os = "wasi")]
    {
        file_handle.file.sync_all()
    }

    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    {
        drop(file_handle);
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "file I/O not supported on this platform",
        ))
    }
}

pub(crate) async fn sync_data(
    file_handles: &HandleManager<i64, FileHandle>,
    fd: i64,
) -> std::io::Result<()> {
    let file_handle = file_handles
        .get(&fd)
        .await
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"))?;

    #[cfg(not(target_family = "wasm"))]
    {
        file_handle.file.sync_data().await
    }

    #[cfg(target_os = "wasi")]
    {
        file_handle.file.sync_data()
    }

    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    {
        drop(file_handle);
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "file I/O not supported on this platform",
        ))
    }
}

pub(crate) async fn set_len(
    file_handles: &HandleManager<i64, FileHandle>,
    fd: i64,
    size: u64,
) -> std::io::Result<()> {
    let file_handle = file_handles
        .get(&fd)
        .await
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"))?;

    #[cfg(not(target_family = "wasm"))]
    {
        file_handle.file.set_len(size).await
    }

    #[cfg(target_os = "wasi")]
    {
        file_handle.file.set_len(size)
    }

    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    {
        drop(file_handle);
        let _ = size;
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "file I/O not supported on this platform",
        ))
    }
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

#[cfg_attr(
    all(target_family = "wasm", not(target_os = "wasi")),
    expect(clippy::unused_async)
)]
pub(crate) async fn read_at(
    file_handles: &HandleManager<i64, FileHandle>,
    fd: i64,
    buf: &mut [u8],
    offset: u64,
) -> std::io::Result<usize> {
    #[cfg(not(target_family = "wasm"))]
    {
        let file_handle = file_handles
            .get(&fd)
            .await
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"))?;
        let std_file = file_handle.file.try_clone().await?.into_std().await;
        drop(file_handle);
        let mut buf_clone = buf.to_vec();
        let result = tokio::task::spawn_blocking(move || {
            #[cfg(target_family = "unix")]
            {
                use std::os::unix::fs::FileExt;
                std_file
                    .read_at(&mut buf_clone, offset)
                    .map(|n| (n, buf_clone))
            }
            #[cfg(target_family = "windows")]
            {
                use std::io::{Seek, SeekFrom};
                use std::os::windows::fs::FileExt;
                let mut std_file = std_file;
                let saved_pos = std_file.stream_position()?;
                let n = std_file.seek_read(&mut buf_clone, offset)?;
                std_file.seek(SeekFrom::Start(saved_pos))?;
                Ok::<_, std::io::Error>((n, buf_clone))
            }
        })
        .await
        .map_err(std::io::Error::other)??;
        let destination = buf
            .get_mut(..result.0)
            .ok_or_else(|| std::io::Error::other("read_at destination buffer too small"))?;
        let source = result
            .1
            .get(..result.0)
            .ok_or_else(|| std::io::Error::other("read_at source buffer too small"))?;
        destination.copy_from_slice(source);
        Ok(result.0)
    }

    #[cfg(target_os = "wasi")]
    {
        use std::io::{Read, Seek, SeekFrom};
        let mut file_handle = file_handles
            .get_mut(&fd)
            .await
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"))?;
        let saved = file_handle.file.stream_position()?;
        file_handle.file.seek(SeekFrom::Start(offset))?;
        let n = file_handle.file.read(buf)?;
        file_handle.file.seek(SeekFrom::Start(saved))?;
        Ok(n)
    }

    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    {
        let _ = (file_handles, fd, buf, offset);
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "file I/O not supported on this platform",
        ))
    }
}

#[cfg_attr(
    all(target_family = "wasm", not(target_os = "wasi")),
    expect(clippy::unused_async)
)]
pub(crate) async fn write_at(
    file_handles: &HandleManager<i64, FileHandle>,
    fd: i64,
    buf: &[u8],
    offset: u64,
) -> std::io::Result<usize> {
    #[cfg(not(target_family = "wasm"))]
    {
        let file_handle = file_handles
            .get(&fd)
            .await
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"))?;
        let std_file = file_handle.file.try_clone().await?.into_std().await;
        drop(file_handle);
        let buf_clone = buf.to_vec();
        tokio::task::spawn_blocking(move || {
            #[cfg(target_family = "unix")]
            {
                use std::os::unix::fs::FileExt;
                std_file.write_at(&buf_clone, offset)
            }
            #[cfg(target_family = "windows")]
            {
                use std::io::{Seek, SeekFrom};
                use std::os::windows::fs::FileExt;
                let mut std_file = std_file;
                let saved_pos = std_file.stream_position()?;
                let n = std_file.seek_write(&buf_clone, offset)?;
                std_file.seek(SeekFrom::Start(saved_pos))?;
                Ok(n)
            }
        })
        .await
        .map_err(std::io::Error::other)?
    }

    #[cfg(target_os = "wasi")]
    {
        use std::io::{Seek, SeekFrom, Write};
        let mut file_handle = file_handles
            .get_mut(&fd)
            .await
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"))?;
        let saved = file_handle.file.stream_position()?;
        file_handle.file.seek(SeekFrom::Start(offset))?;
        let n = file_handle.file.write(buf)?;
        file_handle.file.seek(SeekFrom::Start(saved))?;
        Ok(n)
    }

    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    {
        let _ = (file_handles, fd, buf, offset);
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "file I/O not supported on this platform",
        ))
    }
}

#[cfg_attr(
    all(target_family = "wasm", not(target_os = "wasi")),
    expect(clippy::unused_async)
)]
pub(crate) async fn readv(
    file_handles: &HandleManager<i64, FileHandle>,
    fd: i64,
    #[cfg_attr(
        all(target_family = "wasm", not(target_os = "wasi")),
        expect(unused_mut)
    )]
    mut chunks: Vec<Vec<u8>>,
) -> std::io::Result<(usize, Vec<Vec<u8>>)> {
    #[cfg(not(target_family = "wasm"))]
    {
        let file_handle = file_handles
            .get(&fd)
            .await
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"))?;
        let std_file = file_handle.file.try_clone().await?.into_std().await;
        drop(file_handle);
        tokio::task::spawn_blocking(move || {
            use std::io::Read;
            let mut std_file = std_file;

            #[cfg(target_family = "unix")]
            let total = {
                use std::io::IoSliceMut;
                let mut buffers = chunks
                    .iter_mut()
                    .map(|chunk| IoSliceMut::new(chunk))
                    .collect::<Vec<_>>();
                loop {
                    match std_file.read_vectored(&mut buffers) {
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                        result => break result?,
                    }
                }
            };

            // Windows has no general-purpose file readv operation. Read once into a
            // contiguous staging buffer so pipes retain single-operation semantics,
            // then scatter only the bytes actually returned by the host.
            #[cfg(windows)]
            let total = {
                let capacity = chunks.iter().try_fold(0usize, |total, chunk| {
                    total.checked_add(chunk.len()).ok_or_else(|| {
                        std::io::Error::new(
                            std::io::ErrorKind::InvalidInput,
                            "readv buffer size overflow",
                        )
                    })
                })?;
                let mut buffer = vec![0; capacity];
                let total = loop {
                    match std_file.read(&mut buffer) {
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                        result => break result?,
                    }
                };
                let mut copied = 0;
                for chunk in &mut chunks {
                    let remaining = total.saturating_sub(copied);
                    let to_copy = remaining.min(chunk.len());
                    if to_copy == 0 {
                        break;
                    }
                    let destination = chunk.get_mut(..to_copy).ok_or_else(|| {
                        std::io::Error::other("readv destination range out of bounds")
                    })?;
                    let source = buffer
                        .get(copied..copied + to_copy)
                        .ok_or_else(|| std::io::Error::other("readv source range out of bounds"))?;
                    destination.copy_from_slice(source);
                    copied += to_copy;
                }
                total
            };
            Ok((total, chunks))
        })
        .await
        .map_err(std::io::Error::other)?
    }

    #[cfg(target_os = "wasi")]
    {
        use std::io::{IoSliceMut, Read};
        let mut file_handle = file_handles
            .get_mut(&fd)
            .await
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"))?;
        let total = {
            let mut buffers = chunks
                .iter_mut()
                .map(|chunk| IoSliceMut::new(chunk))
                .collect::<Vec<_>>();
            loop {
                match file_handle.file.read_vectored(&mut buffers) {
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                    result => break result?,
                }
            }
        };
        Ok((total, chunks))
    }

    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    {
        let _ = (file_handles, fd, chunks);
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "file I/O not supported on this platform",
        ))
    }
}

#[cfg_attr(
    all(target_family = "wasm", not(target_os = "wasi")),
    expect(clippy::unused_async)
)]
pub(crate) async fn writev(
    file_handles: &HandleManager<i64, FileHandle>,
    fd: i64,
    chunks: Vec<Vec<u8>>,
) -> std::io::Result<usize> {
    #[cfg(not(target_family = "wasm"))]
    {
        let file_handle = file_handles
            .get(&fd)
            .await
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"))?;
        let std_file = file_handle.file.try_clone().await?.into_std().await;
        drop(file_handle);
        tokio::task::spawn_blocking(move || {
            use std::io::Write;
            let mut std_file = std_file;

            #[cfg(target_family = "unix")]
            let buffers = chunks
                .iter()
                .map(|chunk| std::io::IoSlice::new(chunk))
                .collect::<Vec<_>>();

            // Windows has no general-purpose file writev operation. Coalescing the
            // slices preserves a single host write for pipes and its partial count.
            #[cfg(windows)]
            let buffer = chunks.concat();
            #[cfg(windows)]
            let buffers = [std::io::IoSlice::new(&buffer)];

            loop {
                match std_file.write_vectored(&buffers) {
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                    result => break result,
                }
            }
        })
        .await
        .map_err(std::io::Error::other)?
    }

    #[cfg(target_os = "wasi")]
    {
        use std::io::{IoSlice, Write};
        let mut file_handle = file_handles
            .get_mut(&fd)
            .await
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"))?;
        let buffers = chunks
            .iter()
            .map(|chunk| IoSlice::new(chunk))
            .collect::<Vec<_>>();
        loop {
            match file_handle.file.write_vectored(&buffers) {
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                result => break result,
            }
        }
    }

    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    {
        let _ = (file_handles, fd, chunks);
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "file I/O not supported on this platform",
        ))
    }
}

#[cfg_attr(target_family = "wasm", expect(clippy::unused_async))]
pub(crate) async fn lock(
    file_handles: &HandleManager<i64, FileHandle>,
    fd: i64,
    shared: bool,
    blocking: bool,
) -> std::io::Result<i32> {
    #[cfg(not(target_family = "wasm"))]
    {
        let file_handle = file_handles
            .get(&fd)
            .await
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"))?;
        let std_file = file_handle.file.try_clone().await?.into_std().await;
        drop(file_handle);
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

    #[cfg(target_family = "wasm")]
    {
        let _ = (file_handles, fd, shared, blocking);
        Ok(0)
    }
}

#[cfg_attr(target_family = "wasm", expect(clippy::unused_async))]
pub(crate) async fn unlock(
    file_handles: &HandleManager<i64, FileHandle>,
    fd: i64,
) -> std::io::Result<()> {
    #[cfg(not(target_family = "wasm"))]
    {
        let file_handle = file_handles
            .get(&fd)
            .await
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"))?;
        let std_file = file_handle.file.try_clone().await?.into_std().await;
        drop(file_handle);
        tokio::task::spawn_blocking(move || std_file.unlock())
            .await
            .map_err(std::io::Error::other)?
    }

    #[cfg(target_family = "wasm")]
    {
        let _ = (file_handles, fd);
        Ok(())
    }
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

#[cfg(target_os = "windows")]
pub(crate) async fn read_at_file(
    file: tokio::fs::File,
    mut buffer: Vec<u8>,
    offset: u64,
) -> std::io::Result<(usize, Vec<u8>)> {
    let std_file = file.into_std().await;
    tokio::task::spawn_blocking(move || {
        use std::io::{Seek, SeekFrom};
        use std::os::windows::fs::FileExt;
        let mut std_file = std_file;
        let saved_pos = std_file.stream_position()?;
        let bytes_read = std_file.seek_read(&mut buffer, offset)?;
        std_file.seek(SeekFrom::Start(saved_pos))?;
        Ok((bytes_read, buffer))
    })
    .await
    .map_err(std::io::Error::other)?
}

#[cfg(target_os = "windows")]
pub(crate) async fn write_at_file(
    file: tokio::fs::File,
    data: Vec<u8>,
    offset: u64,
) -> std::io::Result<usize> {
    let std_file = file.into_std().await;
    tokio::task::spawn_blocking(move || {
        use std::io::{Seek, SeekFrom};
        use std::os::windows::fs::FileExt;
        let mut std_file = std_file;
        let saved_pos = std_file.stream_position()?;
        let bytes_written = std_file.seek_write(&data, offset)?;
        std_file.seek(SeekFrom::Start(saved_pos))?;
        Ok(bytes_written)
    })
    .await
    .map_err(std::io::Error::other)?
}

/// Acquires a POSIX byte-range lock with `fcntl`.
#[cfg(target_family = "unix")]
#[expect(unsafe_code)]
pub(crate) async fn lock_range(
    file_handles: &HandleManager<i64, FileHandle>,
    fd: i64,
    position: u64,
    size: u64,
    shared: bool,
    blocking: bool,
) -> std::io::Result<i32> {
    use std::os::fd::AsRawFd;

    let file_handle = file_handles
        .get(&fd)
        .await
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"))?;
    let raw_fd = file_handle.file.as_raw_fd();
    drop(file_handle);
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
pub(crate) async fn lock_range(
    file_handles: &HandleManager<i64, FileHandle>,
    fd: i64,
    position: u64,
    size: u64,
    shared: bool,
    blocking: bool,
) -> std::io::Result<i32> {
    let file = clone_file(file_handles, fd).await?;
    lock_range_file(&file, position, size, shared, blocking).await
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
pub(crate) async fn unlock_range(
    file_handles: &HandleManager<i64, FileHandle>,
    fd: i64,
    position: u64,
    size: u64,
) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;

    let file_handle = file_handles
        .get(&fd)
        .await
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"))?;
    let raw_fd = file_handle.file.as_raw_fd();
    drop(file_handle);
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
pub(crate) async fn unlock_range(
    file_handles: &HandleManager<i64, FileHandle>,
    fd: i64,
    position: u64,
    size: u64,
) -> std::io::Result<()> {
    let file = clone_file(file_handles, fd).await?;
    unlock_range_file(&file, position, size).await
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

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_types::VM;

    async fn test_vm() -> (impl VM, impl std::ops::Deref) {
        let (vm, _thread) = crate::test::thread().await.expect("thread");
        let vm_ref = vm;
        (vm_ref.clone(), vm_ref)
    }

    fn temp_path(name: &str) -> std::path::PathBuf {
        std::env::current_dir().expect("current dir").join(name)
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_windows_range_locks() {
        let (vm, _hold) = test_vm().await;
        let temp_file = tempfile::NamedTempFile::new().expect("temp file");
        let first = tokio::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(temp_file.path())
            .await
            .expect("first file");
        let second = tokio::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(temp_file.path())
            .await
            .expect("second file");
        let first_fd = 9_901;
        let second_fd = 9_902;
        vm.file_handles()
            .insert(first_fd, FileHandle::from((first, false)))
            .await
            .expect("first handle");
        vm.file_handles()
            .insert(second_fd, FileHandle::from((second, false)))
            .await
            .expect("second handle");

        assert_eq!(
            0,
            lock_range(vm.file_handles(), first_fd, 0, 1, false, false)
                .await
                .expect("first lock")
        );
        assert_eq!(
            -1,
            lock_range(vm.file_handles(), second_fd, 0, 1, false, false)
                .await
                .expect("conflicting lock")
        );
        assert_eq!(
            0,
            lock_range(vm.file_handles(), second_fd, 1, 1, false, false)
                .await
                .expect("disjoint lock")
        );
        unlock_range(vm.file_handles(), first_fd, 0, 1)
            .await
            .expect("first unlock");
        unlock_range(vm.file_handles(), second_fd, 1, 1)
            .await
            .expect("second unlock");
    }

    #[tokio::test]
    #[cfg(target_family = "unix")]
    async fn test_open_read_write_close() {
        let (vm, _hold) = test_vm().await;
        let path = temp_path("_test_mf_open_rw.tmp");
        let _ = std::fs::remove_file(&path);

        let fh = vm.file_handles();
        let rm = vm.resource_manager();
        let fd = open(
            fh,
            rm,
            path.to_str().unwrap(),
            libc::O_CREAT | libc::O_RDWR | libc::O_TRUNC,
            0o644,
        )
        .await
        .expect("open");

        let data = b"managed_files test";
        let written = write(fh, fd, data).await.expect("write");
        assert_eq!(written, data.len());

        seek(fh, fd, std::io::SeekFrom::Start(0))
            .await
            .expect("seek");

        let mut buf = vec![0u8; data.len()];
        let n = read(fh, fd, &mut buf).await.expect("read");
        assert_eq!(n, data.len());
        assert_eq!(&buf, data);

        close(fh, fd).await;
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    #[cfg(target_family = "unix")]
    async fn test_write_all() {
        let (vm, _hold) = test_vm().await;
        let path = temp_path("_test_mf_write_all.tmp");
        let _ = std::fs::remove_file(&path);

        let fh = vm.file_handles();
        let rm = vm.resource_manager();
        let fd = open(
            fh,
            rm,
            path.to_str().unwrap(),
            libc::O_CREAT | libc::O_RDWR | libc::O_TRUNC,
            0o644,
        )
        .await
        .expect("open");

        let data = b"write_all test data";
        write_all(fh, fd, data).await.expect("write_all");

        seek(fh, fd, std::io::SeekFrom::Start(0))
            .await
            .expect("seek");
        let mut buf = vec![0u8; data.len()];
        let n = read(fh, fd, &mut buf).await.expect("read");
        assert_eq!(n, data.len());
        assert_eq!(&buf, data);

        close(fh, fd).await;
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn test_write_all_bad_fd() {
        let (vm, _hold) = test_vm().await;
        let fh = vm.file_handles();
        let result = write_all(fh, 999_999, b"data").await;
        assert!(result.is_err());
        assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::NotFound);
    }

    #[tokio::test]
    async fn test_read_bad_fd() {
        let (vm, _hold) = test_vm().await;
        let fh = vm.file_handles();
        let mut buf = [0u8; 16];
        let result = read(fh, 999_999, &mut buf).await;
        assert!(result.is_err());
        assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::NotFound);
    }

    #[tokio::test]
    async fn test_write_bad_fd() {
        let (vm, _hold) = test_vm().await;
        let fh = vm.file_handles();
        let result = write(fh, 999_999, b"data").await;
        assert!(result.is_err());
        assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::NotFound);
    }

    #[tokio::test]
    async fn test_close_nonexistent_fd() {
        let (vm, _hold) = test_vm().await;
        let fh = vm.file_handles();
        // Closing a non-existent fd should not panic
        close(fh, 999_999).await;
    }

    #[tokio::test]
    async fn test_metadata_bad_fd() {
        let (vm, _hold) = test_vm().await;
        let fh = vm.file_handles();
        let result = metadata(fh, 999_999).await;
        assert!(result.is_err());
        assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::NotFound);
    }

    #[tokio::test]
    #[cfg(target_family = "unix")]
    async fn test_metadata_success() {
        let (vm, _hold) = test_vm().await;
        let path = temp_path("_test_mf_metadata.tmp");
        std::fs::write(&path, b"metadata test").unwrap();

        let fh = vm.file_handles();
        let rm = vm.resource_manager();
        let fd = open(fh, rm, path.to_str().unwrap(), 0, 0)
            .await
            .expect("open");

        let meta = metadata(fh, fd).await.expect("metadata");
        assert!(meta.len() > 0);

        close(fh, fd).await;
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn test_seek_bad_fd() {
        let (vm, _hold) = test_vm().await;
        let fh = vm.file_handles();
        let result = seek(fh, 999_999, std::io::SeekFrom::Start(0)).await;
        assert!(result.is_err());
        assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::NotFound);
    }

    #[tokio::test]
    async fn test_sync_all_bad_fd() {
        let (vm, _hold) = test_vm().await;
        let fh = vm.file_handles();
        let result = sync_all(fh, 999_999).await;
        assert!(result.is_err());
        assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::NotFound);
    }

    #[tokio::test]
    async fn test_sync_data_bad_fd() {
        let (vm, _hold) = test_vm().await;
        let fh = vm.file_handles();
        let result = sync_data(fh, 999_999).await;
        assert!(result.is_err());
        assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::NotFound);
    }

    #[tokio::test]
    async fn test_set_len_bad_fd() {
        let (vm, _hold) = test_vm().await;
        let fh = vm.file_handles();
        let result = set_len(fh, 999_999, 100).await;
        assert!(result.is_err());
        assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::NotFound);
    }

    #[tokio::test]
    #[cfg(target_family = "unix")]
    async fn test_set_len_success() {
        let (vm, _hold) = test_vm().await;
        let path = temp_path("_test_mf_set_len.tmp");
        let _ = std::fs::remove_file(&path);

        let fh = vm.file_handles();
        let rm = vm.resource_manager();
        let fd = open(
            fh,
            rm,
            path.to_str().unwrap(),
            libc::O_CREAT | libc::O_RDWR | libc::O_TRUNC,
            0o644,
        )
        .await
        .expect("open");

        set_len(fh, fd, 42).await.expect("set_len");
        let meta = metadata(fh, fd).await.expect("metadata");
        assert_eq!(meta.len(), 42);

        close(fh, fd).await;
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    #[cfg(target_family = "unix")]
    async fn test_sync_all_success() {
        let (vm, _hold) = test_vm().await;
        let path = temp_path("_test_mf_sync_all.tmp");
        let _ = std::fs::remove_file(&path);

        let fh = vm.file_handles();
        let rm = vm.resource_manager();
        let fd = open(
            fh,
            rm,
            path.to_str().unwrap(),
            libc::O_CREAT | libc::O_RDWR | libc::O_TRUNC,
            0o644,
        )
        .await
        .expect("open");

        write_all(fh, fd, b"sync test").await.expect("write_all");
        sync_all(fh, fd).await.expect("sync_all");

        close(fh, fd).await;
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    #[cfg(target_family = "unix")]
    async fn test_sync_data_success() {
        let (vm, _hold) = test_vm().await;
        let path = temp_path("_test_mf_sync_data.tmp");
        let _ = std::fs::remove_file(&path);

        let fh = vm.file_handles();
        let rm = vm.resource_manager();
        let fd = open(
            fh,
            rm,
            path.to_str().unwrap(),
            libc::O_CREAT | libc::O_RDWR | libc::O_TRUNC,
            0o644,
        )
        .await
        .expect("open");

        write_all(fh, fd, b"sync data test")
            .await
            .expect("write_all");
        sync_data(fh, fd).await.expect("sync_data");

        close(fh, fd).await;
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    #[cfg(target_family = "unix")]
    async fn test_try_clone() {
        let (vm, _hold) = test_vm().await;
        let path = temp_path("_test_mf_try_clone.tmp");
        std::fs::write(&path, b"clone test data").unwrap();

        let fh = vm.file_handles();
        let rm = vm.resource_manager();
        let fd = open(fh, rm, path.to_str().unwrap(), 0, 0)
            .await
            .expect("open");

        let cloned_fd = try_clone(fh, rm, fd).await.expect("try_clone");
        assert_ne!(fd, cloned_fd);

        let mut buf = vec![0u8; 15];
        let n = read(fh, cloned_fd, &mut buf).await.expect("read cloned");
        assert_eq!(n, 15);
        assert_eq!(&buf, b"clone test data");

        close(fh, fd).await;
        close(fh, cloned_fd).await;
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    #[cfg(target_family = "unix")]
    async fn test_read_at_write_at() {
        let (vm, _hold) = test_vm().await;
        let path = temp_path("_test_mf_read_write_at.tmp");
        let _ = std::fs::remove_file(&path);

        let fh = vm.file_handles();
        let rm = vm.resource_manager();
        let fd = open(
            fh,
            rm,
            path.to_str().unwrap(),
            libc::O_CREAT | libc::O_RDWR | libc::O_TRUNC,
            0o644,
        )
        .await
        .expect("open");

        // Write at offset 5
        let data = b"hello";
        let n = write_at(fh, fd, data, 5).await.expect("write_at");
        assert_eq!(n, data.len());

        // Read at offset 5
        let mut buf = vec![0u8; 5];
        let n = read_at(fh, fd, &mut buf, 5).await.expect("read_at");
        assert_eq!(n, 5);
        assert_eq!(&buf, b"hello");

        close(fh, fd).await;
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    #[cfg(any(target_family = "unix", target_os = "windows"))]
    async fn test_readv_writev() {
        let (vm, _hold) = test_vm().await;
        let path = temp_path("_test_mf_readv_writev.tmp");
        let _ = std::fs::remove_file(&path);

        let fh = vm.file_handles();
        let rm = vm.resource_manager();
        #[cfg(target_family = "unix")]
        let flags = libc::O_CREAT | libc::O_RDWR | libc::O_TRUNC;
        #[cfg(target_os = "windows")]
        let flags = 0x40 | 0x2 | 0x200;
        let fd = open(fh, rm, path.to_str().unwrap(), flags, 0o644)
            .await
            .expect("open");

        let chunks = vec![b"hello ".to_vec(), b"world".to_vec()];
        let n = writev(fh, fd, chunks).await.expect("writev");
        assert_eq!(n, 11);

        seek(fh, fd, std::io::SeekFrom::Start(0))
            .await
            .expect("seek");

        let bufs = vec![vec![0u8; 6], vec![0u8; 5]];
        let (n, filled) = readv(fh, fd, bufs).await.expect("readv");
        assert_eq!(n, 11);
        assert_eq!(
            filled.first().map(Vec::as_slice),
            Some(b"hello ".as_slice())
        );
        assert_eq!(filled.get(1).map(Vec::as_slice), Some(b"world".as_slice()));

        close(fh, fd).await;
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    #[cfg(target_family = "unix")]
    async fn test_readv_returns_after_one_partial_socket_read() {
        use std::io::Write;
        use std::os::fd::{AsRawFd, OwnedFd};
        use std::os::unix::net::UnixStream;
        use std::time::Duration;

        let (reader, mut writer) = UnixStream::pair().expect("socket pair");
        writer.write_all(b"abc").expect("write available bytes");

        let owned: OwnedFd = reader.into();
        let std_file: std::fs::File = owned.into();
        let fd = i64::from(std_file.as_raw_fd());
        let file = tokio::fs::File::from_std(std_file);
        let (vm, _hold) = test_vm().await;
        let file_handles = vm.file_handles();
        file_handles
            .insert(
                fd,
                FileHandle {
                    file,
                    append: false,
                    mode: FileModeFlags::READ_ONLY,
                },
            )
            .await
            .expect("insert socket handle");

        let (read, chunks) = tokio::time::timeout(
            Duration::from_secs(1),
            readv(file_handles, fd, vec![vec![0; 2], vec![0; 3]]),
        )
        .await
        .expect("readv must not wait for the remaining bytes")
        .expect("readv");
        assert_eq!(3, read);
        assert_eq!(Some(b"ab".as_slice()), chunks.first().map(Vec::as_slice));
        assert_eq!(Some(&b'c'), chunks.get(1).and_then(|chunk| chunk.first()));

        close(file_handles, fd).await;
    }

    #[tokio::test]
    #[cfg(target_os = "windows")]
    async fn test_open_forwards_windows_share_mode() {
        let (vm, _hold) = test_vm().await;
        let path = temp_path("_test_mf_windows_sharing.tmp");
        std::fs::write(&path, b"sharing").expect("create shared file");

        let file_handles = vm.file_handles();
        let resource_manager = vm.resource_manager();
        let first = open_with_windows_options(
            file_handles,
            resource_manager,
            path.to_str().expect("utf-8 path"),
            2,
            0,
            0x7,
            0,
        )
        .await
        .expect("first open");
        let second = open_with_windows_options(
            file_handles,
            resource_manager,
            path.to_str().expect("utf-8 path"),
            2,
            0,
            0x7,
            0,
        )
        .await
        .expect("second writable open");

        std::fs::remove_file(&path).expect("share-delete open");
        close(file_handles, first).await;
        close(file_handles, second).await;
    }

    #[tokio::test]
    #[cfg(target_os = "windows")]
    async fn test_open_forwards_open_reparse_point_flag() {
        use std::os::windows::fs::{MetadataExt, symlink_file};

        let (vm, _hold) = test_vm().await;
        let directory = tempfile::tempdir().expect("temp directory");
        let target = directory.path().join("target");
        let link = directory.path().join("link");
        std::fs::write(&target, b"target").expect("create target");
        if let Err(error) = symlink_file(&target, &link) {
            // Local Windows accounts may lack SeCreateSymbolicLinkPrivilege. GitHub-hosted
            // runners with Developer Mode exercise the full assertion below.
            assert_eq!(Some(1314), error.raw_os_error());
            return;
        }

        let file_handles = vm.file_handles();
        let fd = open_with_windows_options(
            file_handles,
            vm.resource_manager(),
            link.to_str().expect("utf-8 path"),
            0,
            0,
            0x7,
            0x0020_0000, // FILE_FLAG_OPEN_REPARSE_POINT
        )
        .await
        .expect("open reparse point");
        let metadata = metadata(file_handles, fd).await.expect("link metadata");
        assert_ne!(0, metadata.file_attributes() & 0x0000_0400);
        close(file_handles, fd).await;
    }

    #[tokio::test]
    #[cfg(target_family = "unix")]
    async fn test_lock_unlock() {
        let (vm, _hold) = test_vm().await;
        let path = temp_path("_test_mf_lock.tmp");
        std::fs::write(&path, b"lock test").unwrap();

        let fh = vm.file_handles();
        let rm = vm.resource_manager();
        let fd = open(fh, rm, path.to_str().unwrap(), libc::O_RDWR, 0)
            .await
            .expect("open");

        let result = lock(fh, fd, false, true).await.expect("lock");
        assert_eq!(result, 0);

        unlock(fh, fd).await.expect("unlock");

        close(fh, fd).await;
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    #[cfg(target_family = "unix")]
    async fn test_lock_shared() {
        let (vm, _hold) = test_vm().await;
        let path = temp_path("_test_mf_lock_shared.tmp");
        std::fs::write(&path, b"shared lock test").unwrap();

        let fh = vm.file_handles();
        let rm = vm.resource_manager();
        let fd = open(fh, rm, path.to_str().unwrap(), 0, 0)
            .await
            .expect("open");

        let result = lock(fh, fd, true, true).await.expect("lock shared");
        assert_eq!(result, 0);

        unlock(fh, fd).await.expect("unlock");

        close(fh, fd).await;
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    #[cfg(target_family = "unix")]
    async fn test_open_exclusive() {
        let (vm, _hold) = test_vm().await;
        let path = temp_path("_test_mf_open_excl.tmp");
        let _ = std::fs::remove_file(&path);

        let fh = vm.file_handles();
        let rm = vm.resource_manager();
        let fd = open(
            fh,
            rm,
            path.to_str().unwrap(),
            libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY,
            0o644,
        )
        .await
        .expect("open exclusive");

        // Opening again with O_EXCL should fail
        let result = open(
            fh,
            rm,
            path.to_str().unwrap(),
            libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY,
            0o644,
        )
        .await;
        assert!(result.is_err());

        close(fh, fd).await;
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn test_open_nonexistent() {
        let (vm, _hold) = test_vm().await;
        let fh = vm.file_handles();
        let rm = vm.resource_manager();
        let result = open(fh, rm, "/nonexistent_path_xyz123/file.tmp", 0, 0).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    #[cfg(target_family = "unix")]
    async fn test_open_append() {
        let (vm, _hold) = test_vm().await;
        let path = temp_path("_test_mf_append.tmp");
        std::fs::write(&path, b"initial").unwrap();

        let fh = vm.file_handles();
        let rm = vm.resource_manager();
        let fd = open(
            fh,
            rm,
            path.to_str().unwrap(),
            libc::O_WRONLY | libc::O_APPEND,
            0,
        )
        .await
        .expect("open append");

        write_all(fh, fd, b" appended").await.expect("write");
        close(fh, fd).await;

        let content = std::fs::read(&path).unwrap();
        assert_eq!(content, b"initial appended");

        let _ = std::fs::remove_file(&path);
    }
}
