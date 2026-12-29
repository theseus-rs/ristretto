#[cfg(target_os = "linux")]
use super::options::set_raw_socket_option;
use crate::java::io::socketfiledescriptor::{get_fd, set_fd};
use crate::net_helpers::{inet_socket_address, socket_from_type};
use crate::sun::nio::ch::socketdispatcher::socket_wait_interrupted;
use crate::sun::nio::ch::{IOS_INTERRUPTED, IOS_UNAVAILABLE};
use ristretto_classfile::JAVA_17;
use ristretto_classfile::VersionSpecification::{Any, GreaterThanOrEqual};
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::InternalError;
use ristretto_types::Thread;
use ristretto_types::handles::{SocketHandle, SocketType};
use ristretto_types::{Parameters, Result, VM};
use socket2::{Domain, Protocol, SockAddr, Socket, Type};
use std::net::Shutdown;
use std::sync::Arc;
use std::time::Duration;

pub(super) async fn finish_connect<V: VM>(vm: &V, fd: i32) -> Result<bool> {
    let ready = {
        let handle = vm
            .socket_handles()
            .get(&fd)
            .await
            .ok_or_else(|| InternalError(format!("socket not found for fd {fd}")))?;
        let Some(socket) = handle.socket_type.as_raw() else {
            return Ok(true);
        };
        if let Some(error) = socket
            .take_error()
            .map_err(|error| ristretto_types::JavaError::ConnectException(error.to_string()))?
        {
            return Err(ristretto_types::JavaError::ConnectException(error.to_string()).into());
        }
        socket.peer_addr().is_ok()
    };
    if !ready {
        return Ok(false);
    }

    let handle = vm
        .socket_handles()
        .remove(&fd)
        .await
        .ok_or_else(|| InternalError(format!("socket not found for fd {fd}")))?;
    let SocketHandle {
        socket_type,
        timeout,
        is_ipv6,
        is_unix,
        non_blocking,
        lifecycle,
    } = handle;
    let SocketType::Raw(socket) = socket_type else {
        vm.socket_handles()
            .insert(
                fd,
                SocketHandle {
                    socket_type,
                    timeout,
                    is_ipv6,
                    is_unix,
                    non_blocking,
                    lifecycle,
                },
            )
            .await?;
        return Ok(true);
    };
    if is_unix || socket.r#type().ok() != Some(Type::STREAM) {
        vm.socket_handles()
            .insert(
                fd,
                SocketHandle {
                    socket_type: SocketType::Raw(socket),
                    timeout,
                    is_ipv6,
                    is_unix,
                    non_blocking,
                    lifecycle,
                },
            )
            .await?;
        return Ok(true);
    }
    socket
        .set_nonblocking(true)
        .map_err(|error| InternalError(format!("connect: set_nonblocking: {error}")))?;
    let stream = tokio::net::TcpStream::from_std(socket.into())
        .map_err(|error| InternalError(format!("connect: from_std: {error}")))?;
    vm.socket_handles()
        .insert(
            fd,
            SocketHandle {
                socket_type: SocketType::TcpStream(Arc::new(stream)),
                timeout,
                is_ipv6,
                is_unix,
                non_blocking,
                lifecycle,
            },
        )
        .await?;
    Ok(true)
}

pub(crate) async fn check_connect<V: VM>(vm: &V, fd: i32, block: bool) -> Result<i32> {
    if finish_connect(vm, fd).await? {
        return Ok(1);
    }
    if !block {
        return Ok(-2);
    }
    loop {
        let Some(handle) = vm.socket_handles().get(&fd).await else {
            return Ok(IOS_INTERRUPTED);
        };
        #[cfg(unix)]
        let raw_fd = handle.socket_type.raw_fd();
        #[cfg(windows)]
        let raw_fd = usize::try_from(handle.socket_type.raw_socket()).unwrap_or(usize::MAX);
        drop(handle);
        let poll_result = tokio::task::spawn_blocking(move || {
            #[cfg(unix)]
            {
                let mut descriptor = libc::pollfd {
                    fd: raw_fd,
                    events: libc::POLLOUT,
                    revents: 0,
                };
                #[expect(unsafe_code)]
                // SAFETY: descriptor points to one live pollfd record.
                let result = unsafe { libc::poll(&raw mut descriptor, 1, 100) };
                if result == -1 {
                    Err(std::io::Error::last_os_error())
                } else {
                    Ok(result > 0)
                }
            }
            #[cfg(windows)]
            {
                let mut descriptor = windows_sys::Win32::Networking::WinSock::WSAPOLLFD {
                    fd: raw_fd,
                    events: windows_sys::Win32::Networking::WinSock::POLLOUT,
                    revents: 0,
                };
                #[expect(unsafe_code)]
                // SAFETY: descriptor points to one live WSAPOLLFD record.
                let result = unsafe {
                    windows_sys::Win32::Networking::WinSock::WSAPoll(&raw mut descriptor, 1, 100)
                };
                if result == -1 {
                    #[expect(unsafe_code)]
                    // SAFETY: WSAGetLastError has no pointer arguments.
                    let code =
                        unsafe { windows_sys::Win32::Networking::WinSock::WSAGetLastError() };
                    Err(std::io::Error::from_raw_os_error(code))
                } else {
                    Ok(result > 0)
                }
            }
        })
        .await
        .map_err(|error| InternalError(format!("connect poll task failed: {error}")))?;
        match poll_result {
            Ok(true) if finish_connect(vm, fd).await? => return Ok(1),
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {
                return Ok(IOS_INTERRUPTED);
            }
            Err(error) => {
                return Err(ristretto_types::JavaError::ConnectException(error.to_string()).into());
            }
        }
    }
}

fn accept_socket(socket: &Socket) -> std::io::Result<(Socket, SockAddr)> {
    loop {
        match socket.accept() {
            Err(error) if error.kind() == std::io::ErrorKind::ConnectionAborted => {}
            result => return result,
        }
    }
}

fn accept_status(error: &std::io::Error) -> Result<i32> {
    match error.kind() {
        std::io::ErrorKind::WouldBlock => Ok(IOS_UNAVAILABLE),
        std::io::ErrorKind::Interrupted => Ok(IOS_INTERRUPTED),
        _ => Err(ristretto_types::JavaError::SocketException(error.to_string()).into()),
    }
}

fn connect_pending(error: &std::io::Error) -> bool {
    if error.kind() == std::io::ErrorKind::WouldBlock {
        return true;
    }
    #[cfg(unix)]
    return error.raw_os_error() == Some(libc::EINPROGRESS);
    #[cfg(windows)]
    return error.raw_os_error() == Some(windows_sys::Win32::Networking::WinSock::WSAEINPROGRESS);
    #[cfg(not(any(unix, windows)))]
    false
}

#[cfg(windows)]
#[expect(unsafe_code)]
pub(crate) fn connect_windows_socket(
    socket: std::os::windows::io::RawSocket,
    address: &SockAddr,
) -> std::io::Result<()> {
    use windows_sys::Win32::Networking::WinSock::{SOCKET_ERROR, WSAGetLastError, connect};

    // SAFETY: address owns a fully initialized socket address for address.len() bytes, and the
    // raw socket remains owned by the VM handle table for the duration of this call.
    let result = unsafe {
        connect(
            usize::try_from(socket).unwrap_or(usize::MAX),
            address.as_ptr().cast(),
            address.len(),
        )
    };
    if result == SOCKET_ERROR {
        // SAFETY: WSAGetLastError has no pointer arguments.
        let code = unsafe { WSAGetLastError() };
        Err(std::io::Error::from_raw_os_error(code))
    } else {
        Ok(())
    }
}

