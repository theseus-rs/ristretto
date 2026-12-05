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

use std::collections::HashMap;
use std::ffi::{c_ulong, c_void};
use std::ptr;
use std::sync::{Mutex, OnceLock};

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
        unsafe extern "C" fn(CkSessionHandle, *mut CkAttribute, CkUlong, *mut CkObjectHandle) -> CkRv,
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
        unsafe extern "C" fn(CkSessionHandle, *mut CkByte, CkUlong, *mut CkByte, *mut CkUlong) -> CkRv,
    >,
    c_encrypt_update: Option<
        unsafe extern "C" fn(CkSessionHandle, *mut CkByte, CkUlong, *mut CkByte, *mut CkUlong) -> CkRv,
    >,
    c_encrypt_final:
        Option<unsafe extern "C" fn(CkSessionHandle, *mut CkByte, *mut CkUlong) -> CkRv>,
    c_decrypt_init:
        Option<unsafe extern "C" fn(CkSessionHandle, *mut CkMechanism, CkObjectHandle) -> CkRv>,
    c_decrypt: Option<
        unsafe extern "C" fn(CkSessionHandle, *mut CkByte, CkUlong, *mut CkByte, *mut CkUlong) -> CkRv,
    >,
    c_decrypt_update: Option<
        unsafe extern "C" fn(CkSessionHandle, *mut CkByte, CkUlong, *mut CkByte, *mut CkUlong) -> CkRv,
    >,
    c_decrypt_final:
        Option<unsafe extern "C" fn(CkSessionHandle, *mut CkByte, *mut CkUlong) -> CkRv>,
    c_digest_init: Option<unsafe extern "C" fn(CkSessionHandle, *mut CkMechanism) -> CkRv>,
    c_digest: Option<
        unsafe extern "C" fn(CkSessionHandle, *mut CkByte, CkUlong, *mut CkByte, *mut CkUlong) -> CkRv,
    >,
    c_digest_update: Option<unsafe extern "C" fn(CkSessionHandle, *mut CkByte, CkUlong) -> CkRv>,
    c_digest_key: Option<unsafe extern "C" fn(CkSessionHandle, CkObjectHandle) -> CkRv>,
    c_digest_final: Option<unsafe extern "C" fn(CkSessionHandle, *mut CkByte, *mut CkUlong) -> CkRv>,
    c_sign_init:
        Option<unsafe extern "C" fn(CkSessionHandle, *mut CkMechanism, CkObjectHandle) -> CkRv>,
    c_sign: Option<
        unsafe extern "C" fn(CkSessionHandle, *mut CkByte, CkUlong, *mut CkByte, *mut CkUlong) -> CkRv,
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

// ==================== Pure-Rust Crypto Primitives ====================

// 1. SHA-256
const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

