//! Pure-Rust zero-dependency PKCS#11 Cryptoki v2.40 + v3.0 software token `cdylib` fixture.
//!
//! Compiled once during integration testing via `rustc --crate-type=cdylib` to exercise
//! `SunPKCS11` end-to-end across all platforms without external SoftHSM/OpenSC installations.

#![allow(
    clippy::all,
    clippy::pedantic,
    clippy::nursery,
    clippy::restriction,
    dead_code,
    unused_variables
)]

#[path = "mock_pkcs11/crypto_asym.rs"]
mod crypto_asym;
#[path = "mock_pkcs11/crypto_ops.rs"]
mod crypto_ops;
#[path = "mock_pkcs11/crypto_sym.rs"]
mod crypto_sym;
#[path = "mock_pkcs11/session_objects.rs"]
mod session_objects;

use crypto_ops::{
    c_decrypt, c_decrypt_final, c_decrypt_init, c_decrypt_update, c_digest, c_digest_final,
    c_digest_init, c_digest_key, c_digest_update, c_encrypt, c_encrypt_final, c_encrypt_init,
    c_encrypt_update, c_generate_key, c_generate_key_pair, c_generate_random, c_seed_random,
    c_sign, c_sign_final, c_sign_init, c_sign_update, c_unwrap_key, c_verify, c_verify_final,
    c_verify_init, c_verify_update, c_wrap_key,
};
use session_objects::{
    c_close_all_sessions, c_close_session, c_copy_object, c_create_object, c_destroy_object,
    c_finalize, c_find_objects, c_find_objects_final, c_find_objects_init, c_get_attribute_value,
    c_get_info, c_get_mechanism_info, c_get_mechanism_list, c_get_operation_state,
    c_get_session_info, c_get_slot_info, c_get_slot_list, c_get_token_info, c_initialize, c_login,
    c_logout, c_open_session, c_session_cancel, c_set_attribute_value, c_set_operation_state,
};
use std::ffi::{c_ulong, c_void};

type CkByte = u8;
type CkChar = u8;
type CkUtf8Char = u8;
type CkBbool = u8;
type CkUlong = c_ulong;
type CkRv = CkUlong;
type CkFlags = CkUlong;
type CkSlotId = CkUlong;
type CkSessionHandle = CkUlong;
type CkObjectHandle = CkUlong;
type CkMechanismType = CkUlong;
type CkAttributeType = CkUlong;
type CkUserType = CkUlong;
type CkState = CkUlong;

const CK_UNAVAILABLE_INFORMATION: CkUlong = CkUlong::MAX;

// Return codes
const CKR_OK: CkRv = 0x0000_0000;
const CKR_ARGUMENTS_BAD: CkRv = 0x0000_0007;
const CKR_ATTRIBUTE_SENSITIVE: CkRv = 0x0000_0011;
const CKR_ATTRIBUTE_TYPE_INVALID: CkRv = 0x0000_0012;
const CKR_DATA_LEN_RANGE: CkRv = 0x0000_0021;
const CKR_ENCRYPTED_DATA_INVALID: CkRv = 0x0000_0040;
const CKR_KEY_HANDLE_INVALID: CkRv = 0x0000_0060;
const CKR_MECHANISM_INVALID: CkRv = 0x0000_0070;
const CKR_MECHANISM_PARAM_INVALID: CkRv = 0x0000_0071;
const CKR_OBJECT_HANDLE_INVALID: CkRv = 0x0000_0082;
const CKR_OPERATION_NOT_INITIALIZED: CkRv = 0x0000_0091;
const CKR_PIN_INCORRECT: CkRv = 0x0000_00A0;
const CKR_SESSION_HANDLE_INVALID: CkRv = 0x0000_00B3;
const CKR_SIGNATURE_INVALID: CkRv = 0x0000_00C0;
const CKR_SLOT_ID_INVALID: CkRv = 0x0000_0003;
const CKR_BUFFER_TOO_SMALL: CkRv = 0x0000_0150;
const CKR_CRYPTOKI_NOT_INITIALIZED: CkRv = 0x0000_0190;
const CKR_CRYPTOKI_ALREADY_INITIALIZED: CkRv = 0x0000_0191;
const CKR_FUNCTION_NOT_SUPPORTED: CkRv = 0x0000_0054;

