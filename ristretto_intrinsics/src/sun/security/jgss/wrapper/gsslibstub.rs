use crate::sun::security::jgss::wrapper::ffi::{
    ChannelBindingData, GSS_C_AF_INET, GSS_C_AF_NULLADDR, GSS_C_AF_UNSPEC, GSS_S_DUPLICATE_TOKEN,
    GSS_S_GAP_TOKEN, GSS_S_OLD_TOKEN, GSS_S_UNSEQ_TOKEN, GssErrorInfo, JAVA_GSS_BAD_MECH,
    JAVA_GSS_BAD_NAME, JAVA_GSS_CONTEXT_EXPIRED, JAVA_GSS_FAILURE, JAVA_GSS_NO_CONTEXT,
    der_to_gss_oid_bytes, gss_oid_to_der, state,
};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::{Error, JavaObject, Parameters, Result, Thread, VM};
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

async fn new_java_oid_array<T: Thread + 'static>(
    thread: &Arc<T>,
    oids: &[Vec<u8>],
) -> Result<Value> {
    let mut elements = Vec::with_capacity(oids.len());
    for oid in oids {
        elements.push(new_java_oid(thread, oid).await?);
    }
    let arr_class = thread.class("[Lorg/ietf/jgss/Oid;").await?;
    let reference = Reference::try_from((arr_class, elements))?;
    let vm = thread.vm()?;
    Ok(Value::try_new_object_async(vm.garbage_collector(), reference).await?)
}

async fn read_oid_body<T: Thread + 'static>(
    thread: &Arc<T>,
    oid_val: &Value,
) -> Result<Option<Vec<u8>>> {
    if oid_val.is_null() {
        return Ok(None);
    }
    let oid_class = thread.class("org/ietf/jgss/Oid").await?;
    let get_der = oid_class.try_get_method("getDER", "()[B")?;
    let Some(der_val) = thread
        .execute(&oid_class, &get_der, std::slice::from_ref(oid_val))
        .await?
    else {
        return Ok(None);
    };
    if der_val.is_null() {
        return Ok(None);
    }
    let der = signed_to_bytes(&der_val.as_byte_vec_ref()?);
    Ok(der_to_gss_oid_bytes(&der).map(<[u8]>::to_vec))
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

async fn set_native_context<T: Thread + 'static>(
    thread: &Arc<T>,
    ctx_val: &Value,
    new_handle: i64,
) -> Result<()> {
    let ctx_class = thread
        .class("sun/security/jgss/wrapper/NativeGSSContext")
        .await?;
    if let Some(set_ctx) = ctx_class.method("setContext", "(J)V") {
        let _ = thread
            .execute(
                &ctx_class,
                &set_ctx,
                &[ctx_val.clone(), Value::Long(new_handle)],
            )
            .await?;
    } else {
        ctx_val
            .as_object_mut()?
            .set_value("pContext", Value::Long(new_handle))?;
    }
    Ok(())
}

async fn extract_channel_bindings<T: Thread + 'static>(
    thread: &Arc<T>,
    cb_val: &Value,
) -> Result<Option<ChannelBindingData>> {
    if cb_val.is_null() {
        return Ok(None);
    }

    let is_tls_cb = {
        let obj = cb_val.as_object_ref()?;
        let mut cls = Some(obj.class().clone());
        let mut found = false;
        while let Some(current) = cls {
            if current.name() == "sun/security/jgss/krb5/internal/TlsChannelBindingImpl" {
                found = true;
                break;
            }
            cls = current.parent()?;
        }
        found
    };

    let default_addr_type = if is_tls_cb {
        GSS_C_AF_UNSPEC
    } else {
        GSS_C_AF_NULLADDR
    };

    let cb_class = thread.class("org/ietf/jgss/ChannelBinding").await?;
    let inet_class = thread.class("java/net/InetAddress").await?;
    let get_addr = inet_class.try_get_method("getAddress", "()[B")?;

    let get_init = cb_class.try_get_method("getInitiatorAddress", "()Ljava/net/InetAddress;")?;
    let init_addr_val = thread
        .execute(&cb_class, &get_init, std::slice::from_ref(cb_val))
        .await?
        .unwrap_or(Value::Object(None));
    let (initiator_addrtype, initiator_address) = if init_addr_val.is_null() {
        (default_addr_type, Vec::new())
    } else {
        let bytes_val = thread
            .execute(&inet_class, &get_addr, &[init_addr_val])
            .await?
            .unwrap_or(Value::Object(None));
        if bytes_val.is_null() {
            (default_addr_type, Vec::new())
        } else {
            (
                GSS_C_AF_INET,
                signed_to_bytes(&bytes_val.as_byte_vec_ref()?),
            )
        }
    };

    let get_acc = cb_class.try_get_method("getAcceptorAddress", "()Ljava/net/InetAddress;")?;
    let acc_addr_val = thread
        .execute(&cb_class, &get_acc, std::slice::from_ref(cb_val))
        .await?
        .unwrap_or(Value::Object(None));
    let (acceptor_addrtype, acceptor_address) = if acc_addr_val.is_null() {
        (default_addr_type, Vec::new())
    } else {
        let bytes_val = thread
            .execute(&inet_class, &get_addr, &[acc_addr_val])
            .await?
            .unwrap_or(Value::Object(None));
        if bytes_val.is_null() {
            (default_addr_type, Vec::new())
        } else {
            (
                GSS_C_AF_INET,
                signed_to_bytes(&bytes_val.as_byte_vec_ref()?),
            )
        }
    };

    let get_app = cb_class.try_get_method("getApplicationData", "()[B")?;
    let app_val = thread
        .execute(&cb_class, &get_app, std::slice::from_ref(cb_val))
        .await?
        .unwrap_or(Value::Object(None));
    let application_data = if app_val.is_null() {
        Vec::new()
    } else {
        signed_to_bytes(&app_val.as_byte_vec_ref()?)
    };

    Ok(Some(ChannelBindingData {
        initiator_addrtype,
        initiator_address,
        acceptor_addrtype,
        acceptor_address,
        application_data,
    }))
}

async fn apply_supplementary_prop<T: Thread + 'static>(
    thread: &Arc<T>,
    prop: &Value,
    supp_bits: u32,
    minor: i32,
    minor_msg: Option<String>,
) -> Result<()> {
    if prop.is_null() || supp_bits == 0 {
        return Ok(());
    }
    let prop_class = thread.class("org/ietf/jgss/MessageProp").await?;
    let set_supp =
        prop_class.try_get_method("setSupplementaryStates", "(ZZZZILjava/lang/String;)V")?;
    let msg_val = match minor_msg {
        Some(msg) => msg.to_object(thread).await?,
        None => Value::Object(None),
    };
    let _ = thread
        .execute(
            &prop_class,
            &set_supp,
            &[
                prop.clone(),
                Value::from((supp_bits & GSS_S_DUPLICATE_TOKEN) != 0),
                Value::from((supp_bits & GSS_S_OLD_TOKEN) != 0),
                Value::from((supp_bits & GSS_S_UNSEQ_TOKEN) != 0),
                Value::from((supp_bits & GSS_S_GAP_TOKEN) != 0),
                Value::Int(minor),
                msg_val,
            ],
        )
        .await?;
    Ok(())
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

#[cfg(not(target_family = "wasm"))]
#[expect(
    unsafe_code,
    reason = "Native GSS-API invokes RFC 2744 C functions through loaded function pointers"
)]
mod ops {
    use super::{
        AcceptContextOutcome, ChannelBindingData, GssErrorInfo, InitContextOutcome,
        JAVA_GSS_BAD_MECH, JAVA_GSS_BAD_NAME, JAVA_GSS_CONTEXT_EXPIRED, JAVA_GSS_FAILURE,
        JAVA_GSS_NO_CONTEXT, UnwrapOutcome, VerifyMicOutcome,
    };
    use crate::sun::security::jgss::wrapper::ffi::native::GssLibrary;
    use crate::sun::security::jgss::wrapper::ffi::{
        GSS_C_CALLING_ERROR_MASK, GSS_C_DELEG_FLAG, GSS_C_ROUTINE_ERROR_MASK,
        GSS_C_SUPPLEMENTARY_MASK, GSS_S_COMPLETE, GSS_S_CONTEXT_EXPIRED, GSS_S_CONTINUE_NEEDED,
        GSS_S_NAME_NOT_MN, GssBufferDesc, GssCredIdT, GssCtxIdT, GssNameT, GssOidDesc,
        GssOidSetDesc, GssState, OmUint32, RawGssPtr, get_gss_time, get_java_time, is_gss_error,
    };
    use std::ffi::c_int;
    use std::ptr;

    fn oid_desc_from_slice(bytes: &[u8]) -> GssOidDesc {
        GssOidDesc {
            length: u32::try_from(bytes.len()).unwrap_or(0),
            elements: bytes.as_ptr().cast_mut().cast(),
        }
    }

    pub(super) fn init_library(gss: &GssState, lib_name: &str, debug: bool) -> bool {
        let Some(lib) = GssLibrary::load(lib_name) else {
            return false;
        };
        let mut minor: OmUint32 = 0;
        let mut mech_set: *mut GssOidSetDesc = ptr::null_mut();
        // SAFETY: Queries available mechanisms from newly loaded GSS-API library.
        let major = unsafe { (lib.indicate_mechs)(&raw mut minor, &raw mut mech_set) };
        if is_gss_error(major) || mech_set.is_null() {
            if !mech_set.is_null() {
                // SAFETY: Releases `mech_set` on error before unloading `lib`.
                unsafe {
                    let _ = (lib.release_oid_set)(&raw mut minor, &raw mut mech_set);
                }
            }
            return false;
        }
        let mech_oids = GssLibrary::read_oid_set(mech_set);
        if mech_oids.is_empty() {
            // SAFETY: Releases empty `mech_set` before returning false.
            unsafe {
                let _ = (lib.release_oid_set)(&raw mut minor, &raw mut mech_set);
            }
            return false;
        }

        let mut inner = gss.inner.lock();
        inner.cleanup_native();
        inner.debug = debug;
        inner.mech_oids = mech_oids;
        inner.mech_set = mech_set;
        inner.library = Some(lib);
        true
    }

    pub(super) fn get_mech_ptr(gss: &GssState, oid_body: &[u8]) -> Result<i64, GssErrorInfo> {
        let mut inner = gss.inner.lock();
        if inner.library.is_none() || !inner.mech_oids.iter().any(|m| m.as_slice() == oid_body) {
            return Err(GssErrorInfo::simple(JAVA_GSS_BAD_MECH));
        }
        if let Some((&handle, _)) = inner
            .mechs
            .iter()
            .find(|(_, existing)| existing.as_slice() == oid_body)
        {
            return Ok(handle);
        }
        let handle = gss.alloc_handle();
        inner.mechs.insert(handle, oid_body.to_vec());
        Ok(handle)
    }

    pub(super) fn indicate_mechs(gss: &GssState) -> Option<Vec<Vec<u8>>> {
        let inner = gss.inner.lock();
        inner.library.as_ref()?;
        Some(inner.mech_oids.clone())
    }