#[derive(Clone)]
struct Sha256 {
    h: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Sha256 {
    fn new() -> Self {
        Self {
            h: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buf: [0; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    fn compress(h: &mut [u32; 8], block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = *h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_len += data.len() as u64;
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let blk = self.buf;
                Self::compress(&mut self.h, &blk);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut blk = [0u8; 64];
            blk.copy_from_slice(&data[..64]);
            Self::compress(&mut self.h, &blk);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.total_len * 8;
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            for b in &mut self.buf[self.buf_len..] {
                *b = 0;
            }
            let blk = self.buf;
            Self::compress(&mut self.h, &blk);
            self.buf = [0; 64];
            self.buf_len = 0;
        } else {
            for b in &mut self.buf[self.buf_len..56] {
                *b = 0;
            }
        }
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let blk = self.buf;
        Self::compress(&mut self.h, &blk);
        let mut out = [0u8; 32];
        for (i, word) in self.h.iter().enumerate() {
            out[i * 4..(i + 1) * 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    fn serialize(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(4 + 32 + 8 + 1 + 64);
        out.extend_from_slice(b"SH25");
        for w in &self.h {
            out.extend_from_slice(&w.to_le_bytes());
        }
        out.extend_from_slice(&self.total_len.to_le_bytes());
        out.push(self.buf_len as u8);
        out.extend_from_slice(&self.buf);
        out
    }

    fn deserialize(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != 109 || &bytes[0..4] != b"SH25" {
            return None;
        }
        let mut h = [0u32; 8];
        for i in 0..8 {
            h[i] = u32::from_le_bytes(bytes[4 + i * 4..8 + i * 4].try_into().ok()?);
        }
        let total_len = u64::from_le_bytes(bytes[36..44].try_into().ok()?);
        let buf_len = bytes[44] as usize;
        if buf_len >= 64 {
            return None;
        }
        let mut buf = [0u8; 64];
        buf.copy_from_slice(&bytes[45..109]);
        Some(Self {
            h,
            buf,
            buf_len,
            total_len,
        })
    }
}

fn sha256(data: &[u8]) -> [u8; 32] {
    let mut s = Sha256::new();
    s.update(data);
    s.finalize()
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        let h = sha256(key);
        k[..32].copy_from_slice(&h);
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= k[i];
        opad[i] ^= k[i];
    }
    let mut inner = Sha256::new();
    inner.update(&ipad);
    inner.update(data);
    let inner_hash = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(&opad);
    outer.update(&inner_hash);
    outer.finalize()
}

// 2. AES-128/192/256 + CBC + GCM
const SBOX: [u8; 256] = [
    0x63, 0x7c, 0x77, 0x7b, 0xf2, 0x6b, 0x6f, 0xc5, 0x30, 0x01, 0x67, 0x2b, 0xfe, 0xd7, 0xab, 0x76,
    0xca, 0x82, 0xc9, 0x7d, 0xfa, 0x59, 0x47, 0xf0, 0xad, 0xd4, 0xa2, 0xaf, 0x9c, 0xa4, 0x72, 0xc0,
    0xb7, 0xfd, 0x93, 0x26, 0x36, 0x3f, 0xf7, 0xcc, 0x34, 0xa5, 0xe5, 0xf1, 0x71, 0xd8, 0x31, 0x15,
    0x04, 0xc7, 0x23, 0xc3, 0x18, 0x96, 0x05, 0x9a, 0x07, 0x12, 0x80, 0xe2, 0xeb, 0x27, 0xb2, 0x75,
    0x09, 0x83, 0x2c, 0x1a, 0x1b, 0x6e, 0x5a, 0xa0, 0x52, 0x3b, 0xd6, 0xb3, 0x29, 0xe3, 0x2f, 0x84,
    0x53, 0xd1, 0x00, 0xed, 0x20, 0xfc, 0xb1, 0x5b, 0x6a, 0xcb, 0xbe, 0x39, 0x4a, 0x4c, 0x58, 0xcf,
    0xd0, 0xef, 0xaa, 0xfb, 0x43, 0x4d, 0x33, 0x85, 0x45, 0xf9, 0x02, 0x7f, 0x50, 0x3c, 0x9f, 0xa8,
    0x51, 0xa3, 0x40, 0x8f, 0x92, 0x9d, 0x38, 0xf5, 0xbc, 0xb6, 0xda, 0x21, 0x10, 0xff, 0xf3, 0xd2,
    0xcd, 0x0c, 0x13, 0xec, 0x5f, 0x97, 0x44, 0x17, 0xc4, 0xa7, 0x7e, 0x3d, 0x64, 0x5d, 0x19, 0x73,
    0x60, 0x81, 0x4f, 0xdc, 0x22, 0x2a, 0x90, 0x88, 0x46, 0xee, 0xb8, 0x14, 0xde, 0x5e, 0x0b, 0xdb,
    0xe0, 0x32, 0x3a, 0x0a, 0x49, 0x06, 0x24, 0x5c, 0xc2, 0xd3, 0xac, 0x62, 0x91, 0x95, 0xe4, 0x79,
    0xe7, 0xc8, 0x37, 0x6d, 0x8d, 0xd5, 0x4e, 0xa9, 0x6c, 0x56, 0xf4, 0xea, 0x65, 0x7a, 0xae, 0x08,
    0xba, 0x78, 0x25, 0x2e, 0x1c, 0xa6, 0xb4, 0xc6, 0xe8, 0xdd, 0x74, 0x1f, 0x4b, 0xbd, 0x8b, 0x8a,
    0x70, 0x3e, 0xb5, 0x66, 0x48, 0x03, 0xf6, 0x0e, 0x61, 0x35, 0x57, 0xb9, 0x86, 0xc1, 0x1d, 0x9e,
    0xe1, 0xf8, 0x98, 0x11, 0x69, 0xd9, 0x8e, 0x94, 0x9b, 0x1e, 0x87, 0xe9, 0xce, 0x55, 0x28, 0xdf,
    0x8c, 0xa1, 0x89, 0x0d, 0xbf, 0xe6, 0x42, 0x68, 0x41, 0x99, 0x2d, 0x0f, 0xb0, 0x54, 0xbb, 0x16,
];

const INV_SBOX: [u8; 256] = [
    0x52, 0x09, 0x6a, 0xd5, 0x30, 0x36, 0xa5, 0x38, 0xbf, 0x40, 0xa3, 0x9e, 0x81, 0xf3, 0xd7, 0xfb,
    0x7c, 0xe3, 0x39, 0x82, 0x9b, 0x2f, 0xff, 0x87, 0x34, 0x8e, 0x43, 0x44, 0xc4, 0xde, 0xe9, 0xcb,
    0x54, 0x7b, 0x94, 0x32, 0xa6, 0xc2, 0x23, 0x3d, 0xee, 0x4c, 0x95, 0x0b, 0x42, 0xfa, 0xc3, 0x4e,
    0x08, 0x2e, 0xa1, 0x66, 0x28, 0xd9, 0x24, 0xb2, 0x76, 0x5b, 0xa2, 0x49, 0x6d, 0x8b, 0xd1, 0x25,
    0x72, 0xf8, 0xf6, 0x64, 0x86, 0x68, 0x98, 0x16, 0xd4, 0xa4, 0x5c, 0xcc, 0x5d, 0x65, 0xb6, 0x92,
    0x6c, 0x70, 0x48, 0x50, 0xfd, 0xed, 0xb9, 0xda, 0x5e, 0x15, 0x46, 0x57, 0xa7, 0x8d, 0x9d, 0x84,
    0x90, 0xd8, 0xab, 0x00, 0x8c, 0xbc, 0xd3, 0x0a, 0xf7, 0xe4, 0x58, 0x05, 0xb8, 0xb3, 0x45, 0x06,
    0xd0, 0x2c, 0x1e, 0x8f, 0xca, 0x3f, 0x0f, 0x02, 0xc1, 0xaf, 0xbd, 0x03, 0x01, 0x13, 0x8a, 0x6b,
    0x3a, 0x91, 0x11, 0x41, 0x4f, 0x67, 0xdc, 0xea, 0x97, 0xf2, 0xcf, 0xce, 0xf0, 0xb4, 0xe6, 0x73,
    0x96, 0xac, 0x74, 0x22, 0xe7, 0xad, 0x35, 0x85, 0xe2, 0xf9, 0x37, 0xe8, 0x1c, 0x75, 0xdf, 0x6e,
    0x47, 0xf1, 0x1a, 0x71, 0x1d, 0x29, 0xc5, 0x89, 0x6f, 0xb7, 0x62, 0x0e, 0xaa, 0x18, 0xbe, 0x1b,
    0xfc, 0x56, 0x3e, 0x4b, 0xc6, 0xd2, 0x79, 0x20, 0x9a, 0xdb, 0xc0, 0xfe, 0x78, 0xcd, 0x5a, 0xf4,
    0x1f, 0xdd, 0xa8, 0x33, 0x88, 0x07, 0xc7, 0x31, 0xb1, 0x12, 0x10, 0x59, 0x27, 0x80, 0xec, 0x5f,
    0x60, 0x51, 0x7f, 0xa9, 0x19, 0xb5, 0x4a, 0x0d, 0x2d, 0xe5, 0x7a, 0x9f, 0x93, 0xc9, 0x9c, 0xef,
    0xa0, 0xe0, 0x3b, 0x4d, 0xae, 0x2a, 0xf5, 0xb0, 0xc8, 0xeb, 0xbb, 0x3c, 0x83, 0x53, 0x99, 0x61,
    0x17, 0x2b, 0x04, 0x7e, 0xba, 0x77, 0xd6, 0x26, 0xe1, 0x69, 0x14, 0x63, 0x55, 0x21, 0x0c, 0x7d,
];

const RCON: [u8; 11] = [0x00, 0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80, 0x1b, 0x36];

#[derive(Clone)]
struct AesKey {
    round_keys: Vec<[u8; 16]>,
}

fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut p = 0u8;
    for _ in 0..8 {
        if (b & 1) != 0 {
            p ^= a;
        }
        let hi = a & 0x80;
        a <<= 1;
        if hi != 0 {
            a ^= 0x1b;
        }
        b >>= 1;
    }
    p
}

impl AesKey {
    fn new(key: &[u8]) -> Option<Self> {
        let nk = match key.len() {
            16 => 4,
            24 => 6,
            32 => 8,
            _ => return None,
        };
        let nr = nk + 6;
        let mut w = vec![0u32; 4 * (nr + 1)];
        for i in 0..nk {
            w[i] = u32::from_be_bytes([
                key[4 * i],
                key[4 * i + 1],
                key[4 * i + 2],
                key[4 * i + 3],
            ]);
        }
        for i in nk..w.len() {
            let mut temp = w[i - 1];
            if i % nk == 0 {
                let b = temp.rotate_left(8).to_be_bytes();
                temp = u32::from_be_bytes([
                    SBOX[b[0] as usize] ^ RCON[i / nk],
                    SBOX[b[1] as usize],
                    SBOX[b[2] as usize],
                    SBOX[b[3] as usize],
                ]);
            } else if nk > 6 && i % nk == 4 {
                let b = temp.to_be_bytes();
                temp = u32::from_be_bytes([
                    SBOX[b[0] as usize],
                    SBOX[b[1] as usize],
                    SBOX[b[2] as usize],
                    SBOX[b[3] as usize],
                ]);
            }
            w[i] = w[i - nk] ^ temp;
        }
        let mut round_keys = Vec::with_capacity(nr + 1);
        for r in 0..=nr {
            let mut rk = [0u8; 16];
            for c in 0..4 {
                rk[4 * c..4 * c + 4].copy_from_slice(&w[4 * r + c].to_be_bytes());
            }
            round_keys.push(rk);
        }
        Some(Self { round_keys })
    }

    fn encrypt_block(&self, input: &[u8; 16]) -> [u8; 16] {
        let nr = self.round_keys.len() - 1;
        let mut s = *input;
        for i in 0..16 {
            s[i] ^= self.round_keys[0][i];
        }
        for r in 1..nr {
            for b in &mut s {
                *b = SBOX[*b as usize];
            }
            s = [
                s[0], s[5], s[10], s[15], s[4], s[9], s[14], s[3], s[8], s[13], s[2], s[7], s[12],
                s[1], s[6], s[11],
            ];
            let mut m = [0u8; 16];
            for c in 0..4 {
                let i = c * 4;
                m[i] = gf_mul(2, s[i]) ^ gf_mul(3, s[i + 1]) ^ s[i + 2] ^ s[i + 3];
                m[i + 1] = s[i] ^ gf_mul(2, s[i + 1]) ^ gf_mul(3, s[i + 2]) ^ s[i + 3];
                m[i + 2] = s[i] ^ s[i + 1] ^ gf_mul(2, s[i + 2]) ^ gf_mul(3, s[i + 3]);
                m[i + 3] = gf_mul(3, s[i]) ^ s[i + 1] ^ s[i + 2] ^ gf_mul(2, s[i + 3]);
            }
            s = m;
            for i in 0..16 {
                s[i] ^= self.round_keys[r][i];
            }
        }
        for b in &mut s {
            *b = SBOX[*b as usize];
        }
        s = [
            s[0], s[5], s[10], s[15], s[4], s[9], s[14], s[3], s[8], s[13], s[2], s[7], s[12],
            s[1], s[6], s[11],
        ];
        for i in 0..16 {
            s[i] ^= self.round_keys[nr][i];
        }
        s
    }

    fn decrypt_block(&self, input: &[u8; 16]) -> [u8; 16] {
        let nr = self.round_keys.len() - 1;
        let mut s = *input;
        for i in 0..16 {
            s[i] ^= self.round_keys[nr][i];
        }
        for r in (1..nr).rev() {
            s = [
                s[0], s[13], s[10], s[7], s[4], s[1], s[14], s[11], s[8], s[5], s[2], s[15], s[12],
                s[9], s[6], s[3],
            ];
            for b in &mut s {
                *b = INV_SBOX[*b as usize];
            }
            for i in 0..16 {
                s[i] ^= self.round_keys[r][i];
            }
            let mut m = [0u8; 16];
            for c in 0..4 {
                let i = c * 4;
                m[i] = gf_mul(14, s[i])
                    ^ gf_mul(11, s[i + 1])
                    ^ gf_mul(13, s[i + 2])
                    ^ gf_mul(9, s[i + 3]);
                m[i + 1] = gf_mul(9, s[i])
                    ^ gf_mul(14, s[i + 1])
                    ^ gf_mul(11, s[i + 2])
                    ^ gf_mul(13, s[i + 3]);
                m[i + 2] = gf_mul(13, s[i])
                    ^ gf_mul(9, s[i + 1])
                    ^ gf_mul(14, s[i + 2])
                    ^ gf_mul(11, s[i + 3]);
                m[i + 3] = gf_mul(11, s[i])
                    ^ gf_mul(13, s[i + 1])
                    ^ gf_mul(9, s[i + 2])
                    ^ gf_mul(14, s[i + 3]);
            }
            s = m;
        }
        s = [
            s[0], s[13], s[10], s[7], s[4], s[1], s[14], s[11], s[8], s[5], s[2], s[15], s[12],
            s[9], s[6], s[3],
        ];
        for b in &mut s {
            *b = INV_SBOX[*b as usize];
        }
        for i in 0..16 {
            s[i] ^= self.round_keys[0][i];
        }
        s
    }
}

fn aes_cbc_encrypt(key: &[u8], iv: &[u8], plain: &[u8], pad: bool) -> Result<Vec<u8>, CkRv> {
    let aes = AesKey::new(key).ok_or(CKR_KEY_HANDLE_INVALID)?;
    if iv.len() != 16 {
        return Err(CKR_MECHANISM_PARAM_INVALID);
    }
    let mut data = plain.to_vec();
    if pad {
        let pad_len = 16 - (data.len() % 16);
        data.resize(data.len() + pad_len, pad_len as u8);
    } else if data.len() % 16 != 0 {
        return Err(CKR_DATA_LEN_RANGE);
    }
    let mut prev = [0u8; 16];
    prev.copy_from_slice(iv);
    let mut out = Vec::with_capacity(data.len());
    for chunk in data.chunks_exact(16) {
        let mut blk = [0u8; 16];
        for i in 0..16 {
            blk[i] = chunk[i] ^ prev[i];
        }
        prev = aes.encrypt_block(&blk);
        out.extend_from_slice(&prev);
    }
    Ok(out)
}

fn aes_cbc_decrypt(key: &[u8], iv: &[u8], cipher: &[u8], unpad: bool) -> Result<Vec<u8>, CkRv> {
    let aes = AesKey::new(key).ok_or(CKR_KEY_HANDLE_INVALID)?;
    if iv.len() != 16 {
        return Err(CKR_MECHANISM_PARAM_INVALID);
    }
    if cipher.len() % 16 != 0 || (unpad && cipher.is_empty()) {
        return Err(CKR_ENCRYPTED_DATA_INVALID);
    }
    let mut prev = [0u8; 16];
    prev.copy_from_slice(iv);
    let mut out = Vec::with_capacity(cipher.len());
    for chunk in cipher.chunks_exact(16) {
        let mut cblk = [0u8; 16];
        cblk.copy_from_slice(chunk);
        let dec = aes.decrypt_block(&cblk);
        for i in 0..16 {
            out.push(dec[i] ^ prev[i]);
        }
        prev = cblk;
    }
    if unpad {
        let pad_len = *out.last().ok_or(CKR_ENCRYPTED_DATA_INVALID)? as usize;
        if pad_len == 0 || pad_len > 16 || pad_len > out.len() {
            return Err(CKR_ENCRYPTED_DATA_INVALID);
        }
        if !out[out.len() - pad_len..].iter().all(|&b| b as usize == pad_len) {
            return Err(CKR_ENCRYPTED_DATA_INVALID);
        }
        out.truncate(out.len() - pad_len);
    }
    Ok(out)
}

fn ghash_mul(x: u128, h: u128) -> u128 {
    let mut z = 0u128;
    let mut v = h;
    for i in 0..128 {
        if ((x >> (127 - i)) & 1) != 0 {
            z ^= v;
        }
        let lsb = v & 1;
        v >>= 1;
        if lsb != 0 {
            v ^= 0xe100_0000_0000_0000_0000_0000_0000_0000u128;
        }
    }
    z
}

fn ghash(h: u128, aad: &[u8], ct: &[u8]) -> [u8; 16] {
    let mut y = 0u128;
    for slice in [aad, ct] {
        for chunk in slice.chunks(16) {
            let mut blk = [0u8; 16];
            blk[..chunk.len()].copy_from_slice(chunk);
            y = ghash_mul(y ^ u128::from_be_bytes(blk), h);
        }
    }
    let mut len_blk = [0u8; 16];
    len_blk[0..8].copy_from_slice(&((aad.len() as u64) * 8).to_be_bytes());
    len_blk[8..16].copy_from_slice(&((ct.len() as u64) * 8).to_be_bytes());
    y = ghash_mul(y ^ u128::from_be_bytes(len_blk), h);
    y.to_be_bytes()
}

fn gcm_j0(h: u128, iv: &[u8]) -> [u8; 16] {
    if iv.len() == 12 {
        let mut j0 = [0u8; 16];
        j0[..12].copy_from_slice(iv);
        j0[15] = 1;
        j0
    } else {
        ghash(h, &[], iv)
    }
}

fn inc32(blk: &mut [u8; 16]) {
    let ctr = u32::from_be_bytes([blk[12], blk[13], blk[14], blk[15]]).wrapping_add(1);
    blk[12..16].copy_from_slice(&ctr.to_be_bytes());
}

fn gctr(aes: &AesKey, icb: &[u8; 16], data: &[u8]) -> Vec<u8> {
    let mut cb = *icb;
    let mut out = Vec::with_capacity(data.len());
    for chunk in data.chunks(16) {
        let ks = aes.encrypt_block(&cb);
        for i in 0..chunk.len() {
            out.push(chunk[i] ^ ks[i]);
        }
        inc32(&mut cb);
    }
    out
}

fn aes_gcm_encrypt(
    key: &[u8],
    iv: &[u8],
    aad: &[u8],
    tag_bytes: usize,
    plain: &[u8],
) -> Result<Vec<u8>, CkRv> {
    let aes = AesKey::new(key).ok_or(CKR_KEY_HANDLE_INVALID)?;
    if iv.is_empty() || !(4..=16).contains(&tag_bytes) {
        return Err(CKR_MECHANISM_PARAM_INVALID);
    }
    let h = u128::from_be_bytes(aes.encrypt_block(&[0u8; 16]));
    let j0 = gcm_j0(h, iv);
    let mut cb = j0;
    inc32(&mut cb);
    let mut ct = gctr(&aes, &cb, plain);
    let s = ghash(h, aad, &ct);
    let full_tag = gctr(&aes, &j0, &s);
    ct.extend_from_slice(&full_tag[..tag_bytes]);
    Ok(ct)
}

fn aes_gcm_decrypt(
    key: &[u8],
    iv: &[u8],
    aad: &[u8],
    tag_bytes: usize,
    ct_and_tag: &[u8],
) -> Result<Vec<u8>, CkRv> {
    let aes = AesKey::new(key).ok_or(CKR_KEY_HANDLE_INVALID)?;
    if iv.is_empty() || !(4..=16).contains(&tag_bytes) || ct_and_tag.len() < tag_bytes {
        return Err(CKR_ENCRYPTED_DATA_INVALID);
    }
    let split = ct_and_tag.len() - tag_bytes;
    let ct = &ct_and_tag[..split];
    let tag = &ct_and_tag[split..];
    let h = u128::from_be_bytes(aes.encrypt_block(&[0u8; 16]));
    let j0 = gcm_j0(h, iv);
    let s = ghash(h, aad, ct);
    let expected = gctr(&aes, &j0, &s);
    if expected[..tag_bytes] != *tag {
        return Err(CKR_ENCRYPTED_DATA_INVALID);
    }
    let mut cb = j0;
    inc32(&mut cb);
    Ok(gctr(&aes, &cb, ct))
}

// 3. BigUint modular exponentiation for RSA-2048 & P-256 ECDSA
#[derive(Clone, Eq, PartialEq)]
struct BigUint {
    // Little-endian base-2^32 limbs
    limbs: Vec<u32>,
}

impl BigUint {
    fn zero() -> Self {
        Self { limbs: Vec::new() }
    }

    fn one() -> Self {
        Self { limbs: vec![1] }
    }

    fn from_u32(v: u32) -> Self {
        if v == 0 {
            Self::zero()
        } else {
            Self { limbs: vec![v] }
        }
    }

    fn trim(&mut self) {
        while self.limbs.last() == Some(&0) {
            self.limbs.pop();
        }
    }

    fn from_be_bytes(bytes: &[u8]) -> Self {
        let mut limbs = Vec::with_capacity(bytes.len().div_ceil(4));
        let mut i = bytes.len();
        while i > 0 {
            let start = i.saturating_sub(4);
            let mut v = 0u32;
            for &b in &bytes[start..i] {
                v = (v << 8) | u32::from(b);
            }
            limbs.push(v);
            i = start;
        }
        let mut r = Self { limbs };
        r.trim();
        r
    }

    fn from_hex(hex: &str) -> Self {
        let mut bytes = Vec::with_capacity(hex.len() / 2);
        let b = hex.as_bytes();
        let mut i = 0;
        while i + 1 < b.len() {
            let hi = (b[i] as char).to_digit(16).unwrap() as u8;
            let lo = (b[i + 1] as char).to_digit(16).unwrap() as u8;
            bytes.push((hi << 4) | lo);
            i += 2;
        }
        Self::from_be_bytes(&bytes)
    }

    fn to_be_bytes_padded(&self, len: usize) -> Vec<u8> {
        let mut out = vec![0u8; len];
        for (idx, &limb) in self.limbs.iter().enumerate() {
            let b = limb.to_be_bytes();
            for j in 0..4 {
                let pos_from_end = idx * 4 + (3 - j);
                if pos_from_end < len {
                    out[len - 1 - pos_from_end] = b[j];
                }
            }
        }
        out
    }

    fn is_zero(&self) -> bool {
        self.limbs.is_empty()
    }

    fn bit_len(&self) -> usize {
        if self.limbs.is_empty() {
            return 0;
        }
        let top = *self.limbs.last().unwrap();
        (self.limbs.len() - 1) * 32 + (32 - top.leading_zeros() as usize)
    }

    fn get_bit(&self, idx: usize) -> bool {
        let limb_idx = idx / 32;
        let bit_idx = idx % 32;
        limb_idx < self.limbs.len() && ((self.limbs[limb_idx] >> bit_idx) & 1) != 0
    }

    fn cmp_val(&self, other: &Self) -> std::cmp::Ordering {
        if self.limbs.len() != other.limbs.len() {
            return self.limbs.len().cmp(&other.limbs.len());
        }
        for i in (0..self.limbs.len()).rev() {
            if self.limbs[i] != other.limbs[i] {
                return self.limbs[i].cmp(&other.limbs[i]);
            }
        }
        std::cmp::Ordering::Equal
    }

    fn add(&self, other: &Self) -> Self {
        let n = self.limbs.len().max(other.limbs.len());
        let mut limbs = Vec::with_capacity(n + 1);
        let mut carry = 0u64;
        for i in 0..n {
            let a = u64::from(*self.limbs.get(i).unwrap_or(&0));
            let b = u64::from(*other.limbs.get(i).unwrap_or(&0));
            let sum = a + b + carry;
            limbs.push(sum as u32);
            carry = sum >> 32;
        }
        if carry != 0 {
            limbs.push(carry as u32);
        }
        let mut r = Self { limbs };
        r.trim();
        r
    }

    fn sub(&self, other: &Self) -> Self {
        let mut limbs = vec![0u32; self.limbs.len()];
        let mut borrow = 0i64;
        for i in 0..self.limbs.len() {
            let a = i64::from(self.limbs[i]);
            let b = i64::from(*other.limbs.get(i).unwrap_or(&0));
            let mut diff = a - b - borrow;
            if diff < 0 {
                diff += 1i64 << 32;
                borrow = 1;
            } else {
                borrow = 0;
            }
            limbs[i] = diff as u32;
        }
        let mut r = Self { limbs };
        r.trim();
        r
    }

    fn mul(&self, other: &Self) -> Self {
        if self.is_zero() || other.is_zero() {
            return Self::zero();
        }
        let mut limbs = vec![0u32; self.limbs.len() + other.limbs.len()];
        for i in 0..self.limbs.len() {
            let mut carry = 0u64;
            let ai = u64::from(self.limbs[i]);
            for j in 0..other.limbs.len() {
                let prod = ai * u64::from(other.limbs[j]) + u64::from(limbs[i + j]) + carry;
                limbs[i + j] = prod as u32;
                carry = prod >> 32;
            }
            limbs[i + other.limbs.len()] = carry as u32;
        }
        let mut r = Self { limbs };
        r.trim();
        r
    }

    fn shl1(&mut self) {
        let mut carry = 0u32;
        for limb in &mut self.limbs {
            let next_carry = *limb >> 31;
            *limb = (*limb << 1) | carry;
            carry = next_carry;
        }
        if carry != 0 {
            self.limbs.push(carry);
        }
    }

    fn rem(&self, modulus: &Self) -> Self {
        if self.cmp_val(modulus) == std::cmp::Ordering::Less {
            return self.clone();
        }
        let mut r = Self::zero();
        for bit in (0..self.bit_len()).rev() {
            r.shl1();
            if self.get_bit(bit) {
                if r.limbs.is_empty() {
                    r.limbs.push(1);
                } else {
                    r.limbs[0] |= 1;
                }
            }
            if r.cmp_val(modulus) != std::cmp::Ordering::Less {
                r = r.sub(modulus);
            }
        }
        r
    }

    fn add_mod(&self, other: &Self, m: &Self) -> Self {
        let s = self.add(other);
        if s.cmp_val(m) != std::cmp::Ordering::Less {
            s.sub(m)
        } else {
            s
        }
    }

    fn sub_mod(&self, other: &Self, m: &Self) -> Self {
        if self.cmp_val(other) != std::cmp::Ordering::Less {
            self.sub(other)
        } else {
            self.add(m).sub(other)
        }
    }

    fn mul_mod(&self, other: &Self, m: &Self) -> Self {
        self.mul(other).rem(m)
    }

    fn mod_pow(&self, exp: &Self, m: &Self) -> Self {
        let mut res = Self::one();
        let mut base = self.rem(m);
        for bit in 0..exp.bit_len() {
            if exp.get_bit(bit) {
                res = res.mul_mod(&base, m);
            }
            base = base.mul_mod(&base, m);
        }
        res
    }

    // Modular inverse for prime modulus m via Fermat's little theorem: a^(m-2) mod m
    fn mod_inv_prime(&self, m: &Self) -> Self {
        let two = Self::from_u32(2);
        let exp = m.sub(&two);
        self.mod_pow(&exp, m)
    }
}

// Verified 2048-bit RSA CRT test key constants (e = 65537)
const RSA_N_HEX: &str = "acb6f23d733233a8dbbcdf019a9e36c0e795116fa7331e45bf1d08b74f31e7ad2503d6ab3411b707a3c5569316d3447e50ab06d3cc4545f5a8afe17890d2f72946b64ff2bfe74bd324a983eeda12f7cd1574ddff22b43add788962fd867ecef8e26109ba6e22fe0b43896f33c9c86e9e9dee49b3966daf7718468d21ce6538c0ee59add0ee9103de4e9b57ac289660bfb90c6270490fbb58d12e4c82b554d3da80645efd5f498d9752256fb2e1755407f086efc44c6279e9647f64d8f2ce9b9cb40cdf76ed4ba9f94df4ee67b5df41fb999ad16f8eab6a2f4ae63c7e35b4f412b4108716130be2a23b401232988b131774800895d859ec42d696acead9f241f3";
const RSA_D_HEX: &str = "357c7c5d2259081d815b26b6a0f2e122f134bd4f15f8e325974f3efd41a5c348dfff25d224105e5d9bce87868a99878b14a13a3e89f263fd752d6e863f574dda76ff0b9831ecc7930e35fed90fa8b31bcc4ac25afa1cd563f3a99c41c60e6c3b3023fbf6c397cb93a26923ca66714f2c88dd1beee52577a2ca9e42a396fecac99630902ced3db053d32d88d5178a744764a06f379b24a96e3935bc680d330edd461d2ce458d0361544960f39600c4d8b758a0de8c7cc9471dc0297bfa55198dcd28548038abee0a5a3c108a0ecbd801fe0417b91a4c39dbbf1d1aa84192a4129857f0b4b21b78b054922141a1834065fa99e31efb7181cef7593cacdddd139d1";
const RSA_P_HEX: &str = "defb733591caeeac746ca22ba9afe4c1af0154f3c46f482006daf45ec286180880f17d0d21c976a4ac45e1f42100c31c658ea196c42aa25c9157e9f475b2456936d1ef311f77ea83327b37debe903a96449257a0e75be29b0d87f81d50be56b7924bea92457af2bf3ae6255c688595e213804bf8df4604774cdbbf41afa52031";
const RSA_Q_HEX: &str = "c64a02cf83b7869a8ed7cea6e4a90537cdf773fbf96b58838feb2c52c676835b84acb274421c225b6d61041ff967554e0434a98a5da61d15616e2843902917d720982a5df315202eb724f84580f17ce652188dd94521113b1ad4a926db55adf3b92cc8a297bdd84b8a8de3ede41c704a2f690744a20bbcdd18952d6066e6ff63";
const RSA_DP_HEX: &str = "8d8cac072ea4d73c6cafe586b8326b923449312789e466b1c6084aa6b8eface4010ecba6817345b8a58fbb2f619ffd3bd29067adb09babf3fd6404a565eda438754f717b0a91f23214e2b985d20cf6d41b7596e112dd768d9d5a5a3c29dc9a69f019f72fa1a1b9e5813b462e523fb2f510121aa842fc4cab7b03e876874cd891";
const RSA_DQ_HEX: &str = "a9374fdeb7914f1567015421a8d174da82b2c2102e72253f60fa5900eacd089c7944c7a5df25134ce2b3004a2914bdffae2722e829b330eea60ed3dd9490fcff619979ce633b8c1351c802f78d6a882425bb3e9244244c081c858f34d1c8f482216cce6bb303182a9f3b27604462e090ee94bad71f52d501f9909500c7d029f1";
const RSA_QI_HEX: &str = "23b88712934e6bdce937470326e324c335f53522784b67cf6ea7095c81cc7fdb5462f0ba377995186378391135c37d95c11f626b09d0740868848eccfbf2a3146a3b76572c84cb618c75e46ddbe1920e1093edbac19f51c64c38ef3fbe723e20f85f3dd13d2996e923dc4eaf2bd6dc4b765dd6eef7c9235f82c1e0711861b4cd";
const RSA_E_BYTES: &[u8] = &[0x01, 0x00, 0x01];

const SHA256_DIGEST_INFO_PREFIX: &[u8] = &[
    0x30, 0x31, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01, 0x05,
    0x00, 0x04, 0x20,
];

fn hex_to_bytes(hex: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(hex.len() / 2);
    let b = hex.as_bytes();
    let mut i = 0;
    while i + 1 < b.len() {
        let hi = (b[i] as char).to_digit(16).unwrap() as u8;
        let lo = (b[i + 1] as char).to_digit(16).unwrap() as u8;
        out.push((hi << 4) | lo);
        i += 2;
    }
    out
}

fn rsa_pkcs1_v15_pad(msg: &[u8], mod_len: usize) -> Result<Vec<u8>, CkRv> {
    if msg.len() + 11 > mod_len {
        return Err(CKR_DATA_LEN_RANGE);
    }
    let mut em = vec![0xFFu8; mod_len];
    em[0] = 0x00;
    em[1] = 0x01;
    let sep = mod_len - msg.len() - 1;
    em[sep] = 0x00;
    em[sep + 1..].copy_from_slice(msg);
    Ok(em)
}

fn rsa_sign_crt(attrs: &HashMap<CkAttributeType, Vec<u8>>, payload: &[u8]) -> Result<Vec<u8>, CkRv> {
    let n_bytes = attrs.get(&CKA_MODULUS).ok_or(CKR_KEY_HANDLE_INVALID)?;
    let p = BigUint::from_be_bytes(attrs.get(&CKA_PRIME_1).ok_or(CKR_KEY_HANDLE_INVALID)?);
    let q = BigUint::from_be_bytes(attrs.get(&CKA_PRIME_2).ok_or(CKR_KEY_HANDLE_INVALID)?);
    let dp = BigUint::from_be_bytes(attrs.get(&CKA_EXPONENT_1).ok_or(CKR_KEY_HANDLE_INVALID)?);
    let dq = BigUint::from_be_bytes(attrs.get(&CKA_EXPONENT_2).ok_or(CKR_KEY_HANDLE_INVALID)?);
    let qi = BigUint::from_be_bytes(attrs.get(&CKA_COEFFICIENT).ok_or(CKR_KEY_HANDLE_INVALID)?);

    let em = rsa_pkcs1_v15_pad(payload, n_bytes.len())?;
    let m = BigUint::from_be_bytes(&em);
    let m1 = m.mod_pow(&dp, &p);
    let m2 = m.mod_pow(&dq, &q);
    let diff = m1.sub_mod(&m2.rem(&p), &p);
    let h = qi.mul_mod(&diff, &p);
    let s = m2.add(&h.mul(&q));
    Ok(s.to_be_bytes_padded(n_bytes.len()))
}

fn rsa_verify_pub(
    attrs: &HashMap<CkAttributeType, Vec<u8>>,
    payload: &[u8],
    sig: &[u8],
) -> Result<(), CkRv> {
    let n_bytes = attrs.get(&CKA_MODULUS).ok_or(CKR_KEY_HANDLE_INVALID)?;
    let e_bytes = attrs
        .get(&CKA_PUBLIC_EXPONENT)
        .ok_or(CKR_KEY_HANDLE_INVALID)?;
    if sig.len() != n_bytes.len() {
        return Err(CKR_SIGNATURE_INVALID);
    }
    let n = BigUint::from_be_bytes(n_bytes);
    let e = BigUint::from_be_bytes(e_bytes);
    let s = BigUint::from_be_bytes(sig);
    let expected = rsa_pkcs1_v15_pad(payload, n_bytes.len())?;
    let recovered = s.mod_pow(&e, &n).to_be_bytes_padded(n_bytes.len());
    if recovered == expected {
        Ok(())
    } else {
        Err(CKR_SIGNATURE_INVALID)
    }
}

// 4. NIST P-256 (secp256r1) ECDSA
const P256_OID_DER: &[u8] = &[0x06, 0x08, 0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x03, 0x01, 0x07];

struct P256Curve {
    p: BigUint,
    n: BigUint,
    b: BigUint,
    gx: BigUint,
    gy: BigUint,
}

fn p256() -> &'static P256Curve {
    static CURVE: OnceLock<P256Curve> = OnceLock::new();
    CURVE.get_or_init(|| P256Curve {
        p: BigUint::from_hex("ffffffff00000001000000000000000000000000ffffffffffffffffffffffff"),
        n: BigUint::from_hex("ffffffff00000000ffffffffffffffffbce6faada7179e84f3b9cac2fc632551"),
        b: BigUint::from_hex("5ac635d8aa3a93e7b3ebbd55769886bc651d06b0cc53b0f63bce3c3e27d2604b"),
        gx: BigUint::from_hex("6b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c296"),
        gy: BigUint::from_hex("4fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5"),
    })
}

#[derive(Clone)]
enum EcPoint {
    Infinity,
    Affine(BigUint, BigUint),
}

fn ec_double(pt: &EcPoint, c: &P256Curve) -> EcPoint {
    let EcPoint::Affine(x, y) = pt else {
        return EcPoint::Infinity;
    };
    if y.is_zero() {
        return EcPoint::Infinity;
    }
    let three = BigUint::from_u32(3);
    let two = BigUint::from_u32(2);
    // lambda = (3*x^2 - 3) / (2*y) mod p  (since a = -3 mod p)
    let num = three.mul_mod(&x.mul_mod(x, &c.p), &c.p).sub_mod(&three, &c.p);
    let den = two.mul_mod(y, &c.p).mod_inv_prime(&c.p);
    let lam = num.mul_mod(&den, &c.p);
    let xr = lam.mul_mod(&lam, &c.p).sub_mod(&two.mul_mod(x, &c.p), &c.p);
    let yr = lam.mul_mod(&x.sub_mod(&xr, &c.p), &c.p).sub_mod(y, &c.p);
    EcPoint::Affine(xr, yr)
}

fn ec_add(p1: &EcPoint, p2: &EcPoint, c: &P256Curve) -> EcPoint {
    match (p1, p2) {
        (EcPoint::Infinity, q) => q.clone(),
        (p, EcPoint::Infinity) => p.clone(),
        (EcPoint::Affine(x1, y1), EcPoint::Affine(x2, y2)) => {
            if x1 == x2 {
                if y1 == y2 {
                    return ec_double(p1, c);
                }
                return EcPoint::Infinity;
            }
            let num = y2.sub_mod(y1, &c.p);
            let den = x2.sub_mod(x1, &c.p).mod_inv_prime(&c.p);
            let lam = num.mul_mod(&den, &c.p);
            let xr = lam.mul_mod(&lam, &c.p).sub_mod(x1, &c.p).sub_mod(x2, &c.p);
            let yr = lam.mul_mod(&x1.sub_mod(&xr, &c.p), &c.p).sub_mod(y1, &c.p);
            EcPoint::Affine(xr, yr)
        }
    }
}

fn ec_scalar_mul(k: &BigUint, pt: &EcPoint, c: &P256Curve) -> EcPoint {
    let mut acc = EcPoint::Infinity;
    let mut base = pt.clone();
    for bit in 0..k.bit_len() {
        if k.get_bit(bit) {
            acc = ec_add(&acc, &base, c);
        }
        base = ec_double(&base, c);
    }
    acc
}

fn ecdsa_p256_sign(d_bytes: &[u8], hash: &[u8]) -> Result<Vec<u8>, CkRv> {
    let c = p256();
    let d = BigUint::from_be_bytes(d_bytes).rem(&c.n);
    let z = BigUint::from_be_bytes(&hash[..hash.len().min(32)]).rem(&c.n);
    // Deterministic nonce k derived from SHA-256(d || hash)
    let mut seed = Vec::with_capacity(64);
    seed.extend_from_slice(&d.to_be_bytes_padded(32));
    seed.extend_from_slice(hash);
    let k_hash = sha256(&seed);
    let mut k = BigUint::from_be_bytes(&k_hash).rem(&c.n);
    if k.is_zero() {
        k = BigUint::one();
    }
    let g = EcPoint::Affine(c.gx.clone(), c.gy.clone());
    let EcPoint::Affine(rx, _) = ec_scalar_mul(&k, &g, c) else {
        return Err(CKR_SIGNATURE_INVALID);
    };
    let r = rx.rem(&c.n);
    let k_inv = k.mod_inv_prime(&c.n);
    let s = k_inv.mul_mod(&z.add_mod(&r.mul_mod(&d, &c.n), &c.n), &c.n);
    let mut sig = Vec::with_capacity(64);
    sig.extend_from_slice(&r.to_be_bytes_padded(32));
    sig.extend_from_slice(&s.to_be_bytes_padded(32));
    Ok(sig)
}

fn ecdsa_p256_verify(ec_point_der: &[u8], hash: &[u8], sig: &[u8]) -> Result<(), CkRv> {
    if sig.len() != 64 {
        return Err(CKR_SIGNATURE_INVALID);
    }
    // Unwrap DER OCTET STRING (0x04, 0x41, 0x04, X(32), Y(32)) or raw uncompressed 0x04||X||Y
    let raw_pt = if ec_point_der.len() == 67 && ec_point_der[0] == 0x04 && ec_point_der[1] == 0x41 {
        &ec_point_der[2..]
    } else if ec_point_der.len() == 65 && ec_point_der[0] == 0x04 {
        ec_point_der
    } else {
        return Err(CKR_KEY_HANDLE_INVALID);
    };
    if raw_pt[0] != 0x04 {
        return Err(CKR_KEY_HANDLE_INVALID);
    }
    let c = p256();
    let q = EcPoint::Affine(
        BigUint::from_be_bytes(&raw_pt[1..33]),
        BigUint::from_be_bytes(&raw_pt[33..65]),
    );
    let r = BigUint::from_be_bytes(&sig[..32]);
    let s = BigUint::from_be_bytes(&sig[32..64]);
    if r.is_zero() || s.is_zero() || r.cmp_val(&c.n) != std::cmp::Ordering::Less || s.cmp_val(&c.n) != std::cmp::Ordering::Less {
        return Err(CKR_SIGNATURE_INVALID);
    }
    let z = BigUint::from_be_bytes(&hash[..hash.len().min(32)]).rem(&c.n);
    let w = s.mod_inv_prime(&c.n);
    let u1 = z.mul_mod(&w, &c.n);
    let u2 = r.mul_mod(&w, &c.n);
    let g = EcPoint::Affine(c.gx.clone(), c.gy.clone());
    let p1 = ec_scalar_mul(&u1, &g, c);
    let p2 = ec_scalar_mul(&u2, &q, c);
    let EcPoint::Affine(x, _) = ec_add(&p1, &p2, c) else {
        return Err(CKR_SIGNATURE_INVALID);
    };
    if x.rem(&c.n) == r {
        Ok(())
    } else {
        Err(CKR_SIGNATURE_INVALID)
    }
}

// ==================== Token State ====================

#[derive(Clone)]
enum CipherOp {
    AesCbc {
        key: Vec<u8>,
        iv: Vec<u8>,
        pad: bool,
        buf: Vec<u8>,
    },
    AesGcm {
        key: Vec<u8>,
        iv: Vec<u8>,
        aad: Vec<u8>,
        tag_bytes: usize,
        buf: Vec<u8>,
    },
}

#[derive(Clone)]
struct SignVerifyOp {
    mech: CkMechanismType,
    key_handle: CkObjectHandle,
    buf: Vec<u8>,
}

struct SessionState {
    flags: CkFlags,
    find_cursor: Option<(Vec<CkObjectHandle>, usize)>,
    digest_op: Option<Sha256>,
    encrypt_op: Option<CipherOp>,
    decrypt_op: Option<CipherOp>,
    sign_op: Option<SignVerifyOp>,
    verify_op: Option<SignVerifyOp>,
}

impl SessionState {
    fn new(flags: CkFlags) -> Self {
        Self {
            flags,
            find_cursor: None,
            digest_op: None,
            encrypt_op: None,
            decrypt_op: None,
            sign_op: None,
            verify_op: None,
        }
    }
}

struct TokenState {
    initialized: bool,
    logged_in: bool,
    next_session: CkUlong,
    next_handle: CkUlong,
    prng_state: u64,
    objects: HashMap<CkObjectHandle, HashMap<CkAttributeType, Vec<u8>>>,
    session_objects: HashMap<CkSessionHandle, Vec<CkObjectHandle>>,
    sessions: HashMap<CkSessionHandle, SessionState>,
}

impl TokenState {
    fn new() -> Self {
        Self {
            initialized: false,
            logged_in: false,
            next_session: 1,
            next_handle: 100,
            prng_state: 0x9E37_79B9_7F4A_7C15,
            objects: HashMap::new(),
            session_objects: HashMap::new(),
            sessions: HashMap::new(),
        }
    }

    fn next_rand_u64(&mut self) -> u64 {
        self.prng_state = self.prng_state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.prng_state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn fill_random(&mut self, out: &mut [u8]) {
        for chunk in out.chunks_mut(8) {
            let v = self.next_rand_u64().to_le_bytes();
            chunk.copy_from_slice(&v[..chunk.len()]);
        }
    }
}

fn state() -> &'static Mutex<TokenState> {
    static STATE: OnceLock<Mutex<TokenState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(TokenState::new()))
}

fn copy_padded_ascii<const N: usize>(s: &str) -> [u8; N] {
    let mut out = [b' '; N];
    let bytes = s.as_bytes();
    let n = bytes.len().min(N);
    out[..n].copy_from_slice(&bytes[..n]);
    out
}

unsafe fn read_template(p_tmpl: *mut CkAttribute, count: CkUlong) -> HashMap<CkAttributeType, Vec<u8>> {
    let mut map = HashMap::new();
    if p_tmpl.is_null() || count == 0 {
        return map;
    }
    for i in 0..(count as usize) {
        let attr = unsafe { p_tmpl.add(i).read_unaligned() };
        let val = if !attr.p_value.is_null() && attr.ul_value_len > 0 {
            unsafe { std::slice::from_raw_parts(attr.p_value.cast::<u8>(), attr.ul_value_len as usize) }
                .to_vec()
        } else {
            Vec::new()
        };
        map.insert(attr.type_, val);
    }
    map
}

fn encode_ck_ulong(v: CkUlong) -> Vec<u8> {
    v.to_ne_bytes().to_vec()
}

fn decode_ck_ulong(b: &[u8]) -> Option<CkUlong> {
    if b.len() < size_of::<CkUlong>() {
        return None;
    }
    let mut val: CkUlong = 0;
    unsafe {
        ptr::copy_nonoverlapping(b.as_ptr(), (&raw mut val).cast::<u8>(), size_of::<CkUlong>());
    }
    Some(val)
}

unsafe fn write_out_slice(out_ptr: *mut u8, out_len_ptr: *mut CkUlong, data: &[u8]) -> CkRv {
    if out_len_ptr.is_null() {
        return CKR_ARGUMENTS_BAD;
    }
    let needed = data.len() as CkUlong;
    if out_ptr.is_null() {
        unsafe { *out_len_ptr = needed };
        return CKR_OK;
    }
    let cap = unsafe { *out_len_ptr } as usize;
    unsafe { *out_len_ptr = needed };
    if cap < data.len() {
        return CKR_BUFFER_TOO_SMALL;
    }
    if !data.is_empty() {
        unsafe { ptr::copy_nonoverlapping(data.as_ptr(), out_ptr, data.len()) };
    }
    CKR_OK
}

// ==================== Cryptoki Functions ====================

unsafe extern "C" fn c_initialize(_args: *mut c_void) -> CkRv {
    let mut st = state().lock().unwrap();
    if st.initialized {
        return CKR_CRYPTOKI_ALREADY_INITIALIZED;
    }
    st.initialized = true;
    CKR_OK
}

unsafe extern "C" fn c_finalize(_reserved: *mut c_void) -> CkRv {
    let mut st = state().lock().unwrap();
    st.initialized = false;
    st.logged_in = false;
    st.sessions.clear();
    st.session_objects.clear();
    CKR_OK
}

unsafe extern "C" fn c_get_info(p_info: *mut CkInfo) -> CkRv {
    if p_info.is_null() {
        return CKR_ARGUMENTS_BAD;
    }
    let info = CkInfo {
        cryptoki_version: CkVersion { major: 3, minor: 0 },
        manufacturer_id: copy_padded_ascii("Ristretto Mock PKCS11"),
        flags: 0,
        library_description: copy_padded_ascii("Pure-Rust Cryptoki Test Token"),
        library_version: CkVersion { major: 1, minor: 0 },
    };
    unsafe { p_info.write_unaligned(info) };
    CKR_OK
}

unsafe extern "C" fn c_get_slot_list(
    _token_present: CkBbool,
    p_slot_list: *mut CkSlotId,
    pul_count: *mut CkUlong,
) -> CkRv {
    if pul_count.is_null() {
        return CKR_ARGUMENTS_BAD;
    }
    if p_slot_list.is_null() {
        unsafe { *pul_count = 1 };
        return CKR_OK;
    }
    if unsafe { *pul_count } < 1 {
        unsafe { *pul_count = 1 };
        return CKR_BUFFER_TOO_SMALL;
    }
    unsafe {
        *p_slot_list = 0;
        *pul_count = 1;
    }
    CKR_OK
}

unsafe extern "C" fn c_get_slot_info(slot_id: CkSlotId, p_info: *mut CkSlotInfo) -> CkRv {
    if slot_id != 0 {
        return CKR_SLOT_ID_INVALID;
    }
    if p_info.is_null() {
        return CKR_ARGUMENTS_BAD;
    }
    let info = CkSlotInfo {
        slot_description: copy_padded_ascii("Mock Cryptoki Slot 0"),
        manufacturer_id: copy_padded_ascii("Ristretto"),
        flags: CKF_TOKEN_PRESENT,
        hardware_version: CkVersion { major: 1, minor: 0 },
        firmware_version: CkVersion { major: 1, minor: 0 },
    };
    unsafe { p_info.write_unaligned(info) };
    CKR_OK
}

unsafe extern "C" fn c_get_token_info(slot_id: CkSlotId, p_info: *mut CkTokenInfo) -> CkRv {
    if slot_id != 0 {
        return CKR_SLOT_ID_INVALID;
    }
    if p_info.is_null() {
        return CKR_ARGUMENTS_BAD;
    }
    let info = CkTokenInfo {
        label: copy_padded_ascii("MockToken"),
        manufacturer_id: copy_padded_ascii("Ristretto"),
        model: copy_padded_ascii("SoftToken1"),
        serial_number: copy_padded_ascii("0000000000000001"),
        flags: CKF_RNG | CKF_LOGIN_REQUIRED | CKF_USER_PIN_INITIALIZED | CKF_TOKEN_INITIALIZED,
        ul_max_session_count: 0, // CK_EFFECTIVELY_INFINITE
        ul_session_count: 0,
        ul_max_rw_session_count: 0, // CK_EFFECTIVELY_INFINITE
        ul_rw_session_count: 0,
        ul_max_pin_len: 32,
        ul_min_pin_len: 4,
        ul_total_public_memory: CK_UNAVAILABLE_INFORMATION,
        ul_free_public_memory: CK_UNAVAILABLE_INFORMATION,
        ul_total_private_memory: CK_UNAVAILABLE_INFORMATION,
        ul_free_private_memory: CK_UNAVAILABLE_INFORMATION,
        hardware_version: CkVersion { major: 1, minor: 0 },
        firmware_version: CkVersion { major: 1, minor: 0 },
        utc_time: [b'0'; 16],
    };
    unsafe { p_info.write_unaligned(info) };
    CKR_OK
}

unsafe extern "C" fn c_get_mechanism_list(
    slot_id: CkSlotId,
    p_mech_list: *mut CkMechanismType,
    pul_count: *mut CkUlong,
) -> CkRv {
    if slot_id != 0 {
        return CKR_SLOT_ID_INVALID;
    }
    if pul_count.is_null() {
        return CKR_ARGUMENTS_BAD;
    }
    let needed = SUPPORTED_MECHS.len() as CkUlong;
    if p_mech_list.is_null() {
        unsafe { *pul_count = needed };
        return CKR_OK;
    }
    if unsafe { *pul_count } < needed {
        unsafe { *pul_count = needed };
        return CKR_BUFFER_TOO_SMALL;
    }
    unsafe {
        ptr::copy_nonoverlapping(SUPPORTED_MECHS.as_ptr(), p_mech_list, SUPPORTED_MECHS.len());
        *pul_count = needed;
    }
    CKR_OK
}

unsafe extern "C" fn c_get_mechanism_info(
    slot_id: CkSlotId,
    mech: CkMechanismType,
    p_info: *mut CkMechanismInfo,
) -> CkRv {
    if slot_id != 0 {
        return CKR_SLOT_ID_INVALID;
    }
    if p_info.is_null() {
        return CKR_ARGUMENTS_BAD;
    }
    let info = match mech {
        CKM_SHA256 => CkMechanismInfo {
            ul_min_key_size: 0,
            ul_max_key_size: 0,
            flags: CKF_DIGEST,
        },
        CKM_SHA256_HMAC => CkMechanismInfo {
            ul_min_key_size: 16,
            ul_max_key_size: 128,
            flags: CKF_SIGN | CKF_VERIFY,
        },
        CKM_AES_KEY_GEN => CkMechanismInfo {
            ul_min_key_size: 16,
            ul_max_key_size: 32,
            flags: CKF_GENERATE,
        },
        CKM_AES_CBC | CKM_AES_CBC_PAD => CkMechanismInfo {
            ul_min_key_size: 16,
            ul_max_key_size: 32,
            flags: CKF_ENCRYPT | CKF_DECRYPT | CKF_WRAP | CKF_UNWRAP,
        },
        CKM_AES_GCM => CkMechanismInfo {
            ul_min_key_size: 16,
            ul_max_key_size: 32,
            flags: CKF_ENCRYPT | CKF_DECRYPT,
        },
        CKM_RSA_PKCS_KEY_PAIR_GEN => CkMechanismInfo {
            ul_min_key_size: 1024,
            ul_max_key_size: 2048,
            flags: CKF_GENERATE_KEY_PAIR,
        },
        CKM_RSA_PKCS | CKM_SHA256_RSA_PKCS => CkMechanismInfo {
            ul_min_key_size: 1024,
            ul_max_key_size: 2048,
            flags: CKF_SIGN | CKF_VERIFY,
        },
        CKM_EC_KEY_PAIR_GEN => CkMechanismInfo {
            ul_min_key_size: 256,
            ul_max_key_size: 256,
            flags: CKF_GENERATE_KEY_PAIR | CKF_EC_F_P | CKF_EC_NAMEDCURVE | CKF_EC_UNCOMPRESS,
        },
        CKM_ECDSA | CKM_ECDSA_SHA256 => CkMechanismInfo {
            ul_min_key_size: 256,
            ul_max_key_size: 256,
            flags: CKF_SIGN | CKF_VERIFY | CKF_EC_F_P | CKF_EC_NAMEDCURVE | CKF_EC_UNCOMPRESS,
        },
        _ => return CKR_MECHANISM_INVALID,
    };
    unsafe { p_info.write_unaligned(info) };
    CKR_OK
}

unsafe extern "C" fn c_open_session(
    slot_id: CkSlotId,
    flags: CkFlags,
    _app: *mut c_void,
    _notify: *const c_void,
    ph_session: *mut CkSessionHandle,
) -> CkRv {
    if slot_id != 0 {
        return CKR_SLOT_ID_INVALID;
    }
    if ph_session.is_null() {
        return CKR_ARGUMENTS_BAD;
    }
    let mut st = state().lock().unwrap();
    if !st.initialized {
        return CKR_CRYPTOKI_NOT_INITIALIZED;
    }
    let handle = st.next_session;
    st.next_session += 1;
    st.sessions.insert(handle, SessionState::new(flags | CKF_SERIAL_SESSION));
    unsafe { *ph_session = handle };
    CKR_OK
}

unsafe extern "C" fn c_close_session(h_session: CkSessionHandle) -> CkRv {
    let mut st = state().lock().unwrap();
    if st.sessions.remove(&h_session).is_none() {
        return CKR_SESSION_HANDLE_INVALID;
    }
    if let Some(objs) = st.session_objects.remove(&h_session) {
        for h in objs {
            st.objects.remove(&h);
        }
    }
    CKR_OK
}

unsafe extern "C" fn c_close_all_sessions(slot_id: CkSlotId) -> CkRv {
    if slot_id != 0 {
        return CKR_SLOT_ID_INVALID;
    }
    let mut st = state().lock().unwrap();
    st.sessions.clear();
    let drained: Vec<Vec<CkObjectHandle>> = st
        .session_objects
        .drain()
        .map(|(_, objs)| objs)
        .collect();
    for objs in drained {
        for h in objs {
            st.objects.remove(&h);
        }
    }
    CKR_OK
}

unsafe extern "C" fn c_get_session_info(
    h_session: CkSessionHandle,
    p_info: *mut CkSessionInfo,
) -> CkRv {
    if p_info.is_null() {
        return CKR_ARGUMENTS_BAD;
    }
    let st = state().lock().unwrap();
    let Some(sess) = st.sessions.get(&h_session) else {
        return CKR_SESSION_HANDLE_INVALID;
    };
    let is_rw = (sess.flags & CKF_RW_SESSION) != 0;
    let state_code = match (is_rw, st.logged_in) {
        (false, false) => CKS_RO_PUBLIC_SESSION,
        (false, true) => CKS_RO_USER_FUNCTIONS,
        (true, false) => CKS_RW_PUBLIC_SESSION,
        (true, true) => CKS_RW_USER_FUNCTIONS,
    };
    let info = CkSessionInfo {
        slot_id: 0,
        state: state_code,
        flags: sess.flags,
        ul_device_error: 0,
    };
    unsafe { p_info.write_unaligned(info) };
    CKR_OK
}

unsafe extern "C" fn c_session_cancel(h_session: CkSessionHandle, _flags: CkFlags) -> CkRv {
    let mut st = state().lock().unwrap();
    let Some(sess) = st.sessions.get_mut(&h_session) else {
        return CKR_SESSION_HANDLE_INVALID;
    };
    sess.digest_op = None;
    sess.encrypt_op = None;
    sess.decrypt_op = None;
    sess.sign_op = None;
    sess.verify_op = None;
    CKR_OK
}

unsafe extern "C" fn c_get_operation_state(
    h_session: CkSessionHandle,
    p_state: *mut CkByte,
    pul_len: *mut CkUlong,
) -> CkRv {
    let st = state().lock().unwrap();
    let Some(sess) = st.sessions.get(&h_session) else {
        return CKR_SESSION_HANDLE_INVALID;
    };
    let Some(ref d) = sess.digest_op else {
        return CKR_OPERATION_NOT_INITIALIZED;
    };
    let bytes = d.serialize();
    unsafe { write_out_slice(p_state, pul_len, &bytes) }
}

unsafe extern "C" fn c_set_operation_state(
    h_session: CkSessionHandle,
    p_state: *mut CkByte,
    ul_len: CkUlong,
    _h_enc: CkObjectHandle,
    _h_auth: CkObjectHandle,
) -> CkRv {
    if p_state.is_null() {
        return CKR_ARGUMENTS_BAD;
    }
    let slice = unsafe { std::slice::from_raw_parts(p_state, ul_len as usize) };
    let Some(d) = Sha256::deserialize(slice) else {
        return CKR_ARGUMENTS_BAD;
    };
    let mut st = state().lock().unwrap();
    let Some(sess) = st.sessions.get_mut(&h_session) else {
        return CKR_SESSION_HANDLE_INVALID;
    };
    sess.digest_op = Some(d);
    CKR_OK
}

unsafe extern "C" fn c_login(
    h_session: CkSessionHandle,
    _user_type: CkUserType,
    p_pin: *mut CkUtf8Char,
    ul_pin_len: CkUlong,
) -> CkRv {
    let mut st = state().lock().unwrap();
    if !st.sessions.contains_key(&h_session) {
        return CKR_SESSION_HANDLE_INVALID;
    }
    let pin = if p_pin.is_null() || ul_pin_len == 0 {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(p_pin, ul_pin_len as usize) }
    };
    if pin != b"1234" {
        return CKR_PIN_INCORRECT;
    }
    st.logged_in = true;
    CKR_OK
}

unsafe extern "C" fn c_logout(h_session: CkSessionHandle) -> CkRv {
    let mut st = state().lock().unwrap();
    if !st.sessions.contains_key(&h_session) {
        return CKR_SESSION_HANDLE_INVALID;
    }
    st.logged_in = false;
    CKR_OK
}

fn insert_object(
    st: &mut TokenState,
    h_session: CkSessionHandle,
    mut attrs: HashMap<CkAttributeType, Vec<u8>>,
) -> CkObjectHandle {
    if let Some(val_len) = attrs.get(&CKA_VALUE).map(|val| val.len() as CkUlong) {
        attrs
            .entry(CKA_VALUE_LEN)
            .or_insert_with(|| encode_ck_ulong(val_len));
    }
    attrs.entry(CKA_TOKEN).or_insert_with(|| vec![0]);
    attrs.entry(CKA_PRIVATE).or_insert_with(|| vec![0]);
    attrs.entry(CKA_MODIFIABLE).or_insert_with(|| vec![1]);
    attrs.entry(CKA_SENSITIVE).or_insert_with(|| vec![0]);
    attrs.entry(CKA_EXTRACTABLE).or_insert_with(|| vec![1]);
    attrs.entry(CKA_LOCAL).or_insert_with(|| vec![0]);
    let sensitive_val = attrs.get(&CKA_SENSITIVE).cloned().unwrap_or_else(|| vec![0]);
    attrs.entry(CKA_ALWAYS_SENSITIVE).or_insert(sensitive_val);
    let extractable = attrs
        .get(&CKA_EXTRACTABLE)
        .and_then(|v| v.first())
        .copied()
        .unwrap_or(1);
    attrs
        .entry(CKA_NEVER_EXTRACTABLE)
        .or_insert_with(|| vec![u8::from(extractable == 0)]);
    let is_token = attrs
        .get(&CKA_TOKEN)
        .and_then(|v| v.first())
        .copied()
        .unwrap_or(0)
        != 0;
    let handle = st.next_handle;
    st.next_handle += 1;
    st.objects.insert(handle, attrs);
    if !is_token {
        st.session_objects.entry(h_session).or_default().push(handle);
    }
    handle
}

unsafe extern "C" fn c_create_object(
    h_session: CkSessionHandle,
    p_tmpl: *mut CkAttribute,
    ul_count: CkUlong,
    ph_obj: *mut CkObjectHandle,
) -> CkRv {
    if ph_obj.is_null() {
        return CKR_ARGUMENTS_BAD;
    }
    let attrs = unsafe { read_template(p_tmpl, ul_count) };
    let mut st = state().lock().unwrap();
    if !st.sessions.contains_key(&h_session) {
        return CKR_SESSION_HANDLE_INVALID;
    }
    let handle = insert_object(&mut st, h_session, attrs);
    unsafe { *ph_obj = handle };
    CKR_OK
}

unsafe extern "C" fn c_copy_object(
    h_session: CkSessionHandle,
    h_obj: CkObjectHandle,
    p_tmpl: *mut CkAttribute,
    ul_count: CkUlong,
    ph_new: *mut CkObjectHandle,
) -> CkRv {
    if ph_new.is_null() {
        return CKR_ARGUMENTS_BAD;
    }
    let overrides = unsafe { read_template(p_tmpl, ul_count) };
    let mut st = state().lock().unwrap();
    if !st.sessions.contains_key(&h_session) {
        return CKR_SESSION_HANDLE_INVALID;
    }
    let Some(mut attrs) = st.objects.get(&h_obj).cloned() else {
        return CKR_OBJECT_HANDLE_INVALID;
    };
    for (k, v) in overrides {
        attrs.insert(k, v);
    }
    let handle = insert_object(&mut st, h_session, attrs);
    unsafe { *ph_new = handle };
    CKR_OK
}

unsafe extern "C" fn c_destroy_object(h_session: CkSessionHandle, h_obj: CkObjectHandle) -> CkRv {
    let mut st = state().lock().unwrap();
    if !st.sessions.contains_key(&h_session) {
        return CKR_SESSION_HANDLE_INVALID;
    }
    if st.objects.remove(&h_obj).is_none() {
        return CKR_OBJECT_HANDLE_INVALID;
    }
    CKR_OK
}

unsafe extern "C" fn c_get_attribute_value(
    h_session: CkSessionHandle,
    h_obj: CkObjectHandle,
    p_tmpl: *mut CkAttribute,
    ul_count: CkUlong,
) -> CkRv {
    if p_tmpl.is_null() && ul_count > 0 {
        return CKR_ARGUMENTS_BAD;
    }
    let st = state().lock().unwrap();
    if !st.sessions.contains_key(&h_session) {
        return CKR_SESSION_HANDLE_INVALID;
    }
    let Some(obj) = st.objects.get(&h_obj) else {
        return CKR_OBJECT_HANDLE_INVALID;
    };
    let is_sensitive = obj
        .get(&CKA_SENSITIVE)
        .and_then(|v| v.first())
        .copied()
        .unwrap_or(0)
        != 0;
    let is_private_or_secret = obj
        .get(&CKA_CLASS)
        .and_then(|v| decode_ck_ulong(v))
        .is_some_and(|c| c == CKO_PRIVATE_KEY || c == CKO_SECRET_KEY);

    let mut final_rv = CKR_OK;
    for i in 0..(ul_count as usize) {
        let mut attr = unsafe { p_tmpl.add(i).read_unaligned() };
        let attr_type = attr.type_;
        let secret_attr = matches!(
            attr_type,
            CKA_VALUE
                | CKA_PRIVATE_EXPONENT
                | CKA_PRIME_1
                | CKA_PRIME_2
                | CKA_EXPONENT_1
                | CKA_EXPONENT_2
                | CKA_COEFFICIENT
        );
        if is_sensitive && is_private_or_secret && secret_attr {
            attr.ul_value_len = CK_UNAVAILABLE_INFORMATION;
            unsafe { p_tmpl.add(i).write_unaligned(attr) };
            final_rv = CKR_ATTRIBUTE_SENSITIVE;
            continue;
        }
        let Some(val) = obj.get(&attr_type) else {
            attr.ul_value_len = CK_UNAVAILABLE_INFORMATION;
            unsafe { p_tmpl.add(i).write_unaligned(attr) };
            if final_rv == CKR_OK {
                final_rv = CKR_ATTRIBUTE_TYPE_INVALID;
            }
            continue;
        };
        if attr.p_value.is_null() {
            attr.ul_value_len = val.len() as CkUlong;
        } else if (attr.ul_value_len as usize) < val.len() {
            attr.ul_value_len = CK_UNAVAILABLE_INFORMATION;
            if final_rv == CKR_OK {
                final_rv = CKR_BUFFER_TOO_SMALL;
            }
        } else {
            if !val.is_empty() {
                unsafe { ptr::copy_nonoverlapping(val.as_ptr(), attr.p_value.cast::<u8>(), val.len()) };
            }
            attr.ul_value_len = val.len() as CkUlong;
        }
        unsafe { p_tmpl.add(i).write_unaligned(attr) };
    }
    final_rv
}

unsafe extern "C" fn c_set_attribute_value(
    h_session: CkSessionHandle,
    h_obj: CkObjectHandle,
    p_tmpl: *mut CkAttribute,
    ul_count: CkUlong,
) -> CkRv {
    let updates = unsafe { read_template(p_tmpl, ul_count) };
    let mut st = state().lock().unwrap();
    if !st.sessions.contains_key(&h_session) {
        return CKR_SESSION_HANDLE_INVALID;
    }
    let Some(obj) = st.objects.get_mut(&h_obj) else {
        return CKR_OBJECT_HANDLE_INVALID;
    };
    for (k, v) in updates {
        obj.insert(k, v);
    }
    CKR_OK
}

unsafe extern "C" fn c_find_objects_init(
    h_session: CkSessionHandle,
    p_tmpl: *mut CkAttribute,
    ul_count: CkUlong,
) -> CkRv {
    let filter = unsafe { read_template(p_tmpl, ul_count) };
    let mut st = state().lock().unwrap();
    if !st.sessions.contains_key(&h_session) {
        return CKR_SESSION_HANDLE_INVALID;
    }
    let mut matches: Vec<CkObjectHandle> = st
        .objects
        .iter()
        .filter(|(_, obj)| {
            filter
                .iter()
                .all(|(k, expected)| obj.get(k).is_some_and(|actual| actual == expected))
        })
        .map(|(&h, _)| h)
        .collect();
    matches.sort_unstable();
    if let Some(sess) = st.sessions.get_mut(&h_session) {
        sess.find_cursor = Some((matches, 0));
    }
    CKR_OK
}

unsafe extern "C" fn c_find_objects(
    h_session: CkSessionHandle,
    ph_obj: *mut CkObjectHandle,
    ul_max: CkUlong,
    pul_count: *mut CkUlong,
) -> CkRv {
    if pul_count.is_null() || (ul_max > 0 && ph_obj.is_null()) {
        return CKR_ARGUMENTS_BAD;
    }
    let mut st = state().lock().unwrap();
    let Some(sess) = st.sessions.get_mut(&h_session) else {
        return CKR_SESSION_HANDLE_INVALID;
    };
    let Some((ref list, ref mut idx)) = sess.find_cursor else {
        return CKR_OPERATION_NOT_INITIALIZED;
    };
    let rem = &list[*idx..];
    let take = rem.len().min(ul_max as usize);
    for i in 0..take {
        unsafe { *ph_obj.add(i) = rem[i] };
    }
    *idx += take;
    unsafe { *pul_count = take as CkUlong };
    CKR_OK
}

unsafe extern "C" fn c_find_objects_final(h_session: CkSessionHandle) -> CkRv {
    let mut st = state().lock().unwrap();
    let Some(sess) = st.sessions.get_mut(&h_session) else {
        return CKR_SESSION_HANDLE_INVALID;
    };
    sess.find_cursor = None;
    CKR_OK
}

// ---- Cipher operations ----

unsafe fn init_cipher_op(
    st: &TokenState,
    p_mech: *mut CkMechanism,
    h_key: CkObjectHandle,
) -> Result<CipherOp, CkRv> {
    if p_mech.is_null() {
        return Err(CKR_ARGUMENTS_BAD);
    }
    let mech = unsafe { p_mech.read_unaligned() };
    let obj = st.objects.get(&h_key).ok_or(CKR_KEY_HANDLE_INVALID)?;
    let key = obj.get(&CKA_VALUE).ok_or(CKR_KEY_HANDLE_INVALID)?.clone();
    match mech.mechanism {
        CKM_AES_CBC | CKM_AES_CBC_PAD => {
            if mech.p_parameter.is_null() || mech.ul_parameter_len != 16 {
                return Err(CKR_MECHANISM_PARAM_INVALID);
            }
            let iv = unsafe { std::slice::from_raw_parts(mech.p_parameter.cast::<u8>(), 16) }.to_vec();
            Ok(CipherOp::AesCbc {
                key,
                iv,
                pad: mech.mechanism == CKM_AES_CBC_PAD,
                buf: Vec::new(),
            })
        }
        CKM_AES_GCM => {
            // Actively require normative CkGcmParams (with ulIvBits) to exercise JDK's retry path!
            if mech.p_parameter.is_null()
                || (mech.ul_parameter_len as usize) != size_of::<CkGcmParams>()
            {
                return Err(CKR_MECHANISM_PARAM_INVALID);
            }
            let params = unsafe { mech.p_parameter.cast::<CkGcmParams>().read_unaligned() };
            if params.p_iv.is_null() || params.ul_iv_len == 0 {
                return Err(CKR_MECHANISM_PARAM_INVALID);
            }
            let iv =
                unsafe { std::slice::from_raw_parts(params.p_iv, params.ul_iv_len as usize) }
                    .to_vec();
            let aad = if !params.p_aad.is_null() && params.ul_aad_len > 0 {
                unsafe { std::slice::from_raw_parts(params.p_aad, params.ul_aad_len as usize) }
                    .to_vec()
            } else {
                Vec::new()
            };
            let tag_bytes = (params.ul_tag_bits as usize) / 8;
            Ok(CipherOp::AesGcm {
                key,
                iv,
                aad,
                tag_bytes,
                buf: Vec::new(),
            })
        }
        _ => Err(CKR_MECHANISM_INVALID),
    }
}

fn finish_cipher(op: CipherOp, encrypt: bool) -> Result<Vec<u8>, CkRv> {
    match op {
        CipherOp::AesCbc { key, iv, pad, buf } => {
            if encrypt {
                aes_cbc_encrypt(&key, &iv, &buf, pad)
            } else {
                aes_cbc_decrypt(&key, &iv, &buf, pad)
            }
        }
        CipherOp::AesGcm {
            key,
            iv,
            aad,
            tag_bytes,
            buf,
        } => {
            if encrypt {
                aes_gcm_encrypt(&key, &iv, &aad, tag_bytes, &buf)
            } else {
                aes_gcm_decrypt(&key, &iv, &aad, tag_bytes, &buf)
            }
        }
    }
}

unsafe extern "C" fn c_encrypt_init(
    h_session: CkSessionHandle,
    p_mech: *mut CkMechanism,
    h_key: CkObjectHandle,
) -> CkRv {
    let mut st = state().lock().unwrap();
    if !st.sessions.contains_key(&h_session) {
        return CKR_SESSION_HANDLE_INVALID;
    }
    let op = match unsafe { init_cipher_op(&st, p_mech, h_key) } {
        Ok(o) => o,
        Err(rv) => return rv,
    };
    st.sessions.get_mut(&h_session).unwrap().encrypt_op = Some(op);
    CKR_OK
}

unsafe extern "C" fn c_encrypt(
    h_session: CkSessionHandle,
    p_data: *mut CkByte,
    ul_data_len: CkUlong,
    p_enc: *mut CkByte,
    pul_enc_len: *mut CkUlong,
) -> CkRv {
    let input = if ul_data_len == 0 || p_data.is_null() {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(p_data, ul_data_len as usize) }
    };
    let mut st = state().lock().unwrap();
    let Some(sess) = st.sessions.get_mut(&h_session) else {
        return CKR_SESSION_HANDLE_INVALID;
    };
    let Some(mut op) = sess.encrypt_op.take() else {
        return CKR_OPERATION_NOT_INITIALIZED;
    };
    match &mut op {
        CipherOp::AesCbc { buf, .. } | CipherOp::AesGcm { buf, .. } => buf.extend_from_slice(input),
    }
    match finish_cipher(op, true) {
        Ok(out) => unsafe { write_out_slice(p_enc, pul_enc_len, &out) },
        Err(rv) => rv,
    }
}

