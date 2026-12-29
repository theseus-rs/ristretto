use super::socket::finish_connect;
use crate::java::io::socketfiledescriptor::get_fd;
use crate::sun::nio::ch::socketdispatcher::socket_wait_interrupted;
use ristretto_classfile::JAVA_17;
use ristretto_classfile::VersionSpecification::{Any, GreaterThanOrEqual};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::InternalError;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result, VM};
use std::cmp::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[cfg(unix)]
#[expect(unsafe_code)]
pub(in crate::sun::nio) fn poll_once(
    raw: std::os::fd::RawFd,
    events: i16,
    timeout: i32,
) -> std::io::Result<i32> {
    let mut descriptor = libc::pollfd {
        fd: raw,
        events,
        revents: 0,
    };
    // SAFETY: descriptor points to one initialized pollfd value.
    let result = unsafe { libc::poll(&raw mut descriptor, 1, timeout) };
    match result.cmp(&0) {
        Ordering::Greater => Ok(i32::from(descriptor.revents)),
        Ordering::Equal => Ok(0),
        Ordering::Less => Err(std::io::Error::last_os_error()),
    }
}

#[cfg(windows)]
#[expect(unsafe_code)]
pub(in crate::sun::nio::ch) fn poll_once(
    raw: std::os::windows::io::RawSocket,
    events: i16,
    timeout: i32,
) -> std::io::Result<i32> {
    use windows_sys::Win32::Networking::WinSock::{WSAGetLastError, WSAPOLLFD, WSAPoll};
    let mut descriptor = WSAPOLLFD {
        fd: usize::try_from(raw).unwrap_or(usize::MAX),
        events,
        revents: 0,
    };
    // SAFETY: descriptor points to one initialized WSAPOLLFD value.
    let result = unsafe { WSAPoll(&raw mut descriptor, 1, timeout) };
    match result.cmp(&0) {
        Ordering::Greater => Ok(i32::from(descriptor.revents)),
        Ordering::Equal => Ok(0),
        Ordering::Less => {
            // SAFETY: WSAGetLastError has no pointer arguments.
            let code = unsafe { WSAGetLastError() };
            Err(std::io::Error::from_raw_os_error(code))
        }
    }
}

#[intrinsic_method("sun/nio/ch/Net.poll(Ljava/io/FileDescriptor;IJ)I", Any)]
pub async fn poll<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let timeout = parameters.pop_long()?;
    let events = parameters.pop_int()?;
    let fd_value = parameters.pop()?;
    let vm = thread.vm()?;
    let fd = get_fd(&fd_value)?;

    // Get the raw fd for the OS-level poll; return 0 if closed concurrently.
    let Some(guard) = vm.socket_handles().get(&fd).await else {
        return Ok(Some(Value::Int(0)));
    };
    #[cfg(unix)]
    let raw_handle = guard.socket_type.raw_fd();
    #[cfg(windows)]
    let raw_handle = guard.socket_type.raw_socket();
    drop(guard);

    // Use spawn_blocking to do OS-level poll syscall
    let timeout_ms = if timeout < -1 {
        -1
    } else {
        i32::try_from(timeout).unwrap_or(i32::MAX)
    };

    #[expect(clippy::cast_possible_truncation)]
    let poll_events = events as i16;
    let deadline = if timeout_ms < 0 {
        None
    } else {
        Instant::now().checked_add(Duration::from_millis(
            u64::try_from(timeout_ms).unwrap_or_default(),
        ))
    };
    loop {
        let interval = deadline.map_or(100, |deadline| {
            i32::try_from(
                deadline
                    .saturating_duration_since(Instant::now())
                    .as_millis()
                    .min(100),
            )
            .unwrap_or(100)
        });
        let result =
            tokio::task::spawn_blocking(move || poll_once(raw_handle, poll_events, interval))
                .await
                .map_err(|error| InternalError(format!("poll task failed: {error}")))?;
        match result {
            Ok(ready) if ready != 0 => return Ok(Some(Value::Int(ready))),
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {
                return Ok(Some(Value::Int(0)));
            }
            Err(error) => {
                return Err(ristretto_types::JavaError::SocketException(error.to_string()).into());
            }
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline)
            || socket_wait_interrupted(&thread, fd).await?
        {
            return Ok(Some(Value::Int(0)));
        }
    }
}

