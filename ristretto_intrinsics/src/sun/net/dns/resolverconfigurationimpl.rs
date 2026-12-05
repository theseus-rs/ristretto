#[cfg(any(target_family = "unix", target_family = "wasm"))]
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::Any;
#[cfg(any(target_family = "unix", target_family = "wasm"))]
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
#[cfg(any(target_family = "unix", target_os = "windows"))]
use ristretto_types::JavaObject;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[cfg(any(target_family = "unix", target_family = "wasm"))]
#[intrinsic_method(
    "sun/net/dns/ResolverConfigurationImpl.fallbackDomain0()Ljava/lang/String;",
    Any
)]
pub async fn fallback_domain_0<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    #[cfg(target_family = "unix")]
    {
        #[expect(
            unsafe_code,
            reason = "POSIX gethostname syscall for DNS fallback domain"
        )]
        let host = {
            let mut buf = [0 as libc::c_char; 1025];
            // SAFETY: `buf` has 1025 writable bytes; force NUL-termination at end before CStr read.
            let rc = unsafe { libc::gethostname(buf.as_mut_ptr(), buf.len() - 1) };
            (rc == 0).then(|| {
                buf[1024] = 0;
                // SAFETY: `buf` is guaranteed NUL-terminated.
                unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) }
                    .to_string_lossy()
                    .into_owned()
            })
        };
        if let Some(host) = host
            && let Some((_, domain)) = host.split_once('.')
        {
            let value = domain.to_object(thread.as_ref()).await?;
            return Ok(Some(value));
        }
        Ok(Some(Value::Object(None)))
    }

    #[cfg(target_family = "wasm")]
    {
        let _ = thread;
        Ok(Some(Value::Object(None)))
    }
}

#[cfg(any(target_family = "unix", target_family = "wasm"))]
#[intrinsic_method(
    "sun/net/dns/ResolverConfigurationImpl.localDomain0()Ljava/lang/String;",
    LessThanOrEqual(JAVA_11)
)]
pub fn local_domain_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    // Matches OpenJDK Unix `ResolverConfigurationImpl.c` (only Solaris checked LOCALDOMAIN).
    Ok(Some(Value::Object(None)))
}