    pub(super) fn inquire_names_for_mech(
        gss: &GssState,
        p_mech: i64,
    ) -> Result<Vec<Vec<u8>>, GssErrorInfo> {
        let inner = gss.inner.lock();
        let lib = inner
            .library
            .as_ref()
            .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_FAILURE))?;
        let mech_bytes = inner
            .mechs
            .get(&p_mech)
            .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_BAD_MECH))?;
        let mech_desc = oid_desc_from_slice(mech_bytes);
        let mut minor: OmUint32 = 0;
        let mut name_types: *mut GssOidSetDesc = ptr::null_mut();
        // SAFETY: Queries supported name types for `mech_desc`.
        let major = unsafe {
            (lib.inquire_names_for_mech)(&raw mut minor, &raw const mech_desc, &raw mut name_types)
        };
        let oids = GssLibrary::read_oid_set(name_types);
        if !name_types.is_null() {
            let mut rel_minor: OmUint32 = 0;
            // SAFETY: Releases `name_types` allocated by `gss_inquire_names_for_mech`.
            unsafe {
                let _ = (lib.release_oid_set)(&raw mut rel_minor, &raw mut name_types);
            }
        }
        lib.check_status(major, minor, Some(mech_bytes))?;
        Ok(oids)
    }

    pub(super) fn release_name(
        gss: &GssState,
        p_mech: i64,
        p_name: i64,
    ) -> Result<(), GssErrorInfo> {
        if p_name == 0 {
            return Ok(());
        }
        let mut inner = gss.inner.lock();
        let Some(mut raw) = inner.names.remove(&p_name) else {
            return Ok(());
        };
        let mech_bytes = inner.mechs.get(&p_mech).cloned();
        let Some(lib) = &inner.library else {
            return Ok(());
        };
        let mut minor: OmUint32 = 0;
        // SAFETY: `raw.0` is an owned `gss_name_t` removed from `inner.names`.
        let major = unsafe { (lib.release_name)(&raw mut minor, &raw mut raw.0) };
        lib.check_status(major, minor, mech_bytes.as_deref())
    }

    pub(super) fn import_name(
        gss: &GssState,
        p_mech: i64,
        name_bytes: &[u8],
        type_oid: Option<&[u8]>,
    ) -> Result<i64, GssErrorInfo> {
        let mut inner = gss.inner.lock();
        let mech_bytes = inner.mechs.get(&p_mech).cloned();
        let lib = inner
            .library
            .as_ref()
            .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_FAILURE))?;
        let name_buf = GssBufferDesc::from_slice(name_bytes);
        let oid_desc = type_oid.map(oid_desc_from_slice);
        let oid_ptr = oid_desc.as_ref().map_or(ptr::null(), |d| &raw const *d);
        let mut minor: OmUint32 = 0;
        let mut out_name: GssNameT = ptr::null_mut();
        // SAFETY: Calls `gss_import_name` with valid buffer and optional OID pointer.
        let major = unsafe {
            (lib.import_name)(
                &raw mut minor,
                &raw const name_buf,
                oid_ptr,
                &raw mut out_name,
            )
        };
        lib.check_status(major, minor, mech_bytes.as_deref())?;
        if out_name.is_null() {
            return Ok(0);
        }
        let handle = gss.alloc_handle();
        inner.names.insert(handle, RawGssPtr(out_name));
        Ok(handle)
    }

    pub(super) fn compare_name(
        gss: &GssState,
        p_mech: i64,
        p1: i64,
        p2: i64,
    ) -> Result<bool, GssErrorInfo> {
        if p1 == 0 || p2 == 0 {
            return Ok(false);
        }
        let inner = gss.inner.lock();
        let lib = inner
            .library
            .as_ref()
            .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_FAILURE))?;
        let n1 = inner
            .names
            .get(&p1)
            .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_BAD_NAME))?
            .0;
        let n2 = inner
            .names
            .get(&p2)
            .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_BAD_NAME))?
            .0;
        let mech_bytes = inner.mechs.get(&p_mech).map(Vec::as_slice);
        let mut minor: OmUint32 = 0;
        let mut equal: c_int = 0;
        // SAFETY: Compares two live `gss_name_t` handles.
        let major = unsafe { (lib.compare_name)(&raw mut minor, n1, n2, &raw mut equal) };
        lib.check_status(major, minor, mech_bytes)?;
        Ok(equal != 0)
    }

    pub(super) fn canonicalize_name(
        gss: &GssState,
        p_mech: i64,
        p_name: i64,
    ) -> Result<i64, GssErrorInfo> {
        let mut inner = gss.inner.lock();
        let name_ptr = inner
            .names
            .get(&p_name)
            .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_BAD_NAME))?
            .0;
        let mech_bytes = inner
            .mechs
            .get(&p_mech)
            .cloned()
            .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_BAD_MECH))?;
        let lib = inner
            .library
            .as_ref()
            .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_FAILURE))?;
        let mech_desc = oid_desc_from_slice(&mech_bytes);
        let mut minor: OmUint32 = 0;
        let mut mn: GssNameT = ptr::null_mut();
        // SAFETY: Canonicalizes `name_ptr` for mechanism `mech_desc`.
        let major = unsafe {
            (lib.canonicalize_name)(&raw mut minor, name_ptr, &raw const mech_desc, &raw mut mn)
        };
        lib.check_status(major, minor, Some(&mech_bytes))?;
        if mn.is_null() {
            return Ok(0);
        }
        let handle = gss.alloc_handle();
        inner.names.insert(handle, RawGssPtr(mn));
        Ok(handle)
    }

    pub(super) fn export_name(
        gss: &GssState,
        p_mech: i64,
        p_name: i64,
    ) -> Result<Vec<u8>, GssErrorInfo> {
        let inner = gss.inner.lock();
        let lib = inner
            .library
            .as_ref()
            .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_FAILURE))?;
        let name_ptr = inner
            .names
            .get(&p_name)
            .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_BAD_NAME))?
            .0;
        let mech_bytes = inner.mechs.get(&p_mech).map(Vec::as_slice);

        let mut minor: OmUint32 = 0;
        let mut buf = GssBufferDesc::empty();
        // SAFETY: Attempts to export `name_ptr`.
        let mut major = unsafe { (lib.export_name)(&raw mut minor, name_ptr, &raw mut buf) };

        if (major & GSS_C_ROUTINE_ERROR_MASK) == GSS_S_NAME_NOT_MN {
            let _ = lib.copy_and_release_buffer(&mut buf);
            let mech_slice = mech_bytes.ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_BAD_MECH))?;
            let mech_desc = oid_desc_from_slice(mech_slice);
            let mut mn: GssNameT = ptr::null_mut();
            // SAFETY: Canonicalizes non-MN name before exporting.
            let canon_major = unsafe {
                (lib.canonicalize_name)(&raw mut minor, name_ptr, &raw const mech_desc, &raw mut mn)
            };
            lib.check_status(canon_major, minor, Some(mech_slice))?;
            buf = GssBufferDesc::empty();
            // SAFETY: Exports canonicalized mechanism name `mn`.
            major = unsafe { (lib.export_name)(&raw mut minor, mn, &raw mut buf) };
            let mut rel_minor: OmUint32 = 0;
            // SAFETY: Always releases temporary `mn`.
            unsafe {
                let _ = (lib.release_name)(&raw mut rel_minor, &raw mut mn);
            }
        }

        let bytes = lib.copy_and_release_buffer(&mut buf);
        lib.check_status(major, minor, mech_bytes)?;
        Ok(bytes)
    }

    pub(super) fn display_name(
        gss: &GssState,
        p_mech: i64,
        p_name: i64,
    ) -> Result<(String, Option<Vec<u8>>), GssErrorInfo> {
        if p_name == 0 {
            return Err(GssErrorInfo::simple(JAVA_GSS_BAD_NAME));
        }
        let inner = gss.inner.lock();
        let lib = inner
            .library
            .as_ref()
            .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_FAILURE))?;
        let name_ptr = inner
            .names
            .get(&p_name)
            .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_BAD_NAME))?
            .0;
        let mech_bytes = inner.mechs.get(&p_mech).map(Vec::as_slice);
        let mut minor: OmUint32 = 0;
        let mut buf = GssBufferDesc::empty();
        let mut name_type: *mut GssOidDesc = ptr::null_mut();
        // SAFETY: Displays human-readable name and static name-type OID.
        let major = unsafe {
            (lib.display_name)(&raw mut minor, name_ptr, &raw mut buf, &raw mut name_type)
        };
        let bytes = lib.copy_and_release_buffer(&mut buf);
        lib.check_status(major, minor, mech_bytes)?;
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let type_oid = GssLibrary::read_oid_body(name_type);
        Ok((text, type_oid))
    }

    pub(super) fn acquire_cred(
        gss: &GssState,
        p_mech: i64,
        p_name: i64,
        lifetime: i32,
        usage: i32,
    ) -> Result<i64, GssErrorInfo> {
        let mut inner = gss.inner.lock();
        let name_ptr = if p_name == 0 {
            ptr::null_mut()
        } else {
            inner
                .names
                .get(&p_name)
                .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_BAD_NAME))?
                .0
        };
        let mech_bytes = inner
            .mechs
            .get(&p_mech)
            .cloned()
            .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_BAD_MECH))?;
        let lib = inner
            .library
            .as_ref()
            .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_FAILURE))?;

        let mut minor: OmUint32 = 0;
        let mut oid_set: *mut GssOidSetDesc = ptr::null_mut();
        // SAFETY: Creates a 1-element OID set containing `this.pMech`.
        let set_major = unsafe { (lib.create_empty_oid_set)(&raw mut minor, &raw mut oid_set) };
        lib.check_status(set_major, minor, Some(&mech_bytes))?;

        let mech_desc = oid_desc_from_slice(&mech_bytes);
        // SAFETY: Adds `mech_desc` to `oid_set`.
        let add_major = unsafe {
            (lib.add_oid_set_member)(&raw mut minor, &raw const mech_desc, &raw mut oid_set)
        };
        if is_gss_error(add_major) {
            let mut rel_minor: OmUint32 = 0;
            // SAFETY: Releases `oid_set` on failure.
            unsafe {
                let _ = (lib.release_oid_set)(&raw mut rel_minor, &raw mut oid_set);
            }
            lib.check_status(add_major, minor, Some(&mech_bytes))?;
        }

        let mut cred: GssCredIdT = ptr::null_mut();
        // SAFETY: Acquires native credential for `oid_set`.
        let major = unsafe {
            (lib.acquire_cred)(
                &raw mut minor,
                name_ptr,
                get_gss_time(lifetime),
                oid_set,
                usage as c_int,
                &raw mut cred,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        let mut rel_minor: OmUint32 = 0;
        // SAFETY: Always releases `oid_set`.
        unsafe {
            let _ = (lib.release_oid_set)(&raw mut rel_minor, &raw mut oid_set);
        }
        lib.check_status(major, minor, Some(&mech_bytes))?;
        if cred.is_null() {
            return Ok(0);
        }
        let handle = gss.alloc_handle();
        inner.creds.insert(handle, RawGssPtr(cred));
        Ok(handle)
    }

    pub(super) fn release_cred(
        gss: &GssState,
        p_mech: i64,
        p_cred: i64,
    ) -> Result<i64, GssErrorInfo> {
        if p_cred == 0 {
            return Ok(0);
        }
        let mut inner = gss.inner.lock();
        let Some(mut raw) = inner.creds.remove(&p_cred) else {
            return Ok(0);
        };
        let mech_bytes = inner.mechs.get(&p_mech).cloned();
        let Some(lib) = &inner.library else {
            return Ok(0);
        };
        let mut minor: OmUint32 = 0;
        // SAFETY: Releases owned credential handle `raw.0`.
        let major = unsafe { (lib.release_cred)(&raw mut minor, &raw mut raw.0) };
        let status = lib.check_status(major, minor, mech_bytes.as_deref());
        if raw.0.is_null() {
            status?;
            Ok(0)
        } else {
            inner.creds.insert(p_cred, raw);
            status?;
            Ok(p_cred)
        }
    }

    pub(super) fn get_cred_name(
        gss: &GssState,
        p_mech: i64,
        p_cred: i64,
    ) -> Result<i64, GssErrorInfo> {
        let mut inner = gss.inner.lock();
        let cred_ptr = if p_cred == 0 {
            ptr::null_mut()
        } else {
            inner.creds.get(&p_cred).map_or(ptr::null_mut(), |r| r.0)
        };
        let mech_bytes = inner.mechs.get(&p_mech).cloned();
        let lib = inner
            .library
            .as_ref()
            .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_FAILURE))?;
        let mut minor: OmUint32 = 0;
        let mut name: GssNameT = ptr::null_mut();
        // SAFETY: Queries principal name from `cred_ptr` (or default cred if null).
        let major = unsafe {
            (lib.inquire_cred)(
                &raw mut minor,
                cred_ptr,
                &raw mut name,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        lib.check_status(major, minor, mech_bytes.as_deref())?;
        if name.is_null() {
            return Ok(0);
        }
        let handle = gss.alloc_handle();
        inner.names.insert(handle, RawGssPtr(name));
        Ok(handle)
    }

    pub(super) fn get_cred_time(
        gss: &GssState,
        p_mech: i64,
        p_cred: i64,
    ) -> Result<i32, GssErrorInfo> {
        let inner = gss.inner.lock();
        let lib = inner
            .library
            .as_ref()
            .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_FAILURE))?;
        let cred_ptr = if p_cred == 0 {
            ptr::null_mut()
        } else {
            inner.creds.get(&p_cred).map_or(ptr::null_mut(), |r| r.0)
        };
        let mech_bytes = inner.mechs.get(&p_mech).map(Vec::as_slice);
        let mut minor: OmUint32 = 0;
        let mut lifetime: OmUint32 = 0;
        // SAFETY: Queries remaining lifetime of `cred_ptr`.
        let major = unsafe {
            (lib.inquire_cred)(
                &raw mut minor,
                cred_ptr,
                ptr::null_mut(),
                &raw mut lifetime,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        lib.check_status(major, minor, mech_bytes)?;
        Ok(get_java_time(lifetime))
    }

    pub(super) fn get_cred_usage(
        gss: &GssState,
        p_mech: i64,
        p_cred: i64,
    ) -> Result<i32, GssErrorInfo> {
        let inner = gss.inner.lock();
        let lib = inner
            .library
            .as_ref()
            .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_FAILURE))?;
        let cred_ptr = if p_cred == 0 {
            ptr::null_mut()
        } else {
            inner.creds.get(&p_cred).map_or(ptr::null_mut(), |r| r.0)
        };
        let mech_bytes = inner.mechs.get(&p_mech).map(Vec::as_slice);
        let mut minor: OmUint32 = 0;
        let mut usage: c_int = 0;
        // SAFETY: Queries credential usage flags.
        let major = unsafe {
            (lib.inquire_cred)(
                &raw mut minor,
                cred_ptr,
                ptr::null_mut(),
                ptr::null_mut(),
                &raw mut usage,
                ptr::null_mut(),
            )
        };
        lib.check_status(major, minor, mech_bytes)?;
        Ok(usage)
    }

    pub(super) fn import_context(
        gss: &GssState,
        p_mech: i64,
        token: &[u8],
    ) -> Result<Option<i64>, GssErrorInfo> {
        let mut inner = gss.inner.lock();
        let mech_bytes = inner
            .mechs
            .get(&p_mech)
            .cloned()
            .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_BAD_MECH))?;
        let lib = inner
            .library
            .as_ref()
            .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_FAILURE))?;
        let tok_buf = GssBufferDesc::from_slice(token);
        let mut minor: OmUint32 = 0;
        let mut ctx: GssCtxIdT = ptr::null_mut();
        // SAFETY: Imports interprocess security context token.
        let major =
            unsafe { (lib.import_sec_context)(&raw mut minor, &raw const tok_buf, &raw mut ctx) };
        lib.check_status(major, minor, Some(&mech_bytes))?;
        if ctx.is_null() {
            return Ok(None);
        }

        let mut actual_mech: *mut GssOidDesc = ptr::null_mut();
        // SAFETY: Verifies imported context mechanism matches `this.pMech`.
        let inq_major = unsafe {
            (lib.inquire_context)(
                &raw mut minor,
                ctx,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &raw mut actual_mech,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        if is_gss_error(inq_major) {
            let mut del_minor: OmUint32 = 0;
            // SAFETY: Deletes imported context on inquiry failure.
            unsafe {
                let _ = (lib.delete_sec_context)(&raw mut del_minor, &raw mut ctx, ptr::null_mut());
            }
            lib.check_status(inq_major, minor, Some(&mech_bytes))?;
        }

        let imported_oid = GssLibrary::read_oid_body(actual_mech);
        if imported_oid.as_deref() != Some(mech_bytes.as_slice()) {
            let mut del_minor: OmUint32 = 0;
            // SAFETY: Mechanism mismatch; delete imported context and return null.
            let del_major = unsafe {
                (lib.delete_sec_context)(&raw mut del_minor, &raw mut ctx, ptr::null_mut())
            };
            lib.check_status(del_major, del_minor, Some(&mech_bytes))?;
            return Ok(None);
        }

        let handle = gss.alloc_handle();
        inner.contexts.insert(handle, RawGssPtr(ctx));
        Ok(Some(handle))
    }

    #[expect(clippy::too_many_arguments)]
    pub(super) fn init_context(
        gss: &GssState,
        p_mech: i64,
        p_cred: i64,
        target_name: i64,
        cb: Option<&ChannelBindingData>,
        in_token: Option<&[u8]>,
        p_context: i64,
        req_flags: u32,
        lifetime: i32,
    ) -> Result<InitContextOutcome, GssErrorInfo> {
        let mut inner = gss.inner.lock();
        let mech_bytes = inner
            .mechs
            .get(&p_mech)
            .cloned()
            .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_BAD_MECH))?;
        let cred_ptr = if p_cred == 0 {
            ptr::null_mut()
        } else {
            inner.creds.get(&p_cred).map_or(ptr::null_mut(), |r| r.0)
        };
        let target_ptr = inner
            .names
            .get(&target_name)
            .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_BAD_NAME))?
            .0;
        let orig_ctx_ptr = if p_context == 0 {
            ptr::null_mut()
        } else {
            inner
                .contexts
                .get(&p_context)
                .map_or(ptr::null_mut(), |r| r.0)
        };
        let lib = inner
            .library
            .as_ref()
            .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_FAILURE))?;

        let mech_desc = oid_desc_from_slice(&mech_bytes);
        let cb_ffi = cb.map(ChannelBindingData::as_ffi);
        let cb_ptr = cb_ffi.as_ref().map_or(ptr::null(), |c| &raw const *c);
        let in_buf = in_token.map(GssBufferDesc::from_slice);
        let in_ptr = in_buf.as_ref().map_or(ptr::null(), |b| &raw const *b);

        let mut raw_ctx = orig_ctx_ptr;
        let mut minor: OmUint32 = 0;
        let mut out_tok = GssBufferDesc::empty();
        let mut out_flags: OmUint32 = 0;
        let mut time_rec: OmUint32 = 0;

        // SAFETY: Calls `gss_init_sec_context` with validated handles and temporary buffers.
        let mut major = unsafe {
            (lib.init_sec_context)(
                &raw mut minor,
                cred_ptr,
                &raw mut raw_ctx,
                target_ptr,
                &raw const mech_desc,
                req_flags,
                get_gss_time(lifetime),
                cb_ptr,
                in_ptr,
                ptr::null_mut(),
                &raw mut out_tok,
                &raw mut out_flags,
                &raw mut time_rec,
            )
        };

        let out_bytes = lib.copy_and_release_buffer(&mut out_tok);
        let out_token = if out_bytes.is_empty() {
            None
        } else {
            Some(out_bytes)
        };

        let mut established = false;
        let mut java_lifetime = lifetime;
        if !is_gss_error(major) {
            if major == GSS_S_COMPLETE {
                established = true;
                java_lifetime = get_java_time(time_rec);
            } else if (major & GSS_S_CONTINUE_NEEDED) != 0 {
                major &= !GSS_S_CONTINUE_NEEDED;
            }
        }
        let error = lib.check_status(major, minor, Some(&mech_bytes)).err();

        let new_context_handle = if raw_ctx == orig_ctx_ptr {
            None
        } else if raw_ctx.is_null() {
            if p_context != 0 {
                inner.contexts.remove(&p_context);
            }
            Some(0)
        } else if p_context != 0 {
            inner.contexts.insert(p_context, RawGssPtr(raw_ctx));
            None
        } else {
            let handle = gss.alloc_handle();
            inner.contexts.insert(handle, RawGssPtr(raw_ctx));
            Some(handle)
        };

        Ok(InitContextOutcome {
            new_context_handle,
            flags: out_flags,
            lifetime: java_lifetime,
            established,
            out_token,
            error,
        })
    }

    #[expect(clippy::too_many_lines)]
    pub(super) fn accept_context(
        gss: &GssState,
        p_mech: i64,
        p_cred: i64,
        cb: Option<&ChannelBindingData>,
        in_token: &[u8],
        p_context: i64,
    ) -> Result<AcceptContextOutcome, GssErrorInfo> {
        let mut inner = gss.inner.lock();
        let mech_bytes = inner.mechs.get(&p_mech).cloned();
        let cred_ptr = if p_cred == 0 {
            ptr::null_mut()
        } else {
            inner.creds.get(&p_cred).map_or(ptr::null_mut(), |r| r.0)
        };
        let orig_ctx_ptr = if p_context == 0 {
            ptr::null_mut()
        } else {
            inner
                .contexts
                .get(&p_context)
                .map_or(ptr::null_mut(), |r| r.0)
        };
        let lib = inner
            .library
            .as_ref()
            .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_FAILURE))?;

        let cb_ffi = cb.map(ChannelBindingData::as_ffi);
        let cb_ptr = cb_ffi.as_ref().map_or(ptr::null(), |c| &raw const *c);
        let in_buf = GssBufferDesc::from_slice(in_token);

        let mut raw_ctx = orig_ctx_ptr;
        let mut minor: OmUint32 = 0;
        let mut src_name: GssNameT = ptr::null_mut();
        let mut actual_mech: *mut GssOidDesc = ptr::null_mut();
        let mut out_tok = GssBufferDesc::empty();
        let mut ret_flags: OmUint32 = 0;
        let mut time_rec: OmUint32 = 0;
        let mut deleg_cred: GssCredIdT = ptr::null_mut();

        // SAFETY: Calls `gss_accept_sec_context` with validated handles and temporary buffers.
        let mut major = unsafe {
            (lib.accept_sec_context)(
                &raw mut minor,
                &raw mut raw_ctx,
                cred_ptr,
                &raw const in_buf,
                cb_ptr,
                &raw mut src_name,
                &raw mut actual_mech,
                &raw mut out_tok,
                &raw mut ret_flags,
                &raw mut time_rec,
                &raw mut deleg_cred,
            )
        };

        let out_bytes = lib.copy_and_release_buffer(&mut out_tok);
        let out_token = if out_bytes.is_empty() {
            None
        } else {
            Some(out_bytes)
        };

        let mut established = false;
        let mut java_lifetime = 0i32;
        let mut target_name: GssNameT = ptr::null_mut();
        let mut actual_mech_oid = None;

        if is_gss_error(major) {
            let mut rel_minor: OmUint32 = 0;
            if !src_name.is_null() {
                // SAFETY: Releases `src_name` on accept error.
                unsafe {
                    let _ = (lib.release_name)(&raw mut rel_minor, &raw mut src_name);
                }
                src_name = ptr::null_mut();
            }
            if !deleg_cred.is_null() {
                // SAFETY: Releases `deleg_cred` on accept error.
                unsafe {
                    let _ = (lib.release_cred)(&raw mut rel_minor, &raw mut deleg_cred);
                }
                deleg_cred = ptr::null_mut();
            }
        } else {
            if deleg_cred.is_null() {
                ret_flags &= !GSS_C_DELEG_FLAG;
            }
            if p_cred == 0 && !raw_ctx.is_null() {
                let mut inq_minor: OmUint32 = 0;
                // SAFETY: Queries default acceptor target name.
                let _ = unsafe {
                    (lib.inquire_context)(
                        &raw mut inq_minor,
                        raw_ctx,
                        ptr::null_mut(),
                        &raw mut target_name,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    )
                };
            }
            if major == GSS_S_COMPLETE {
                established = true;
                java_lifetime = get_java_time(time_rec);
                actual_mech_oid = GssLibrary::read_oid_body(actual_mech);
            } else if (major & GSS_S_CONTINUE_NEEDED) != 0 {
                major &= !GSS_S_CONTINUE_NEEDED;
            }
        }

        let error = lib.check_status(major, minor, mech_bytes.as_deref()).err();

        let new_context_handle = if raw_ctx == orig_ctx_ptr {
            None
        } else if raw_ctx.is_null() {
            if p_context != 0 {
                inner.contexts.remove(&p_context);
            }
            Some(0)
        } else if p_context != 0 {
            inner.contexts.insert(p_context, RawGssPtr(raw_ctx));
            None
        } else {
            let handle = gss.alloc_handle();
            inner.contexts.insert(handle, RawGssPtr(raw_ctx));
            Some(handle)
        };

        let src_name_handle = (!src_name.is_null()).then(|| {
            let h = gss.alloc_handle();
            inner.names.insert(h, RawGssPtr(src_name));
            h
        });
        let target_name_handle = (!target_name.is_null()).then(|| {
            let h = gss.alloc_handle();
            inner.names.insert(h, RawGssPtr(target_name));
            h
        });
        let delegated_cred_handle = (!deleg_cred.is_null()).then(|| {
            let h = gss.alloc_handle();
            inner.creds.insert(h, RawGssPtr(deleg_cred));
            h
        });

        Ok(AcceptContextOutcome {
            new_context_handle,
            flags: ret_flags,
            lifetime: java_lifetime,
            established,
            src_name_handle,
            target_name_handle,
            actual_mech_oid,
            delegated_cred_handle,
            out_token,
            error,
        })
    }

    pub(super) fn inquire_context(
        gss: &GssState,
        p_mech: i64,
        p_context: i64,
    ) -> Result<[i64; 6], GssErrorInfo> {
        if p_context == 0 {
            return Err(GssErrorInfo::simple(JAVA_GSS_NO_CONTEXT));
        }
        let mut inner = gss.inner.lock();
        let ctx_ptr = inner
            .contexts
            .get(&p_context)
            .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_NO_CONTEXT))?
            .0;
        let mech_bytes = inner.mechs.get(&p_mech).cloned();
        let lib = inner
            .library
            .as_ref()
            .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_FAILURE))?;

        let mut minor: OmUint32 = 0;
        let mut src: GssNameT = ptr::null_mut();
        let mut targ: GssNameT = ptr::null_mut();
        let mut life: OmUint32 = 0;
        let mut flags: OmUint32 = 0;
        let mut init: c_int = 0;
        let mut open: c_int = 0;
        // SAFETY: Queries context properties from `ctx_ptr`.
        let major = unsafe {
            (lib.inquire_context)(
                &raw mut minor,
                ctx_ptr,
                &raw mut src,
                &raw mut targ,
                &raw mut life,
                ptr::null_mut(),
                &raw mut flags,
                &raw mut init,
                &raw mut open,
            )
        };
        lib.check_status(major, minor, mech_bytes.as_deref())?;

        let src_h = if src.is_null() {
            0
        } else {
            let h = gss.alloc_handle();
            inner.names.insert(h, RawGssPtr(src));
            h
        };
        let targ_h = if targ.is_null() {
            0
        } else {
            let h = gss.alloc_handle();
            inner.names.insert(h, RawGssPtr(targ));
            h
        };
        Ok([
            src_h,
            targ_h,
            i64::from(init),
            i64::from(open),
            i64::from(flags),
            i64::from(get_java_time(life)),
        ])
    }

    pub(super) fn get_context_mech(
        gss: &GssState,
        p_mech: i64,
        p_context: i64,
    ) -> Result<Option<Vec<u8>>, GssErrorInfo> {
        if p_context == 0 {
            return Err(GssErrorInfo::simple(JAVA_GSS_NO_CONTEXT));
        }
        let inner = gss.inner.lock();
        let lib = inner
            .library
            .as_ref()
            .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_FAILURE))?;
        let ctx_ptr = inner
            .contexts
            .get(&p_context)
            .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_NO_CONTEXT))?
            .0;
        let mech_bytes = inner.mechs.get(&p_mech).map(Vec::as_slice);
        let mut minor: OmUint32 = 0;
        let mut mech: *mut GssOidDesc = ptr::null_mut();
        // SAFETY: Queries mechanism OID for `ctx_ptr`.
        let major = unsafe {
            (lib.inquire_context)(
                &raw mut minor,
                ctx_ptr,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &raw mut mech,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        lib.check_status(major, minor, mech_bytes)?;
        Ok(GssLibrary::read_oid_body(mech))
    }

    pub(super) fn get_context_name(
        gss: &GssState,
        p_mech: i64,
        p_context: i64,
        is_src: bool,
    ) -> Result<i64, GssErrorInfo> {
        if p_context == 0 {
            return Err(GssErrorInfo::simple(JAVA_GSS_NO_CONTEXT));
        }
        let mut inner = gss.inner.lock();
        let ctx_ptr = inner
            .contexts
            .get(&p_context)
            .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_NO_CONTEXT))?
            .0;
        let mech_bytes = inner.mechs.get(&p_mech).cloned();
        let lib = inner
            .library
            .as_ref()
            .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_FAILURE))?;
        let mut minor: OmUint32 = 0;
        let mut name: GssNameT = ptr::null_mut();
        let (src_out, targ_out) = if is_src {
            (&raw mut name, ptr::null_mut())
        } else {
            (ptr::null_mut(), &raw mut name)
        };
        // SAFETY: Queries source or target principal name from `ctx_ptr`.
        let major = unsafe {
            (lib.inquire_context)(
                &raw mut minor,
                ctx_ptr,
                src_out,
                targ_out,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        lib.check_status(major, minor, mech_bytes.as_deref())?;
        if name.is_null() {
            return Ok(0);
        }
        let handle = gss.alloc_handle();
        inner.names.insert(handle, RawGssPtr(name));
        Ok(handle)
    }

    pub(super) fn get_context_time(
        gss: &GssState,
        p_mech: i64,
        p_context: i64,
    ) -> Result<i32, GssErrorInfo> {
        if p_context == 0 {
            return Ok(0);
        }
        let inner = gss.inner.lock();
        let lib = inner
            .library
            .as_ref()
            .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_FAILURE))?;
        let Some(ctx_ptr) = inner.contexts.get(&p_context).map(|r| r.0) else {
            return Ok(0);
        };
        let mech_bytes = inner.mechs.get(&p_mech).map(Vec::as_slice);
        let mut minor: OmUint32 = 0;
        let mut time_rec: OmUint32 = 0;
        // SAFETY: Queries remaining validity time of `ctx_ptr`.
        let mut major = unsafe { (lib.context_time)(&raw mut minor, ctx_ptr, &raw mut time_rec) };
        if (major & GSS_C_ROUTINE_ERROR_MASK) == GSS_S_CONTEXT_EXPIRED {
            // OpenJDK masks off GSS_S_CONTEXT_EXPIRED so expired contexts return 0 rather than throwing.
            major &= !GSS_C_ROUTINE_ERROR_MASK;
        }
        lib.check_status(major, minor, mech_bytes)?;
        Ok(get_java_time(time_rec))
    }

    pub(super) fn delete_context(
        gss: &GssState,
        p_mech: i64,
        p_context: i64,
    ) -> Result<i64, GssErrorInfo> {
        if p_context == 0 {
            return Ok(0);
        }
        let mut inner = gss.inner.lock();
        let Some(mut raw) = inner.contexts.remove(&p_context) else {
            return Ok(0);
        };
        let mech_bytes = inner.mechs.get(&p_mech).cloned();
        let Some(lib) = &inner.library else {
            return Ok(0);
        };
        let mut minor: OmUint32 = 0;
        // SAFETY: Deletes owned context handle `raw.0`.
        let major =
            unsafe { (lib.delete_sec_context)(&raw mut minor, &raw mut raw.0, ptr::null_mut()) };
        let status = lib.check_status(major, minor, mech_bytes.as_deref());
        if raw.0.is_null() {
            status?;
            Ok(0)
        } else {
            inner.contexts.insert(p_context, raw);
            status?;
            Ok(p_context)
        }
    }

    pub(super) fn wrap_size_limit(
        gss: &GssState,
        p_mech: i64,
        p_context: i64,
        conf_req: i32,
        qop: i32,
        out_size: i32,
    ) -> Result<i32, GssErrorInfo> {
        if p_context == 0 {
            return Err(GssErrorInfo::simple(JAVA_GSS_CONTEXT_EXPIRED));
        }
        let inner = gss.inner.lock();
        let lib = inner
            .library
            .as_ref()
            .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_FAILURE))?;
        let ctx_ptr = inner
            .contexts
            .get(&p_context)
            .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_CONTEXT_EXPIRED))?
            .0;
        let mech_bytes = inner.mechs.get(&p_mech).map(Vec::as_slice);
        let mut minor: OmUint32 = 0;
        let mut max_in: OmUint32 = 0;
        // SAFETY: Computes maximum plaintext size fitting within `out_size`.
        let major = unsafe {
            (lib.wrap_size_limit)(
                &raw mut minor,
                ctx_ptr,
                conf_req as c_int,
                qop.cast_unsigned(),
                out_size.cast_unsigned(),
                &raw mut max_in,
            )
        };
        lib.check_status(major, minor, mech_bytes)?;
        Ok(max_in.cast_signed())
    }

    pub(super) fn export_context(
        gss: &GssState,
        p_mech: i64,
        p_context: i64,
    ) -> Result<Vec<u8>, GssErrorInfo> {
        if p_context == 0 {
            return Err(GssErrorInfo::simple(JAVA_GSS_NO_CONTEXT));
        }
        let mut inner = gss.inner.lock();
        let mut raw = inner
            .contexts
            .remove(&p_context)
            .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_NO_CONTEXT))?;
        let mech_bytes = inner.mechs.get(&p_mech).cloned();
        let lib = inner
            .library
            .as_ref()
            .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_FAILURE))?;
        let mut minor: OmUint32 = 0;
        let mut buf = GssBufferDesc::empty();
        // SAFETY: Exports security context into `buf`.
        let major =
            unsafe { (lib.export_sec_context)(&raw mut minor, &raw mut raw.0, &raw mut buf) };
        let bytes = lib.copy_and_release_buffer(&mut buf);
        let status = lib.check_status(major, minor, mech_bytes.as_deref());
        if !raw.0.is_null() {
            inner.contexts.insert(p_context, raw);
        }
        status?;
        Ok(bytes)
    }

    pub(super) fn get_mic(
        gss: &GssState,
        p_mech: i64,
        p_context: i64,
        qop: i32,
        msg: &[u8],
    ) -> Result<Vec<u8>, GssErrorInfo> {
        if p_context == 0 {
            return Err(GssErrorInfo::simple(JAVA_GSS_CONTEXT_EXPIRED));
        }
        let inner = gss.inner.lock();
        let lib = inner
            .library
            .as_ref()
            .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_FAILURE))?;
        let ctx_ptr = inner
            .contexts
            .get(&p_context)
            .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_CONTEXT_EXPIRED))?
            .0;
        let mech_bytes = inner.mechs.get(&p_mech).map(Vec::as_slice);
        let msg_buf = GssBufferDesc::from_slice(msg);
        let mut minor: OmUint32 = 0;
        let mut tok_buf = GssBufferDesc::empty();
        // SAFETY: Generates MIC token for `msg_buf`.
        let major = unsafe {
            (lib.get_mic)(
                &raw mut minor,
                ctx_ptr,
                qop.cast_unsigned(),
                &raw const msg_buf,
                &raw mut tok_buf,
            )
        };
        let bytes = lib.copy_and_release_buffer(&mut tok_buf);
        lib.check_status(major, minor, mech_bytes)?;
        Ok(bytes)
    }

    pub(super) fn verify_mic(
        gss: &GssState,
        p_mech: i64,
        p_context: i64,
        token: &[u8],
        msg: &[u8],
    ) -> Result<VerifyMicOutcome, GssErrorInfo> {
        if p_context == 0 {
            return Err(GssErrorInfo::simple(JAVA_GSS_CONTEXT_EXPIRED));
        }
        let inner = gss.inner.lock();
        let lib = inner
            .library
            .as_ref()
            .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_FAILURE))?;
        let ctx_ptr = inner
            .contexts
            .get(&p_context)
            .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_CONTEXT_EXPIRED))?
            .0;
        let mech_bytes = inner.mechs.get(&p_mech).map(Vec::as_slice);
        let msg_buf = GssBufferDesc::from_slice(msg);
        let tok_buf = GssBufferDesc::from_slice(token);
        let mut minor: OmUint32 = 0;
        let mut qop_state: OmUint32 = 0;
        // SAFETY: Note C `gss_verify_mic` takes `(minor, ctx, message, token, &qop_state)`.
        let major = unsafe {
            (lib.verify_mic)(
                &raw mut minor,
                ctx_ptr,
                &raw const msg_buf,
                &raw const tok_buf,
                &raw mut qop_state,
            )
        };
        lib.check_status(
            major & (GSS_C_CALLING_ERROR_MASK | GSS_C_ROUTINE_ERROR_MASK),
            minor,
            mech_bytes,
        )?;
        let supp_bits = major & GSS_C_SUPPLEMENTARY_MASK;
        let minor_msg = if supp_bits != 0 {
            lib.minor_message(minor, mech_bytes)
        } else {
            None
        };
        Ok(VerifyMicOutcome {
            qop: qop_state.cast_signed(),
            supp_bits,
            minor: minor.cast_signed(),
            minor_msg,
        })
    }

    pub(super) fn wrap(
        gss: &GssState,
        p_mech: i64,
        p_context: i64,
        msg: &[u8],
        conf_req: bool,
        qop_req: i32,
    ) -> Result<(Vec<u8>, bool), GssErrorInfo> {
        if p_context == 0 {
            return Err(GssErrorInfo::simple(JAVA_GSS_CONTEXT_EXPIRED));
        }
        let inner = gss.inner.lock();
        let lib = inner
            .library
            .as_ref()
            .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_FAILURE))?;
        let ctx_ptr = inner
            .contexts
            .get(&p_context)
            .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_CONTEXT_EXPIRED))?
            .0;
        let mech_bytes = inner.mechs.get(&p_mech).map(Vec::as_slice);
        let msg_buf = GssBufferDesc::from_slice(msg);
        let mut minor: OmUint32 = 0;
        let mut conf_state: c_int = 0;
        let mut out_buf = GssBufferDesc::empty();
        // SAFETY: Wraps `msg_buf` under `ctx_ptr`.
        let major = unsafe {
            (lib.wrap)(
                &raw mut minor,
                ctx_ptr,
                c_int::from(conf_req),
                qop_req.cast_unsigned(),
                &raw const msg_buf,
                &raw mut conf_state,
                &raw mut out_buf,
            )
        };
        let bytes = lib.copy_and_release_buffer(&mut out_buf);
        lib.check_status(major, minor, mech_bytes)?;
        Ok((bytes, conf_state != 0))
    }

    pub(super) fn unwrap(
        gss: &GssState,
        p_mech: i64,
        p_context: i64,
        msg_token: &[u8],
    ) -> Result<UnwrapOutcome, GssErrorInfo> {
        if p_context == 0 {
            return Err(GssErrorInfo::simple(JAVA_GSS_CONTEXT_EXPIRED));
        }
        let inner = gss.inner.lock();
        let lib = inner
            .library
            .as_ref()
            .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_FAILURE))?;
        let ctx_ptr = inner
            .contexts
            .get(&p_context)
            .ok_or_else(|| GssErrorInfo::simple(JAVA_GSS_CONTEXT_EXPIRED))?
            .0;
        let mech_bytes = inner.mechs.get(&p_mech).map(Vec::as_slice);
        let tok_buf = GssBufferDesc::from_slice(msg_token);
        let mut minor: OmUint32 = 0;
        let mut out_buf = GssBufferDesc::empty();
        let mut conf_state: c_int = 0;
        let mut qop_state: OmUint32 = 0;
        // SAFETY: Unwraps `tok_buf` under `ctx_ptr`.
        let major = unsafe {
            (lib.unwrap)(
                &raw mut minor,
                ctx_ptr,
                &raw const tok_buf,
                &raw mut out_buf,
                &raw mut conf_state,
                &raw mut qop_state,
            )
        };
        let plain = lib.copy_and_release_buffer(&mut out_buf);
        lib.check_status(
            major & (GSS_C_CALLING_ERROR_MASK | GSS_C_ROUTINE_ERROR_MASK),
            minor,
            mech_bytes,
        )?;
        let supp_bits = major & GSS_C_SUPPLEMENTARY_MASK;
        let minor_msg = if supp_bits != 0 {
            lib.minor_message(minor, mech_bytes)
        } else {
            None
        };
        Ok(UnwrapOutcome {
            plain,
            conf_state: conf_state != 0,
            qop: qop_state.cast_signed(),
            supp_bits,
            minor: minor.cast_signed(),
            minor_msg,
        })
    }
}

