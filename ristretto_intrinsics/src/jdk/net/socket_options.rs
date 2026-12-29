//! Shared cross-platform TCP keepalive and extended socket-option helpers.

#[cfg(not(target_family = "wasm"))]
use ristretto_types::JavaError::SocketException;
use ristretto_types::JavaError::UnsupportedOperationException;
#[cfg(not(target_family = "wasm"))]
use ristretto_types::{Error, VM};
use ristretto_types::{Result, Thread};
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
use socket2::{Domain, Protocol, Socket, Type};
#[cfg(not(target_family = "wasm"))]
use std::io;
use std::sync::Arc;

#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::os::fd::AsRawFd;

#[cfg(target_os = "windows")]
use std::os::windows::io::AsRawSocket;

/// Maps a native socket-option OS error to Java `UnsupportedOperationException` (for
/// `ENOPROTOOPT`/`WSAENOPROTOOPT`) or `SocketException`.
#[cfg(not(target_family = "wasm"))]
#[must_use]
pub(crate) fn socket_option_error(message: &str, error: &io::Error) -> Error {
    #[cfg(unix)]
    let is_noprotoopt = error.raw_os_error() == Some(libc::ENOPROTOOPT);
    #[cfg(target_os = "windows")]
    let is_noprotoopt =
        error.raw_os_error() == Some(windows_sys::Win32::Networking::WinSock::WSAENOPROTOOPT);

    if is_noprotoopt {
        UnsupportedOperationException("unsupported socket option".to_string()).into()
    } else {
        SocketException(format!("{message}: {error}")).into()
    }
}

#[cfg(all(unix, not(target_family = "wasm")))]
#[expect(unsafe_code, reason = "POSIX getsockopt syscall")]
pub(crate) fn get_raw_int_option(raw_fd: i32, level: i32, option: i32) -> io::Result<i32> {
    let mut value = 0i32;
    let mut length = libc::socklen_t::try_from(size_of::<i32>()).unwrap_or_default();
    // SAFETY: `value` and `length` point to initialized storage of matching size.
    let result = unsafe {
        libc::getsockopt(
            raw_fd,
            level,
            option,
            std::ptr::from_mut(&mut value).cast(),
            std::ptr::from_mut(&mut length),
        )
    };
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(value)
    }
}

#[cfg(all(unix, not(target_family = "wasm")))]
#[expect(unsafe_code, reason = "POSIX setsockopt syscall")]
pub(crate) fn set_raw_int_option(
    raw_fd: i32,
    level: i32,
    option: i32,
    value: i32,
) -> io::Result<()> {
    let length = libc::socklen_t::try_from(size_of::<i32>()).unwrap_or_default();
    // SAFETY: `value` points to initialized storage of `length` bytes.
    let result = unsafe {
        libc::setsockopt(
            raw_fd,
            level,
            option,
            std::ptr::from_ref(&value).cast(),
            length,
        )
    };
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(target_os = "windows")]
#[expect(unsafe_code, reason = "WinSock getsockopt syscall")]
pub(crate) fn get_raw_int_option_win(raw_sock: usize, level: i32, option: i32) -> io::Result<i32> {
    use windows_sys::Win32::Networking::WinSock::{SOCKET_ERROR, WSAGetLastError, getsockopt};

    let mut value = 0i32;
    let mut length = i32::try_from(size_of::<i32>()).unwrap_or(4);
    // SAFETY: `value` and `length` point to valid initialized buffers.
    let rv = unsafe {
        getsockopt(
            raw_sock,
            level,
            option,
            std::ptr::from_mut(&mut value).cast(),
            &raw mut length,
        )
    };
    if rv == SOCKET_ERROR {
        // SAFETY: `WSAGetLastError` reads the thread-local WinSock error code.
        let code = unsafe { WSAGetLastError() };
        Err(io::Error::from_raw_os_error(code))
    } else {
        Ok(value)
    }
}

#[cfg(target_os = "windows")]
#[expect(unsafe_code, reason = "WinSock setsockopt syscall")]
pub(crate) fn set_raw_int_option_win(
    raw_sock: usize,
    level: i32,
    option: i32,
    value: i32,
) -> io::Result<()> {
    use windows_sys::Win32::Networking::WinSock::{SOCKET_ERROR, WSAGetLastError, setsockopt};

    // SAFETY: `value` points to valid initialized storage of 4 bytes.
    let rv = unsafe {
        setsockopt(
            raw_sock,
            level,
            option,
            std::ptr::from_ref(&value).cast(),
            i32::try_from(size_of::<i32>()).unwrap_or(4),
        )
    };
    if rv == SOCKET_ERROR {
        // SAFETY: `WSAGetLastError` reads the thread-local WinSock error code.
        let code = unsafe { WSAGetLastError() };
        Err(io::Error::from_raw_os_error(code))
    } else {
        Ok(())
    }
}

