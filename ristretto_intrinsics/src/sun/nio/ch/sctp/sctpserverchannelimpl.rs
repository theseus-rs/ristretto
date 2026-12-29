use super::sctpnet::{build_socket_address, duplicate_socket, socket_info};
use crate::java::io::socketfiledescriptor::set_fd;
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::InternalError;
use ristretto_types::handles::{SocketHandle, SocketType};
use ristretto_types::{JavaError, Parameters, Result, Thread, VM};
use socket2::{SockAddr, Socket};
use std::sync::Arc;

#[expect(
    clippy::needless_pass_by_value,
    reason = "ownership keeps the duplicated listener alive for the entire blocking operation"
)]
fn accept_socket(
    listener: Socket,
    non_blocking: bool,
) -> std::io::Result<Option<(Socket, SockAddr)>> {
    loop {
        match listener.accept() {
            Ok(connection) => return Ok(Some(connection)),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if non_blocking {
                    return Ok(None);
                }
                let mut descriptor = libc::pollfd {
                    fd: std::os::fd::AsRawFd::as_raw_fd(&listener),
                    events: libc::POLLIN,
                    revents: 0,
                };
                #[expect(unsafe_code)]
                // SAFETY: descriptor is writable and the array length is exactly one.
                let result = unsafe { libc::poll(&raw mut descriptor, 1, -1) };
                if result < 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Err(error) if error.raw_os_error() == Some(libc::ECONNABORTED) => {}
            Err(error) if error.raw_os_error() == Some(libc::EINTR) => {
                return Err(error);
            }
            Err(error) => return Err(error),
        }
    }
}

#[intrinsic_method(
    "sun/nio/ch/sctp/SctpServerChannelImpl.accept0(Ljava/io/FileDescriptor;Ljava/io/FileDescriptor;[Ljava/net/InetSocketAddress;)I",
    LessThanOrEqual(JAVA_11)
)]
pub async fn accept0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let addresses = parameters.pop()?;
    let new_fd_value = parameters.pop()?;
    let server_fd_value = parameters.pop()?;
    let server_fd = crate::java::io::socketfiledescriptor::get_fd(&server_fd_value)?;
    let vm = thread.vm()?;
    let info = socket_info(&vm, server_fd).await?;
    let listener = duplicate_socket(info.raw_fd, "duplicate SCTP listener for accept")?;
    let accepted = tokio::task::spawn_blocking(move || accept_socket(listener, info.non_blocking))
        .await
        .map_err(|error| InternalError(format!("SCTP accept task failed: {error}")))?;
    let accepted = match accepted {
        Ok(accepted) => accepted,
        Err(error) if error.raw_os_error() == Some(libc::EINTR) => {
            return Ok(Some(Value::Int(-3)));
        }
        Err(error) => {
            return Err(JavaError::IoException(format!("SCTP accept failed: {error}")).into());
        }
    };
    let Some((socket, address)) = accepted else {
        return Ok(Some(Value::Int(-2)));
    };

    let (bytes, port, scope_id) = if let Some(address) = address.as_socket_ipv4() {
        (address.ip().octets().to_vec(), address.port(), 0)
    } else if let Some(address) = address.as_socket_ipv6() {
        if let Some(ipv4) = address.ip().to_ipv4_mapped() {
            (ipv4.octets().to_vec(), address.port(), 0)
        } else {
            (
                address.ip().octets().to_vec(),
                address.port(),
                address.scope_id(),
            )
        }
    } else {
        return Err(InternalError(
            "SCTP accept returned a non-IP peer address".to_string(),
        ));
    };

    let new_fd = vm.next_nio_fd();
    set_fd(&new_fd_value, new_fd)?;
    let mut handle = SocketHandle::new(SocketType::Raw(socket));
    handle.is_ipv6 = info.is_ipv6;
    vm.socket_handles().insert(new_fd, handle).await?;

    let address = build_socket_address(&thread, bytes, port, scope_id).await?;
    let mut guard = addresses.as_reference_mut()?;
    let ristretto_classloader::FlatReferenceMut::Array(array) = &mut *guard else {
        return Err(InternalError(
            "accept0 expected InetSocketAddress[]".to_string(),
        ));
    };
    if array.is_empty() {
        return Err(InternalError(
            "accept0 requires a one-element address array".to_string(),
        ));
    }
    array.set(0, address)?;
    Ok(Some(Value::Int(1)))
}

