#![expect(
    unsafe_code,
    reason = "Native GSS-API invokes RFC 2744 C functions through loaded function pointers"
)]

use super::super::{AcceptContextOutcome, InitContextOutcome};
use super::oid_desc_from_slice;
use crate::sun::security::jgss::wrapper::ffi::native::GssLibrary;
use crate::sun::security::jgss::wrapper::ffi::{
    ChannelBindingData, GSS_C_DELEG_FLAG, GSS_C_ROUTINE_ERROR_MASK, GSS_S_COMPLETE,
    GSS_S_CONTEXT_EXPIRED, GSS_S_CONTINUE_NEEDED, GssBufferDesc, GssCredIdT, GssCtxIdT,
    GssErrorInfo, GssNameT, GssOidDesc, GssState, JAVA_GSS_BAD_MECH, JAVA_GSS_BAD_NAME,
    JAVA_GSS_CONTEXT_EXPIRED, JAVA_GSS_FAILURE, JAVA_GSS_NO_CONTEXT, OmUint32, RawGssPtr,
    get_gss_time, get_java_time, is_gss_error,
};
use std::ffi::c_int;
use std::ptr;

pub(crate) fn import_context(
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
        let del_major =
            unsafe { (lib.delete_sec_context)(&raw mut del_minor, &raw mut ctx, ptr::null_mut()) };
        lib.check_status(del_major, del_minor, Some(&mech_bytes))?;
        return Ok(None);
    }

    let handle = gss.alloc_handle();
    inner.contexts.insert(handle, RawGssPtr(ctx));
    Ok(Some(handle))
}

#[expect(clippy::too_many_arguments)]
pub(crate) fn init_context(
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
pub(crate) fn accept_context(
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

pub(crate) fn inquire_context(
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

pub(crate) fn get_context_mech(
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

pub(crate) fn get_context_name(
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

pub(crate) fn get_context_time(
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

pub(crate) fn delete_context(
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

pub(crate) fn wrap_size_limit(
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

pub(crate) fn export_context(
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
    let major = unsafe { (lib.export_sec_context)(&raw mut minor, &raw mut raw.0, &raw mut buf) };
    let bytes = lib.copy_and_release_buffer(&mut buf);
    let status = lib.check_status(major, minor, mech_bytes.as_deref());
    if !raw.0.is_null() {
        inner.contexts.insert(p_context, raw);
    }
    status?;
    Ok(bytes)
}
