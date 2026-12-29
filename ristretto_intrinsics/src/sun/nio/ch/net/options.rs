use crate::java::io::socketfiledescriptor::get_fd;
use crate::java::net::socket_ops;
use crate::net_helpers::socket_from_type;
use ristretto_classfile::VersionSpecification::{Any, GreaterThanOrEqual};
use ristretto_classfile::{JAVA_11, JAVA_17};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::InternalError;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result, VM};
use socket2::{Domain, Protocol, Socket, Type};
use std::sync::Arc;
use std::time::Duration;

/// Platform-specific socket option constants (macOS / BSD / Windows).
#[cfg(any(target_os = "macos", target_os = "windows"))]
mod sock_const {
    pub const SOL_SOCKET: i32 = 0xFFFF;
    pub const SO_REUSEADDR: i32 = 0x0004;
    pub const SO_KEEPALIVE: i32 = 0x0008;
    pub const SO_LINGER: i32 = 0x0080;
    pub const SO_OOBINLINE: i32 = 0x0100;
    pub const SO_SNDBUF: i32 = 0x1001;
    pub const SO_RCVBUF: i32 = 0x1002;
    pub const IPPROTO_TCP: i32 = 6;
    pub const TCP_NODELAY: i32 = 0x0001;
}

/// Platform-specific socket option constants (Linux; also used as default for other platforms).
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
mod sock_const {
    pub const SOL_SOCKET: i32 = 1;
    pub const SO_REUSEADDR: i32 = 2;
    pub const SO_KEEPALIVE: i32 = 9;
    pub const SO_OOBINLINE: i32 = 10;
    pub const SO_LINGER: i32 = 13;
    pub const SO_SNDBUF: i32 = 7;
    pub const SO_RCVBUF: i32 = 8;
    pub const IPPROTO_TCP: i32 = 6;
    pub const TCP_NODELAY: i32 = 1;
}

#[cfg(unix)]
#[expect(unsafe_code)]
fn get_raw_socket_option(socket: &Socket, level: i32, option: i32) -> std::io::Result<i32> {
    use std::os::fd::AsRawFd;
    let mut value = 0i32;
    let mut length = libc::socklen_t::try_from(size_of::<i32>()).unwrap_or_default();
    // SAFETY: value and length point to writable storage of the declared size.
    let result = unsafe {
        libc::getsockopt(
            socket.as_raw_fd(),
            level,
            option,
            std::ptr::from_mut(&mut value).cast(),
            &raw mut length,
        )
    };
    if result == -1 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(value)
    }
}

#[cfg(windows)]
#[expect(unsafe_code)]
fn get_raw_socket_option(socket: &Socket, level: i32, option: i32) -> std::io::Result<i32> {
    use std::os::windows::io::AsRawSocket;
    let mut value = 0i32;
    let mut length = i32::try_from(size_of::<i32>()).unwrap_or_default();
    // SAFETY: value and length point to writable storage of the declared size.
    let result = unsafe {
        windows_sys::Win32::Networking::WinSock::getsockopt(
            usize::try_from(socket.as_raw_socket()).unwrap_or(usize::MAX),
            level,
            option,
            std::ptr::from_mut(&mut value).cast(),
            &raw mut length,
        )
    };
    if result != 0 {
        // SAFETY: WSAGetLastError has no pointer arguments.
        let code = unsafe { windows_sys::Win32::Networking::WinSock::WSAGetLastError() };
        Err(std::io::Error::from_raw_os_error(code))
    } else {
        Ok(value)
    }
}

#[cfg(unix)]
#[expect(unsafe_code)]
pub(super) fn set_raw_socket_option(
    socket: &Socket,
    level: i32,
    option: i32,
    value: i32,
) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    // SAFETY: value points to a readable i32 of the declared size.
    let result = unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            level,
            option,
            std::ptr::from_ref(&value).cast(),
            libc::socklen_t::try_from(size_of::<i32>()).unwrap_or_default(),
        )
    };
    if result == -1 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(windows)]
