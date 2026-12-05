use crate::jdk::net::socket_options::{
    get_int_option, get_tcp_keepalive_intvl, get_tcp_keepalive_probes, get_tcp_keepalive_time,
    set_int_option, set_raw_int_option, set_tcp_keepalive_intvl, set_tcp_keepalive_probes,
    set_tcp_keepalive_time, socket_option_error, tcp_keepalive_supported,
};
use ristretto_classfile::VersionSpecification::{Between, GreaterThanOrEqual};
use ristretto_classfile::{JAVA_11, JAVA_17, JAVA_21};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread, VM};
use socket2::{Domain, Protocol, Socket, Type};
use std::io;
use std::os::fd::AsRawFd;
use std::sync::Arc;

#[intrinsic_method(
    "jdk/net/MacOSXSocketOptions.getIpDontFragment0(IZ)Z",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn get_ip_dont_fragment_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let is_ipv6 = parameters.pop_bool()?;
    let fd = parameters.pop_int()?;
    let (level, option) = if is_ipv6 {
        (libc::IPPROTO_IPV6, libc::IPV6_DONTFRAG)
    } else {
        (libc::IPPROTO_IP, libc::IP_DONTFRAG)
    };
    let val = get_int_option(&thread, fd, level, option, "get option IP_DONTFRAG failed").await?;
    Ok(Some(Value::from(val != 0)))
}

#[intrinsic_method(
    "jdk/net/MacOSXSocketOptions.getSoPeerCred0(I)J",
    GreaterThanOrEqual(JAVA_17)
)]
#[expect(unsafe_code, reason = "macOS getpeereid syscall on Unix domain socket")]
pub async fn get_so_peer_cred_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    const MESSAGE: &str = "get peer eid failed";
    let fd = parameters.pop_int()?;
    let vm = thread.vm()?;
    let handle =
        vm.socket_handles().get(&fd).await.ok_or_else(|| {
            socket_option_error(MESSAGE, &io::Error::from_raw_os_error(libc::EBADF))
        })?;
    let mut uid: libc::uid_t = 0;
    let mut gid: libc::gid_t = 0;
    // SAFETY: `uid` and `gid` point to valid initialized storage and `raw_fd` is owned by `handle`.
    let rv = unsafe { libc::getpeereid(handle.socket_type.raw_fd(), &raw mut uid, &raw mut gid) };
    if rv < 0 {
        return Err(socket_option_error(MESSAGE, &io::Error::last_os_error()));
    }
    let packed = (i64::from(uid) << 32) | (i64::from(gid) & 0xffff_ffffi64);
    Ok(Some(Value::Long(packed)))
}

#[intrinsic_method(
    "jdk/net/MacOSXSocketOptions.getTcpKeepAliveIntvl0(I)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_tcp_keep_alive_intvl_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let fd = parameters.pop_int()?;
    let val = get_tcp_keepalive_intvl(&thread, fd).await?;
    Ok(Some(Value::Int(val)))
}

#[intrinsic_method(
    "jdk/net/MacOSXSocketOptions.getTcpKeepAliveProbes0(I)I",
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

#[intrinsic_method(
    "jdk/net/MacOSXSocketOptions.getTcpKeepAliveTime0(I)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_tcp_keep_alive_time_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let fd = parameters.pop_int()?;
    let val = get_tcp_keepalive_time(&thread, fd).await?;
    Ok(Some(Value::Int(val)))
}

#[intrinsic_method(
    "jdk/net/MacOSXSocketOptions.getTcpkeepAliveProbes0(I)I",
    Between(JAVA_11, JAVA_17)
)]
pub async fn get_tcpkeep_alive_probes_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let fd = parameters.pop_int()?;
    let val = get_tcp_keepalive_probes(&thread, fd).await?;
    Ok(Some(Value::Int(val)))
}

#[intrinsic_method(
    "jdk/net/MacOSXSocketOptions.ipDontFragmentSupported0()Z",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn ip_dont_fragment_supported_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    if let Ok(sock4) = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))
        && set_raw_int_option(sock4.as_raw_fd(), libc::IPPROTO_IP, libc::IP_DONTFRAG, 1).is_err()
    {
        return Ok(Some(Value::from(false)));
    }
    if let Ok(sock6) = Socket::new(Domain::IPV6, Type::DGRAM, Some(Protocol::UDP))
        && set_raw_int_option(
            sock6.as_raw_fd(),
            libc::IPPROTO_IPV6,
            libc::IPV6_DONTFRAG,
            1,
        )
        .is_err()
    {
        return Ok(Some(Value::from(false)));
    }
    Ok(Some(Value::from(true)))
}

#[intrinsic_method(
    "jdk/net/MacOSXSocketOptions.keepAliveOptionsSupported0()Z",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn keep_alive_options_supported_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(tcp_keepalive_supported())))
}

