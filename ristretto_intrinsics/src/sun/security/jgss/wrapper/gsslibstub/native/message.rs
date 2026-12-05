#![expect(
    unsafe_code,
    reason = "Native GSS-API invokes RFC 2744 C functions through loaded function pointers"
)]

use super::super::{UnwrapOutcome, VerifyMicOutcome};
use crate::sun::security::jgss::wrapper::ffi::{
    GSS_C_CALLING_ERROR_MASK, GSS_C_ROUTINE_ERROR_MASK, GSS_C_SUPPLEMENTARY_MASK, GssBufferDesc,
    GssErrorInfo, GssState, JAVA_GSS_CONTEXT_EXPIRED, JAVA_GSS_FAILURE, OmUint32,
};
use std::ffi::c_int;

pub(crate) fn get_mic(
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

pub(crate) fn verify_mic(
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

pub(crate) fn wrap(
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

pub(crate) fn unwrap(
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
