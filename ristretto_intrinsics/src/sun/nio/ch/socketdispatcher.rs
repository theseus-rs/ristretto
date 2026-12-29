use super::iovec::parse_iovecs;
use crate::bounds;
use crate::java::io::socketfiledescriptor::get_fd;
use crate::sun::nio::fs::managed_files;
#[cfg(target_os = "windows")]
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
#[cfg(target_os = "windows")]
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classfile::{JAVA_17, JAVA_21};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::InternalError;
use ristretto_types::Thread;
use ristretto_types::native_memory::NativeMemory;
use ristretto_types::{Parameters, Result, VM};
use std::sync::Arc;
use std::time::Duration;

const SIGNAL_CHECK_INTERVAL: Duration = Duration::from_millis(100);

pub(super) async fn socket_wait_interrupted<T: Thread + 'static>(
    thread: &Arc<T>,
    fd: i32,
) -> Result<bool> {
    let vm = thread.vm()?;
    let closed = vm.socket_handles().get(&fd).await.is_none();
    #[cfg(unix)]
    if !closed {
        return super::nativethread::take_signal(thread.as_ref());
    }
    Ok(closed)
}

/// Waits for a raw socket without permanently occupying a blocking worker thread.
/// The bounded poll interval is also what lets `NativeThread.signal` and closing the
/// Java descriptor interrupt an otherwise blocking channel operation.
pub(super) async fn wait_raw_socket<T: Thread + 'static>(
    thread: &Arc<T>,
    fd: i32,
    write: bool,
) -> Result<i64> {
    loop {
        if socket_wait_interrupted(thread, fd).await? {
            return Ok(i64::from(super::IOS_INTERRUPTED));
        }
        let raw_socket = {
            let vm = thread.vm()?;
            let Some(handle) = vm.socket_handles().get(&fd).await else {
                return Ok(i64::from(super::IOS_INTERRUPTED));
            };
            #[cfg(unix)]
            let raw_socket = handle.socket_type.raw_fd();
            #[cfg(windows)]
            let raw_socket = handle.socket_type.raw_socket();
            raw_socket
        };
        let ready = tokio::task::spawn_blocking(move || {
            #[cfg(unix)]
            use libc::{POLLIN, POLLOUT};
            #[cfg(windows)]
            use windows_sys::Win32::Networking::WinSock::{POLLIN, POLLOUT};

            let events = if write { POLLOUT } else { POLLIN };
            super::net::poll::poll_once(
                raw_socket,
                events,
                i32::try_from(SIGNAL_CHECK_INTERVAL.as_millis()).unwrap_or(100),
            )
            .map(|ready| ready != 0)
        })
        .await
        .map_err(|error| InternalError(format!("socket poll task failed: {error}")))?;
        match ready {
            Ok(true) => return Ok(1),
            Ok(false) => {}
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {
                return Ok(i64::from(super::IOS_INTERRUPTED));
            }
            Err(error) => {
                return Err(ristretto_types::JavaError::IoException(format!(
                    "socket readiness failed: {error}"
                ))
                .into());
            }
        }
    }
}

pub(super) fn native_bytes(
    memory: &NativeMemory,
    address: i64,
    count: usize,
    operation: &str,
) -> Result<Vec<u8>> {
    if count == 0 {
        return Ok(Vec::new());
    }
    crate::foreign_memory::try_read_bytes(memory, address, count).ok_or_else(|| {
        InternalError(format!(
            "{operation}: invalid native memory range at {address} with length {count}"
        ))
    })
}

pub(super) fn write_native_bytes(
    memory: &NativeMemory,
    address: i64,
    data: &[u8],
    operation: &str,
) -> Result<()> {
    if data.is_empty() {
        return Ok(());
    }
    if crate::foreign_memory::try_write_bytes(memory, address, data) {
        Ok(())
    } else {
        Err(InternalError(format!(
            "{operation}: invalid native memory range at {address} with length {}",
            data.len()
        )))
    }
}

fn zeroed_buffer(count: usize, operation: &str) -> Result<Vec<u8>> {
    let mut buffer = Vec::new();
    buffer.try_reserve_exact(count).map_err(|error| {
        InternalError(format!("{operation}: buffer allocation failed: {error}"))
    })?;
    buffer.resize(count, 0);
    Ok(buffer)
}

fn socket_io_status(operation: &str, error: &std::io::Error) -> Result<i64> {
    match error.kind() {
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => {
            Ok(i64::from(super::IOS_UNAVAILABLE))
        }
        std::io::ErrorKind::Interrupted => Ok(i64::from(super::IOS_INTERRUPTED)),
        std::io::ErrorKind::ConnectionReset => Err(
            ristretto_types::JavaError::ConnectionResetException(format!("{operation}: {error}"))
                .into(),
        ),
        _ => Err(ristretto_types::JavaError::IoException(format!("{operation}: {error}")).into()),
    }
}

async fn read_file_descriptor<T: Thread>(
    thread: &T,
    vm: &T::Vm,
    fd: i32,
    address: i64,
    count: usize,
) -> Result<Option<Value>> {
    let mut buf = zeroed_buffer(count, "SocketDispatcher.read0")?;
    match super::channel_io(
        thread,
        i64::from(fd),
        managed_files::read(vm, i64::from(fd), &mut buf),
    )
    .await
    {
        Ok(0) if count > 0 => Ok(Some(Value::Int(-1))),
        Ok(n) => {
            if n > 0 {
                let bytes = bounds::range_to(&buf, ..n, "SocketDispatcher.read0")?;
                write_native_bytes(vm.native_memory(), address, bytes, "SocketDispatcher.read0")?;
            }
            Ok(Some(Value::Int(i32::try_from(n)?)))
        }
        Err(error) => Ok(Some(Value::Int(i32::try_from(socket_io_status(
            "SocketDispatcher.read0",
            &error,
        )?)?))),
    }
}

