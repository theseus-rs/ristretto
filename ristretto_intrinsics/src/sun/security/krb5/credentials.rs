use ristretto_classfile::VersionSpecification::Any;
#[cfg(any(target_os = "macos", target_os = "windows", test))]
use ristretto_classloader::Reference;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
#[cfg(any(target_os = "macos", target_os = "windows", test))]
use ristretto_types::{JavaObject, VM};
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[cfg(any(target_os = "macos", target_os = "windows", test))]
#[derive(Debug)]
struct AcquiredCreds {
    ticket_der: Vec<u8>,
    client_name: String,
    client_name_type: i32,
    server_name: String,
    server_name_type: i32,
    key_type: i32,
    key_value: Vec<u8>,
    ticket_flags: u32,
    auth_time_ms: Option<i64>,
    start_time_ms: Option<i64>,
    end_time_ms: Option<i64>,
    renew_till_ms: Option<i64>,
    addresses: Vec<(i32, Vec<u8>)>,
}

#[cfg(any(target_os = "windows", test))]
fn filetime_to_unix_ms(filetime: i64) -> Option<i64> {
    if filetime <= 0 {
        return None;
    }
    Some((filetime / 10_000) - 11_644_473_600_000)
}

#[cfg(target_os = "macos")]
#[expect(
    unsafe_code,
    reason = "macOS native Kerberos credential cache access loads Kerberos.framework via FFI"
)]
mod macos_krb5 {
    use super::AcquiredCreds;
    use libloading::Library;
    use std::ffi::{CStr, c_char, c_int, c_uint, c_void};
    use std::ptr;
    use std::time::{SystemTime, UNIX_EPOCH};

    const KERBEROS_FRAMEWORK_PATH: &str = "/System/Library/Frameworks/Kerberos.framework/Kerberos";
    const KRB5_TC_OPENCLOSE: u32 = 1;
    const KRB5_NT_PRINCIPAL: i32 = 1;

    type Krb5Context = *mut c_void;
    type Krb5Ccache = *mut c_void;
    type Krb5CcCursor = *mut c_void;
    type Krb5ErrorCode = i32;

    #[cfg_attr(target_arch = "x86_64", repr(C, packed(2)))]
    #[cfg_attr(not(target_arch = "x86_64"), repr(C))]
    #[derive(Clone, Copy)]
    struct Krb5Data {
        magic: i32,
        length: c_uint,
        data: *mut c_char,
    }

    #[cfg_attr(target_arch = "x86_64", repr(C, packed(2)))]
    #[cfg_attr(not(target_arch = "x86_64"), repr(C))]
    #[derive(Clone, Copy)]
    struct Krb5PrincipalData {
        magic: i32,
        realm: Krb5Data,
        data: *mut Krb5Data,
        length: i32,
        type_: i32,
    }

    #[cfg_attr(target_arch = "x86_64", repr(C, packed(2)))]
    #[cfg_attr(not(target_arch = "x86_64"), repr(C))]
    #[derive(Clone, Copy)]
    struct Krb5Address {
        magic: i32,
        addrtype: i32,
        length: c_uint,
        contents: *mut u8,
    }

    #[cfg_attr(target_arch = "x86_64", repr(C, packed(2)))]
    #[cfg_attr(not(target_arch = "x86_64"), repr(C))]
    #[derive(Clone, Copy)]
    struct Krb5Keyblock {
        magic: i32,
        enctype: i32,
        length: c_uint,
        contents: *mut u8,
    }

    #[cfg_attr(target_arch = "x86_64", repr(C, packed(2)))]
    #[cfg_attr(not(target_arch = "x86_64"), repr(C))]
    #[derive(Clone, Copy)]
    struct Krb5TicketTimes {
        authtime: i32,
        starttime: i32,
        endtime: i32,
        renew_till: i32,
    }

    #[cfg_attr(target_arch = "x86_64", repr(C, packed(2)))]
    #[cfg_attr(not(target_arch = "x86_64"), repr(C))]
    #[derive(Clone, Copy)]
    struct Krb5Creds {
        magic: i32,
        client: *mut Krb5PrincipalData,
        server: *mut Krb5PrincipalData,
        keyblock: Krb5Keyblock,
        times: Krb5TicketTimes,
        is_skey: c_uint,
        ticket_flags: i32,
        addresses: *mut *mut Krb5Address,
        ticket: Krb5Data,
        second_ticket: Krb5Data,
        authdata: *mut *mut c_void,
    }