#[cfg(target_os = "windows")]
#[intrinsic_method("sun/net/dns/ResolverConfigurationImpl.init0()V", Any)]
pub fn init0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[cfg(target_os = "windows")]
#[expect(
    unsafe_code,
    clippy::too_many_lines,
    reason = "Win32 Registry and IP Helper DNS configuration queries"
)]
fn read_windows_dns_config() -> Result<(String, String)> {
    use ristretto_types::Error::InternalError;
    use ristretto_types::JavaError::{OutOfMemoryError, SocketException};
    use std::net::{Ipv4Addr, Ipv6Addr};
    use windows_sys::Win32::Foundation::{
        ERROR_BUFFER_OVERFLOW, ERROR_INVALID_PARAMETER, ERROR_NO_DATA, ERROR_NOT_ENOUGH_MEMORY,
        ERROR_SUCCESS,
    };
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_FRIENDLY_NAME, GAA_FLAG_SKIP_MULTICAST,
        GAA_FLAG_SKIP_UNICAST, GetAdaptersAddresses, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows_sys::Win32::Networking::WinSock::{
        AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR_IN, SOCKADDR_IN6,
    };
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_LOCAL_MACHINE, KEY_READ, REG_SZ, RegCloseKey, RegOpenKeyExW, RegQueryValueExW,
    };

    let mut searchlist: Vec<String> = Vec::new();
    let mut nameservers: Vec<String> = Vec::new();

    // 1. Read global SearchList from Registry.
    let subkey: Vec<u16> = "SYSTEM\\CurrentControlSet\\Services\\Tcpip\\Parameters\0"
        .encode_utf16()
        .collect();
    let value_name: Vec<u16> = "SearchList\0".encode_utf16().collect();
    let mut hkey: HKEY = std::ptr::null_mut();
    // SAFETY: Valid NUL-terminated UTF-16 registry subkey and output handle pointer.
    if unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            subkey.as_ptr(),
            0,
            KEY_READ,
            &raw mut hkey,
        )
    } == ERROR_SUCCESS
    {
        let mut reg_type: u32 = 0;
        let mut byte_len: u32 = 0;
        // SAFETY: Query required buffer size first.
        if unsafe {
            RegQueryValueExW(
                hkey,
                value_name.as_ptr(),
                std::ptr::null(),
                &raw mut reg_type,
                std::ptr::null_mut(),
                &raw mut byte_len,
            )
        } == ERROR_SUCCESS
            && reg_type == REG_SZ
            && byte_len >= 2
        {
            let word_len = (byte_len as usize).div_ceil(2);
            let mut wide_buf = vec![0u16; word_len];
            // SAFETY: `wide_buf` holds at least `byte_len` bytes.
            if unsafe {
                RegQueryValueExW(
                    hkey,
                    value_name.as_ptr(),
                    std::ptr::null(),
                    &raw mut reg_type,
                    wide_buf.as_mut_ptr().cast::<u8>(),
                    &raw mut byte_len,
                )
            } == ERROR_SUCCESS
            {
                let trimmed_len = wide_buf
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(wide_buf.len());
                if let Some(slice) = wide_buf.get(..trimmed_len) {
                    let s = String::from_utf16_lossy(slice);
                    if !s.is_empty() {
                        searchlist.push(s);
                    }
                }
            }
        }
        // SAFETY: Closing key opened by `RegOpenKeyExW`.
        unsafe {
            let _ = RegCloseKey(hkey);
        }
    }

    // 2. Enumerate active network adapters for DNS servers and per-adapter DNS suffixes.
    let flags = GAA_FLAG_SKIP_UNICAST
        | GAA_FLAG_SKIP_ANYCAST
        | GAA_FLAG_SKIP_MULTICAST
        | GAA_FLAG_SKIP_FRIENDLY_NAME;
    let mut buf_bytes: u32 = 15_360;
    let mut aligned_buf: Vec<usize> = Vec::new();
    let mut rc = ERROR_BUFFER_OVERFLOW;
    for _ in 0..4 {
        let words = (buf_bytes as usize).div_ceil(size_of::<usize>());
        aligned_buf.resize(words, 0);
        // SAFETY: `aligned_buf` is pointer-aligned with `buf_bytes` capacity.
        rc = unsafe {
            GetAdaptersAddresses(
                u32::from(AF_UNSPEC),
                flags,
                std::ptr::null(),
                aligned_buf.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>(),
                &raw mut buf_bytes,
            )
        };
        if rc != ERROR_BUFFER_OVERFLOW {
            break;
        }
        buf_bytes = buf_bytes.saturating_add(15_360);
    }

    if rc == ERROR_NO_DATA {
        return Ok((searchlist.join(","), nameservers.join(",")));
    }
    if rc == ERROR_NOT_ENOUGH_MEMORY {
        return Err(OutOfMemoryError("GetAdaptersAddresses out of memory".to_string()).into());
    }
    if rc == ERROR_INVALID_PARAMETER {
        return Err(InternalError(
            "GetAdaptersAddresses invalid parameter".to_string(),
        ));
    }
    if rc != ERROR_SUCCESS {
        return Err(SocketException(format!("GetAdaptersAddresses failed: {rc}")).into());
    }

    let mut adapter_ptr = aligned_buf.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
    while !adapter_ptr.is_null() {
        // SAFETY: `adapter_ptr` walks the linked list inside `aligned_buf`.
        let adapter = unsafe { &*adapter_ptr };
        if adapter.OperStatus == IfOperStatusUp {
            let mut dns_ptr = adapter.FirstDnsServerAddress;
            while !dns_ptr.is_null() {
                // SAFETY: `dns_ptr` walks valid `IP_ADAPTER_DNS_SERVER_ADDRESS_XP` nodes.
                let dns = unsafe { &*dns_ptr };
                let sa = dns.Address.lpSockaddr;
                if !sa.is_null() {
                    // SAFETY: `sa` points to a valid `SOCKADDR`.
                    let family = unsafe { (*sa).sa_family };
                    if family == AF_INET {
                        // SAFETY: `AF_INET` selects `SOCKADDR_IN`.
                        let sin = unsafe { std::ptr::read_unaligned(sa.cast::<SOCKADDR_IN>()) };
                        // SAFETY: Reading IPv4 byte union.
                        let b = unsafe { sin.sin_addr.S_un.S_un_b };
                        nameservers.push(Ipv4Addr::new(b.s_b1, b.s_b2, b.s_b3, b.s_b4).to_string());
                    } else if family == AF_INET6 {
                        // SAFETY: `AF_INET6` selects `SOCKADDR_IN6`.
                        let sin6 = unsafe { std::ptr::read_unaligned(sa.cast::<SOCKADDR_IN6>()) };
                        // SAFETY: Reading `sin6_scope_id` union field.
                        let scope_id = unsafe { sin6.Anonymous.sin6_scope_id };
                        if scope_id == 0 {
                            // SAFETY: Reading IPv6 byte array union.
                            let octets = unsafe { sin6.sin6_addr.u.Byte };
                            nameservers.push(Ipv6Addr::from(octets).to_string());
                        }
                    }
                }
                dns_ptr = dns.Next;
            }

            if !adapter.DnsSuffix.is_null() {
                let mut len = 0usize;
                // SAFETY: `DnsSuffix` is a NUL-terminated UTF-16 string inside `aligned_buf`.
                while unsafe { *adapter.DnsSuffix.add(len) } != 0 {
                    len += 1;
                }
                if len > 0 {
                    // SAFETY: Verified `len` non-NUL `u16` elements.
                    let slice = unsafe { std::slice::from_raw_parts(adapter.DnsSuffix, len) };
                    let suffix = String::from_utf16_lossy(slice);
                    if !suffix.is_empty() {
                        searchlist.push(suffix);
                    }
                }
            }
        }
        adapter_ptr = adapter.Next;
    }

    Ok((searchlist.join(","), nameservers.join(",")))
}