async fn readv_file_descriptor<T: Thread>(
    thread: &T,
    vm: &T::Vm,
    fd: i32,
    iov_entries: &[(i64, usize)],
) -> Result<Option<Value>> {
    let mut chunks = Vec::new();
    chunks
        .try_reserve_exact(iov_entries.len())
        .map_err(|error| InternalError(format!("readv buffer allocation failed: {error}")))?;
    for (_, length) in iov_entries {
        chunks.push(zeroed_buffer(*length, "SocketDispatcher.readv0")?);
    }
    if chunks.is_empty() {
        return Ok(Some(Value::Long(0)));
    }

    let (n, returned_chunks) = match super::channel_io(
        thread,
        i64::from(fd),
        managed_files::readv(vm, i64::from(fd), chunks),
    )
    .await
    {
        Ok(result) => result,
        Err(error) => {
            return Ok(Some(Value::Long(socket_io_status(
                "SocketDispatcher.readv0",
                &error,
            )?)));
        }
    };
    if n == 0 {
        return Ok(Some(Value::Long(-1)));
    }

    let mut remaining = n;
    let mut total = 0i64;
    for ((address, _length), chunk) in iov_entries.iter().zip(returned_chunks) {
        if remaining == 0 {
            break;
        }
        let chunk_len = remaining.min(chunk.len());
        if chunk_len > 0 {
            let bytes = bounds::range_to(&chunk, ..chunk_len, "SocketDispatcher.readv0")?;
            write_native_bytes(
                vm.native_memory(),
                *address,
                bytes,
                "SocketDispatcher.readv0",
            )?;
            total += i64::try_from(chunk_len)?;
            remaining -= chunk_len;
        }
    }
    Ok(Some(Value::Long(total)))
}

async fn write_file_descriptor<T: Thread, V: VM>(
    thread: &T,
    vm: &V,
    fd: i32,
    data: &[u8],
) -> Result<Option<Value>> {
    let n = match super::channel_io(
        thread,
        i64::from(fd),
        managed_files::write(vm, i64::from(fd), data),
    )
    .await
    {
        Ok(n) => n,
        Err(error) => {
            return Ok(Some(Value::Int(i32::try_from(socket_io_status(
                "SocketDispatcher.write0",
                &error,
            )?)?)));
        }
    };
    Ok(Some(Value::Int(i32::try_from(n)?)))
}

async fn writev_file_descriptor<T: Thread, V: VM>(
    thread: &T,
    vm: &V,
    fd: i32,
    data: &[u8],
) -> Result<Option<Value>> {
    if data.is_empty() {
        return Ok(Some(Value::Long(0)));
    }
    let n = match super::channel_io(
        thread,
        i64::from(fd),
        managed_files::write(vm, i64::from(fd), data),
    )
    .await
    {
        Ok(n) => n,
        Err(error) => {
            return Ok(Some(Value::Long(socket_io_status(
                "SocketDispatcher.writev0",
                &error,
            )?)));
        }
    };
    Ok(Some(Value::Long(i64::try_from(n)?)))
}

#[intrinsic_method(
    "sun/nio/ch/SocketDispatcher.read0(Ljava/io/FileDescriptor;JI)I",
    GreaterThanOrEqual(JAVA_17)
)]
#[expect(clippy::too_many_lines)]
pub async fn read_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let count = parameters.pop_int()?;
    let address = parameters.pop_long()?;
    let fd_value = parameters.pop()?;
    let fd = get_fd(&fd_value)?;
    let count = usize::try_from(count).map_err(|e| InternalError(e.to_string()))?;
    if count == 0 {
        return Ok(Some(Value::Int(0)));
    }

    let vm = thread.vm()?;
    let is_nonblocking = vm
        .socket_handles()
        .get(&fd)
        .await
        .is_some_and(|guard| guard.non_blocking);

    // For TcpStream: loop with try_read, dropping guard between retries to avoid deadlock
    loop {
        let Some(handle) = vm.socket_handles().get(&fd).await else {
            return read_file_descriptor(&*thread, &*vm, fd, address, count).await;
        };

        if let Some(stream) = handle.socket_type.as_tcp_stream() {
            let mut buf = zeroed_buffer(count, "SocketDispatcher.read0")?;
            match stream.try_read(&mut buf) {
                Ok(0) => return Ok(Some(Value::Int(-1))),
                Ok(n) => {
                    let bytes = bounds::range_to(&buf, ..n, "SocketDispatcher.read0")?;
                    write_native_bytes(
                        vm.native_memory(),
                        address,
                        bytes,
                        "SocketDispatcher.read0",
                    )?;
                    let n = i32::try_from(n).unwrap_or(i32::MAX);
                    return Ok(Some(Value::Int(n)));
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if is_nonblocking {
                        return Ok(Some(Value::Int(-2))); // IOS_UNAVAILABLE
                    }
                    // Clone Arc and drop guard before awaiting to avoid deadlock
                    let stream = stream.clone();
                    drop(handle);
                    match tokio::time::timeout(SIGNAL_CHECK_INTERVAL, stream.readable()).await {
                        Ok(Ok(())) => {}
                        Ok(Err(error)) => {
                            let status = socket_io_status("SocketDispatcher.read0", &error)?;
                            return Ok(Some(Value::Int(i32::try_from(status)?)));
                        }
                        Err(_) => {
                            if socket_wait_interrupted(&thread, fd).await? {
                                return Ok(Some(Value::Int(super::IOS_INTERRUPTED)));
                            }
                        }
                    }
                }
                Err(e) => {
                    let status = socket_io_status("SocketDispatcher.read0", &e)?;
                    return Ok(Some(Value::Int(i32::try_from(status)?)));
                }
            }
        } else if handle.socket_type.as_raw().is_some() {
            let handle = if is_nonblocking {
                handle
            } else {
                drop(handle);
                let status = wait_raw_socket(&thread, fd, false).await?;
                if status < 0 {
                    return Ok(Some(Value::Int(i32::try_from(status)?)));
                }
                let Some(handle) = vm.socket_handles().get(&fd).await else {
                    return Ok(Some(Value::Int(super::IOS_INTERRUPTED)));
                };
                handle
            };
            let mut socket = handle.socket_type.as_raw().ok_or_else(|| {
                InternalError("socket type changed while waiting to read".to_string())
            })?;
            let mut buf = zeroed_buffer(count, "SocketDispatcher.read0")?;
            match std::io::Read::read(&mut socket, &mut buf) {
                Ok(0) => return Ok(Some(Value::Int(-1))),
                Ok(n) => {
                    let bytes = bounds::range_to(&buf, ..n, "SocketDispatcher.read0")?;
                    write_native_bytes(
                        vm.native_memory(),
                        address,
                        bytes,
                        "SocketDispatcher.read0",
                    )?;
                    return Ok(Some(Value::Int(i32::try_from(n)?)));
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    if is_nonblocking {
                        return Ok(Some(Value::Int(super::IOS_UNAVAILABLE)));
                    }
                    drop(handle);
                }
                Err(error) => {
                    let status = socket_io_status("SocketDispatcher.read0", &error)?;
                    return Ok(Some(Value::Int(i32::try_from(status)?)));
                }
            }
        } else {
            return Err(InternalError(
                "expected TcpStream or Raw socket for read".to_string(),
            ));
        }
    }
}