unsafe extern "C" fn c_encrypt_update(
    h_session: CkSessionHandle,
    p_part: *mut CkByte,
    ul_part_len: CkUlong,
    _p_enc: *mut CkByte,
    pul_enc_len: *mut CkUlong,
) -> CkRv {
    let input = if ul_part_len == 0 || p_part.is_null() {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(p_part, ul_part_len as usize) }
    };
    let mut st = state().lock().unwrap();
    let Some(sess) = st.sessions.get_mut(&h_session) else {
        return CKR_SESSION_HANDLE_INVALID;
    };
    let Some(ref mut op) = sess.encrypt_op else {
        return CKR_OPERATION_NOT_INITIALIZED;
    };
    match op {
        CipherOp::AesCbc { buf, .. } | CipherOp::AesGcm { buf, .. } => buf.extend_from_slice(input),
    }
    if !pul_enc_len.is_null() {
        unsafe { *pul_enc_len = 0 };
    }
    CKR_OK
}

unsafe extern "C" fn c_encrypt_final(
    h_session: CkSessionHandle,
    p_last: *mut CkByte,
    pul_last_len: *mut CkUlong,
) -> CkRv {
    let mut st = state().lock().unwrap();
    let Some(sess) = st.sessions.get_mut(&h_session) else {
        return CKR_SESSION_HANDLE_INVALID;
    };
    let Some(op) = sess.encrypt_op.take() else {
        return CKR_OPERATION_NOT_INITIALIZED;
    };
    match finish_cipher(op, true) {
        Ok(out) => unsafe { write_out_slice(p_last, pul_last_len, &out) },
        Err(rv) => rv,
    }
}

