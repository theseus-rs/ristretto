use crate::java::io::socketfiledescriptor::get_fd;
use crate::net_helpers::{ipv4_from_java_int, ipv6_from_java_bytes, socket_from_type};
use crate::sun::nio::ch::IOS_UNAVAILABLE;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::InternalError;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result, VM};
#[cfg(target_os = "linux")]
use socket2::SockAddr;
use socket2::Socket;
use std::net::Ipv4Addr;
#[cfg(target_os = "linux")]
use std::net::{Ipv6Addr, SocketAddrV6};
use std::sync::Arc;

#[cfg(unix)]
#[repr(C)]
#[expect(clippy::struct_field_names)]
struct IpMreqSource {
    multi_address: libc::in_addr,
    interface_address: libc::in_addr,
    source_address: libc::in_addr,
}

#[cfg(unix)]
fn native_ipv4(address: Ipv4Addr) -> libc::in_addr {
    libc::in_addr {
        s_addr: u32::from_ne_bytes(address.octets()),
    }
}

#[cfg(all(unix, not(any(target_os = "dragonfly", target_os = "netbsd"))))]
#[expect(unsafe_code)]
fn change_source_block(
    socket: &Socket,
    block: bool,
    group: Ipv4Addr,
    interface: Ipv4Addr,
    source: Ipv4Addr,
) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    let request = IpMreqSource {
        multi_address: native_ipv4(group),
        interface_address: native_ipv4(interface),
        source_address: native_ipv4(source),
    };
    let option = if block {
        libc::IP_BLOCK_SOURCE
    } else {
        libc::IP_UNBLOCK_SOURCE
    };
    // SAFETY: request is a correctly laid out ip_mreq_source value.
    let result = unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            libc::IPPROTO_IP,
            option,
            std::ptr::from_ref(&request).cast(),
            libc::socklen_t::try_from(size_of::<IpMreqSource>()).unwrap_or_default(),
        )
    };
    if result == -1 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(any(target_os = "dragonfly", target_os = "netbsd"))]
fn change_source_block(
    socket: &Socket,
    block: bool,
    group: Ipv4Addr,
    interface: Ipv4Addr,
    source: Ipv4Addr,
) -> std::io::Result<()> {
    let _ = (socket, block, group, interface, source);
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "source-specific multicast is not supported on this platform",
    ))
}