#[intrinsic_method(
    "sun/nio/ch/Net.pollConnect(Ljava/io/FileDescriptor;J)Z",
    GreaterThanOrEqual(JAVA_17)
)]
pub async fn poll_connect<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let timeout = parameters.pop_long()?;
    let fd_value = parameters.pop()?;
    let vm = thread.vm()?;
    let fd = get_fd(&fd_value)?;
    if vm.socket_handles().get(&fd).await.is_none() {
        return Ok(Some(Value::from(false)));
    }
    if finish_connect(&*vm, fd).await? {
        return Ok(Some(Value::from(true)));
    }
    let handle = vm
        .socket_handles()
        .get(&fd)
        .await
        .ok_or_else(|| InternalError(format!("socket not found for fd {fd}")))?;
    #[cfg(unix)]
    let raw = handle.socket_type.raw_fd();
    #[cfg(windows)]
    let raw = handle.socket_type.raw_socket();
    drop(handle);
    let timeout = if timeout < -1 {
        -1
    } else {
        i32::try_from(timeout).unwrap_or(i32::MAX)
    };
    let deadline = if timeout < 0 {
        None
    } else {
        Instant::now().checked_add(Duration::from_millis(
            u64::try_from(timeout).unwrap_or_default(),
        ))
    };
    #[cfg(unix)]
    let events = libc::POLLOUT;
    #[cfg(windows)]
    let events = windows_sys::Win32::Networking::WinSock::POLLOUT;
    loop {
        let interval = deadline.map_or(100, |deadline| {
            i32::try_from(
                deadline
                    .saturating_duration_since(Instant::now())
                    .as_millis()
                    .min(100),
            )
            .unwrap_or(100)
        });
        let result = tokio::task::spawn_blocking(move || poll_once(raw, events, interval))
            .await
            .map_err(|error| InternalError(format!("pollConnect task failed: {error}")))?;
        match result {
            Ok(ready) if ready != 0 && finish_connect(&*vm, fd).await? => {
                return Ok(Some(Value::from(true)));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {
                return Ok(Some(Value::from(false)));
            }
            Err(error) => {
                return Err(ristretto_types::JavaError::IoException(error.to_string()).into());
            }
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline)
            || socket_wait_interrupted(&thread, fd).await?
        {
            return Ok(Some(Value::from(false)));
        }
    }
}

#[intrinsic_method("sun/nio/ch/Net.pollconnValue()S", Any)]
pub fn pollconn_value<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    #[cfg(unix)]
    let value = libc::POLLOUT;
    #[cfg(windows)]
    let value = windows_sys::Win32::Networking::WinSock::POLLOUT;
    Ok(Some(Value::Int(i32::from(value))))
}

#[intrinsic_method("sun/nio/ch/Net.pollerrValue()S", Any)]
pub fn pollerr_value<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    #[cfg(unix)]
    let value = libc::POLLERR;
    #[cfg(windows)]
    let value = windows_sys::Win32::Networking::WinSock::POLLERR;
    Ok(Some(Value::Int(i32::from(value))))
}

#[intrinsic_method("sun/nio/ch/Net.pollhupValue()S", Any)]
pub fn pollhup_value<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    #[cfg(unix)]
    let value = libc::POLLHUP;
    #[cfg(windows)]
    let value = windows_sys::Win32::Networking::WinSock::POLLHUP;
    Ok(Some(Value::Int(i32::from(value))))
}

#[intrinsic_method("sun/nio/ch/Net.pollinValue()S", Any)]
pub fn pollin_value<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    #[cfg(unix)]
    let value = libc::POLLIN;
    #[cfg(windows)]
    let value = windows_sys::Win32::Networking::WinSock::POLLIN;
    Ok(Some(Value::Int(i32::from(value))))
}