#[cfg(target_family = "wasm")]
mod ops {
    use super::{
        AcceptContextOutcome, ChannelBindingData, GssErrorInfo, InitContextOutcome,
        JAVA_GSS_BAD_MECH, JAVA_GSS_BAD_NAME, JAVA_GSS_CONTEXT_EXPIRED, JAVA_GSS_FAILURE,
        JAVA_GSS_NO_CONTEXT, UnwrapOutcome, VerifyMicOutcome,
    };
    use crate::sun::security::jgss::wrapper::ffi::GssState;

    pub(super) fn init_library(_gss: &GssState, _lib_name: &str, _debug: bool) -> bool {
        false
    }
    pub(super) fn get_mech_ptr(_gss: &GssState, _oid: &[u8]) -> Result<i64, GssErrorInfo> {
        Err(GssErrorInfo::simple(JAVA_GSS_BAD_MECH))
    }
    pub(super) fn indicate_mechs(_gss: &GssState) -> Option<Vec<Vec<u8>>> {
        None
    }
    pub(super) fn inquire_names_for_mech(
        _gss: &GssState,
        _p_mech: i64,
    ) -> Result<Vec<Vec<u8>>, GssErrorInfo> {
        Err(GssErrorInfo::simple(JAVA_GSS_FAILURE))
    }
    #[expect(clippy::unnecessary_wraps, reason = "matches native module signature")]
    pub(super) fn release_name(
        _gss: &GssState,
        _p_mech: i64,
        _p_name: i64,
    ) -> Result<(), GssErrorInfo> {
        Ok(())
    }
    pub(super) fn import_name(
        _gss: &GssState,
        _p_mech: i64,
        _name: &[u8],
        _type_oid: Option<&[u8]>,
    ) -> Result<i64, GssErrorInfo> {
        Err(GssErrorInfo::simple(JAVA_GSS_FAILURE))
    }
    pub(super) fn compare_name(
        _gss: &GssState,
        _p_mech: i64,
        p1: i64,
        p2: i64,
    ) -> Result<bool, GssErrorInfo> {
        if p1 == 0 || p2 == 0 {
            return Ok(false);
        }
        Err(GssErrorInfo::simple(JAVA_GSS_FAILURE))
    }
    pub(super) fn canonicalize_name(
        _gss: &GssState,
        _p_mech: i64,
        _p_name: i64,
    ) -> Result<i64, GssErrorInfo> {
        Err(GssErrorInfo::simple(JAVA_GSS_FAILURE))
    }
    pub(super) fn export_name(
        _gss: &GssState,
        _p_mech: i64,
        _p_name: i64,
    ) -> Result<Vec<u8>, GssErrorInfo> {
        Err(GssErrorInfo::simple(JAVA_GSS_FAILURE))
    }
    pub(super) fn display_name(
        _gss: &GssState,
        _p_mech: i64,
        p_name: i64,
    ) -> Result<(String, Option<Vec<u8>>), GssErrorInfo> {
        if p_name == 0 {
            return Err(GssErrorInfo::simple(JAVA_GSS_BAD_NAME));
        }
        Err(GssErrorInfo::simple(JAVA_GSS_FAILURE))
    }
    pub(super) fn acquire_cred(
        _gss: &GssState,
        _p_mech: i64,
        _p_name: i64,
        _lifetime: i32,
        _usage: i32,
    ) -> Result<i64, GssErrorInfo> {
        Err(GssErrorInfo::simple(JAVA_GSS_FAILURE))
    }
    #[expect(clippy::unnecessary_wraps, reason = "matches native module signature")]
    pub(super) fn release_cred(
        _gss: &GssState,
        _p_mech: i64,
        _p_cred: i64,
    ) -> Result<i64, GssErrorInfo> {
        Ok(0)
    }
    pub(super) fn get_cred_name(
        _gss: &GssState,
        _p_mech: i64,
        _p_cred: i64,
    ) -> Result<i64, GssErrorInfo> {
        Err(GssErrorInfo::simple(JAVA_GSS_FAILURE))
    }
    pub(super) fn get_cred_time(
        _gss: &GssState,
        _p_mech: i64,
        _p_cred: i64,
    ) -> Result<i32, GssErrorInfo> {
        Err(GssErrorInfo::simple(JAVA_GSS_FAILURE))
    }
    pub(super) fn get_cred_usage(
        _gss: &GssState,
        _p_mech: i64,
        _p_cred: i64,
    ) -> Result<i32, GssErrorInfo> {
        Err(GssErrorInfo::simple(JAVA_GSS_FAILURE))
    }
    pub(super) fn import_context(
        _gss: &GssState,
        _p_mech: i64,
        _token: &[u8],
    ) -> Result<Option<i64>, GssErrorInfo> {
        Err(GssErrorInfo::simple(JAVA_GSS_FAILURE))
    }
    #[expect(clippy::too_many_arguments)]
    pub(super) fn init_context(
        _gss: &GssState,
        _p_mech: i64,
        _p_cred: i64,
        _target_name: i64,
        _cb: Option<&ChannelBindingData>,
        _in_token: Option<&[u8]>,
        _p_context: i64,
        _req_flags: u32,
        _lifetime: i32,
    ) -> Result<InitContextOutcome, GssErrorInfo> {
        Err(GssErrorInfo::simple(JAVA_GSS_FAILURE))
    }
    pub(super) fn accept_context(
        _gss: &GssState,
        _p_mech: i64,
        _p_cred: i64,
        _cb: Option<&ChannelBindingData>,
        _in_token: &[u8],
        _p_context: i64,
    ) -> Result<AcceptContextOutcome, GssErrorInfo> {
        Err(GssErrorInfo::simple(JAVA_GSS_FAILURE))
    }
    pub(super) fn inquire_context(
        _gss: &GssState,
        _p_mech: i64,
        p_context: i64,
    ) -> Result<[i64; 6], GssErrorInfo> {
        if p_context == 0 {
            return Err(GssErrorInfo::simple(JAVA_GSS_NO_CONTEXT));
        }
        Err(GssErrorInfo::simple(JAVA_GSS_FAILURE))
    }
    pub(super) fn get_context_mech(
        _gss: &GssState,
        _p_mech: i64,
        p_context: i64,
    ) -> Result<Option<Vec<u8>>, GssErrorInfo> {
        if p_context == 0 {
            return Err(GssErrorInfo::simple(JAVA_GSS_NO_CONTEXT));
        }
        Err(GssErrorInfo::simple(JAVA_GSS_FAILURE))
    }
    pub(super) fn get_context_name(
        _gss: &GssState,
        _p_mech: i64,
        p_context: i64,
        _is_src: bool,
    ) -> Result<i64, GssErrorInfo> {
        if p_context == 0 {
            return Err(GssErrorInfo::simple(JAVA_GSS_NO_CONTEXT));
        }
        Err(GssErrorInfo::simple(JAVA_GSS_FAILURE))
    }
    pub(super) fn get_context_time(
        _gss: &GssState,
        _p_mech: i64,
        p_context: i64,
    ) -> Result<i32, GssErrorInfo> {
        if p_context == 0 {
            return Ok(0);
        }
        Err(GssErrorInfo::simple(JAVA_GSS_FAILURE))
    }
    #[expect(clippy::unnecessary_wraps, reason = "matches native module signature")]
    pub(super) fn delete_context(
        _gss: &GssState,
        _p_mech: i64,
        _p_context: i64,
    ) -> Result<i64, GssErrorInfo> {
        Ok(0)
    }
    pub(super) fn wrap_size_limit(
        _gss: &GssState,
        _p_mech: i64,
        p_context: i64,
        _conf_req: i32,
        _qop: i32,
        _out_size: i32,
    ) -> Result<i32, GssErrorInfo> {
        if p_context == 0 {
            return Err(GssErrorInfo::simple(JAVA_GSS_CONTEXT_EXPIRED));
        }
        Err(GssErrorInfo::simple(JAVA_GSS_FAILURE))
    }
    pub(super) fn export_context(
        _gss: &GssState,
        _p_mech: i64,
        p_context: i64,
    ) -> Result<Vec<u8>, GssErrorInfo> {
        if p_context == 0 {
            return Err(GssErrorInfo::simple(JAVA_GSS_NO_CONTEXT));
        }
        Err(GssErrorInfo::simple(JAVA_GSS_FAILURE))
    }
    pub(super) fn get_mic(
        _gss: &GssState,
        _p_mech: i64,
        p_context: i64,
        _qop: i32,
        _msg: &[u8],
    ) -> Result<Vec<u8>, GssErrorInfo> {
        if p_context == 0 {
            return Err(GssErrorInfo::simple(JAVA_GSS_CONTEXT_EXPIRED));
        }
        Err(GssErrorInfo::simple(JAVA_GSS_FAILURE))
    }
    pub(super) fn verify_mic(
        _gss: &GssState,
        _p_mech: i64,
        p_context: i64,
        _token: &[u8],
        _msg: &[u8],
    ) -> Result<VerifyMicOutcome, GssErrorInfo> {
        if p_context == 0 {
            return Err(GssErrorInfo::simple(JAVA_GSS_CONTEXT_EXPIRED));
        }
        Err(GssErrorInfo::simple(JAVA_GSS_FAILURE))
    }
    pub(super) fn wrap(
        _gss: &GssState,
        _p_mech: i64,
        p_context: i64,
        _msg: &[u8],
        _conf_req: bool,
        _qop_req: i32,
    ) -> Result<(Vec<u8>, bool), GssErrorInfo> {
        if p_context == 0 {
            return Err(GssErrorInfo::simple(JAVA_GSS_CONTEXT_EXPIRED));
        }
        Err(GssErrorInfo::simple(JAVA_GSS_FAILURE))
    }
    pub(super) fn unwrap(
        _gss: &GssState,
        _p_mech: i64,
        p_context: i64,
        _msg_token: &[u8],
    ) -> Result<UnwrapOutcome, GssErrorInfo> {
        if p_context == 0 {
            return Err(GssErrorInfo::simple(JAVA_GSS_CONTEXT_EXPIRED));
        }
        Err(GssErrorInfo::simple(JAVA_GSS_FAILURE))
    }
}

