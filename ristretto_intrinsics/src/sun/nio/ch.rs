#[cfg(not(target_family = "wasm"))]
pub mod datagramchannelimpl;
#[cfg(not(target_family = "wasm"))]
pub mod datagramdispatcher;
#[cfg(target_os = "linux")]
pub mod epoll;
#[cfg(target_os = "linux")]
pub mod epollarraywrapper;
#[cfg(target_os = "linux")]
pub mod epollport;
#[cfg(target_os = "linux")]
pub mod eventfd;
pub mod filechannelimpl;
pub mod filedispatcherimpl;
pub mod filekey;
#[cfg(target_family = "unix")]
pub mod inheritedchannel;
#[cfg(target_os = "windows")]
pub mod iocp;
#[cfg(not(target_family = "wasm"))]
pub mod ioutil;
mod iovec;
#[cfg(target_os = "macos")]
pub mod kqueue;
#[cfg(target_os = "macos")]
pub mod kqueuearraywrapper;
#[cfg(target_os = "macos")]
pub mod kqueueport;
pub mod nativesocketaddress;
pub mod nativethread;
#[cfg(not(target_family = "wasm"))]
pub mod net;
#[cfg(target_family = "unix")]
pub mod pollarraywrapper;
#[cfg(target_family = "unix")]
pub mod pollselectorimpl;
#[cfg(target_family = "unix")]
mod posix;
pub mod sctp;
#[cfg(not(target_family = "wasm"))]
pub mod serversocketchannelimpl;
#[cfg(not(target_family = "wasm"))]
pub mod socketchannelimpl;
#[cfg(not(target_family = "wasm"))]
pub mod socketdispatcher;
#[cfg(target_family = "unix")]
pub mod unixasynchronousserversocketchannelimpl;
#[cfg(target_family = "unix")]
pub mod unixasynchronoussocketchannelimpl;
#[cfg(not(target_os = "windows"))]
pub mod unixdispatcher;
#[cfg(not(target_family = "wasm"))]
pub mod unixdomainsockets;
#[cfg(not(target_os = "windows"))]
pub mod unixfiledispatcherimpl;
#[cfg(target_os = "windows")]
pub mod wepoll;
#[cfg(target_os = "windows")]
pub mod windowsasynchronousfilechannelimpl;
#[cfg(target_os = "windows")]
pub mod windowsasynchronousserversocketchannelimpl;
#[cfg(target_os = "windows")]
pub mod windowsasynchronoussocketchannelimpl;
#[cfg(target_os = "windows")]
pub mod windowsselectorimpl;
#[cfg(target_os = "windows")]
pub mod windowsselectorimpl_subselector;

pub(crate) const IOS_INTERRUPTED: i32 = -3;
pub(crate) const IOS_UNAVAILABLE: i32 = -2;

#[cfg(target_os = "wasi")]
pub mod wasi_ioutil;

#[cfg(not(target_family = "wasm"))]
pub(crate) mod interruptible;

/// `FileChannel.close` and `Thread.interrupt` signal blocked I/O through `NativeThread`.
/// Return `IOStatus.INTERRUPTED` so Java can finish the close and choose the exception.
async fn channel_io<T: ristretto_types::Thread, R>(
    thread: &T,
    fd: i64,
    operation: impl Future<Output = std::io::Result<R>>,
) -> std::io::Result<R> {
    #[cfg(not(target_family = "wasm"))]
    if (0..=2).contains(&fd) {
        return interruptible::run(thread, operation, || false).await;
    }
    #[cfg(target_family = "wasm")]
    let _ = (thread, fd);
    operation.await
}

/// A native transfer may complete partially even for a `Long.MAX_VALUE` request.
fn transfer_buffer(count: i64) -> ristretto_types::Result<Vec<u8>> {
    let size = usize::try_from(count.min(1024 * 1024))?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(size).map_err(|_| {
        ristretto_types::JavaError::OutOfMemoryError("file transfer buffer".to_string())
    })?;
    bytes.resize(size, 0);
    Ok(bytes)
}

/// Limit copies from Java memory before allocating buffers for a channel that
/// may make only partial progress (for example a nonblocking standard pipe).
fn write_size(fd: i64, requested: usize) -> usize {
    if matches!(fd, 1 | 2) {
        requested.min(64 * 1024)
    } else {
        requested
    }
}

fn limit_write_iovecs(fd: i64, entries: &mut [(i64, usize)]) {
    let mut remaining = write_size(fd, usize::MAX);
    for (_, length) in entries {
        *length = (*length).min(remaining);
        remaining -= *length;
    }
}
