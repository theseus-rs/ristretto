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

#[intrinsic_method("java/net/SocketOutputStream.init()V", LessThanOrEqual(JAVA_17))]
pub fn init<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method(
    "java/net/SocketOutputStream.socketWrite0(Ljava/io/FileDescriptor;[BII)V",
    LessThanOrEqual(JAVA_17)
)]
pub async fn socket_write_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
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

    let data = {
        let arr_guard = buf.as_reference()?;
        if let ristretto_classloader::FlatReference::ByteArray(byte_array) = &*arr_guard {
            let off = usize::try_from(off).map_err(|e| InternalError(e.to_string()))?;
            let len = usize::try_from(len).map_err(|e| InternalError(e.to_string()))?;
            let end = off
                .checked_add(len)
                .ok_or_else(|| InternalError("SocketOutputStream range overflow".to_string()))?;
            #[expect(clippy::cast_sign_loss)]
            let data: Vec<u8> = bounds::range(byte_array, off..end, "SocketOutputStream.write")?
                .iter()
                .map(|&b| b as u8)
                .collect::<Vec<u8>>();
            data
        } else {
            return Err(InternalError("not a byte array".to_string()));
        }
    };

    let vm = thread.vm()?;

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
    let mut written = 0;
    while written < data.len() {
        let source = bounds::range_from(&data, written.., "SocketOutputStream.write")?;
        match stream.try_write(source) {
            Ok(0) => {
                return Err(
                    JavaError::SocketException("Socket write returned zero".to_string()).into(),
                );
            }
            Ok(count) => written += count,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                tokio::select! {
                    result = stream.writable() => result.map_err(|error| socket_io_error("write", error))?,
                    () = lifecycle.cancelled() => return Err(JavaError::SocketException("Socket closed".to_string()).into()),
                }
            }
            Err(error) => return Err(socket_io_error("write", error)),
        }
    }

    Ok(None)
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
    async fn test_socket_write_0() {
        let (_vm, thread) = crate::test::java17_thread().await.expect("thread");
        let result = socket_write_0(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_socket_write_0_null_fd_returns_socket_exception() {
        let (_vm, thread) = crate::test::java17_thread().await.expect("thread");
        let parameters = Parameters::new(vec![
            Value::Object(None),
            Value::Object(None),
            Value::Object(None),
            Value::Int(0),
            Value::Int(1),
        ]);
        let result = socket_write_0(thread, parameters).await;
        assert!(matches!(
            result,
            Err(ristretto_types::Error::JavaError(
                JavaError::SocketException(_)
            ))
        ));
    }

    #[tokio::test]
    async fn test_socket_write_0_loopback_and_errors() -> Result<()> {
        use crate::java::io::socketfiledescriptor::set_fd;
        use ristretto_classloader::Reference;
        use ristretto_types::handles::{SocketHandle, SocketType};
        use std::io::Read;

        let (vm, thread) = crate::test::java17_thread().await?;
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let client = std::net::TcpStream::connect(listener.local_addr()?)?;
        let (mut server, _) = listener.accept()?;
        client.set_nonblocking(true)?;

        let fd = vm.next_nio_fd();
        vm.socket_handles()
            .insert(
                fd,
                SocketHandle::new(SocketType::TcpStream(Arc::new(
                    tokio::net::TcpStream::from_std(client)?,
                ))),
            )
            .await?;
        let fd_obj = thread
            .object("java/io/FileDescriptor", "", &[] as &[Value])
            .await?;
        set_fd(&fd_obj, fd)?;

        let payload: Vec<i8> = b"xxworldyy".iter().map(|&b| b.cast_signed()).collect();
        let buf =
            Value::try_new_object_async(vm.garbage_collector(), Reference::from(payload)).await?;

        // Write slice [2..7] ("world")
        assert_eq!(
            socket_write_0(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    fd_obj.clone(),
                    buf.clone(),
                    Value::Int(2),
                    Value::Int(5),
                ]),
            )
            .await?,
            None
        );
        let mut received = [0u8; 5];
        server.read_exact(&mut received)?;
        assert_eq!(&received, b"world");

        // Non-byte-array buffer fails
        assert!(
            socket_write_0(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    fd_obj.clone(),
                    fd_obj.clone(),
                    Value::Int(0),
                    Value::Int(1),
                ]),
            )
            .await
            .is_err()
        );
        // Out of bounds fails
        assert!(
            socket_write_0(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    fd_obj.clone(),
                    buf.clone(),
                    Value::Int(20),
                    Value::Int(5),
                ]),
            )
            .await
            .is_err()
        );

        // Missing fd returns SocketException
        vm.socket_handles().remove(&fd).await;
        assert!(matches!(
            socket_write_0(
                thread,
                Parameters::new(vec![
                    Value::Object(None),
                    fd_obj,
                    buf,
                    Value::Int(0),
                    Value::Int(1),
                ]),
            )
            .await,
            Err(ristretto_types::Error::JavaError(
                JavaError::SocketException(_)
            ))
        ));
        Ok(())
    }
}