#[expect(unsafe_code)]
pub(super) fn set_raw_socket_option(
    socket: &Socket,
    level: i32,
    option: i32,
    value: i32,
) -> std::io::Result<()> {
    use std::os::windows::io::AsRawSocket;
    // SAFETY: value points to a readable i32 of the declared size.
    let result = unsafe {
        windows_sys::Win32::Networking::WinSock::setsockopt(
            usize::try_from(socket.as_raw_socket()).unwrap_or(usize::MAX),
            level,
            option,
            std::ptr::from_ref(&value).cast::<u8>(),
            i32::try_from(size_of::<i32>()).unwrap_or_default(),
        )
    };
    if result != 0 {
        // SAFETY: WSAGetLastError has no pointer arguments.
        let code = unsafe { windows_sys::Win32::Networking::WinSock::WSAGetLastError() };
        Err(std::io::Error::from_raw_os_error(code))
    } else {
        Ok(())
    }
}

fn get_socket_option(socket: &Socket, level: i32, opt: i32) -> Result<i32> {
    use sock_const::{
        IPPROTO_TCP, SO_KEEPALIVE, SO_LINGER, SO_OOBINLINE, SO_RCVBUF, SO_REUSEADDR, SO_SNDBUF,
        SOL_SOCKET, TCP_NODELAY,
    };
    let result = match (level, opt) {
        (SOL_SOCKET, SO_REUSEADDR) => socket.reuse_address().map(i32::from),
        (SOL_SOCKET, SO_KEEPALIVE) => socket.keepalive().map(i32::from),
        #[expect(clippy::cast_possible_truncation)]
        (SOL_SOCKET, SO_LINGER) => socket
            .linger()
            .map(|value| value.map_or(-1, |duration| duration.as_secs() as i32)),
        (SOL_SOCKET, SO_OOBINLINE) => socket.out_of_band_inline().map(i32::from),
        #[expect(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
        (SOL_SOCKET, SO_SNDBUF) => socket.send_buffer_size().map(|v| v as i32),
        #[expect(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
        (SOL_SOCKET, SO_RCVBUF) => socket.recv_buffer_size().map(|v| v as i32),
        (IPPROTO_TCP, TCP_NODELAY) => socket.tcp_nodelay().map(i32::from),
        _ => get_raw_socket_option(socket, level, opt),
    };
    result.map_err(|error| {
        ristretto_types::JavaError::SocketException(format!(
            "get_socket_option(level={level}, opt={opt}): {error}"
        ))
        .into()
    })
}

#[expect(clippy::cast_sign_loss)]
fn set_socket_option(socket: &Socket, level: i32, opt: i32, value: i32) -> Result<()> {
    use sock_const::{
        IPPROTO_TCP, SO_KEEPALIVE, SO_LINGER, SO_OOBINLINE, SO_RCVBUF, SO_REUSEADDR, SO_SNDBUF,
        SOL_SOCKET, TCP_NODELAY,
    };
    let result = match (level, opt) {
        (SOL_SOCKET, SO_REUSEADDR) => socket.set_reuse_address(value != 0),
        (SOL_SOCKET, SO_KEEPALIVE) => socket.set_keepalive(value != 0),
        (SOL_SOCKET, SO_LINGER) => {
            if value >= 0 {
                socket.set_linger(Some(Duration::from_secs(u64::from(value as u32))))
            } else {
                socket.set_linger(None)
            }
        }
        (SOL_SOCKET, SO_OOBINLINE) => socket.set_out_of_band_inline(value != 0),
        (SOL_SOCKET, SO_SNDBUF) => socket.set_send_buffer_size(value as usize),
        (SOL_SOCKET, SO_RCVBUF) => socket.set_recv_buffer_size(value as usize),
        (IPPROTO_TCP, TCP_NODELAY) => socket.set_tcp_nodelay(value != 0),
        _ => set_raw_socket_option(socket, level, opt, value),
    };
    result.map_err(|error| {
        ristretto_types::JavaError::SocketException(format!(
            "set_socket_option(level={level}, opt={opt}, value={value}): {error}"
        ))
        .into()
    })
}