fn is_windows_invalid_argument(error: &std::io::Error) -> bool {
    #[cfg(windows)]
    return error.raw_os_error() == Some(windows_sys::Win32::Networking::WinSock::WSAEINVAL);
    #[cfg(not(windows))]
    {
        let _ = error;
        false
    }
}

async fn inet_address_value<T: Thread + 'static>(
    thread: &Arc<T>,
    address: &SockAddr,
) -> Result<Value> {
    let vm = thread.vm()?;
    let (bytes, scope_id) = if let Some(address) = address.as_socket_ipv4() {
        (address.ip().octets().to_vec(), 0)
    } else if let Some(address) = address.as_socket_ipv6() {
        if let Some(mapped) = address.ip().to_ipv4_mapped() {
            (mapped.octets().to_vec(), 0)
        } else {
            (address.ip().octets().to_vec(), address.scope_id())
        }
    } else {
        (vec![0, 0, 0, 0], 0)
    };
    #[expect(clippy::cast_possible_wrap)]
    let bytes: Box<[i8]> = bytes.into_iter().map(|byte| byte as i8).collect();
    let bytes =
        Value::try_new_object_async(vm.garbage_collector(), Reference::ByteArray(bytes.into()))
            .await?;
    let result = if scope_id == 0 {
        thread
            .invoke(
                "java.net.InetAddress",
                "getByAddress(Ljava/lang/String;[B)Ljava/net/InetAddress;",
                &[Value::Object(None), bytes],
            )
            .await?
    } else {
        thread
            .invoke(
                "java.net.Inet6Address",
                "getByAddress(Ljava/lang/String;[BI)Ljava/net/Inet6Address;",
                &[
                    Value::Object(None),
                    bytes,
                    Value::Int(i32::try_from(scope_id).unwrap_or(i32::MAX)),
                ],
            )
            .await?
    };
    result.ok_or_else(|| InternalError("InetAddress.getByAddress returned null".to_string()))
}

#[intrinsic_method(
    "sun/nio/ch/Net.accept(Ljava/io/FileDescriptor;Ljava/io/FileDescriptor;[Ljava/net/InetSocketAddress;)I",
    GreaterThanOrEqual(JAVA_17)
)]
pub async fn accept<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let isas = parameters.pop()?;
    let new_fd_value = parameters.pop()?;
    let fd_value = parameters.pop()?;
    let vm = thread.vm()?;
    let fd = get_fd(&fd_value)?;

    let guard = vm
        .socket_handles()
        .get(&fd)
        .await
        .ok_or_else(|| InternalError(format!("socket not found for fd {fd}")))?;
    let is_ipv6 = guard.is_ipv6;

    let (stream, addr) = if let Some(listener) = guard.socket_type.as_tcp_listener()
        && !guard.non_blocking
    {
        let listener = listener.clone();
        drop(guard);
        loop {
            match tokio::time::timeout(Duration::from_millis(100), listener.accept()).await {
                Ok(Ok((stream, peer))) => break (stream, SockAddr::from(peer)),
                Ok(Err(error)) if error.kind() == std::io::ErrorKind::ConnectionAborted => {}
                Ok(Err(error)) => return Ok(Some(Value::Int(accept_status(&error)?))),
                Err(_) => {
                    if socket_wait_interrupted(&thread, fd).await? {
                        return Ok(Some(Value::Int(IOS_INTERRUPTED)));
                    }
                }
            }
        }
    } else {
        let accepted = if guard.non_blocking
            && matches!(
                &guard.socket_type,
                SocketType::TcpListener(_) | SocketType::Raw(_)
            ) {
            // Accept on the original nonblocking descriptor while the table keeps it alive.
            // A duplicated Winsock listener can block waiting for its first connection.
            let socket = socket_from_type(&guard.socket_type);
            let result = accept_socket(&socket);
            drop(guard);
            result
        } else {
            let socket = guard.socket_type.as_raw().ok_or_else(|| {
                InternalError("expected TcpListener or Raw socket for accept".to_string())
            })?;
            let cloned = socket
                .try_clone()
                .map_err(|e| InternalError(format!("accept: clone: {e}")))?;
            drop(guard);
            tokio::task::spawn_blocking(move || accept_socket(&cloned))
                .await
                .map_err(|e| InternalError(format!("accept: spawn: {e}")))?
        };
        let (socket, addr) = match accepted {
            Ok(accepted) => accepted,
            Err(error) => return Ok(Some(Value::Int(accept_status(&error)?))),
        };
        socket
            .set_nonblocking(true)
            .map_err(|e| InternalError(format!("accept: set_nonblocking: {e}")))?;
        let stream = tokio::net::TcpStream::from_std(socket.into())
            .map_err(|e| InternalError(format!("accept: from_std: {e}")))?;
        (stream, addr)
    };

    let new_fd = vm.next_nio_fd();
    set_fd(&new_fd_value, new_fd)?;
    let mut handle = SocketHandle::new(SocketType::TcpStream(Arc::new(stream)));
    handle.is_ipv6 = is_ipv6;
    vm.socket_handles().insert(new_fd, handle).await?;

    // Fill in isas[0] with the remote address as InetSocketAddress
    let port = addr.as_socket().map_or(0, |address| address.port());
    let inet_addr = inet_address_value(&thread, &addr).await?;
    let port_value = Value::Int(i32::from(port));
    let isa = thread
        .object(
            "java.net.InetSocketAddress",
            "Ljava/net/InetAddress;I",
            &[inet_addr, port_value],
        )
        .await?;
    // Store in isas[0]
    let mut guard = isas.as_reference_mut()?;
    if let ristretto_classloader::FlatReferenceMut::Array(object_array) = &mut *guard
        && !object_array.is_empty()
    {
        object_array.set(0, isa)?;
    }

    // The descriptor is returned through new_fd_value. The native status is
    // the number of accepted sockets, which is always one on success.
    Ok(Some(Value::Int(1)))
}