#[intrinsic_method(
    "sun/nio/ch/SocketDispatcher.readv0(Ljava/io/FileDescriptor;JI)J",
    GreaterThanOrEqual(JAVA_17)
)]
#[expect(clippy::too_many_lines)]
pub async fn readv_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let iov_count = parameters.pop_int()?;
    let iov_address = parameters.pop_long()?;
    let fd_value = parameters.pop()?;
    let fd = get_fd(&fd_value)?;

    let vm = thread.vm()?;
    let is_nonblocking = vm
        .socket_handles()
        .get(&fd)
        .await
        .is_some_and(|guard| guard.non_blocking);
    let iov_entries = parse_iovecs(vm.native_memory(), iov_address, iov_count)?;
    let total_len = iov_entries.iter().try_fold(0usize, |total, (_, length)| {
        total
            .checked_add(*length)
            .ok_or_else(|| InternalError("iovec total length overflow".to_string()))
    })?;
    if total_len == 0 {
        return Ok(Some(Value::Long(0)));
    }

    // Loop with try_read, dropping guard between retries to avoid deadlock
    loop {
        let Some(handle) = vm.socket_handles().get(&fd).await else {
            return readv_file_descriptor(&*thread, &*vm, fd, &iov_entries).await;
        };

        if let Some(stream) = handle.socket_type.as_tcp_stream() {
            let mut buf = zeroed_buffer(total_len, "SocketDispatcher.readv0")?;
            match stream.try_read(&mut buf) {
                Ok(0) => return Ok(Some(Value::Long(-1))),
                #[expect(clippy::cast_possible_wrap)]
                Ok(n) => {
                    let mut offset = 0usize;
                    for (base, len) in &iov_entries {
                        let to_copy = (*len).min(n.saturating_sub(offset));
                        if to_copy > 0 {
                            let bytes = bounds::range(
                                &buf,
                                offset..offset + to_copy,
                                "SocketDispatcher.readv0",
                            )?;
                            write_native_bytes(
                                vm.native_memory(),
                                *base,
                                bytes,
                                "SocketDispatcher.readv0",
                            )?;
                            offset += to_copy;
                        }
                        if offset >= n {
                            break;
                        }
                    }
                    return Ok(Some(Value::Long(n as i64)));
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if is_nonblocking {
                        return Ok(Some(Value::Long(-2))); // IOS_UNAVAILABLE
                    }
                    let stream = stream.clone();
                    drop(handle);
                    match tokio::time::timeout(SIGNAL_CHECK_INTERVAL, stream.readable()).await {
                        Ok(Ok(())) => {}
                        Ok(Err(error)) => {
                            return Ok(Some(Value::Long(socket_io_status(
                                "SocketDispatcher.readv0",
                                &error,
                            )?)));
                        }
                        Err(_) => {
                            if socket_wait_interrupted(&thread, fd).await? {
                                return Ok(Some(Value::Long(i64::from(super::IOS_INTERRUPTED))));
                            }
                        }
                    }
                }
                Err(e) => {
                    return Ok(Some(Value::Long(socket_io_status(
                        "SocketDispatcher.readv0",
                        &e,
                    )?)));
                }
            }
        } else if handle.socket_type.as_raw().is_some() {
            let handle = if is_nonblocking {
                handle
            } else {
                drop(handle);
                let status = wait_raw_socket(&thread, fd, false).await?;
                if status < 0 {
                    return Ok(Some(Value::Long(status)));
                }
                let Some(handle) = vm.socket_handles().get(&fd).await else {
                    return Ok(Some(Value::Long(i64::from(super::IOS_INTERRUPTED))));
                };
                handle
            };
            let mut socket = handle.socket_type.as_raw().ok_or_else(|| {
                InternalError("socket type changed while waiting to readv".to_string())
            })?;
            let mut buf = zeroed_buffer(total_len, "SocketDispatcher.readv0")?;
            match std::io::Read::read(&mut socket, &mut buf) {
                Ok(0) => return Ok(Some(Value::Long(-1))),
                #[expect(clippy::cast_possible_wrap)]
                Ok(n) => {
                    let mut offset = 0usize;
                    for (base, len) in &iov_entries {
                        let to_copy = (*len).min(n.saturating_sub(offset));
                        if to_copy > 0 {
                            let bytes = bounds::range(
                                &buf,
                                offset..offset + to_copy,
                                "SocketDispatcher.readv0",
                            )?;
                            write_native_bytes(
                                vm.native_memory(),
                                *base,
                                bytes,
                                "SocketDispatcher.readv0",
                            )?;
                            offset += to_copy;
                        }
                        if offset >= n {
                            break;
                        }
                    }
                    return Ok(Some(Value::Long(n as i64)));
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    if is_nonblocking {
                        return Ok(Some(Value::Long(i64::from(super::IOS_UNAVAILABLE))));
                    }
                    drop(handle);
                }
                Err(error) => {
                    return Ok(Some(Value::Long(socket_io_status(
                        "SocketDispatcher.readv0",
                        &error,
                    )?)));
                }
            }
        } else {
            return Err(InternalError(
                "expected TcpStream or Raw socket for readv".to_string(),
            ));
        }
    }
}

