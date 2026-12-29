pub(crate) mod context;
pub(crate) mod credential;
pub(crate) mod mech;
pub(crate) mod message;
pub(crate) mod name;
#[cfg(not(target_family = "wasm"))]
mod native;
#[cfg(target_family = "wasm")]
mod wasm;

pub use context::*;
pub use credential::*;
pub use mech::*;
pub use message::*;
pub use name::*;

#[cfg(not(target_family = "wasm"))]
use native as ops;
#[cfg(target_family = "wasm")]
use wasm as ops;

use crate::sun::security::jgss::wrapper::ffi::{GssErrorInfo, gss_oid_to_der};
use ristretto_classloader::{Reference, Value};
use ristretto_types::{Error, JavaObject, Result, Thread, VM};
use std::sync::Arc;

fn bytes_to_signed(bytes: &[u8]) -> Vec<i8> {
    bytes.iter().map(|&byte| byte.cast_signed()).collect()
}

fn signed_to_bytes(bytes: &[i8]) -> Vec<u8> {
    bytes.iter().map(|&byte| byte.cast_unsigned()).collect()
}

async fn new_byte_array<T: Thread + 'static>(thread: &Arc<T>, bytes: &[u8]) -> Result<Value> {
    let vm = thread.vm()?;
    Ok(Value::try_new_object_async(
        vm.garbage_collector(),
        Reference::from(bytes_to_signed(bytes)),
    )
    .await?)
}

async fn throw_gss_exception<T: Thread + 'static>(thread: &Arc<T>, err: GssErrorInfo) -> Error {
    let msg_val = match &err.minor_message {
        Some(msg) => match msg.as_str().to_object(thread).await {
            Ok(v) => v,
            Err(e) => return e,
        },
        None => Value::Object(None),
    };
    match thread
        .object(
            "org/ietf/jgss/GSSException",
            "IILjava/lang/String;",
            &[Value::Int(err.java_major), Value::Int(err.minor), msg_val],
        )
        .await
    {
        Ok(ex) => Error::Throwable(ex),
        Err(e) => e,
    }
}

async fn new_java_oid<T: Thread + 'static>(thread: &Arc<T>, oid_body: &[u8]) -> Result<Value> {
    let der = gss_oid_to_der(oid_body);
    let der_val = new_byte_array(thread, &der).await?;
    thread.object("org/ietf/jgss/Oid", "[B", &[der_val]).await
}

fn read_p_mech(receiver: &Value) -> i64 {
    if receiver.is_null() {
        return 0;
    }
    receiver
        .as_object_ref()
        .ok()
        .and_then(|obj| obj.value("pMech").ok())
        .and_then(|v| v.as_i64().ok())
        .unwrap_or(0)
}

#[derive(Debug)]
struct InitContextOutcome {
    new_context_handle: Option<i64>,
    flags: u32,
    lifetime: i32,
    established: bool,
    out_token: Option<Vec<u8>>,
    error: Option<GssErrorInfo>,
}

#[derive(Debug)]
struct AcceptContextOutcome {
    new_context_handle: Option<i64>,
    flags: u32,
    lifetime: i32,
    established: bool,
    src_name_handle: Option<i64>,
    target_name_handle: Option<i64>,
    actual_mech_oid: Option<Vec<u8>>,
    delegated_cred_handle: Option<i64>,
    out_token: Option<Vec<u8>>,
    error: Option<GssErrorInfo>,
}

#[derive(Debug)]
struct UnwrapOutcome {
    plain: Vec<u8>,
    conf_state: bool,
    qop: i32,
    supp_bits: u32,
    minor: i32,
    minor_msg: Option<String>,
}

#[derive(Debug)]
struct VerifyMicOutcome {
    qop: i32,
    supp_bits: u32,
    minor: i32,
    minor_msg: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_types::Parameters;

    #[tokio::test]
    async fn test_init_invalid_and_zero_handle_checks() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;

        let r_null = init(
            thread.clone(),
            Parameters::new(vec![Value::Object(None), Value::from(false)]),
        )?
        .expect("bool")
        .as_bool()?;
        assert!(!r_null);

        let missing = "nonexistent_gss_library_ristretto_test"
            .to_object(&thread)
            .await?;
        let r_missing = init(
            thread.clone(),
            Parameters::new(vec![missing, Value::from(false)]),
        )?
        .expect("bool")
        .as_bool()?;
        assert!(!r_missing);

