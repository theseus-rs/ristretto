use super::stdio::{self, StdioStream};
use ristretto_types::VM;
#[cfg(any(not(target_family = "wasm"), target_os = "wasi"))]
use ristretto_types::handles::FileModeFlags;
use ristretto_types::handles::{FileEntry, FileHandleManager};
use std::io::Read;
#[cfg(target_os = "wasi")]
use std::io::{Seek, Write};
#[cfg(not(target_family = "wasm"))]
use std::sync::atomic::Ordering;
#[cfg(not(target_family = "wasm"))]
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

#[cfg(unix)]
#[expect(unsafe_code, reason = "fstat probe for regular-file sync fast path")]
fn is_regular_handle_sync(handle: &ristretto_types::handles::FileHandle) -> bool {
    use std::os::fd::AsRawFd;
    match handle.regular_file_cache.load(Ordering::Relaxed) {
        1 => return true,
        2 => return false,
        _ => {}
    }
    let raw_fd = handle.file.as_raw_fd();
    // SAFETY: `libc::stat` is a plain C POD struct valid when zero-initialized.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `raw_fd` is owned by the live `FileHandle` while locked; `&raw mut st` is valid.
    let is_reg = unsafe { libc::fstat(raw_fd, &raw mut st) == 0 }
        && (st.st_mode & libc::S_IFMT) == libc::S_IFREG;
    handle
        .regular_file_cache
        .store(if is_reg { 1 } else { 2 }, Ordering::Relaxed);
    is_reg
}

#[cfg(unix)]
#[expect(unsafe_code, reason = "direct POSIX write loop on regular file fd")]
fn write_all_raw_fd(raw_fd: std::os::fd::RawFd, buf: &[u8]) -> std::io::Result<()> {
    let mut written = 0usize;
    while written < buf.len() {
        let Some(remaining) = buf.get(written..) else {
            break;
        };
        // SAFETY: `raw_fd` is a live owned file descriptor and `remaining` is a valid readable slice.
        let n = unsafe {
            libc::write(
                raw_fd,
                remaining.as_ptr().cast::<libc::c_void>(),
                remaining.len(),
            )
        };
        match n.cmp(&0) {
            std::cmp::Ordering::Greater => {
                #[expect(clippy::cast_sign_loss)]
                {
                    written += n as usize;
                }
            }
            std::cmp::Ordering::Equal => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WriteZero,
                    "failed to write whole buffer",
                ));
            }
            std::cmp::Ordering::Less => {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err);
            }
        }
    }
    Ok(())
}

/// Non-blocking synchronous `write_all` for regular managed files (and regular unredirected host
/// stdio). Returns `None` when the handle is busy, non-regular, or has an un-flushed Tokio write.
pub(crate) fn try_write_all_sync<V: VM + ?Sized>(
    vm: &V,
    fd: i64,
    buf: &[u8],
) -> Option<std::io::Result<()>> {
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        if fd < 0 {
            return None;
        }
        let lookup = vm.file_handles().try_with_sync(&fd, |handle| {
            if handle.tokio_write_pending.load(Ordering::Acquire) || !is_regular_handle_sync(handle)
            {
                return None;
            }
            Some(write_all_raw_fd(handle.file.as_raw_fd(), buf))
        })?;
        if let Some(res) = lookup {
            res
        } else {
            let stream = StdioStream::from_fd(fd)?;
            stdio::try_write_all_regular_sync(vm, stream, buf)
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (vm, fd, buf);
        None
    }
}

/// Synchronous `write_all` for `RandomAccessFile` regular files without `READ_ONLY` or sync flags.
pub(crate) fn try_write_all_random_access_sync<V: VM + ?Sized>(
    vm: &V,
    fd: i64,
    buf: &[u8],
) -> Option<std::io::Result<()>> {
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        if fd < 0 {
            return None;
        }
        vm.file_handles()
            .try_with_sync(&fd, |handle| {
                if handle.tokio_write_pending.load(Ordering::Acquire)
                    || handle.mode.intersects(
                        FileModeFlags::READ_ONLY
                            | FileModeFlags::SYNCHRONIZE_ALL
                            | FileModeFlags::SYNCHRONIZE_DATA,
                    )
                    || !is_regular_handle_sync(handle)
                {
                    return None;
                }
                Some(write_all_raw_fd(handle.file.as_raw_fd(), buf))
            })?
            .flatten()
    }
    #[cfg(not(unix))]
    {
        let _ = (vm, fd, buf);
        None
    }
}

/// Non-blocking synchronous `read` for regular managed files.
pub(crate) fn try_read_sync<V: VM + ?Sized>(
    vm: &V,
    fd: i64,
    buf: &mut [u8],
) -> Option<std::io::Result<usize>> {
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        if fd < 0 {
            return None;
        }
        vm.file_handles()
            .try_with_sync(&fd, |handle| {
                if handle.tokio_write_pending.load(Ordering::Acquire)
                    || !is_regular_handle_sync(handle)
                {
                    return None;
                }
                let raw_fd = handle.file.as_raw_fd();
                loop {
                    #[expect(unsafe_code, reason = "direct POSIX read on regular file fd")]
                    // SAFETY: `raw_fd` is owned by the locked `FileHandle` and `buf` is a valid writable slice.
                    let n = unsafe {
                        libc::read(raw_fd, buf.as_mut_ptr().cast::<libc::c_void>(), buf.len())
                    };
                    if n >= 0 {
                        #[expect(clippy::cast_sign_loss)]
                        return Some(Ok(n as usize));
                    }
                    let err = std::io::Error::last_os_error();
                    if err.kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Some(Err(err));
                }
            })?
            .flatten()
    }
    #[cfg(not(unix))]
    {
        let _ = (vm, fd, buf);
        None
    }
}