#[intrinsic_method(
    "sun/nio/ch/SocketDispatcher.write0(Ljava/io/FileDescriptor;JI)I",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn write_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let count = parameters.pop_int()?;
    let address = parameters.pop_long()?;
    let fd_value = parameters.pop()?;
    let fd = get_fd(&fd_value)?;
    let count = usize::try_from(count).map_err(|e| InternalError(e.to_string()))?;
    if count == 0 {
        return Ok(Some(Value::Int(0)));
    }

    let vm = thread.vm()?;
    let is_nonblocking = vm
        .socket_handles()
        .get(&fd)
        .await
        .is_some_and(|guard| guard.non_blocking);
    let data = native_bytes(
        vm.native_memory(),
        address,
        super::write_size(i64::from(fd), count),
        "SocketDispatcher.write0",
    )?;

    // Loop with try_write, dropping guard between retries to avoid deadlock
    loop {
        let Some(handle) = vm.socket_handles().get(&fd).await else {
            return write_file_descriptor(&*thread, &*vm, fd, &data).await;
        };

        if let Some(stream) = handle.socket_type.as_tcp_stream() {
            match stream.try_write(&data) {
                Ok(n) => {
                    let n = i32::try_from(n).map_err(|e| InternalError(e.to_string()))?;
                    return Ok(Some(Value::Int(n)));
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if is_nonblocking {
                        return Ok(Some(Value::Int(-2))); // IOS_UNAVAILABLE
                    }
                    let stream = stream.clone();
                    drop(handle);
                    match tokio::time::timeout(SIGNAL_CHECK_INTERVAL, stream.writable()).await {
                        Ok(Ok(())) => {}
                        Ok(Err(error)) => {
                            let status = socket_io_status("SocketDispatcher.write0", &error)?;
                            return Ok(Some(Value::Int(i32::try_from(status)?)));
                        }
                        Err(_) => {
                            if socket_wait_interrupted(&thread, fd).await? {
                                return Ok(Some(Value::Int(super::IOS_INTERRUPTED)));
                            }
                        }
                    }
                }
                Err(e) => {
                    let status = socket_io_status("SocketDispatcher.write0", &e)?;
                    return Ok(Some(Value::Int(i32::try_from(status)?)));
                }
            }
        } else if handle.socket_type.as_raw().is_some() {
            let handle = if is_nonblocking {
                handle
            } else {
                drop(handle);
                let status = wait_raw_socket(&thread, fd, true).await?;
                if status < 0 {
                    return Ok(Some(Value::Int(i32::try_from(status)?)));
                }
                let Some(handle) = vm.socket_handles().get(&fd).await else {
                    return Ok(Some(Value::Int(super::IOS_INTERRUPTED)));
                };
                handle
            };
            let mut socket = handle.socket_type.as_raw().ok_or_else(|| {
                InternalError("socket type changed while waiting to write".to_string())
            })?;
            match std::io::Write::write(&mut socket, &data) {
                Ok(n) => return Ok(Some(Value::Int(i32::try_from(n)?))),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    if is_nonblocking {
                        return Ok(Some(Value::Int(super::IOS_UNAVAILABLE)));
                    }
                    drop(handle);
                }
                Err(error) => {
                    return Ok(Some(Value::Int(i32::try_from(socket_io_status(
                        "SocketDispatcher.write0",
                        &error,
                    )?)?)));
                }
            }
        } else {
            return Err(InternalError(
                "expected TcpStream or Raw socket for write".to_string(),
            ));
        }
    }
}

#[intrinsic_method(
    "sun/nio/ch/SocketDispatcher.writev0(Ljava/io/FileDescriptor;JI)J",
    GreaterThanOrEqual(JAVA_21)
)]
#[expect(
    clippy::too_many_lines,
    reason = "vectored write backends share argument and completion handling"
)]
pub async fn writev_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let iov_count = parameters.pop_int()?;
    let iov_address = parameters.pop_long()?;
    let fd_value = parameters.pop()?;
    let fd = get_fd(&fd_value)?;

    let vm = thread.vm()?;
    let is_nonblocking = vm
        .socket_handles()
        .get(&fd)
        .await
        .is_some_and(|guard| guard.non_blocking);
    let mut iov_entries = parse_iovecs(vm.native_memory(), iov_address, iov_count)?;
    super::limit_write_iovecs(i64::from(fd), &mut iov_entries);
    let total_len = iov_entries.iter().try_fold(0usize, |total, (_, length)| {
        total
            .checked_add(*length)
            .ok_or_else(|| InternalError("iovec total length overflow".to_string()))
    })?;
    if total_len == 0 {
        return Ok(Some(Value::Long(0)));
    }
    let mut data = Vec::new();
    data.try_reserve_exact(total_len)
        .map_err(|error| InternalError(format!("writev buffer allocation failed: {error}")))?;
    for (base, len) in &iov_entries {
        let chunk = native_bytes(vm.native_memory(), *base, *len, "SocketDispatcher.writev0")?;
        data.extend_from_slice(&chunk);
    }

    // Loop with try_write, dropping guard between retries to avoid deadlock
    loop {
        let Some(handle) = vm.socket_handles().get(&fd).await else {
            return writev_file_descriptor(&*thread, &*vm, fd, &data).await;
        };

        if let Some(stream) = handle.socket_type.as_tcp_stream() {
            match stream.try_write(&data) {
                #[expect(clippy::cast_possible_wrap)]
                Ok(n) => return Ok(Some(Value::Long(n as i64))),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if is_nonblocking {
                        return Ok(Some(Value::Long(-2))); // IOS_UNAVAILABLE
                    }
                    let stream = stream.clone();
                    drop(handle);
                    match tokio::time::timeout(SIGNAL_CHECK_INTERVAL, stream.writable()).await {
                        Ok(Ok(())) => {}
                        Ok(Err(error)) => {
                            return Ok(Some(Value::Long(socket_io_status(
                                "SocketDispatcher.writev0",
                                &error,
                            )?)));
                        }
                        Err(_) => {
                            if socket_wait_interrupted(&thread, fd).await? {
                                return Ok(Some(Value::Long(i64::from(super::IOS_INTERRUPTED))));
                            }
                        }
                    }
                }
                Err(e) => {
                    return Ok(Some(Value::Long(socket_io_status(
                        "SocketDispatcher.writev0",
                        &e,
                    )?)));
                }
            }
        } else if handle.socket_type.as_raw().is_some() {
            let handle = if is_nonblocking {
                handle
            } else {
                drop(handle);
                let status = wait_raw_socket(&thread, fd, true).await?;
                if status < 0 {
                    return Ok(Some(Value::Long(status)));
                }
                let Some(handle) = vm.socket_handles().get(&fd).await else {
                    return Ok(Some(Value::Long(i64::from(super::IOS_INTERRUPTED))));
                };
                handle
            };
            let mut socket = handle.socket_type.as_raw().ok_or_else(|| {
                InternalError("socket type changed while waiting to writev".to_string())
            })?;
            match std::io::Write::write(&mut socket, &data) {
                Ok(n) => return Ok(Some(Value::Long(i64::try_from(n)?))),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    if is_nonblocking {
                        return Ok(Some(Value::Long(i64::from(super::IOS_UNAVAILABLE))));
                    }
                    drop(handle);
                }
                Err(error) => {
                    return Ok(Some(Value::Long(socket_io_status(
                        "SocketDispatcher.writev0",
                        &error,
                    )?)));
                }
            }
        } else {
            return Err(InternalError(
                "expected TcpStream or Raw socket for writev".to_string(),
            ));
        }
    }
}