#[intrinsic_method(
    "sun/security/jgss/wrapper/GSSLibStub.acceptContext(JLorg/ietf/jgss/ChannelBinding;[BLsun/security/jgss/wrapper/NativeGSSContext;)[B",
    Any
)]
#[expect(clippy::too_many_lines)]
pub async fn accept_context<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let context = Value::Object(parameters.pop_reference()?);
    let in_token = Value::Object(parameters.pop_reference()?);
    let cb = Value::Object(parameters.pop_reference()?);
    let p_cred = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);

    if context.is_null() {
        return Err(throw_gss_exception(&thread, GssErrorInfo::simple(JAVA_GSS_NO_CONTEXT)).await);
    }
    let p_context = context.as_object_ref()?.value("pContext")?.as_i64()?;
    let cb_data = extract_channel_bindings(&thread, &cb).await?;
    let in_bytes = if in_token.is_null() {
        Vec::new()
    } else {
        signed_to_bytes(&in_token.as_byte_vec_ref()?)
    };

    let gss = state(thread.as_ref())?;
    let outcome =
        match ops::accept_context(&gss, p_mech, p_cred, cb_data.as_ref(), &in_bytes, p_context) {
            Ok(o) => o,
            Err(err) => return Err(throw_gss_exception(&thread, err).await),
        };

    if let Some(new_h) = outcome.new_context_handle {
        set_native_context(&thread, &context, new_h).await?;
    }

    if let Some(err) = outcome.error {
        return Err(throw_gss_exception(&thread, err).await);
    }

    let src_name_obj = if let Some(src_h) = outcome.src_name_handle {
        Some(
            thread
                .object(
                    "sun/security/jgss/wrapper/GSSNameElement",
                    "JLsun/security/jgss/wrapper/GSSLibStub;",
                    &[Value::Long(src_h), receiver.clone()],
                )
                .await?,
        )
    } else {
        None
    };

    let target_name_obj = if let Some(targ_h) = outcome.target_name_handle {
        Some(
            thread
                .object(
                    "sun/security/jgss/wrapper/GSSNameElement",
                    "JLsun/security/jgss/wrapper/GSSLibStub;",
                    &[Value::Long(targ_h), receiver],
                )
                .await?,
        )
    } else {
        None
    };

    let actual_mech_obj = if let Some(oid_body) = &outcome.actual_mech_oid {
        Some(new_java_oid(&thread, oid_body).await?)
    } else {
        None
    };

    let deleg_cred_obj = if let Some(deleg_h) = outcome.delegated_cred_handle {
        let src_arg = match &src_name_obj {
            Some(s) => s.clone(),
            None => context.as_object_ref()?.value("srcName")?,
        };
        let mech_arg = match &actual_mech_obj {
            Some(m) => m.clone(),
            None => Value::Object(None),
        };
        Some(
            thread
                .object(
                    "sun/security/jgss/wrapper/GSSCredElement",
                    "JLsun/security/jgss/wrapper/GSSNameElement;Lorg/ietf/jgss/Oid;",
                    &[Value::Long(deleg_h), src_arg, mech_arg],
                )
                .await?,
        )
    } else {
        None
    };

    {
        let mut obj = context.as_object_mut()?;
        obj.set_value("flags", Value::Int(outcome.flags.cast_signed()))?;
        if let Some(target_val) = target_name_obj {
            obj.set_value("targetName", target_val)?;
        }
        if let Some(src_val) = src_name_obj {
            obj.set_value("srcName", src_val)?;
        }
        if outcome.established {
            obj.set_value("isEstablished", Value::from(true))?;
            obj.set_value("lifetime", Value::Int(outcome.lifetime))?;
            if let Some(mech_val) = actual_mech_obj {
                obj.set_value("actualMech", mech_val)?;
            }
            if let Some(deleg_val) = deleg_cred_obj {
                obj.set_value("delegatedCred", deleg_val)?;
            }
        }
    }

    match outcome.out_token {
        Some(bytes) => Ok(Some(new_byte_array(&thread, &bytes).await?)),
        None => Ok(Some(Value::Object(None))),
    }
}