#[intrinsic_method(
    "sun/nio/ch/sctp/SctpServerChannelImpl.initIDs()V",
    LessThanOrEqual(JAVA_11)
)]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_accept_rejects_missing_parameters() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        assert!(accept0(thread, Parameters::default()).await.is_err());
    }

    #[tokio::test]
    async fn test_init_ids() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(None, init_ids(thread, Parameters::default())?);
        Ok(())
    }

    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_accept0_nonblocking_ipv6_and_error_paths() -> Result<()> {
        use super::super::sctpnet::{
            bindx, close_0, connect_0, get_local_addresses_0, init, listen_0, socket_0,
        };
        use ristretto_classloader::Reference;
        use std::net::Ipv6Addr;

        let (vm, thread) = crate::test::thread().await?;
        let _ = init(thread.clone(), Parameters::default())?;

        let server_fd = match socket_0(thread.clone(), Parameters::new(vec![Value::from(true)]))
            .await
        {
            Ok(Some(Value::Int(fd))) => fd,
            Err(ristretto_types::Error::JavaError(JavaError::UnsupportedOperationException(_))) => {
                return Ok(());
            }
            Err(error) => return Err(error),
            Ok(other) => return Err(InternalError(format!("unexpected socket_0: {other:?}"))),
        };

        let server_fd_obj = thread
            .object("java.io.FileDescriptor", "", &[] as &[Value])
            .await?;
        set_fd(&server_fd_obj, server_fd)?;
        let new_fd_obj = thread
            .object("java.io.FileDescriptor", "", &[] as &[Value])
            .await?;
        let isa_cls = thread.class("[Ljava/net/InetSocketAddress;").await?;
        let isa_arr = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::try_from((isa_cls.clone(), vec![Value::Object(None)]))?,
        )
        .await?;

        // Calling accept0 on a non-listening socket fails with IoException
        assert!(
            accept0(
                thread.clone(),
                Parameters::new(vec![
                    server_fd_obj.clone(),
                    new_fd_obj.clone(),
                    isa_arr.clone(),
                ]),
            )
            .await
            .is_err()
        );

        // Bind to IPv6 loopback ::1 (falls back cleanly if IPv6 is unavailable)
        let lo6_bytes: Box<[i8]> = Ipv6Addr::LOCALHOST
            .octets()
            .iter()
            .map(|&b| b.cast_signed())
            .collect();
        let lo6_arr = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::ByteArray(lo6_bytes.into()),
        )
        .await?;
        let lo6 = thread
            .try_invoke(
                "java.net.InetAddress",
                "getByAddress([B)Ljava/net/InetAddress;",
                &[lo6_arr],
            )
            .await?;
        let inet_cls = thread.class("[Ljava/net/InetAddress;").await?;
        let inet_arr = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::try_from((inet_cls, vec![lo6.clone()]))?,
        )
        .await?;
        if bindx(
            thread.clone(),
            Parameters::new(vec![
                Value::Int(server_fd),
                inet_arr,
                Value::Int(0),
                Value::Int(1),
                Value::from(true),
                Value::from(true),
            ]),
        )
        .await
        .is_err()
        {
            close_0(thread, Parameters::new(vec![Value::Int(server_fd)])).await?;
            return Ok(());
        }
        let local_addrs =
            get_local_addresses_0(thread.clone(), Parameters::new(vec![Value::Int(server_fd)]))
                .await?
                .expect("local addrs");
        let first_addr = {
            let guard = local_addrs.as_reference()?;
            let ristretto_classloader::FlatReference::Array(arr) = &*guard else {
                return Err(InternalError("expected SocketAddress[]".to_string()));
            };
            arr.get(0).expect("first addr")
        };
        let port = thread
            .try_invoke("java.net.InetSocketAddress", "getPort()I", &[first_addr])
            .await?
            .as_i32()?;
        listen_0(
            thread.clone(),
            Parameters::new(vec![Value::Int(server_fd), Value::Int(8)]),
        )
        .await?;

        // Non-blocking accept with no client returns -2
        {
            let mut guard = vm
                .socket_handles()
                .get_mut(&server_fd)
                .await
                .expect("handle");
            guard.non_blocking = true;
            #[expect(unsafe_code)]
            // SAFETY: `raw` is a valid open socket fd owned by `guard`.
            unsafe {
                let raw = guard.socket_type.raw_fd();
                let flags = libc::fcntl(raw, libc::F_GETFL);
                libc::fcntl(raw, libc::F_SETFL, flags | libc::O_NONBLOCK);
            }
        }
        let nb_res = accept0(
            thread.clone(),
            Parameters::new(vec![
                server_fd_obj.clone(),
                new_fd_obj.clone(),
                isa_arr.clone(),
            ]),
        )
        .await?
        .expect("nonblocking accept")
        .as_i32()?;
        assert_eq!(nb_res, -2);

        // Restore blocking mode, connect a client, and accept IPv6 peer
        {
            let mut guard = vm
                .socket_handles()
                .get_mut(&server_fd)
                .await
                .expect("handle");
            guard.non_blocking = false;
            #[expect(unsafe_code)]
            // SAFETY: `raw` is a valid open socket fd owned by `guard`.
            unsafe {
                let raw = guard.socket_type.raw_fd();
                let flags = libc::fcntl(raw, libc::F_GETFL);
                libc::fcntl(raw, libc::F_SETFL, flags & !libc::O_NONBLOCK);
            }
        }
        let client_fd = socket_0(thread.clone(), Parameters::new(vec![Value::from(true)]))
            .await?
            .expect("client fd")
            .as_i32()?;
        connect_0(
            thread.clone(),
            Parameters::new(vec![Value::Int(client_fd), lo6.clone(), Value::Int(port)]),
        )
        .await?;

        // Empty address array fails after accept
        let empty_arr = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::try_from((isa_cls, Vec::<Value>::new()))?,
        )
        .await?;
        assert!(
            accept0(
                thread.clone(),
                Parameters::new(vec![server_fd_obj.clone(), new_fd_obj.clone(), empty_arr]),
            )
            .await
            .is_err()
        );

        // Connect second client and accept cleanly with 1-element array
        let client_fd2 = socket_0(thread.clone(), Parameters::new(vec![Value::from(true)]))
            .await?
            .expect("client fd2")
            .as_i32()?;
        connect_0(
            thread.clone(),
            Parameters::new(vec![Value::Int(client_fd2), lo6, Value::Int(port)]),
        )
        .await?;
        let ok_res = accept0(
            thread.clone(),
            Parameters::new(vec![server_fd_obj, new_fd_obj.clone(), isa_arr]),
        )
        .await?
        .expect("accept ipv6")
        .as_i32()?;
        assert_eq!(ok_res, 1);
        let accepted_fd = crate::java::io::socketfiledescriptor::get_fd(&new_fd_obj)?;

        close_0(
            thread.clone(),
            Parameters::new(vec![Value::Int(accepted_fd)]),
        )
        .await?;
        close_0(
            thread.clone(),
            Parameters::new(vec![Value::Int(client_fd2)]),
        )
        .await?;
        close_0(thread.clone(), Parameters::new(vec![Value::Int(client_fd)])).await?;
        close_0(thread, Parameters::new(vec![Value::Int(server_fd)])).await?;
        Ok(())
    }
}