/// Non-blocking synchronous `available` for regular managed files.
pub(crate) fn try_available_sync<V: VM + ?Sized>(vm: &V, fd: i64) -> Option<std::io::Result<i32>> {
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        if fd < 0 {
            return None;
        }
        vm.file_handles()
            .try_with_sync(&fd, |handle| {
                if handle.tokio_write_pending.load(Ordering::Acquire)
                    || !is_regular_handle_sync(handle)
                {
                    return None;
                }
                let raw_fd = handle.file.as_raw_fd();
                #[expect(unsafe_code, reason = "lseek + fstat for regular file remaining bytes")]
                // SAFETY: `raw_fd` is owned by the locked `FileHandle` and `st` is valid stack storage.
                let res = unsafe {
                    let pos = libc::lseek(raw_fd, 0, libc::SEEK_CUR);
                    let mut st: libc::stat = std::mem::zeroed();
                    if pos >= 0 && libc::fstat(raw_fd, &raw mut st) == 0 && st.st_size >= 0 {
                        #[expect(clippy::cast_sign_loss)]
                        let remaining = (st.st_size as u64).saturating_sub(pos as u64);
                        Ok(i32::try_from(remaining).unwrap_or(i32::MAX))
                    } else {
                        Ok(0)
                    }
                };
                Some(res)
            })?
            .flatten()
    }
    #[cfg(not(unix))]
    {
        let _ = (vm, fd);
        None
    }
}

/// Non-blocking synchronous `seek(SeekFrom::Start(pos))` for regular managed files.
pub(crate) fn try_seek_sync<V: VM + ?Sized>(
    vm: &V,
    fd: i64,
    pos: u64,
) -> Option<std::io::Result<()>> {
    try_seek_offset_sync(vm, fd, i64::try_from(pos).ok()?).map(|r| r.map(|_| ()))
}

/// Non-blocking synchronous `lseek` for regular managed files (`pos == -1` queries `SEEK_CUR`,
/// `pos >= 0` seeks to `SEEK_SET`), returning the new file offset.
pub(crate) fn try_seek_offset_sync<V: VM + ?Sized>(
    vm: &V,
    fd: i64,
    pos: i64,
) -> Option<std::io::Result<i64>> {
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        if fd < 0 {
            return None;
        }
        let (off, whence) = if pos == -1 {
            (0 as libc::off_t, libc::SEEK_CUR)
        } else {
            (libc::off_t::try_from(pos).ok()?, libc::SEEK_SET)
        };
        vm.file_handles()
            .try_with_sync(&fd, |handle| {
                if handle.tokio_write_pending.load(Ordering::Acquire)
                    || !is_regular_handle_sync(handle)
                {
                    return None;
                }
                let raw_fd = handle.file.as_raw_fd();
                #[expect(unsafe_code, reason = "lseek on regular file fd")]
                // SAFETY: `raw_fd` is owned by the locked `FileHandle`.
                let rc = unsafe { libc::lseek(raw_fd, off, whence) };
                if rc < 0 {
                    Some(Err(std::io::Error::last_os_error()))
                } else {
                    #[expect(
                        clippy::useless_conversion,
                        reason = "libc::off_t is i32 on 32-bit targets and i64 on 64-bit targets"
                    )]
                    Some(Ok(i64::from(rc)))
                }
            })?
            .flatten()
    }
    #[cfg(not(unix))]
    {
        let _ = (vm, fd, pos);
        None
    }
}

/// Direct zero-copy synchronous `read` from a regular managed file into a validated writable
/// native-memory address `[address, address + count)`.
///
/// # Safety
/// Caller must have verified `[address, address + count)` in `vm.native_memory().fast_regions()`
/// with `need_write == true` while executing on an attached mutator (preventing unmap barrier
/// completion until this function returns).
#[expect(unsafe_code, reason = "direct POSIX read into validated native buffer")]
#[cfg(all(not(target_family = "wasm"), not(target_os = "windows")))]
pub(crate) unsafe fn try_read_raw_ptr_sync<V: VM + ?Sized>(
    vm: &V,
    fd: i64,
    address: i64,
    count: usize,
) -> Option<std::io::Result<usize>> {
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        if fd < 0 {
            return None;
        }
        let ptr = usize::try_from(address).ok()? as *mut libc::c_void;
        vm.file_handles()
            .try_with_sync(&fd, |handle| {
                if handle.tokio_write_pending.load(Ordering::Acquire)
                    || !is_regular_handle_sync(handle)
                {
                    return None;
                }
                let raw_fd = handle.file.as_raw_fd();
                loop {
                    // SAFETY: caller verified `[ptr, ptr + count)` is writable and stays mapped during this call.
                    let n = unsafe { libc::read(raw_fd, ptr, count) };
                    if n >= 0 {
                        #[expect(clippy::cast_sign_loss)]
                        return Some(Ok(n as usize));
                    }
                    let err = std::io::Error::last_os_error();
                    if err.kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Some(Err(err));
                }
            })?
            .flatten()
    }
    #[cfg(not(unix))]
    {
        let _ = (vm, fd, address, count);
        None
    }
}