#[intrinsic_method(
    "sun/nio/ch/Net.available(Ljava/io/FileDescriptor;)I",
    GreaterThanOrEqual(JAVA_17)
)]
pub async fn available<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let fd_value = parameters.pop()?;
    let vm = thread.vm()?;
    let fd = get_fd(&fd_value)?;
    let handle = vm
        .socket_handles()
        .get(&fd)
        .await
        .ok_or_else(|| InternalError(format!("socket not found for fd {fd}")))?;
    #[cfg(unix)]
    let available = {
        let mut available = 0i32;
        #[expect(unsafe_code)]
        // SAFETY: available points to writable storage for FIONREAD.
        if unsafe {
            libc::ioctl(
                handle.socket_type.raw_fd(),
                libc::FIONREAD,
                &raw mut available,
            )
        } == -1
        {
            return Err(ristretto_types::JavaError::IoException(
                std::io::Error::last_os_error().to_string(),
            )
            .into());
        }
        available
    };
    #[cfg(windows)]
    let available = {
        let mut available = 0u32;
        #[expect(unsafe_code)]
        // SAFETY: available points to writable storage for FIONREAD.
        if unsafe {
            windows_sys::Win32::Networking::WinSock::ioctlsocket(
                usize::try_from(handle.socket_type.raw_socket()).unwrap_or(usize::MAX),
                windows_sys::Win32::Networking::WinSock::FIONREAD,
                &raw mut available,
            )
        } != 0
        {
            #[expect(unsafe_code)]
            // SAFETY: WSAGetLastError has no pointer arguments.
            let code = unsafe { windows_sys::Win32::Networking::WinSock::WSAGetLastError() };
            return Err(ristretto_types::JavaError::IoException(
                std::io::Error::from_raw_os_error(code).to_string(),
            )
            .into());
        }
        i32::try_from(available).unwrap_or(i32::MAX)
    };
    Ok(Some(Value::Int(available)))
}

#[intrinsic_method(
    "sun/nio/ch/Net.bind0(Ljava/io/FileDescriptor;ZZLjava/net/InetAddress;I)V",
    Any
)]
pub async fn bind_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let port = parameters.pop_int()?;
    let inet_addr_obj = parameters.pop()?;
    let _exclusive_bind = parameters.pop_bool()?;
    let prefer_ipv6 = parameters.pop_bool()?;
    let fd_value = parameters.pop()?;
    let vm = thread.vm()?;
    let fd = get_fd(&fd_value)?;
    let guard = vm
        .socket_handles()
        .get(&fd)
        .await
        .ok_or_else(|| InternalError(format!("socket not found for fd {fd}")))?;
    let Some(socket) = guard.socket_type.as_raw() else {
        return Err(InternalError("expected raw socket".to_string()));
    };
    #[expect(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
    let addr = inet_socket_address(&inet_addr_obj, prefer_ipv6, port as u16)?;
    if let Some(sock_addr) = addr.as_socket() {
        crate::sandbox::check_network_listen(vm.as_ref(), sock_addr.port())?;
    }
    if let Err(error) = socket.bind(&addr) {
        return Err(ristretto_types::JavaError::BindException(format!(
            "Net.bind0(addr={addr:?}): {error}"
        ))
        .into());
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/nio/ch/Net.connect0(ZLjava/io/FileDescriptor;Ljava/net/InetAddress;I)I",
    Any
)]
pub async fn connect_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let port = parameters.pop_int()?;
    let inet_addr_obj = parameters.pop()?;
    let fd_value = parameters.pop()?;
    let prefer_ipv6 = parameters.pop_bool()?;
    let vm = thread.vm()?;
    let fd = get_fd(&fd_value)?;
    #[expect(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
    let addr = inet_socket_address(&inet_addr_obj, prefer_ipv6, port as u16)?;
    if let Some(sock_addr) = addr.as_socket() {
        let host = sock_addr.ip().to_string();
        crate::sandbox::check_network_connect(vm.as_ref(), &host, sock_addr.port())?;
    }
    #[cfg(not(windows))]
    let (result, non_blocking) = {
        let handle = vm
            .socket_handles()
            .get(&fd)
            .await
            .ok_or_else(|| InternalError(format!("socket not found for fd {fd}")))?;
        let socket = handle
            .socket_type
            .as_raw()
            .ok_or_else(|| InternalError("expected raw socket for connect".to_string()))?;
        let non_blocking = handle.non_blocking;
        if !non_blocking {
            // NIO's blocking semantics are implemented around a non-blocking native
            // connect so that closing the channel can interrupt the operation. Configure
            // and connect the managed socket itself: connecting a duplicated Winsock
            // handle does not reliably propagate the pending connection on Windows ARM.
            socket.set_nonblocking(true).map_err(|error| {
                ristretto_types::JavaError::SocketException(format!(
                    "connect configure non-blocking: {error}"
                ))
            })?;
        }
        (socket.connect(&addr), non_blocking)
    };
    #[cfg(windows)]
    let (result, non_blocking) = {
        use std::os::windows::io::AsRawSocket;

        let handle = vm
            .socket_handles()
            .get(&fd)
            .await
            .ok_or_else(|| InternalError(format!("socket not found for fd {fd}")))?;
        let socket = handle
            .socket_type
            .as_raw()
            .ok_or_else(|| InternalError("expected raw socket for connect".to_string()))?;
        let raw_socket = socket.as_raw_socket();
        let non_blocking = handle.non_blocking;
        drop(handle);
        let result = if non_blocking {
            connect_windows_socket(raw_socket, &addr)
        } else {
            tokio::task::spawn_blocking(move || connect_windows_socket(raw_socket, &addr))
                .await
                .map_err(|error| InternalError(format!("connect task failed: {error}")))?
        };
        (result, non_blocking)
    };
    match result {
        Ok(()) => {
            if finish_connect(&*vm, fd).await? {
                Ok(Some(Value::Int(1)))
            } else if non_blocking {
                Ok(Some(Value::Int(IOS_UNAVAILABLE)))
            } else {
                Ok(Some(Value::Int(check_connect(&*vm, fd, true).await?)))
            }
        }
        Err(error) if connect_pending(&error) && non_blocking => {
            Ok(Some(Value::Int(IOS_UNAVAILABLE)))
        }
        Err(error) if connect_pending(&error) => {
            Ok(Some(Value::Int(check_connect(&*vm, fd, true).await?)))
        }
        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {
            if !non_blocking
                && let Some(handle) = vm.socket_handles().get(&fd).await
                && let Some(socket) = handle.socket_type.as_raw()
            {
                let _ = socket.set_nonblocking(false);
            }
            Ok(Some(Value::Int(IOS_INTERRUPTED)))
        }
        Err(error) => {
            if !non_blocking
                && let Some(handle) = vm.socket_handles().get(&fd).await
                && let Some(socket) = handle.socket_type.as_raw()
            {
                let _ = socket.set_nonblocking(false);
            }
            Err(ristretto_types::JavaError::ConnectException(error.to_string()).into())
        }
    }
}

#[intrinsic_method(
    "sun/nio/ch/Net.discardOOB(Ljava/io/FileDescriptor;)Z",
    GreaterThanOrEqual(JAVA_17)
)]
pub async fn discard_oob<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let fd_value = parameters.pop()?;
    let vm = thread.vm()?;
    let fd = get_fd(&fd_value)?;
    let handle = vm
        .socket_handles()
        .get(&fd)
        .await
        .ok_or_else(|| InternalError(format!("socket not found for fd {fd}")))?;
    let socket = socket_from_type(&handle.socket_type);
    let mut byte = [std::mem::MaybeUninit::<u8>::uninit(); 1];
    match socket.recv_out_of_band(&mut byte) {
        Ok(0) => Ok(Some(Value::from(false))),
        Ok(_) => Ok(Some(Value::from(true))),
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
            Ok(Some(Value::from(false)))
        }
        Err(error) => Err(ristretto_types::JavaError::IoException(error.to_string()).into()),
    }
}