    type FnInitContext = unsafe extern "C" fn(*mut Krb5Context) -> Krb5ErrorCode;
    type FnFreeContext = unsafe extern "C" fn(Krb5Context);
    type FnCcDefault = unsafe extern "C" fn(Krb5Context, *mut Krb5Ccache) -> Krb5ErrorCode;
    type FnCcSetFlags = unsafe extern "C" fn(Krb5Context, Krb5Ccache, u32) -> Krb5ErrorCode;
    type FnCcStartSeqGet =
        unsafe extern "C" fn(Krb5Context, Krb5Ccache, *mut Krb5CcCursor) -> Krb5ErrorCode;
    type FnCcNextCred = unsafe extern "C" fn(
        Krb5Context,
        Krb5Ccache,
        *mut Krb5CcCursor,
        *mut Krb5Creds,
    ) -> Krb5ErrorCode;
    type FnCcEndSeqGet =
        unsafe extern "C" fn(Krb5Context, Krb5Ccache, *mut Krb5CcCursor) -> Krb5ErrorCode;
    type FnUnparseName = unsafe extern "C" fn(
        Krb5Context,
        *const Krb5PrincipalData,
        *mut *mut c_char,
    ) -> Krb5ErrorCode;
    type FnFreeUnparsedName = unsafe extern "C" fn(Krb5Context, *mut c_char);
    type FnFreeCredContents = unsafe extern "C" fn(Krb5Context, *mut Krb5Creds);
    type FnCcClose = unsafe extern "C" fn(Krb5Context, Krb5Ccache) -> Krb5ErrorCode;

    fn is_tgt_server_name(server: &str) -> bool {
        if server == "krb5_ccache_conf_data/proxy_impersonator@X-CACHECONF:" {
            return false;
        }
        let Some(rest) = server.strip_prefix("krbtgt/") else {
            return false;
        };
        let Some((target_realm, home_realm)) = rest.split_once('@') else {
            return false;
        };
        !target_realm.is_empty() && target_realm == home_realm
    }

    fn secs_to_ms(secs: i32) -> Option<i64> {
        if secs == 0 {
            None
        } else {
            Some(i64::from(secs) * 1_000)
        }
    }

    fn extract_addresses(addresses_ptr: *mut *mut Krb5Address) -> Vec<(i32, Vec<u8>)> {
        let mut addrs = Vec::new();
        if addresses_ptr.is_null() {
            return addrs;
        }
        let mut idx = 0usize;
        loop {
            // SAFETY: `addresses` is a NULL-terminated array of pointers.
            let addr_ptr = unsafe { *addresses_ptr.add(idx) };
            if addr_ptr.is_null() {
                break;
            }
            // SAFETY: `addr_ptr` points to a valid `Krb5Address`.
            let addr = unsafe { ptr::read_unaligned(addr_ptr) };
            if !addr.contents.is_null() && addr.length > 0 {
                let alen = usize::try_from(addr.length).unwrap_or(0);
                // SAFETY: `addr.contents` has `alen` bytes.
                let abytes = unsafe { std::slice::from_raw_parts(addr.contents, alen) }.to_vec();
                addrs.push((addr.addrtype, abytes));
            }
            idx += 1;
        }
        addrs
    }