#[intrinsic_method(
    "sun/nio/ch/Net.canUseIPv6OptionsWithIPv4LocalAddress0()Z",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn can_use_ipv6_options_with_ipv4_local_address_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(cfg!(target_family = "unix"))))
}

#[intrinsic_method("sun/nio/ch/Net.getIntOption0(Ljava/io/FileDescriptor;ZII)I", Any)]
pub async fn get_int_option_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let opt = parameters.pop_int()?;
    let level = parameters.pop_int()?;
    let _may_need_conversion = parameters.pop_bool()?;
    let fd_value = parameters.pop()?;
    let vm = thread.vm()?;
    let fd = get_fd(&fd_value)?;
    let guard = vm
        .socket_handles()
        .get(&fd)
        .await
        .ok_or_else(|| InternalError(format!("socket not found for fd {fd}")))?;
    let socket = socket_from_type(&guard.socket_type);
    let value = get_socket_option(&socket, level, opt)?;
    Ok(Some(Value::Int(value)))
}

#[intrinsic_method("sun/nio/ch/Net.initIDs()V", Any)]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method("sun/nio/ch/Net.isExclusiveBindAvailable()I", Any)]
pub fn is_exclusive_bind_available<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    // Windows supports SO_EXCLUSIVEADDRUSE; on Unix-like systems exclusive bind is unavailable.
    let value = if cfg!(target_os = "windows") { 1 } else { -1 };
    Ok(Some(Value::Int(value)))
}

#[intrinsic_method("sun/nio/ch/Net.isIPv6Available0()Z", Any)]
pub fn is_ipv6_available_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(
        Socket::new(Domain::IPV6, Type::DGRAM, Some(Protocol::UDP)).is_ok(),
    )))
}

#[intrinsic_method("sun/nio/ch/Net.isReusePortAvailable0()Z", GreaterThanOrEqual(JAVA_11))]
pub fn is_reuse_port_available_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(socket_ops::reuse_port_available(false))))
}

#[intrinsic_method("sun/nio/ch/Net.setIntOption0(Ljava/io/FileDescriptor;ZIIIZ)V", Any)]
pub async fn set_int_option_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _is_ipv6 = parameters.pop_bool()?;
    let value = parameters.pop_int()?;
    let opt = parameters.pop_int()?;
    let level = parameters.pop_int()?;
    let _may_need_conversion = parameters.pop_bool()?;
    let fd_value = parameters.pop()?;
    let vm = thread.vm()?;
    let fd = get_fd(&fd_value)?;
    let guard = vm
        .socket_handles()
        .get(&fd)
        .await
        .ok_or_else(|| InternalError(format!("socket not found for fd {fd}")))?;
    let socket = socket_from_type(&guard.socket_type);
    set_socket_option(&socket, level, opt, value)?;
    Ok(None)
}

#[intrinsic_method(
    "sun/nio/ch/Net.shouldSetBothIPv4AndIPv6Options0()Z",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn should_set_both_ipv4_and_ipv6_options_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(cfg!(any(
        target_os = "linux",
        target_os = "windows"
    )))))
}