#[cfg(target_os = "windows")]
#[intrinsic_method("sun/net/dns/ResolverConfigurationImpl.loadDNSconfig0()V", Any)]
pub async fn load_dnsconfig0<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let (sl, ns) = read_windows_dns_config()?;
    // A native static method receives its declaring class after initialization.
    // Looking up the fields must not start the JDK's address-change listener.
    let class = thread
        .load_and_link_class(ristretto_classfile::JavaStr::try_from_str(
            "sun/net/dns/ResolverConfigurationImpl",
        )?)
        .await?;
    let sl_val = sl.to_object(thread.as_ref()).await?;
    let ns_val = ns.to_object(thread.as_ref()).await?;
    class.set_static_value("os_searchlist", sl_val)?;
    class.set_static_value("os_nameservers", ns_val)?;
    Ok(None)
}

#[cfg(target_os = "windows")]
#[intrinsic_method("sun/net/dns/ResolverConfigurationImpl.notifyAddrChange0()I", Any)]
#[expect(unsafe_code, reason = "Win32 NotifyAddrChange blocking IPC wait")]
pub async fn notify_addr_change0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_IO_PENDING, HANDLE};
    use windows_sys::Win32::NetworkManagement::IpHelper::NotifyAddrChange;
    use windows_sys::Win32::System::IO::{GetOverlappedResult, OVERLAPPED};
    use windows_sys::Win32::System::Threading::CreateEventW;

    let res = tokio::task::spawn_blocking(|| {
        // SAFETY: Standard Win32 overlapped `NotifyAddrChange` pattern on a blocking worker thread.
        unsafe {
            let event = CreateEventW(std::ptr::null(), 1, 0, std::ptr::null());
            if event.is_null() {
                return -1i32;
            }
            let mut overlapped: OVERLAPPED = std::mem::zeroed();
            overlapped.hEvent = event;
            let mut handle: HANDLE = std::ptr::null_mut();
            let rc = NotifyAddrChange(&raw mut handle, &raw const overlapped);
            let status = if rc == ERROR_IO_PENDING {
                let mut xfer: u32 = 0;
                if GetOverlappedResult(handle, &raw const overlapped, &raw mut xfer, 1) != 0 {
                    0
                } else {
                    -1
                }
            } else {
                -1
            };
            let _ = CloseHandle(event);
            status
        }
    })
    .await
    .unwrap_or(-1);

    Ok(Some(Value::Int(res)))
}

#[cfg(target_os = "windows")]
pub use init0 as init0_windows;

#[cfg(target_os = "windows")]
pub use load_dnsconfig0 as load_dnsconfig0_windows;

#[cfg(target_os = "windows")]
pub use notify_addr_change0 as notify_addr_change0_windows;

#[cfg(all(test, any(target_family = "unix", target_os = "windows")))]
mod tests {
    use super::*;

    #[cfg(target_family = "unix")]
    #[tokio::test]
    async fn test_fallback_and_local_domain_unix() -> Result<()> {
        let (_vm, thread) = crate::test::java11_thread().await?;
        let fallback = fallback_domain_0(Arc::clone(&thread), Parameters::default()).await?;
        assert!(fallback.is_some());
        let local = local_domain_0(thread, Parameters::default())?;
        assert_eq!(local, Some(Value::Object(None)));
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_windows_dns_config_load() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(init0(Arc::clone(&thread), Parameters::default())?, None);
        assert_eq!(load_dnsconfig0(thread, Parameters::default()).await?, None);
        Ok(())
    }
}