    #[expect(clippy::too_many_lines)]
    pub(super) fn acquire_default_tgt(e_types: &[i32]) -> Option<AcquiredCreds> {
        if e_types.is_empty() {
            return None;
        }
        // SAFETY: Loads the macOS system Kerberos framework dynamically.
        let lib = unsafe { Library::new(KERBEROS_FRAMEWORK_PATH) }.ok()?;

        // SAFETY: Resolving documented MIT/Heimdal Kerberos C symbols from Kerberos.framework.
        let (
            init_context,
            free_context,
            cc_default,
            cc_set_flags,
            cc_start_seq_get,
            cc_next_cred,
            cc_end_seq_get,
            cc_close,
            unparse_name,
            free_unparsed_name,
            free_cred_contents,
        ) = unsafe {
            (
                *lib.get::<FnInitContext>(b"krb5_init_context\0").ok()?,
                *lib.get::<FnFreeContext>(b"krb5_free_context\0").ok()?,
                *lib.get::<FnCcDefault>(b"krb5_cc_default\0").ok()?,
                *lib.get::<FnCcSetFlags>(b"krb5_cc_set_flags\0").ok()?,
                *lib.get::<FnCcStartSeqGet>(b"krb5_cc_start_seq_get\0")
                    .ok()?,
                *lib.get::<FnCcNextCred>(b"krb5_cc_next_cred\0").ok()?,
                *lib.get::<FnCcEndSeqGet>(b"krb5_cc_end_seq_get\0").ok()?,
                *lib.get::<FnCcClose>(b"krb5_cc_close\0").ok()?,
                *lib.get::<FnUnparseName>(b"krb5_unparse_name\0").ok()?,
                *lib.get::<FnFreeUnparsedName>(b"krb5_free_unparsed_name\0")
                    .ok()?,
                *lib.get::<FnFreeCredContents>(b"krb5_free_cred_contents\0")
                    .ok()?,
            )
        };

        let mut ctx: Krb5Context = ptr::null_mut();
        // SAFETY: Initializes a Kerberos context.
        if unsafe { init_context(&raw mut ctx) } != 0 || ctx.is_null() {
            return None;
        }

        let mut ccache: Krb5Ccache = ptr::null_mut();
        // SAFETY: Resolves the default credentials cache.
        if unsafe { cc_default(ctx, &raw mut ccache) } != 0 || ccache.is_null() {
            // SAFETY: Releases Kerberos context.
            unsafe {
                free_context(ctx);
            }
            return None;
        }

        // SAFETY: Clears OPENCLOSE flag for sequential iteration.
        let _ = unsafe { cc_set_flags(ctx, ccache, 0) };
        let mut cursor: Krb5CcCursor = ptr::null_mut();
        // SAFETY: Starts iterating credentials in `ccache`.
        if unsafe { cc_start_seq_get(ctx, ccache, &raw mut cursor) } != 0 {
            // SAFETY: Restores flags and frees resources.
            unsafe {
                let _ = cc_set_flags(ctx, ccache, KRB5_TC_OPENCLOSE);
                let _ = cc_close(ctx, ccache);
                free_context(ctx);
            }
            return None;
        }

        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0i64, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
        let mut found: Option<AcquiredCreds> = None;

        loop {
            // SAFETY: `Krb5Creds` is a plain C struct safe to zero-initialize.
            let mut creds: Krb5Creds = unsafe { std::mem::zeroed() };
            // SAFETY: Reads the next credential entry from `ccache`.
            if unsafe { cc_next_cred(ctx, ccache, &raw mut cursor, &raw mut creds) } != 0 {
                break;
            }

            let server_ptr = creds.server;
            let client_ptr = creds.client;
            let keyblock = creds.keyblock;
            let key_type = keyblock.enctype;
            let times = creds.times;
            let ticket_flags = creds.ticket_flags;
            let ticket = creds.ticket;
            let addresses_ptr = creds.addresses;

            let mut matched = false;
            if !server_ptr.is_null()
                && !client_ptr.is_null()
                && i64::from(times.endtime) > now_secs
                && e_types.contains(&key_type)
                && !keyblock.contents.is_null()
                && keyblock.length > 0
                && !ticket.data.is_null()
                && ticket.length > 0
            {
                let mut server_cstr: *mut c_char = ptr::null_mut();
                // SAFETY: Unparses server principal name.
                if unsafe { unparse_name(ctx, server_ptr, &raw mut server_cstr) } == 0
                    && !server_cstr.is_null()
                {
                    // SAFETY: `server_cstr` is a NUL-terminated string allocated by krb5.
                    let server_name = unsafe { CStr::from_ptr(server_cstr) }
                        .to_string_lossy()
                        .into_owned();
                    // SAFETY: Frees `server_cstr`.
                    unsafe {
                        free_unparsed_name(ctx, server_cstr);
                    }

                    if is_tgt_server_name(&server_name) {
                        let mut client_cstr: *mut c_char = ptr::null_mut();
                        // SAFETY: Unparses client principal name.
                        if unsafe { unparse_name(ctx, client_ptr, &raw mut client_cstr) } == 0
                            && !client_cstr.is_null()
                        {
                            // SAFETY: `client_cstr` is a NUL-terminated string allocated by krb5.
                            let client_name = unsafe { CStr::from_ptr(client_cstr) }
                                .to_string_lossy()
                                .into_owned();
                            // SAFETY: Frees `client_cstr`.
                            unsafe {
                                free_unparsed_name(ctx, client_cstr);
                            }

                            // SAFETY: `client_ptr` and `server_ptr` are valid krb5 principals.
                            let client_type = unsafe { (*client_ptr).type_ };
                            // SAFETY: `server_ptr` is a valid krb5 principal.
                            let server_type = unsafe { (*server_ptr).type_ };
                            let key_len = usize::try_from(keyblock.length).unwrap_or(0);
                            let ticket_len = usize::try_from(ticket.length).unwrap_or(0);
                            // SAFETY: Slices are bounded by krb5-reported lengths.
                            let key_value =
                                unsafe { std::slice::from_raw_parts(keyblock.contents, key_len) }
                                    .to_vec();
                            // SAFETY: Slices are bounded by krb5-reported lengths.
                            let ticket_der = unsafe {
                                std::slice::from_raw_parts(ticket.data.cast::<u8>(), ticket_len)
                            }
                            .to_vec();

                            let addrs = extract_addresses(addresses_ptr);

                            found = Some(AcquiredCreds {
                                ticket_der,
                                client_name,
                                client_name_type: if client_type == 0 {
                                    KRB5_NT_PRINCIPAL
                                } else {
                                    client_type
                                },
                                server_name,
                                server_name_type: if server_type == 0 {
                                    KRB5_NT_PRINCIPAL
                                } else {
                                    server_type
                                },
                                key_type,
                                key_value,
                                ticket_flags: ticket_flags.cast_unsigned(),
                                auth_time_ms: secs_to_ms(times.authtime),
                                start_time_ms: secs_to_ms(times.starttime),
                                end_time_ms: secs_to_ms(times.endtime),
                                renew_till_ms: secs_to_ms(times.renew_till),
                                addresses: addrs,
                            });
                            matched = true;
                        }
                    }
                }
            }

            // SAFETY: Frees internal allocations inside `creds`.
            unsafe {
                free_cred_contents(ctx, &raw mut creds);
            }
            if matched {
                break;
            }
        }

        // SAFETY: Ends sequence iteration, restores flags, closes cache, and frees context.
        unsafe {
            let _ = cc_end_seq_get(ctx, ccache, &raw mut cursor);
            let _ = cc_set_flags(ctx, ccache, KRB5_TC_OPENCLOSE);
            let _ = cc_close(ctx, ccache);
            free_context(ctx);
        }
        let _ = c_int::default();
        found
    }
}