unsafe extern "C" fn c_decrypt_init(
    h_session: CkSessionHandle,
    p_mech: *mut CkMechanism,
    h_key: CkObjectHandle,
) -> CkRv {
    let mut st = state().lock().unwrap();
    if !st.sessions.contains_key(&h_session) {
        return CKR_SESSION_HANDLE_INVALID;
    }
    let op = match unsafe { init_cipher_op(&st, p_mech, h_key) } {
        Ok(o) => o,
        Err(rv) => return rv,
    };
    st.sessions.get_mut(&h_session).unwrap().decrypt_op = Some(op);
    CKR_OK
}

unsafe extern "C" fn c_decrypt(
    h_session: CkSessionHandle,
    p_enc: *mut CkByte,
    ul_enc_len: CkUlong,
    p_data: *mut CkByte,
    pul_data_len: *mut CkUlong,
) -> CkRv {
    let input = if ul_enc_len == 0 || p_enc.is_null() {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(p_enc, ul_enc_len as usize) }
    };
    let mut st = state().lock().unwrap();
    let Some(sess) = st.sessions.get_mut(&h_session) else {
        return CKR_SESSION_HANDLE_INVALID;
    };
    let Some(mut op) = sess.decrypt_op.take() else {
        return CKR_OPERATION_NOT_INITIALIZED;
    };
    match &mut op {
        CipherOp::AesCbc { buf, .. } | CipherOp::AesGcm { buf, .. } => buf.extend_from_slice(input),
    }
    match finish_cipher(op, false) {
        Ok(out) => unsafe { write_out_slice(p_data, pul_data_len, &out) },
        Err(rv) => rv,
    }
}