// Flags
const CKF_TOKEN_PRESENT: CkFlags = 0x0000_0001;
const CKF_RNG: CkFlags = 0x0000_0001;
const CKF_LOGIN_REQUIRED: CkFlags = 0x0000_0004;
const CKF_USER_PIN_INITIALIZED: CkFlags = 0x0000_0008;
const CKF_TOKEN_INITIALIZED: CkFlags = 0x0000_0400;
const CKF_RW_SESSION: CkFlags = 0x0000_0002;
const CKF_SERIAL_SESSION: CkFlags = 0x0000_0004;

const CKF_ENCRYPT: CkFlags = 0x0000_0100;
const CKF_DECRYPT: CkFlags = 0x0000_0200;
const CKF_DIGEST: CkFlags = 0x0000_0400;
const CKF_SIGN: CkFlags = 0x0000_0800;
const CKF_VERIFY: CkFlags = 0x0000_2000;
const CKF_GENERATE: CkFlags = 0x0000_8000;
const CKF_GENERATE_KEY_PAIR: CkFlags = 0x0001_0000;
const CKF_WRAP: CkFlags = 0x0002_0000;
const CKF_UNWRAP: CkFlags = 0x0004_0000;
const CKF_EC_F_P: CkFlags = 0x0010_0000;
const CKF_EC_NAMEDCURVE: CkFlags = 0x0080_0000;
const CKF_EC_UNCOMPRESS: CkFlags = 0x0100_0000;

const CKS_RO_PUBLIC_SESSION: CkState = 0;
const CKS_RO_USER_FUNCTIONS: CkState = 1;
const CKS_RW_PUBLIC_SESSION: CkState = 2;
const CKS_RW_USER_FUNCTIONS: CkState = 3;

// Object classes & key types
const CKO_PUBLIC_KEY: CkUlong = 0x0000_0002;
const CKO_PRIVATE_KEY: CkUlong = 0x0000_0003;
const CKO_SECRET_KEY: CkUlong = 0x0000_0004;

const CKK_RSA: CkUlong = 0x0000_0000;
const CKK_EC: CkUlong = 0x0000_0003;
const CKK_GENERIC_SECRET: CkUlong = 0x0000_0010;
const CKK_AES: CkUlong = 0x0000_001F;
const CKK_SHA256_HMAC: CkUlong = 0x0000_002B;

// Attributes
const CKA_CLASS: CkAttributeType = 0x0000_0000;
const CKA_TOKEN: CkAttributeType = 0x0000_0001;
const CKA_PRIVATE: CkAttributeType = 0x0000_0002;
const CKA_LABEL: CkAttributeType = 0x0000_0003;
const CKA_VALUE: CkAttributeType = 0x0000_0011;
const CKA_KEY_TYPE: CkAttributeType = 0x0000_0100;
const CKA_ID: CkAttributeType = 0x0000_0102;
const CKA_SENSITIVE: CkAttributeType = 0x0000_0103;
const CKA_ENCRYPT: CkAttributeType = 0x0000_0104;
const CKA_DECRYPT: CkAttributeType = 0x0000_0105;
const CKA_WRAP: CkAttributeType = 0x0000_0106;
const CKA_UNWRAP: CkAttributeType = 0x0000_0107;
const CKA_SIGN: CkAttributeType = 0x0000_0108;
const CKA_VERIFY: CkAttributeType = 0x0000_010A;
const CKA_DERIVE: CkAttributeType = 0x0000_010C;
const CKA_MODULUS: CkAttributeType = 0x0000_0120;
const CKA_MODULUS_BITS: CkAttributeType = 0x0000_0121;
const CKA_PUBLIC_EXPONENT: CkAttributeType = 0x0000_0122;
const CKA_PRIVATE_EXPONENT: CkAttributeType = 0x0000_0123;
const CKA_PRIME_1: CkAttributeType = 0x0000_0124;
const CKA_PRIME_2: CkAttributeType = 0x0000_0125;
const CKA_EXPONENT_1: CkAttributeType = 0x0000_0126;
const CKA_EXPONENT_2: CkAttributeType = 0x0000_0127;
const CKA_COEFFICIENT: CkAttributeType = 0x0000_0128;
const CKA_VALUE_LEN: CkAttributeType = 0x0000_0161;
const CKA_EXTRACTABLE: CkAttributeType = 0x0000_0162;
const CKA_LOCAL: CkAttributeType = 0x0000_0163;
const CKA_NEVER_EXTRACTABLE: CkAttributeType = 0x0000_0164;
const CKA_ALWAYS_SENSITIVE: CkAttributeType = 0x0000_0165;
const CKA_MODIFIABLE: CkAttributeType = 0x0000_0170;
const CKA_EC_PARAMS: CkAttributeType = 0x0000_0180;
const CKA_EC_POINT: CkAttributeType = 0x0000_0181;

