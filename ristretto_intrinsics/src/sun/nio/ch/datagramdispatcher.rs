use crate::bounds;
use crate::java::io::socketfiledescriptor::get_fd;
use crate::sun::nio::ch::iovec::parse_iovecs;
use crate::sun::nio::ch::socketdispatcher::{native_bytes, write_native_bytes};
#[cfg(not(target_os = "windows"))]
use ristretto_classfile::JAVA_21;
use ristretto_classfile::VersionSpecification::Any;
#[cfg(not(target_os = "windows"))]
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::InternalError;
use ristretto_types::Thread;
#[cfg(not(target_os = "windows"))]
use ristretto_types::handles::{SocketHandle, SocketType};
use ristretto_types::{Parameters, Result, VM};
use std::sync::Arc;

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "sun/nio/ch/DatagramDispatcher.dup0(Ljava/io/FileDescriptor;Ljava/io/FileDescriptor;)V",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn dup_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let target_fd_value = parameters.pop()?;
    let source_fd_value = parameters.pop()?;
    let source_fd = get_fd(&source_fd_value)?;
    let target_fd = get_fd(&target_fd_value)?;
    let vm = thread.vm()?;

    if !duplicate_socket(vm.as_ref(), source_fd, target_fd).await? {
        return Err(ristretto_types::JavaError::IoException(format!(
            "dup0: unknown socket {source_fd}"
        ))
        .into());
    }
    Ok(None)
}

/// Duplicate a managed NIO socket onto the existing Java descriptor. JDK 17
/// reaches this operation through `FileDispatcherImpl` during datagram repair.
#[cfg(target_family = "unix")]
pub(super) async fn duplicate_socket<V: VM>(
    vm: &V,
    source_fd: i32,
    target_fd: i32,
) -> Result<bool> {
    let mut sockets = vm.socket_handles().write().await;
    let Some(source) = sockets.get(&source_fd) else {
        return Ok(false);
    };
    if source_fd == target_fd {
        return Ok(true);
    }
    if target_fd < 0 {
        return Err(ristretto_types::JavaError::IoException(format!(
            "dup0: invalid target {target_fd}"
        ))
        .into());
    }
    let socket = source
        .socket_type
        .as_raw()
        .ok_or_else(|| InternalError("expected raw socket".to_string()))?;
    let cloned = socket
        .try_clone()
        .map_err(|error| ristretto_types::JavaError::IoException(format!("dup0: {error}")))?;
    let mut handle = SocketHandle::new(SocketType::Raw(cloned));
    handle.timeout = source.timeout;
    handle.is_ipv6 = source.is_ipv6;
    handle.is_unix = source.is_unix;
    handle.non_blocking = source.non_blocking;
    if let Some(previous) = sockets.insert(target_fd, handle) {
        previous.close();
    }
    Ok(true)
}

#[intrinsic_method(
    "sun/nio/ch/DatagramDispatcher.read0(Ljava/io/FileDescriptor;JI)I",
    Any
)]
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
    let (cloned_socket, non_blocking) = {
        let handle = vm
            .socket_handles()
            .get(&fd)
            .await
            .ok_or_else(|| InternalError(format!("Socket not found for fd {fd}")))?;
        let Some(socket) = handle.socket_type.as_raw() else {
            return Err(InternalError("expected raw socket".to_string()));
        };
        (
            socket
                .try_clone()
                .map_err(|e| InternalError(format!("read: clone: {e}")))?,
            handle.non_blocking,
        )
    };
    if !non_blocking {
        let status = super::socketdispatcher::wait_raw_socket(&thread, fd, false).await?;
        if status < 0 {
            return Ok(Some(Value::Int(i32::try_from(status)?)));
        }
    }

    let result = tokio::task::spawn_blocking(move || {
        super::datagramchannelimpl::receive_connected_datagram(&cloned_socket, count)
    })
    .await
    .map_err(|e| InternalError(format!("read: spawn: {e}")))?;

    let (n, data) = match result {
        Ok((n, data)) => (i32::try_from(n)?, data),
        Err(error) => {
            return Ok(Some(Value::Int(i32::try_from(
                super::datagramchannelimpl::datagram_io_status(&error)?,
            )?)));
        }
    };
    if n > 0 {
        write_native_bytes(
            vm.native_memory(),
            address,
            &data,
            "DatagramDispatcher.read0",
        )?;
    }
    Ok(Some(Value::Int(n)))
}