#[cfg(all(unix, not(target_family = "wasm")))]
pub(crate) async fn get_int_option<T: Thread + 'static>(
    thread: &Arc<T>,
    fd: i32,
    level: i32,
    option: i32,
    message: &str,
) -> Result<i32> {
    let vm = thread.vm()?;
    let handle =
        vm.socket_handles().get(&fd).await.ok_or_else(|| {
            socket_option_error(message, &io::Error::from_raw_os_error(libc::EBADF))
        })?;
    get_raw_int_option(handle.socket_type.raw_fd(), level, option)
        .map_err(|err| socket_option_error(message, &err))
}

#[cfg(all(unix, not(target_family = "wasm")))]
pub(crate) async fn set_int_option<T: Thread + 'static>(
    thread: &Arc<T>,
    fd: i32,
    level: i32,
    option: i32,
    value: i32,
    message: &str,
) -> Result<()> {
    let vm = thread.vm()?;
    let handle =
        vm.socket_handles().get(&fd).await.ok_or_else(|| {
            socket_option_error(message, &io::Error::from_raw_os_error(libc::EBADF))
        })?;
    set_raw_int_option(handle.socket_type.raw_fd(), level, option, value)
        .map_err(|err| socket_option_error(message, &err))
}

#[cfg(target_os = "windows")]
pub(crate) async fn get_int_option_win<T: Thread + 'static>(
    thread: &Arc<T>,
    fd: i32,
    level: i32,
    option: i32,
    message: &str,
) -> Result<i32> {
    use windows_sys::Win32::Networking::WinSock::WSAEBADF;

    let vm = thread.vm()?;
    let handle = vm
        .socket_handles()
        .get(&fd)
        .await
        .ok_or_else(|| socket_option_error(message, &io::Error::from_raw_os_error(WSAEBADF)))?;
    let raw_sock = usize::try_from(handle.socket_type.raw_socket()).unwrap_or(usize::MAX);
    get_raw_int_option_win(raw_sock, level, option)
        .map_err(|err| socket_option_error(message, &err))
}

#[cfg(target_os = "windows")]
pub(crate) async fn set_int_option_win<T: Thread + 'static>(
    thread: &Arc<T>,
    fd: i32,
    level: i32,
    option: i32,
    value: i32,
    message: &str,
) -> Result<()> {
    use windows_sys::Win32::Networking::WinSock::WSAEBADF;

    let vm = thread.vm()?;
    let handle = vm
        .socket_handles()
        .get(&fd)
        .await
        .ok_or_else(|| socket_option_error(message, &io::Error::from_raw_os_error(WSAEBADF)))?;
    let raw_sock = usize::try_from(handle.socket_type.raw_socket()).unwrap_or(usize::MAX);
    set_raw_int_option_win(raw_sock, level, option, value)
        .map_err(|err| socket_option_error(message, &err))
}

/// Probes whether host TCP keepalive idle/interval/probe socket options are supported.
#[must_use]
pub(crate) fn tcp_keepalive_supported() -> bool {
    #[cfg(target_os = "macos")]
    {
        let Ok(socket) = Socket::new(Domain::IPV6, Type::STREAM, Some(Protocol::TCP))
            .or_else(|_| Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP)))
        else {
            return false;
        };
        let fd = socket.as_raw_fd();
        for opt in [libc::TCP_KEEPALIVE, libc::TCP_KEEPCNT, libc::TCP_KEEPINTVL] {
            if let Err(err) = set_raw_int_option(fd, libc::IPPROTO_TCP, opt, 1)
                && err.raw_os_error() == Some(libc::ENOPROTOOPT)
            {
                return false;
            }
        }
        true
    }

    #[cfg(target_os = "linux")]
    {
        let Ok(socket) = Socket::new(Domain::IPV6, Type::STREAM, Some(Protocol::TCP))
            .or_else(|_| Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP)))
        else {
            return false;
        };
        let fd = socket.as_raw_fd();
        for opt in [libc::TCP_KEEPIDLE, libc::TCP_KEEPCNT, libc::TCP_KEEPINTVL] {
            if let Err(err) = get_raw_int_option(fd, libc::IPPROTO_TCP, opt)
                && err.raw_os_error() == Some(libc::ENOPROTOOPT)
            {
                return false;
            }
        }
        true
    }

    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::Networking::WinSock::{
            IPPROTO_TCP, TCP_KEEPCNT, TCP_KEEPIDLE, TCP_KEEPINTVL, WSAENOPROTOOPT,
        };

        let Ok(socket) = Socket::new(Domain::IPV6, Type::STREAM, Some(Protocol::TCP))
            .or_else(|_| Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP)))
        else {
            return false;
        };
        let raw_sock = usize::try_from(socket.as_raw_socket()).unwrap_or(usize::MAX);
        for opt in [TCP_KEEPIDLE, TCP_KEEPCNT, TCP_KEEPINTVL] {
            if let Err(err) = set_raw_int_option_win(raw_sock, IPPROTO_TCP, opt, 1)
                && err.raw_os_error() == Some(WSAENOPROTOOPT)
            {
                return false;
            }
        }
        true
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        false
    }
}

