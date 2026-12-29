use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
#[cfg(not(target_os = "linux"))]
use ristretto_types::JavaError::UnsupportedOperationException;
#[cfg(target_os = "linux")]
use ristretto_types::VM;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[cfg(target_os = "linux")]
const AF_INET_SDP: libc::c_int = 27;

#[cfg(target_os = "linux")]
fn copy_sockopt<T>(from_fd: libc::c_int, to_fd: libc::c_int, optname: libc::c_int, mut val: T) {
    let mut len = u32::try_from(size_of::<T>()).unwrap_or(0);
    #[expect(unsafe_code)]
    // SAFETY: `val` points to `len` writable bytes matching `optname`.
    let rc = unsafe {
        libc::getsockopt(
            from_fd,
            libc::SOL_SOCKET,
            optname,
            (&raw mut val).cast(),
            &raw mut len,
        )
    };
    if rc == 0 {
        #[expect(unsafe_code)]
        // SAFETY: `val` points to `len` readable bytes returned by `getsockopt`.
        let _ = unsafe {
            libc::setsockopt(
                to_fd,
                libc::SOL_SOCKET,
                optname,
                (&raw const val).cast(),
                len,
            )
        };
    }
}

#[intrinsic_method("sun/net/sdp/SdpSupport.convert0(I)V", Any)]
pub async fn convert_0<T: Thread + 'static>(
    #[cfg_attr(not(target_os = "linux"), expect(unused_variables))] thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let fd = parameters.pop_int()?;

    #[cfg(target_os = "linux")]
    {
        use ristretto_types::JavaError::IoException;

        let vm = thread.vm()?;
        let Some(handle) = vm.socket_handles().get(&fd).await else {
            return Err(IoException("Bad file descriptor".to_string()).into());
        };
        let target_raw_fd = handle.socket_type.raw_fd();

        #[expect(unsafe_code)]
        // SAFETY: Creating a new `AF_INET_SDP` stream socket.
        let sdp_fd = unsafe { libc::socket(AF_INET_SDP, libc::SOCK_STREAM, 0) };
        if sdp_fd < 0 {
            let err = std::io::Error::last_os_error();
            return Err(IoException(format!("SDP socket creation failed: {err}")).into());
        }

        #[expect(unsafe_code)]
        // SAFETY: Querying and copying `O_NONBLOCK` flag between valid file descriptors.
        unsafe {
            let flags = libc::fcntl(target_raw_fd, libc::F_GETFL);
            if flags >= 0 && (flags & libc::O_NONBLOCK) != 0 {
                let sdp_flags = libc::fcntl(sdp_fd, libc::F_GETFL);
                if sdp_flags >= 0 {
                    let _ = libc::fcntl(sdp_fd, libc::F_SETFL, sdp_flags | libc::O_NONBLOCK);
                }
            }
        }

        copy_sockopt(target_raw_fd, sdp_fd, libc::SO_REUSEADDR, 0 as libc::c_int);
        copy_sockopt(target_raw_fd, sdp_fd, libc::SO_OOBINLINE, 0 as libc::c_int);
        copy_sockopt(target_raw_fd, sdp_fd, libc::SO_SNDBUF, 0 as libc::c_int);
        copy_sockopt(target_raw_fd, sdp_fd, libc::SO_RCVBUF, 0 as libc::c_int);
        copy_sockopt(
            target_raw_fd,
            sdp_fd,
            libc::SO_LINGER,
            libc::linger {
                l_onoff: 0,
                l_linger: 0,
            },
        );

        let dup_result = loop {
            #[expect(unsafe_code)]
            // SAFETY: Replacing `target_raw_fd` atomically with `sdp_fd`.
            let rc = unsafe { libc::dup2(sdp_fd, target_raw_fd) };
            if rc < 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                break Err(err);
            }
            break Ok(());
        };

        #[expect(unsafe_code)]
        // SAFETY: Closing the temporary `sdp_fd` descriptor after `dup2`.
        unsafe {
            libc::close(sdp_fd);
        }

        if let Err(err) = dup_result {
            return Err(IoException(format!("SDP convert failed: {err}")).into());
        }
        Ok(None)
    }

    #[cfg(not(target_os = "linux"))]
    {
        let _ = fd;
        Err(UnsupportedOperationException("SDP not supported on this platform".to_string()).into())
    }
}

