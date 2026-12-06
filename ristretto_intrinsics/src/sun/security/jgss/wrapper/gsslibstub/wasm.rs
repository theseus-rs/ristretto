use super::{AcceptContextOutcome, InitContextOutcome, UnwrapOutcome, VerifyMicOutcome};
use crate::sun::security::jgss::wrapper::ffi::{
    ChannelBindingData, GssErrorInfo, GssState, JAVA_GSS_BAD_MECH, JAVA_GSS_BAD_NAME,
    JAVA_GSS_CONTEXT_EXPIRED, JAVA_GSS_FAILURE, JAVA_GSS_NO_CONTEXT,
};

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