#[cfg(windows)]
#[expect(unsafe_code)]
fn change_source_block(
    socket: &Socket,
    block: bool,
    group: Ipv4Addr,
    interface: Ipv4Addr,
    source: Ipv4Addr,
) -> std::io::Result<()> {
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::Networking::WinSock::{
        IN_ADDR, IN_ADDR_0, IP_BLOCK_SOURCE, IP_MREQ_SOURCE, IP_UNBLOCK_SOURCE, IPPROTO_IP,
        SOCKET_ERROR, WSAGetLastError, setsockopt,
    };

    let address = |address: Ipv4Addr| IN_ADDR {
        S_un: IN_ADDR_0 {
            S_addr: u32::from_ne_bytes(address.octets()),
        },
    };
    let request = IP_MREQ_SOURCE {
        imr_multiaddr: address(group),
        imr_sourceaddr: address(source),
        imr_interface: address(interface),
    };
    // SAFETY: request is a correctly laid out IP_MREQ_SOURCE value and remains valid for the
    // duration of setsockopt.
    let result = unsafe {
        setsockopt(
            usize::try_from(socket.as_raw_socket()).unwrap_or(usize::MAX),
            IPPROTO_IP,
            if block {
                IP_BLOCK_SOURCE
            } else {
                IP_UNBLOCK_SOURCE
            },
            std::ptr::from_ref(&request).cast(),
            i32::try_from(size_of::<IP_MREQ_SOURCE>()).unwrap_or(i32::MAX),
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

#[cfg(not(any(target_os = "dragonfly", target_os = "netbsd")))]
fn join_or_drop_source_v4(
    socket: &Socket,
    join: bool,
    source: Ipv4Addr,
    group: Ipv4Addr,
    interface: Ipv4Addr,
) -> std::io::Result<()> {
    if join {
        socket.join_ssm_v4(&source, &group, &interface)
    } else {
        socket.leave_ssm_v4(&source, &group, &interface)
    }
}

#[cfg(any(target_os = "dragonfly", target_os = "netbsd"))]
fn join_or_drop_source_v4(
    socket: &Socket,
    join: bool,
    source: Ipv4Addr,
    group: Ipv4Addr,
    interface: Ipv4Addr,
) -> std::io::Result<()> {
    let _ = (socket, join, source, group, interface);
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "source-specific multicast is not supported on this platform",
    ))
}

#[cfg(target_os = "linux")]
#[repr(C)]
struct GroupSourceRequest {
    interface: u32,
    group: libc::sockaddr_storage,
    source: libc::sockaddr_storage,
}

#[cfg(target_os = "linux")]
#[expect(unsafe_code)]
fn change_ipv6_source(
    socket: &Socket,
    option: i32,
    group: Ipv6Addr,
    interface: u32,
    source: Ipv6Addr,
) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    let group = SockAddr::from(SocketAddrV6::new(group, 0, 0, interface));
    let source = SockAddr::from(SocketAddrV6::new(source, 0, 0, interface));
    // SAFETY: sockaddr_storage is valid when zero initialized, and each SockAddr
    // is copied using its kernel-provided length into equally sized storage.
    let mut request: GroupSourceRequest = unsafe { std::mem::zeroed() };
    request.interface = interface;
    // SAFETY: `group` and `source` are valid `SockAddr` values whose lengths fit within
    // `libc::sockaddr_storage`, and they do not overlap with `request`.
    unsafe {
        std::ptr::copy_nonoverlapping(
            group.as_ptr().cast::<u8>(),
            std::ptr::from_mut(&mut request.group).cast::<u8>(),
            usize::try_from(group.len()).unwrap_or_default(),
        );
        std::ptr::copy_nonoverlapping(
            source.as_ptr().cast::<u8>(),
            std::ptr::from_mut(&mut request.source).cast::<u8>(),
            usize::try_from(source.len()).unwrap_or_default(),
        );
    }
    // SAFETY: request matches Linux's group_source_req ABI.
    let result = unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            libc::IPPROTO_IPV6,
            option,
            std::ptr::from_ref(&request).cast(),
            libc::socklen_t::try_from(size_of::<GroupSourceRequest>()).unwrap_or_default(),
        )
    };
    if result == -1 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn multicast_unsupported(error: &std::io::Error) -> bool {
    if error.kind() == std::io::ErrorKind::Unsupported {
        return true;
    }
    #[cfg(unix)]
    {
        matches!(
            error.raw_os_error(),
            Some(libc::ENOPROTOOPT | libc::EOPNOTSUPP)
        )
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Networking::WinSock::{WSAENOPROTOOPT, WSAEOPNOTSUPP};
        matches!(error.raw_os_error(), Some(WSAENOPROTOOPT | WSAEOPNOTSUPP))
    }
    #[cfg(not(any(unix, windows)))]
    {
        false
    }
}

fn multicast_status(result: std::io::Result<()>, unavailable_is_status: bool) -> Result<i32> {
    match result {
        Ok(()) => Ok(0),
        Err(error) if unavailable_is_status && multicast_unsupported(&error) => Ok(IOS_UNAVAILABLE),
        Err(error) => Err(ristretto_types::JavaError::SocketException(error.to_string()).into()),
    }
}

#[intrinsic_method("sun/nio/ch/Net.blockOrUnblock4(ZLjava/io/FileDescriptor;III)I", Any)]
pub async fn block_or_unblock_4<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let source = parameters.pop_int()?;
    let interf = parameters.pop_int()?;
    let group = parameters.pop_int()?;
    let fd_value = parameters.pop()?;
    let block = parameters.pop_int()?;
    let vm = thread.vm()?;
    let fd = get_fd(&fd_value)?;
    let handle = vm
        .socket_handles()
        .get(&fd)
        .await
        .ok_or_else(|| InternalError(format!("socket not found for fd {fd}")))?;
    let socket = socket_from_type(&handle.socket_type);
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    let _ = (source, interf, group, block, &socket);
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    let result = change_source_block(
        &socket,
        block != 0,
        ipv4_from_java_int(group),
        ipv4_from_java_int(interf),
        ipv4_from_java_int(source),
    );
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    let result = Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "IPv4 multicast source filtering is unavailable",
    ));
    Ok(Some(Value::Int(multicast_status(result, true)?)))
}