/// Direct zero-copy synchronous `pread` from a regular managed file into a validated writable
/// native-memory address `[address, address + count)`.
///
/// # Safety
/// Same invariants as [`try_read_raw_ptr_sync`].
#[expect(
    unsafe_code,
    reason = "direct POSIX pread into validated native buffer"
)]
#[cfg(all(not(target_family = "wasm"), not(target_os = "windows")))]
pub(crate) unsafe fn try_pread_raw_ptr_sync<V: VM + ?Sized>(
    vm: &V,
    fd: i64,
    address: i64,
    count: usize,
    offset: u64,
) -> Option<std::io::Result<usize>> {
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        if fd < 0 {
            return None;
        }
        let off = libc::off_t::try_from(offset).ok()?;
        let ptr = usize::try_from(address).ok()? as *mut libc::c_void;
        vm.file_handles()
            .try_with_sync(&fd, |handle| {
                if handle.tokio_write_pending.load(Ordering::Acquire)
                    || !is_regular_handle_sync(handle)
                {
                    return None;
                }
                let raw_fd = handle.file.as_raw_fd();
                loop {
                    // SAFETY: caller verified `[ptr, ptr + count)` is writable and stays mapped during this call.
                    let n = unsafe { libc::pread(raw_fd, ptr, count, off) };
                    if n >= 0 {
                        #[expect(clippy::cast_sign_loss)]
                        return Some(Ok(n as usize));
                    }
                    let err = std::io::Error::last_os_error();
                    if err.kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Some(Err(err));
                }
            })?
            .flatten()
    }
    #[cfg(not(unix))]
    {
        let _ = (vm, fd, address, count, offset);
        None
    }
}

/// Direct zero-copy synchronous `write` to a regular managed file from a validated readable
/// native-memory address `[address, address + count)`.
///
/// # Safety
/// Caller must have verified `[address, address + count)` in `vm.native_memory().fast_regions()`
/// while executing on an attached mutator.
#[expect(
    unsafe_code,
    reason = "direct POSIX write from validated native buffer"
)]
#[cfg(all(not(target_family = "wasm"), not(target_os = "windows")))]
pub(crate) unsafe fn try_write_raw_ptr_sync<V: VM + ?Sized>(
    vm: &V,
    fd: i64,
    address: i64,
    count: usize,
) -> Option<std::io::Result<usize>> {
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        if fd < 0 {
            return None;
        }
        let ptr = usize::try_from(address).ok()? as *const libc::c_void;
        vm.file_handles()
            .try_with_sync(&fd, |handle| {
                if handle.tokio_write_pending.load(Ordering::Acquire)
                    || !is_regular_handle_sync(handle)
                {
                    return None;
                }
                let raw_fd = handle.file.as_raw_fd();
                loop {
                    // SAFETY: caller verified `[ptr, ptr + count)` is readable and stays mapped during this call.
                    let n = unsafe { libc::write(raw_fd, ptr, count) };
                    if n >= 0 {
                        #[expect(clippy::cast_sign_loss)]
                        return Some(Ok(n as usize));
                    }
                    let err = std::io::Error::last_os_error();
                    if err.kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Some(Err(err));
                }
            })?
            .flatten()
    }
    #[cfg(not(unix))]
    {
        let _ = (vm, fd, address, count);
        None
    }
}

/// Direct zero-copy synchronous `pwrite` to a regular managed file from a validated readable
/// native-memory address `[address, address + count)`.
///
/// # Safety
/// Same invariants as [`try_write_raw_ptr_sync`].
#[expect(
    unsafe_code,
    reason = "direct POSIX pwrite from validated native buffer"
)]
#[cfg(all(not(target_family = "wasm"), not(target_os = "windows")))]
pub(crate) unsafe fn try_pwrite_raw_ptr_sync<V: VM + ?Sized>(
    vm: &V,
    fd: i64,
    address: i64,
    count: usize,
    offset: u64,
) -> Option<std::io::Result<usize>> {
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        if fd < 0 {
            return None;
        }
        let off = libc::off_t::try_from(offset).ok()?;
        let ptr = usize::try_from(address).ok()? as *const libc::c_void;
        vm.file_handles()
            .try_with_sync(&fd, |handle| {
                if handle.tokio_write_pending.load(Ordering::Acquire)
                    || !is_regular_handle_sync(handle)
                {
                    return None;
                }
                let raw_fd = handle.file.as_raw_fd();
                loop {
                    // SAFETY: caller verified `[ptr, ptr + count)` is readable and stays mapped during this call.
                    let n = unsafe { libc::pwrite(raw_fd, ptr, count, off) };
                    if n >= 0 {
                        #[expect(clippy::cast_sign_loss)]
                        return Some(Ok(n as usize));
                    }
                    let err = std::io::Error::last_os_error();
                    if err.kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Some(Err(err));
                }
            })?
            .flatten()
    }
    #[cfg(not(unix))]
    {
        let _ = (vm, fd, address, count, offset);
        None
    }
}

pub(crate) async fn read<V: VM + ?Sized>(
    vm: &V,
    fd: i64,
    buf: &mut [u8],
) -> std::io::Result<usize> {
    #[cfg_attr(
        all(target_family = "wasm", not(target_os = "wasi")),
        expect(unused_mut)
    )]
    let Some(mut file_handle) = vm.file_handles().get_mut(&fd).await else {
        if let Some(stream) = StdioStream::from_fd(fd) {
            return stdio::read(vm, stream, buf).await;
        }
        return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"));
    };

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