// Mechanisms
const CKM_RSA_PKCS_KEY_PAIR_GEN: CkMechanismType = 0x0000_0000;
const CKM_RSA_PKCS: CkMechanismType = 0x0000_0001;
const CKM_SHA256_RSA_PKCS: CkMechanismType = 0x0000_0040;
const CKM_SHA256: CkMechanismType = 0x0000_0250;
const CKM_SHA256_HMAC: CkMechanismType = 0x0000_0251;
const CKM_EC_KEY_PAIR_GEN: CkMechanismType = 0x0000_1040;
const CKM_ECDSA: CkMechanismType = 0x0000_1041;
const CKM_ECDSA_SHA256: CkMechanismType = 0x0000_1044;
const CKM_AES_KEY_GEN: CkMechanismType = 0x0000_1080;
const CKM_AES_CBC: CkMechanismType = 0x0000_1082;
const CKM_AES_CBC_PAD: CkMechanismType = 0x0000_1085;
const CKM_AES_GCM: CkMechanismType = 0x0000_1087;

const SUPPORTED_MECHS: &[CkMechanismType] = &[
    CKM_RSA_PKCS_KEY_PAIR_GEN,
    CKM_RSA_PKCS,
    CKM_SHA256_RSA_PKCS,
    CKM_SHA256,
    CKM_SHA256_HMAC,
    CKM_EC_KEY_PAIR_GEN,
    CKM_ECDSA,
    CKM_ECDSA_SHA256,
    CKM_AES_KEY_GEN,
    CKM_AES_CBC,
    CKM_AES_CBC_PAD,
    CKM_AES_GCM,
];

// Structs matching PKCS#11 ABI (packed(1) on Windows, natural alignment on Unix)
#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy)]
pub struct CkVersion {
    major: CkByte,
    minor: CkByte,
}

#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy)]
pub struct CkInfo {
    cryptoki_version: CkVersion,
    manufacturer_id: [CkUtf8Char; 32],
    flags: CkFlags,
    library_description: [CkUtf8Char; 32],
    library_version: CkVersion,
}

#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy)]
pub struct CkSlotInfo {
    slot_description: [CkUtf8Char; 64],
    manufacturer_id: [CkUtf8Char; 32],
    flags: CkFlags,
    hardware_version: CkVersion,
    firmware_version: CkVersion,
}

#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy)]
pub struct CkTokenInfo {
    label: [CkUtf8Char; 32],
    manufacturer_id: [CkUtf8Char; 32],
    model: [CkUtf8Char; 16],
    serial_number: [CkChar; 16],
    flags: CkFlags,
    ul_max_session_count: CkUlong,
    ul_session_count: CkUlong,
    ul_max_rw_session_count: CkUlong,
    ul_rw_session_count: CkUlong,
    ul_max_pin_len: CkUlong,
    ul_min_pin_len: CkUlong,
    ul_total_public_memory: CkUlong,
    ul_free_public_memory: CkUlong,
    ul_total_private_memory: CkUlong,
    ul_free_private_memory: CkUlong,
    hardware_version: CkVersion,
    firmware_version: CkVersion,
    utc_time: [CkChar; 16],
}

#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy)]
pub struct CkMechanismInfo {
    ul_min_key_size: CkUlong,
    ul_max_key_size: CkUlong,
    flags: CkFlags,
}