#[cfg(target_os = "windows")]
#[expect(
    unsafe_code,
    reason = "Windows native Kerberos TGT retrieval requires LSA FFI calls"
)]
mod windows_lsa {
    use super::{AcquiredCreds, filetime_to_unix_ms};
    use std::ffi::c_void;
    use std::ptr;
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::Security::Authentication::Identity::{
        KERB_EXTERNAL_NAME, KERB_EXTERNAL_TICKET, KERB_RETRIEVE_TICKET_DEFAULT,
        KERB_RETRIEVE_TICKET_USE_CACHE_ONLY, KERB_RETRIEVE_TKT_REQUEST, KERB_RETRIEVE_TKT_RESPONSE,
        KerbRetrieveEncodedTicketMessage, KerbRetrieveTicketMessage, LSA_STRING,
        LSA_UNICODE_STRING, LsaCallAuthenticationPackage, LsaConnectUntrusted,
        LsaDeregisterLogonProcess, LsaFreeReturnBuffer, LsaLookupAuthenticationPackage,
    };

    struct LsaHandle(HANDLE);

    impl Drop for LsaHandle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was opened via `LsaConnectUntrusted`.
                unsafe {
                    let _ = LsaDeregisterLogonProcess(self.0);
                }
            }
        }
    }

    struct LsaReturnBuffer(*mut c_void);

    impl Drop for LsaReturnBuffer {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was allocated by `LsaCallAuthenticationPackage`.
                unsafe {
                    let _ = LsaFreeReturnBuffer(self.0);
                }
            }
        }
    }

    fn unicode_string_to_rust(ustr: LSA_UNICODE_STRING) -> String {
        if ustr.Buffer.is_null() || ustr.Length == 0 {
            return String::new();
        }
        let count = usize::from(ustr.Length) / 2;
        // SAFETY: `ustr.Buffer` points to `count` UTF-16 code units.
        let slice = unsafe { std::slice::from_raw_parts(ustr.Buffer, count) };
        String::from_utf16_lossy(slice)
    }

    fn external_name_to_principal(
        name_ptr: *mut KERB_EXTERNAL_NAME,
        realm: &str,
    ) -> Option<(String, i32)> {
        if name_ptr.is_null() {
            return None;
        }
        // SAFETY: `name_ptr` points to a valid `KERB_EXTERNAL_NAME` in the LSA return buffer.
        let name = unsafe { &*name_ptr };
        let count = usize::from(name.NameCount);
        if count == 0 {
            return None;
        }
        // SAFETY: `Names` is a variable-length array of `NameCount` `LSA_UNICODE_STRING`s.
        let parts = unsafe { std::slice::from_raw_parts(name.Names.as_ptr(), count) };
        let joined: Vec<String> = parts.iter().map(|&u| unicode_string_to_rust(u)).collect();
        let full = if realm.is_empty() {
            joined.join("/")
        } else {
            format!("{}@{realm}", joined.join("/"))
        };
        Some((full, i32::from(name.NameType)))
    }

    fn ticket_to_creds(ticket: &KERB_EXTERNAL_TICKET) -> Option<AcquiredCreds> {
        if ticket.SessionKey.Length == 0
            || ticket.SessionKey.Value.is_null()
            || ticket.EncodedTicketSize == 0
            || ticket.EncodedTicket.is_null()
        {
            return None;
        }
        let domain = unicode_string_to_rust(ticket.DomainName);
        let alt_domain = unicode_string_to_rust(ticket.AltTargetDomainName);
        let client_realm = if alt_domain.is_empty() {
            &domain
        } else {
            &alt_domain
        };
        let (client_name, client_name_type) =
            external_name_to_principal(ticket.ClientName, client_realm)?;
        let (server_name, server_name_type) =
            external_name_to_principal(ticket.ServiceName, &domain)?;

        let key_len = usize::try_from(ticket.SessionKey.Length).ok()?;
        let tkt_len = usize::try_from(ticket.EncodedTicketSize).ok()?;
        // SAFETY: Slices are bounded by LSA-reported lengths inside the active LSA buffer.
        let key_value =
            unsafe { std::slice::from_raw_parts(ticket.SessionKey.Value, key_len) }.to_vec();
        // SAFETY: Slices are bounded by LSA-reported lengths inside the active LSA buffer.
        let ticket_der =
            unsafe { std::slice::from_raw_parts(ticket.EncodedTicket, tkt_len) }.to_vec();

        let start_ms = filetime_to_unix_ms(ticket.StartTime);
        Some(AcquiredCreds {
            ticket_der,
            client_name,
            client_name_type,
            server_name,
            server_name_type,
            key_type: ticket.SessionKey.KeyType,
            key_value,
            ticket_flags: ticket.TicketFlags,
            auth_time_ms: start_ms,
            start_time_ms: start_ms,
            end_time_ms: filetime_to_unix_ms(ticket.EndTime),
            renew_till_ms: filetime_to_unix_ms(ticket.RenewUntil),
            addresses: Vec::new(),
        })
    }

    fn retrieve_encoded_tgt(
        lsa: HANDLE,
        auth_pkg: u32,
        target: &str,
        etype: i32,
        cache_options: u32,
    ) -> Option<AcquiredCreds> {
        let target_w: Vec<u16> = target.encode_utf16().collect();
        let target_bytes_len = target_w.len().checked_mul(2)?;
        let header_size = size_of::<KERB_RETRIEVE_TKT_REQUEST>();
        let total_size = header_size.checked_add(target_bytes_len)?;
        let total_u32 = u32::try_from(total_size).ok()?;
        let target_u16_len = u16::try_from(target_bytes_len).ok()?;

        // Allocate aligned buffer holding KERB_RETRIEVE_TKT_REQUEST followed by target UTF-16.
        let word_count = total_size.div_ceil(size_of::<usize>());
        let mut words = vec![0usize; word_count];
        let base_ptr = words.as_mut_ptr().cast::<u8>();
        // SAFETY: `base_ptr` is aligned for `KERB_RETRIEVE_TKT_REQUEST` and spans `total_size` bytes.
        unsafe {
            #[expect(clippy::cast_ptr_alignment)]
            let target_dst = base_ptr.add(header_size).cast::<u16>();
            ptr::copy_nonoverlapping(target_w.as_ptr(), target_dst, target_w.len());

            let req = &mut *base_ptr.cast::<KERB_RETRIEVE_TKT_REQUEST>();
            req.MessageType = KerbRetrieveEncodedTicketMessage;
            req.TargetName.Length = target_u16_len;
            req.TargetName.MaximumLength = target_u16_len;
            req.TargetName.Buffer = target_dst;
            req.CacheOptions = cache_options;
            req.EncryptionType = etype;
        }

        let mut ret_buf: *mut c_void = ptr::null_mut();
        let mut ret_len: u32 = 0;
        let mut proto_status: i32 = 0;
        // SAFETY: Calls LSA with the contiguous submit buffer.
        let status = unsafe {
            LsaCallAuthenticationPackage(
                lsa,
                auth_pkg,
                base_ptr.cast(),
                total_u32,
                &raw mut ret_buf,
                &raw mut ret_len,
                &raw mut proto_status,
            )
        };
        let _guard = LsaReturnBuffer(ret_buf);
        if status != 0 || proto_status != 0 || ret_buf.is_null() {
            return None;
        }
        // SAFETY: `ret_buf` points to a valid `KERB_RETRIEVE_TKT_RESPONSE`.
        let resp = unsafe { &*ret_buf.cast::<KERB_RETRIEVE_TKT_RESPONSE>() };
        if resp.Ticket.SessionKey.KeyType != etype {
            return None;
        }
        ticket_to_creds(&resp.Ticket)
    }

    pub(super) fn acquire_default_tgt(e_types: &[i32]) -> Option<AcquiredCreds> {
        if e_types.is_empty() {
            return None;
        }
        let mut lsa_raw: HANDLE = ptr::null_mut();
        // SAFETY: Opens an untrusted connection to Windows LSA.
        if unsafe { LsaConnectUntrusted(&raw mut lsa_raw) } != 0 || lsa_raw.is_null() {
            return None;
        }
        let lsa = LsaHandle(lsa_raw);

        let mut pkg_name_bytes = *b"Kerberos";
        let pkg_name = LSA_STRING {
            Length: u16::try_from(pkg_name_bytes.len()).unwrap_or(8),
            MaximumLength: u16::try_from(pkg_name_bytes.len()).unwrap_or(8),
            Buffer: pkg_name_bytes.as_mut_ptr(),
        };
        let mut auth_pkg: u32 = 0;
        // SAFETY: Looks up the Kerberos authentication package ID.
        if unsafe { LsaLookupAuthenticationPackage(lsa.0, &raw const pkg_name, &raw mut auth_pkg) }
            != 0
        {
            return None;
        }

        // Step A: Try KerbRetrieveTicketMessage to inspect the default TGT.
        // SAFETY: Plain Win32 POD request struct.
        let mut req: KERB_RETRIEVE_TKT_REQUEST = unsafe { std::mem::zeroed() };
        req.MessageType = KerbRetrieveTicketMessage;
        let submit_len = u32::try_from(size_of::<KERB_RETRIEVE_TKT_REQUEST>()).ok()?;
        let mut ret_buf: *mut c_void = ptr::null_mut();
        let mut ret_len: u32 = 0;
        let mut proto_status: i32 = 0;
        // SAFETY: Queries default TGT from LSA cache.
        let status = unsafe {
            LsaCallAuthenticationPackage(
                lsa.0,
                auth_pkg,
                (&raw const req).cast(),
                submit_len,
                &raw mut ret_buf,
                &raw mut ret_len,
                &raw mut proto_status,
            )
        };
        let _guard = LsaReturnBuffer(ret_buf);
        if status != 0 || proto_status != 0 || ret_buf.is_null() {
            return None;
        }

        // SAFETY: `ret_buf` holds a valid `KERB_RETRIEVE_TKT_RESPONSE`.
        let resp = unsafe { &*ret_buf.cast::<KERB_RETRIEVE_TKT_RESPONSE>() };
        if resp.Ticket.SessionKey.Length > 0
            && !resp.Ticket.SessionKey.Value.is_null()
            && e_types.contains(&resp.Ticket.SessionKey.KeyType)
            && let Some(creds) = ticket_to_creds(&resp.Ticket)
        {
            return Some(creds);
        }

        // Step B: Request encoded ticket for each allowed encryption type.
        let domain = unicode_string_to_rust(resp.Ticket.DomainName);
        if domain.is_empty() {
            return None;
        }
        let target = format!("krbtgt/{domain}");
        for &cache_opts in &[
            KERB_RETRIEVE_TICKET_USE_CACHE_ONLY,
            KERB_RETRIEVE_TICKET_DEFAULT,
        ] {
            for &etype in e_types {
                if let Some(creds) =
                    retrieve_encoded_tgt(lsa.0, auth_pkg, &target, etype, cache_opts)
                {
                    return Some(creds);
                }
            }
        }
        None
    }
}