pub(crate) async fn write<V: VM + ?Sized>(vm: &V, fd: i64, buf: &[u8]) -> std::io::Result<usize> {
    #[cfg_attr(
        all(target_family = "wasm", not(target_os = "wasi")),
        expect(unused_mut)
    )]
    let Some(mut file_handle) = vm.file_handles().get_mut(&fd).await else {
        if let Some(stream) = StdioStream::from_fd(fd) {
            return stdio::write(vm, stream, buf).await;
        }
        return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"));
    };

    #[cfg(not(target_family = "wasm"))]
    {
        file_handle
            .tokio_write_pending
            .store(true, Ordering::Release);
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

pub(crate) async fn write_entry(entry: &FileEntry, buf: &[u8]) -> Option<std::io::Result<usize>> {
    #[cfg_attr(
        all(target_family = "wasm", not(target_os = "wasi")),
        expect(unused_mut)
    )]
    let mut file_handle = entry.write().await?;

    #[cfg(not(target_family = "wasm"))]
    {
        file_handle
            .tokio_write_pending
            .store(true, Ordering::Release);
        Some(file_handle.file.write(buf).await)
    }

    #[cfg(target_os = "wasi")]
    {
        Some(file_handle.file.write(buf))
    }

    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    {
        drop(file_handle);
        let _ = buf;
        Some(Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "file I/O not supported on this platform",
        )))
    }
}

pub(crate) async fn write_all<V: VM + ?Sized>(vm: &V, fd: i64, buf: &[u8]) -> std::io::Result<()> {
    #[cfg_attr(
        all(target_family = "wasm", not(target_os = "wasi")),
        expect(unused_mut)
    )]
    let Some(mut file_handle) = vm.file_handles().get_mut(&fd).await else {
        if let Some(stream) = StdioStream::from_fd(fd) {
            return stdio::write_all(vm, stream, buf).await;
        }
        return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"));
    };

    #[cfg(not(target_family = "wasm"))]
    {
        file_handle
            .tokio_write_pending
            .store(true, Ordering::Release);
        file_handle.file.write_all(buf).await?;
        file_handle.file.flush().await?;
        file_handle
            .tokio_write_pending
            .store(false, Ordering::Release);
        Ok(())
    }

    #[cfg(target_os = "wasi")]
    {
        file_handle.file.write_all(buf)?;
        file_handle.file.flush()
    }

    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    {
        drop(file_handle);
        Ok(())
    }
}

pub(crate) async fn metadata<V: VM + ?Sized>(
    vm: &V,
    fd: i64,
) -> std::io::Result<std::fs::Metadata> {
    #[cfg_attr(
        all(target_family = "wasm", not(target_os = "wasi")),
        expect(unused_mut)
    )]
    let Some(mut file_handle) = vm.file_handles().get_mut(&fd).await else {
        if let Some(stream) = StdioStream::from_fd(fd) {
            return stdio::metadata(vm, stream);
        }
        return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"));
    };

    #[cfg(not(target_family = "wasm"))]
    {
        // Tokio may accept a write into its internal buffer before the backing
        // file's metadata reflects the new length. Java FileChannel.size must
        // observe all writes completed through this managed handle.
        if file_handle.mode != FileModeFlags::READ_ONLY {
            file_handle.file.flush().await?;
            file_handle
                .tokio_write_pending
                .store(false, Ordering::Release);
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

pub(crate) async fn size<V: VM + ?Sized>(vm: &V, fd: i64) -> std::io::Result<u64> {
    #[cfg_attr(
        all(target_family = "wasm", not(target_os = "wasi")),
        expect(unused_mut)
    )]
    let Some(mut file_handle) = vm.file_handles().get_mut(&fd).await else {
        if let Some(stream) = StdioStream::from_fd(fd) {
            return stdio::size(vm, stream);
        }
        return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"));
    };

    #[cfg(not(target_family = "wasm"))]
    {
        if file_handle.mode != FileModeFlags::READ_ONLY {
            file_handle.file.flush().await?;
            file_handle
                .tokio_write_pending
                .store(false, Ordering::Release);
        }
        Ok(file_handle.file.metadata().await?.len())
    }

    #[cfg(target_os = "wasi")]
    {
        if file_handle.mode != FileModeFlags::READ_ONLY {
            file_handle.file.flush()?;
        }
        Ok(file_handle.file.metadata()?.len())
    }

    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    {
        drop(file_handle);
        Ok(0)
    }
}

pub(crate) async fn is_regular_file<V: VM + ?Sized>(vm: &V, fd: i64) -> bool {
    if let Some(file_handle) = vm.file_handles().get(&fd).await {
        #[cfg(not(target_family = "wasm"))]
        {
            return file_handle
                .file
                .metadata()
                .await
                .is_ok_and(|meta| meta.is_file());
        }
        #[cfg(target_os = "wasi")]
        {
            return file_handle.file.metadata().is_ok_and(|meta| meta.is_file());
        }
        #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
        {
            drop(file_handle);
            return false;
        }
    }
    if let Some(stream) = StdioStream::from_fd(fd) {
        return stdio::is_regular_file(vm, stream);
    }
    false
}