#[intrinsic_method(
    "sun/nio/ch/DatagramDispatcher.readv0(Ljava/io/FileDescriptor;JI)J",
    Any
)]
pub async fn readv_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let iov_count = parameters.pop_int()?;
    let iov_address = parameters.pop_long()?;
    let fd_value = parameters.pop()?;
    let fd = get_fd(&fd_value)?;

    let vm = thread.vm()?;
    let iov_entries = parse_iovecs(vm.native_memory(), iov_address, iov_count)?;
    let total_len = iov_entries.iter().try_fold(0usize, |total, (_, length)| {
        total
            .checked_add(*length)
            .ok_or_else(|| InternalError("iovec total length overflow".to_string()))
    })?;
    if total_len == 0 {
        return Ok(Some(Value::Long(0)));
    }

    let (cloned_socket, non_blocking) = {
        let handle = vm
            .socket_handles()
            .get(&fd)
            .await
            .ok_or_else(|| InternalError(format!("Socket not found for fd {fd}")))?;
        let Some(socket) = handle.socket_type.as_raw() else {
            return Err(InternalError("expected raw socket".to_string()));
        };
        (
            socket
                .try_clone()
                .map_err(|e| InternalError(format!("readv: clone: {e}")))?,
            handle.non_blocking,
        )
    };
    if !non_blocking {
        let status = super::socketdispatcher::wait_raw_socket(&thread, fd, false).await?;
        if status < 0 {
            return Ok(Some(Value::Long(status)));
        }
    }

    let result = tokio::task::spawn_blocking(move || {
        super::datagramchannelimpl::receive_connected_datagram(&cloned_socket, total_len)
    })
    .await
    .map_err(|e| InternalError(format!("readv: spawn: {e}")))?;

    let (n, data) = match result {
        Ok((n, data)) => (i64::try_from(n)?, data),
        Err(error) => {
            return Ok(Some(Value::Long(
                super::datagramchannelimpl::datagram_io_status(&error)?,
            )));
        }
    };
    if n > 0 {
        let mut offset = 0usize;
        let data_len = data.len();
        for (base, len) in &iov_entries {
            let to_copy = (*len).min(data_len.saturating_sub(offset));
            if to_copy > 0 {
                let bytes =
                    bounds::range(&data, offset..offset + to_copy, "DatagramDispatcher.readv0")?;
                write_native_bytes(
                    vm.native_memory(),
                    *base,
                    bytes,
                    "DatagramDispatcher.readv0",
                )?;
                offset += to_copy;
            }
            if offset >= data_len {
                break;
            }
        }
    }
    Ok(Some(Value::Long(n)))
}

#[intrinsic_method(
    "sun/nio/ch/DatagramDispatcher.write0(Ljava/io/FileDescriptor;JI)I",
    Any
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

    let vm = thread.vm()?;
    let data = native_bytes(
        vm.native_memory(),
        address,
        count,
        "DatagramDispatcher.write0",
    )?;

    let (cloned_socket, non_blocking) = {
        let handle = vm
            .socket_handles()
            .get(&fd)
            .await
            .ok_or_else(|| InternalError(format!("Socket not found for fd {fd}")))?;
        let Some(socket) = handle.socket_type.as_raw() else {
            return Err(InternalError("expected raw socket".to_string()));
        };
        (
            socket
                .try_clone()
                .map_err(|e| InternalError(format!("write: clone: {e}")))?,
            handle.non_blocking,
        )
    };
    if !non_blocking {
        let status = super::socketdispatcher::wait_raw_socket(&thread, fd, true).await?;
        if status < 0 {
            return Ok(Some(Value::Int(i32::try_from(status)?)));
        }
    }

    let result =
        tokio::task::spawn_blocking(move || std::io::Write::write(&mut &cloned_socket, &data))
            .await
            .map_err(|e| InternalError(format!("write: spawn: {e}")))?;

    match result {
        Ok(n) => Ok(Some(Value::Int(i32::try_from(n)?))),
        Err(error) => Ok(Some(Value::Int(i32::try_from(
            super::datagramchannelimpl::datagram_io_status(&error)?,
        )?))),
    }
}