#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy)]
pub struct CkSessionInfo {
    slot_id: CkSlotId,
    state: CkState,
    flags: CkFlags,
    ul_device_error: CkUlong,
}

#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy)]
pub struct CkAttribute {
    type_: CkAttributeType,
    p_value: *mut c_void,
    ul_value_len: CkUlong,
}

#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy)]
pub struct CkMechanism {
    mechanism: CkMechanismType,
    p_parameter: *mut c_void,
    ul_parameter_len: CkUlong,
}

#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy)]
pub struct CkGcmParams {
    p_iv: *mut CkByte,
    ul_iv_len: CkUlong,
    ul_iv_bits: CkUlong,
    p_aad: *mut CkByte,
    ul_aad_len: CkUlong,
    ul_tag_bits: CkUlong,
}

#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy)]
pub struct CkInterface {
    p_interface_name: *mut CkUtf8Char,
    p_function_list: *mut c_void,
    flags: CkFlags,
}

type FnVoid = Option<unsafe extern "C" fn() -> CkRv>;

#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy)]
pub struct CkFunctionList {
    version: CkVersion,
    c_initialize: Option<unsafe extern "C" fn(*mut c_void) -> CkRv>,
    c_finalize: Option<unsafe extern "C" fn(*mut c_void) -> CkRv>,
    c_get_info: Option<unsafe extern "C" fn(*mut CkInfo) -> CkRv>,
    c_get_function_list: Option<unsafe extern "C" fn(*mut *const CkFunctionList) -> CkRv>,
    c_get_slot_list: Option<unsafe extern "C" fn(CkBbool, *mut CkSlotId, *mut CkUlong) -> CkRv>,
    c_get_slot_info: Option<unsafe extern "C" fn(CkSlotId, *mut CkSlotInfo) -> CkRv>,
    c_get_token_info: Option<unsafe extern "C" fn(CkSlotId, *mut CkTokenInfo) -> CkRv>,
    c_get_mechanism_list:
        Option<unsafe extern "C" fn(CkSlotId, *mut CkMechanismType, *mut CkUlong) -> CkRv>,
    c_get_mechanism_info:
        Option<unsafe extern "C" fn(CkSlotId, CkMechanismType, *mut CkMechanismInfo) -> CkRv>,
    c_init_token: FnVoid,
    c_init_pin: FnVoid,
    c_set_pin: FnVoid,
    c_open_session: Option<
        unsafe extern "C" fn(
            CkSlotId,
            CkFlags,
            *mut c_void,
            *const c_void,
            *mut CkSessionHandle,
        ) -> CkRv,
    >,
    c_close_session: Option<unsafe extern "C" fn(CkSessionHandle) -> CkRv>,
    c_close_all_sessions: Option<unsafe extern "C" fn(CkSlotId) -> CkRv>,
    c_get_session_info: Option<unsafe extern "C" fn(CkSessionHandle, *mut CkSessionInfo) -> CkRv>,
    c_get_operation_state:
        Option<unsafe extern "C" fn(CkSessionHandle, *mut CkByte, *mut CkUlong) -> CkRv>,
    c_set_operation_state: Option<
        unsafe extern "C" fn(
            CkSessionHandle,
            *mut CkByte,
            CkUlong,
            CkObjectHandle,
            CkObjectHandle,
        ) -> CkRv,
    >,
    c_login:
        Option<unsafe extern "C" fn(CkSessionHandle, CkUserType, *mut CkUtf8Char, CkUlong) -> CkRv>,
    c_logout: Option<unsafe extern "C" fn(CkSessionHandle) -> CkRv>,
    c_create_object: Option<
        unsafe extern "C" fn(
            CkSessionHandle,
            *mut CkAttribute,
            CkUlong,
            *mut CkObjectHandle,
        ) -> CkRv,
    >,
    c_copy_object: Option<
        unsafe extern "C" fn(
            CkSessionHandle,
            CkObjectHandle,
            *mut CkAttribute,
            CkUlong,
            *mut CkObjectHandle,
        ) -> CkRv,
    >,
    c_destroy_object: Option<unsafe extern "C" fn(CkSessionHandle, CkObjectHandle) -> CkRv>,
    c_get_object_size: FnVoid,
    c_get_attribute_value: Option<
        unsafe extern "C" fn(CkSessionHandle, CkObjectHandle, *mut CkAttribute, CkUlong) -> CkRv,
    >,
    c_set_attribute_value: Option<
        unsafe extern "C" fn(CkSessionHandle, CkObjectHandle, *mut CkAttribute, CkUlong) -> CkRv,
    >,
    c_find_objects_init:
        Option<unsafe extern "C" fn(CkSessionHandle, *mut CkAttribute, CkUlong) -> CkRv>,
    c_find_objects: Option<
        unsafe extern "C" fn(CkSessionHandle, *mut CkObjectHandle, CkUlong, *mut CkUlong) -> CkRv,
    >,
    c_find_objects_final: Option<unsafe extern "C" fn(CkSessionHandle) -> CkRv>,
    c_encrypt_init:
        Option<unsafe extern "C" fn(CkSessionHandle, *mut CkMechanism, CkObjectHandle) -> CkRv>,
    c_encrypt: Option<
        unsafe extern "C" fn(
            CkSessionHandle,
            *mut CkByte,
            CkUlong,
            *mut CkByte,
            *mut CkUlong,
        ) -> CkRv,
    >,
    c_encrypt_update: Option<
        unsafe extern "C" fn(
            CkSessionHandle,
            *mut CkByte,
            CkUlong,
            *mut CkByte,
            *mut CkUlong,
        ) -> CkRv,
    >,
    c_encrypt_final:
        Option<unsafe extern "C" fn(CkSessionHandle, *mut CkByte, *mut CkUlong) -> CkRv>,
    c_decrypt_init:
        Option<unsafe extern "C" fn(CkSessionHandle, *mut CkMechanism, CkObjectHandle) -> CkRv>,
    c_decrypt: Option<
        unsafe extern "C" fn(
            CkSessionHandle,
            *mut CkByte,
            CkUlong,
            *mut CkByte,
            *mut CkUlong,
        ) -> CkRv,
    >,
    c_decrypt_update: Option<
        unsafe extern "C" fn(
            CkSessionHandle,
            *mut CkByte,
            CkUlong,
            *mut CkByte,
            *mut CkUlong,
        ) -> CkRv,
    >,
    c_decrypt_final:
        Option<unsafe extern "C" fn(CkSessionHandle, *mut CkByte, *mut CkUlong) -> CkRv>,
    c_digest_init: Option<unsafe extern "C" fn(CkSessionHandle, *mut CkMechanism) -> CkRv>,
    c_digest: Option<
        unsafe extern "C" fn(
            CkSessionHandle,
            *mut CkByte,
            CkUlong,
            *mut CkByte,
            *mut CkUlong,
        ) -> CkRv,
    >,
    c_digest_update: Option<unsafe extern "C" fn(CkSessionHandle, *mut CkByte, CkUlong) -> CkRv>,
    c_digest_key: Option<unsafe extern "C" fn(CkSessionHandle, CkObjectHandle) -> CkRv>,
    c_digest_final:
        Option<unsafe extern "C" fn(CkSessionHandle, *mut CkByte, *mut CkUlong) -> CkRv>,
    c_sign_init:
        Option<unsafe extern "C" fn(CkSessionHandle, *mut CkMechanism, CkObjectHandle) -> CkRv>,
    c_sign: Option<
        unsafe extern "C" fn(
            CkSessionHandle,
            *mut CkByte,
            CkUlong,
            *mut CkByte,
            *mut CkUlong,
        ) -> CkRv,
    >,
    c_sign_update: Option<unsafe extern "C" fn(CkSessionHandle, *mut CkByte, CkUlong) -> CkRv>,
    c_sign_final: Option<unsafe extern "C" fn(CkSessionHandle, *mut CkByte, *mut CkUlong) -> CkRv>,
    c_sign_recover_init: FnVoid,
    c_sign_recover: FnVoid,
    c_verify_init:
        Option<unsafe extern "C" fn(CkSessionHandle, *mut CkMechanism, CkObjectHandle) -> CkRv>,
    c_verify: Option<
        unsafe extern "C" fn(CkSessionHandle, *mut CkByte, CkUlong, *mut CkByte, CkUlong) -> CkRv,
    >,
    c_verify_update: Option<unsafe extern "C" fn(CkSessionHandle, *mut CkByte, CkUlong) -> CkRv>,
    c_verify_final: Option<unsafe extern "C" fn(CkSessionHandle, *mut CkByte, CkUlong) -> CkRv>,
    c_verify_recover_init: FnVoid,
    c_verify_recover: FnVoid,
    c_digest_encrypt_update: FnVoid,
    c_decrypt_digest_update: FnVoid,
    c_sign_encrypt_update: FnVoid,
    c_decrypt_verify_update: FnVoid,
    c_generate_key: Option<
        unsafe extern "C" fn(
            CkSessionHandle,
            *mut CkMechanism,
            *mut CkAttribute,
            CkUlong,
            *mut CkObjectHandle,
        ) -> CkRv,
    >,
    c_generate_key_pair: Option<
        unsafe extern "C" fn(
            CkSessionHandle,
            *mut CkMechanism,
            *mut CkAttribute,
            CkUlong,
            *mut CkAttribute,
            CkUlong,
            *mut CkObjectHandle,
            *mut CkObjectHandle,
        ) -> CkRv,
    >,
    c_wrap_key: Option<
        unsafe extern "C" fn(
            CkSessionHandle,
            *mut CkMechanism,
            CkObjectHandle,
            CkObjectHandle,
            *mut CkByte,
            *mut CkUlong,
        ) -> CkRv,
    >,
    c_unwrap_key: Option<
        unsafe extern "C" fn(
            CkSessionHandle,
            *mut CkMechanism,
            CkObjectHandle,
            *mut CkByte,
            CkUlong,
            *mut CkAttribute,
            CkUlong,
            *mut CkObjectHandle,
        ) -> CkRv,
    >,
    c_derive_key: FnVoid,
    c_seed_random: Option<unsafe extern "C" fn(CkSessionHandle, *mut CkByte, CkUlong) -> CkRv>,
    c_generate_random: Option<unsafe extern "C" fn(CkSessionHandle, *mut CkByte, CkUlong) -> CkRv>,
    c_get_function_status: FnVoid,
    c_cancel_function: FnVoid,
    c_wait_for_slot_event: FnVoid,
}