pub(crate) async fn is_other<V: VM + ?Sized>(vm: &V, fd: i64) -> std::io::Result<bool> {
    #[cfg_attr(
        all(target_family = "wasm", not(target_os = "wasi")),
        expect(unused_mut)
    )]
    let Some(mut file_handle) = vm.file_handles().get_mut(&fd).await else {
        if let Some(stream) = StdioStream::from_fd(fd) {
            return stdio::is_other(vm, stream);
        }
        return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"));
    };

    #[cfg(not(target_family = "wasm"))]
    {
        if file_handle.mode != FileModeFlags::READ_ONLY {
            file_handle.file.flush().await?;
            file_handle
                .tokio_write_pending
                .store(false, Ordering::Release);
        }
        let metadata = file_handle.file.metadata().await?;
        Ok(!metadata.is_file() && !metadata.is_dir() && !metadata.is_symlink())
    }

    #[cfg(target_os = "wasi")]
    {
        if file_handle.mode != FileModeFlags::READ_ONLY {
            file_handle.file.flush()?;
        }
        let metadata = file_handle.file.metadata()?;
        Ok(!metadata.is_file() && !metadata.is_dir() && !metadata.is_symlink())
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

pub(crate) async fn available<V: VM + ?Sized>(vm: &V, fd: i64) -> std::io::Result<i32> {
    #[cfg_attr(
        all(target_family = "wasm", not(target_os = "wasi")),
        expect(unused_mut)
    )]
    let Some(mut file_handle) = vm.file_handles().get_mut(&fd).await else {
        if let Some(stream) = StdioStream::from_fd(fd) {
            return stdio::available(vm, stream);
        }
        return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"));
    };

    #[cfg(not(target_family = "wasm"))]
    {
        let file = &mut file_handle.file;
        let available_bytes = file_available(file).await;
        Ok(i32::try_from(available_bytes).unwrap_or(i32::MAX))
    }

    #[cfg(target_os = "wasi")]
    {
        use std::io::SeekFrom;
        let file = &mut file_handle.file;
        let available_bytes = match (file.stream_position(), file.metadata()) {
            (Ok(current_position), Ok(metadata)) if metadata.is_file() => {
                metadata.len().saturating_sub(current_position)
            }
            (Ok(current_position), _) => match file.seek(SeekFrom::End(0)) {
                Ok(end_position) => {
                    let remaining = end_position.saturating_sub(current_position);
                    let _ = file.seek(SeekFrom::Start(current_position));
                    remaining
                }
                Err(_) => 0,
            },
            _ => 0,
        };
        Ok(i32::try_from(available_bytes).unwrap_or(i32::MAX))
    }

    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    {
        drop(file_handle);
        Ok(0)
    }
}

#[cfg(not(target_family = "wasm"))]
async fn file_available(file: &mut tokio::fs::File) -> u64 {
    use std::io::SeekFrom;

    if let Ok(metadata) = file.metadata().await {
        if metadata.is_file() {
            return match file.stream_position().await {
                Ok(current_position) => metadata.len().saturating_sub(current_position),
                Err(_) => 0,
            };
        }

        #[cfg(target_family = "unix")]
        {
            use std::os::fd::AsRawFd;
            use std::os::unix::fs::FileTypeExt;
            let kind = metadata.file_type();
            if (kind.is_char_device() || kind.is_fifo() || kind.is_socket())
                && let Some(bytes) = stdio::unix_fionread(file.as_raw_fd())
            {
                return bytes;
            }
        }
    }

    #[cfg(target_family = "unix")]
    {
        use std::os::fd::AsRawFd;
        if let Some(bytes) = stdio::unix_fionread(file.as_raw_fd()) {
            return bytes;
        }
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::io::AsRawHandle;
        let raw_handle = file.as_raw_handle();
        let pipe_bytes = stdio::windows_pipe_available_handle(raw_handle).unwrap_or(0);
        if pipe_bytes > 0 {
            return u64::try_from(pipe_bytes).unwrap_or(0);
        }
    }

    let Ok(current_position) = file.stream_position().await else {
        return 0;
    };
    let Ok(end_position) = file.seek(SeekFrom::End(0)).await else {
        return 0;
    };
    let remaining = end_position.saturating_sub(current_position);
    let _ = file.seek(SeekFrom::Start(current_position)).await;
    remaining
}

// Only a seekable stdin shares a cursor with host reads. In particular, a
// pending pipe read must not prevent seek from reporting an illegal seek.
async fn lock_stdin_cursor<V: VM + ?Sized>(
    vm: &V,
    stream: StdioStream,
) -> Option<tokio::sync::OwnedMutexGuard<dyn Read + Send + Sync>> {
    if stream == StdioStream::Stdin && stdio::is_regular_file(vm, stream) {
        Some(vm.stdin().lock_owned().await)
    } else {
        None
    }
}