#[intrinsic_method(
    "jdk/net/MacOSXSocketOptions.setIpDontFragment0(IZZ)V",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn set_ip_dont_fragment_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let is_ipv6 = parameters.pop_bool()?;
    let dont_fragment = parameters.pop_bool()?;
    let fd = parameters.pop_int()?;
    let (level, option) = if is_ipv6 {
        (libc::IPPROTO_IPV6, libc::IPV6_DONTFRAG)
    } else {
        (libc::IPPROTO_IP, libc::IP_DONTFRAG)
    };
    set_int_option(
        &thread,
        fd,
        level,
        option,
        i32::from(dont_fragment),
        "set option IP_DONTFRAG failed",
    )
    .await?;
    Ok(None)
}

#[intrinsic_method(
    "jdk/net/MacOSXSocketOptions.setTcpKeepAliveIntvl0(II)V",
    GreaterThanOrEqual(JAVA_11)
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

#[intrinsic_method(
    "jdk/net/MacOSXSocketOptions.setTcpKeepAliveProbes0(II)V",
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

#[intrinsic_method(
    "jdk/net/MacOSXSocketOptions.setTcpKeepAliveTime0(II)V",
    GreaterThanOrEqual(JAVA_11)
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

#[intrinsic_method(
    "jdk/net/MacOSXSocketOptions.setTcpkeepAliveProbes0(II)V",
    Between(JAVA_11, JAVA_17)
)]
pub async fn set_tcpkeep_alive_probes_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value = parameters.pop_int()?;
    let fd = parameters.pop_int()?;
    set_tcp_keepalive_probes(&thread, fd, value).await?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_types::handles::{SocketHandle, SocketType};

    async fn register_socket<V: VM>(vm: &V, fd: i32, socket: Socket) -> Result<()> {
        vm.socket_handles()
            .insert(fd, SocketHandle::new(SocketType::Raw(socket)))
            .await
    }

    #[tokio::test]
    async fn test_feature_probes() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            keep_alive_options_supported_0(Arc::clone(&thread), Parameters::default())?,
            Some(Value::from(true))
        );
        let df = ip_dont_fragment_supported_0(thread, Parameters::default())?
            .expect("df")
            .as_bool()?;
        assert!(df);
        Ok(())
    }

    #[tokio::test]
    async fn test_tcp_keepalive_and_dontfrag_round_trip() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let tcp = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
        register_socket(vm.as_ref(), 401, tcp).await?;

        set_tcp_keep_alive_time_0(
            Arc::clone(&thread),
            Parameters::new(vec![Value::Int(401), Value::Int(45)]),
        )
        .await?;
        assert_eq!(
            get_tcp_keep_alive_time_0(Arc::clone(&thread), Parameters::new(vec![Value::Int(401)]))
                .await?,
            Some(Value::Int(45))
        );

        set_tcp_keep_alive_intvl_0(
            Arc::clone(&thread),
            Parameters::new(vec![Value::Int(401), Value::Int(19)]),
        )
        .await?;
        assert_eq!(
            get_tcp_keep_alive_intvl_0(Arc::clone(&thread), Parameters::new(vec![Value::Int(401)]))
                .await?,
            Some(Value::Int(19))
        );

        set_tcp_keep_alive_probes_0(
            Arc::clone(&thread),
            Parameters::new(vec![Value::Int(401), Value::Int(6)]),
        )
        .await?;
        assert_eq!(
            get_tcp_keep_alive_probes_0(
                Arc::clone(&thread),
                Parameters::new(vec![Value::Int(401)]),
            )
            .await?,
            Some(Value::Int(6))
        );

        let udp = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
        register_socket(vm.as_ref(), 402, udp).await?;
        set_ip_dont_fragment_0(
            Arc::clone(&thread),
            Parameters::new(vec![Value::Int(402), Value::from(true), Value::from(false)]),
        )
        .await?;
        assert_eq!(
            get_ip_dont_fragment_0(
                Arc::clone(&thread),
                Parameters::new(vec![Value::Int(402), Value::from(false)]),
            )
            .await?,
            Some(Value::from(true))
        );

        let (u1, _u2) = Socket::pair(Domain::UNIX, Type::STREAM, None)?;
        register_socket(vm.as_ref(), 403, u1).await?;
        let cred = get_so_peer_cred_0(thread, Parameters::new(vec![Value::Int(403)]))
            .await?
            .expect("cred")
            .as_i64()?;
        let uid = u32::try_from(cred.cast_unsigned() >> 32).unwrap_or(0);
        // SAFETY: `geteuid()` is a thread-safe POSIX query with no preconditions.
        #[expect(unsafe_code, reason = "getuid check in unit test")]
        let expected_uid = unsafe { libc::geteuid() };
        assert_eq!(uid, expected_uid);
        Ok(())
    }
}