#[intrinsic_method("sun/nio/ch/Net.blockOrUnblock6(ZLjava/io/FileDescriptor;[BI[B)I", Any)]
pub async fn block_or_unblock_6<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let source = parameters.pop()?;
    let interf = parameters.pop_int()?;
    let group = parameters.pop()?;
    let fd_value = parameters.pop()?;
    let block = parameters.pop_int()?;
    let group = {
        let bytes = group.as_byte_vec_ref()?;
        ipv6_from_java_bytes(&bytes).ok_or_else(|| {
            InternalError("IPv6 multicast group must contain 16 bytes".to_string())
        })?
    };
    let source = {
        let bytes = source.as_byte_vec_ref()?;
        ipv6_from_java_bytes(&bytes).ok_or_else(|| {
            InternalError("IPv6 multicast source must contain 16 bytes".to_string())
        })?
    };
    let interface = u32::try_from(interf)
        .map_err(|_| InternalError("negative IPv6 interface index".to_string()))?;
    let vm = thread.vm()?;
    let fd = get_fd(&fd_value)?;
    let handle = vm
        .socket_handles()
        .get(&fd)
        .await
        .ok_or_else(|| InternalError(format!("socket not found for fd {fd}")))?;
    let socket = socket_from_type(&handle.socket_type);
    #[cfg(not(target_os = "linux"))]
    let _ = (group, source, interface, block, &socket);
    #[cfg(target_os = "linux")]
    let result = change_ipv6_source(
        &socket,
        if block != 0 {
            libc::MCAST_BLOCK_SOURCE
        } else {
            libc::MCAST_UNBLOCK_SOURCE
        },
        group,
        interface,
        source,
    );
    #[cfg(not(target_os = "linux"))]
    let result = Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "IPv6 multicast source filtering is unavailable",
    ));
    Ok(Some(Value::Int(multicast_status(result, true)?)))
}

#[intrinsic_method("sun/nio/ch/Net.canIPv6SocketJoinIPv4Group0()Z", Any)]
pub fn can_ipv6_socket_join_ipv4_group_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(cfg!(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "windows"
    )))))
}

#[intrinsic_method("sun/nio/ch/Net.canJoin6WithIPv4Group0()Z", Any)]
pub fn can_join_6_with_ipv4_group_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(cfg!(target_os = "macos"))))
}

#[intrinsic_method("sun/nio/ch/Net.getInterface4(Ljava/io/FileDescriptor;)I", Any)]
pub async fn get_interface_4<T: Thread + 'static>(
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
    let address = socket
        .multicast_if_v4()
        .map_err(|error| ristretto_types::JavaError::SocketException(error.to_string()))?;
    Ok(Some(Value::Int(i32::from_be_bytes(address.octets()))))
}

#[intrinsic_method("sun/nio/ch/Net.getInterface6(Ljava/io/FileDescriptor;)I", Any)]
pub async fn get_interface_6<T: Thread + 'static>(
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
    let index = socket
        .multicast_if_v6()
        .map_err(|error| ristretto_types::JavaError::SocketException(error.to_string()))?;
    Ok(Some(Value::Int(i32::try_from(index).unwrap_or(i32::MAX))))
}

#[intrinsic_method("sun/nio/ch/Net.joinOrDrop4(ZLjava/io/FileDescriptor;III)I", Any)]
pub async fn join_or_drop_4<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let source = parameters.pop_int()?;
    let interf = parameters.pop_int()?;
    let group = parameters.pop_int()?;
    let fd_value = parameters.pop()?;
    let join = parameters.pop_int()?;
    let vm = thread.vm()?;
    let fd = get_fd(&fd_value)?;
    let handle = vm
        .socket_handles()
        .get(&fd)
        .await
        .ok_or_else(|| InternalError(format!("socket not found for fd {fd}")))?;
    let socket = socket_from_type(&handle.socket_type);
    let group = ipv4_from_java_int(group);
    let interface = ipv4_from_java_int(interf);
    let result = if source == 0 {
        if join != 0 {
            socket.join_multicast_v4(&group, &interface)
        } else {
            socket.leave_multicast_v4(&group, &interface)
        }
    } else {
        let source = ipv4_from_java_int(source);
        join_or_drop_source_v4(&socket, join != 0, source, group, interface)
    };
    Ok(Some(Value::Int(multicast_status(result, join != 0)?)))
}