#[cfg(any(target_os = "macos", target_os = "windows", test))]
fn bytes_to_signed(bytes: &[u8]) -> Vec<i8> {
    bytes.iter().map(|&byte| byte.cast_signed()).collect()
}

#[cfg(any(target_os = "macos", target_os = "windows", test))]
async fn build_kerberos_time<T: Thread + 'static>(
    thread: &Arc<T>,
    epoch_ms: Option<i64>,
) -> Result<Value> {
    match epoch_ms {
        Some(ms) => {
            thread
                .object(
                    "sun/security/krb5/internal/KerberosTime",
                    "J",
                    &[Value::Long(ms)],
                )
                .await
        }
        None => Ok(Value::Object(None)),
    }
}

#[cfg(any(target_os = "macos", target_os = "windows", test))]
#[expect(clippy::too_many_lines)]
async fn build_java_credentials<T: Thread + 'static>(
    thread: &Arc<T>,
    creds: AcquiredCreds,
) -> Result<Value> {
    let vm = thread.vm()?;
    let gc = vm.garbage_collector();

    let ticket_bytes =
        Value::try_new_object_async(gc, Reference::from(bytes_to_signed(&creds.ticket_der)))
            .await?;
    let ticket = thread
        .object("sun/security/krb5/internal/Ticket", "[B", &[ticket_bytes])
        .await?;

    let client_str = creds.client_name.to_object(thread).await?;
    let client = thread
        .object(
            "sun/security/krb5/PrincipalName",
            "Ljava/lang/String;I",
            &[client_str, Value::Int(creds.client_name_type)],
        )
        .await?;

    let server_str = creds.server_name.to_object(thread).await?;
    let server = thread
        .object(
            "sun/security/krb5/PrincipalName",
            "Ljava/lang/String;I",
            &[server_str, Value::Int(creds.server_name_type)],
        )
        .await?;

    let key_bytes =
        Value::try_new_object_async(gc, Reference::from(bytes_to_signed(&creds.key_value))).await?;
    let enc_key = thread
        .object(
            "sun/security/krb5/EncryptionKey",
            "I[B",
            &[Value::Int(creds.key_type), key_bytes],
        )
        .await?;

    let flag_bytes = Value::try_new_object_async(
        gc,
        Reference::from(bytes_to_signed(&creds.ticket_flags.to_be_bytes())),
    )
    .await?;
    let ticket_flags = thread
        .object(
            "sun/security/krb5/internal/TicketFlags",
            "I[B",
            &[Value::Int(32), flag_bytes],
        )
        .await?;

    let auth_time = build_kerberos_time(thread, creds.auth_time_ms).await?;
    let start_time = build_kerberos_time(thread, creds.start_time_ms).await?;
    let end_time = build_kerberos_time(thread, creds.end_time_ms).await?;
    let renew_till = build_kerberos_time(thread, creds.renew_till_ms).await?;

    let host_addresses = if creds.addresses.is_empty() {
        Value::Object(None)
    } else {
        let mut addr_vals = Vec::with_capacity(creds.addresses.len());
        for (addr_type, addr_bytes) in creds.addresses {
            let bytes_val =
                Value::try_new_object_async(gc, Reference::from(bytes_to_signed(&addr_bytes)))
                    .await?;
            let addr = thread
                .object(
                    "sun/security/krb5/internal/HostAddress",
                    "I[B",
                    &[Value::Int(addr_type), bytes_val],
                )
                .await?;
            addr_vals.push(addr);
        }
        let arr_class = thread
            .class("[Lsun/security/krb5/internal/HostAddress;")
            .await?;
        let arr_ref = Reference::try_from((arr_class, addr_vals))?;
        let arr_val = Value::try_new_object_async(gc, arr_ref).await?;
        thread
            .object(
                "sun/security/krb5/internal/HostAddresses",
                "[Lsun/security/krb5/internal/HostAddress;",
                &[arr_val],
            )
            .await?
    };

    thread
        .object(
            "sun/security/krb5/Credentials",
            "Lsun/security/krb5/internal/Ticket;\
             Lsun/security/krb5/PrincipalName;\
             Lsun/security/krb5/PrincipalName;\
             Lsun/security/krb5/PrincipalName;\
             Lsun/security/krb5/PrincipalName;\
             Lsun/security/krb5/EncryptionKey;\
             Lsun/security/krb5/internal/TicketFlags;\
             Lsun/security/krb5/internal/KerberosTime;\
             Lsun/security/krb5/internal/KerberosTime;\
             Lsun/security/krb5/internal/KerberosTime;\
             Lsun/security/krb5/internal/KerberosTime;\
             Lsun/security/krb5/internal/HostAddresses;",
            &[
                ticket,
                client,
                Value::Object(None),
                server,
                Value::Object(None),
                enc_key,
                ticket_flags,
                auth_time,
                start_time,
                end_time,
                renew_till,
                host_addresses,
            ],
        )
        .await
}

