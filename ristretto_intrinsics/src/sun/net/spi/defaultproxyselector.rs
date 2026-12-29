use ristretto_classfile::JAVA_8;
use ristretto_classfile::VersionSpecification::{Any, GreaterThan, LessThanOrEqual};
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::InternalError;
use ristretto_types::{JavaObject, Parameters, Result, Thread, VM};
use std::sync::Arc;

#[derive(Clone, Debug, Eq, PartialEq)]
enum ResolvedProxy {
    Direct,
    Http(String, u16),
    Socks(String, u16),
}

#[cfg(not(target_family = "wasm"))]
fn default_port_for_proto(proto: &str) -> u16 {
    if proto.eq_ignore_ascii_case("https") {
        443
    } else if proto.eq_ignore_ascii_case("socks")
        || proto.eq_ignore_ascii_case("socks4")
        || proto.eq_ignore_ascii_case("socks5")
    {
        1080
    } else {
        80
    }
}

async fn resolved_proxy_to_java<T: Thread + 'static>(
    thread: &Arc<T>,
    proxy: &ResolvedProxy,
) -> Result<Value> {
    match proxy {
        ResolvedProxy::Direct => {
            let proxy_class = thread.class("java/net/Proxy").await?;
            Ok(proxy_class.static_value("NO_PROXY")?)
        }
        ResolvedProxy::Http(host, port) | ResolvedProxy::Socks(host, port) => {
            let is_socks = matches!(proxy, ResolvedProxy::Socks(_, _));
            let ptype_class = thread.class("java/net/Proxy$Type").await?;
            let ptype = ptype_class.static_value(if is_socks { "SOCKS" } else { "HTTP" })?;
            let host_val = host.to_object(thread.as_ref()).await?;
            let isa = thread
                .invoke(
                    "java.net.InetSocketAddress",
                    "createUnresolved(Ljava/lang/String;I)Ljava/net/InetSocketAddress;",
                    &[host_val, Value::Int(i32::from(*port))],
                )
                .await?
                .ok_or_else(|| {
                    InternalError("InetSocketAddress.createUnresolved returned null".to_string())
                })?;
            thread
                .object(
                    "java/net/Proxy",
                    "Ljava/net/Proxy$Type;Ljava/net/SocketAddress;",
                    &[ptype, isa],
                )
                .await
        }
    }
}

// ---------------------------------------------------------------------------
// macOS CFNetwork system proxy resolution
// ---------------------------------------------------------------------------
#[cfg(target_os = "macos")]
mod platform {
    use super::{ResolvedProxy, default_port_for_proto};
    use core_foundation_sys::array::{CFArrayGetCount, CFArrayGetValueAtIndex, CFArrayRef};
    use core_foundation_sys::base::{CFEqual, CFIndex, CFRange, CFRelease, CFRetain, CFTypeRef};
    use core_foundation_sys::dictionary::{CFDictionaryGetValue, CFDictionaryRef};
    use core_foundation_sys::number::{CFNumberGetValue, CFNumberRef, kCFNumberSInt32Type};
    use core_foundation_sys::runloop::{
        CFRunLoopAddSource, CFRunLoopGetCurrent, CFRunLoopRemoveSource, CFRunLoopRunInMode,
        CFRunLoopSourceInvalidate, CFRunLoopSourceRef, CFRunLoopStop,
    };
    use core_foundation_sys::string::{
        CFStringCreateWithCString, CFStringGetBytes, CFStringGetLength, CFStringRef,
        kCFStringEncodingUTF8,
    };
    use core_foundation_sys::url::{CFURLCreateWithBytes, CFURLRef};
    use ristretto_types::VM;
    use std::ffi::c_void;

    #[repr(C)]
    struct CfStreamClientContext {
        version: CFIndex,
        info: *mut c_void,
        retain: Option<unsafe extern "C" fn(*mut c_void) -> *mut c_void>,
        release: Option<unsafe extern "C" fn(*mut c_void)>,
        copy_description: Option<unsafe extern "C" fn(*mut c_void) -> CFStringRef>,
    }

    #[expect(unsafe_code, reason = "macOS CFNetwork system proxy settings API")]
    #[link(name = "CFNetwork", kind = "framework")]
    unsafe extern "C" {
        fn CFNetworkCopySystemProxySettings() -> CFDictionaryRef;
        fn CFNetworkCopyProxiesForURL(url: CFURLRef, proxy_settings: CFDictionaryRef)
        -> CFArrayRef;
        fn CFNetworkExecuteProxyAutoConfigurationURL(
            proxy_auto_config_url: CFURLRef,
            target_url: CFURLRef,
            cb: unsafe extern "C" fn(*mut c_void, CFArrayRef, CFTypeRef),
            client_context: *mut CfStreamClientContext,
        ) -> CFRunLoopSourceRef;

        static kCFProxyTypeKey: CFStringRef;
        static kCFProxyTypeNone: CFStringRef;
        static kCFProxyTypeSOCKS: CFStringRef;
        static kCFProxyTypeAutoConfigurationURL: CFStringRef;
        static kCFProxyHostNameKey: CFStringRef;
        static kCFProxyPortNumberKey: CFStringRef;
        static kCFProxyAutoConfigurationURLKey: CFStringRef;
    }

    struct CfGuard(CFTypeRef);