#[intrinsic_method("sun/security/jgss/wrapper/GSSLibStub.acquireCred(JII)J", Any)]
pub async fn acquire_cred<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let usage = parameters.pop_int()?;
    let lifetime = parameters.pop_int()?;
    let p_name = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    let gss = state(thread.as_ref())?;
    match ops::acquire_cred(&gss, p_mech, p_name, lifetime, usage) {
        Ok(handle) => Ok(Some(Value::Long(handle))),
        Err(err) => Err(throw_gss_exception(&thread, err).await),
    }
}

#[intrinsic_method("sun/security/jgss/wrapper/GSSLibStub.canonicalizeName(J)J", Any)]
pub async fn canonicalize_name<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let p_name = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    let gss = state(thread.as_ref())?;
    match ops::canonicalize_name(&gss, p_mech, p_name) {
        Ok(handle) => Ok(Some(Value::Long(handle))),
        Err(err) => Err(throw_gss_exception(&thread, err).await),
    }
}

#[intrinsic_method("sun/security/jgss/wrapper/GSSLibStub.compareName(JJ)Z", Any)]
pub async fn compare_name<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let p_name2 = parameters.pop_long()?;
    let p_name1 = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    let gss = state(thread.as_ref())?;
    match ops::compare_name(&gss, p_mech, p_name1, p_name2) {
        Ok(equal) => Ok(Some(Value::from(equal))),
        Err(err) => Err(throw_gss_exception(&thread, err).await),
    }
}