#[intrinsic_method(
    "sun/security/krb5/Credentials.acquireDefaultNativeCreds([I)Lsun/security/krb5/Credentials;",
    Any
)]
pub async fn acquire_default_native_creds<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let e_types_val = Value::Object(parameters.pop_reference()?);
    if e_types_val.is_null() {
        return Ok(Some(Value::Object(None)));
    }
    let e_types: Vec<i32> = e_types_val.as_int_vec_ref()?.to_vec();

    #[cfg(target_os = "macos")]
    {
        let Some(creds) = macos_krb5::acquire_default_tgt(&e_types) else {
            return Ok(Some(Value::Object(None)));
        };
        Ok(Some(build_java_credentials(&thread, creds).await?))
    }
    #[cfg(target_os = "windows")]
    {
        let Some(creds) = windows_lsa::acquire_default_tgt(&e_types) else {
            return Ok(Some(Value::Object(None)));
        };
        Ok(Some(build_java_credentials(&thread, creds).await?))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = (thread, e_types);
        Ok(Some(Value::Object(None)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_filetime_to_unix_ms() {
        assert_eq!(filetime_to_unix_ms(0), None);
        assert_eq!(filetime_to_unix_ms(-1), None);
        // 1970-01-01T00:00:00Z in Windows FILETIME (100ns ticks since 1601-01-01)
        assert_eq!(filetime_to_unix_ms(116_444_736_000_000_000), Some(0));
    }

    #[tokio::test]
    async fn native_credentials_preserve_ticket_key_times_and_addresses() -> Result<()> {
        // Initializing the JDK's security classes can start a Java thread on WASI.
        tokio::task::LocalSet::new()
            .run_until(check_native_credentials())
            .await
    }

    async fn check_native_credentials() -> Result<()> {
        let (vm, _) = crate::test::java25_thread().await?;
        let thread = vm
            .thread_handles()
            .get(&1)
            .await
            .expect("initialized primordial thread")
            .thread
            .clone();
        let server = "krbtgt/EXAMPLE.TEST@EXAMPLE.TEST";
        let principal = thread
            .object(
                "sun/security/krb5/PrincipalName",
                "Ljava/lang/String;I",
                &[server.to_object(&thread).await?, Value::Int(2)],
            )
            .await?;
        let cipher = Value::new_object(vm.garbage_collector(), Reference::from(vec![-1i8, 0, 1]));
        let encrypted = thread
            .object(
                "sun/security/krb5/EncryptedData",
                "ILjava/lang/Integer;[B",
                &[Value::Int(18), Value::Object(None), cipher],
            )
            .await?;
        let ticket_class = "sun/security/krb5/internal/Ticket";
        let ticket = thread
            .object(
                ticket_class,
                "Lsun/security/krb5/PrincipalName;Lsun/security/krb5/EncryptedData;",
                &[principal, encrypted],
            )
            .await?;
        let encoded = thread
            .try_invoke(ticket_class, "asn1Encode()[B", &[ticket])
            .await?;
        let ticket_der: Vec<u8> = encoded
            .as_byte_vec_ref()?
            .iter()
            .map(|b| b.cast_unsigned())
            .collect();
        let class = "sun/security/krb5/Credentials";
        for addresses in [vec![], vec![(2, vec![127, 0, 0, 1])]] {
            let has_address = !addresses.is_empty();
            let value = build_java_credentials(
                &thread,
                AcquiredCreds {
                    ticket_der: ticket_der.clone(),
                    client_name: "user@EXAMPLE.TEST".to_owned(),
                    client_name_type: 1,
                    server_name: server.to_owned(),
                    server_name_type: 2,
                    key_type: 18,
                    key_value: vec![0xa4; 32],
                    ticket_flags: 0x4000_0000,
                    auth_time_ms: Some(12_000),
                    start_time_ms: None,
                    end_time_ms: Some(60_000),
                    renew_till_ms: None,
                    addresses,
                },
            )
            .await?;
            let roundtrip = thread
                .try_invoke(class, "getEncoded()[B", std::slice::from_ref(&value))
                .await?;
            assert_eq!(&*roundtrip.as_byte_vec_ref()?, &*encoded.as_byte_vec_ref()?);
            let fields = value.as_object_ref()?;
            assert_eq!(fields.value("cAddr")?.is_null(), !has_address);
            assert!(fields.value("renewTill")?.is_null());
            let key = fields.value("key")?;
            assert_eq!(key.as_object_ref()?.value("keyType")?.as_i32()?, 18);
            let key_bytes = key.as_object_ref()?.value("keyValue")?;
            assert_eq!(&*key_bytes.as_byte_vec_ref()?, &[-92; 32]);
            let end_time = thread
                .try_invoke(
                    "sun/security/krb5/internal/KerberosTime",
                    "getTime()J",
                    &[fields.value("endTime")?],
                )
                .await?;
            assert_eq!(end_time.as_i64()?, 60_000);
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_acquire_default_native_creds_null_etypes() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result =
            acquire_default_native_creds(thread, Parameters::new(vec![Value::Object(None)]))
                .await?
                .expect("result");
        assert!(result.is_null());
        Ok(())
    }

    #[tokio::test]
    async fn test_acquire_default_native_creds_live() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let etypes = Value::new_object(vm.garbage_collector(), Reference::from(vec![18i32, 17i32]));
        let result = acquire_default_native_creds(thread, Parameters::new(vec![etypes])).await?;
        assert!(result.is_some());
        Ok(())
    }
}