unsafe extern "C" fn c_decrypt_update(
    h_session: CkSessionHandle,
    p_enc: *mut CkByte,
    ul_enc_len: CkUlong,
    _p_part: *mut CkByte,
    pul_part_len: *mut CkUlong,
) -> CkRv {
    let input = if ul_enc_len == 0 || p_enc.is_null() {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(p_enc, ul_enc_len as usize) }
    };
    let mut st = state().lock().unwrap();
    let Some(sess) = st.sessions.get_mut(&h_session) else {
        return CKR_SESSION_HANDLE_INVALID;
    };
    let Some(ref mut op) = sess.decrypt_op else {
        return CKR_OPERATION_NOT_INITIALIZED;
    };
    match op {
        CipherOp::AesCbc { buf, .. } | CipherOp::AesGcm { buf, .. } => buf.extend_from_slice(input),
    }
    if !pul_part_len.is_null() {
        unsafe { *pul_part_len = 0 };
    }
    CKR_OK
}

unsafe extern "C" fn c_decrypt_final(
    h_session: CkSessionHandle,
    p_last: *mut CkByte,
    pul_last_len: *mut CkUlong,
) -> CkRv {
    let mut st = state().lock().unwrap();
    let Some(sess) = st.sessions.get_mut(&h_session) else {
        return CKR_SESSION_HANDLE_INVALID;
    };
    let Some(op) = sess.decrypt_op.take() else {
        return CKR_OPERATION_NOT_INITIALIZED;
    };
    match finish_cipher(op, false) {
        Ok(out) => unsafe { write_out_slice(p_last, pul_last_len, &out) },
        Err(rv) => rv,
    }
}