/// Measure both positions under the same descriptor guard. A relative seek
/// can move by less than requested (for example on a null device).
pub(crate) async fn skip<V: VM + ?Sized>(vm: &V, fd: i64, count: i64) -> std::io::Result<i64> {
    use std::io::SeekFrom;

    let (before, after) = if let Some(handle) = vm.file_handles().get_mut(&fd).await {
        #[cfg(not(target_family = "wasm"))]
        {
            let mut handle = handle;
            let file = &mut handle.file;
            (
                file.stream_position().await?,
                file.seek(SeekFrom::Current(count)).await?,
            )
        }
        #[cfg(target_os = "wasi")]
        {
            let mut handle = handle;
            let file = &mut handle.file;
            (
                file.stream_position()?,
                file.seek(SeekFrom::Current(count))?,
            )
        }
        #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
        {
            drop(handle);
            return Ok(0);
        }
    } else {
        let stream = StdioStream::from_fd(fd).ok_or_else(stdio::bad_file_descriptor)?;
        let _guard = lock_stdin_cursor(vm, stream).await;
        (
            stdio::seek(vm, stream, SeekFrom::Current(0)).await?,
            stdio::seek(vm, stream, SeekFrom::Current(count)).await?,
        )
    };
    i64::try_from(i128::from(after) - i128::from(before)).map_err(std::io::Error::other)
}

pub(crate) async fn seek<V: VM + ?Sized>(
    vm: &V,
    fd: i64,
    pos: std::io::SeekFrom,
) -> std::io::Result<u64> {
    #[cfg_attr(
        all(target_family = "wasm", not(target_os = "wasi")),
        expect(unused_mut)
    )]
    let Some(mut file_handle) = vm.file_handles().get_mut(&fd).await else {
        if let Some(stream) = StdioStream::from_fd(fd) {
            let _guard = lock_stdin_cursor(vm, stream).await;
            return stdio::seek(vm, stream, pos).await;
        }
        return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"));
    };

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

pub(crate) async fn sync_all<V: VM + ?Sized>(vm: &V, fd: i64) -> std::io::Result<()> {
    let Some(file_handle) = vm.file_handles().get(&fd).await else {
        if let Some(stream) = StdioStream::from_fd(fd) {
            return stdio::sync(vm, stream, false).await;
        }
        return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"));
    };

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
        // Registered synthetic files have no backing store to flush.
        drop(file_handle);
        Ok(())
    }
}

pub(crate) async fn sync_data_handle(
    file_handles: &FileHandleManager,
    key: i64,
) -> std::io::Result<()> {
    let file_handle = file_handles
        .get(&key)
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

pub(crate) async fn sync_data<V: VM + ?Sized>(vm: &V, fd: i64) -> std::io::Result<()> {
    if vm.file_handles().get(&fd).await.is_none()
        && let Some(stream) = StdioStream::from_fd(fd)
    {
        return stdio::sync(vm, stream, true).await;
    }
    sync_data_handle(vm.file_handles(), fd).await
}

pub(crate) async fn set_len<V: VM + ?Sized>(vm: &V, fd: i64, size: u64) -> std::io::Result<()> {
    let Some(file_handle) = vm.file_handles().get(&fd).await else {
        if let Some(stream) = StdioStream::from_fd(fd) {
            return stdio::set_len(vm, stream, size).await;
        }
        return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"));
    };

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

/// Keep the owned table guard alive in the blocking task. A temporary dup
/// would release all POSIX locks on this file when the duplicate closes.
#[cfg(unix)]
#[expect(unsafe_code)]
fn positioned_file<R>(file: &tokio::fs::File, operation: impl FnOnce(&std::fs::File) -> R) -> R {
    use std::os::fd::{AsRawFd, FromRawFd};
    // SAFETY: file stays borrowed for the call. ManuallyDrop prevents close.
    let borrowed =
        std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(file.as_raw_fd()) });
    operation(&borrowed)
}

/// Borrow the owned Win32 handle without duplicating it, keeping the table
/// write guard held across cursor save/restore.
#[cfg(windows)]
#[expect(unsafe_code)]
fn positioned_file<R>(
    file: &tokio::fs::File,
    operation: impl FnOnce(&mut std::fs::File) -> R,
) -> R {
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    // SAFETY: file stays borrowed for the call. ManuallyDrop prevents close.
    let mut borrowed = std::mem::ManuallyDrop::new(unsafe {
        std::fs::File::from_raw_handle(file.as_raw_handle())
    });
    operation(&mut borrowed)
}