#[intrinsic_method("sun/security/jgss/wrapper/GSSLibStub.deleteContext(J)J", Any)]
pub async fn delete_context<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let p_context = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    let gss = state(thread.as_ref())?;
    match ops::delete_context(&gss, p_mech, p_context) {
        Ok(remaining) => Ok(Some(Value::Long(remaining))),
        Err(err) => Err(throw_gss_exception(&thread, err).await),
    }
}

#[intrinsic_method(
    "sun/security/jgss/wrapper/GSSLibStub.displayName(J)[Ljava/lang/Object;",
    Any
)]
pub async fn display_name<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let p_name = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    let gss = state(thread.as_ref())?;
    let (name_str, type_oid) = match ops::display_name(&gss, p_mech, p_name) {
        Ok(res) => res,
        Err(err) => return Err(throw_gss_exception(&thread, err).await),
    };
    let str_val = name_str.to_object(&thread).await?;
    let oid_val = match type_oid {
        Some(body) => new_java_oid(&thread, &body).await?,
        None => Value::Object(None),
    };
    let arr_class = thread.class("[Ljava/lang/Object;").await?;
    let reference = Reference::try_from((arr_class, vec![str_val, oid_val]))?;
    let vm = thread.vm()?;
    Ok(Some(
        Value::try_new_object_async(vm.garbage_collector(), reference).await?,
    ))
}