#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy)]
pub struct CkFunctionList30 {
    base: CkFunctionList,
    c_get_interface_list: FnVoid,
    c_get_interface: Option<
        unsafe extern "C" fn(
            *mut CkUtf8Char,
            *mut CkVersion,
            *mut *const CkInterface,
            CkFlags,
        ) -> CkRv,
    >,
    c_login_user: FnVoid,
    c_session_cancel: Option<unsafe extern "C" fn(CkSessionHandle, CkFlags) -> CkRv>,
    c_message_funcs: [FnVoid; 20],
}

unsafe impl Sync for CkFunctionList {}
unsafe impl Sync for CkFunctionList30 {}
unsafe impl Sync for CkInterface {}

// ==================== Static Function Tables & Exports ====================

const fn make_v240_table(version: CkVersion) -> CkFunctionList {
    CkFunctionList {
        version,
        c_initialize: Some(c_initialize),
        c_finalize: Some(c_finalize),
        c_get_info: Some(c_get_info),
        c_get_function_list: Some(C_GetFunctionList),
        c_get_slot_list: Some(c_get_slot_list),
        c_get_slot_info: Some(c_get_slot_info),
        c_get_token_info: Some(c_get_token_info),
        c_get_mechanism_list: Some(c_get_mechanism_list),
        c_get_mechanism_info: Some(c_get_mechanism_info),
        c_init_token: None,
        c_init_pin: None,
        c_set_pin: None,
        c_open_session: Some(c_open_session),
        c_close_session: Some(c_close_session),
        c_close_all_sessions: Some(c_close_all_sessions),
        c_get_session_info: Some(c_get_session_info),
        c_get_operation_state: Some(c_get_operation_state),
        c_set_operation_state: Some(c_set_operation_state),
        c_login: Some(c_login),
        c_logout: Some(c_logout),
        c_create_object: Some(c_create_object),
        c_copy_object: Some(c_copy_object),
        c_destroy_object: Some(c_destroy_object),
        c_get_object_size: None,
        c_get_attribute_value: Some(c_get_attribute_value),
        c_set_attribute_value: Some(c_set_attribute_value),
        c_find_objects_init: Some(c_find_objects_init),
        c_find_objects: Some(c_find_objects),
        c_find_objects_final: Some(c_find_objects_final),
        c_encrypt_init: Some(c_encrypt_init),
        c_encrypt: Some(c_encrypt),
        c_encrypt_update: Some(c_encrypt_update),
        c_encrypt_final: Some(c_encrypt_final),
        c_decrypt_init: Some(c_decrypt_init),
        c_decrypt: Some(c_decrypt),
        c_decrypt_update: Some(c_decrypt_update),
        c_decrypt_final: Some(c_decrypt_final),
        c_digest_init: Some(c_digest_init),
        c_digest: Some(c_digest),
        c_digest_update: Some(c_digest_update),
        c_digest_key: Some(c_digest_key),
        c_digest_final: Some(c_digest_final),
        c_sign_init: Some(c_sign_init),
        c_sign: Some(c_sign),
        c_sign_update: Some(c_sign_update),
        c_sign_final: Some(c_sign_final),
        c_sign_recover_init: None,
        c_sign_recover: None,
        c_verify_init: Some(c_verify_init),
        c_verify: Some(c_verify),
        c_verify_update: Some(c_verify_update),
        c_verify_final: Some(c_verify_final),
        c_verify_recover_init: None,
        c_verify_recover: None,
        c_digest_encrypt_update: None,
        c_decrypt_digest_update: None,
        c_sign_encrypt_update: None,
        c_decrypt_verify_update: None,
        c_generate_key: Some(c_generate_key),
        c_generate_key_pair: Some(c_generate_key_pair),
        c_wrap_key: Some(c_wrap_key),
        c_unwrap_key: Some(c_unwrap_key),
        c_derive_key: None,
        c_seed_random: Some(c_seed_random),
        c_generate_random: Some(c_generate_random),
        c_get_function_status: None,
        c_cancel_function: None,
        c_wait_for_slot_event: None,
    }
}