pub(crate) async fn get_tcp_keepalive_time<T: Thread + 'static>(
    thread: &Arc<T>,
    fd: i32,
) -> Result<i32> {
    #[cfg(target_os = "macos")]
    {
        get_int_option(
            thread,
            fd,
            libc::IPPROTO_TCP,
            libc::TCP_KEEPALIVE,
            "get option TCP_KEEPALIVE failed",
        )
        .await
    }
    #[cfg(target_os = "linux")]
    {
        get_int_option(
            thread,
            fd,
            libc::IPPROTO_TCP,
            libc::TCP_KEEPIDLE,
            "get option TCP_KEEPIDLE failed",
        )
        .await
    }
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::Networking::WinSock::{IPPROTO_TCP, TCP_KEEPIDLE};
        get_int_option_win(
            thread,
            fd,
            IPPROTO_TCP,
            TCP_KEEPIDLE,
            "get option TCP_KEEPIDLE failed",
        )
        .await
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = (thread, fd);
        Err(UnsupportedOperationException("unsupported socket option".to_string()).into())
    }
}

pub(crate) async fn set_tcp_keepalive_time<T: Thread + 'static>(
    thread: &Arc<T>,
    fd: i32,
    value: i32,
) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        set_int_option(
            thread,
            fd,
            libc::IPPROTO_TCP,
            libc::TCP_KEEPALIVE,
            value,
            "set option TCP_KEEPALIVE failed",
        )
        .await
    }
    #[cfg(target_os = "linux")]
    {
        set_int_option(
            thread,
            fd,
            libc::IPPROTO_TCP,
            libc::TCP_KEEPIDLE,
            value,
            "set option TCP_KEEPIDLE failed",
        )
        .await
    }
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::Networking::WinSock::{IPPROTO_TCP, TCP_KEEPIDLE};
        set_int_option_win(
            thread,
            fd,
            IPPROTO_TCP,
            TCP_KEEPIDLE,
            value,
            "set option TCP_KEEPIDLE failed",
        )
        .await
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = (thread, fd, value);
        Err(UnsupportedOperationException("unsupported socket option".to_string()).into())
    }
}

pub(crate) async fn get_tcp_keepalive_intvl<T: Thread + 'static>(
    thread: &Arc<T>,
    fd: i32,
) -> Result<i32> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        get_int_option(
            thread,
            fd,
            libc::IPPROTO_TCP,
            libc::TCP_KEEPINTVL,
            "get option TCP_KEEPINTVL failed",
        )
        .await
    }
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::Networking::WinSock::{IPPROTO_TCP, TCP_KEEPINTVL};
        get_int_option_win(
            thread,
            fd,
            IPPROTO_TCP,
            TCP_KEEPINTVL,
            "get option TCP_KEEPINTVL failed",
        )
        .await
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = (thread, fd);
        Err(UnsupportedOperationException("unsupported socket option".to_string()).into())
    }
}

pub(crate) async fn set_tcp_keepalive_intvl<T: Thread + 'static>(
    thread: &Arc<T>,
    fd: i32,
    value: i32,
) -> Result<()> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        set_int_option(
            thread,
            fd,
            libc::IPPROTO_TCP,
            libc::TCP_KEEPINTVL,
            value,
            "set option TCP_KEEPINTVL failed",
        )
        .await
    }
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::Networking::WinSock::{IPPROTO_TCP, TCP_KEEPINTVL};
        set_int_option_win(
            thread,
            fd,
            IPPROTO_TCP,
            TCP_KEEPINTVL,
            value,
            "set option TCP_KEEPINTVL failed",
        )
        .await
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = (thread, fd, value);
        Err(UnsupportedOperationException("unsupported socket option".to_string()).into())
    }
}

