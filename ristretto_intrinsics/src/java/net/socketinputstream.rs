use crate::bounds;
use crate::net_helpers::socket_io_error;
use ristretto_classfile::JAVA_17;
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::InternalError;
use ristretto_types::Thread;
use ristretto_types::{JavaError, Parameters, Result, VM};
use std::sync::Arc;

#[intrinsic_method("java/net/SocketInputStream.init()V", LessThanOrEqual(JAVA_17))]
pub fn init<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method(
    "java/net/SocketInputStream.socketRead0(Ljava/io/FileDescriptor;[BIII)I",
    LessThanOrEqual(JAVA_17)
)]
pub async fn socket_read_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let timeout = parameters.pop_int()?;
    let len = parameters.pop_int()?;
    let off = parameters.pop_int()?;
    let buf = parameters.pop()?;
    let fd_value = parameters.pop()?;
    let _this = parameters.pop()?;

    if fd_value.is_null() {
        return Err(JavaError::SocketException("Socket closed".to_string()).into());
    }
    let fd = {
        let guard = fd_value.as_object_ref()?;
        guard.value("fd")?.as_i32()?
    };

    let vm = thread.vm()?;
    let len_usize = usize::try_from(len).map_err(|e| InternalError(e.to_string()))?;
    let offset = usize::try_from(off).map_err(|e| InternalError(e.to_string()))?;
    if len_usize == 0 {
        return Ok(Some(Value::Int(0)));
    }
    let (stream, lifecycle) = {
        let handle = vm
            .socket_handles()
            .get(&fd)
            .await
            .ok_or_else(|| JavaError::SocketException("Socket closed".to_string()))?;
        (
            handle
                .socket_type
                .as_tcp_stream()
                .ok_or_else(|| JavaError::SocketException("Socket is not connected".to_string()))?
                .clone(),
            handle.lifecycle.clone(),
        )
    };
    let mut read_buf = vec![0u8; len_usize];
    let read_future = async {
        loop {
            match stream.try_read(&mut read_buf) {
                Ok(0) => return Ok((-1i32, Vec::new())),
                Ok(n) => {
                    read_buf.truncate(n);
                    return Ok((i32::try_from(n).unwrap_or(i32::MAX), read_buf));
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => stream
                    .readable()
                    .await
                    .map_err(|error| socket_io_error("read", error))?,
                Err(error) => return Err(socket_io_error("read", error)),
            }
        }
    };
    let result = if timeout > 0 {
        let duration = std::time::Duration::from_millis(u64::try_from(timeout)?);
        tokio::select! {
            result = tokio::time::timeout(duration, read_future) => result.map_err(|_| ristretto_types::Error::JavaError(JavaError::SocketTimeoutException("Read timed out".to_string())))?,
            () = lifecycle.cancelled() => return Err(JavaError::SocketException("Socket closed".to_string()).into()),
        }
    } else {
        tokio::select! {
            result = read_future => result,
            () = lifecycle.cancelled() => return Err(JavaError::SocketException("Socket closed".to_string()).into()),
        }
    }?;
    let (n, data) = result;
    if n > 0 {
        let mut arr_guard = buf.as_reference_mut()?;
        let ristretto_classloader::FlatReferenceMut::ByteArray(byte_array) = &mut *arr_guard else {
            return Err(InternalError("not a byte array".to_string()));
        };
        for (index, byte) in data.into_iter().enumerate() {
            *bounds::index_mut(
                byte_array,
                offset
                    .checked_add(index)
                    .ok_or_else(|| InternalError("SocketInputStream range overflow".into()))?,
                "SocketInputStream.read",
            )? = i8::from_ne_bytes(byte.to_ne_bytes());
        }
    }
    Ok(Some(Value::Int(n)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_init() -> Result<()> {
        let (_vm, thread) = crate::test::java17_thread().await?;
        let result = init(thread, Parameters::default())?;
        assert_eq!(None, result);
        Ok(())
    }

    #[tokio::test]
    async fn test_socket_read_0() {
        let (_vm, thread) = crate::test::java17_thread().await.expect("thread");
        let result = socket_read_0(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_socket_read_0_null_fd_returns_socket_exception() {
        let (_vm, thread) = crate::test::java17_thread().await.expect("thread");
        let parameters = Parameters::new(vec![
            Value::Object(None),
            Value::Object(None),
            Value::Object(None),
            Value::Int(0),
            Value::Int(1),
            Value::Int(0),
        ]);
        let result = socket_read_0(thread, parameters).await;
        assert!(matches!(
            result,
            Err(ristretto_types::Error::JavaError(
                JavaError::SocketException(_)
            ))
        ));
    }

    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_socket_read_0_loopback_timeout_eof_and_cancel() -> Result<()> {
        use crate::java::io::socketfiledescriptor::set_fd;
        use ristretto_classloader::Reference;
        use ristretto_types::handles::{SocketHandle, SocketType};
        use std::io::Write;

        let (vm, thread) = crate::test::java17_thread().await?;
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let client = std::net::TcpStream::connect(addr)?;
        let (mut server, _) = listener.accept()?;
        client.set_nonblocking(true)?;

        let fd = vm.next_nio_fd();
        let handle = SocketHandle::new(SocketType::TcpStream(Arc::new(
            tokio::net::TcpStream::from_std(client)?,
        )));
        vm.socket_handles().insert(fd, handle).await?;

        let fd_obj = thread
            .object("java/io/FileDescriptor", "", &[] as &[Value])
            .await?;
        set_fd(&fd_obj, fd)?;
        let buf =
            Value::try_new_object_async(vm.garbage_collector(), Reference::from(vec![0i8; 16]))
                .await?;

        // Zero-length read returns 0 immediately
        assert_eq!(
            socket_read_0(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    fd_obj.clone(),
                    buf.clone(),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                ]),
            )
            .await?,
            Some(Value::Int(0))
        );

        // Read with short timeout when no data -> SocketTimeoutException
        let timed_out = socket_read_0(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                fd_obj.clone(),
                buf.clone(),
                Value::Int(0),
                Value::Int(8),
                Value::Int(20),
            ]),
        )
        .await;
        assert!(matches!(
            timed_out,
            Err(ristretto_types::Error::JavaError(
                JavaError::SocketTimeoutException(_)
            ))
        ));

        // Write from server and read at offset 2 (timeout > 0 and timeout == 0)
        server.write_all(b"hello")?;
        let n = socket_read_0(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                fd_obj.clone(),
                buf.clone(),
                Value::Int(2),
                Value::Int(5),
                Value::Int(1000),
            ]),
        )
        .await?;
        assert_eq!(n, Some(Value::Int(5)));
        let bytes: Vec<u8> = buf
            .as_byte_vec_ref()?
            .iter()
            .skip(2)
            .take(5)
            .map(|b| b.cast_unsigned())
            .collect();
        assert_eq!(bytes, b"hello");

        // Close server -> peer EOF returns -1 (with timeout == 0)
        drop(server);
        let eof = socket_read_0(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                fd_obj.clone(),
                buf.clone(),
                Value::Int(0),
                Value::Int(4),
                Value::Int(0),
            ]),
        )
        .await?;
        assert_eq!(eof, Some(Value::Int(-1)));

        // Cancel lifecycle via SocketHandle::close -> SocketException("Socket closed")
        let listener2 = std::net::TcpListener::bind("127.0.0.1:0")?;
        let c2 = std::net::TcpStream::connect(listener2.local_addr()?)?;
        let (_s2, _) = listener2.accept()?;
        c2.set_nonblocking(true)?;
        let fd2 = vm.next_nio_fd();
        let h2 = SocketHandle::new(SocketType::TcpStream(Arc::new(
            tokio::net::TcpStream::from_std(c2)?,
        )));
        h2.close();
        vm.socket_handles().insert(fd2, h2).await?;
        let cancelled_fd_obj = thread
            .object("java/io/FileDescriptor", "", &[] as &[Value])
            .await?;
        set_fd(&cancelled_fd_obj, fd2)?;
        let cancelled = socket_read_0(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                cancelled_fd_obj,
                buf.clone(),
                Value::Int(0),
                Value::Int(4),
                Value::Int(0),
            ]),
        )
        .await;
        assert!(matches!(
            cancelled,
            Err(ristretto_types::Error::JavaError(
                JavaError::SocketException(_)
            ))
        ));

        // Missing fd -> SocketException
        vm.socket_handles().remove(&fd).await;
        vm.socket_handles().remove(&fd2).await;
        assert!(
            socket_read_0(
                thread,
                Parameters::new(vec![
                    Value::Object(None),
                    fd_obj,
                    buf,
                    Value::Int(0),
                    Value::Int(4),
                    Value::Int(0),
                ]),
            )
            .await
            .is_err()
        );
        Ok(())
    }
}