    impl Drop for CfGuard {
        #[expect(unsafe_code, reason = "releasing owned CoreFoundation reference")]
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` is an owned CoreFoundation object reference.
                unsafe {
                    CFRelease(self.0);
                }
            }
        }
    }

    #[expect(unsafe_code, reason = "reading CFString bytes into UTF-8 Rust String")]
    fn cfstring_to_string(s: CFStringRef) -> Option<String> {
        if s.is_null() {
            return None;
        }
        // SAFETY: `s` is a valid non-null `CFStringRef`.
        let len = unsafe { CFStringGetLength(s) };
        let range = CFRange {
            location: 0,
            length: len,
        };
        let mut used_len: CFIndex = 0;
        // SAFETY: Querying UTF-8 byte length first with null destination buffer.
        unsafe {
            CFStringGetBytes(
                s,
                range,
                kCFStringEncodingUTF8,
                0,
                0,
                std::ptr::null_mut(),
                0,
                &raw mut used_len,
            );
        }
        let byte_len = usize::try_from(used_len).ok()?;
        let mut buf = vec![0u8; byte_len];
        // SAFETY: `buf` has `used_len` writable bytes.
        unsafe {
            CFStringGetBytes(
                s,
                range,
                kCFStringEncodingUTF8,
                0,
                0,
                buf.as_mut_ptr(),
                used_len,
                &raw mut used_len,
            );
        }
        String::from_utf8(buf).ok()
    }

    #[expect(unsafe_code, reason = "CFNetwork PAC callback trampoline")]
    unsafe extern "C" fn pac_callback(
        client: *mut c_void,
        proxy_list: CFArrayRef,
        _error: CFTypeRef,
    ) {
        if !client.is_null() && !proxy_list.is_null() {
            // SAFETY: `client` points to stack-allocated `*mut CFArrayRef` in `expand_pac_url`.
            unsafe {
                CFRetain(proxy_list.cast());
                *client.cast::<CFArrayRef>() = proxy_list;
            }
        }
        // SAFETY: Stopping the current thread's run loop for this synchronous PAC evaluation.
        unsafe {
            CFRunLoopStop(CFRunLoopGetCurrent());
        }
    }

    #[expect(
        unsafe_code,
        reason = "CFNetwork PAC execution via temporary run loop mode"
    )]
    fn expand_pac_url(pac_url: CFURLRef, target_url: CFURLRef) -> Option<CfGuard> {
        let mut out_list: CFArrayRef = std::ptr::null();
        let mut ctx = CfStreamClientContext {
            version: 0,
            info: std::ptr::from_mut(&mut out_list).cast(),
            retain: None,
            release: None,
            copy_description: None,
        };
        // SAFETY: `pac_url`, `target_url`, and `ctx` are valid for the duration of the run loop.
        let source = unsafe {
            CFNetworkExecuteProxyAutoConfigurationURL(
                pac_url,
                target_url,
                pac_callback,
                &raw mut ctx,
            )
        };
        if source.is_null() {
            return None;
        }
        let _source_guard = CfGuard(source.cast());
        // SAFETY: Creating a private CFString run-loop mode name.
        let mode = unsafe {
            CFStringCreateWithCString(
                std::ptr::null(),
                c"sun.net.spi.DefaultProxySelector".as_ptr(),
                kCFStringEncodingUTF8,
            )
        };
        if mode.is_null() {
            return None;
        }
        let _mode_guard = CfGuard(mode.cast());
        // SAFETY: Executing the PAC source on the current thread's run loop with a 5s timeout.
        unsafe {
            let rl = CFRunLoopGetCurrent();
            CFRunLoopAddSource(rl, source, mode);
            CFRunLoopRunInMode(mode, 5.0, 0);
            CFRunLoopRemoveSource(rl, source, mode);
            CFRunLoopSourceInvalidate(source);
        }
        if out_list.is_null() {
            None
        } else {
            Some(CfGuard(out_list.cast()))
        }
    }

    #[expect(
        unsafe_code,
        reason = "extracting proxy entries from CFArray of CFDictionary"
    )]
    fn extract_proxies_from_array(
        array: CFArrayRef,
        target_url: CFURLRef,
        proto: &str,
        allow_pac: bool,
        out: &mut Vec<ResolvedProxy>,
    ) {
        // SAFETY: `array` is a valid `CFArrayRef`.
        let count = unsafe { CFArrayGetCount(array) };
        for idx in 0..count {
            // SAFETY: `idx` is within `0..count`.
            let dict =
                unsafe { CFArrayGetValueAtIndex(array, idx).cast::<c_void>() } as CFDictionaryRef;
            if dict.is_null() {
                continue;
            }
            // SAFETY: Reading well-known CFNetwork dictionary keys.
            let ptype = unsafe { CFDictionaryGetValue(dict, kCFProxyTypeKey.cast()) };
            if ptype.is_null() {
                continue;
            }
            // SAFETY: Comparing CFString references via `CFEqual`.
            if unsafe { CFEqual(ptype, kCFProxyTypeNone.cast()) } != 0 {
                out.push(ResolvedProxy::Direct);
                continue;
            }
            // SAFETY: Checking for PAC URL proxy entry.
            if allow_pac && unsafe { CFEqual(ptype, kCFProxyTypeAutoConfigurationURL.cast()) } != 0
            {
                // SAFETY: Reading `kCFProxyAutoConfigurationURLKey`.
                let pac_url =
                    unsafe { CFDictionaryGetValue(dict, kCFProxyAutoConfigurationURLKey.cast()) }
                        as CFURLRef;
                if !pac_url.is_null()
                    && let Some(expanded) = expand_pac_url(pac_url, target_url)
                {
                    extract_proxies_from_array(expanded.0.cast(), target_url, proto, false, out);
                }
                continue;
            }
            // SAFETY: Reading host and port entries from the proxy dictionary.
            let host_ref =
                unsafe { CFDictionaryGetValue(dict, kCFProxyHostNameKey.cast()) } as CFStringRef;
            let Some(host) = cfstring_to_string(host_ref) else {
                continue;
            };
            // SAFETY: Reading optional numeric port entry.
            let port_ref =
                unsafe { CFDictionaryGetValue(dict, kCFProxyPortNumberKey.cast()) } as CFNumberRef;
            let mut port_i32: i32 = 0;
            let port = if !port_ref.is_null()
                // SAFETY: `port_ref` is a valid `CFNumberRef`.
                && unsafe {
                    CFNumberGetValue(
                        port_ref,
                        kCFNumberSInt32Type,
                        std::ptr::from_mut(&mut port_i32).cast(),
                    )
                } {
                u16::try_from(port_i32).unwrap_or_else(|_| default_port_for_proto(proto))
            } else {
                default_port_for_proto(proto)
            };
            // SAFETY: Checking whether proxy type is SOCKS.
            if unsafe { CFEqual(ptype, kCFProxyTypeSOCKS.cast()) } != 0 {
                out.push(ResolvedProxy::Socks(host, port));
            } else {
                out.push(ResolvedProxy::Http(host, port));
            }
        }
    }

    pub(super) fn init_platform<V: VM + ?Sized>(_vm: &V) -> bool {
        true
    }

    #[expect(unsafe_code, reason = "macOS CFNetwork proxy lookup")]
    pub(super) async fn resolve_proxies<V: VM + ?Sized>(
        _vm: &V,
        proto: String,
        host: String,
    ) -> Option<Vec<ResolvedProxy>> {
        tokio::task::spawn_blocking(move || {
            // SAFETY: `CFNetworkCopySystemProxySettings` returns an owned dictionary or null.
            let settings = unsafe { CFNetworkCopySystemProxySettings() };
            if settings.is_null() {
                return None;
            }
            let _settings_guard = CfGuard(settings.cast());
            let uri = format!("{proto}://{host}");
            let uri_len = CFIndex::try_from(uri.len()).ok()?;
            // SAFETY: `uri` bytes are valid UTF-8 for `CFURLCreateWithBytes`.
            let url = unsafe {
                CFURLCreateWithBytes(
                    std::ptr::null(),
                    uri.as_ptr(),
                    uri_len,
                    kCFStringEncodingUTF8,
                    std::ptr::null(),
                )
            };
            if url.is_null() {
                return None;
            }
            let _url_guard = CfGuard(url.cast());
            // SAFETY: `url` and `settings` are valid owned CoreFoundation references.
            let proxies_arr = unsafe { CFNetworkCopyProxiesForURL(url, settings) };
            if proxies_arr.is_null() {
                return None;
            }
            let _arr_guard = CfGuard(proxies_arr.cast());
            let mut results = Vec::new();
            extract_proxies_from_array(proxies_arr, url, &proto, true, &mut results);
            if results.is_empty() {
                None
            } else {
                Some(results)
            }
        })
        .await
        .ok()
        .flatten()
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[expect(
            unsafe_code,
            reason = "constructs owned CoreFoundation URLs for CFNetwork"
        )]
        async fn local_pac_preserves_proxy_types_ports_and_fallback_order() {
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
                .await
                .unwrap();
            let pac = format!("http://{}/proxy.pac", listener.local_addr().unwrap());
            // Exercise CFNetwork's HTTP PAC loader using a loopback server.
            let server = tokio::spawn(async move {
                let script = r#"function FindProxyForURL(url, host) {
                    if (host === "destination.example") {
                        return "PROXY web.example:3128; SOCKS relay.example:1085; DIRECT";
                    }
                    return "DIRECT";
                }"#;
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/x-ns-proxy-autoconfig\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{script}",
                    script.len()
                );
                loop {
                    let (mut stream, _) = listener.accept().await?;
                    let mut reader = BufReader::new(&mut stream);
                    // CFNetwork may try HTTPS before fetching the configured HTTP URL.
                    if !reader.fill_buf().await?.starts_with(b"G") {
                        stream.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await?;
                        continue;
                    }
                    let mut lines = reader.lines();
                    assert_eq!(
                        lines.next_line().await?.as_deref(),
                        Some("GET /proxy.pac HTTP/1.1")
                    );
                    while let Some(line) = lines.next_line().await? {
                        if line.is_empty() {
                            break;
                        }
                    }
                    return stream.write_all(response.as_bytes()).await;
                }
            });
            let url = |text: &str| {
                // SAFETY: CoreFoundation copies the URL bytes before this call returns.
                let cf_url = unsafe {
                    CFURLCreateWithBytes(
                        std::ptr::null(),
                        text.as_ptr(),
                        CFIndex::try_from(text.len()).unwrap(),
                        kCFStringEncodingUTF8,
                        std::ptr::null(),
                    )
                };
                assert!(!cf_url.is_null());
                CfGuard(cf_url.cast())
            };
            let pac_url = url(&pac);
            let target_url = url("https://destination.example/resource");
            let list = expand_pac_url(pac_url.0.cast(), target_url.0.cast())
                .expect("evaluate loopback PAC URL");
            tokio::time::timeout(std::time::Duration::from_secs(5), server)
                .await
                .expect("PAC request timed out")
                .expect("server task")
                .expect("serve PAC response");
            let mut proxies = Vec::new();
            extract_proxies_from_array(
                list.0.cast(),
                target_url.0.cast(),
                "https",
                false,
                &mut proxies,
            );
            assert_eq!(
                proxies,
                [
                    ResolvedProxy::Http("web.example".into(), 3128),
                    ResolvedProxy::Socks("relay.example".into(), 1085),
                    ResolvedProxy::Direct,
                ]
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Linux / other Unix GIO + environment-variable proxy resolution
// ---------------------------------------------------------------------------
#[cfg(all(unix, not(target_os = "macos")))]
mod platform {
    use super::{ResolvedProxy, default_port_for_proto};
    use ristretto_types::VM;
    use std::ffi::{CStr, CString, c_char, c_void};
    use std::sync::Arc;

    type GProxyResolverGetDefault = unsafe extern "C" fn() -> *mut c_void;
    type GProxyResolverLookup = unsafe extern "C" fn(
        *mut c_void,
        *const c_char,
        *mut c_void,
        *mut *mut c_void,
    ) -> *mut *mut c_char;
    type GNetworkAddressParseUri =
        unsafe extern "C" fn(*const c_char, u16, *mut *mut c_void) -> *mut c_void;
    type GNetworkAddressGetHostname = unsafe extern "C" fn(*mut c_void) -> *const c_char;
    type GNetworkAddressGetPort = unsafe extern "C" fn(*mut c_void) -> u16;
    type GStrfreev = unsafe extern "C" fn(*mut *mut c_char);
    type GClearError = unsafe extern "C" fn(*mut *mut c_void);
    type GObjectUnref = unsafe extern "C" fn(*mut c_void);

    struct GioProxyApi {
        _lib: libloading::Library,
        get_default: GProxyResolverGetDefault,
        lookup: GProxyResolverLookup,
        parse_uri: GNetworkAddressParseUri,
        get_hostname: GNetworkAddressGetHostname,
        get_port: GNetworkAddressGetPort,
        strfreev: GStrfreev,
        clear_error: GClearError,
        object_unref: GObjectUnref,
    }

    impl std::fmt::Debug for GioProxyApi {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("GioProxyApi").finish_non_exhaustive()
        }
    }

    #[expect(
        unsafe_code,
        reason = "libgio-2.0 function pointer table is thread-safe"
    )]
    // SAFETY: Function pointers from an open `libgio-2.0` shared library remain valid while `_lib` lives.
    unsafe impl Send for GioProxyApi {}
    #[expect(
        unsafe_code,
        reason = "libgio-2.0 function pointer table is thread-safe"
    )]
    // SAFETY: Function pointers from an open `libgio-2.0` shared library are immutable and safe to share.
    unsafe impl Sync for GioProxyApi {}

    impl GioProxyApi {
        #[expect(
            unsafe_code,
            reason = "dynamic loading of libgio-2.0 proxy resolver symbols"
        )]
        fn load() -> Option<Self> {
            // SAFETY: Opening well-known system shared library `libgio-2.0`.
            let lib = unsafe {
                libloading::Library::new("libgio-2.0.so.0")
                    .or_else(|_| libloading::Library::new("libgio-2.0.so"))
                    .ok()?
            };
            // SAFETY: Resolving documented GLib/GIO C symbols matching their C ABI signatures.
            unsafe {
                let get_default = *lib
                    .get::<GProxyResolverGetDefault>(b"g_proxy_resolver_get_default\0")
                    .ok()?;
                let lookup = *lib
                    .get::<GProxyResolverLookup>(b"g_proxy_resolver_lookup\0")
                    .ok()?;
                let parse_uri = *lib
                    .get::<GNetworkAddressParseUri>(b"g_network_address_parse_uri\0")
                    .ok()?;
                let get_hostname = *lib
                    .get::<GNetworkAddressGetHostname>(b"g_network_address_get_hostname\0")
                    .ok()?;
                let get_port = *lib
                    .get::<GNetworkAddressGetPort>(b"g_network_address_get_port\0")
                    .ok()?;
                let strfreev = *lib.get::<GStrfreev>(b"g_strfreev\0").ok()?;
                let clear_error = *lib.get::<GClearError>(b"g_clear_error\0").ok()?;
                let object_unref = *lib.get::<GObjectUnref>(b"g_object_unref\0").ok()?;
                Some(Self {
                    _lib: lib,
                    get_default,
                    lookup,
                    parse_uri,
                    get_hostname,
                    get_port,
                    strfreev,
                    clear_error,
                    object_unref,
                })
            }
        }

        #[expect(
            unsafe_code,
            reason = "calling resolved libgio-2.0 proxy resolver functions"
        )]
        fn lookup_proxies(&self, proto: &str, host: &str) -> Option<Vec<ResolvedProxy>> {
            let uri = CString::new(format!("{proto}://{host}")).ok()?;
            // SAFETY: Calling `g_proxy_resolver_get_default` and `g_proxy_resolver_lookup`.
            unsafe {
                let resolver = (self.get_default)();
                if resolver.is_null() {
                    return None;
                }
                let mut err: *mut c_void = std::ptr::null_mut();
                let list =
                    (self.lookup)(resolver, uri.as_ptr(), std::ptr::null_mut(), &raw mut err);
                if !err.is_null() {
                    (self.clear_error)(&raw mut err);
                }
                if list.is_null() {
                    return None;
                }
                let mut results = Vec::new();
                let mut idx = 0usize;
                loop {
                    let entry = *list.add(idx);
                    if entry.is_null() {
                        break;
                    }
                    idx += 1;
                    let s = CStr::from_ptr(entry).to_string_lossy();
                    if s.eq_ignore_ascii_case("direct://") {
                        results.push(ResolvedProxy::Direct);
                        continue;
                    }
                    let is_socks = s.starts_with("socks");
                    let mut parse_err: *mut c_void = std::ptr::null_mut();
                    let conn = (self.parse_uri)(entry, 0, &raw mut parse_err);
                    if !parse_err.is_null() {
                        (self.clear_error)(&raw mut parse_err);
                    }
                    if conn.is_null() {
                        continue;
                    }
                    let h_ptr = (self.get_hostname)(conn);
                    let p_port = (self.get_port)(conn);
                    if !h_ptr.is_null() {
                        let h = CStr::from_ptr(h_ptr).to_string_lossy().into_owned();
                        let port = if p_port == 0 {
                            default_port_for_proto(proto)
                        } else {
                            p_port
                        };
                        if is_socks {
                            results.push(ResolvedProxy::Socks(h, port));
                        } else {
                            results.push(ResolvedProxy::Http(h, port));
                        }
                    }
                    (self.object_unref)(conn);
                }
                (self.strfreev)(list);
                if results.is_empty() {
                    None
                } else {
                    Some(results)
                }
            }
        }
    }

    #[derive(Debug)]
    struct GioHolder(Option<Arc<GioProxyApi>>);

    fn host_matches_no_proxy(host: &str) -> bool {
        let no_proxy = std::env::var("no_proxy")
            .or_else(|_| std::env::var("NO_PROXY"))
            .unwrap_or_default();
        if no_proxy.is_empty() {
            return false;
        }
        let host_lower = host.to_ascii_lowercase();
        for token in no_proxy.split(',') {
            let pattern = token.trim().to_ascii_lowercase();
            if pattern.is_empty() {
                continue;
            }
            if pattern == "*" || host_lower == pattern {
                return true;
            }
            let suffix = pattern.strip_prefix('.').unwrap_or(&pattern);
            if host_lower == suffix || host_lower.ends_with(&format!(".{suffix}")) {
                return true;
            }
        }
        false
    }

    fn parse_env_proxy(proto: &str, host: &str) -> Option<Vec<ResolvedProxy>> {
        if host_matches_no_proxy(host) {
            return Some(vec![ResolvedProxy::Direct]);
        }
        let lower = format!("{}_proxy", proto.to_ascii_lowercase());
        let upper = format!("{}_PROXY", proto.to_ascii_uppercase());
        let raw = std::env::var(&lower)
            .or_else(|_| std::env::var(&upper))
            .or_else(|_| std::env::var("all_proxy"))
            .or_else(|_| std::env::var("ALL_PROXY"))
            .ok()?;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let (scheme, rest) = trimmed.split_once("://").unwrap_or((proto, trimmed));
        let authority = rest.split('/').next().unwrap_or(rest);
        let host_port = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
        let (p_host, p_port) = if let Some(stripped) = host_port.strip_prefix('[') {
            let (h, tail) = stripped.split_once(']')?;
            let port = tail
                .strip_prefix(':')
                .and_then(|p| p.parse::<u16>().ok())
                .unwrap_or_else(|| default_port_for_proto(scheme));
            (h.to_string(), port)
        } else if let Some((h, p)) = host_port.rsplit_once(':') {
            let port = p
                .parse::<u16>()
                .unwrap_or_else(|_| default_port_for_proto(scheme));
            (h.to_string(), port)
        } else {
            (host_port.to_string(), default_port_for_proto(scheme))
        };
        if p_host.is_empty() {
            return None;
        }
        if scheme.to_ascii_lowercase().starts_with("socks") {
            Some(vec![ResolvedProxy::Socks(p_host, p_port)])
        } else {
            Some(vec![ResolvedProxy::Http(p_host, p_port)])
        }
    }

    fn has_env_proxy() -> bool {
        [
            "http_proxy",
            "HTTP_PROXY",
            "https_proxy",
            "HTTPS_PROXY",
            "all_proxy",
            "ALL_PROXY",
        ]
        .iter()
        .any(|k| std::env::var(k).is_ok_and(|v| !v.trim().is_empty()))
    }

    pub(super) fn init_platform<V: VM + ?Sized>(vm: &V) -> bool {
        let holder = vm
            .resource_manager()
            .get_or_init(|| GioHolder(GioProxyApi::load().map(Arc::new)));
        holder.is_ok_and(|h| h.0.is_some()) || has_env_proxy()
    }

    pub(super) async fn resolve_proxies<V: VM + ?Sized>(
        vm: &V,
        proto: String,
        host: String,
    ) -> Option<Vec<ResolvedProxy>> {
        let gio = vm
            .resource_manager()
            .get_or_init(|| GioHolder(GioProxyApi::load().map(Arc::new)))
            .ok()
            .and_then(|h| h.0.clone());
        tokio::task::spawn_blocking(move || {
            if let Some(api) = gio
                && let Some(proxies) = api.lookup_proxies(&proto, &host)
            {
                return Some(proxies);
            }
            parse_env_proxy(&proto, &host)
        })
        .await
        .ok()
        .flatten()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn test_gio_debug_and_env_proxy_helpers() {
            if let Some(api) = GioProxyApi::load() {
                let dbg_str = format!("{api:?}");
                assert!(dbg_str.contains("GioProxyApi"));
                // NUL byte in host makes CString::new fail and return None
                assert!(api.lookup_proxies("http", "bad\0host").is_none());
            }
            let _ = has_env_proxy();
            let _ = host_matches_no_proxy("example.com");
            let _ = parse_env_proxy("http", "example.com");
        }
    }
}

// ---------------------------------------------------------------------------
// Windows WinHTTP system proxy resolution
// ---------------------------------------------------------------------------
#[cfg(target_os = "windows")]
mod platform {
    use super::{ResolvedProxy, default_port_for_proto};
    use ristretto_types::VM;
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::Networking::WinHttp::{
        WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, WINHTTP_AUTO_DETECT_TYPE_DHCP,
        WINHTTP_AUTO_DETECT_TYPE_DNS_A, WINHTTP_AUTOPROXY_AUTO_DETECT,
        WINHTTP_AUTOPROXY_CONFIG_URL, WINHTTP_AUTOPROXY_OPTIONS,
        WINHTTP_CURRENT_USER_IE_PROXY_CONFIG, WINHTTP_PROXY_INFO, WinHttpCloseHandle,
        WinHttpGetIEProxyConfigForCurrentUser, WinHttpGetProxyForUrl, WinHttpOpen,
    };

    struct WinHttpSession(*mut c_void);

    impl std::fmt::Debug for WinHttpSession {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("WinHttpSession").finish_non_exhaustive()
        }
    }

    #[expect(unsafe_code, reason = "WinHTTP session handles are thread-safe")]
    // SAFETY: WinHTTP HINTERNET session handles are thread-safe across calls.
    unsafe impl Send for WinHttpSession {}
    #[expect(unsafe_code, reason = "WinHTTP session handles are thread-safe")]
    // SAFETY: WinHTTP HINTERNET session handles are thread-safe across shared references.
    unsafe impl Sync for WinHttpSession {}

    impl Drop for WinHttpSession {
        #[expect(unsafe_code, reason = "closing owned WinHTTP session handle")]
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was returned by `WinHttpOpen`.
                unsafe {
                    let _ = WinHttpCloseHandle(self.0);
                }
            }
        }
    }

    #[expect(unsafe_code, reason = "reading NUL-terminated UTF-16 WinHTTP string")]
    fn wide_ptr_to_string(ptr: *const u16) -> Option<String> {
        if ptr.is_null() {
            return None;
        }
        let mut len = 0usize;
        // SAFETY: `ptr` points to a NUL-terminated UTF-16 buffer allocated by WinHTTP.
        while unsafe { *ptr.add(len) } != 0 {
            len += 1;
        }
        // SAFETY: Verified `len` non-NUL UTF-16 code units.
        let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
        Some(String::from_utf16_lossy(slice))
    }

    #[expect(unsafe_code, reason = "freeing WinHTTP GlobalAlloc string pointer")]
    fn global_free_ptr(ptr: *mut u16) {
        if !ptr.is_null() {
            // SAFETY: `ptr` was allocated by WinHTTP via `GlobalAlloc`.
            unsafe {
                let _ = GlobalFree(ptr.cast());
            }
        }
    }

    fn host_is_bypassed(host: &str, bypass: &str) -> bool {
        let host_lower = host.to_ascii_lowercase();
        for entry in bypass
            .split([';', ' '])
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if entry.eq_ignore_ascii_case("<local>") && !host.contains('.') {
                return true;
            }
            let pat = entry.to_ascii_lowercase();
            if host_lower.starts_with(&pat) {
                return true;
            }
        }
        false
    }

    fn parse_win_proxy_list(proxy_str: &str, proto: &str) -> Vec<ResolvedProxy> {
        let mut out = Vec::new();
        for token in proxy_str
            .split([' ', ';', '\t', '\r', '\n'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let rest = if let Some((scheme, rhs)) = token.split_once('=') {
                if !scheme.eq_ignore_ascii_case(proto) {
                    continue;
                }
                rhs
            } else {
                token
            };
            let rest = rest.split_once("://").map_or(rest, |(_, rhs)| rhs);
            let (p_host, p_port) = if let Some(stripped) = rest.strip_prefix('[') {
                let Some((h, tail)) = stripped.split_once(']') else {
                    continue;
                };
                let port = tail
                    .strip_prefix(':')
                    .and_then(|p| p.parse::<u16>().ok())
                    .unwrap_or_else(|| default_port_for_proto(proto));
                (h.to_string(), port)
            } else if let Some((h, p)) = rest.rsplit_once(':') {
                let port = p
                    .parse::<u16>()
                    .unwrap_or_else(|_| default_port_for_proto(proto));
                (h.to_string(), port)
            } else {
                (rest.to_string(), default_port_for_proto(proto))
            };
            if p_host.is_empty() {
                continue;
            }
            if proto.eq_ignore_ascii_case("socks") {
                out.push(ResolvedProxy::Socks(p_host, p_port));
            } else {
                out.push(ResolvedProxy::Http(p_host, p_port));
            }
        }
        out
    }

    #[expect(unsafe_code, reason = "WinHttpOpen initialization")]
    fn get_or_open_session<V: VM + ?Sized>(vm: &V) -> Option<std::sync::Arc<WinHttpSession>> {
        let agent: Vec<u16> = "Only used internal\0".encode_utf16().collect();
        vm.resource_manager()
            .get_or_init(|| {
                // SAFETY: Valid UTF-16 user-agent string and null proxy pointers.
                let h = unsafe {
                    WinHttpOpen(
                        agent.as_ptr(),
                        WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                        std::ptr::null(),
                        std::ptr::null(),
                        0,
                    )
                };
                WinHttpSession(h)
            })
            .ok()
    }

    pub(super) fn init_platform<V: VM + ?Sized>(vm: &V) -> bool {
        get_or_open_session(vm).is_some_and(|s| !s.0.is_null())
    }

    #[expect(unsafe_code, reason = "WinHTTP IE and auto-proxy lookup")]
    pub(super) async fn resolve_proxies<V: VM + ?Sized>(
        vm: &V,
        proto: String,
        host: String,
    ) -> Option<Vec<ResolvedProxy>> {
        let session = get_or_open_session(vm)?;
        if session.0.is_null() {
            return None;
        }
        tokio::task::spawn_blocking(move || {
            // SAFETY: All-zeros is a valid initial representation for this Win32 POD output struct.
            let mut ie_cfg: WINHTTP_CURRENT_USER_IE_PROXY_CONFIG = unsafe { std::mem::zeroed() };
            // SAFETY: `ie_cfg` is a valid zero-initialized output struct.
            if unsafe { WinHttpGetIEProxyConfigForCurrentUser(&raw mut ie_cfg) } == 0 {
                return None;
            }
            // SAFETY: All-zeros is a valid initial representation for this Win32 POD output struct.
            let mut proxy_info: WINHTTP_PROXY_INFO = unsafe { std::mem::zeroed() };
            let mut use_auto_result = false;
            if ie_cfg.fAutoDetect != 0 || !ie_cfg.lpszAutoConfigUrl.is_null() {
                // SAFETY: All-zeros is a valid initial representation for this Win32 POD options struct.
                let mut opts: WINHTTP_AUTOPROXY_OPTIONS = unsafe { std::mem::zeroed() };
                if ie_cfg.fAutoDetect != 0 {
                    opts.dwFlags |= WINHTTP_AUTOPROXY_AUTO_DETECT;
                    opts.dwAutoDetectFlags =
                        WINHTTP_AUTO_DETECT_TYPE_DHCP | WINHTTP_AUTO_DETECT_TYPE_DNS_A;
                }
                if !ie_cfg.lpszAutoConfigUrl.is_null() {
                    opts.dwFlags |= WINHTTP_AUTOPROXY_CONFIG_URL;
                    opts.lpszAutoConfigUrl = ie_cfg.lpszAutoConfigUrl;
                }
                opts.fAutoLogonIfChallenged = 1;
                let url_wide: Vec<u16> = format!("{proto}://{host}\0").encode_utf16().collect();
                // SAFETY: Valid WinHTTP session, UTF-16 URL, options, and output struct.
                if unsafe {
                    WinHttpGetProxyForUrl(
                        session.0,
                        url_wide.as_ptr(),
                        &raw mut opts,
                        &raw mut proxy_info,
                    )
                } != 0
                {
                    use_auto_result = true;
                }
            }

            let proxy_str = if use_auto_result {
                wide_ptr_to_string(proxy_info.lpszProxy)
            } else {
                wide_ptr_to_string(ie_cfg.lpszProxy)
            };
            let bypass_str = if use_auto_result {
                wide_ptr_to_string(proxy_info.lpszProxyBypass)
            } else {
                wide_ptr_to_string(ie_cfg.lpszProxyBypass)
            };

            global_free_ptr(ie_cfg.lpszAutoConfigUrl);
            global_free_ptr(ie_cfg.lpszProxy);
            global_free_ptr(ie_cfg.lpszProxyBypass);
            global_free_ptr(proxy_info.lpszProxy);
            global_free_ptr(proxy_info.lpszProxyBypass);

            if let Some(bypass) = bypass_str.as_deref()
                && host_is_bypassed(&host, bypass)
            {
                return None;
            }
            let list = parse_win_proxy_list(proxy_str.as_deref()?, &proto);
            if list.is_empty() { None } else { Some(list) }
        })
        .await
        .ok()
        .flatten()
    }
}

#[cfg(target_family = "wasm")]
mod platform {
    use super::ResolvedProxy;
    use ristretto_types::VM;

    pub(super) fn init_platform<V: VM + ?Sized>(_vm: &V) -> bool {
        false
    }

    #[expect(
        clippy::unused_async,
        reason = "matches async signature of native platform::resolve_proxies"
    )]
    pub(super) async fn resolve_proxies<V: VM + ?Sized>(
        _vm: &V,
        _proto: String,
        _host: String,
    ) -> Option<Vec<ResolvedProxy>> {
        None
    }
}

#[intrinsic_method(
    "sun/net/spi/DefaultProxySelector.getSystemProxies(Ljava/lang/String;Ljava/lang/String;)[Ljava/net/Proxy;",
    GreaterThan(JAVA_8)
)]
pub async fn get_system_proxies<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let host_ref = parameters.pop_reference()?;
    let proto_ref = parameters.pop_reference()?;
    // Instance method: discard receiver `this` if present.
    let _ = parameters.pop_reference();

    let (Some(proto_obj), Some(host_obj)) = (proto_ref, host_ref) else {
        return Ok(Some(Value::Object(None)));
    };
    let proto = proto_obj.as_object_view()?.as_string()?;
    let host = host_obj.as_object_view()?.as_string()?;
    let vm = thread.vm()?;

    let Some(proxies) = platform::resolve_proxies(vm.as_ref(), proto, host).await else {
        return Ok(Some(Value::Object(None)));
    };

    let mut elements = Vec::with_capacity(proxies.len());
    for proxy in &proxies {
        elements.push(resolved_proxy_to_java(&thread, proxy).await?);
    }
    let array_class = thread.class("[Ljava/net/Proxy;").await?;
    let reference = Reference::try_from((array_class, elements))?;
    Ok(Some(
        Value::try_new_object_async(vm.garbage_collector(), reference).await?,
    ))
}

#[intrinsic_method(
    "sun/net/spi/DefaultProxySelector.getSystemProxy(Ljava/lang/String;Ljava/lang/String;)Ljava/net/Proxy;",
    LessThanOrEqual(JAVA_8)
)]
pub async fn get_system_proxy<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let host_ref = parameters.pop_reference()?;
    let proto_ref = parameters.pop_reference()?;
    let _ = parameters.pop_reference();

    let (Some(proto_obj), Some(host_obj)) = (proto_ref, host_ref) else {
        return Ok(Some(Value::Object(None)));
    };
    let proto = proto_obj.as_object_view()?.as_string()?;
    let host = host_obj.as_object_view()?.as_string()?;
    let vm = thread.vm()?;

    let Some(proxies) = platform::resolve_proxies(vm.as_ref(), proto, host).await else {
        return Ok(Some(Value::Object(None)));
    };
    let Some(first) = proxies.first() else {
        return Ok(Some(Value::Object(None)));
    };
    Ok(Some(resolved_proxy_to_java(&thread, first).await?))
}

#[intrinsic_method("sun/net/spi/DefaultProxySelector.init()Z", Any)]
pub fn init<T: Thread + 'static>(thread: Arc<T>, _parameters: Parameters) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    Ok(Some(Value::from(platform::init_platform(vm.as_ref()))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn system_proxy_conversion_preserves_type_and_unresolved_endpoint() -> Result<()> {
        let (vm, _) = crate::test::thread().await?;
        let thread = vm
            .thread_handles()
            .get(&1)
            .await
            .expect("main thread")
            .thread
            .clone();
        let class = thread.class("java/net/Proxy").await?;
        let direct = resolved_proxy_to_java(&thread, &ResolvedProxy::Direct).await?;
        assert_eq!(direct, class.static_value("NO_PROXY")?);
        let kind = thread.class("java/net/Proxy$Type").await?;
        for (resolved, name, port) in [
            (
                ResolvedProxy::Http("proxy.example".into(), 8080),
                "HTTP",
                8080,
            ),
            (
                ResolvedProxy::Socks("proxy.example".into(), 1080),
                "SOCKS",
                1080,
            ),
        ] {
            let proxy = resolved_proxy_to_java(&thread, &resolved).await?;
            let actual = vm
                .try_invoke(
                    "java/net/Proxy",
                    "type()Ljava/net/Proxy$Type;",
                    std::slice::from_ref(&proxy),
                )
                .await?;
            assert_eq!(actual, kind.static_value(name)?);
            let addr = vm
                .try_invoke(
                    "java/net/Proxy",
                    "address()Ljava/net/SocketAddress;",
                    &[proxy],
                )
                .await?;
            let class = "java/net/InetSocketAddress";
            let receiver = std::slice::from_ref(&addr);
            assert!(
                vm.try_invoke(class, "isUnresolved()Z", receiver)
                    .await?
                    .as_bool()?
            );
            assert_eq!(
                vm.try_invoke(class, "getHostString()Ljava/lang/String;", receiver)
                    .await?
                    .as_string()?,
                "proxy.example"
            );
            assert_eq!(
                vm.try_invoke(class, "getPort()I", receiver).await?,
                Value::Int(port)
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_init_and_null_lookups() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let initialized = init(Arc::clone(&thread), Parameters::default())?
            .expect("init")
            .as_bool()?;
        #[cfg(target_os = "macos")]
        assert!(initialized);
        #[cfg(target_family = "wasm")]
        assert!(!initialized);
        #[cfg(not(any(target_os = "macos", target_family = "wasm")))]
        let _ = initialized;

        let null_res = get_system_proxies(
            Arc::clone(&thread),
            Parameters::new(vec![Value::Object(None), Value::Object(None)]),
        )
        .await?;
        assert_eq!(null_res, Some(Value::Object(None)));

        let proto = "http".to_object(thread.as_ref()).await?;
        let host = "localhost".to_object(thread.as_ref()).await?;
        let res = get_system_proxies(
            thread,
            Parameters::new(vec![Value::Object(None), proto, host]),
        )
        .await?;
        assert!(res.is_some());
        Ok(())
    }

    #[tokio::test]
    async fn test_get_system_proxy_java8() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let null_res = get_system_proxy(
            Arc::clone(&thread),
            Parameters::new(vec![Value::Object(None), Value::Object(None)]),
        )
        .await?;
        assert_eq!(null_res, Some(Value::Object(None)));

        let proto = "http".to_object(thread.as_ref()).await?;
        let host = "localhost".to_object(thread.as_ref()).await?;
        let res = get_system_proxy(
            thread,
            Parameters::new(vec![Value::Object(None), proto, host]),
        )
        .await?;
        assert!(res.is_some());
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn test_default_port_for_proto() {
        assert_eq!(443, default_port_for_proto("https"));
        assert_eq!(443, default_port_for_proto("HTTPS"));
        assert_eq!(1080, default_port_for_proto("socks"));
        assert_eq!(1080, default_port_for_proto("socks4"));
        assert_eq!(1080, default_port_for_proto("SOCKS5"));
        assert_eq!(80, default_port_for_proto("http"));
        assert_eq!(80, default_port_for_proto("ftp"));
        assert_eq!(80, default_port_for_proto(""));
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[tokio::test]
    async fn test_unix_proxy_helpers_and_nul_fallback() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;

        // Passing a host containing NUL causes GIO CString::new to return None,
        // exercising the fallback into parse_env_proxy and None return in get_system_proxies.
        let proto = "http".to_object(thread.as_ref()).await?;
        let nul_host = "bad\0host".to_object(thread.as_ref()).await?;
        let res = get_system_proxies(
            Arc::clone(&thread),
            Parameters::new(vec![Value::Object(None), proto, nul_host]),
        )
        .await?;
        assert!(res.is_some());

        let (_vm8, thread8) = crate::test::java8_thread().await?;
        let proto8 = "http".to_object(thread8.as_ref()).await?;
        let nul_host8 = "bad\0host".to_object(thread8.as_ref()).await?;
        let res8 = get_system_proxy(
            thread8,
            Parameters::new(vec![Value::Object(None), proto8, nul_host8]),
        )
        .await?;
        assert!(res8.is_some());
        Ok(())
    }
}