#[cfg(target_os = "windows")]
#[intrinsic_method("sun/nio/ch/SocketDispatcher.close0(I)V", GreaterThanOrEqual(JAVA_17))]
pub async fn close0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let fd = parameters.pop_int()?;
    let vm = thread.vm()?;
    vm.socket_handles().remove(&fd).await;
    Ok(None)
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "sun/nio/ch/SocketDispatcher.close0(Ljava/io/FileDescriptor;)V",
    LessThanOrEqual(JAVA_11)
)]
pub async fn close0_windows_le_v11<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let fd_value = parameters.pop()?;
    let fd = get_fd(&fd_value)?;
    let vm = thread.vm()?;
    vm.socket_handles().remove(&fd).await;
    Ok(None)
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "sun/nio/ch/SocketDispatcher.preClose0(Ljava/io/FileDescriptor;)V",
    LessThanOrEqual(JAVA_11)
)]
pub async fn pre_close0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let descriptor = Value::Object(parameters.pop_reference()?);
    if !descriptor.is_null() {
        let fd = get_fd(&descriptor)?;
        let vm = thread.vm()?;
        if let Some(handle) = vm.socket_handles().get(&fd).await {
            let socket = crate::net_helpers::socket_from_type(&handle.socket_type);
            // Selection keys can defer the final close. Send FIN now unless the
            // application's linger setting delegates the disconnect to close.
            if matches!(socket.linger(), Ok(None)) {
                let _ = socket.shutdown(std::net::Shutdown::Write);
            }
        }
    }
    Ok(None)
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "sun/nio/ch/SocketDispatcher.read0(Ljava/io/FileDescriptor;JI)I",
    LessThanOrEqual(JAVA_11)
)]
pub async fn read0_windows_le_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    read_0(thread, parameters).await
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "sun/nio/ch/SocketDispatcher.readv0(Ljava/io/FileDescriptor;JI)J",
    LessThanOrEqual(JAVA_11)
)]
pub async fn readv0_windows_le_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    readv_0(thread, parameters).await
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "sun/nio/ch/SocketDispatcher.write0(Ljava/io/FileDescriptor;JI)I",
    LessThanOrEqual(JAVA_17)
)]
pub async fn write0_windows_le_v17<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    write_0(thread, parameters).await
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "sun/nio/ch/SocketDispatcher.writev0(Ljava/io/FileDescriptor;JI)J",
    LessThanOrEqual(JAVA_17)
)]
pub async fn writev0_windows_le_v17<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    writev_0(thread, parameters).await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(not(target_family = "wasm"))]
    use ristretto_types::handles::FileHandle;
    #[cfg(not(target_family = "wasm"))]
    use std::io::SeekFrom;

    #[tokio::test]
    async fn test_read_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = read_0(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_readv_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = readv_0(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_write_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = write_0(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_writev_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = writev_0(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn raw_and_tokio_streams_scatter_and_gather_across_half_close() -> Result<()> {
        use crate::java::io::socketfiledescriptor::set_fd;
        use ristretto_types::handles::{SocketHandle, SocketType};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let (vm, thread) = crate::test::java17_thread().await?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        for raw in [false, true] {
            let (mut peer, (accepted, _)) = tokio::try_join!(
                tokio::net::TcpStream::connect(listener.local_addr()?),
                listener.accept()
            )?;
            let fd = vm.next_nio_fd();
            let socket = if raw {
                SocketType::Raw(accepted.into_std()?.into())
            } else {
                SocketType::TcpStream(Arc::new(accepted))
            };
            let mut handle = SocketHandle::new(socket);
            handle.non_blocking = true;
            vm.socket_handles().insert(fd, handle).await?;
            let descriptor = thread
                .object("java.io.FileDescriptor", "", &[] as &[Value])
                .await?;
            set_fd(&descriptor, fd)?;
            let memory = vm.native_memory();
            let data = memory.allocate(5).expect("data buffer");
            memory.write_bytes(data, b"[?:!]");
            let mut vector_bytes = Vec::new();
            for word in [
                0,
                0,
                usize::try_from(data + 1)?,
                1,
                usize::try_from(data + 3)?,
                1,
            ] {
                vector_bytes.extend_from_slice(&word.to_ne_bytes());
            }
            let vectors = memory.allocate(vector_bytes.len()).expect("vector table");
            memory.write_bytes(vectors, &vector_bytes);
            let args = |addr, count| {
                Parameters::new(vec![
                    descriptor.clone(),
                    Value::Long(addr),
                    Value::Int(count),
                ])
            };
            assert_eq!(
                read_0(thread.clone(), args(data + 1, 1)).await?,
                Some(Value::Int(super::super::IOS_UNAVAILABLE))
            );
            assert_eq!(
                readv_0(thread.clone(), args(vectors, 3)).await?,
                Some(Value::Long(i64::from(super::super::IOS_UNAVAILABLE)))
            );
            vm.socket_handles()
                .get_mut(&fd)
                .await
                .expect("registered stream")
                .non_blocking = false;

            tokio::time::timeout(Duration::from_secs(5), async {
                peer.write_all(b"qr").await?;
                assert_eq!(
                    readv_0(thread.clone(), args(vectors, 3)).await?,
                    Some(Value::Long(2))
                );
                assert_eq!(memory.read_bytes(data, 5), b"[q:r]");
                peer.write_all(b"a").await?;
                peer.shutdown().await?;
                assert_eq!(
                    read_0(thread.clone(), args(data + 1, 1)).await?,
                    Some(Value::Int(1))
                );
                assert_eq!(memory.read_bytes(data, 5), b"[a:r]");
                assert_eq!(
                    readv_0(thread.clone(), args(vectors, 3)).await?,
                    Some(Value::Long(-1))
                );
                assert_eq!(
                    read_0(thread.clone(), args(data + 1, 1)).await?,
                    Some(Value::Int(-1))
                );
                assert_eq!(
                    write_0(thread.clone(), args(data, 1)).await?,
                    Some(Value::Int(1))
                );
                assert_eq!(
                    writev_0(thread.clone(), args(vectors, 3)).await?,
                    Some(Value::Long(2))
                );
                let mut reply = [0; 3];
                peer.read_exact(&mut reply).await?;
                assert_eq!(&reply, b"[ar");
                Ok::<_, ristretto_types::Error>(())
            })
            .await
            .map_err(std::io::Error::other)??;
            vm.socket_handles().remove(&fd).await;
        }
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn test_file_descriptor_fallback_helpers() -> Result<()> {
        let (vm, thread) = crate::test::java17_thread().await?;
        let temp_file = tempfile::NamedTempFile::new()?;
        std::fs::write(temp_file.path(), b"abcdef")?;
        let file = tokio::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(temp_file.path())
            .await?;
        let fd = 4242;
        vm.file_handles()
            .insert(i64::from(fd), FileHandle::from((file, false)))
            .await?;

        let address = vm
            .native_memory()
            .allocate(6)
            .expect("native memory allocation");
        assert_eq!(
            read_file_descriptor(&*thread, &*vm, fd, address, 6).await?,
            Some(Value::Int(6))
        );
        assert_eq!(vm.native_memory().read_bytes(address, 6), b"abcdef");
        assert_eq!(
            read_file_descriptor(&*thread, &*vm, fd, address, 1).await?,
            Some(Value::Int(-1))
        );

        managed_files::seek(&*vm, i64::from(fd), SeekFrom::Start(0)).await?;
        let first = vm
            .native_memory()
            .allocate(2)
            .expect("native memory allocation");
        let second = vm
            .native_memory()
            .allocate(4)
            .expect("native memory allocation");
        let entries = [(first, 2), (second, 4)];
        assert_eq!(
            readv_file_descriptor(&*thread, &*vm, fd, &entries).await?,
            Some(Value::Long(6))
        );
        assert_eq!(vm.native_memory().read_bytes(first, 2), b"ab");
        assert_eq!(vm.native_memory().read_bytes(second, 4), b"cdef");
        assert_eq!(
            readv_file_descriptor(&*thread, &*vm, fd, &entries).await?,
            Some(Value::Long(-1))
        );
        assert_eq!(
            readv_file_descriptor(&*thread, &*vm, fd, &[]).await?,
            Some(Value::Long(0))
        );

        managed_files::seek(&*vm, i64::from(fd), SeekFrom::Start(0)).await?;
        assert_eq!(
            write_file_descriptor(&*thread, &*vm, fd, b"123").await?,
            Some(Value::Int(3))
        );
        assert_eq!(
            writev_file_descriptor(&*thread, &*vm, fd, b"45").await?,
            Some(Value::Long(2))
        );
        assert_eq!(
            writev_file_descriptor(&*thread, &*vm, fd, &[]).await?,
            Some(Value::Long(0))
        );

        assert!(
            read_file_descriptor(&*thread, &*vm, -1, address, 1)
                .await
                .is_err()
        );
        assert!(
            readv_file_descriptor(&*thread, &*vm, -1, &entries)
                .await
                .is_err()
        );
        assert!(
            write_file_descriptor(&*thread, &*vm, -1, b"x")
                .await
                .is_err()
        );
        assert!(
            writev_file_descriptor(&*thread, &*vm, -1, b"x")
                .await
                .is_err()
        );
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_socket_dispatcher_helpers_errors_and_interruption() -> Result<()> {
        use crate::java::io::socketfiledescriptor::set_fd;
        use ristretto_types::handles::{SocketHandle, SocketType};

        let (vm, thread) = crate::test::java17_thread().await?;
        let mem = vm.native_memory();

        // socket_io_status all error kinds
        assert_eq!(
            socket_io_status("op", &std::io::Error::from(std::io::ErrorKind::WouldBlock))?,
            i64::from(super::super::IOS_UNAVAILABLE)
        );
        assert_eq!(
            socket_io_status("op", &std::io::Error::from(std::io::ErrorKind::TimedOut))?,
            i64::from(super::super::IOS_UNAVAILABLE)
        );
        assert_eq!(
            socket_io_status("op", &std::io::Error::from(std::io::ErrorKind::Interrupted))?,
            i64::from(super::super::IOS_INTERRUPTED)
        );
        assert!(
            socket_io_status(
                "op",
                &std::io::Error::from(std::io::ErrorKind::ConnectionReset)
            )
            .is_err()
        );
        assert!(
            socket_io_status("op", &std::io::Error::from(std::io::ErrorKind::BrokenPipe)).is_err()
        );

        // native_bytes & write_native_bytes empty and invalid range
        assert_eq!(native_bytes(mem, 0, 0, "op")?, [] as [u8; 0]);
        assert!(native_bytes(mem, 0, 4, "op").is_err());
        write_native_bytes(mem, 0, &[], "op")?;
        assert!(write_native_bytes(mem, 0, b"abcd", "op").is_err());

        // Zero-length read_0, write_0, readv_0, writev_0 & wrong SocketType (TcpListener)
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let lfd = vm.next_nio_fd();
        vm.socket_handles()
            .insert(
                lfd,
                SocketHandle::new(SocketType::TcpListener(Arc::new(listener))),
            )
            .await?;
        let lfd_obj = thread
            .object("java.io.FileDescriptor", "", &[] as &[Value])
            .await?;
        set_fd(&lfd_obj, lfd)?;

        let buf = mem.allocate(8).expect("buf");
        mem.write_bytes(buf, b"12345678");
        let mut iov_bytes = Vec::new();
        for w in [usize::try_from(buf)?, 4usize] {
            iov_bytes.extend_from_slice(&w.to_ne_bytes());
        }
        let iov = mem.allocate(iov_bytes.len()).expect("iov");
        mem.write_bytes(iov, &iov_bytes);

        assert_eq!(
            read_0(
                thread.clone(),
                Parameters::new(vec![lfd_obj.clone(), Value::Long(buf), Value::Int(0)]),
            )
            .await?,
            Some(Value::Int(0))
        );
        assert_eq!(
            write_0(
                thread.clone(),
                Parameters::new(vec![lfd_obj.clone(), Value::Long(buf), Value::Int(0)]),
            )
            .await?,
            Some(Value::Int(0))
        );
        assert_eq!(
            readv_0(
                thread.clone(),
                Parameters::new(vec![lfd_obj.clone(), Value::Long(iov), Value::Int(0)]),
            )
            .await?,
            Some(Value::Long(0))
        );
        assert_eq!(
            writev_0(
                thread.clone(),
                Parameters::new(vec![lfd_obj.clone(), Value::Long(iov), Value::Int(0)]),
            )
            .await?,
            Some(Value::Long(0))
        );
        // Wrong SocketType -> InternalError on all 4 ops
        assert!(
            read_0(
                thread.clone(),
                Parameters::new(vec![lfd_obj.clone(), Value::Long(buf), Value::Int(4)]),
            )
            .await
            .is_err()
        );
        assert!(
            readv_0(
                thread.clone(),
                Parameters::new(vec![lfd_obj.clone(), Value::Long(iov), Value::Int(1)]),
            )
            .await
            .is_err()
        );
        assert!(
            write_0(
                thread.clone(),
                Parameters::new(vec![lfd_obj.clone(), Value::Long(buf), Value::Int(4)]),
            )
            .await
            .is_err()
        );
        assert!(
            writev_0(
                thread.clone(),
                Parameters::new(vec![lfd_obj, Value::Long(iov), Value::Int(1)]),
            )
            .await
            .is_err()
        );
        vm.socket_handles().remove(&lfd).await;

        // Public read_0 / readv_0 / write_0 / writev_0 fallback to managed_files when fd not in socket_handles
        let temp = tempfile::NamedTempFile::new_in(crate::properties::host_temp_dir())?;
        let file = tokio::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(temp.path())
            .await?;
        let ffd = vm.next_nio_fd();
        vm.file_handles()
            .insert(i64::from(ffd), FileHandle::from((file, false)))
            .await?;
        let ffd_obj = thread
            .object("java.io.FileDescriptor", "", &[] as &[Value])
            .await?;
        set_fd(&ffd_obj, ffd)?;
        assert_eq!(
            write_0(
                thread.clone(),
                Parameters::new(vec![ffd_obj.clone(), Value::Long(buf), Value::Int(4)]),
            )
            .await?,
            Some(Value::Int(4))
        );
        assert_eq!(
            writev_0(
                thread.clone(),
                Parameters::new(vec![ffd_obj.clone(), Value::Long(iov), Value::Int(1)]),
            )
            .await?,
            Some(Value::Long(4))
        );
        managed_files::seek(&*vm, i64::from(ffd), SeekFrom::Start(0)).await?;
        assert_eq!(
            read_0(
                thread.clone(),
                Parameters::new(vec![ffd_obj.clone(), Value::Long(buf), Value::Int(4)]),
            )
            .await?,
            Some(Value::Int(4))
        );
        assert_eq!(
            readv_0(
                thread.clone(),
                Parameters::new(vec![ffd_obj, Value::Long(iov), Value::Int(1)]),
            )
            .await?,
            Some(Value::Long(4))
        );
        managed_files::close(vm.file_handles(), i64::from(ffd)).await;

        // wait_raw_socket interrupted immediately when fd is not registered
        assert_eq!(
            wait_raw_socket(&thread, 98765, false).await?,
            i64::from(super::super::IOS_INTERRUPTED)
        );

        // Blocking TcpStream read_0 & readv_0 awaiting readable() after WouldBlock (lines 338-341, 479-480)
        // plus partial-fill readv_0 breaking out of iovec loop (line 218)
        let listener2 = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr2 = listener2.local_addr()?;
        let (cli2, (mut peer2, _)) =
            tokio::try_join!(tokio::net::TcpStream::connect(addr2), listener2.accept())?;
        let bfd = vm.next_nio_fd();
        vm.socket_handles()
            .insert(
                bfd,
                SocketHandle::new(SocketType::TcpStream(Arc::new(cli2))),
            )
            .await?;
        let bfd_obj = thread
            .object("java.io.FileDescriptor", "", &[] as &[Value])
            .await?;
        set_fd(&bfd_obj, bfd)?;

        let writer_task = tokio::spawn(async move {
            use tokio::io::AsyncWriteExt;
            tokio::time::sleep(Duration::from_millis(20)).await;
            let _ = peer2.write_all(b"hi").await;
            tokio::time::sleep(Duration::from_millis(20)).await;
            let _ = peer2.write_all(b"yo").await;
            peer2
        });
        assert_eq!(
            read_0(
                thread.clone(),
                Parameters::new(vec![bfd_obj.clone(), Value::Long(buf), Value::Int(4)]),
            )
            .await?,
            Some(Value::Int(2))
        );
        // 2-entry iovec where only 2 bytes arrive -> second iovec hits `if remaining == 0 { break }`
        let mut two_iov_bytes = Vec::new();
        for (base, len) in [
            (usize::try_from(buf)?, 4usize),
            (usize::try_from(buf)? + 4, 4usize),
        ] {
            two_iov_bytes.extend_from_slice(&base.to_ne_bytes());
            two_iov_bytes.extend_from_slice(&len.to_ne_bytes());
        }
        let two_iov = mem.allocate(two_iov_bytes.len()).expect("two_iov");
        mem.write_bytes(two_iov, &two_iov_bytes);
        assert_eq!(
            readv_0(
                thread.clone(),
                Parameters::new(vec![bfd_obj.clone(), Value::Long(two_iov), Value::Int(2)]),
            )
            .await?,
            Some(Value::Long(2))
        );
        let peer2 = writer_task.await.expect("writer");
        // Drop peer2 while keeping bfd open -> write after close triggers BrokenPipe/error path
        drop(peer2);
        // Interrupt blocking read_0 by removing handle after 120ms (lines 347-349)
        let listener3 = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr3 = listener3.local_addr()?;
        let (cli3, (_peer3, _)) =
            tokio::try_join!(tokio::net::TcpStream::connect(addr3), listener3.accept())?;
        let ifd = vm.next_nio_fd();
        vm.socket_handles()
            .insert(
                ifd,
                SocketHandle::new(SocketType::TcpStream(Arc::new(cli3))),
            )
            .await?;
        let intr_fd_obj = thread
            .object("java.io.FileDescriptor", "", &[] as &[Value])
            .await?;
        set_fd(&intr_fd_obj, ifd)?;
        let vm_bg = vm.clone();
        let remover = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(120)).await;
            vm_bg.socket_handles().remove(&ifd).await;
        });
        assert_eq!(
            read_0(
                thread.clone(),
                Parameters::new(vec![intr_fd_obj, Value::Long(buf), Value::Int(4)]),
            )
            .await?,
            Some(Value::Int(super::super::IOS_INTERRUPTED))
        );
        let _ = remover.await;
        vm.socket_handles().remove(&bfd).await;

        // Raw socketpair (non-blocking & blocking) covers Raw read_0/readv_0/write_0/writev_0 paths
        #[cfg(unix)]
        {
            use socket2::{Domain, Socket, Type};
            let (sock_a, mut sock_b) = Socket::pair(Domain::UNIX, Type::STREAM, None)?;
            sock_a.set_nonblocking(true)?;
            let rfd = vm.next_nio_fd();
            let mut rh = SocketHandle::new(SocketType::Raw(sock_a));
            rh.non_blocking = true;
            vm.socket_handles().insert(rfd, rh).await?;
            let rfd_obj = thread
                .object("java.io.FileDescriptor", "", &[] as &[Value])
                .await?;
            set_fd(&rfd_obj, rfd)?;

            // Non-blocking Raw read_0 & readv_0 -> IOS_UNAVAILABLE (-2)
            assert_eq!(
                read_0(
                    thread.clone(),
                    Parameters::new(vec![rfd_obj.clone(), Value::Long(buf), Value::Int(4)]),
                )
                .await?,
                Some(Value::Int(super::super::IOS_UNAVAILABLE))
            );
            assert_eq!(
                readv_0(
                    thread.clone(),
                    Parameters::new(vec![rfd_obj.clone(), Value::Long(iov), Value::Int(1)]),
                )
                .await?,
                Some(Value::Long(i64::from(super::super::IOS_UNAVAILABLE)))
            );
            // Non-blocking Raw write_0 & writev_0
            assert_eq!(
                write_0(
                    thread.clone(),
                    Parameters::new(vec![rfd_obj.clone(), Value::Long(buf), Value::Int(4)]),
                )
                .await?,
                Some(Value::Int(4))
            );
            assert_eq!(
                writev_0(
                    thread.clone(),
                    Parameters::new(vec![rfd_obj.clone(), Value::Long(iov), Value::Int(1)]),
                )
                .await?,
                Some(Value::Long(4))
            );

            // Switch Raw handle to blocking -> exercises wait_raw_socket for read_0, readv_0, write_0, writev_0
            {
                let mut h = vm.socket_handles().get_mut(&rfd).await.expect("raw");
                h.non_blocking = false;
            }
            let bg = tokio::spawn(async move {
                use std::io::Write;
                tokio::time::sleep(Duration::from_millis(15)).await;
                let _ = sock_b.write_all(b"ab");
                tokio::time::sleep(Duration::from_millis(15)).await;
                let _ = sock_b.write_all(b"cd");
                sock_b
            });
            assert_eq!(
                read_0(
                    thread.clone(),
                    Parameters::new(vec![rfd_obj.clone(), Value::Long(buf), Value::Int(2)]),
                )
                .await?,
                Some(Value::Int(2))
            );
            assert_eq!(
                readv_0(
                    thread.clone(),
                    Parameters::new(vec![rfd_obj.clone(), Value::Long(iov), Value::Int(1)]),
                )
                .await?,
                Some(Value::Long(2))
            );
            let sock_b = bg.await.expect("bg");
            assert_eq!(
                write_0(
                    thread.clone(),
                    Parameters::new(vec![rfd_obj.clone(), Value::Long(buf), Value::Int(2)]),
                )
                .await?,
                Some(Value::Int(2))
            );
            assert_eq!(
                writev_0(
                    thread.clone(),
                    Parameters::new(vec![rfd_obj.clone(), Value::Long(iov), Value::Int(1)]),
                )
                .await?,
                Some(Value::Long(4))
            );
            // Drop peer -> write on broken pipe hits error path in Raw write_0 & writev_0
            drop(sock_b);
            assert!(
                write_0(
                    thread.clone(),
                    Parameters::new(vec![rfd_obj.clone(), Value::Long(buf), Value::Int(2)]),
                )
                .await
                .is_err()
            );
            assert!(
                writev_0(
                    thread,
                    Parameters::new(vec![rfd_obj, Value::Long(iov), Value::Int(1)]),
                )
                .await
                .is_err()
            );
            vm.socket_handles().remove(&rfd).await;
        }
        mem.free(two_iov);
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_close0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = close0(thread, Parameters::new(vec![Value::Int(0)])).await;
        assert_eq!(result.expect("close0"), None);
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_close0_windows_le_v11() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result =
            close0_windows_le_v11(thread, Parameters::new(vec![Value::Object(None)])).await;
        assert!(result.is_err());
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_pre_close0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = pre_close0(thread, Parameters::new(vec![Value::Object(None)])).await;
        assert_eq!(result.expect("pre_close0"), None);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn test_registered_socket_pre_close() -> Result<()> {
        use crate::java::io::socketfiledescriptor::set_fd;
        use ristretto_types::handles::{SocketHandle, SocketType};
        use tokio::io::AsyncReadExt;

        let (vm, thread) = crate::test::thread().await?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        for (fd, linger) in [(41, None), (42, Some(Duration::from_secs(1)))] {
            let (client, (accepted, _)) = tokio::try_join!(
                tokio::net::TcpStream::connect(listener.local_addr()?),
                listener.accept()
            )?;
            let mut peer = client;
            let accepted = Arc::new(accepted);
            socket2::SockRef::from(accepted.as_ref()).set_linger(linger)?;
            vm.socket_handles()
                .insert(
                    fd,
                    SocketHandle::new(SocketType::TcpStream(accepted.clone())),
                )
                .await?;
            let descriptor = thread
                .object("java.io.FileDescriptor", "", &[] as &[Value])
                .await?;
            set_fd(&descriptor, fd)?;
            pre_close0(thread.clone(), Parameters::new(vec![descriptor])).await?;
            let mut byte = [0];
            if linger.is_some() {
                accepted.writable().await?;
                assert_eq!(accepted.try_write(b"L")?, 1);
                peer.read_exact(&mut byte).await?;
                assert_eq!(byte, *b"L");
            } else {
                let count = tokio::time::timeout(Duration::from_secs(5), peer.read(&mut byte))
                    .await
                    .map_err(std::io::Error::other)??;
                assert_eq!(count, 0);
            }
            assert!(vm.socket_handles().remove(&fd).await.is_some());
        }
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_read0_windows_le_v11() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = read0_windows_le_v11(
            thread,
            Parameters::new(vec![Value::Object(None), Value::Long(0), Value::Int(0)]),
        )
        .await;
        assert!(result.is_err());
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_readv0_windows_le_v11() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = readv0_windows_le_v11(
            thread,
            Parameters::new(vec![Value::Object(None), Value::Long(0), Value::Int(0)]),
        )
        .await;
        assert!(result.is_err());
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_write0_windows_le_v17() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = write0_windows_le_v17(
            thread,
            Parameters::new(vec![Value::Object(None), Value::Long(0), Value::Int(0)]),
        )
        .await;
        assert!(result.is_err());
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_writev0_windows_le_v17() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = writev0_windows_le_v17(
            thread,
            Parameters::new(vec![Value::Object(None), Value::Long(0), Value::Int(0)]),
        )
        .await;
        assert!(result.is_err());
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn test_native_bytes_foreign_host_buffer() -> Result<()> {
        let memory = NativeMemory::new();
        let mut foreign = *b"socket-foreign";
        let foreign_usize = foreign.as_mut_ptr().expose_provenance();
        let foreign_addr = i64::try_from(foreign_usize)?;

        // Denied when foreign access is disabled.
        assert!(native_bytes(&memory, foreign_addr, foreign.len(), "test").is_err());
        assert!(write_native_bytes(&memory, foreign_addr, b"0123456789abcd", "test").is_err());

        // Low/null addresses remain rejected even with foreign access enabled.
        memory.set_allow_foreign_host_access(true);
        assert!(native_bytes(&memory, 0, 4, "test").is_err());
        assert!(write_native_bytes(&memory, 16, b"test", "test").is_err());

        // Authorized foreign host buffer reads and writes real bytes.
        assert_eq!(
            native_bytes(&memory, foreign_addr, foreign.len(), "test")?,
            b"socket-foreign"
        );
        write_native_bytes(&memory, foreign_addr, b"updated-buffer", "test")?;
        assert_eq!(&foreign, b"updated-buffer");
        Ok(())
    }
}