#[intrinsic_method("sun/security/jgss/wrapper/GSSLibStub.exportContext(J)[B", Any)]
pub async fn export_context<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let p_context = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    let gss = state(thread.as_ref())?;
    match ops::export_context(&gss, p_mech, p_context) {
        Ok(bytes) => Ok(Some(new_byte_array(&thread, &bytes).await?)),
        Err(err) => Err(throw_gss_exception(&thread, err).await),
    }
}

#[intrinsic_method("sun/security/jgss/wrapper/GSSLibStub.exportName(J)[B", Any)]
pub async fn export_name<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let p_name = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    let gss = state(thread.as_ref())?;
    match ops::export_name(&gss, p_mech, p_name) {
        Ok(bytes) => Ok(Some(new_byte_array(&thread, &bytes).await?)),
        Err(err) => Err(throw_gss_exception(&thread, err).await),
    }
}

#[intrinsic_method(
    "sun/security/jgss/wrapper/GSSLibStub.getContextMech(J)Lorg/ietf/jgss/Oid;",
    Any
)]
pub async fn get_context_mech<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let p_context = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    let gss = state(thread.as_ref())?;
    match ops::get_context_mech(&gss, p_mech, p_context) {
        Ok(Some(oid)) => Ok(Some(new_java_oid(&thread, &oid).await?)),
        Ok(None) => Ok(Some(Value::Object(None))),
        Err(err) => Err(throw_gss_exception(&thread, err).await),
    }
}

#[intrinsic_method("sun/security/jgss/wrapper/GSSLibStub.getContextName(JZ)J", Any)]
pub async fn get_context_name<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let is_src = parameters.pop_bool()?;
    let p_context = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    let gss = state(thread.as_ref())?;
    match ops::get_context_name(&gss, p_mech, p_context, is_src) {
        Ok(handle) => Ok(Some(Value::Long(handle))),
        Err(err) => Err(throw_gss_exception(&thread, err).await),
    }
}

#[intrinsic_method("sun/security/jgss/wrapper/GSSLibStub.getContextTime(J)I", Any)]
pub async fn get_context_time<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let p_context = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    let gss = state(thread.as_ref())?;
    match ops::get_context_time(&gss, p_mech, p_context) {
        Ok(time) => Ok(Some(Value::Int(time))),
        Err(err) => Err(throw_gss_exception(&thread, err).await),
    }
}

#[intrinsic_method("sun/security/jgss/wrapper/GSSLibStub.getCredName(J)J", Any)]
pub async fn get_cred_name<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let p_cred = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    let gss = state(thread.as_ref())?;
    match ops::get_cred_name(&gss, p_mech, p_cred) {
        Ok(handle) => Ok(Some(Value::Long(handle))),
        Err(err) => Err(throw_gss_exception(&thread, err).await),
    }
}

#[intrinsic_method("sun/security/jgss/wrapper/GSSLibStub.getCredTime(J)I", Any)]
pub async fn get_cred_time<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let p_cred = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    let gss = state(thread.as_ref())?;
    match ops::get_cred_time(&gss, p_mech, p_cred) {
        Ok(time) => Ok(Some(Value::Int(time))),
        Err(err) => Err(throw_gss_exception(&thread, err).await),
    }
}

#[intrinsic_method("sun/security/jgss/wrapper/GSSLibStub.getCredUsage(J)I", Any)]
pub async fn get_cred_usage<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let p_cred = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    let gss = state(thread.as_ref())?;
    match ops::get_cred_usage(&gss, p_mech, p_cred) {
        Ok(usage) => Ok(Some(Value::Int(usage))),
        Err(err) => Err(throw_gss_exception(&thread, err).await),
    }
}

#[intrinsic_method("sun/security/jgss/wrapper/GSSLibStub.getMechPtr([B)J", Any)]
pub async fn get_mech_ptr<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let oid_der_encoding = Value::Object(parameters.pop_reference()?);
    if oid_der_encoding.is_null() {
        return Err(throw_gss_exception(&thread, GssErrorInfo::simple(JAVA_GSS_BAD_MECH)).await);
    }
    let der = signed_to_bytes(&oid_der_encoding.as_byte_vec_ref()?);
    let Some(body) = der_to_gss_oid_bytes(&der) else {
        return Err(throw_gss_exception(&thread, GssErrorInfo::simple(JAVA_GSS_BAD_MECH)).await);
    };
    let gss = state(thread.as_ref())?;
    match ops::get_mech_ptr(&gss, body) {
        Ok(handle) => Ok(Some(Value::Long(handle))),
        Err(err) => Err(throw_gss_exception(&thread, err).await),
    }
}

#[intrinsic_method("sun/security/jgss/wrapper/GSSLibStub.getMic(JI[B)[B", Any)]
pub async fn get_mic<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let msg = Value::Object(parameters.pop_reference()?);
    let qop = parameters.pop_int()?;
    let p_context = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    if msg.is_null() {
        return Err(throw_gss_exception(&thread, GssErrorInfo::simple(JAVA_GSS_FAILURE)).await);
    }
    let msg_bytes = signed_to_bytes(&msg.as_byte_vec_ref()?);
    let gss = state(thread.as_ref())?;
    match ops::get_mic(&gss, p_mech, p_context, qop, &msg_bytes) {
        Ok(tok) => Ok(Some(new_byte_array(&thread, &tok).await?)),
        Err(err) => Err(throw_gss_exception(&thread, err).await),
    }
}

#[intrinsic_method(
    "sun/security/jgss/wrapper/GSSLibStub.importContext([B)Lsun/security/jgss/wrapper/NativeGSSContext;",
    Any
)]
pub async fn import_context<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let inter_proc_token = Value::Object(parameters.pop_reference()?);
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    if inter_proc_token.is_null() {
        return Err(throw_gss_exception(&thread, GssErrorInfo::simple(JAVA_GSS_FAILURE)).await);
    }
    let tok_bytes = signed_to_bytes(&inter_proc_token.as_byte_vec_ref()?);
    let gss = state(thread.as_ref())?;
    match ops::import_context(&gss, p_mech, &tok_bytes) {
        Ok(Some(handle)) => {
            let ctx = thread
                .object(
                    "sun/security/jgss/wrapper/NativeGSSContext",
                    "JLsun/security/jgss/wrapper/GSSLibStub;",
                    &[Value::Long(handle), receiver],
                )
                .await?;
            Ok(Some(ctx))
        }
        Ok(None) => Ok(Some(Value::Object(None))),
        Err(err) => Err(throw_gss_exception(&thread, err).await),
    }
}

#[intrinsic_method(
    "sun/security/jgss/wrapper/GSSLibStub.importName([BLorg/ietf/jgss/Oid;)J",
    Any
)]
pub async fn import_name<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let type_oid_val = Value::Object(parameters.pop_reference()?);
    let name_val = Value::Object(parameters.pop_reference()?);
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    if name_val.is_null() {
        return Err(throw_gss_exception(&thread, GssErrorInfo::simple(JAVA_GSS_BAD_NAME)).await);
    }
    let name_bytes = signed_to_bytes(&name_val.as_byte_vec_ref()?);
    let type_body = read_oid_body(&thread, &type_oid_val).await?;
    let gss = state(thread.as_ref())?;
    match ops::import_name(&gss, p_mech, &name_bytes, type_body.as_deref()) {
        Ok(handle) => Ok(Some(Value::Long(handle))),
        Err(err) => Err(throw_gss_exception(&thread, err).await),
    }
}