#[intrinsic_method(
    "sun/nio/ch/DatagramDispatcher.writev0(Ljava/io/FileDescriptor;JI)J",
    Any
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
    let iov_entries = parse_iovecs(vm.native_memory(), iov_address, iov_count)?;
    let total_len = iov_entries.iter().try_fold(0usize, |total, (_, length)| {
        total
            .checked_add(*length)
            .ok_or_else(|| InternalError("iovec total length overflow".to_string()))
    })?;
    let mut data = Vec::new();
    data.try_reserve_exact(total_len)
        .map_err(|error| InternalError(format!("writev allocation failed: {error}")))?;
    for (base, length) in iov_entries {
        let chunk = native_bytes(
            vm.native_memory(),
            base,
            length,
            "DatagramDispatcher.writev0",
        )?;
        data.extend_from_slice(&chunk);
    }

    let (cloned_socket, non_blocking) = {
        let handle = vm
            .socket_handles()
            .get(&fd)
            .await
            .ok_or_else(|| InternalError(format!("Socket not found for fd {fd}")))?;
        let Some(socket) = handle.socket_type.as_raw() else {
            return Err(InternalError("expected raw socket".to_string()));
        };
        (
            socket
                .try_clone()
                .map_err(|e| InternalError(format!("writev: clone: {e}")))?,
            handle.non_blocking,
        )
    };
    if !non_blocking {
        let status = super::socketdispatcher::wait_raw_socket(&thread, fd, true).await?;
        if status < 0 {
            return Ok(Some(Value::Long(status)));
        }
    }

    let result =
        tokio::task::spawn_blocking(move || std::io::Write::write(&mut &cloned_socket, &data))
            .await
            .map_err(|e| InternalError(format!("writev: spawn: {e}")))?;

    match result {
        Ok(n) => Ok(Some(Value::Long(i64::try_from(n)?))),
        Err(error) => Ok(Some(Value::Long(
            super::datagramchannelimpl::datagram_io_status(&error)?,
        ))),
    }
}