#[intrinsic_method("sun/net/sdp/SdpSupport.create0()I", Any)]
pub async fn create_0<T: Thread + 'static>(
    #[cfg_attr(not(target_os = "linux"), expect(unused_variables))] thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    #[cfg(target_os = "linux")]
    {
        use ristretto_types::JavaError::IoException;
        use ristretto_types::handles::{SocketHandle, SocketType};
        use std::os::fd::FromRawFd;

        #[expect(unsafe_code)]
        // SAFETY: Creating a new `AF_INET_SDP` stream socket.
        let raw_fd = unsafe { libc::socket(AF_INET_SDP, libc::SOCK_STREAM, 0) };
        if raw_fd < 0 {
            let err = std::io::Error::last_os_error();
            return Err(IoException(format!("SDP socket creation failed: {err}")).into());
        }

        #[expect(unsafe_code)]
        // SAFETY: `raw_fd` is a freshly created socket descriptor transferred to `socket2::Socket`.
        let socket = unsafe { socket2::Socket::from_raw_fd(raw_fd) };
        let vm = thread.vm()?;
        let nio_fd = vm.next_nio_fd();
        vm.socket_handles()
            .insert(nio_fd, SocketHandle::new(SocketType::Raw(socket)))
            .await?;
        Ok(Some(Value::Int(nio_fd)))
    }

    #[cfg(not(target_os = "linux"))]
    {
        Err(UnsupportedOperationException("SDP not supported on this platform".to_string()).into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_convert_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = convert_0(thread, Parameters::new(vec![Value::Int(0)])).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_create_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = create_0(thread, Parameters::default()).await;
        #[cfg(not(target_os = "linux"))]
        assert!(matches!(
            result,
            Err(ristretto_types::Error::JavaError(
                UnsupportedOperationException(_)
            ))
        ));
        #[cfg(target_os = "linux")]
        let _ = result; // Succeeds only if InfiniBand SDP kernel module is loaded.
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn test_copy_sockopt_valid_and_invalid_fds() {
        use std::os::fd::AsRawFd;

        let from = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None)
            .expect("from socket");
        let to = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None)
            .expect("to socket");
        from.set_reuse_address(true).expect("set reuse address");

        copy_sockopt(
            from.as_raw_fd(),
            to.as_raw_fd(),
            libc::SO_REUSEADDR,
            0 as libc::c_int,
        );
        assert!(to.reuse_address().expect("get reuse address"));

        copy_sockopt(
            from.as_raw_fd(),
            to.as_raw_fd(),
            libc::SO_LINGER,
            libc::linger {
                l_onoff: 0,
                l_linger: 0,
            },
        );

        // Invalid fd exercises the getsockopt rc != 0 path without panicking.
        copy_sockopt(-1, to.as_raw_fd(), libc::SO_REUSEADDR, 0 as libc::c_int);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_convert_0_with_registered_socket_handle() -> Result<()> {
        use ristretto_types::handles::{SocketHandle, SocketType};

        let (vm, thread) = crate::test::thread().await?;
        let socket = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None)
            .expect("tcp socket");
        let nio_fd = vm.next_nio_fd();
        vm.socket_handles()
            .insert(nio_fd, SocketHandle::new(SocketType::Raw(socket)))
            .await?;

        let result = convert_0(thread, Parameters::new(vec![Value::Int(nio_fd)])).await;
        // On systems without the InfiniBand SDP kernel module this returns IoException after
        // looking up the handle and calling libc::socket(AF_INET_SDP, ...).
        let _ = result;
        let _ = vm.socket_handles().remove(&nio_fd).await;
        Ok(())
    }
}