pub(crate) async fn get_tcp_keepalive_probes<T: Thread + 'static>(
    thread: &Arc<T>,
    fd: i32,
) -> Result<i32> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        get_int_option(
            thread,
            fd,
            libc::IPPROTO_TCP,
            libc::TCP_KEEPCNT,
            "get option TCP_KEEPCNT failed",
        )
        .await
    }
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::Networking::WinSock::{IPPROTO_TCP, TCP_KEEPCNT};
        get_int_option_win(
            thread,
            fd,
            IPPROTO_TCP,
            TCP_KEEPCNT,
            "get option TCP_KEEPCNT failed",
        )
        .await
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = (thread, fd);
        Err(UnsupportedOperationException("unsupported socket option".to_string()).into())
    }
}

pub(crate) async fn set_tcp_keepalive_probes<T: Thread + 'static>(
    thread: &Arc<T>,
    fd: i32,
    value: i32,
) -> Result<()> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        set_int_option(
            thread,
            fd,
            libc::IPPROTO_TCP,
            libc::TCP_KEEPCNT,
            value,
            "set option TCP_KEEPCNT failed",
        )
        .await
    }
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::Networking::WinSock::{IPPROTO_TCP, TCP_KEEPCNT};
        set_int_option_win(
            thread,
            fd,
            IPPROTO_TCP,
            TCP_KEEPCNT,
            value,
            "set option TCP_KEEPCNT failed",
        )
        .await
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = (thread, fd, value);
        Err(UnsupportedOperationException("unsupported socket option".to_string()).into())
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use ristretto_types::handles::{SocketHandle, SocketType};

    #[tokio::test]
    async fn test_socket_options_round_trip_and_errors() -> Result<()> {
        const TCP_FD: i32 = 51;
        const UDP_FD: i32 = 52;

        let (vm, thread) = crate::test::thread().await?;
        assert!(tcp_keepalive_supported());

        // Error mapping: ENOPROTOOPT -> UnsupportedOperationException, EBADF -> SocketException.
        assert!(matches!(
            socket_option_error("opt", &io::Error::from_raw_os_error(libc::ENOPROTOOPT)),
            Error::JavaError(UnsupportedOperationException(_))
        ));
        assert!(matches!(
            socket_option_error("opt", &io::Error::from_raw_os_error(libc::EBADF)),
            Error::JavaError(SocketException(_))
        ));

        // Raw syscall errors on invalid fd.
        assert!(get_raw_int_option(-1, libc::SOL_SOCKET, libc::SO_REUSEADDR).is_err());
        assert!(set_raw_int_option(-1, libc::SOL_SOCKET, libc::SO_REUSEADDR, 1).is_err());

        // Valid TCP socket keepalive round-trip.
        let tcp = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
        vm.socket_handles()
            .insert(TCP_FD, SocketHandle::new(SocketType::Raw(tcp)))
            .await?;
        set_tcp_keepalive_time(&thread, TCP_FD, 33).await?;
        assert_eq!(get_tcp_keepalive_time(&thread, TCP_FD).await?, 33);
        set_tcp_keepalive_intvl(&thread, TCP_FD, 11).await?;
        assert_eq!(get_tcp_keepalive_intvl(&thread, TCP_FD).await?, 11);
        set_tcp_keepalive_probes(&thread, TCP_FD, 4).await?;
        assert_eq!(get_tcp_keepalive_probes(&thread, TCP_FD).await?, 4);

        // Missing fd errors for both get and set.
        assert!(matches!(
            get_tcp_keepalive_time(&thread, i32::MAX).await,
            Err(Error::JavaError(SocketException(_)))
        ));
        assert!(matches!(
            set_tcp_keepalive_time(&thread, i32::MAX, 10).await,
            Err(Error::JavaError(SocketException(_)))
        ));

        // TCP option on UDP socket triggers syscall error in get_int_option & set_int_option.
        let udp = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
        vm.socket_handles()
            .insert(UDP_FD, SocketHandle::new(SocketType::Raw(udp)))
            .await?;
        assert!(get_tcp_keepalive_time(&thread, UDP_FD).await.is_err());
        assert!(set_tcp_keepalive_time(&thread, UDP_FD, 10).await.is_err());
        Ok(())
    }
}