// ---- Digest operations ----

unsafe extern "C" fn c_digest_init(h_session: CkSessionHandle, p_mech: *mut CkMechanism) -> CkRv {
    if p_mech.is_null() {
        return CKR_ARGUMENTS_BAD;
    }
    let mech = unsafe { p_mech.read_unaligned() };
    if mech.mechanism != CKM_SHA256 {
        return CKR_MECHANISM_INVALID;
    }
    let mut st = state().lock().unwrap();
    let Some(sess) = st.sessions.get_mut(&h_session) else {
        return CKR_SESSION_HANDLE_INVALID;
    };
    sess.digest_op = Some(Sha256::new());
    CKR_OK
}

unsafe extern "C" fn c_digest(
    h_session: CkSessionHandle,
    p_data: *mut CkByte,
    ul_data_len: CkUlong,
    p_digest: *mut CkByte,
    pul_digest_len: *mut CkUlong,
) -> CkRv {
    let input = if ul_data_len == 0 || p_data.is_null() {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(p_data, ul_data_len as usize) }
    };
    let mut st = state().lock().unwrap();
    let Some(sess) = st.sessions.get_mut(&h_session) else {
        return CKR_SESSION_HANDLE_INVALID;
    };
    let Some(mut d) = sess.digest_op.take() else {
        return CKR_OPERATION_NOT_INITIALIZED;
    };
    d.update(input);
    let out = d.finalize();
    unsafe { write_out_slice(p_digest, pul_digest_len, &out) }
}