#[intrinsic_method(
    "sun/nio/ch/Net.shouldShutdownWriteBeforeClose0()Z",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn should_shutdown_write_before_close_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    // Winsock shuts down the write side before close; Unix does not.
    let value = cfg!(target_os = "windows");
    Ok(Some(Value::from(value)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_can_use_ipv6_options_with_ipv4_local_address_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = can_use_ipv6_options_with_ipv4_local_address_0(thread, Parameters::default())?;
        assert_eq!(Some(Value::from(cfg!(target_family = "unix"))), result);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_int_option_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_int_option_0(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_init_ids() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = init_ids(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_is_exclusive_bind_available() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = is_exclusive_bind_available(thread, Parameters::default())?;
        let expected = if cfg!(target_os = "windows") { 1 } else { -1 };
        assert_eq!(Some(Value::Int(expected)), result);
        Ok(())
    }

    #[tokio::test]
    async fn test_is_ipv6_available_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = is_ipv6_available_0(thread, Parameters::default())?;
        assert_eq!(Some(Value::from(true)), result);
        Ok(())
    }

    #[tokio::test]
    async fn test_is_reuse_port_available_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = is_reuse_port_available_0(thread, Parameters::default())?;
        let expected = i32::from(cfg!(unix));
        assert_eq!(Some(Value::Int(expected)), result);
        Ok(())
    }

    #[tokio::test]
    async fn test_set_int_option_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = set_int_option_0(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_should_set_both_ipv4_and_ipv6_options_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = should_set_both_ipv4_and_ipv6_options_0(thread, Parameters::default())?;
        assert_eq!(
            Some(Value::from(cfg!(any(
                target_os = "linux",
                target_os = "windows"
            )))),
            result
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_should_shutdown_write_before_close_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = should_shutdown_write_before_close_0(thread, Parameters::default())?;
        let expected = cfg!(target_os = "windows");
        assert_eq!(Some(Value::from(expected)), result);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_and_set_all_socket_options() -> Result<()> {
        use crate::java::io::socketfiledescriptor::set_fd;
        use ristretto_types::handles::{SocketHandle, SocketType};

        let (vm, thread) = crate::test::thread().await?;
        let socket = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
        let fd = vm.next_nio_fd();
        vm.socket_handles()
            .insert(fd, SocketHandle::new(SocketType::Raw(socket)))
            .await?;
        let fd_obj = thread
            .object("java/io/FileDescriptor", "", &[] as &[Value])
            .await?;
        set_fd(&fd_obj, fd)?;

        for (level, opt, val) in [
            (sock_const::SOL_SOCKET, sock_const::SO_REUSEADDR, 1),
            (sock_const::SOL_SOCKET, sock_const::SO_KEEPALIVE, 1),
            (sock_const::SOL_SOCKET, sock_const::SO_LINGER, 3),
            (sock_const::SOL_SOCKET, sock_const::SO_LINGER, -1),
            (sock_const::SOL_SOCKET, sock_const::SO_OOBINLINE, 1),
            (sock_const::SOL_SOCKET, sock_const::SO_SNDBUF, 16384),
            (sock_const::SOL_SOCKET, sock_const::SO_RCVBUF, 16384),
            (sock_const::IPPROTO_TCP, sock_const::TCP_NODELAY, 1),
            #[cfg(unix)]
            (libc::IPPROTO_IP, libc::IP_TTL, 32),
        ] {
            set_int_option_0(
                thread.clone(),
                Parameters::new(vec![
                    fd_obj.clone(),
                    Value::from(false),
                    Value::Int(level),
                    Value::Int(opt),
                    Value::Int(val),
                    Value::from(false),
                ]),
            )
            .await?;
            let got = get_int_option_0(
                thread.clone(),
                Parameters::new(vec![
                    fd_obj.clone(),
                    Value::from(false),
                    Value::Int(level),
                    Value::Int(opt),
                ]),
            )
            .await?
            .expect("opt value")
            .as_i32()?;
            if opt == sock_const::SO_LINGER {
                assert_eq!(got, if val < 0 { -1 } else { val });
            }
        }

        // Invalid option exercises raw error path
        assert!(
            get_int_option_0(
                thread.clone(),
                Parameters::new(vec![
                    fd_obj.clone(),
                    Value::from(false),
                    Value::Int(sock_const::SOL_SOCKET),
                    Value::Int(9999),
                ]),
            )
            .await
            .is_err()
        );
        assert!(
            set_int_option_0(
                thread,
                Parameters::new(vec![
                    fd_obj,
                    Value::from(false),
                    Value::Int(sock_const::SOL_SOCKET),
                    Value::Int(9999),
                    Value::Int(1),
                    Value::from(false),
                ]),
            )
            .await
            .is_err()
        );

        vm.socket_handles().remove(&fd).await;
        Ok(())
    }
}