#[cfg(all(test, target_family = "unix", not(target_family = "wasm")))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_dup_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = dup_0(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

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

    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_datagram_dispatcher_read_write_vectored_and_dup() -> Result<()> {
        use crate::java::io::socketfiledescriptor::set_fd;
        use socket2::{Domain, Protocol, SockAddr, Socket, Type};
        use std::net::{Ipv4Addr, SocketAddrV4};

        let (vm, thread) = crate::test::thread().await?;
        let s1 = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
        s1.bind(&SockAddr::from(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)))?;
        let a1 = s1.local_addr()?;
        let s2 = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
        s2.bind(&SockAddr::from(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)))?;
        let a2 = s2.local_addr()?;
        s1.connect(&a2)?;
        s2.connect(&a1)?;
        s2.set_nonblocking(true)?;

        let fd1 = vm.next_nio_fd();
        let fd2 = vm.next_nio_fd();
        let fd3 = vm.next_nio_fd();
        vm.socket_handles()
            .insert(fd1, SocketHandle::new(SocketType::Raw(s1)))
            .await?;
        let mut h2 = SocketHandle::new(SocketType::Raw(s2));
        h2.non_blocking = true;
        vm.socket_handles().insert(fd2, h2).await?;

        let fd1_obj = thread
            .object("java/io/FileDescriptor", "", &[] as &[Value])
            .await?;
        set_fd(&fd1_obj, fd1)?;
        let fd2_obj = thread
            .object("java/io/FileDescriptor", "", &[] as &[Value])
            .await?;
        set_fd(&fd2_obj, fd2)?;
        let fd3_obj = thread
            .object("java/io/FileDescriptor", "", &[] as &[Value])
            .await?;
        set_fd(&fd3_obj, fd3)?;
        let bad_fd_obj = thread
            .object("java/io/FileDescriptor", "", &[] as &[Value])
            .await?;
        set_fd(&bad_fd_obj, -1)?;
        let missing_fd_obj = thread
            .object("java/io/FileDescriptor", "", &[] as &[Value])
            .await?;
        set_fd(&missing_fd_obj, 999_999)?;

        // dup0: same fd, new target, overwrite existing target, invalid target, unknown source
        assert_eq!(
            dup_0(
                thread.clone(),
                Parameters::new(vec![fd1_obj.clone(), fd1_obj.clone()]),
            )
            .await?,
            None
        );
        assert_eq!(
            dup_0(
                thread.clone(),
                Parameters::new(vec![fd1_obj.clone(), fd3_obj.clone()]),
            )
            .await?,
            None
        );
        // Overwriting an existing target closes previous handle
        assert_eq!(
            dup_0(
                thread.clone(),
                Parameters::new(vec![fd1_obj.clone(), fd3_obj.clone()]),
            )
            .await?,
            None
        );
        assert!(
            dup_0(
                thread.clone(),
                Parameters::new(vec![fd1_obj.clone(), bad_fd_obj]),
            )
            .await
            .is_err()
        );
        assert!(
            dup_0(
                thread.clone(),
                Parameters::new(vec![missing_fd_obj, fd3_obj.clone()]),
            )
            .await
            .is_err()
        );

        let wbuf = vm.native_memory().allocate(32).expect("wbuf");
        let rbuf = vm.native_memory().allocate(32).expect("rbuf");
        vm.native_memory().write_bytes(wbuf, b"abcdef");

        // read_0 count == 0 returns 0; non-blocking empty returns IOS_UNAVAILABLE
        assert_eq!(
            read_0(
                thread.clone(),
                Parameters::new(vec![fd2_obj.clone(), Value::Long(rbuf), Value::Int(0)]),
            )
            .await?,
            Some(Value::Int(0))
        );
        assert_eq!(
            read_0(
                thread.clone(),
                Parameters::new(vec![fd2_obj.clone(), Value::Long(rbuf), Value::Int(16)]),
            )
            .await?,
            Some(Value::Int(crate::sun::nio::ch::IOS_UNAVAILABLE))
        );

        // write_0 + blocking read_0
        assert_eq!(
            write_0(
                thread.clone(),
                Parameters::new(vec![fd1_obj.clone(), Value::Long(wbuf), Value::Int(6)]),
            )
            .await?,
            Some(Value::Int(6))
        );
        vm.socket_handles()
            .get_mut(&fd2)
            .await
            .expect("fd2")
            .non_blocking = false;
        assert_eq!(
            read_0(
                thread.clone(),
                Parameters::new(vec![fd2_obj.clone(), Value::Long(rbuf), Value::Int(16)]),
            )
            .await?,
            Some(Value::Int(6))
        );
        assert_eq!(
            vm.native_memory().try_read_bytes(rbuf, 6),
            Some(b"abcdef".to_vec())
        );

        // writev_0 + readv_0 across two iovec buffers (plus zero-length readv_0)
        let part1 = vm.native_memory().allocate(8).expect("p1");
        let part2 = vm.native_memory().allocate(8).expect("p2");
        vm.native_memory().write_bytes(part1, b"123");
        vm.native_memory().write_bytes(part2, b"4567");
        let mut wiov_bytes = Vec::new();
        for word in [usize::try_from(part1)?, 3, usize::try_from(part2)?, 4] {
            wiov_bytes.extend_from_slice(&word.to_ne_bytes());
        }
        let wiov = vm.native_memory().allocate(wiov_bytes.len()).expect("wiov");
        vm.native_memory().write_bytes(wiov, &wiov_bytes);

        let r1 = vm.native_memory().allocate(8).expect("r1");
        let r2 = vm.native_memory().allocate(8).expect("r2");
        let mut riov_bytes = Vec::new();
        for word in [usize::try_from(r1)?, 2, usize::try_from(r2)?, 8] {
            riov_bytes.extend_from_slice(&word.to_ne_bytes());
        }
        let riov = vm.native_memory().allocate(riov_bytes.len()).expect("riov");
        vm.native_memory().write_bytes(riov, &riov_bytes);

        // Zero count readv returns 0
        assert_eq!(
            readv_0(
                thread.clone(),
                Parameters::new(vec![fd2_obj.clone(), Value::Long(riov), Value::Int(0)]),
            )
            .await?,
            Some(Value::Long(0))
        );

        assert_eq!(
            writev_0(
                thread.clone(),
                Parameters::new(vec![fd1_obj, Value::Long(wiov), Value::Int(2)]),
            )
            .await?,
            Some(Value::Long(7))
        );
        assert_eq!(
            readv_0(
                thread.clone(),
                Parameters::new(vec![fd2_obj.clone(), Value::Long(riov), Value::Int(2)]),
            )
            .await?,
            Some(Value::Long(7))
        );
        assert_eq!(
            vm.native_memory().try_read_bytes(r1, 2),
            Some(b"12".to_vec())
        );
        assert_eq!(
            vm.native_memory().try_read_bytes(r2, 5),
            Some(b"34567".to_vec())
        );

        // Non-blocking readv_0 empty -> IOS_UNAVAILABLE
        vm.socket_handles()
            .get_mut(&fd2)
            .await
            .expect("fd2")
            .non_blocking = true;
        assert_eq!(
            readv_0(
                thread.clone(),
                Parameters::new(vec![fd2_obj, Value::Long(riov), Value::Int(2)]),
            )
            .await?,
            Some(Value::Long(i64::from(crate::sun::nio::ch::IOS_UNAVAILABLE)))
        );

        // Error paths: missing fd & non-raw socket (TcpListener) across dup_0, read_0, readv_0, write_0, writev_0
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let lfd = vm.next_nio_fd();
        vm.socket_handles()
            .insert(
                lfd,
                SocketHandle::new(SocketType::TcpListener(Arc::new(listener))),
            )
            .await?;
        let lfd_obj = thread
            .object("java/io/FileDescriptor", "", &[] as &[Value])
            .await?;
        set_fd(&lfd_obj, lfd)?;
        let miss_obj = thread
            .object("java/io/FileDescriptor", "", &[] as &[Value])
            .await?;
        set_fd(&miss_obj, 999_888)?;
        for fobj in [miss_obj, lfd_obj] {
            assert!(
                dup_0(
                    thread.clone(),
                    Parameters::new(vec![fobj.clone(), fd3_obj.clone()])
                )
                .await
                .is_err()
            );
            assert!(
                read_0(
                    thread.clone(),
                    Parameters::new(vec![fobj.clone(), Value::Long(rbuf), Value::Int(4)])
                )
                .await
                .is_err()
            );
            assert!(
                readv_0(
                    thread.clone(),
                    Parameters::new(vec![fobj.clone(), Value::Long(riov), Value::Int(1)])
                )
                .await
                .is_err()
            );
            assert!(
                write_0(
                    thread.clone(),
                    Parameters::new(vec![fobj.clone(), Value::Long(wbuf), Value::Int(4)])
                )
                .await
                .is_err()
            );
            assert!(
                writev_0(
                    thread.clone(),
                    Parameters::new(vec![fobj, Value::Long(wiov), Value::Int(1)])
                )
                .await
                .is_err()
            );
        }
        vm.socket_handles().remove(&lfd).await;

        // Unconnected UDP write_0 & writev_0 hit datagram_io_status error path
        let unconn = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
        let ufd = vm.next_nio_fd();
        vm.socket_handles()
            .insert(ufd, SocketHandle::new(SocketType::Raw(unconn)))
            .await?;
        let ufd_obj = thread
            .object("java/io/FileDescriptor", "", &[] as &[Value])
            .await?;
        set_fd(&ufd_obj, ufd)?;
        assert!(
            write_0(
                thread.clone(),
                Parameters::new(vec![ufd_obj.clone(), Value::Long(wbuf), Value::Int(4)])
            )
            .await
            .is_err()
        );
        assert!(
            writev_0(
                thread,
                Parameters::new(vec![ufd_obj, Value::Long(wiov), Value::Int(1)])
            )
            .await
            .is_err()
        );
        vm.socket_handles().remove(&ufd).await;

        for ptr in [wbuf, rbuf, part1, part2, wiov, r1, r2, riov] {
            vm.native_memory().free(ptr);
        }
        vm.socket_handles().remove(&fd1).await;
        vm.socket_handles().remove(&fd2).await;
        vm.socket_handles().remove(&fd3).await;
        Ok(())
    }
}
