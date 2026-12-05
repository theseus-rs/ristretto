use crate::java::io::socketfiledescriptor::get_fd;
use crate::jdk::net::socket_options::{
    get_tcp_keepalive_intvl, get_tcp_keepalive_probes, get_tcp_keepalive_time,
    set_tcp_keepalive_intvl, set_tcp_keepalive_probes, set_tcp_keepalive_time,
    tcp_keepalive_supported,
};
use ristretto_classfile::JAVA_8;
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaError::{NullPointerException, UnsupportedOperationException};
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

fn extract_fd(fd_val: &Value) -> Result<i32> {
    if fd_val.is_null() {
        return Err(NullPointerException(Some("fd is null".to_string())).into());
    }
    get_fd(fd_val)
}

#[intrinsic_method(
    "sun/net/ExtendedOptionsImpl.flowSupported()Z",
    LessThanOrEqual(JAVA_8)
)]
pub fn flow_supported<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(false)))
}

#[intrinsic_method(
    "sun/net/ExtendedOptionsImpl.getFlowOption(Ljava/io/FileDescriptor;Ljdk/net/SocketFlow;)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn get_flow_option<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _flow = parameters.pop_reference()?;
    let _fd = parameters.pop_reference()?;
    Err(UnsupportedOperationException("unsupported socket option".to_string()).into())
}

#[intrinsic_method(
    "sun/net/ExtendedOptionsImpl.getTcpKeepAliveIntvl(Ljava/io/FileDescriptor;)I",
    LessThanOrEqual(JAVA_8)
)]
pub async fn get_tcp_keep_alive_intvl<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let fd_val = parameters.pop()?;
    let fd = extract_fd(&fd_val)?;
    let val = get_tcp_keepalive_intvl(&thread, fd).await?;
    Ok(Some(Value::Int(val)))
}

#[intrinsic_method(
    "sun/net/ExtendedOptionsImpl.getTcpKeepAliveProbes(Ljava/io/FileDescriptor;)I",
    LessThanOrEqual(JAVA_8)
)]
pub async fn get_tcp_keep_alive_probes<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let fd_val = parameters.pop()?;
    let fd = extract_fd(&fd_val)?;
    let val = get_tcp_keepalive_probes(&thread, fd).await?;
    Ok(Some(Value::Int(val)))
}

#[intrinsic_method(
    "sun/net/ExtendedOptionsImpl.getTcpKeepAliveTime(Ljava/io/FileDescriptor;)I",
    LessThanOrEqual(JAVA_8)
)]
pub async fn get_tcp_keep_alive_time<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let fd_val = parameters.pop()?;
    let fd = extract_fd(&fd_val)?;
    let val = get_tcp_keepalive_time(&thread, fd).await?;
    Ok(Some(Value::Int(val)))
}

#[intrinsic_method("sun/net/ExtendedOptionsImpl.init()V", LessThanOrEqual(JAVA_8))]
pub fn init<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method(
    "sun/net/ExtendedOptionsImpl.keepAliveOptionsSupported()Z",
    LessThanOrEqual(JAVA_8)
)]
pub fn keep_alive_options_supported<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(tcp_keepalive_supported())))
}

#[intrinsic_method(
    "sun/net/ExtendedOptionsImpl.setFlowOption(Ljava/io/FileDescriptor;Ljdk/net/SocketFlow;)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn set_flow_option<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _flow = parameters.pop_reference()?;
    let _fd = parameters.pop_reference()?;
    Err(UnsupportedOperationException("unsupported socket option".to_string()).into())
}

#[intrinsic_method(
    "sun/net/ExtendedOptionsImpl.setTcpKeepAliveIntvl(Ljava/io/FileDescriptor;I)V",
    LessThanOrEqual(JAVA_8)
)]
pub async fn set_tcp_keep_alive_intvl<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value = parameters.pop_int()?;
    let fd_val = parameters.pop()?;
    let fd = extract_fd(&fd_val)?;
    set_tcp_keepalive_intvl(&thread, fd, value).await?;
    Ok(None)
}

#[intrinsic_method(
    "sun/net/ExtendedOptionsImpl.setTcpKeepAliveProbes(Ljava/io/FileDescriptor;I)V",
    LessThanOrEqual(JAVA_8)
)]
pub async fn set_tcp_keep_alive_probes<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value = parameters.pop_int()?;
    let fd_val = parameters.pop()?;
    let fd = extract_fd(&fd_val)?;
    set_tcp_keepalive_probes(&thread, fd, value).await?;
    Ok(None)
}

#[intrinsic_method(
    "sun/net/ExtendedOptionsImpl.setTcpKeepAliveTime(Ljava/io/FileDescriptor;I)V",
    LessThanOrEqual(JAVA_8)
)]
pub async fn set_tcp_keep_alive_time<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value = parameters.pop_int()?;
    let fd_val = parameters.pop()?;
    let fd = extract_fd(&fd_val)?;
    set_tcp_keepalive_time(&thread, fd, value).await?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_init_and_flow_unsupported() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        assert_eq!(init(Arc::clone(&thread), Parameters::default())?, None);
        assert_eq!(
            flow_supported(Arc::clone(&thread), Parameters::default())?,
            Some(Value::from(false))
        );
        assert!(
            get_flow_option(
                Arc::clone(&thread),
                Parameters::new(vec![Value::Object(None), Value::Object(None)]),
            )
            .is_err()
        );
        assert!(
            set_flow_option(
                Arc::clone(&thread),
                Parameters::new(vec![Value::Object(None), Value::Object(None)]),
            )
            .is_err()
        );
        assert_eq!(
            keep_alive_options_supported(thread, Parameters::default())?,
            Some(Value::from(tcp_keepalive_supported()))
        );
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn test_keepalive_round_trip_java8() -> Result<()> {
        use crate::java::io::socketfiledescriptor::set_fd;
        use ristretto_types::VM;
        use ristretto_types::handles::{SocketHandle, SocketType};
        use socket2::{Domain, Protocol, Socket, Type};

        let (vm, thread) = crate::test::java8_thread().await?;
        if !tcp_keepalive_supported() {
            return Ok(());
        }
        let socket = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
        vm.socket_handles()
            .insert(420, SocketHandle::new(SocketType::Raw(socket)))
            .await?;
        let fd_obj = thread.object("java/io/FileDescriptor", "", &[]).await?;
        set_fd(&fd_obj, 420)?;

        set_tcp_keep_alive_time(
            Arc::clone(&thread),
            Parameters::new(vec![fd_obj.clone(), Value::Int(60)]),
        )
        .await?;
        assert_eq!(
            get_tcp_keep_alive_time(Arc::clone(&thread), Parameters::new(vec![fd_obj.clone()]))
                .await?,
            Some(Value::Int(60))
        );

        set_tcp_keep_alive_intvl(
            Arc::clone(&thread),
            Parameters::new(vec![fd_obj.clone(), Value::Int(12)]),
        )
        .await?;
        assert_eq!(
            get_tcp_keep_alive_intvl(Arc::clone(&thread), Parameters::new(vec![fd_obj.clone()]))
                .await?,
            Some(Value::Int(12))
        );

        set_tcp_keep_alive_probes(
            Arc::clone(&thread),
            Parameters::new(vec![fd_obj.clone(), Value::Int(4)]),
        )
        .await?;
        assert_eq!(
            get_tcp_keep_alive_probes(thread, Parameters::new(vec![fd_obj])).await?,
            Some(Value::Int(4))
        );
        Ok(())
    }
}
