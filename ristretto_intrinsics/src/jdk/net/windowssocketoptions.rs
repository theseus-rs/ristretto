use crate::jdk::net::socket_options::{
    get_raw_int_option_win, get_tcp_keepalive_intvl, get_tcp_keepalive_probes,
    get_tcp_keepalive_time, set_raw_int_option_win, set_tcp_keepalive_intvl,
    set_tcp_keepalive_probes, set_tcp_keepalive_time, socket_option_error, tcp_keepalive_supported,
};
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classfile::{JAVA_17, JAVA_21};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread, VM};
use std::io;
use std::sync::Arc;
use windows_sys::Win32::Networking::WinSock::{
    IP_DONTFRAGMENT, IP_MTU_DISCOVER, IP_PMTUDISC_DO, IP_PMTUDISC_DONT, IPPROTO_IP, IPPROTO_IPV6,
    IPV6_DONTFRAG, IPV6_MTU_DISCOVER, WSAEBADF, WSAENOPROTOOPT,
};

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "jdk/net/WindowsSocketOptions.getIpDontFragment0(IZ)Z",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn get_ip_dont_fragment_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    const MESSAGE: &str = "get option IP_DONTFRAGMENT failed";
    let is_ipv6 = parameters.pop_bool()?;
    let fd = parameters.pop_int()?;
    let vm = thread.vm()?;
    let handle = vm
        .socket_handles()
        .get(&fd)
        .await
        .ok_or_else(|| socket_option_error(MESSAGE, &io::Error::from_raw_os_error(WSAEBADF)))?;
    let raw_sock = usize::try_from(handle.socket_type.raw_socket()).unwrap_or(usize::MAX);
    let (level, mtu_opt, df_opt) = if is_ipv6 {
        (IPPROTO_IPV6, IPV6_MTU_DISCOVER, IPV6_DONTFRAG)
    } else {
        (IPPROTO_IP, IP_MTU_DISCOVER, IP_DONTFRAGMENT)
    };
    match get_raw_int_option_win(raw_sock, level, mtu_opt) {
        Ok(val) => Ok(Some(Value::from(val == IP_PMTUDISC_DO))),
        Err(err) if err.raw_os_error() == Some(WSAENOPROTOOPT) => {
            let val = get_raw_int_option_win(raw_sock, level, df_opt)
                .map_err(|e| socket_option_error(MESSAGE, &e))?;
            Ok(Some(Value::from(val != 0)))
        }
        Err(err) => Err(socket_option_error(MESSAGE, &err)),
    }
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "jdk/net/WindowsSocketOptions.getTcpKeepAliveIntvl0(I)I",
    GreaterThanOrEqual(JAVA_17)
)]
pub async fn get_tcp_keep_alive_intvl_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let fd = parameters.pop_int()?;
    let val = get_tcp_keepalive_intvl(&thread, fd).await?;
    Ok(Some(Value::Int(val)))
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "jdk/net/WindowsSocketOptions.getTcpKeepAliveProbes0(I)I",
    GreaterThanOrEqual(JAVA_17)
)]
pub async fn get_tcp_keep_alive_probes_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let fd = parameters.pop_int()?;
    let val = get_tcp_keepalive_probes(&thread, fd).await?;
    Ok(Some(Value::Int(val)))
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "jdk/net/WindowsSocketOptions.getTcpKeepAliveTime0(I)I",
    GreaterThanOrEqual(JAVA_17)
)]
pub async fn get_tcp_keep_alive_time_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let fd = parameters.pop_int()?;
    let val = get_tcp_keepalive_time(&thread, fd).await?;
    Ok(Some(Value::Int(val)))
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "jdk/net/WindowsSocketOptions.keepAliveOptionsSupported0()Z",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn keep_alive_options_supported_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(tcp_keepalive_supported())))
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "jdk/net/WindowsSocketOptions.setIpDontFragment0(IZZ)V",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn set_ip_dont_fragment_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    const MESSAGE: &str = "set option IP_DONTFRAGMENT failed";
    let is_ipv6 = parameters.pop_bool()?;
    let dont_fragment = parameters.pop_bool()?;
    let fd = parameters.pop_int()?;
    let vm = thread.vm()?;
    let handle = vm
        .socket_handles()
        .get(&fd)
        .await
        .ok_or_else(|| socket_option_error(MESSAGE, &io::Error::from_raw_os_error(WSAEBADF)))?;
    let raw_sock = usize::try_from(handle.socket_type.raw_socket()).unwrap_or(usize::MAX);
    let (level, mtu_opt, df_opt) = if is_ipv6 {
        (IPPROTO_IPV6, IPV6_MTU_DISCOVER, IPV6_DONTFRAG)
    } else {
        (IPPROTO_IP, IP_MTU_DISCOVER, IP_DONTFRAGMENT)
    };
    let pmtu_val = if dont_fragment {
        IP_PMTUDISC_DO
    } else {
        IP_PMTUDISC_DONT
    };
    match set_raw_int_option_win(raw_sock, level, mtu_opt, pmtu_val) {
        Ok(()) => Ok(None),
        Err(err) if err.raw_os_error() == Some(WSAENOPROTOOPT) => {
            set_raw_int_option_win(raw_sock, level, df_opt, i32::from(dont_fragment))
                .map_err(|e| socket_option_error(MESSAGE, &e))?;
            Ok(None)
        }
        Err(err) => Err(socket_option_error(MESSAGE, &err)),
    }
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "jdk/net/WindowsSocketOptions.setTcpKeepAliveIntvl0(II)V",
    GreaterThanOrEqual(JAVA_17)
)]
pub async fn set_tcp_keep_alive_intvl_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value = parameters.pop_int()?;
    let fd = parameters.pop_int()?;
    set_tcp_keepalive_intvl(&thread, fd, value).await?;
    Ok(None)
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "jdk/net/WindowsSocketOptions.setTcpKeepAliveProbes0(II)V",
    GreaterThanOrEqual(JAVA_17)
)]
pub async fn set_tcp_keep_alive_probes_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value = parameters.pop_int()?;
    let fd = parameters.pop_int()?;
    set_tcp_keepalive_probes(&thread, fd, value).await?;
    Ok(None)
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "jdk/net/WindowsSocketOptions.setTcpKeepAliveTime0(II)V",
    GreaterThanOrEqual(JAVA_17)
)]
pub async fn set_tcp_keep_alive_time_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value = parameters.pop_int()?;
    let fd = parameters.pop_int()?;
    set_tcp_keepalive_time(&thread, fd, value).await?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_types::handles::{SocketHandle, SocketType};
    use socket2::{Domain, Protocol, Socket, Type};

    #[tokio::test]
    async fn test_windows_socket_options_round_trip() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let supported = keep_alive_options_supported_0(Arc::clone(&thread), Parameters::default())?
            .expect("supported")
            .as_bool()?;
        if supported {
            let tcp = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
            vm.socket_handles()
                .insert(411, SocketHandle::new(SocketType::Raw(tcp)))
                .await?;
            set_tcp_keep_alive_time_0(
                Arc::clone(&thread),
                Parameters::new(vec![Value::Int(411), Value::Int(30)]),
            )
            .await?;
            assert_eq!(
                get_tcp_keep_alive_time_0(
                    Arc::clone(&thread),
                    Parameters::new(vec![Value::Int(411)]),
                )
                .await?,
                Some(Value::Int(30))
            );
            set_tcp_keep_alive_intvl_0(
                Arc::clone(&thread),
                Parameters::new(vec![Value::Int(411), Value::Int(5)]),
            )
            .await?;
            assert_eq!(
                get_tcp_keep_alive_intvl_0(
                    Arc::clone(&thread),
                    Parameters::new(vec![Value::Int(411)]),
                )
                .await?,
                Some(Value::Int(5))
            );
            set_tcp_keep_alive_probes_0(
                Arc::clone(&thread),
                Parameters::new(vec![Value::Int(411), Value::Int(4)]),
            )
            .await?;
            assert_eq!(
                get_tcp_keep_alive_probes_0(thread, Parameters::new(vec![Value::Int(411)])).await?,
                Some(Value::Int(4))
            );
        }
        Ok(())
    }
}
