//! Shared cross-platform TCP keepalive and extended socket-option helpers.

#[cfg(not(target_family = "wasm"))]
use ristretto_types::JavaError::SocketException;
use ristretto_types::JavaError::UnsupportedOperationException;
#[cfg(not(target_family = "wasm"))]
use ristretto_types::{Error, VM};
use ristretto_types::{Result, Thread};
#[cfg(not(target_family = "wasm"))]
use socket2::{Domain, Protocol, Socket, Type};
#[cfg(not(target_family = "wasm"))]
use std::io;
use std::sync::Arc;

#[cfg(all(unix, not(target_family = "wasm")))]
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
#[expect(
    clippy::cast_possible_truncation,
    reason = "size_of::<i32>() == 4 fits in i32"
)]
pub(crate) fn get_raw_int_option_win(raw_sock: usize, level: i32, option: i32) -> io::Result<i32> {
    use windows_sys::Win32::Networking::WinSock::{SOCKET_ERROR, WSAGetLastError, getsockopt};

    let mut value = 0i32;
    let mut length = size_of::<i32>() as i32;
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
#[expect(
    clippy::cast_possible_truncation,
    reason = "size_of::<i32>() == 4 fits in i32"
)]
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
            size_of::<i32>() as i32,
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