        assert_eq!(
            release_name(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), Value::Long(0)]),
            )
            .await?,
            None
        );
        assert_eq!(
            release_cred(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), Value::Long(0)]),
            )
            .await?,
            Some(Value::Long(0))
        );
        assert_eq!(
            delete_context(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), Value::Long(0)]),
            )
            .await?,
            Some(Value::Long(0))
        );
        assert_eq!(
            compare_name(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), Value::Long(0), Value::Long(0)]),
            )
            .await?,
            Some(Value::from(false))
        );
        assert_eq!(
            get_context_time(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), Value::Long(0)]),
            )
            .await?,
            Some(Value::Int(0))
        );

        let disp_err = display_name(
            thread.clone(),
            Parameters::new(vec![Value::Object(None), Value::Long(0)]),
        )
        .await;
        assert!(matches!(disp_err, Err(Error::Throwable(_))));

        let empty_bytes = new_byte_array(&thread, &[]).await?;
        let mic_err = get_mic(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(0),
                Value::Int(0),
                empty_bytes.clone(),
            ]),
        )
        .await;
        assert!(matches!(mic_err, Err(Error::Throwable(_))));

        let wrap_err = wrap(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(0),
                empty_bytes.clone(),
                Value::Object(None),
            ]),
        )
        .await;
        assert!(matches!(wrap_err, Err(Error::Throwable(_))));

        let unwrap_err = unwrap(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(0),
                empty_bytes,
                Value::Object(None),
            ]),
        )
        .await;
        assert!(matches!(unwrap_err, Err(Error::Throwable(_))));
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_macos_live_gss_api_roundtrip() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;

        // Exercise the full Java `SunNativeProvider` + `GSSLibStub` path on the primordial thread
        // so all intrinsic calls share the VM's library-crate `GssState`.
        let krb5_str = "1.2.840.113554.1.2.2".to_object(&thread).await?;
        let krb5_oid = vm
            .object("org/ietf/jgss/Oid", "Ljava/lang/String;", &[krb5_str])
            .await?;
        let stub = vm
            .invoke(
                "sun/security/jgss/wrapper/GSSLibStub",
                "getInstance(Lorg/ietf/jgss/Oid;)Lsun/security/jgss/wrapper/GSSLibStub;",
                &[krb5_oid],
            )
            .await?
            .expect("stub");
        assert!(!stub.is_null());

        let mechs = vm
            .invoke(
                "sun/security/jgss/wrapper/GSSLibStub",
                "indicateMechs()[Lorg/ietf/jgss/Oid;",
                &[] as &[Value],
            )
            .await?
            .expect("mechs");
        assert!(!mechs.is_null());

        let name_types = vm
            .invoke(
                "sun/security/jgss/wrapper/GSSLibStub",
                "inquireNamesForMech()[Lorg/ietf/jgss/Oid;",
                std::slice::from_ref(&stub),
            )
            .await?
            .expect("name types");
        assert!(!name_types.is_null());

        // Import NT_USER_NAME ("1.2.840.113554.1.2.1.1"), display, compare, canonicalize, export, release
        let nt_user_str = "1.2.840.113554.1.2.1.1".to_object(&thread).await?;
        let nt_user_oid = vm
            .object("org/ietf/jgss/Oid", "Ljava/lang/String;", &[nt_user_str])
            .await?;
        let principal_bytes = new_byte_array(&thread, b"alice@EXAMPLE.COM").await?;
        let p_name = vm
            .invoke(
                "sun/security/jgss/wrapper/GSSLibStub",
                "importName([BLorg/ietf/jgss/Oid;)J",
                &[stub.clone(), principal_bytes, nt_user_oid],
            )
            .await?
            .expect("pName")
            .as_i64()?;
        assert_ne!(p_name, 0);

        let displayed = vm
            .invoke(
                "sun/security/jgss/wrapper/GSSLibStub",
                "displayName(J)[Ljava/lang/Object;",
                &[stub.clone(), Value::Long(p_name)],
            )
            .await?
            .expect("displayName");
        assert!(!displayed.is_null());

        let equal = vm
            .invoke(
                "sun/security/jgss/wrapper/GSSLibStub",
                "compareName(JJ)Z",
                &[stub.clone(), Value::Long(p_name), Value::Long(p_name)],
            )
            .await?
            .expect("compareName")
            .as_bool()?;
        assert!(equal);

        let mn = vm
            .invoke(
                "sun/security/jgss/wrapper/GSSLibStub",
                "canonicalizeName(J)J",
                &[stub.clone(), Value::Long(p_name)],
            )
            .await?
            .expect("canonicalizeName")
            .as_i64()?;
        assert_ne!(mn, 0);

        let exported = vm
            .invoke(
                "sun/security/jgss/wrapper/GSSLibStub",
                "exportName(J)[B",
                &[stub.clone(), Value::Long(mn)],
            )
            .await?
            .expect("exportName");
        let exp_bytes = signed_to_bytes(&exported.as_byte_vec_ref()?);
        assert!(
            exp_bytes.len() >= 4
                && exp_bytes.first() == Some(&0x04)
                && exp_bytes.get(1) == Some(&0x01),
            "expected RFC 2743 exported name token header 0x04 0x01, got {exp_bytes:?}"
        );

        let _ = vm
            .invoke(
                "sun/security/jgss/wrapper/GSSLibStub",
                "releaseName(J)V",
                &[stub.clone(), Value::Long(mn)],
            )
            .await?;
        let _ = vm
            .invoke(
                "sun/security/jgss/wrapper/GSSLibStub",
                "releaseName(J)V",
                &[stub, Value::Long(p_name)],
            )
            .await?;
        Ok(())
    }

    #[cfg(unix)]
    #[expect(
        unsafe_code,
        clippy::undocumented_unsafe_blocks,
        reason = "Mock RFC 2744 extern \"C\" callbacks test native GSS-API FFI bindings deterministically"
    )]
    mod mock_gss {
        use super::*;
        use crate::sun::security::jgss::wrapper::ffi::native::GssLibrary;
        use crate::sun::security::jgss::wrapper::ffi::{
            GSS_C_DELEG_FLAG, GSS_S_COMPLETE, GSS_S_CONTEXT_EXPIRED, GSS_S_CONTINUE_NEEDED,
            GSS_S_DUPLICATE_TOKEN, GSS_S_GAP_TOKEN, GSS_S_NAME_NOT_MN, GSS_S_OLD_TOKEN,
            GSS_S_UNSEQ_TOKEN, GssBufferDesc, GssChannelBindings, GssCredIdT, GssCredUsageT,
            GssCtxIdT, GssNameT, GssOidDesc, GssOidSetDesc, GssQopT, OmUint32, RawGssPtr, state,
        };
        use ristretto_classloader::Object;
        use std::ffi::{c_int, c_void};
        use std::ptr;
        use std::sync::atomic::{AtomicU32, Ordering};

        // Kerberos 5 OID body: 1.2.840.113554.1.2.2
        static KRB5_OID_BYTES: [u8; 9] = [0x2a, 0x86, 0x48, 0x86, 0xf7, 0x12, 0x01, 0x02, 0x02];
        // SPNEGO OID body: 1.3.6.1.5.5.2
        static SPNEGO_OID_BYTES: [u8; 6] = [0x2b, 0x06, 0x01, 0x05, 0x05, 0x02];
        // NT_USER_NAME OID body: 1.2.840.113554.1.2.1.1
        static NT_USER_OID_BYTES: [u8; 10] =
            [0x2a, 0x86, 0x48, 0x86, 0xf7, 0x12, 0x01, 0x02, 0x01, 0x01];

        static MOCK_DISPLAY_STR: &[u8] = b"alice@EXAMPLE.COM";
        static MOCK_EXPORT_NAME: &[u8] = b"\x04\x01\x00\x09mock-name";
        static MOCK_TOKEN: &[u8] = b"mock-gss-token";
        static MOCK_PLAIN: &[u8] = b"mock-plaintext";
        static MOCK_STATUS_PART1: &[u8] = b"mock status part 1";
        static MOCK_STATUS_PART2: &[u8] = b"mock status part 2";

        struct SyncOid(GssOidDesc);
        unsafe impl Sync for SyncOid {}

        struct SyncOidSet(GssOidSetDesc);
        unsafe impl Sync for SyncOidSet {}

        static KRB5_OID_DESC: SyncOid = SyncOid(GssOidDesc {
            length: 9,
            elements: KRB5_OID_BYTES.as_ptr().cast_mut().cast(),
        });
        static SPNEGO_OID_DESC: SyncOid = SyncOid(GssOidDesc {
            length: 6,
            elements: SPNEGO_OID_BYTES.as_ptr().cast_mut().cast(),
        });
        static NT_USER_OID_DESC: SyncOid = SyncOid(GssOidDesc {
            length: 10,
            elements: NT_USER_OID_BYTES.as_ptr().cast_mut().cast(),
        });
        static NAME_TYPE_SET: SyncOidSet = SyncOidSet(GssOidSetDesc {
            count: 1,
            elements: (&raw const NT_USER_OID_DESC.0).cast_mut(),
        });

        // Mode control flags (serialized by single async test)
        static MOCK_MODE: AtomicU32 = AtomicU32::new(0);
        const MODE_NORMAL: u32 = 0;
        const MODE_CONTINUE: u32 = 1;
        const MODE_ERROR: u32 = 2;
        const MODE_SUPP_BITS: u32 = 3;
        const MODE_NULL_OUT: u32 = 4;
        const MODE_NAME_NOT_MN: u32 = 5;
        const MODE_KEEP_HANDLE: u32 = 6;
        const MODE_MECH_MISMATCH: u32 = 7;
        const MODE_EXPIRED: u32 = 8;
        const MODE_ADD_OID_ERR: u32 = 9;
        const MODE_CTX_CLEARED: u32 = 10;
        const MODE_ACCEPT_NO_NAMES: u32 = 11;

        fn sentinel(addr: usize) -> *mut c_void {
            ptr::without_provenance_mut(addr)
        }

        fn write_static_buf(buf: *mut GssBufferDesc, bytes: &'static [u8]) {
            if !buf.is_null() {
                unsafe {
                    (*buf).length = bytes.len();
                    (*buf).value = bytes.as_ptr().cast_mut().cast();
                }
            }
        }

        unsafe extern "C" fn mock_release_name(
            minor: *mut OmUint32,
            name: *mut GssNameT,
        ) -> OmUint32 {
            unsafe {
                *minor = 0;
                if !name.is_null() {
                    *name = ptr::null_mut();
                }
            }
            GSS_S_COMPLETE
        }

        unsafe extern "C" fn mock_import_name(
            minor: *mut OmUint32,
            input: *const GssBufferDesc,
            _oid: *const GssOidDesc,
            out_name: *mut GssNameT,
        ) -> OmUint32 {
            unsafe {
                *minor = 0;
                match MOCK_MODE.load(Ordering::Relaxed) {
                    MODE_NULL_OUT => {
                        *out_name = ptr::null_mut();
                        GSS_S_COMPLETE
                    }
                    MODE_ERROR => {
                        *minor = 7;
                        13 << 16
                    }
                    _ => {
                        let tag = if !input.is_null() && (*input).length > 0 {
                            0x1001 + (*input).length
                        } else {
                            0x1001
                        };
                        *out_name = sentinel(tag);
                        GSS_S_COMPLETE
                    }
                }
            }
        }

        unsafe extern "C" fn mock_compare_name(
            minor: *mut OmUint32,
            n1: GssNameT,
            n2: GssNameT,
            equal: *mut c_int,
        ) -> OmUint32 {
            unsafe {
                *minor = 0;
                *equal = c_int::from(n1 == n2);
            }
            GSS_S_COMPLETE
        }

        unsafe extern "C" fn mock_canonicalize_name(
            minor: *mut OmUint32,
            _name: GssNameT,
            _mech: *const GssOidDesc,
            out_mn: *mut GssNameT,
        ) -> OmUint32 {
            unsafe {
                *minor = 0;
                if MOCK_MODE.load(Ordering::Relaxed) == MODE_NULL_OUT {
                    *out_mn = ptr::null_mut();
                } else {
                    *out_mn = sentinel(0x1100);
                }
            }
            GSS_S_COMPLETE
        }

        unsafe extern "C" fn mock_export_name(
            minor: *mut OmUint32,
            name: GssNameT,
            buf: *mut GssBufferDesc,
        ) -> OmUint32 {
            unsafe {
                *minor = 0;
                if MOCK_MODE.load(Ordering::Relaxed) == MODE_NAME_NOT_MN && name != sentinel(0x1100)
                {
                    return GSS_S_NAME_NOT_MN;
                }
                write_static_buf(buf, MOCK_EXPORT_NAME);
            }
            GSS_S_COMPLETE
        }

        unsafe extern "C" fn mock_display_name(
            minor: *mut OmUint32,
            _name: GssNameT,
            buf: *mut GssBufferDesc,
            name_type: *mut *mut GssOidDesc,
        ) -> OmUint32 {
            unsafe {
                *minor = 0;
                write_static_buf(buf, MOCK_DISPLAY_STR);
                if !name_type.is_null() {
                    *name_type = if MOCK_MODE.load(Ordering::Relaxed) == MODE_NULL_OUT {
                        ptr::null_mut()
                    } else {
                        (&raw const NT_USER_OID_DESC.0).cast_mut()
                    };
                }
            }
            GSS_S_COMPLETE
        }

        unsafe extern "C" fn mock_acquire_cred(
            minor: *mut OmUint32,
            _name: GssNameT,
            _time: OmUint32,
            _mechs: *const GssOidSetDesc,
            _usage: GssCredUsageT,
            out_cred: *mut GssCredIdT,
            _actual_mechs: *mut *mut GssOidSetDesc,
            _time_rec: *mut OmUint32,
        ) -> OmUint32 {
            unsafe {
                *minor = 0;
                if MOCK_MODE.load(Ordering::Relaxed) == MODE_NULL_OUT {
                    *out_cred = ptr::null_mut();
                } else {
                    *out_cred = sentinel(0x2001);
                }
            }
            GSS_S_COMPLETE
        }

        unsafe extern "C" fn mock_release_cred(
            minor: *mut OmUint32,
            cred: *mut GssCredIdT,
        ) -> OmUint32 {
            unsafe {
                *minor = 0;
                if MOCK_MODE.load(Ordering::Relaxed) != MODE_KEEP_HANDLE && !cred.is_null() {
                    *cred = ptr::null_mut();
                }
            }
            GSS_S_COMPLETE
        }

        unsafe extern "C" fn mock_inquire_cred(
            minor: *mut OmUint32,
            _cred: GssCredIdT,
            name: *mut GssNameT,
            lifetime: *mut OmUint32,
            usage: *mut GssCredUsageT,
            _mechs: *mut *mut GssOidSetDesc,
        ) -> OmUint32 {
            unsafe {
                *minor = 0;
                if !name.is_null() {
                    *name = if MOCK_MODE.load(Ordering::Relaxed) == MODE_NULL_OUT {
                        ptr::null_mut()
                    } else {
                        sentinel(0x1200)
                    };
                }
                if !lifetime.is_null() {
                    *lifetime = 3600;
                }
                if !usage.is_null() {
                    *usage = 1;
                }
            }
            GSS_S_COMPLETE
        }

        unsafe extern "C" fn mock_import_sec_context(
            minor: *mut OmUint32,
            _token: *const GssBufferDesc,
            out_ctx: *mut GssCtxIdT,
        ) -> OmUint32 {
            unsafe {
                *minor = 0;
                if MOCK_MODE.load(Ordering::Relaxed) == MODE_NULL_OUT {
                    *out_ctx = ptr::null_mut();
                } else {
                    *out_ctx = sentinel(0x3002);
                }
            }
            GSS_S_COMPLETE
        }

        unsafe extern "C" fn mock_init_sec_context(
            minor: *mut OmUint32,
            _cred: GssCredIdT,
            ctx: *mut GssCtxIdT,
            _target: GssNameT,
            _mech: *const GssOidDesc,
            req_flags: OmUint32,
            _time_req: OmUint32,
            _cb: *const GssChannelBindings,
            _in_tok: *const GssBufferDesc,
            _actual_mech: *mut *mut GssOidDesc,
            out_tok: *mut GssBufferDesc,
            out_flags: *mut OmUint32,
            time_rec: *mut OmUint32,
        ) -> OmUint32 {
            unsafe {
                *minor = 0;
                *out_flags = req_flags | 0x10;
                *time_rec = 1800;
                match MOCK_MODE.load(Ordering::Relaxed) {
                    MODE_CONTINUE => {
                        *ctx = sentinel(0x3001);
                        write_static_buf(out_tok, MOCK_TOKEN);
                        GSS_S_CONTINUE_NEEDED
                    }
                    MODE_ERROR => {
                        *minor = 42;
                        13 << 16
                    }
                    MODE_CTX_CLEARED => {
                        *ctx = ptr::null_mut();
                        13 << 16
                    }
                    _ => {
                        if (*ctx).is_null() {
                            *ctx = sentinel(0x3001);
                        } else {
                            *ctx = sentinel(0x3009);
                        }
                        if MOCK_MODE.load(Ordering::Relaxed) != MODE_NULL_OUT {
                            write_static_buf(out_tok, MOCK_TOKEN);
                        }
                        GSS_S_COMPLETE
                    }
                }
            }
        }

        unsafe extern "C" fn mock_accept_sec_context(
            minor: *mut OmUint32,
            ctx: *mut GssCtxIdT,
            _cred: GssCredIdT,
            _in_tok: *const GssBufferDesc,
            _cb: *const GssChannelBindings,
            src_name: *mut GssNameT,
            actual_mech: *mut *mut GssOidDesc,
            out_tok: *mut GssBufferDesc,
            ret_flags: *mut OmUint32,
            time_rec: *mut OmUint32,
            deleg_cred: *mut GssCredIdT,
        ) -> OmUint32 {
            unsafe {
                *minor = 0;
                *time_rec = 2400;
                match MOCK_MODE.load(Ordering::Relaxed) {
                    MODE_CONTINUE => {
                        *ctx = sentinel(0x3100);
                        *src_name = ptr::null_mut();
                        *ret_flags = GSS_C_DELEG_FLAG;
                        *deleg_cred = ptr::null_mut();
                        write_static_buf(out_tok, MOCK_TOKEN);
                        GSS_S_CONTINUE_NEEDED
                    }
                    MODE_ACCEPT_NO_NAMES => {
                        if (*ctx).is_null() {
                            *ctx = sentinel(0x3100);
                        } else {
                            *ctx = sentinel(0x3105);
                        }
                        *src_name = ptr::null_mut();
                        *actual_mech = (&raw const KRB5_OID_DESC.0).cast_mut();
                        *ret_flags = 0x20;
                        *deleg_cred = ptr::null_mut();
                        write_static_buf(out_tok, MOCK_TOKEN);
                        GSS_S_COMPLETE
                    }
                    MODE_ERROR => {
                        *src_name = sentinel(0x1301);
                        *deleg_cred = sentinel(0x2301);
                        *minor = 99;
                        13 << 16
                    }
                    MODE_CTX_CLEARED => {
                        *ctx = ptr::null_mut();
                        13 << 16
                    }
                    _ => {
                        if (*ctx).is_null() {
                            *ctx = sentinel(0x3100);
                        } else {
                            *ctx = sentinel(0x3105);
                        }
                        *src_name = sentinel(0x1302);
                        *actual_mech = (&raw const KRB5_OID_DESC.0).cast_mut();
                        *ret_flags = GSS_C_DELEG_FLAG | 0x20;
                        *deleg_cred = sentinel(0x2302);
                        if MOCK_MODE.load(Ordering::Relaxed) != MODE_NULL_OUT {
                            write_static_buf(out_tok, MOCK_TOKEN);
                        }
                        GSS_S_COMPLETE
                    }
                }
            }
        }

        unsafe extern "C" fn mock_inquire_context(
            minor: *mut OmUint32,
            _ctx: GssCtxIdT,
            src: *mut GssNameT,
            targ: *mut GssNameT,
            life: *mut OmUint32,
            mech: *mut *mut GssOidDesc,
            flags: *mut OmUint32,
            init: *mut c_int,
            open: *mut c_int,
        ) -> OmUint32 {
            unsafe {
                *minor = 0;
                let mode = MOCK_MODE.load(Ordering::Relaxed);
                if mode == MODE_ERROR {
                    *minor = 5;
                    return 8 << 16;
                }
                if !src.is_null() {
                    *src = if mode == MODE_NULL_OUT {
                        ptr::null_mut()
                    } else {
                        sentinel(0x1400)
                    };
                }
                if !targ.is_null() {
                    *targ = if mode == MODE_NULL_OUT
                        || mode == MODE_CONTINUE
                        || mode == MODE_ACCEPT_NO_NAMES
                    {
                        ptr::null_mut()
                    } else {
                        sentinel(0x1401)
                    };
                }
                if !life.is_null() {
                    *life = 900;
                }
                if !mech.is_null() {
                    *mech = match mode {
                        MODE_MECH_MISMATCH => (&raw const SPNEGO_OID_DESC.0).cast_mut(),
                        MODE_NULL_OUT => ptr::null_mut(),
                        _ => (&raw const KRB5_OID_DESC.0).cast_mut(),
                    };
                }
                if !flags.is_null() {
                    *flags = 0x33;
                }
                if !init.is_null() {
                    *init = 1;
                }
                if !open.is_null() {
                    *open = 1;
                }
            }
            GSS_S_COMPLETE
        }

        unsafe extern "C" fn mock_delete_sec_context(
            minor: *mut OmUint32,
            ctx: *mut GssCtxIdT,
            _out_tok: *mut GssBufferDesc,
        ) -> OmUint32 {
            unsafe {
                *minor = 0;
                if MOCK_MODE.load(Ordering::Relaxed) != MODE_KEEP_HANDLE && !ctx.is_null() {
                    *ctx = ptr::null_mut();
                }
            }
            GSS_S_COMPLETE
        }

        unsafe extern "C" fn mock_context_time(
            minor: *mut OmUint32,
            _ctx: GssCtxIdT,
            time_rec: *mut OmUint32,
        ) -> OmUint32 {
            unsafe {
                *minor = 0;
                if MOCK_MODE.load(Ordering::Relaxed) == MODE_EXPIRED {
                    *time_rec = 0;
                    return GSS_S_CONTEXT_EXPIRED;
                }
                *time_rec = 600;
            }
            GSS_S_COMPLETE
        }

        unsafe extern "C" fn mock_wrap_size_limit(
            minor: *mut OmUint32,
            _ctx: GssCtxIdT,
            _conf: c_int,
            _qop: GssQopT,
            req_out: OmUint32,
            max_in: *mut OmUint32,
        ) -> OmUint32 {
            unsafe {
                *minor = 0;
                *max_in = req_out.saturating_sub(32);
            }
            GSS_S_COMPLETE
        }

        unsafe extern "C" fn mock_export_sec_context(
            minor: *mut OmUint32,
            ctx: *mut GssCtxIdT,
            out_tok: *mut GssBufferDesc,
        ) -> OmUint32 {
            unsafe {
                *minor = 0;
                if MOCK_MODE.load(Ordering::Relaxed) == MODE_KEEP_HANDLE {
                    *minor = 11;
                    return 13 << 16;
                }
                if !ctx.is_null() {
                    *ctx = ptr::null_mut();
                }
                write_static_buf(out_tok, MOCK_TOKEN);
            }
            GSS_S_COMPLETE
        }

        unsafe extern "C" fn mock_get_mic(
            minor: *mut OmUint32,
            _ctx: GssCtxIdT,
            _qop: GssQopT,
            _msg: *const GssBufferDesc,
            tok: *mut GssBufferDesc,
        ) -> OmUint32 {
            unsafe {
                *minor = 0;
                write_static_buf(tok, MOCK_TOKEN);
            }
            GSS_S_COMPLETE
        }

        unsafe extern "C" fn mock_verify_mic(
            minor: *mut OmUint32,
            _ctx: GssCtxIdT,
            _msg: *const GssBufferDesc,
            _tok: *const GssBufferDesc,
            qop: *mut GssQopT,
        ) -> OmUint32 {
            unsafe {
                *qop = 2;
                if MOCK_MODE.load(Ordering::Relaxed) == MODE_SUPP_BITS {
                    *minor = 55;
                    return GSS_S_DUPLICATE_TOKEN
                        | GSS_S_OLD_TOKEN
                        | GSS_S_UNSEQ_TOKEN
                        | GSS_S_GAP_TOKEN;
                }
                *minor = 0;
            }
            GSS_S_COMPLETE
        }

        unsafe extern "C" fn mock_wrap(
            minor: *mut OmUint32,
            _ctx: GssCtxIdT,
            conf_req: c_int,
            _qop: GssQopT,
            _msg: *const GssBufferDesc,
            conf_state: *mut c_int,
            out_buf: *mut GssBufferDesc,
        ) -> OmUint32 {
            unsafe {
                *minor = 0;
                *conf_state = conf_req;
                write_static_buf(out_buf, MOCK_TOKEN);
            }
            GSS_S_COMPLETE
        }

        unsafe extern "C" fn mock_unwrap(
            minor: *mut OmUint32,
            _ctx: GssCtxIdT,
            _in_buf: *const GssBufferDesc,
            out_buf: *mut GssBufferDesc,
            conf_state: *mut c_int,
            qop: *mut GssQopT,
        ) -> OmUint32 {
            unsafe {
                *conf_state = 1;
                *qop = 3;
                write_static_buf(out_buf, MOCK_PLAIN);
                if MOCK_MODE.load(Ordering::Relaxed) == MODE_SUPP_BITS {
                    *minor = 77;
                    return GSS_S_DUPLICATE_TOKEN | GSS_S_GAP_TOKEN;
                }
                *minor = 0;
            }
            GSS_S_COMPLETE
        }

        unsafe extern "C" fn mock_indicate_mechs(
            minor: *mut OmUint32,
            mechs: *mut *mut GssOidSetDesc,
        ) -> OmUint32 {
            unsafe {
                *minor = 0;
                *mechs = (&raw const NAME_TYPE_SET.0).cast_mut();
            }
            GSS_S_COMPLETE
        }

        unsafe extern "C" fn mock_inquire_names_for_mech(
            minor: *mut OmUint32,
            _mech: *const GssOidDesc,
            names: *mut *mut GssOidSetDesc,
        ) -> OmUint32 {
            unsafe {
                *minor = 0;
                *names = (&raw const NAME_TYPE_SET.0).cast_mut();
            }
            GSS_S_COMPLETE
        }

        unsafe extern "C" fn mock_add_oid_set_member(
            minor: *mut OmUint32,
            _oid: *const GssOidDesc,
            _set: *mut *mut GssOidSetDesc,
        ) -> OmUint32 {
            unsafe {
                *minor = 0;
                if MOCK_MODE.load(Ordering::Relaxed) == MODE_ADD_OID_ERR {
                    *minor = 12;
                    return 13 << 16;
                }
            }
            GSS_S_COMPLETE
        }

        unsafe extern "C" fn mock_display_status(
            minor: *mut OmUint32,
            _status: OmUint32,
            _status_type: c_int,
            _mech: *const GssOidDesc,
            msg_ctx: *mut OmUint32,
            buf: *mut GssBufferDesc,
        ) -> OmUint32 {
            unsafe {
                *minor = 0;
                if *msg_ctx == 0 {
                    *msg_ctx = 1;
                    write_static_buf(buf, MOCK_STATUS_PART1);
                } else {
                    *msg_ctx = 0;
                    write_static_buf(buf, MOCK_STATUS_PART2);
                }
            }
            GSS_S_COMPLETE
        }

        unsafe extern "C" fn mock_create_empty_oid_set(
            minor: *mut OmUint32,
            set: *mut *mut GssOidSetDesc,
        ) -> OmUint32 {
            unsafe {
                *minor = 0;
                *set = (&raw const NAME_TYPE_SET.0).cast_mut();
            }
            GSS_S_COMPLETE
        }

        unsafe extern "C" fn mock_release_oid_set(
            minor: *mut OmUint32,
            set: *mut *mut GssOidSetDesc,
        ) -> OmUint32 {
            unsafe {
                *minor = 0;
                if !set.is_null() {
                    *set = ptr::null_mut();
                }
            }
            GSS_S_COMPLETE
        }

        unsafe extern "C" fn mock_release_buffer(
            minor: *mut OmUint32,
            buf: *mut GssBufferDesc,
        ) -> OmUint32 {
            unsafe {
                *minor = 0;
                if !buf.is_null() {
                    (*buf).length = 0;
                    (*buf).value = ptr::null_mut();
                }
            }
            GSS_S_COMPLETE
        }

        fn build_mock_library() -> GssLibrary {
            GssLibrary::from_test_fns(
                mock_release_name,
                mock_import_name,
                mock_compare_name,
                mock_canonicalize_name,
                mock_export_name,
                mock_display_name,
                mock_acquire_cred,
                mock_release_cred,
                mock_inquire_cred,
                mock_import_sec_context,
                mock_init_sec_context,
                mock_accept_sec_context,
                mock_inquire_context,
                mock_delete_sec_context,
                mock_context_time,
                mock_wrap_size_limit,
                mock_export_sec_context,
                mock_get_mic,
                mock_verify_mic,
                mock_wrap,
                mock_unwrap,
                mock_indicate_mechs,
                mock_inquire_names_for_mech,
                mock_add_oid_set_member,
                mock_display_status,
                mock_create_empty_oid_set,
                mock_release_oid_set,
                mock_release_buffer,
            )
        }

        async fn make_stub_receiver<T: Thread + 'static>(
            thread: &Arc<T>,
            p_mech: i64,
        ) -> Result<Value> {
            let cls = thread.class("sun/security/jgss/wrapper/GSSLibStub").await?;
            let mut obj = Object::new(cls)?;
            obj.set_value("pMech", Value::Long(p_mech))?;
            let vm = thread.vm()?;
            Ok(Value::try_new_object_async(vm.garbage_collector(), Reference::Object(obj)).await?)
        }

        async fn make_native_ctx<T: Thread + 'static>(
            thread: &Arc<T>,
            p_context: i64,
            flags: i32,
            lifetime: i32,
        ) -> Result<Value> {
            let cls = thread
                .class("sun/security/jgss/wrapper/NativeGSSContext")
                .await?;
            let mut obj = Object::new(cls)?;
            obj.set_value("pContext", Value::Long(p_context))?;
            obj.set_value("flags", Value::Int(flags))?;
            obj.set_value("lifetime", Value::Int(lifetime))?;
            let vm = thread.vm()?;
            Ok(Value::try_new_object_async(vm.garbage_collector(), Reference::Object(obj)).await?)
        }

        #[tokio::test]
        #[expect(clippy::too_many_lines)]
        async fn test_mock_gss_full_lifecycle() -> Result<()> {
            let (_vm, thread) = crate::test::thread().await?;
            MOCK_MODE.store(MODE_NORMAL, Ordering::Relaxed);

            // Empty string init returns false
            let empty_str = "".to_object(&thread).await?;
            assert!(
                !init(
                    thread.clone(),
                    Parameters::new(vec![empty_str, Value::from(false)]),
                )?
                .expect("bool")
                .as_bool()?
            );

            // indicate_mechs before library loaded returns null
            assert_eq!(
                indicate_mechs(thread.clone(), Parameters::default()).await?,
                Some(Value::Object(None))
            );
            // get_mech_ptr null & invalid DER fail
            assert!(
                get_mech_ptr(thread.clone(), Parameters::new(vec![Value::Object(None)]))
                    .await
                    .is_err()
            );
            let bad_der = new_byte_array(&thread, &[0x05, 0x01, 0x00]).await?;
            assert!(
                get_mech_ptr(thread.clone(), Parameters::new(vec![bad_der]))
                    .await
                    .is_err()
            );

            // Install mock GssLibrary into VM's GssState
            let gss = state(thread.as_ref())?;
            {
                let mut inner = gss.inner.lock();
                inner.library = Some(build_mock_library());
                inner.mech_oids = vec![KRB5_OID_BYTES.to_vec()];
                inner.mech_set = (&raw const NAME_TYPE_SET.0).cast_mut();
                assert!(format!("{:?}", inner.library).contains("GssLibrary"));
            }

            // 1. Mechanism operations
            let mechs = indicate_mechs(thread.clone(), Parameters::default())
                .await?
                .expect("mechs");
            assert!(!mechs.is_null());

            let krb5_der = new_byte_array(&thread, &gss_oid_to_der(&KRB5_OID_BYTES)).await?;
            let p_mech = get_mech_ptr(thread.clone(), Parameters::new(vec![krb5_der.clone()]))
                .await?
                .expect("p_mech")
                .as_i64()?;
            assert!(p_mech > 0);
            // Second lookup hits cached handle branch
            let p_mech2 = get_mech_ptr(thread.clone(), Parameters::new(vec![krb5_der]))
                .await?
                .expect("p_mech2")
                .as_i64()?;
            assert_eq!(p_mech, p_mech2);
            // Unknown OID fails
            let spnego_der = new_byte_array(&thread, &gss_oid_to_der(&SPNEGO_OID_BYTES)).await?;
            assert!(
                get_mech_ptr(thread.clone(), Parameters::new(vec![spnego_der]))
                    .await
                    .is_err()
            );

            let stub = make_stub_receiver(&thread, p_mech).await?;
            let bad_stub = make_stub_receiver(&thread, 99_999).await?;

            let name_types =
                inquire_names_for_mech(thread.clone(), Parameters::new(vec![stub.clone()]))
                    .await?
                    .expect("name types");
            assert!(!name_types.is_null());
            assert!(
                inquire_names_for_mech(thread.clone(), Parameters::new(vec![bad_stub.clone()]))
                    .await
                    .is_err()
            );

            // 2. Name operations
            assert!(
                import_name(
                    thread.clone(),
                    Parameters::new(vec![stub.clone(), Value::Object(None), Value::Object(None)]),
                )
                .await
                .is_err()
            );
            let nt_oid = new_java_oid(&thread, &NT_USER_OID_BYTES).await?;
            let alice_bytes = new_byte_array(&thread, b"alice").await?;
            let bob_bytes = new_byte_array(&thread, b"bob_user").await?;

            let p_alice = import_name(
                thread.clone(),
                Parameters::new(vec![stub.clone(), alice_bytes.clone(), nt_oid]),
            )
            .await?
            .expect("p_alice")
            .as_i64()?;
            let p_bob = import_name(
                thread.clone(),
                Parameters::new(vec![stub.clone(), bob_bytes, Value::Object(None)]),
            )
            .await?
            .expect("p_bob")
            .as_i64()?;
            assert_ne!(p_alice, 0);
            assert_ne!(p_bob, 0);

            assert!(
                compare_name(
                    thread.clone(),
                    Parameters::new(vec![
                        stub.clone(),
                        Value::Long(p_alice),
                        Value::Long(p_alice)
                    ]),
                )
                .await?
                .expect("cmp")
                .as_bool()?
            );
            assert!(
                !compare_name(
                    thread.clone(),
                    Parameters::new(vec![stub.clone(), Value::Long(p_alice), Value::Long(p_bob)]),
                )
                .await?
                .expect("cmp2")
                .as_bool()?
            );
            assert!(
                compare_name(
                    thread.clone(),
                    Parameters::new(vec![stub.clone(), Value::Long(9999), Value::Long(p_bob)]),
                )
                .await
                .is_err()
            );

            let p_mn = canonicalize_name(
                thread.clone(),
                Parameters::new(vec![stub.clone(), Value::Long(p_alice)]),
            )
            .await?
            .expect("mn")
            .as_i64()?;
            assert_ne!(p_mn, 0);
            assert!(
                canonicalize_name(
                    thread.clone(),
                    Parameters::new(vec![bad_stub.clone(), Value::Long(p_alice)]),
                )
                .await
                .is_err()
            );

            // Export directly and via GSS_S_NAME_NOT_MN canonicalize fallback
            let exported = export_name(
                thread.clone(),
                Parameters::new(vec![stub.clone(), Value::Long(p_mn)]),
            )
            .await?
            .expect("exported");
            assert!(!exported.is_null());

            MOCK_MODE.store(MODE_NAME_NOT_MN, Ordering::Relaxed);
            let exported2 = export_name(
                thread.clone(),
                Parameters::new(vec![stub.clone(), Value::Long(p_alice)]),
            )
            .await?
            .expect("exported2");
            assert!(!exported2.is_null());
            MOCK_MODE.store(MODE_NORMAL, Ordering::Relaxed);

            // Display name with type OID and with null type OID
            let disp = display_name(
                thread.clone(),
                Parameters::new(vec![stub.clone(), Value::Long(p_alice)]),
            )
            .await?
            .expect("disp");
            assert!(!disp.is_null());

            MOCK_MODE.store(MODE_NULL_OUT, Ordering::Relaxed);
            let disp_no_oid = display_name(
                thread.clone(),
                Parameters::new(vec![stub.clone(), Value::Long(p_alice)]),
            )
            .await?
            .expect("disp_no_oid");
            assert!(!disp_no_oid.is_null());
            assert_eq!(
                import_name(
                    thread.clone(),
                    Parameters::new(vec![stub.clone(), alice_bytes.clone(), Value::Object(None)]),
                )
                .await?,
                Some(Value::Long(0))
            );
            assert_eq!(
                canonicalize_name(
                    thread.clone(),
                    Parameters::new(vec![stub.clone(), Value::Long(p_alice)]),
                )
                .await?,
                Some(Value::Long(0))
            );
            MOCK_MODE.store(MODE_ERROR, Ordering::Relaxed);
            assert!(
                import_name(
                    thread.clone(),
                    Parameters::new(vec![stub.clone(), alice_bytes, Value::Object(None)]),
                )
                .await
                .is_err()
            );
            MOCK_MODE.store(MODE_NORMAL, Ordering::Relaxed);

            release_name(
                thread.clone(),
                Parameters::new(vec![stub.clone(), Value::Long(p_mn)]),
            )
            .await?;
            release_name(
                thread.clone(),
                Parameters::new(vec![stub.clone(), Value::Long(9999)]),
            )
            .await?;

            // 3. Credential operations
            let p_cred = acquire_cred(
                thread.clone(),
                Parameters::new(vec![
                    stub.clone(),
                    Value::Long(p_alice),
                    Value::Int(3600),
                    Value::Int(1),
                ]),
            )
            .await?
            .expect("cred")
            .as_i64()?;
            assert!(p_cred > 0);
            let p_default_cred = acquire_cred(
                thread.clone(),
                Parameters::new(vec![
                    stub.clone(),
                    Value::Long(0),
                    Value::Int(i32::MAX),
                    Value::Int(0),
                ]),
            )
            .await?
            .expect("default cred")
            .as_i64()?;
            assert!(p_default_cred > 0);
            // Error paths in acquire_cred
            assert!(
                acquire_cred(
                    thread.clone(),
                    Parameters::new(vec![
                        stub.clone(),
                        Value::Long(9999),
                        Value::Int(0),
                        Value::Int(1),
                    ]),
                )
                .await
                .is_err()
            );
            MOCK_MODE.store(MODE_ADD_OID_ERR, Ordering::Relaxed);
            assert!(
                acquire_cred(
                    thread.clone(),
                    Parameters::new(vec![
                        stub.clone(),
                        Value::Long(0),
                        Value::Int(0),
                        Value::Int(1),
                    ]),
                )
                .await
                .is_err()
            );
            MOCK_MODE.store(MODE_NULL_OUT, Ordering::Relaxed);
            assert_eq!(
                acquire_cred(
                    thread.clone(),
                    Parameters::new(vec![
                        stub.clone(),
                        Value::Long(0),
                        Value::Int(0),
                        Value::Int(1),
                    ]),
                )
                .await?,
                Some(Value::Long(0))
            );
            assert_eq!(
                get_cred_name(
                    thread.clone(),
                    Parameters::new(vec![stub.clone(), Value::Long(p_cred)]),
                )
                .await?,
                Some(Value::Long(0))
            );
            MOCK_MODE.store(MODE_NORMAL, Ordering::Relaxed);

            let cred_name = get_cred_name(
                thread.clone(),
                Parameters::new(vec![stub.clone(), Value::Long(p_cred)]),
            )
            .await?
            .expect("cred name")
            .as_i64()?;
            assert!(cred_name > 0);
            let _ = get_cred_name(
                thread.clone(),
                Parameters::new(vec![stub.clone(), Value::Long(0)]),
            )
            .await?;
            assert_eq!(
                get_cred_time(
                    thread.clone(),
                    Parameters::new(vec![stub.clone(), Value::Long(p_cred)]),
                )
                .await?,
                Some(Value::Int(3600))
            );
            assert_eq!(
                get_cred_time(
                    thread.clone(),
                    Parameters::new(vec![stub.clone(), Value::Long(0)]),
                )
                .await?,
                Some(Value::Int(3600))
            );
            assert_eq!(
                get_cred_usage(
                    thread.clone(),
                    Parameters::new(vec![stub.clone(), Value::Long(p_cred)]),
                )
                .await?,
                Some(Value::Int(1))
            );
            assert_eq!(
                get_cred_usage(
                    thread.clone(),
                    Parameters::new(vec![stub.clone(), Value::Long(0)]),
                )
                .await?,
                Some(Value::Int(1))
            );

            // release_cred keeping non-null handle vs clearing handle
            MOCK_MODE.store(MODE_KEEP_HANDLE, Ordering::Relaxed);
            assert_eq!(
                release_cred(
                    thread.clone(),
                    Parameters::new(vec![stub.clone(), Value::Long(p_default_cred)]),
                )
                .await?,
                Some(Value::Long(p_default_cred))
            );
            MOCK_MODE.store(MODE_NORMAL, Ordering::Relaxed);
            assert_eq!(
                release_cred(
                    thread.clone(),
                    Parameters::new(vec![stub.clone(), Value::Long(p_default_cred)]),
                )
                .await?,
                Some(Value::Long(0))
            );
            assert_eq!(
                release_cred(
                    thread.clone(),
                    Parameters::new(vec![stub.clone(), Value::Long(8888)]),
                )
                .await?,
                Some(Value::Long(0))
            );

            // 4. ChannelBinding + initContext (continue -> complete -> error -> cleared)
            let lo_bytes = new_byte_array(&thread, &[127, 0, 0, 1]).await?;
            let inet_addr = thread
                .try_invoke(
                    "java/net/InetAddress",
                    "getByAddress([B)Ljava/net/InetAddress;",
                    &[lo_bytes],
                )
                .await?;
            let app_data = new_byte_array(&thread, b"app-binding").await?;
            let cb_full = thread
                .object(
                    "org/ietf/jgss/ChannelBinding",
                    "Ljava/net/InetAddress;Ljava/net/InetAddress;[B",
                    &[inet_addr.clone(), inet_addr, app_data],
                )
                .await?;
            let cb_empty = thread
                .object(
                    "org/ietf/jgss/ChannelBinding",
                    "Ljava/net/InetAddress;Ljava/net/InetAddress;[B",
                    &[
                        Value::Object(None),
                        Value::Object(None),
                        Value::Object(None),
                    ],
                )
                .await?;

            // Null context fails
            assert!(
                init_context(
                    thread.clone(),
                    Parameters::new(vec![
                        stub.clone(),
                        Value::Long(p_cred),
                        Value::Long(p_alice),
                        Value::Object(None),
                        Value::Object(None),
                        Value::Object(None),
                    ]),
                )
                .await
                .is_err()
            );

            let init_ctx = make_native_ctx(&thread, 0, 1, 600).await?;
            MOCK_MODE.store(MODE_CONTINUE, Ordering::Relaxed);
            let tok1 = init_context(
                thread.clone(),
                Parameters::new(vec![
                    stub.clone(),
                    Value::Long(p_cred),
                    Value::Long(p_alice),
                    cb_full.clone(),
                    Value::Object(None),
                    init_ctx.clone(),
                ]),
            )
            .await?
            .expect("tok1");
            assert!(!tok1.is_null());
            let p_init_ctx = init_ctx.as_object_ref()?.value("pContext")?.as_i64()?;
            assert!(p_init_ctx > 0);

            MOCK_MODE.store(MODE_NORMAL, Ordering::Relaxed);
            let tok2 = init_context(
                thread.clone(),
                Parameters::new(vec![
                    stub.clone(),
                    Value::Long(0),
                    Value::Long(p_alice),
                    cb_empty,
                    tok1.clone(),
                    init_ctx.clone(),
                ]),
            )
            .await?
            .expect("tok2");
            assert!(!tok2.is_null());
            assert!(
                init_ctx
                    .as_object_ref()?
                    .value("isEstablished")?
                    .as_bool()?
            );

            // initContext returning no output token (null)
            MOCK_MODE.store(MODE_NULL_OUT, Ordering::Relaxed);
            let tok_none = init_context(
                thread.clone(),
                Parameters::new(vec![
                    stub.clone(),
                    Value::Long(0),
                    Value::Long(p_alice),
                    Value::Object(None),
                    Value::Object(None),
                    init_ctx.clone(),
                ]),
            )
            .await?;
            assert_eq!(tok_none, Some(Value::Object(None)));

            // initContext error & cleared context path
            MOCK_MODE.store(MODE_ERROR, Ordering::Relaxed);
            assert!(
                init_context(
                    thread.clone(),
                    Parameters::new(vec![
                        stub.clone(),
                        Value::Long(0),
                        Value::Long(p_alice),
                        Value::Object(None),
                        Value::Object(None),
                        init_ctx.clone(),
                    ]),
                )
                .await
                .is_err()
            );
            let clear_ctx = make_native_ctx(&thread, p_init_ctx, 0, 0).await?;
            MOCK_MODE.store(MODE_CTX_CLEARED, Ordering::Relaxed);
            assert!(
                init_context(
                    thread.clone(),
                    Parameters::new(vec![
                        stub.clone(),
                        Value::Long(0),
                        Value::Long(p_alice),
                        Value::Object(None),
                        Value::Object(None),
                        clear_ctx,
                    ]),
                )
                .await
                .is_err()
            );
            MOCK_MODE.store(MODE_NORMAL, Ordering::Relaxed);

            // 5. acceptContext (null ctx, continue with p_cred=0, complete with deleg_cred, error, cleared)
            assert!(
                accept_context(
                    thread.clone(),
                    Parameters::new(vec![
                        stub.clone(),
                        Value::Long(0),
                        Value::Object(None),
                        Value::Object(None),
                        Value::Object(None),
                    ]),
                )
                .await
                .is_err()
            );
            let acc_ctx = make_native_ctx(&thread, 0, 0, 0).await?;
            MOCK_MODE.store(MODE_CONTINUE, Ordering::Relaxed);
            let acc_tok1 = accept_context(
                thread.clone(),
                Parameters::new(vec![
                    stub.clone(),
                    Value::Long(0),
                    cb_full,
                    tok1.clone(),
                    acc_ctx.clone(),
                ]),
            )
            .await?
            .expect("acc_tok1");
            assert!(!acc_tok1.is_null());
            let p_acc_ctx = acc_ctx.as_object_ref()?.value("pContext")?.as_i64()?;
            assert!(p_acc_ctx > 0);

            MOCK_MODE.store(MODE_ACCEPT_NO_NAMES, Ordering::Relaxed);
            let acc_tok2 = accept_context(
                thread.clone(),
                Parameters::new(vec![
                    stub.clone(),
                    Value::Long(p_cred),
                    Value::Object(None),
                    tok1.clone(),
                    acc_ctx.clone(),
                ]),
            )
            .await?
            .expect("acc_tok2");
            assert!(!acc_tok2.is_null());
            assert!(acc_ctx.as_object_ref()?.value("isEstablished")?.as_bool()?);

            // Also exercise accept_context when src_name, target_name, and deleg_cred are populated
            MOCK_MODE.store(MODE_NORMAL, Ordering::Relaxed);
            let acc_ctx_full = make_native_ctx(&thread, 0, 0, 0).await?;
            let _ = accept_context(
                thread.clone(),
                Parameters::new(vec![
                    stub.clone(),
                    Value::Long(0),
                    Value::Object(None),
                    tok1.clone(),
                    acc_ctx_full,
                ]),
            )
            .await;

            MOCK_MODE.store(MODE_ERROR, Ordering::Relaxed);
            assert!(
                accept_context(
                    thread.clone(),
                    Parameters::new(vec![
                        stub.clone(),
                        Value::Long(0),
                        Value::Object(None),
                        Value::Object(None),
                        acc_ctx.clone(),
                    ]),
                )
                .await
                .is_err()
            );
            MOCK_MODE.store(MODE_NORMAL, Ordering::Relaxed);

            // 6. Context inspection, time, wrapSizeLimit, export/import, delete
            let inq = inquire_context(
                thread.clone(),
                Parameters::new(vec![stub.clone(), Value::Long(p_acc_ctx)]),
            )
            .await?
            .expect("inq");
            assert!(!inq.is_null());
            assert!(
                inquire_context(
                    thread.clone(),
                    Parameters::new(vec![stub.clone(), Value::Long(0)]),
                )
                .await
                .is_err()
            );

            let mech_oid = get_context_mech(
                thread.clone(),
                Parameters::new(vec![stub.clone(), Value::Long(p_acc_ctx)]),
            )
            .await?
            .expect("ctx mech");
            assert!(!mech_oid.is_null());
            assert!(
                get_context_mech(
                    thread.clone(),
                    Parameters::new(vec![stub.clone(), Value::Long(0)]),
                )
                .await
                .is_err()
            );

            let src_n = get_context_name(
                thread.clone(),
                Parameters::new(vec![
                    stub.clone(),
                    Value::Long(p_acc_ctx),
                    Value::from(true),
                ]),
            )
            .await?
            .expect("src_n")
            .as_i64()?;
            let targ_n = get_context_name(
                thread.clone(),
                Parameters::new(vec![
                    stub.clone(),
                    Value::Long(p_acc_ctx),
                    Value::from(false),
                ]),
            )
            .await?
            .expect("targ_n")
            .as_i64()?;
            assert!(src_n > 0 && targ_n > 0);
            assert!(
                get_context_name(
                    thread.clone(),
                    Parameters::new(vec![stub.clone(), Value::Long(0), Value::from(true)]),
                )
                .await
                .is_err()
            );

            // Null outputs for inquire_context / get_context_mech / get_context_name
            MOCK_MODE.store(MODE_NULL_OUT, Ordering::Relaxed);
            let _ = inquire_context(
                thread.clone(),
                Parameters::new(vec![stub.clone(), Value::Long(p_acc_ctx)]),
            )
            .await?;
            assert_eq!(
                get_context_mech(
                    thread.clone(),
                    Parameters::new(vec![stub.clone(), Value::Long(p_acc_ctx)]),
                )
                .await?,
                Some(Value::Object(None))
            );
            assert_eq!(
                get_context_name(
                    thread.clone(),
                    Parameters::new(vec![
                        stub.clone(),
                        Value::Long(p_acc_ctx),
                        Value::from(true)
                    ]),
                )
                .await?,
                Some(Value::Long(0))
            );
            MOCK_MODE.store(MODE_NORMAL, Ordering::Relaxed);

            assert_eq!(
                get_context_time(
                    thread.clone(),
                    Parameters::new(vec![stub.clone(), Value::Long(p_acc_ctx)]),
                )
                .await?,
                Some(Value::Int(600))
            );
            assert_eq!(
                get_context_time(
                    thread.clone(),
                    Parameters::new(vec![stub.clone(), Value::Long(8888)]),
                )
                .await?,
                Some(Value::Int(0))
            );
            MOCK_MODE.store(MODE_EXPIRED, Ordering::Relaxed);
            assert_eq!(
                get_context_time(
                    thread.clone(),
                    Parameters::new(vec![stub.clone(), Value::Long(p_acc_ctx)]),
                )
                .await?,
                Some(Value::Int(0))
            );
            MOCK_MODE.store(MODE_NORMAL, Ordering::Relaxed);

            assert_eq!(
                wrap_size_limit(
                    thread.clone(),
                    Parameters::new(vec![
                        stub.clone(),
                        Value::Long(p_acc_ctx),
                        Value::Int(1),
                        Value::Int(0),
                        Value::Int(1024),
                    ]),
                )
                .await?,
                Some(Value::Int(992))
            );
            assert!(
                wrap_size_limit(
                    thread.clone(),
                    Parameters::new(vec![
                        stub.clone(),
                        Value::Long(0),
                        Value::Int(1),
                        Value::Int(0),
                        Value::Int(1024),
                    ]),
                )
                .await
                .is_err()
            );

            // 7. Message protection operations (getMic, verifyMic, wrap, unwrap + MessageProp + supp bits)
            let msg_bytes = new_byte_array(&thread, b"secret message").await?;
            let msg_prop = thread
                .object(
                    "org/ietf/jgss/MessageProp",
                    "IZ",
                    &[Value::Int(1), Value::from(true)],
                )
                .await?;

            // Null arg error checks
            assert!(
                get_mic(
                    thread.clone(),
                    Parameters::new(vec![
                        stub.clone(),
                        Value::Long(p_acc_ctx),
                        Value::Int(0),
                        Value::Object(None),
                    ]),
                )
                .await
                .is_err()
            );
            assert!(
                verify_mic(
                    thread.clone(),
                    Parameters::new(vec![
                        stub.clone(),
                        Value::Long(p_acc_ctx),
                        Value::Object(None),
                        msg_bytes.clone(),
                        Value::Object(None),
                    ]),
                )
                .await
                .is_err()
            );
            assert!(
                verify_mic(
                    thread.clone(),
                    Parameters::new(vec![
                        stub.clone(),
                        Value::Long(0),
                        tok1.clone(),
                        msg_bytes.clone(),
                        Value::Object(None),
                    ]),
                )
                .await
                .is_err()
            );
            assert!(
                wrap(
                    thread.clone(),
                    Parameters::new(vec![
                        stub.clone(),
                        Value::Long(p_acc_ctx),
                        Value::Object(None),
                        Value::Object(None),
                    ]),
                )
                .await
                .is_err()
            );
            assert!(
                unwrap(
                    thread.clone(),
                    Parameters::new(vec![
                        stub.clone(),
                        Value::Long(p_acc_ctx),
                        Value::Object(None),
                        Value::Object(None),
                    ]),
                )
                .await
                .is_err()
            );

            let mic = get_mic(
                thread.clone(),
                Parameters::new(vec![
                    stub.clone(),
                    Value::Long(p_acc_ctx),
                    Value::Int(0),
                    msg_bytes.clone(),
                ]),
            )
            .await?
            .expect("mic");
            assert!(!mic.is_null());

            // verifyMic normal + supplementary bits + null prop
            verify_mic(
                thread.clone(),
                Parameters::new(vec![
                    stub.clone(),
                    Value::Long(p_acc_ctx),
                    mic.clone(),
                    msg_bytes.clone(),
                    msg_prop.clone(),
                ]),
            )
            .await?;
            MOCK_MODE.store(MODE_SUPP_BITS, Ordering::Relaxed);
            verify_mic(
                thread.clone(),
                Parameters::new(vec![
                    stub.clone(),
                    Value::Long(p_acc_ctx),
                    mic.clone(),
                    msg_bytes.clone(),
                    msg_prop.clone(),
                ]),
            )
            .await?;
            verify_mic(
                thread.clone(),
                Parameters::new(vec![
                    stub.clone(),
                    Value::Long(p_acc_ctx),
                    mic,
                    msg_bytes.clone(),
                    Value::Object(None),
                ]),
            )
            .await?;
            MOCK_MODE.store(MODE_NORMAL, Ordering::Relaxed);

            // wrap with prop and without prop
            let wrapped = wrap(
                thread.clone(),
                Parameters::new(vec![
                    stub.clone(),
                    Value::Long(p_acc_ctx),
                    msg_bytes.clone(),
                    msg_prop.clone(),
                ]),
            )
            .await?
            .expect("wrapped");
            let _ = wrap(
                thread.clone(),
                Parameters::new(vec![
                    stub.clone(),
                    Value::Long(p_acc_ctx),
                    msg_bytes,
                    Value::Object(None),
                ]),
            )
            .await?;

            // unwrap normal + supplementary bits + null prop
            let unwrapped = unwrap(
                thread.clone(),
                Parameters::new(vec![
                    stub.clone(),
                    Value::Long(p_acc_ctx),
                    wrapped.clone(),
                    msg_prop.clone(),
                ]),
            )
            .await?
            .expect("unwrapped");
            assert_eq!(signed_to_bytes(&unwrapped.as_byte_vec_ref()?), MOCK_PLAIN);

            MOCK_MODE.store(MODE_SUPP_BITS, Ordering::Relaxed);
            let _ = unwrap(
                thread.clone(),
                Parameters::new(vec![
                    stub.clone(),
                    Value::Long(p_acc_ctx),
                    wrapped.clone(),
                    msg_prop,
                ]),
            )
            .await?;
            let _ = unwrap(
                thread.clone(),
                Parameters::new(vec![
                    stub.clone(),
                    Value::Long(p_acc_ctx),
                    wrapped,
                    Value::Object(None),
                ]),
            )
            .await?;
            MOCK_MODE.store(MODE_NORMAL, Ordering::Relaxed);

            // 8. exportContext & importContext (keep-handle error, success, match, mismatch, inquire error, null)
            assert!(
                export_context(
                    thread.clone(),
                    Parameters::new(vec![stub.clone(), Value::Long(0)]),
                )
                .await
                .is_err()
            );
            MOCK_MODE.store(MODE_KEEP_HANDLE, Ordering::Relaxed);
            assert!(
                export_context(
                    thread.clone(),
                    Parameters::new(vec![stub.clone(), Value::Long(p_acc_ctx)]),
                )
                .await
                .is_err()
            );
            MOCK_MODE.store(MODE_NORMAL, Ordering::Relaxed);
            let exp_tok = export_context(
                thread.clone(),
                Parameters::new(vec![stub.clone(), Value::Long(p_acc_ctx)]),
            )
            .await?
            .expect("exp_tok");
            assert!(!exp_tok.is_null());

            assert!(
                import_context(
                    thread.clone(),
                    Parameters::new(vec![stub.clone(), Value::Object(None)]),
                )
                .await
                .is_err()
            );
            // importContext executes native import + inquire + NativeGSSContext construction
            let _ = import_context(
                thread.clone(),
                Parameters::new(vec![stub.clone(), exp_tok.clone()]),
            )
            .await;
            let p_imp_ctx = *gss
                .inner
                .lock()
                .contexts
                .keys()
                .next()
                .expect("imported context handle");

            // Mechanism mismatch returns null
            MOCK_MODE.store(MODE_MECH_MISMATCH, Ordering::Relaxed);
            assert_eq!(
                import_context(
                    thread.clone(),
                    Parameters::new(vec![stub.clone(), exp_tok.clone()]),
                )
                .await?,
                Some(Value::Object(None))
            );
            // inquire_context error cleans up and throws
            MOCK_MODE.store(MODE_ERROR, Ordering::Relaxed);
            assert!(
                import_context(
                    thread.clone(),
                    Parameters::new(vec![stub.clone(), exp_tok.clone()]),
                )
                .await
                .is_err()
            );
            // null imported ctx returns null
            MOCK_MODE.store(MODE_NULL_OUT, Ordering::Relaxed);
            assert_eq!(
                import_context(thread.clone(), Parameters::new(vec![stub.clone(), exp_tok]))
                    .await?,
                Some(Value::Object(None))
            );

            // deleteContext keeping handle vs clearing handle
            MOCK_MODE.store(MODE_KEEP_HANDLE, Ordering::Relaxed);
            assert_eq!(
                delete_context(
                    thread.clone(),
                    Parameters::new(vec![stub.clone(), Value::Long(p_imp_ctx)]),
                )
                .await?,
                Some(Value::Long(p_imp_ctx))
            );
            MOCK_MODE.store(MODE_NORMAL, Ordering::Relaxed);
            assert_eq!(
                delete_context(
                    thread.clone(),
                    Parameters::new(vec![stub.clone(), Value::Long(p_imp_ctx)]),
                )
                .await?,
                Some(Value::Long(0))
            );

            // Exercise GssInner::cleanup_native with populated maps
            {
                let mut inner = gss.inner.lock();
                inner.contexts.insert(9001, RawGssPtr(sentinel(0x3999)));
                inner.creds.insert(9002, RawGssPtr(sentinel(0x2999)));
                inner.names.insert(9003, RawGssPtr(sentinel(0x1999)));
                inner.cleanup_native();
                assert!(inner.library.is_none());
            }
            Ok(())
        }

        #[cfg(target_os = "linux")]
        #[tokio::test]
        async fn test_linux_live_gss_api_roundtrip() -> Result<()> {
            let candidates = [
                "/usr/lib/x86_64-linux-gnu/libgssapi_krb5.so.2",
                "/usr/lib64/libgssapi_krb5.so.2",
                "libgssapi_krb5.so.2",
            ];
            let Some(lib_path) = candidates
                .iter()
                .find(|p| p.starts_with('/') && std::path::Path::new(p).exists())
            else {
                return Ok(());
            };
            let (_vm, thread) = crate::test::thread().await?;
            let path_val = (*lib_path).to_object(&thread).await?;
            let ok = init(
                thread.clone(),
                Parameters::new(vec![path_val, Value::from(false)]),
            )?
            .expect("init")
            .as_bool()?;
            if !ok {
                return Ok(());
            }

            let mechs = indicate_mechs(thread.clone(), Parameters::default())
                .await?
                .expect("mechs");
            assert!(!mechs.is_null());

            let krb5_der = new_byte_array(&thread, &gss_oid_to_der(&KRB5_OID_BYTES)).await?;
            if let Ok(Some(Value::Long(p_mech))) =
                get_mech_ptr(thread.clone(), Parameters::new(vec![krb5_der])).await
            {
                let stub = make_stub_receiver(&thread, p_mech).await?;
                let _ = inquire_names_for_mech(thread.clone(), Parameters::new(vec![stub.clone()]))
                    .await?;
                let nt_oid = new_java_oid(&thread, &NT_USER_OID_BYTES).await?;
                let principal = new_byte_array(&thread, b"alice@EXAMPLE.COM").await?;
                let p_name = import_name(
                    thread.clone(),
                    Parameters::new(vec![stub.clone(), principal, nt_oid]),
                )
                .await?
                .expect("p_name")
                .as_i64()?;
                assert_ne!(p_name, 0);
                let _ = display_name(
                    thread.clone(),
                    Parameters::new(vec![stub.clone(), Value::Long(p_name)]),
                )
                .await?;
                assert!(
                    compare_name(
                        thread.clone(),
                        Parameters::new(vec![
                            stub.clone(),
                            Value::Long(p_name),
                            Value::Long(p_name),
                        ]),
                    )
                    .await?
                    .expect("cmp")
                    .as_bool()?
                );
                let p_mn = canonicalize_name(
                    thread.clone(),
                    Parameters::new(vec![stub.clone(), Value::Long(p_name)]),
                )
                .await?
                .expect("mn")
                .as_i64()?;
                assert_ne!(p_mn, 0);
                let _ = export_name(
                    thread.clone(),
                    Parameters::new(vec![stub.clone(), Value::Long(p_mn)]),
                )
                .await?;
                release_name(
                    thread.clone(),
                    Parameters::new(vec![stub.clone(), Value::Long(p_mn)]),
                )
                .await?;
                release_name(thread, Parameters::new(vec![stub, Value::Long(p_name)])).await?;
            }
            Ok(())
        }
    }
}