#[intrinsic_method("sun/nio/ch/Net.listen(Ljava/io/FileDescriptor;I)V", Any)]
pub async fn listen<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let backlog = parameters.pop_int()?;
    let fd_value = parameters.pop()?;
    let vm = thread.vm()?;
    let fd = get_fd(&fd_value)?;

    // Remove raw socket, listen, then convert to TcpListener
    let raw_handle = vm
        .socket_handles()
        .remove(&fd)
        .await
        .ok_or_else(|| InternalError(format!("socket not found for fd {fd}")))?;
    let SocketHandle {
        socket_type,
        timeout,
        is_ipv6,
        is_unix,
        non_blocking,
        lifecycle,
    } = raw_handle;
    let SocketType::Raw(socket) = socket_type else {
        return Err(InternalError("expected raw socket for listen".to_string()));
    };

    if let Err(error) = socket.listen(backlog) {
        vm.socket_handles()
            .insert(
                fd,
                SocketHandle {
                    socket_type: SocketType::Raw(socket),
                    timeout,
                    is_ipv6,
                    is_unix,
                    non_blocking,
                    lifecycle,
                },
            )
            .await?;
        return Err(ristretto_types::JavaError::SocketException(error.to_string()).into());
    }

    if is_unix {
        socket
            .set_nonblocking(non_blocking)
            .map_err(|e| InternalError(format!("listen: set_nonblocking: {e}")))?;
        vm.socket_handles()
            .insert(
                fd,
                SocketHandle {
                    socket_type: SocketType::Raw(socket),
                    timeout,
                    is_ipv6,
                    is_unix,
                    non_blocking,
                    lifecycle,
                },
            )
            .await?;
        return Ok(None);
    }

    // Convert Internet stream sockets to a Tokio listener.
    socket
        .set_nonblocking(true)
        .map_err(|e| InternalError(format!("listen: set_nonblocking: {e}")))?;
    let std_listener: std::net::TcpListener = socket.into();
    let tokio_listener = tokio::net::TcpListener::from_std(std_listener)
        .map_err(|e| InternalError(format!("listen: from_std: {e}")))?;
    vm.socket_handles()
        .insert(
            fd,
            SocketHandle {
                socket_type: SocketType::TcpListener(Arc::new(tokio_listener)),
                timeout,
                is_ipv6,
                is_unix,
                non_blocking,
                lifecycle,
            },
        )
        .await?;

    Ok(None)
}

#[intrinsic_method(
    "sun/nio/ch/Net.localInetAddress(Ljava/io/FileDescriptor;)Ljava/net/InetAddress;",
    Any
)]
pub async fn local_inet_address<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let fd_value = parameters.pop()?;
    let vm = thread.vm()?;
    let fd = get_fd(&fd_value)?;
    let addr = {
        let guard = vm
            .socket_handles()
            .get(&fd)
            .await
            .ok_or_else(|| InternalError(format!("socket not found for fd {fd}")))?;
        let socket = socket_from_type(&guard.socket_type);
        socket
            .local_addr()
            .map_err(|error| ristretto_types::JavaError::SocketException(error.to_string()))?
    };
    Ok(Some(inet_address_value(&thread, &addr).await?))
}

#[intrinsic_method("sun/nio/ch/Net.localPort(Ljava/io/FileDescriptor;)I", Any)]
pub async fn local_port<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let fd_value = parameters.pop()?;
    let vm = thread.vm()?;
    let fd = get_fd(&fd_value)?;
    let guard = vm
        .socket_handles()
        .get(&fd)
        .await
        .ok_or_else(|| InternalError(format!("socket not found for fd {fd}")))?;
    let socket = socket_from_type(&guard.socket_type);
    let addr = match socket.local_addr() {
        Ok(a) => Some(a),
        // On Windows, getsockname() returns WSAEINVAL (10022) for unbound sockets.
        Err(error) if is_windows_invalid_argument(&error) => None,
        Err(error) => {
            return Err(ristretto_types::JavaError::SocketException(error.to_string()).into());
        }
    };
    let port = addr
        .as_ref()
        .and_then(SockAddr::as_socket)
        .map_or(0, |a: std::net::SocketAddr| i32::from(a.port()));
    Ok(Some(Value::Int(port)))
}

#[intrinsic_method(
    "sun/nio/ch/Net.remoteInetAddress(Ljava/io/FileDescriptor;)Ljava/net/InetAddress;",
    Any
)]
pub async fn remote_inet_address<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let fd_value = parameters.pop()?;
    let vm = thread.vm()?;
    let fd = get_fd(&fd_value)?;
    let addr = {
        let guard = vm
            .socket_handles()
            .get(&fd)
            .await
            .ok_or_else(|| InternalError(format!("socket not found for fd {fd}")))?;
        let socket = socket_from_type(&guard.socket_type);
        socket.peer_addr().map_err(|error: std::io::Error| {
            ristretto_types::JavaError::SocketException(error.to_string())
        })?
    };
    Ok(Some(inet_address_value(&thread, &addr).await?))
}

#[intrinsic_method("sun/nio/ch/Net.remotePort(Ljava/io/FileDescriptor;)I", Any)]
pub async fn remote_port<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let fd_value = parameters.pop()?;
    let vm = thread.vm()?;
    let fd = get_fd(&fd_value)?;
    let guard = vm
        .socket_handles()
        .get(&fd)
        .await
        .ok_or_else(|| InternalError(format!("socket not found for fd {fd}")))?;
    let socket = socket_from_type(&guard.socket_type);
    let addr = match socket.peer_addr() {
        Ok(address) => Some(address),
        Err(error) if is_windows_invalid_argument(&error) => None,
        Err(error) => {
            return Err(ristretto_types::JavaError::SocketException(error.to_string()).into());
        }
    };
    let port = addr
        .as_ref()
        .and_then(SockAddr::as_socket)
        .map_or(0, |a: std::net::SocketAddr| i32::from(a.port()));
    Ok(Some(Value::Int(port)))
}

#[intrinsic_method(
    "sun/nio/ch/Net.sendOOB(Ljava/io/FileDescriptor;B)I",
    GreaterThanOrEqual(JAVA_17)
)]
pub async fn send_oob<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let byte = parameters.pop_int()?.to_le_bytes()[0];
    let fd_value = parameters.pop()?;
    let vm = thread.vm()?;
    let fd = get_fd(&fd_value)?;
    let handle = vm
        .socket_handles()
        .get(&fd)
        .await
        .ok_or_else(|| InternalError(format!("socket not found for fd {fd}")))?;
    let socket = socket_from_type(&handle.socket_type);
    match socket.send_out_of_band(&[byte]) {
        Ok(count) => Ok(Some(Value::Int(i32::try_from(count)?))),
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => Ok(Some(Value::Int(-2))),
        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {
            Ok(Some(Value::Int(IOS_INTERRUPTED)))
        }
        Err(error) => Err(ristretto_types::JavaError::IoException(error.to_string()).into()),
    }
}