#[intrinsic_method("sun/nio/ch/Net.joinOrDrop6(ZLjava/io/FileDescriptor;[BI[B)I", Any)]
pub async fn join_or_drop_6<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let source = parameters.pop()?;
    let interf = parameters.pop_int()?;
    let group = parameters.pop()?;
    let fd_value = parameters.pop()?;
    let join = parameters.pop_int()?;
    let group = {
        let bytes = group.as_byte_vec_ref()?;
        ipv6_from_java_bytes(&bytes).ok_or_else(|| {
            InternalError("IPv6 multicast group must contain 16 bytes".to_string())
        })?
    };
    let vm = thread.vm()?;
    let fd = get_fd(&fd_value)?;
    let handle = vm
        .socket_handles()
        .get(&fd)
        .await
        .ok_or_else(|| InternalError(format!("socket not found for fd {fd}")))?;
    let socket = socket_from_type(&handle.socket_type);
    let interface = u32::try_from(interf)
        .map_err(|_| InternalError("negative IPv6 interface index".to_string()))?;
    let result = if matches!(source, Value::Object(None)) {
        if join != 0 {
            socket.join_multicast_v6(&group, interface)
        } else {
            socket.leave_multicast_v6(&group, interface)
        }
    } else {
        let source = source.as_byte_vec_ref()?;
        let source = ipv6_from_java_bytes(&source).ok_or_else(|| {
            InternalError("IPv6 multicast source must contain 16 bytes".to_string())
        })?;
        #[cfg(target_os = "linux")]
        {
            change_ipv6_source(
                &socket,
                if join != 0 {
                    libc::MCAST_JOIN_SOURCE_GROUP
                } else {
                    libc::MCAST_LEAVE_SOURCE_GROUP
                },
                group,
                interface,
                source,
            )
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = source;
            Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "IPv6 source-specific multicast is unavailable on this platform backend",
            ))
        }
    };
    Ok(Some(Value::Int(multicast_status(result, join != 0)?)))
}

#[intrinsic_method("sun/nio/ch/Net.setInterface4(Ljava/io/FileDescriptor;I)V", Any)]
pub async fn set_interface_4<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let interf = parameters.pop_int()?;
    let fd_value = parameters.pop()?;
    let vm = thread.vm()?;
    let fd = get_fd(&fd_value)?;
    let handle = vm
        .socket_handles()
        .get(&fd)
        .await
        .ok_or_else(|| InternalError(format!("socket not found for fd {fd}")))?;
    let socket = socket_from_type(&handle.socket_type);
    socket
        .set_multicast_if_v4(&ipv4_from_java_int(interf))
        .map_err(|error| ristretto_types::JavaError::SocketException(error.to_string()))?;
    Ok(None)
}