#[intrinsic_method("sun/nio/ch/Net.pollnvalValue()S", Any)]
pub fn pollnval_value<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    #[cfg(unix)]
    let value = libc::POLLNVAL;
    #[cfg(windows)]
    let value = windows_sys::Win32::Networking::WinSock::POLLNVAL;
    Ok(Some(Value::Int(i32::from(value))))
}

#[intrinsic_method("sun/nio/ch/Net.polloutValue()S", Any)]
pub fn pollout_value<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    #[cfg(unix)]
    let value = libc::POLLOUT;
    #[cfg(windows)]
    let value = windows_sys::Win32::Networking::WinSock::POLLOUT;
    Ok(Some(Value::Int(i32::from(value))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_poll() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = poll(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_poll_connect() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = poll_connect(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_poll_and_poll_connect_on_closed_fd() -> Result<()> {
        let (_vm, thread) = crate::test::java17_thread().await?;
        let descriptor = thread
            .object("java.io.FileDescriptor", "", &[] as &[Value])
            .await?;
        crate::java::io::socketfiledescriptor::set_fd(&descriptor, -1)?;

        let poll_result = poll(
            thread.clone(),
            Parameters::new(vec![descriptor.clone(), Value::Int(1), Value::Long(0)]),
        )
        .await?;
        assert_eq!(Some(Value::Int(0)), poll_result);

        let connect_result =
            poll_connect(thread, Parameters::new(vec![descriptor, Value::Long(0)])).await?;
        assert_eq!(Some(Value::from(false)), connect_result);
        Ok(())
    }

    #[tokio::test]
    async fn test_pollconn_value() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = pollconn_value(thread, Parameters::default())?;
        #[cfg(unix)]
        let expected = libc::POLLOUT;
        #[cfg(windows)]
        let expected = windows_sys::Win32::Networking::WinSock::POLLOUT;
        assert_eq!(Some(Value::Int(i32::from(expected))), result);
        Ok(())
    }

    #[tokio::test]
    async fn test_pollerr_value() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = pollerr_value(thread, Parameters::default())?;
        #[cfg(unix)]
        let expected = libc::POLLERR;
        #[cfg(windows)]
        let expected = windows_sys::Win32::Networking::WinSock::POLLERR;
        assert_eq!(Some(Value::Int(i32::from(expected))), result);
        Ok(())
    }

    #[tokio::test]
    async fn test_pollhup_value() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = pollhup_value(thread, Parameters::default())?;
        #[cfg(unix)]
        let expected = libc::POLLHUP;
        #[cfg(windows)]
        let expected = windows_sys::Win32::Networking::WinSock::POLLHUP;
        assert_eq!(Some(Value::Int(i32::from(expected))), result);
        Ok(())
    }

    #[tokio::test]
    async fn test_pollin_value() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = pollin_value(thread, Parameters::default())?;
        #[cfg(unix)]
        let expected = libc::POLLIN;
        #[cfg(windows)]
        let expected = windows_sys::Win32::Networking::WinSock::POLLIN;
        assert_eq!(Some(Value::Int(i32::from(expected))), result);
        Ok(())
    }

    #[tokio::test]
    async fn test_pollnval_value() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = pollnval_value(thread, Parameters::default())?;
        #[cfg(unix)]
        let expected = libc::POLLNVAL;
        #[cfg(windows)]
        let expected = windows_sys::Win32::Networking::WinSock::POLLNVAL;
        assert_eq!(Some(Value::Int(i32::from(expected))), result);
        Ok(())
    }

    #[tokio::test]
    async fn test_pollout_value() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = pollout_value(thread, Parameters::default())?;
        #[cfg(unix)]
        let expected = libc::POLLOUT;
        #[cfg(windows)]
        let expected = windows_sys::Win32::Networking::WinSock::POLLOUT;
        assert_eq!(Some(Value::Int(i32::from(expected))), result);
        Ok(())
    }

    #[tokio::test]
    async fn test_poll_and_poll_connect_live_loopback() -> Result<()> {
        use crate::java::io::socketfiledescriptor::set_fd;
        use ristretto_types::handles::{SocketHandle, SocketType};
        use socket2::{Domain, Protocol, Socket, Type};
        use std::io::Write;

        let (vm, thread) = crate::test::thread().await?;
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let client = std::net::TcpStream::connect(addr)?;
        let (mut server, _) = listener.accept()?;
        client.set_nonblocking(true)?;

        let client_fd = vm.next_nio_fd();
        vm.socket_handles()
            .insert(
                client_fd,
                SocketHandle::new(SocketType::TcpStream(Arc::new(
                    tokio::net::TcpStream::from_std(client)?,
                ))),
            )
            .await?;
        let fd_obj = thread
            .object("java/io/FileDescriptor", "", &[] as &[Value])
            .await?;
        set_fd(&fd_obj, client_fd)?;

        #[cfg(unix)]
        let (pollin, pollout) = (i32::from(libc::POLLIN), i32::from(libc::POLLOUT));
        #[cfg(windows)]
        let (pollin, pollout) = (
            i32::from(windows_sys::Win32::Networking::WinSock::POLLIN),
            i32::from(windows_sys::Win32::Networking::WinSock::POLLOUT),
        );

        // Ready immediately for POLLOUT
        let out_ready = poll(
            thread.clone(),
            Parameters::new(vec![fd_obj.clone(), Value::Int(pollout), Value::Long(100)]),
        )
        .await?
        .expect("pollout")
        .as_i32()?;
        assert_ne!(out_ready & pollout, 0);

        // Times out with 0 for POLLIN when no data sent
        let in_timeout = poll(
            thread.clone(),
            Parameters::new(vec![fd_obj.clone(), Value::Int(pollin), Value::Long(15)]),
        )
        .await?
        .expect("pollin timeout")
        .as_i32()?;
        assert_eq!(in_timeout, 0);

        // Write from server -> POLLIN returns ready with negative timeout (-1)
        server.write_all(b"x")?;
        let in_ready = poll(
            thread.clone(),
            Parameters::new(vec![fd_obj.clone(), Value::Int(pollin), Value::Long(-1)]),
        )
        .await?
        .expect("pollin ready")
        .as_i32()?;
        assert_ne!(in_ready & pollin, 0);

        // poll_connect on already-connected TcpStream returns true
        assert_eq!(
            poll_connect(
                thread.clone(),
                Parameters::new(vec![fd_obj, Value::Long(50)]),
            )
            .await?,
            Some(Value::from(true))
        );

        // poll_connect on raw non-blocking connecting socket
        let raw_cli = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
        raw_cli.set_nonblocking(true)?;
        let _ = raw_cli.connect(&socket2::SockAddr::from(addr));
        let raw_fd = vm.next_nio_fd();
        vm.socket_handles()
            .insert(raw_fd, SocketHandle::new(SocketType::Raw(raw_cli)))
            .await?;
        let raw_fd_obj = thread
            .object("java/io/FileDescriptor", "", &[] as &[Value])
            .await?;
        set_fd(&raw_fd_obj, raw_fd)?;
        let connected = poll_connect(
            thread.clone(),
            Parameters::new(vec![raw_fd_obj, Value::Long(200)]),
        )
        .await?
        .expect("raw poll_connect")
        .as_bool()?;
        assert!(connected);

        // poll_connect on an unconnected raw socket times out and returns false
        let idle_raw = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
        let idle_fd = vm.next_nio_fd();
        vm.socket_handles()
            .insert(idle_fd, SocketHandle::new(SocketType::Raw(idle_raw)))
            .await?;
        let idle_obj = thread
            .object("java/io/FileDescriptor", "", &[] as &[Value])
            .await?;
        set_fd(&idle_obj, idle_fd)?;
        let idle_res =
            poll_connect(thread, Parameters::new(vec![idle_obj, Value::Long(15)])).await?;
        assert_eq!(idle_res, Some(Value::from(false)));

        vm.socket_handles().remove(&client_fd).await;
        vm.socket_handles().remove(&raw_fd).await;
        vm.socket_handles().remove(&idle_fd).await;
        Ok(())
    }
}