/// The source cursor belongs to the whole transfer. Take both descriptor
/// guards in numeric order (once for a self-transfer) and keep them in the
/// blocking job through the short write and cursor update.
#[cfg(any(target_os = "linux", all(test, unix)))]
pub(crate) async fn transfer_regular<V: VM + ?Sized>(
    vm: &V,
    src: i64,
    dst: i64,
    mut buf: Vec<u8>,
    offset: Option<u64>,
) -> std::io::Result<usize> {
    use std::io::{Seek, SeekFrom};
    use std::os::unix::fs::FileExt;

    if matches!(src, 1 | 2) || dst == 0 {
        return Err(stdio::bad_file_descriptor());
    }
    let input = if src == 0 {
        if StdioStream::Stdin.is_redirected(vm) || !stdio::is_regular_file(vm, StdioStream::Stdin) {
            return Err(stdio::illegal_seek());
        }
        Some(vm.stdin().lock_owned().await)
    } else {
        None
    };
    let mut output = if let Some(stream) = StdioStream::from_fd(dst) {
        if stream.is_redirected(vm) || !stdio::is_regular_file(vm, stream) {
            return Err(stdio::illegal_seek());
        }
        Some(stdio::output_guard(vm, stream).await?)
    } else {
        None
    };

    let lock = async |fd| {
        if StdioStream::from_fd(fd).is_some() {
            return Ok(None);
        }
        let mut handle = vm
            .file_handles()
            .get_mut(&fd)
            .await
            .ok_or_else(stdio::bad_file_descriptor)?;
        handle.file.flush().await?;
        handle.tokio_write_pending.store(false, Ordering::Release);
        Ok::<_, std::io::Error>(Some(handle))
    };
    let (source, destination) = if src <= dst {
        (
            lock(src).await?,
            if src == dst { None } else { lock(dst).await? },
        )
    } else {
        let destination = lock(dst).await?;
        (lock(src).await?, destination)
    };
    crate::sun::nio::ch::interruptible::blocking(move || {
        let _input = input;
        if let Some(writer) = output.as_mut() {
            writer.flush()?;
        }
        let transfer = |mut reader: &std::fs::File| {
            let start = reader.stream_position()?;
            let n = reader.read_at(&mut buf, start)?;
            if n == 0 {
                return Ok(0);
            }
            let bytes = buf
                .get(..n)
                .ok_or_else(|| std::io::Error::other("invalid transfer count"))?;
            let write = |file: &std::fs::File| {
                let pos = match offset {
                    Some(pos) => pos,
                    None => file.metadata()?.len(),
                };
                file.write_at(bytes, pos)
            };
            let written = if src == dst {
                write(reader)?
            } else if let Some(handle) = destination {
                positioned_file(&handle.file, write)?
            } else {
                StdioStream::from_fd(dst)
                    .ok_or_else(stdio::bad_file_descriptor)?
                    .with_borrowed_host_file(|file| write(file))?
            };
            if written == 0 {
                return Err(std::io::ErrorKind::WriteZero.into());
            }
            reader.seek(SeekFrom::Start(start + written as u64))?;
            Ok(written)
        };
        if let Some(handle) = source {
            positioned_file(&handle.file, transfer)
        } else {
            StdioStream::Stdin.with_borrowed_host_file(|file| transfer(file))
        }
    })
    .await
}

pub(crate) async fn read_at<V: VM + ?Sized>(
    vm: &V,
    fd: i64,
    buf: &mut [u8],
    offset: u64,
) -> std::io::Result<usize> {
    #[cfg(not(target_family = "wasm"))]
    {
        let Some(mut file_handle) = vm.file_handles().get_mut(&fd).await else {
            if let Some(stream) = StdioStream::from_fd(fd) {
                return stdio::read_at(vm, stream, buf, offset).await;
            }
            return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"));
        };
        // Tokio can return a sequential write count while the syscall is
        // still queued. Complete it before accessing the descriptor directly.
        file_handle.file.flush().await?;
        file_handle
            .tokio_write_pending
            .store(false, Ordering::Release);
        let mut buf_clone = vec![0u8; buf.len()];
        let result = tokio::task::spawn_blocking(move || {
            #[cfg(target_family = "unix")]
            {
                use std::os::unix::fs::FileExt;
                positioned_file(&file_handle.file, |file| {
                    file.read_at(&mut buf_clone, offset)
                })
                .map(|n| (n, buf_clone))
            }
            #[cfg(target_family = "windows")]
            {
                use std::io::{Seek, SeekFrom};
                use std::os::windows::fs::FileExt;
                positioned_file(&file_handle.file, |file| {
                    let saved_pos = file.stream_position()?;
                    let result = file.seek_read(&mut buf_clone, offset);
                    let restore = file.seek(SeekFrom::Start(saved_pos));
                    let n = result?;
                    restore?;
                    Ok::<_, std::io::Error>((n, buf_clone))
                })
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
        use std::io::SeekFrom;
        let Some(mut file_handle) = vm.file_handles().get_mut(&fd).await else {
            if let Some(stream) = StdioStream::from_fd(fd) {
                return stdio::read_at(vm, stream, buf, offset).await;
            }
            return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"));
        };
        let saved = file_handle.file.stream_position()?;
        file_handle.file.seek(SeekFrom::Start(offset))?;
        let n = file_handle.file.read(buf)?;
        file_handle.file.seek(SeekFrom::Start(saved))?;
        Ok(n)
    }

    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    {
        if vm.file_handles().get(&fd).await.is_none() {
            if let Some(stream) = StdioStream::from_fd(fd) {
                return stdio::read_at(vm, stream, buf, offset).await;
            }
            return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"));
        }
        let _ = (buf, offset);
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "file I/O not supported on this platform",
        ))
    }
}

pub(crate) async fn write_at_handle(
    file_handles: &FileHandleManager,
    key: i64,
    buf: &[u8],
    offset: u64,
) -> std::io::Result<usize> {
    #[cfg(not(target_family = "wasm"))]
    {
        let mut file_handle = file_handles
            .get_mut(&key)
            .await
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"))?;
        // Tokio can return a sequential write count while the syscall is
        // still queued. Complete it before accessing the descriptor directly.
        file_handle.file.flush().await?;
        file_handle
            .tokio_write_pending
            .store(false, Ordering::Release);
        let buf_clone = buf.to_vec();
        tokio::task::spawn_blocking(move || {
            #[cfg(target_family = "unix")]
            {
                use std::os::unix::fs::FileExt;
                positioned_file(&file_handle.file, |file| file.write_at(&buf_clone, offset))
            }
            #[cfg(target_family = "windows")]
            {
                use std::io::{Seek, SeekFrom};
                use std::os::windows::fs::FileExt;
                positioned_file(&file_handle.file, |file| {
                    let saved_pos = file.stream_position()?;
                    let result = file.seek_write(&buf_clone, offset);
                    let restore = file.seek(SeekFrom::Start(saved_pos));
                    let n = result?;
                    restore?;
                    Ok(n)
                })
            }
        })
        .await
        .map_err(std::io::Error::other)?
    }

    #[cfg(target_os = "wasi")]
    {
        use std::io::SeekFrom;
        let mut file_handle = file_handles
            .get_mut(&key)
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
        let _ = (file_handles, key, buf, offset);
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "file I/O not supported on this platform",
        ))
    }
}