unsafe extern "C" fn c_digest_update(
    h_session: CkSessionHandle,
    p_part: *mut CkByte,
    ul_part_len: CkUlong,
) -> CkRv {
    let input = if ul_part_len == 0 || p_part.is_null() {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(p_part, ul_part_len as usize) }
    };
    let mut st = state().lock().unwrap();
    let Some(sess) = st.sessions.get_mut(&h_session) else {
        return CKR_SESSION_HANDLE_INVALID;
    };
    let Some(ref mut d) = sess.digest_op else {
        return CKR_OPERATION_NOT_INITIALIZED;
    };
    d.update(input);
    CKR_OK
}

unsafe extern "C" fn c_digest_key(h_session: CkSessionHandle, h_key: CkObjectHandle) -> CkRv {
    let mut st = state().lock().unwrap();
    let Some(val) = st.objects.get(&h_key).and_then(|o| o.get(&CKA_VALUE)).cloned() else {
        return CKR_KEY_HANDLE_INVALID;
    };
    let Some(sess) = st.sessions.get_mut(&h_session) else {
        return CKR_SESSION_HANDLE_INVALID;
    };
    let Some(ref mut d) = sess.digest_op else {
        return CKR_OPERATION_NOT_INITIALIZED;
    };
    d.update(&val);
    CKR_OK
}

unsafe extern "C" fn c_digest_final(
    h_session: CkSessionHandle,
    p_digest: *mut CkByte,
    pul_digest_len: *mut CkUlong,
) -> CkRv {
    let mut st = state().lock().unwrap();
    let Some(sess) = st.sessions.get_mut(&h_session) else {
        return CKR_SESSION_HANDLE_INVALID;
    };
    let Some(d) = sess.digest_op.take() else {
        return CKR_OPERATION_NOT_INITIALIZED;
    };
    let out = d.finalize();
    unsafe { write_out_slice(p_digest, pul_digest_len, &out) }
}

// ---- Sign & Verify operations ----

fn compute_signature(
    st: &TokenState,
    op: &SignVerifyOp,
) -> Result<Vec<u8>, CkRv> {
    let obj = st.objects.get(&op.key_handle).ok_or(CKR_KEY_HANDLE_INVALID)?;
    match op.mech {
        CKM_SHA256_HMAC => {
            let key = obj.get(&CKA_VALUE).ok_or(CKR_KEY_HANDLE_INVALID)?;
            Ok(hmac_sha256(key, &op.buf).to_vec())
        }
        CKM_RSA_PKCS => rsa_sign_crt(obj, &op.buf),
        CKM_SHA256_RSA_PKCS => {
            let digest = sha256(&op.buf);
            let mut di = Vec::with_capacity(SHA256_DIGEST_INFO_PREFIX.len() + 32);
            di.extend_from_slice(SHA256_DIGEST_INFO_PREFIX);
            di.extend_from_slice(&digest);
            rsa_sign_crt(obj, &di)
        }
        CKM_ECDSA => {
            let d = obj.get(&CKA_VALUE).ok_or(CKR_KEY_HANDLE_INVALID)?;
            ecdsa_p256_sign(d, &op.buf)
        }
        CKM_ECDSA_SHA256 => {
            let d = obj.get(&CKA_VALUE).ok_or(CKR_KEY_HANDLE_INVALID)?;
            let digest = sha256(&op.buf);
            ecdsa_p256_sign(d, &digest)
        }
        _ => Err(CKR_MECHANISM_INVALID),
    }
}

fn check_signature(st: &TokenState, op: &SignVerifyOp, sig: &[u8]) -> Result<(), CkRv> {
    let obj = st.objects.get(&op.key_handle).ok_or(CKR_KEY_HANDLE_INVALID)?;
    match op.mech {
        CKM_SHA256_HMAC => {
            let key = obj.get(&CKA_VALUE).ok_or(CKR_KEY_HANDLE_INVALID)?;
            if hmac_sha256(key, &op.buf).as_slice() == sig {
                Ok(())
            } else {
                Err(CKR_SIGNATURE_INVALID)
            }
        }
        CKM_RSA_PKCS => rsa_verify_pub(obj, &op.buf, sig),
        CKM_SHA256_RSA_PKCS => {
            let digest = sha256(&op.buf);
            let mut di = Vec::with_capacity(SHA256_DIGEST_INFO_PREFIX.len() + 32);
            di.extend_from_slice(SHA256_DIGEST_INFO_PREFIX);
            di.extend_from_slice(&digest);
            rsa_verify_pub(obj, &di, sig)
        }
        CKM_ECDSA => {
            let pt = obj.get(&CKA_EC_POINT).ok_or(CKR_KEY_HANDLE_INVALID)?;
            ecdsa_p256_verify(pt, &op.buf, sig)
        }
        CKM_ECDSA_SHA256 => {
            let pt = obj.get(&CKA_EC_POINT).ok_or(CKR_KEY_HANDLE_INVALID)?;
            let digest = sha256(&op.buf);
            ecdsa_p256_verify(pt, &digest, sig)
        }
        _ => Err(CKR_MECHANISM_INVALID),
    }
}

unsafe extern "C" fn c_sign_init(
    h_session: CkSessionHandle,
    p_mech: *mut CkMechanism,
    h_key: CkObjectHandle,
) -> CkRv {
    if p_mech.is_null() {
        return CKR_ARGUMENTS_BAD;
    }
    let mech = unsafe { p_mech.read_unaligned() }.mechanism;
    if !matches!(
        mech,
        CKM_SHA256_HMAC | CKM_RSA_PKCS | CKM_SHA256_RSA_PKCS | CKM_ECDSA | CKM_ECDSA_SHA256
    ) {
        return CKR_MECHANISM_INVALID;
    }
    let mut st = state().lock().unwrap();
    if !st.objects.contains_key(&h_key) {
        return CKR_KEY_HANDLE_INVALID;
    }
    let Some(sess) = st.sessions.get_mut(&h_session) else {
        return CKR_SESSION_HANDLE_INVALID;
    };
    sess.sign_op = Some(SignVerifyOp {
        mech,
        key_handle: h_key,
        buf: Vec::new(),
    });
    CKR_OK
}

unsafe extern "C" fn c_sign(
    h_session: CkSessionHandle,
    p_data: *mut CkByte,
    ul_data_len: CkUlong,
    p_sig: *mut CkByte,
    pul_sig_len: *mut CkUlong,
) -> CkRv {
    let input = if ul_data_len == 0 || p_data.is_null() {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(p_data, ul_data_len as usize) }
    };
    let mut st = state().lock().unwrap();
    let Some(mut op) = st.sessions.get_mut(&h_session).and_then(|s| s.sign_op.take()) else {
        return CKR_OPERATION_NOT_INITIALIZED;
    };
    op.buf.extend_from_slice(input);
    match compute_signature(&st, &op) {
        Ok(sig) => unsafe { write_out_slice(p_sig, pul_sig_len, &sig) },
        Err(rv) => rv,
    }
}

unsafe extern "C" fn c_sign_update(
    h_session: CkSessionHandle,
    p_part: *mut CkByte,
    ul_part_len: CkUlong,
) -> CkRv {
    let input = if ul_part_len == 0 || p_part.is_null() {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(p_part, ul_part_len as usize) }
    };
    let mut st = state().lock().unwrap();
    let Some(sess) = st.sessions.get_mut(&h_session) else {
        return CKR_SESSION_HANDLE_INVALID;
    };
    let Some(ref mut op) = sess.sign_op else {
        return CKR_OPERATION_NOT_INITIALIZED;
    };
    op.buf.extend_from_slice(input);
    CKR_OK
}

unsafe extern "C" fn c_sign_final(
    h_session: CkSessionHandle,
    p_sig: *mut CkByte,
    pul_sig_len: *mut CkUlong,
) -> CkRv {
    let mut st = state().lock().unwrap();
    let Some(op) = st.sessions.get_mut(&h_session).and_then(|s| s.sign_op.take()) else {
        return CKR_OPERATION_NOT_INITIALIZED;
    };
    match compute_signature(&st, &op) {
        Ok(sig) => unsafe { write_out_slice(p_sig, pul_sig_len, &sig) },
        Err(rv) => rv,
    }
}

unsafe extern "C" fn c_verify_init(
    h_session: CkSessionHandle,
    p_mech: *mut CkMechanism,
    h_key: CkObjectHandle,
) -> CkRv {
    if p_mech.is_null() {
        return CKR_ARGUMENTS_BAD;
    }
    let mech = unsafe { p_mech.read_unaligned() }.mechanism;
    if !matches!(
        mech,
        CKM_SHA256_HMAC | CKM_RSA_PKCS | CKM_SHA256_RSA_PKCS | CKM_ECDSA | CKM_ECDSA_SHA256
    ) {
        return CKR_MECHANISM_INVALID;
    }
    let mut st = state().lock().unwrap();
    if !st.objects.contains_key(&h_key) {
        return CKR_KEY_HANDLE_INVALID;
    }
    let Some(sess) = st.sessions.get_mut(&h_session) else {
        return CKR_SESSION_HANDLE_INVALID;
    };
    sess.verify_op = Some(SignVerifyOp {
        mech,
        key_handle: h_key,
        buf: Vec::new(),
    });
    CKR_OK
}

unsafe extern "C" fn c_verify(
    h_session: CkSessionHandle,
    p_data: *mut CkByte,
    ul_data_len: CkUlong,
    p_sig: *mut CkByte,
    ul_sig_len: CkUlong,
) -> CkRv {
    let input = if ul_data_len == 0 || p_data.is_null() {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(p_data, ul_data_len as usize) }
    };
    let sig = if ul_sig_len == 0 || p_sig.is_null() {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(p_sig, ul_sig_len as usize) }
    };
    let mut st = state().lock().unwrap();
    let Some(mut op) = st.sessions.get_mut(&h_session).and_then(|s| s.verify_op.take()) else {
        return CKR_OPERATION_NOT_INITIALIZED;
    };
    op.buf.extend_from_slice(input);
    match check_signature(&st, &op, sig) {
        Ok(()) => CKR_OK,
        Err(rv) => rv,
    }
}