static FUNCTION_LIST_V240: CkFunctionList = make_v240_table(CkVersion {
    major: 2,
    minor: 40,
});

static FUNCTION_LIST_V30: CkFunctionList30 = CkFunctionList30 {
    base: make_v240_table(CkVersion { major: 3, minor: 0 }),
    c_get_interface_list: None,
    c_get_interface: Some(C_GetInterface),
    c_login_user: None,
    c_session_cancel: Some(c_session_cancel),
    c_message_funcs: [None; 20],
};

static INTERFACE_NAME: &[u8] = b"PKCS 11\0";

static DEFAULT_INTERFACE: CkInterface = CkInterface {
    p_interface_name: INTERFACE_NAME.as_ptr().cast_mut(),
    p_function_list: (&FUNCTION_LIST_V30 as *const CkFunctionList30)
        .cast_mut()
        .cast::<c_void>(),
    flags: 0,
};

#[unsafe(no_mangle)]
pub unsafe extern "C" fn C_GetFunctionList(pp_list: *mut *const CkFunctionList) -> CkRv {
    if pp_list.is_null() {
        return CKR_ARGUMENTS_BAD;
    }
    unsafe { *pp_list = &FUNCTION_LIST_V240 };
    CKR_OK
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn C_CustomGetFunctionList(pp_list: *mut *const CkFunctionList) -> CkRv {
    unsafe { C_GetFunctionList(pp_list) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn C_GetInterface(
    _p_name: *mut CkUtf8Char,
    _p_ver: *mut CkVersion,
    pp_iface: *mut *const CkInterface,
    _flags: CkFlags,
) -> CkRv {
    if pp_iface.is_null() {
        return CKR_ARGUMENTS_BAD;
    }
    unsafe { *pp_iface = &DEFAULT_INTERFACE };
    CKR_OK
}