#[intrinsic_method(
    "sun/security/jgss/wrapper/GSSLibStub.indicateMechs()[Lorg/ietf/jgss/Oid;",
    Any
)]
pub async fn indicate_mechs<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let gss = state(thread.as_ref())?;
    let Some(oids) = ops::indicate_mechs(&gss) else {
        return Ok(Some(Value::Object(None)));
    };
    Ok(Some(new_java_oid_array(&thread, &oids).await?))
}

#[intrinsic_method("sun/security/jgss/wrapper/GSSLibStub.init(Ljava/lang/String;Z)Z", Any)]
pub fn init<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let debug = parameters.pop_bool()?;
    let lib_name = Value::Object(parameters.pop_reference()?);
    if lib_name.is_null() {
        return Ok(Some(Value::from(false)));
    }
    let name_str = lib_name.as_string()?;
    if name_str.is_empty() {
        return Ok(Some(Value::from(false)));
    }
    let gss = state(thread.as_ref())?;
    let loaded = ops::init_library(&gss, &name_str, debug);
    Ok(Some(Value::from(loaded)))
}

#[intrinsic_method(
    "sun/security/jgss/wrapper/GSSLibStub.initContext(JJLorg/ietf/jgss/ChannelBinding;[BLsun/security/jgss/wrapper/NativeGSSContext;)[B",
    Any
)]
pub async fn init_context<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let context = Value::Object(parameters.pop_reference()?);
    let in_token = Value::Object(parameters.pop_reference()?);
    let cb = Value::Object(parameters.pop_reference()?);
    let target_name = parameters.pop_long()?;
    let p_cred = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);

    if context.is_null() {
        return Err(throw_gss_exception(&thread, GssErrorInfo::simple(JAVA_GSS_NO_CONTEXT)).await);
    }
    let (p_context, req_flags, lifetime) = {
        let obj = context.as_object_ref()?;
        (
            obj.value("pContext")?.as_i64()?,
            obj.value("flags")?.as_i32()?.cast_unsigned(),
            obj.value("lifetime")?.as_i32()?,
        )
    };
    let cb_data = extract_channel_bindings(&thread, &cb).await?;
    let in_bytes = if in_token.is_null() {
        None
    } else {
        Some(signed_to_bytes(&in_token.as_byte_vec_ref()?))
    };

    let gss = state(thread.as_ref())?;
    let outcome = match ops::init_context(
        &gss,
        p_mech,
        p_cred,
        target_name,
        cb_data.as_ref(),
        in_bytes.as_deref(),
        p_context,
        req_flags,
        lifetime,
    ) {
        Ok(o) => o,
        Err(err) => return Err(throw_gss_exception(&thread, err).await),
    };

    if let Some(new_h) = outcome.new_context_handle {
        set_native_context(&thread, &context, new_h).await?;
    }
    if let Some(err) = outcome.error {
        return Err(throw_gss_exception(&thread, err).await);
    }

    {
        let mut obj = context.as_object_mut()?;
        obj.set_value("flags", Value::Int(outcome.flags.cast_signed()))?;
        if outcome.established {
            obj.set_value("lifetime", Value::Int(outcome.lifetime))?;
            obj.set_value("isEstablished", Value::from(true))?;
        }
    }

    match outcome.out_token {
        Some(bytes) => Ok(Some(new_byte_array(&thread, &bytes).await?)),
        None => Ok(Some(Value::Object(None))),
    }
}

#[intrinsic_method("sun/security/jgss/wrapper/GSSLibStub.inquireContext(J)[J", Any)]
pub async fn inquire_context<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let p_context = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    let gss = state(thread.as_ref())?;
    match ops::inquire_context(&gss, p_mech, p_context) {
        Ok(info) => {
            let vm = thread.vm()?;
            Ok(Some(
                Value::try_new_object_async(vm.garbage_collector(), Reference::from(info.to_vec()))
                    .await?,
            ))
        }
        Err(err) => Err(throw_gss_exception(&thread, err).await),
    }
}

#[intrinsic_method(
    "sun/security/jgss/wrapper/GSSLibStub.inquireNamesForMech()[Lorg/ietf/jgss/Oid;",
    Any
)]
pub async fn inquire_names_for_mech<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    let gss = state(thread.as_ref())?;
    match ops::inquire_names_for_mech(&gss, p_mech) {
        Ok(oids) => Ok(Some(new_java_oid_array(&thread, &oids).await?)),
        Err(err) => Err(throw_gss_exception(&thread, err).await),
    }
}

#[intrinsic_method("sun/security/jgss/wrapper/GSSLibStub.releaseCred(J)J", Any)]
pub async fn release_cred<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let p_cred = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    let gss = state(thread.as_ref())?;
    match ops::release_cred(&gss, p_mech, p_cred) {
        Ok(remaining) => Ok(Some(Value::Long(remaining))),
        Err(err) => Err(throw_gss_exception(&thread, err).await),
    }
}

#[intrinsic_method("sun/security/jgss/wrapper/GSSLibStub.releaseName(J)V", Any)]
pub async fn release_name<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let p_name = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    let gss = state(thread.as_ref())?;
    match ops::release_name(&gss, p_mech, p_name) {
        Ok(()) => Ok(None),
        Err(err) => Err(throw_gss_exception(&thread, err).await),
    }
}

#[intrinsic_method(
    "sun/security/jgss/wrapper/GSSLibStub.unwrap(J[BLorg/ietf/jgss/MessageProp;)[B",
    Any
)]
pub async fn unwrap<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let prop = Value::Object(parameters.pop_reference()?);
    let msg_token = Value::Object(parameters.pop_reference()?);
    let p_context = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    if msg_token.is_null() {
        return Err(throw_gss_exception(&thread, GssErrorInfo::simple(JAVA_GSS_FAILURE)).await);
    }
    let tok_bytes = signed_to_bytes(&msg_token.as_byte_vec_ref()?);
    let gss = state(thread.as_ref())?;
    let outcome = match ops::unwrap(&gss, p_mech, p_context, &tok_bytes) {
        Ok(o) => o,
        Err(err) => return Err(throw_gss_exception(&thread, err).await),
    };
    if !prop.is_null() {
        let prop_class = thread.class("org/ietf/jgss/MessageProp").await?;
        let set_priv = prop_class.try_get_method("setPrivacy", "(Z)V")?;
        let set_qop = prop_class.try_get_method("setQOP", "(I)V")?;
        let _ = thread
            .execute(
                &prop_class,
                &set_priv,
                &[prop.clone(), Value::from(outcome.conf_state)],
            )
            .await?;
        let _ = thread
            .execute(
                &prop_class,
                &set_qop,
                &[prop.clone(), Value::Int(outcome.qop)],
            )
            .await?;
        apply_supplementary_prop(
            &thread,
            &prop,
            outcome.supp_bits,
            outcome.minor,
            outcome.minor_msg,
        )
        .await?;
    }
    Ok(Some(new_byte_array(&thread, &outcome.plain).await?))
}

#[intrinsic_method(
    "sun/security/jgss/wrapper/GSSLibStub.verifyMic(J[B[BLorg/ietf/jgss/MessageProp;)V",
    Any
)]
pub async fn verify_mic<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let prop = Value::Object(parameters.pop_reference()?);
    let msg = Value::Object(parameters.pop_reference()?);
    let token = Value::Object(parameters.pop_reference()?);
    let p_context = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    if token.is_null() || msg.is_null() {
        return Err(throw_gss_exception(&thread, GssErrorInfo::simple(JAVA_GSS_FAILURE)).await);
    }
    let tok_bytes = signed_to_bytes(&token.as_byte_vec_ref()?);
    let msg_bytes = signed_to_bytes(&msg.as_byte_vec_ref()?);
    let gss = state(thread.as_ref())?;
    let outcome = match ops::verify_mic(&gss, p_mech, p_context, &tok_bytes, &msg_bytes) {
        Ok(o) => o,
        Err(err) => return Err(throw_gss_exception(&thread, err).await),
    };
    if !prop.is_null() {
        let prop_class = thread.class("org/ietf/jgss/MessageProp").await?;
        let set_qop = prop_class.try_get_method("setQOP", "(I)V")?;
        let _ = thread
            .execute(
                &prop_class,
                &set_qop,
                &[prop.clone(), Value::Int(outcome.qop)],
            )
            .await?;
        apply_supplementary_prop(
            &thread,
            &prop,
            outcome.supp_bits,
            outcome.minor,
            outcome.minor_msg,
        )
        .await?;
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/security/jgss/wrapper/GSSLibStub.wrap(J[BLorg/ietf/jgss/MessageProp;)[B",
    Any
)]
pub async fn wrap<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let prop = Value::Object(parameters.pop_reference()?);
    let msg = Value::Object(parameters.pop_reference()?);
    let p_context = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    if msg.is_null() {
        return Err(throw_gss_exception(&thread, GssErrorInfo::simple(JAVA_GSS_FAILURE)).await);
    }
    let (conf_req, qop_req) = if prop.is_null() {
        (false, 0)
    } else {
        let prop_class = thread.class("org/ietf/jgss/MessageProp").await?;
        let get_priv = prop_class.try_get_method("getPrivacy", "()Z")?;
        let get_qop = prop_class.try_get_method("getQOP", "()I")?;
        let priv_v = thread
            .execute(&prop_class, &get_priv, std::slice::from_ref(&prop))
            .await?
            .map_or(Ok(false), |v| v.as_bool())?;
        let qop_v = thread
            .execute(&prop_class, &get_qop, std::slice::from_ref(&prop))
            .await?
            .map_or(Ok(0), |v| v.as_i32())?;
        (priv_v, qop_v)
    };
    let msg_bytes = signed_to_bytes(&msg.as_byte_vec_ref()?);
    let gss = state(thread.as_ref())?;
    let (wrapped, conf_state) =
        match ops::wrap(&gss, p_mech, p_context, &msg_bytes, conf_req, qop_req) {
            Ok(res) => res,
            Err(err) => return Err(throw_gss_exception(&thread, err).await),
        };
    if !prop.is_null() {
        let prop_class = thread.class("org/ietf/jgss/MessageProp").await?;
        let set_priv = prop_class.try_get_method("setPrivacy", "(Z)V")?;
        let _ = thread
            .execute(&prop_class, &set_priv, &[prop, Value::from(conf_state)])
            .await?;
    }
    Ok(Some(new_byte_array(&thread, &wrapped).await?))
}

#[intrinsic_method("sun/security/jgss/wrapper/GSSLibStub.wrapSizeLimit(JIII)I", Any)]
pub async fn wrap_size_limit<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let out_size = parameters.pop_int()?;
    let qop = parameters.pop_int()?;
    let flags = parameters.pop_int()?;
    let p_context = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    let gss = state(thread.as_ref())?;
    match ops::wrap_size_limit(&gss, p_mech, p_context, flags, qop, out_size) {
        Ok(limit) => Ok(Some(Value::Int(limit))),
        Err(err) => Err(throw_gss_exception(&thread, err).await),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