unsafe extern "C" fn c_verify_update(
    h_session: CkSessionHandle,
    p_part: *mut CkByte,
    ul_part_len: CkUlong,
) -> CkRv {
    let input = if ul_part_len == 0 || p_part.is_null() {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(p_part, ul_part_len as usize) }
    };
    let mut st = state().lock().unwrap();
    let Some(sess) = st.sessions.get_mut(&h_session) else {
        return CKR_SESSION_HANDLE_INVALID;
    };
    let Some(ref mut op) = sess.verify_op else {
        return CKR_OPERATION_NOT_INITIALIZED;
    };
    op.buf.extend_from_slice(input);
    CKR_OK
}

unsafe extern "C" fn c_verify_final(
    h_session: CkSessionHandle,
    p_sig: *mut CkByte,
    ul_sig_len: CkUlong,
) -> CkRv {
    let sig = if ul_sig_len == 0 || p_sig.is_null() {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(p_sig, ul_sig_len as usize) }
    };
    let mut st = state().lock().unwrap();
    let Some(op) = st.sessions.get_mut(&h_session).and_then(|s| s.verify_op.take()) else {
        return CKR_OPERATION_NOT_INITIALIZED;
    };
    match check_signature(&st, &op, sig) {
        Ok(()) => CKR_OK,
        Err(rv) => rv,
    }
}

// ---- Key Generation, Wrap/Unwrap, RNG ----

unsafe extern "C" fn c_generate_key(
    h_session: CkSessionHandle,
    p_mech: *mut CkMechanism,
    p_tmpl: *mut CkAttribute,
    ul_count: CkUlong,
    ph_key: *mut CkObjectHandle,
) -> CkRv {
    if p_mech.is_null() || ph_key.is_null() {
        return CKR_ARGUMENTS_BAD;
    }
    let mech = unsafe { p_mech.read_unaligned() }.mechanism;
    if mech != CKM_AES_KEY_GEN {
        return CKR_MECHANISM_INVALID;
    }
    let mut attrs = unsafe { read_template(p_tmpl, ul_count) };
    let key_len = attrs
        .get(&CKA_VALUE_LEN)
        .and_then(|b| decode_ck_ulong(b))
        .unwrap_or(16) as usize;
    if !matches!(key_len, 16 | 24 | 32) {
        return CKR_ARGUMENTS_BAD;
    }
    let mut st = state().lock().unwrap();
    if !st.sessions.contains_key(&h_session) {
        return CKR_SESSION_HANDLE_INVALID;
    }
    let mut raw_key = vec![0u8; key_len];
    st.fill_random(&mut raw_key);
    attrs.insert(CKA_CLASS, encode_ck_ulong(CKO_SECRET_KEY));
    attrs.insert(CKA_KEY_TYPE, encode_ck_ulong(CKK_AES));
    attrs.insert(CKA_VALUE, raw_key);
    attrs.insert(CKA_VALUE_LEN, encode_ck_ulong(key_len as CkUlong));
    attrs.entry(CKA_ENCRYPT).or_insert_with(|| vec![1]);
    attrs.entry(CKA_DECRYPT).or_insert_with(|| vec![1]);
    attrs.entry(CKA_WRAP).or_insert_with(|| vec![1]);
    attrs.entry(CKA_UNWRAP).or_insert_with(|| vec![1]);
    attrs.insert(CKA_LOCAL, vec![1]);
    let handle = insert_object(&mut st, h_session, attrs);
    unsafe { *ph_key = handle };
    CKR_OK
}

unsafe extern "C" fn c_generate_key_pair(
    h_session: CkSessionHandle,
    p_mech: *mut CkMechanism,
    p_pub_tmpl: *mut CkAttribute,
    ul_pub_count: CkUlong,
    p_priv_tmpl: *mut CkAttribute,
    ul_priv_count: CkUlong,
    ph_pub: *mut CkObjectHandle,
    ph_priv: *mut CkObjectHandle,
) -> CkRv {
    if p_mech.is_null() || ph_pub.is_null() || ph_priv.is_null() {
        return CKR_ARGUMENTS_BAD;
    }
    let mech = unsafe { p_mech.read_unaligned() }.mechanism;
    let mut pub_attrs = unsafe { read_template(p_pub_tmpl, ul_pub_count) };
    let mut priv_attrs = unsafe { read_template(p_priv_tmpl, ul_priv_count) };

    let mut st = state().lock().unwrap();
    if !st.sessions.contains_key(&h_session) {
        return CKR_SESSION_HANDLE_INVALID;
    }

    match mech {
        CKM_RSA_PKCS_KEY_PAIR_GEN => {
            let n = hex_to_bytes(RSA_N_HEX);
            let e = RSA_E_BYTES.to_vec();
            let d = hex_to_bytes(RSA_D_HEX);
            let p = hex_to_bytes(RSA_P_HEX);
            let q = hex_to_bytes(RSA_Q_HEX);
            let dp = hex_to_bytes(RSA_DP_HEX);
            let dq = hex_to_bytes(RSA_DQ_HEX);
            let qi = hex_to_bytes(RSA_QI_HEX);

            pub_attrs.insert(CKA_CLASS, encode_ck_ulong(CKO_PUBLIC_KEY));
            pub_attrs.insert(CKA_KEY_TYPE, encode_ck_ulong(CKK_RSA));
            pub_attrs.insert(CKA_MODULUS, n.clone());
            pub_attrs.insert(CKA_MODULUS_BITS, encode_ck_ulong(2048));
            pub_attrs.insert(CKA_PUBLIC_EXPONENT, e.clone());
            pub_attrs.entry(CKA_VERIFY).or_insert_with(|| vec![1]);
            pub_attrs.insert(CKA_LOCAL, vec![1]);

            priv_attrs.insert(CKA_CLASS, encode_ck_ulong(CKO_PRIVATE_KEY));
            priv_attrs.insert(CKA_KEY_TYPE, encode_ck_ulong(CKK_RSA));
            priv_attrs.insert(CKA_MODULUS, n);
            priv_attrs.insert(CKA_PUBLIC_EXPONENT, e);
            priv_attrs.insert(CKA_PRIVATE_EXPONENT, d);
            priv_attrs.insert(CKA_PRIME_1, p);
            priv_attrs.insert(CKA_PRIME_2, q);
            priv_attrs.insert(CKA_EXPONENT_1, dp);
            priv_attrs.insert(CKA_EXPONENT_2, dq);
            priv_attrs.insert(CKA_COEFFICIENT, qi);
            priv_attrs.entry(CKA_SIGN).or_insert_with(|| vec![1]);
            priv_attrs.insert(CKA_LOCAL, vec![1]);

            let h_pub = insert_object(&mut st, h_session, pub_attrs);
            let h_priv = insert_object(&mut st, h_session, priv_attrs);
            unsafe {
                *ph_pub = h_pub;
                *ph_priv = h_priv;
            }
            CKR_OK
        }
        CKM_EC_KEY_PAIR_GEN => {
            let curve = p256();
            let mut d_raw = [0u8; 32];
            st.fill_random(&mut d_raw);
            let mut d = BigUint::from_be_bytes(&d_raw).rem(&curve.n);
            if d.is_zero() {
                d = BigUint::one();
            }
            let g = EcPoint::Affine(curve.gx.clone(), curve.gy.clone());
            let EcPoint::Affine(qx, qy) = ec_scalar_mul(&d, &g, curve) else {
                return CKR_FUNCTION_NOT_SUPPORTED;
            };
            // SunPKCS11 expects DER OCTET STRING wrapping uncompressed point 0x04 || X(32) || Y(32)
            let mut ec_point_der = Vec::with_capacity(67);
            ec_point_der.push(0x04);
            ec_point_der.push(0x41);
            ec_point_der.push(0x04);
            ec_point_der.extend_from_slice(&qx.to_be_bytes_padded(32));
            ec_point_der.extend_from_slice(&qy.to_be_bytes_padded(32));

            let ec_params = pub_attrs
                .get(&CKA_EC_PARAMS)
                .cloned()
                .unwrap_or_else(|| P256_OID_DER.to_vec());

            pub_attrs.insert(CKA_CLASS, encode_ck_ulong(CKO_PUBLIC_KEY));
            pub_attrs.insert(CKA_KEY_TYPE, encode_ck_ulong(CKK_EC));
            pub_attrs.insert(CKA_EC_PARAMS, ec_params.clone());
            pub_attrs.insert(CKA_EC_POINT, ec_point_der);
            pub_attrs.entry(CKA_VERIFY).or_insert_with(|| vec![1]);
            pub_attrs.insert(CKA_LOCAL, vec![1]);

            priv_attrs.insert(CKA_CLASS, encode_ck_ulong(CKO_PRIVATE_KEY));
            priv_attrs.insert(CKA_KEY_TYPE, encode_ck_ulong(CKK_EC));
            priv_attrs.insert(CKA_EC_PARAMS, ec_params);
            priv_attrs.insert(CKA_VALUE, d.to_be_bytes_padded(32));
            priv_attrs.entry(CKA_SIGN).or_insert_with(|| vec![1]);
            priv_attrs.insert(CKA_LOCAL, vec![1]);

            let h_pub = insert_object(&mut st, h_session, pub_attrs);
            let h_priv = insert_object(&mut st, h_session, priv_attrs);
            unsafe {
                *ph_pub = h_pub;
                *ph_priv = h_priv;
            }
            CKR_OK
        }
        _ => CKR_MECHANISM_INVALID,
    }
}

unsafe extern "C" fn c_wrap_key(
    h_session: CkSessionHandle,
    p_mech: *mut CkMechanism,
    h_wrap: CkObjectHandle,
    h_key: CkObjectHandle,
    p_wrapped: *mut CkByte,
    pul_wrapped_len: *mut CkUlong,
) -> CkRv {
    let st = state().lock().unwrap();
    if !st.sessions.contains_key(&h_session) {
        return CKR_SESSION_HANDLE_INVALID;
    }
    let Some(target) = st.objects.get(&h_key).and_then(|o| o.get(&CKA_VALUE)) else {
        return CKR_KEY_HANDLE_INVALID;
    };
    let op = match unsafe { init_cipher_op(&st, p_mech, h_wrap) } {
        Ok(mut o) => {
            match &mut o {
                CipherOp::AesCbc { buf, .. } | CipherOp::AesGcm { buf, .. } => {
                    buf.extend_from_slice(target)
                }
            }
            o
        }
        Err(rv) => return rv,
    };
    match finish_cipher(op, true) {
        Ok(wrapped) => unsafe { write_out_slice(p_wrapped, pul_wrapped_len, &wrapped) },
        Err(rv) => rv,
    }
}

unsafe extern "C" fn c_unwrap_key(
    h_session: CkSessionHandle,
    p_mech: *mut CkMechanism,
    h_unwrap: CkObjectHandle,
    p_wrapped: *mut CkByte,
    ul_wrapped_len: CkUlong,
    p_tmpl: *mut CkAttribute,
    ul_count: CkUlong,
    ph_key: *mut CkObjectHandle,
) -> CkRv {
    if p_wrapped.is_null() || ph_key.is_null() {
        return CKR_ARGUMENTS_BAD;
    }
    let wrapped = unsafe { std::slice::from_raw_parts(p_wrapped, ul_wrapped_len as usize) };
    let mut attrs = unsafe { read_template(p_tmpl, ul_count) };
    let mut st = state().lock().unwrap();
    if !st.sessions.contains_key(&h_session) {
        return CKR_SESSION_HANDLE_INVALID;
    }
    let op = match unsafe { init_cipher_op(&st, p_mech, h_unwrap) } {
        Ok(mut o) => {
            match &mut o {
                CipherOp::AesCbc { buf, .. } | CipherOp::AesGcm { buf, .. } => {
                    buf.extend_from_slice(wrapped)
                }
            }
            o
        }
        Err(rv) => return rv,
    };
    let plain = match finish_cipher(op, false) {
        Ok(p) => p,
        Err(rv) => return rv,
    };
    attrs.insert(CKA_VALUE_LEN, encode_ck_ulong(plain.len() as CkUlong));
    attrs.insert(CKA_VALUE, plain);
    let handle = insert_object(&mut st, h_session, attrs);
    unsafe { *ph_key = handle };
    CKR_OK
}

unsafe extern "C" fn c_seed_random(
    h_session: CkSessionHandle,
    p_seed: *mut CkByte,
    ul_seed_len: CkUlong,
) -> CkRv {
    let mut st = state().lock().unwrap();
    if !st.sessions.contains_key(&h_session) {
        return CKR_SESSION_HANDLE_INVALID;
    }
    if !p_seed.is_null() && ul_seed_len > 0 {
        let seed = unsafe { std::slice::from_raw_parts(p_seed, ul_seed_len as usize) };
        for &b in seed {
            st.prng_state = st.prng_state.rotate_left(5) ^ u64::from(b);
        }
    }
    CKR_OK
}

unsafe extern "C" fn c_generate_random(
    h_session: CkSessionHandle,
    p_data: *mut CkByte,
    ul_len: CkUlong,
) -> CkRv {
    let mut st = state().lock().unwrap();
    if !st.sessions.contains_key(&h_session) {
        return CKR_SESSION_HANDLE_INVALID;
    }
    if ul_len > 0 {
        if p_data.is_null() {
            return CKR_ARGUMENTS_BAD;
        }
        let slice = unsafe { std::slice::from_raw_parts_mut(p_data, ul_len as usize) };
        st.fill_random(slice);
    }
    CKR_OK
}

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