#[intrinsic_method("sun/nio/ch/Net.setInterface6(Ljava/io/FileDescriptor;I)V", Any)]
pub async fn set_interface_6<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let interf = parameters.pop_int()?;
    let fd_value = parameters.pop()?;
    let vm = thread.vm()?;
    let fd = get_fd(&fd_value)?;
    let handle = vm
        .socket_handles()
        .get(&fd)
        .await
        .ok_or_else(|| InternalError(format!("socket not found for fd {fd}")))?;
    let socket = socket_from_type(&handle.socket_type);
    socket
        .set_multicast_if_v6(
            u32::try_from(interf)
                .map_err(|_| InternalError("negative IPv6 interface index".to_string()))?,
        )
        .map_err(|error| ristretto_types::JavaError::SocketException(error.to_string()))?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(all(unix, not(target_os = "netbsd")))]
    use crate::java::io::socketfiledescriptor::set_fd;
    #[cfg(all(unix, not(target_os = "netbsd")))]
    use ristretto_types::handles::{SocketHandle, SocketType};
    #[cfg(all(unix, not(target_os = "netbsd")))]
    use socket2::{Domain, Protocol, Type};

    #[tokio::test]
    async fn test_block_or_unblock_4() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = block_or_unblock_4(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_block_or_unblock_6() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = block_or_unblock_6(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_can_ipv6_socket_join_ipv4_group_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = can_ipv6_socket_join_ipv4_group_0(thread, Parameters::default())?;
        assert_eq!(
            Some(Value::from(cfg!(any(
                target_os = "linux",
                target_os = "macos",
                target_os = "windows"
            )))),
            result
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_can_join_6_with_ipv4_group_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = can_join_6_with_ipv4_group_0(thread, Parameters::default())?;
        assert_eq!(Some(Value::from(cfg!(target_os = "macos"))), result);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_interface_4() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_interface_4(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_get_interface_6() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_interface_6(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_join_or_drop_4() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = join_or_drop_4(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[cfg(all(unix, not(target_os = "netbsd")))]
    #[tokio::test]
    async fn test_join_or_drop_4_source_specific() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
        let fd = 42;
        vm.socket_handles()
            .insert(fd, SocketHandle::new(SocketType::Raw(socket)))
            .await?;

        let fd_value = thread
            .object("java.io.FileDescriptor", "", &[] as &[Value])
            .await?;
        set_fd(&fd_value, fd)?;
        let group = i32::from_ne_bytes(0xe800_0001u32.to_ne_bytes());
        let source = 0x7f00_0001;

        for join in [1, 0] {
            let parameters = Parameters::new(vec![
                Value::Int(join),
                fd_value.clone(),
                Value::Int(group),
                Value::Int(0),
                Value::Int(source),
            ]);
            let _ = join_or_drop_4(thread.clone(), parameters).await;
        }

        vm.socket_handles().remove(&fd).await;
        Ok(())
    }

    #[tokio::test]
    async fn test_join_or_drop_6() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = join_or_drop_6(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_set_interface_4() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = set_interface_4(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_set_interface_6() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = set_interface_6(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[test]
    fn test_multicast_status_and_unsupported_helpers() -> Result<()> {
        assert_eq!(multicast_status(Ok(()), true)?, 0);
        let unsup = std::io::Error::new(std::io::ErrorKind::Unsupported, "no");
        assert!(multicast_unsupported(&unsup));
        assert_eq!(multicast_status(Err(unsup), true)?, IOS_UNAVAILABLE);
        let unsup2 = std::io::Error::new(std::io::ErrorKind::Unsupported, "no");
        assert!(multicast_status(Err(unsup2), false).is_err());
        #[cfg(unix)]
        {
            assert!(multicast_unsupported(&std::io::Error::from_raw_os_error(
                libc::ENOPROTOOPT
            )));
            assert!(multicast_unsupported(&std::io::Error::from_raw_os_error(
                libc::EOPNOTSUPP
            )));
            assert!(!multicast_unsupported(&std::io::Error::from_raw_os_error(
                libc::EINVAL
            )));
        }
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_multicast_ipv4_and_ipv6_operations() -> Result<()> {
        use ristretto_classloader::Reference;

        let (vm, thread) = crate::test::thread().await?;

        // IPv4 UDP multicast lifecycle
        let s4 = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
        let fd4 = vm.next_nio_fd();
        vm.socket_handles()
            .insert(fd4, SocketHandle::new(SocketType::Raw(s4)))
            .await?;
        let fd4_obj = thread
            .object("java/io/FileDescriptor", "", &[] as &[Value])
            .await?;
        set_fd(&fd4_obj, fd4)?;

        let lo_int = i32::from_be_bytes([127, 0, 0, 1]);
        set_interface_4(
            thread.clone(),
            Parameters::new(vec![fd4_obj.clone(), Value::Int(lo_int)]),
        )
        .await?;
        let got_if4 = get_interface_4(thread.clone(), Parameters::new(vec![fd4_obj.clone()]))
            .await?
            .expect("if4")
            .as_i32()?;
        assert_eq!(got_if4, lo_int);

        // Join/block/unblock/leave IPv4 group 224.0.0.251 on loopback
        let group4 = i32::from_be_bytes([224, 0, 0, 251]);
        let _ = join_or_drop_4(
            thread.clone(),
            Parameters::new(vec![
                Value::Int(1),
                fd4_obj.clone(),
                Value::Int(group4),
                Value::Int(lo_int),
                Value::Int(0),
            ]),
        )
        .await;
        for block in [1, 0] {
            let _ = block_or_unblock_4(
                thread.clone(),
                Parameters::new(vec![
                    Value::Int(block),
                    fd4_obj.clone(),
                    Value::Int(group4),
                    Value::Int(lo_int),
                    Value::Int(lo_int),
                ]),
            )
            .await;
        }
        let _ = join_or_drop_4(
            thread.clone(),
            Parameters::new(vec![
                Value::Int(0),
                fd4_obj,
                Value::Int(group4),
                Value::Int(lo_int),
                Value::Int(0),
            ]),
        )
        .await;

        // IPv6 UDP multicast lifecycle
        if let Ok(s6) = Socket::new(Domain::IPV6, Type::DGRAM, Some(Protocol::UDP)) {
            let fd6 = vm.next_nio_fd();
            let mut h6 = SocketHandle::new(SocketType::Raw(s6));
            h6.is_ipv6 = true;
            vm.socket_handles().insert(fd6, h6).await?;
            let fd6_obj = thread
                .object("java/io/FileDescriptor", "", &[] as &[Value])
                .await?;
            set_fd(&fd6_obj, fd6)?;

            set_interface_6(
                thread.clone(),
                Parameters::new(vec![fd6_obj.clone(), Value::Int(1)]),
            )
            .await?;
            let got_if6 = get_interface_6(thread.clone(), Parameters::new(vec![fd6_obj.clone()]))
                .await?
                .expect("if6")
                .as_i32()?;
            assert_eq!(got_if6, 1);

            // Negative interface fails
            assert!(
                set_interface_6(
                    thread.clone(),
                    Parameters::new(vec![fd6_obj.clone(), Value::Int(-1)]),
                )
                .await
                .is_err()
            );

            let group6_bytes: Box<[i8]> = [0xffu8, 0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]
                .map(u8::cast_signed)
                .into();
            let src6_bytes: Box<[i8]> = [0u8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]
                .map(u8::cast_signed)
                .into();
            let group6 = Value::try_new_object_async(
                vm.garbage_collector(),
                Reference::ByteArray(group6_bytes.into()),
            )
            .await?;
            let src6 = Value::try_new_object_async(
                vm.garbage_collector(),
                Reference::ByteArray(src6_bytes.into()),
            )
            .await?;
            let short_arr = Value::try_new_object_async(
                vm.garbage_collector(),
                Reference::ByteArray(vec![0i8; 4]),
            )
            .await?;

            // Short group/source fails cleanly
            assert!(
                join_or_drop_6(
                    thread.clone(),
                    Parameters::new(vec![
                        Value::Int(1),
                        fd6_obj.clone(),
                        short_arr.clone(),
                        Value::Int(1),
                        Value::Object(None),
                    ]),
                )
                .await
                .is_err()
            );
            assert!(
                block_or_unblock_6(
                    thread.clone(),
                    Parameters::new(vec![
                        Value::Int(1),
                        fd6_obj.clone(),
                        short_arr,
                        Value::Int(1),
                        src6.clone(),
                    ]),
                )
                .await
                .is_err()
            );

            // Join/leave without source, block/unblock with source, join/leave with source
            for join in [1, 0] {
                let _ = join_or_drop_6(
                    thread.clone(),
                    Parameters::new(vec![
                        Value::Int(join),
                        fd6_obj.clone(),
                        group6.clone(),
                        Value::Int(1),
                        Value::Object(None),
                    ]),
                )
                .await;
            }
            for block in [1, 0] {
                let _ = block_or_unblock_6(
                    thread.clone(),
                    Parameters::new(vec![
                        Value::Int(block),
                        fd6_obj.clone(),
                        group6.clone(),
                        Value::Int(1),
                        src6.clone(),
                    ]),
                )
                .await;
            }
            for join in [1, 0] {
                let _ = join_or_drop_6(
                    thread.clone(),
                    Parameters::new(vec![
                        Value::Int(join),
                        fd6_obj.clone(),
                        group6.clone(),
                        Value::Int(1),
                        src6.clone(),
                    ]),
                )
                .await;
            }
            vm.socket_handles().remove(&fd6).await;
        }

        vm.socket_handles().remove(&fd4).await;
        Ok(())
    }
}