#[intrinsic_method("sun/nio/ch/Net.shutdown(Ljava/io/FileDescriptor;I)V", Any)]
pub async fn shutdown<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let how = parameters.pop_int()?;
    let fd_value = parameters.pop()?;
    let vm = thread.vm()?;
    let fd = get_fd(&fd_value)?;
    let guard = vm
        .socket_handles()
        .get(&fd)
        .await
        .ok_or_else(|| InternalError(format!("socket not found for fd {fd}")))?;
    let socket = socket_from_type(&guard.socket_type);
    let how = match how {
        0 => Shutdown::Read,
        1 => Shutdown::Write,
        _ => Shutdown::Both,
    };
    socket.shutdown(how).or_else(|e: std::io::Error| {
        if e.kind() == std::io::ErrorKind::NotConnected {
            Ok(())
        } else {
            Err(ristretto_types::JavaError::SocketException(e.to_string()))
        }
    })?;
    Ok(None)
}

#[intrinsic_method("sun/nio/ch/Net.socket0(ZZZZ)I", Any)]
pub async fn socket_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _fast_loopback = parameters.pop_bool()?;
    let reuse_addr = parameters.pop_bool()?;
    let stream = parameters.pop_bool()?;
    let prefer_ipv6 = parameters.pop_bool()?;
    let (sock_type, protocol) = if stream {
        (Type::STREAM, Some(Protocol::TCP))
    } else {
        (Type::DGRAM, Some(Protocol::UDP))
    };
    let domain = if prefer_ipv6 {
        Domain::IPV6
    } else {
        Domain::IPV4
    };
    let socket = Socket::new(domain, sock_type, protocol).map_err(|error| {
        ristretto_types::JavaError::SocketException(format!(
            "Net.socket0(domain={domain:?}): {error}"
        ))
    })?;
    if prefer_ipv6 {
        // Allow IPv4-mapped IPv6 addresses (dual-stack)
        #[cfg(unix)]
        socket.set_only_v6(false).map_err(|error| {
            ristretto_types::JavaError::SocketException(format!(
                "Unable to set IPV6_V6ONLY: {error}"
            ))
        })?;
        #[cfg(windows)]
        let _ = socket.set_only_v6(false);
    }
    if !stream {
        // Linux otherwise delivers packets for groups joined by other sockets
        // on the host. OpenJDK disables that behavior for NIO datagram sockets.
        #[cfg(target_os = "linux")]
        {
            if prefer_ipv6 {
                socket.set_multicast_hops_v6(1).map_err(|error| {
                    ristretto_types::JavaError::SocketException(format!(
                        "Unable to set IPV6_MULTICAST_HOPS: {error}"
                    ))
                })?;
            }
            let (level, option) = if prefer_ipv6 {
                (libc::IPPROTO_IPV6, libc::IPV6_MULTICAST_ALL)
            } else {
                (libc::IPPROTO_IP, libc::IP_MULTICAST_ALL)
            };
            if let Err(error) = set_raw_socket_option(&socket, level, option, 0)
                && error.raw_os_error() != Some(libc::ENOPROTOOPT)
            {
                return Err(ristretto_types::JavaError::SocketException(format!(
                    "Unable to set IP_MULTICAST_ALL: {error}"
                ))
                .into());
            }
        }
    }
    if reuse_addr {
        // On Windows, OpenJDK uses SO_EXCLUSIVEADDRUSE rather than SO_REUSEADDR; the latter
        // would allow another process to steal the port. Skip the option entirely; the
        // default Windows behavior already yields exclusive bind semantics for TCP.
        #[cfg(not(target_os = "windows"))]
        socket.set_reuse_address(true).map_err(|error| {
            ristretto_types::JavaError::SocketException(format!(
                "Unable to set SO_REUSEADDR: {error}"
            ))
        })?;
    }
    let vm = thread.vm()?;
    let fd = vm.next_nio_fd();
    let mut handle = SocketHandle::new(SocketType::Raw(socket));
    if prefer_ipv6 {
        handle.is_ipv6 = true;
    }
    vm.socket_handles().insert(fd, handle).await?;
    Ok(Some(Value::Int(fd)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn raw_listener_returns_the_accepted_peer_address_and_port() -> Result<()> {
        let (vm, thread) = crate::test::java17_thread().await?;
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let address = listener.local_addr()?;
        let listener_fd = vm.next_nio_fd();
        let mut handle = SocketHandle::new(SocketType::Raw(listener.into()));
        handle.non_blocking = true;
        vm.socket_handles().insert(listener_fd, handle).await?;
        let server = thread
            .object("java/io/FileDescriptor", "", &[] as &[Value])
            .await?;
        set_fd(&server, listener_fd)?;
        let accepted = thread
            .object("java/io/FileDescriptor", "", &[] as &[Value])
            .await?;
        let addresses = Value::new_object(
            vm.garbage_collector(),
            Reference::try_from((
                thread.class("[Ljava/net/InetSocketAddress;").await?,
                vec![Value::Object(None)],
            ))?,
        );
        let arguments =
            || Parameters::new(vec![server.clone(), accepted.clone(), addresses.clone()]);
        // A blocking accept must fail the assertion without leaving the suite stuck.
        let (start_peer, wait_for_accept) = std::sync::mpsc::channel::<()>();
        let peer = tokio::task::spawn_blocking(move || {
            let deadline = Duration::from_secs(10);
            let _ = wait_for_accept.recv_timeout(deadline);
            std::net::TcpStream::connect_timeout(&address, deadline)
        });
        let empty = accept(thread.clone(), arguments()).await?;
        let _ = start_peer.send(());
        let peer = peer.await.expect("peer task completed")?;
        assert_eq!(empty, Some(Value::Int(IOS_UNAVAILABLE)));
        assert_eq!(
            accept(thread.clone(), arguments()).await?,
            Some(Value::Int(1))
        );
        let remote = peer.local_addr()?;
        let peer_port = Value::Int(i32::from(remote.port()));
        let args = || Parameters::new(vec![accepted.clone()]);
        assert_eq!(
            local_port(thread.clone(), args()).await?,
            Some(Value::Int(i32::from(address.port())))
        );
        assert_eq!(
            remote_port(thread.clone(), args()).await?,
            Some(peer_port.clone())
        );
        let inet = remote_inet_address(thread.clone(), args())
            .await?
            .expect("peer address");
        let endpoint = addresses
            .as_class_vec_ref()?
            .1
            .first()
            .expect("accepted address")
            .clone();
        assert_eq!(
            thread
                .try_invoke(
                    "java/net/InetSocketAddress",
                    "getPort()I",
                    std::slice::from_ref(&endpoint)
                )
                .await?,
            peer_port
        );
        let address_from_accept = thread
            .try_invoke(
                "java/net/InetSocketAddress",
                "getAddress()Ljava/net/InetAddress;",
                &[endpoint],
            )
            .await?;
        assert_eq!(
            thread
                .try_invoke(
                    "java/net/InetAddress",
                    "equals(Ljava/lang/Object;)Z",
                    &[inet, address_from_accept]
                )
                .await?,
            Value::from(true)
        );
        Ok(())
    }

    #[tokio::test]
    async fn scoped_ipv6_address_retains_the_interface_index() -> Result<()> {
        use std::net::{Ipv6Addr, SocketAddrV6};
        let (_vm, thread) = crate::test::java17_thread().await?;
        let address = Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1);
        let scoped = SockAddr::from(SocketAddrV6::new(address, 0, 0, 7));
        let inet = inet_address_value(&thread, &scoped).await?;
        assert_eq!(
            thread
                .try_invoke(
                    "java/net/Inet6Address",
                    "getScopeId()I",
                    std::slice::from_ref(&inet)
                )
                .await?,
            Value::Int(7)
        );
        let bytes = thread
            .try_invoke("java/net/Inet6Address", "getAddress()[B", &[inet])
            .await?;
        assert_eq!(
            &*bytes.as_byte_vec_ref()?,
            &address.octets().map(u8::cast_signed)
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_accept() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = accept(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_available() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = available(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_bind_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = bind_0(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_connect_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = connect_0(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_discard_oob() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = discard_oob(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_listen() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = listen(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_local_inet_address() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = local_inet_address(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_local_port() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = local_port(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_remote_inet_address() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = remote_inet_address(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_remote_port() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = remote_port(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_send_oob() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = send_oob(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_shutdown() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = shutdown(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_socket_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = socket_0(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[test]
    fn test_accept_status_and_connect_pending_helpers() -> Result<()> {
        assert_eq!(
            accept_status(&std::io::Error::from(std::io::ErrorKind::WouldBlock))?,
            IOS_UNAVAILABLE
        );
        assert_eq!(
            accept_status(&std::io::Error::from(std::io::ErrorKind::Interrupted))?,
            IOS_INTERRUPTED
        );
        assert!(accept_status(&std::io::Error::from(std::io::ErrorKind::Other)).is_err());
        assert!(connect_pending(&std::io::Error::from(
            std::io::ErrorKind::WouldBlock
        )));
        #[cfg(unix)]
        assert!(connect_pending(&std::io::Error::from_raw_os_error(
            libc::EINPROGRESS
        )));
        assert!(!connect_pending(&std::io::Error::from(
            std::io::ErrorKind::ConnectionRefused
        )));
        Ok(())
    }

    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_net_socket_full_tcp_udp_unix_lifecycle() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;

        // 1. Create IPv4 TCP, IPv6 TCP, IPv4 UDP, IPv6 UDP sockets via socket_0
        let tcp_server_fd = socket_0(
            thread.clone(),
            Parameters::new(vec![
                Value::from(false),
                Value::from(true),
                Value::from(true),
                Value::from(false),
            ]),
        )
        .await?
        .expect("tcp server fd")
        .as_i32()?;
        let tcp_client_fd = socket_0(
            thread.clone(),
            Parameters::new(vec![
                Value::from(true),
                Value::from(true),
                Value::from(false),
                Value::from(false),
            ]),
        )
        .await?
        .expect("tcp client fd")
        .as_i32()?;
        let udp4_fd = socket_0(
            thread.clone(),
            Parameters::new(vec![
                Value::from(false),
                Value::from(false),
                Value::from(true),
                Value::from(false),
            ]),
        )
        .await?
        .expect("udp4 fd")
        .as_i32()?;
        let udp6_fd = socket_0(
            thread.clone(),
            Parameters::new(vec![
                Value::from(true),
                Value::from(false),
                Value::from(true),
                Value::from(false),
            ]),
        )
        .await?
        .expect("udp6 fd")
        .as_i32()?;

        let make_fd = |fd: i32| {
            let thread = thread.clone();
            async move {
                let obj = thread
                    .object("java/io/FileDescriptor", "", &[] as &[Value])
                    .await?;
                set_fd(&obj, fd)?;
                Ok::<Value, ristretto_types::Error>(obj)
            }
        };
        let srv_fd_obj = make_fd(tcp_server_fd).await?;
        let cli_fd_obj = make_fd(tcp_client_fd).await?;
        let udp4_fd_obj = make_fd(udp4_fd).await?;
        let udp6_fd_obj = make_fd(udp6_fd).await?;

        let lo_bytes = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::ByteArray(vec![127i8, 0, 0, 1]),
        )
        .await?;
        let lo_inet = thread
            .try_invoke(
                "java/net/InetAddress",
                "getByAddress([B)Ljava/net/InetAddress;",
                &[lo_bytes],
            )
            .await?;

        // 2. bind_0 + local_inet_address + local_port + listen
        bind_0(
            thread.clone(),
            Parameters::new(vec![
                srv_fd_obj.clone(),
                Value::from(false),
                Value::from(false),
                lo_inet.clone(),
                Value::Int(0),
            ]),
        )
        .await?;
        let bound_port = local_port(thread.clone(), Parameters::new(vec![srv_fd_obj.clone()]))
            .await?
            .expect("port")
            .as_i32()?;
        assert!(bound_port > 0);
        let local_addr =
            local_inet_address(thread.clone(), Parameters::new(vec![srv_fd_obj.clone()]))
                .await?
                .expect("local inet");
        assert!(!local_addr.is_null());

        // Listening on UDP socket fails and restores handle
        assert!(
            listen(
                thread.clone(),
                Parameters::new(vec![udp4_fd_obj.clone(), Value::Int(5)]),
            )
            .await
            .is_err()
        );
        // Listen on TCP server converts Raw -> TcpListener
        listen(
            thread.clone(),
            Parameters::new(vec![srv_fd_obj.clone(), Value::Int(8)]),
        )
        .await?;

        // 3. Blocking accept on TcpListener concurrently with connect_0 from IPv6 dual-stack client
        let accepted_fd_obj = make_fd(-1).await?;
        let isas = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::try_from((
                thread.class("[Ljava/net/InetSocketAddress;").await?,
                vec![Value::Object(None)],
            ))?,
        )
        .await?;
        let accept_task = tokio::spawn({
            let thread = thread.clone();
            let srv = srv_fd_obj.clone();
            let acc = accepted_fd_obj.clone();
            let isas = isas.clone();
            async move { accept(thread, Parameters::new(vec![srv, acc, isas])).await }
        });
        let conn_res = connect_0(
            thread.clone(),
            Parameters::new(vec![
                Value::from(true),
                cli_fd_obj.clone(),
                lo_inet.clone(),
                Value::Int(bound_port),
            ]),
        )
        .await?;
        assert_eq!(conn_res, Some(Value::Int(1)));
        let acc_res = accept_task.await.expect("accept join")?;
        assert_eq!(acc_res, Some(Value::Int(1)));
        let accepted_fd = get_fd(&accepted_fd_obj)?;

        // 4. available, send_oob, discard_oob, remote_inet_address, remote_port, shutdown
        let avail0 = available(
            thread.clone(),
            Parameters::new(vec![accepted_fd_obj.clone()]),
        )
        .await?
        .expect("avail0")
        .as_i32()?;
        assert_eq!(avail0, 0);

        let sent_oob = send_oob(
            thread.clone(),
            Parameters::new(vec![cli_fd_obj.clone(), Value::Int(0x41)]),
        )
        .await?
        .expect("send_oob")
        .as_i32()?;
        assert_eq!(sent_oob, 1);

        // Give kernel a brief moment to deliver loopback OOB byte, then discard
        tokio::time::sleep(Duration::from_millis(10)).await;
        let _ = discard_oob(
            thread.clone(),
            Parameters::new(vec![accepted_fd_obj.clone()]),
        )
        .await;
        let _ = discard_oob(
            thread.clone(),
            Parameters::new(vec![accepted_fd_obj.clone()]),
        )
        .await;

        let r_addr = remote_inet_address(thread.clone(), Parameters::new(vec![cli_fd_obj.clone()]))
            .await?
            .expect("r_addr");
        assert!(!r_addr.is_null());
        let r_port = remote_port(thread.clone(), Parameters::new(vec![cli_fd_obj.clone()]))
            .await?
            .expect("r_port")
            .as_i32()?;
        assert_eq!(r_port, bound_port);

        // finish_connect on already-upgraded TcpStream returns Ok(true)
        assert!(finish_connect(vm.as_ref(), tcp_client_fd).await?);
        assert_eq!(check_connect(vm.as_ref(), tcp_client_fd, false).await?, 1);

        // Shutdown Read(0), Write(1), Both(2), plus NotConnected on udp4
        shutdown(
            thread.clone(),
            Parameters::new(vec![cli_fd_obj.clone(), Value::Int(0)]),
        )
        .await?;
        shutdown(
            thread.clone(),
            Parameters::new(vec![cli_fd_obj.clone(), Value::Int(1)]),
        )
        .await?;
        shutdown(
            thread.clone(),
            Parameters::new(vec![accepted_fd_obj, Value::Int(2)]),
        )
        .await?;
        shutdown(
            thread.clone(),
            Parameters::new(vec![udp4_fd_obj.clone(), Value::Int(2)]),
        )
        .await?;

        // 5. Connect UDP socket (keeps Raw in finish_connect)
        bind_0(
            thread.clone(),
            Parameters::new(vec![
                udp4_fd_obj.clone(),
                Value::from(false),
                Value::from(false),
                lo_inet.clone(),
                Value::Int(0),
            ]),
        )
        .await?;
        let udp_port = local_port(thread.clone(), Parameters::new(vec![udp4_fd_obj.clone()]))
            .await?
            .expect("udp port")
            .as_i32()?;
        let udp_conn = connect_0(
            thread.clone(),
            Parameters::new(vec![
                Value::from(true),
                udp6_fd_obj.clone(),
                lo_inet.clone(),
                Value::Int(udp_port),
            ]),
        )
        .await?;
        assert_eq!(udp_conn, Some(Value::Int(1)));

        // 6. Non-blocking TCP connect and check_connect
        let nb_cli_fd = socket_0(
            thread.clone(),
            Parameters::new(vec![
                Value::from(false),
                Value::from(true),
                Value::from(false),
                Value::from(false),
            ]),
        )
        .await?
        .expect("nb cli")
        .as_i32()?;
        {
            let mut h = vm.socket_handles().get_mut(&nb_cli_fd).await.expect("h");
            h.non_blocking = true;
            h.socket_type.as_raw().expect("raw").set_nonblocking(true)?;
        }
        let nb_cli_obj = make_fd(nb_cli_fd).await?;
        let nb_res = connect_0(
            thread.clone(),
            Parameters::new(vec![
                Value::from(false),
                nb_cli_obj,
                lo_inet,
                Value::Int(bound_port),
            ]),
        )
        .await?
        .expect("nb res")
        .as_i32()?;
        assert!(nb_res == 1 || nb_res == IOS_UNAVAILABLE);
        assert_eq!(check_connect(vm.as_ref(), nb_cli_fd, true).await?, 1);

        // 7. Unix domain listener exercises is_unix branch in listen
        #[cfg(unix)]
        {
            let dir = tempfile::tempdir()?;
            let sock_path = dir.path().join("net_listen.sock");
            let unix_sock = Socket::new(Domain::UNIX, Type::STREAM, None)?;
            unix_sock.bind(&SockAddr::unix(&sock_path)?)?;
            let ufd = vm.next_nio_fd();
            let mut uh = SocketHandle::new(SocketType::Raw(unix_sock));
            uh.is_unix = true;
            vm.socket_handles().insert(ufd, uh).await?;
            let ufd_obj = make_fd(ufd).await?;
            listen(
                thread.clone(),
                Parameters::new(vec![ufd_obj, Value::Int(4)]),
            )
            .await?;
            vm.socket_handles().remove(&ufd).await;
        }

        // Listening a second time on a TcpListener hits the non-raw error branch
        assert!(
            listen(
                thread.clone(),
                Parameters::new(vec![srv_fd_obj, Value::Int(8)]),
            )
            .await
            .is_err()
        );

        for fd in [
            tcp_server_fd,
            tcp_client_fd,
            accepted_fd,
            udp4_fd,
            udp6_fd,
            nb_cli_fd,
        ] {
            vm.socket_handles().remove(&fd).await;
        }
        Ok(())
    }

    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_net_socket_error_paths_and_edge_cases() -> Result<()> {
        use crate::java::io::socketfiledescriptor::set_fd;
        use ristretto_classloader::Reference;
        use ristretto_types::handles::{SocketHandle, SocketType};

        let (vm, thread) = crate::test::java17_thread().await?;
        let make_fd = |fd: i32| {
            let thread = thread.clone();
            async move {
                let obj = thread
                    .object("java.io.FileDescriptor", "", &[] as &[Value])
                    .await?;
                set_fd(&obj, fd)?;
                Ok::<Value, ristretto_types::Error>(obj)
            }
        };

        // is_windows_invalid_argument helper
        assert!(!is_windows_invalid_argument(&std::io::Error::from(
            std::io::ErrorKind::InvalidInput
        )));

        // inet_address_value with non-IP (Unix) SockAddr -> fallback 0.0.0.0 (line 258)
        #[cfg(unix)]
        {
            let dir = tempfile::tempdir()?;
            let addr = SockAddr::unix(dir.path().join("fallback.sock"))?;
            let inet = inet_address_value(&thread, &addr).await?;
            assert!(!inet.is_null());
        }

        // Nonexistent fd error paths across finish_connect, accept, available, bind_0, connect_0,
        // is_oob_inline / recv_oob, listen, local/remote addr/port, send_oob, shutdown
        let missing_fd = 999_888;
        let missing_obj = make_fd(missing_fd).await?;
        let lo_bytes = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::from(vec![127i8, 0, 0, 1]),
        )
        .await?;
        let lo_inet = thread
            .try_invoke(
                "java.net.InetAddress",
                "getByAddress([B)Ljava/net/InetAddress;",
                &[lo_bytes],
            )
            .await?;
        let isa_arr = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::try_from((
                thread.class("[Ljava/net/InetSocketAddress;").await?,
                vec![Value::Object(None)],
            ))?,
        )
        .await?;
        let new_fd_obj = make_fd(-1).await?;

        assert!(finish_connect(vm.as_ref(), missing_fd).await.is_err());
        assert!(
            accept(
                thread.clone(),
                Parameters::new(vec![
                    missing_obj.clone(),
                    new_fd_obj.clone(),
                    isa_arr.clone()
                ]),
            )
            .await
            .is_err()
        );
        assert!(
            available(thread.clone(), Parameters::new(vec![missing_obj.clone()]))
                .await
                .is_err()
        );
        assert!(
            bind_0(
                thread.clone(),
                Parameters::new(vec![
                    missing_obj.clone(),
                    Value::from(false),
                    Value::from(false),
                    lo_inet.clone(),
                    Value::Int(0),
                ]),
            )
            .await
            .is_err()
        );
        assert!(
            connect_0(
                thread.clone(),
                Parameters::new(vec![
                    Value::from(false),
                    missing_obj.clone(),
                    lo_inet.clone(),
                    Value::Int(1),
                ]),
            )
            .await
            .is_err()
        );
        assert!(
            discard_oob(thread.clone(), Parameters::new(vec![missing_obj.clone()]))
                .await
                .is_err()
        );
        assert!(
            listen(
                thread.clone(),
                Parameters::new(vec![missing_obj.clone(), Value::Int(1)])
            )
            .await
            .is_err()
        );
        assert!(
            local_inet_address(thread.clone(), Parameters::new(vec![missing_obj.clone()]))
                .await
                .is_err()
        );
        assert!(
            local_port(thread.clone(), Parameters::new(vec![missing_obj.clone()]))
                .await
                .is_err()
        );
        assert!(
            remote_inet_address(thread.clone(), Parameters::new(vec![missing_obj.clone()]))
                .await
                .is_err()
        );
        assert!(
            remote_port(thread.clone(), Parameters::new(vec![missing_obj.clone()]))
                .await
                .is_err()
        );
        assert!(
            send_oob(
                thread.clone(),
                Parameters::new(vec![missing_obj.clone(), Value::Int(1)]),
            )
            .await
            .is_err()
        );
        assert!(
            shutdown(
                thread.clone(),
                Parameters::new(vec![missing_obj, Value::Int(0)]),
            )
            .await
            .is_err()
        );

        // finish_connect on already-upgraded TcpStream re-inserts and returns Ok(true) (lines 56-69)
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let srv_addr = listener.local_addr()?;
        let (cli_stream, (srv_stream, _)) =
            tokio::try_join!(tokio::net::TcpStream::connect(srv_addr), listener.accept())?;
        let sfd = vm.next_nio_fd();
        vm.socket_handles()
            .insert(
                sfd,
                SocketHandle::new(SocketType::TcpStream(Arc::new(cli_stream))),
            )
            .await?;
        let sfd_obj = make_fd(sfd).await?;
        assert!(finish_connect(vm.as_ref(), sfd).await?);
        // bind_0 & connect_0 on non-Raw socket return InternalError (lines 476, 522)
        assert!(
            bind_0(
                thread.clone(),
                Parameters::new(vec![
                    sfd_obj.clone(),
                    Value::from(false),
                    Value::from(false),
                    lo_inet.clone(),
                    Value::Int(0),
                ]),
            )
            .await
            .is_err()
        );
        assert!(
            connect_0(
                thread.clone(),
                Parameters::new(vec![
                    Value::from(false),
                    sfd_obj.clone(),
                    lo_inet.clone(),
                    Value::Int(i32::from(srv_addr.port())),
                ]),
            )
            .await
            .is_err()
        );
        // discard_oob with no OOB data -> Err(IoException) on Linux (EINVAL) or Ok(false) on WouldBlock
        let oob_res = discard_oob(thread.clone(), Parameters::new(vec![sfd_obj.clone()])).await;
        assert!(oob_res.is_err() || matches!(oob_res, Ok(Some(Value::Int(0)))));
        drop(srv_stream);
        vm.socket_handles().remove(&sfd).await;

        // Unconnected raw socket: remote_inet_address, remote_port, send_oob, check_connect(block=false)
        let raw_fd = socket_0(
            thread.clone(),
            Parameters::new(vec![
                Value::from(false),
                Value::from(true),
                Value::from(false),
                Value::from(false),
            ]),
        )
        .await?
        .expect("raw_fd")
        .as_i32()?;
        let raw_obj = make_fd(raw_fd).await?;
        assert!(
            remote_inet_address(thread.clone(), Parameters::new(vec![raw_obj.clone()]))
                .await
                .is_err()
        );
        assert!(
            remote_port(thread.clone(), Parameters::new(vec![raw_obj.clone()]))
                .await
                .is_err()
        );
        assert!(
            send_oob(
                thread.clone(),
                Parameters::new(vec![raw_obj.clone(), Value::Int(1)])
            )
            .await
            .is_err()
        );
        // check_connect(block=false) on unconnected raw socket returns -2 (lines 111-113)
        assert_eq!(check_connect(vm.as_ref(), raw_fd, false).await?, -2);
        // Double bind to occupied port without SO_REUSEADDR triggers BindException (lines 484-487)
        let occupy = std::net::TcpListener::bind("127.0.0.1:0")?;
        let occ_port = i32::from(occupy.local_addr()?.port());
        let bind_err = bind_0(
            thread.clone(),
            Parameters::new(vec![
                raw_obj.clone(),
                Value::from(false),
                Value::from(false),
                lo_inet.clone(),
                Value::Int(occ_port),
            ]),
        )
        .await;
        assert!(bind_err.is_err());
        drop(occupy);

        // Connect to closed port -> ConnectException (lines 588-595 or 34)
        let closed_listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let closed_port = i32::from(closed_listener.local_addr()?.port());
        drop(closed_listener);
        let conn_err = connect_0(
            thread.clone(),
            Parameters::new(vec![
                Value::from(false),
                raw_obj,
                lo_inet,
                Value::Int(closed_port),
            ]),
        )
        .await;
        assert!(conn_err.is_err());
        vm.socket_handles().remove(&raw_fd).await;

        // Raw listening socket accept path (lines 340-350)
        let raw_srv = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
        raw_srv.bind(&SockAddr::from(std::net::SocketAddr::from((
            std::net::Ipv4Addr::LOCALHOST,
            0,
        ))))?;
        raw_srv.listen(4)?;
        let raw_srv_addr = raw_srv.local_addr()?.as_socket().expect("sock");
        let raw_srv_fd = vm.next_nio_fd();
        vm.socket_handles()
            .insert(raw_srv_fd, SocketHandle::new(SocketType::Raw(raw_srv)))
            .await?;
        let raw_srv_obj = make_fd(raw_srv_fd).await?;
        let connector = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(10)).await;
            let _ = tokio::net::TcpStream::connect(raw_srv_addr).await;
        });
        let acc_res = accept(
            thread.clone(),
            Parameters::new(vec![raw_srv_obj, new_fd_obj, isa_arr]),
        )
        .await?;
        assert_eq!(acc_res, Some(Value::Int(1)));
        let _ = connector.await;
        vm.socket_handles().remove(&raw_srv_fd).await;

        // Accept on TcpListener interrupted via closing the socket handle (lines 321-323)
        let l2 = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let l2_fd = vm.next_nio_fd();
        vm.socket_handles()
            .insert(
                l2_fd,
                SocketHandle::new(SocketType::TcpListener(Arc::new(l2))),
            )
            .await?;
        let l2_obj = make_fd(l2_fd).await?;
        let vm_bg = vm.clone();
        let closer = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(120)).await;
            vm_bg.socket_handles().remove(&l2_fd).await;
        });
        let new_fd2 = make_fd(-1).await?;
        let isa_arr2 = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::try_from((
                thread.class("[Ljava/net/InetSocketAddress;").await?,
                vec![Value::Object(None)],
            ))?,
        )
        .await?;
        let interrupted = accept(thread, Parameters::new(vec![l2_obj, new_fd2, isa_arr2])).await?;
        assert_eq!(interrupted, Some(Value::Int(IOS_INTERRUPTED)));
        let _ = closer.await;
        Ok(())
    }
}