pub(crate) async fn write_at<V: VM + ?Sized>(
    vm: &V,
    fd: i64,
    buf: &[u8],
    offset: u64,
) -> std::io::Result<usize> {
    if vm.file_handles().get(&fd).await.is_none()
        && let Some(stream) = StdioStream::from_fd(fd)
    {
        return stdio::write_at(vm, stream, buf, offset).await;
    }
    write_at_handle(vm.file_handles(), fd, buf, offset).await
}

#[cfg(not(target_family = "wasm"))]
fn readv_borrowed_file(
    mut std_file: &std::fs::File,
    mut chunks: Vec<Vec<u8>>,
) -> std::io::Result<(usize, Vec<Vec<u8>>)> {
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
            let destination = chunk
                .get_mut(..to_copy)
                .ok_or_else(|| std::io::Error::other("readv destination range out of bounds"))?;
            let source = buffer
                .get(copied..copied + to_copy)
                .ok_or_else(|| std::io::Error::other("readv source range out of bounds"))?;
            destination.copy_from_slice(source);
            copied += to_copy;
        }
        total
    };
    Ok((total, chunks))
}

pub(crate) async fn readv<V: VM + ?Sized>(
    vm: &V,
    fd: i64,
    #[cfg_attr(not(target_os = "wasi"), expect(unused_mut))] mut chunks: Vec<Vec<u8>>,
) -> std::io::Result<(usize, Vec<Vec<u8>>)> {
    #[cfg(not(target_family = "wasm"))]
    {
        let Some(mut file_handle) = vm.file_handles().get_mut(&fd).await else {
            if let Some(stream) = StdioStream::from_fd(fd) {
                return stdio::readv(vm, stream, chunks).await;
            }
            return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"));
        };
        if file_handle.mode != FileModeFlags::READ_ONLY {
            file_handle.file.flush().await?;
            file_handle
                .tokio_write_pending
                .store(false, Ordering::Release);
        }
        tokio::task::spawn_blocking(move || {
            positioned_file(&file_handle.file, |file| readv_borrowed_file(file, chunks))
        })
        .await
        .map_err(std::io::Error::other)?
    }

    #[cfg(target_os = "wasi")]
    {
        use std::io::IoSliceMut;
        let Some(mut file_handle) = vm.file_handles().get_mut(&fd).await else {
            if let Some(stream) = StdioStream::from_fd(fd) {
                return stdio::readv(vm, stream, chunks).await;
            }
            return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"));
        };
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
        if vm.file_handles().get(&fd).await.is_none() {
            if let Some(stream) = StdioStream::from_fd(fd) {
                return stdio::readv(vm, stream, chunks).await;
            }
            return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"));
        }
        let _ = chunks;
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "file I/O not supported on this platform",
        ))
    }
}

pub(crate) async fn writev<V: VM + ?Sized>(
    vm: &V,
    fd: i64,
    chunks: Vec<Vec<u8>>,
) -> std::io::Result<usize> {
    #[cfg(not(target_family = "wasm"))]
    {
        let Some(mut file_handle) = vm.file_handles().get_mut(&fd).await else {
            if let Some(stream) = StdioStream::from_fd(fd) {
                return stdio::writev(vm, stream, chunks).await;
            }
            return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"));
        };
        if file_handle.mode != FileModeFlags::READ_ONLY {
            file_handle.file.flush().await?;
            file_handle
                .tokio_write_pending
                .store(false, Ordering::Release);
        }
        tokio::task::spawn_blocking(move || {
            use std::io::Write;
            positioned_file(&file_handle.file, |file| {
                let mut std_file: &std::fs::File = file;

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
        })
        .await
        .map_err(std::io::Error::other)?
    }

    #[cfg(target_os = "wasi")]
    {
        use std::io::IoSlice;
        let Some(mut file_handle) = vm.file_handles().get_mut(&fd).await else {
            if let Some(stream) = StdioStream::from_fd(fd) {
                return stdio::writev(vm, stream, chunks).await;
            }
            return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"));
        };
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
        if vm.file_handles().get(&fd).await.is_none() {
            if let Some(stream) = StdioStream::from_fd(fd) {
                return stdio::writev(vm, stream, chunks).await;
            }
            return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"));
        }
        let _ = chunks;
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "file I/O not supported on this platform",
        ))
    }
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
        let result = std_file.seek_read(&mut buffer, offset);
        let restore = std_file.seek(SeekFrom::Start(saved_pos));
        let bytes_read = result?;
        restore?;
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
        let result = std_file.seek_write(&data, offset);
        let restore = std_file.seek(SeekFrom::Start(saved_pos));
        let bytes_written = result?;
        restore?;
        Ok(bytes_written)
    })
    .await
    .map_err(std::io::Error::other)?
}
