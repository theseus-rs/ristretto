//! PKCS#11 Cryptoki v2.40 / v3.0 C ABI structures, function tables, NSS Secmod structures,
//! and per-VM native module handle tables.

#![cfg_attr(
    not(target_family = "wasm"),
    expect(
        unsafe_code,
        reason = "PKCS#11 and NSS Secmod intrinsics load and invoke native C libraries via FFI"
    )
)]

#[cfg(not(target_family = "wasm"))]
use libloading::Library;
#[cfg(not(target_family = "wasm"))]
use parking_lot::RwLock;
use portable_atomic::{AtomicBool, AtomicI64, Ordering};
use ristretto_types::{Result, Thread, VM};
#[cfg(not(target_family = "wasm"))]
use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_ulong, c_void};
use std::fmt;
use std::sync::Arc;

// Cryptoki primitive typedefs
pub(crate) type CkByte = u8;
pub(crate) type CkChar = u8;
pub(crate) type CkUtf8Char = u8;
pub(crate) type CkBbool = u8;
pub(crate) type CkUlong = c_ulong;
pub(crate) type CkRv = CkUlong;
pub(crate) type CkFlags = CkUlong;
pub(crate) type CkSlotId = CkUlong;
pub(crate) type CkSessionHandle = CkUlong;
pub(crate) type CkObjectHandle = CkUlong;
pub(crate) type CkMechanismType = CkUlong;
pub(crate) type CkAttributeType = CkUlong;
pub(crate) type CkUserType = CkUlong;
pub(crate) type CkState = CkUlong;
pub(crate) type CkNotification = CkUlong;

pub(crate) const CK_UNAVAILABLE_INFORMATION: CkUlong = CkUlong::MAX;

// Return values (CKR_*)
pub(crate) const CKR_OK: CkRv = 0x0000_0000;
pub(crate) const CKR_FUNCTION_FAILED: CkRv = 0x0000_0006;
pub(crate) const CKR_ARGUMENTS_BAD: CkRv = 0x0000_0007;
pub(crate) const CKR_ATTRIBUTE_SENSITIVE: CkRv = 0x0000_0011;
pub(crate) const CKR_ATTRIBUTE_TYPE_INVALID: CkRv = 0x0000_0012;
pub(crate) const CKR_MECHANISM_PARAM_INVALID: CkRv = 0x0000_0071;
pub(crate) const CKR_BUFFER_TOO_SMALL: CkRv = 0x0000_0150;

// Object classes (CKO_*)
pub(crate) const CKO_PUBLIC_KEY: CkUlong = 0x0000_0002;
pub(crate) const CKO_PRIVATE_KEY: CkUlong = 0x0000_0003;
pub(crate) const CKO_SECRET_KEY: CkUlong = 0x0000_0004;

// Key types (CKK_*)
pub(crate) const CKK_RSA: CkUlong = 0x0000_0000;
pub(crate) const CKK_DSA: CkUlong = 0x0000_0001;
pub(crate) const CKK_DH: CkUlong = 0x0000_0002;
pub(crate) const CKK_EC: CkUlong = 0x0000_0003;

// Attribute types (CKA_*)
pub(crate) const CKA_CLASS: CkAttributeType = 0x0000_0000;
pub(crate) const CKA_TOKEN: CkAttributeType = 0x0000_0001;
pub(crate) const CKA_PRIVATE: CkAttributeType = 0x0000_0002;
pub(crate) const CKA_LABEL: CkAttributeType = 0x0000_0003;
pub(crate) const CKA_APPLICATION: CkAttributeType = 0x0000_0010;
pub(crate) const CKA_VALUE: CkAttributeType = 0x0000_0011;
pub(crate) const CKA_CERTIFICATE_TYPE: CkAttributeType = 0x0000_0080;
pub(crate) const CKA_TRUSTED: CkAttributeType = 0x0000_0086;
pub(crate) const CKA_CERTIFICATE_CATEGORY: CkAttributeType = 0x0000_0087;
pub(crate) const CKA_JAVA_MIDP_SECURITY_DOMAIN: CkAttributeType = 0x0000_0088;
pub(crate) const CKA_URL: CkAttributeType = 0x0000_0089;
pub(crate) const CKA_KEY_TYPE: CkAttributeType = 0x0000_0100;
pub(crate) const CKA_ID: CkAttributeType = 0x0000_0102;
pub(crate) const CKA_SENSITIVE: CkAttributeType = 0x0000_0103;
pub(crate) const CKA_ENCRYPT: CkAttributeType = 0x0000_0104;
pub(crate) const CKA_DECRYPT: CkAttributeType = 0x0000_0105;
pub(crate) const CKA_WRAP: CkAttributeType = 0x0000_0106;
pub(crate) const CKA_UNWRAP: CkAttributeType = 0x0000_0107;
pub(crate) const CKA_SIGN: CkAttributeType = 0x0000_0108;
pub(crate) const CKA_SIGN_RECOVER: CkAttributeType = 0x0000_0109;
pub(crate) const CKA_VERIFY: CkAttributeType = 0x0000_010A;
pub(crate) const CKA_VERIFY_RECOVER: CkAttributeType = 0x0000_010B;
pub(crate) const CKA_DERIVE: CkAttributeType = 0x0000_010C;
pub(crate) const CKA_START_DATE: CkAttributeType = 0x0000_0110;
pub(crate) const CKA_END_DATE: CkAttributeType = 0x0000_0111;
pub(crate) const CKA_MODULUS: CkAttributeType = 0x0000_0120;
pub(crate) const CKA_MODULUS_BITS: CkAttributeType = 0x0000_0121;
pub(crate) const CKA_PUBLIC_EXPONENT: CkAttributeType = 0x0000_0122;
pub(crate) const CKA_PRIVATE_EXPONENT: CkAttributeType = 0x0000_0123;
pub(crate) const CKA_PRIME_1: CkAttributeType = 0x0000_0124;
pub(crate) const CKA_PRIME_2: CkAttributeType = 0x0000_0125;
pub(crate) const CKA_EXPONENT_1: CkAttributeType = 0x0000_0126;
pub(crate) const CKA_EXPONENT_2: CkAttributeType = 0x0000_0127;
pub(crate) const CKA_COEFFICIENT: CkAttributeType = 0x0000_0128;
pub(crate) const CKA_PRIME: CkAttributeType = 0x0000_0130;
pub(crate) const CKA_SUBPRIME: CkAttributeType = 0x0000_0131;
pub(crate) const CKA_BASE: CkAttributeType = 0x0000_0132;
pub(crate) const CKA_PRIME_BITS: CkAttributeType = 0x0000_0133;
pub(crate) const CKA_SUBPRIME_BITS: CkAttributeType = 0x0000_0134;
pub(crate) const CKA_VALUE_BITS: CkAttributeType = 0x0000_0160;
pub(crate) const CKA_VALUE_LEN: CkAttributeType = 0x0000_0161;
pub(crate) const CKA_EXTRACTABLE: CkAttributeType = 0x0000_0162;
pub(crate) const CKA_LOCAL: CkAttributeType = 0x0000_0163;
pub(crate) const CKA_NEVER_EXTRACTABLE: CkAttributeType = 0x0000_0164;
pub(crate) const CKA_ALWAYS_SENSITIVE: CkAttributeType = 0x0000_0165;
pub(crate) const CKA_KEY_GEN_MECHANISM: CkAttributeType = 0x0000_0166;
pub(crate) const CKA_MODIFIABLE: CkAttributeType = 0x0000_0170;
pub(crate) const CKA_COPYABLE: CkAttributeType = 0x0000_0171;
pub(crate) const CKA_DESTROYABLE: CkAttributeType = 0x0000_0172;
pub(crate) const CKA_EC_PARAMS: CkAttributeType = 0x0000_0180;
pub(crate) const CKA_EC_POINT: CkAttributeType = 0x0000_0181;
pub(crate) const CKA_SECONDARY_AUTH: CkAttributeType = 0x0000_0200;
pub(crate) const CKA_AUTH_PIN_FLAGS: CkAttributeType = 0x0000_0201;
pub(crate) const CKA_ALWAYS_AUTHENTICATE: CkAttributeType = 0x0000_0202;
pub(crate) const CKA_WRAP_WITH_TRUSTED: CkAttributeType = 0x0000_0210;
pub(crate) const CKA_HW_FEATURE_TYPE: CkAttributeType = 0x0000_0300;
pub(crate) const CKA_RESET_ON_INIT: CkAttributeType = 0x0000_0301;
pub(crate) const CKA_HAS_RESET: CkAttributeType = 0x0000_0302;
pub(crate) const CKA_ALLOWED_MECHANISMS: CkAttributeType = 0x4000_0600;
pub(crate) const CKA_NETSCAPE_TRUST_BASE: CkAttributeType = 0xCE53_4350;
pub(crate) const CKA_NETSCAPE_TRUST_END: CkAttributeType = 0xCE53_4370;

// Special derive mechanisms that take phKey = NULL
pub(crate) const CKM_SSL3_KEY_AND_MAC_DERIVE: CkMechanismType = 0x0000_0372;
pub(crate) const CKM_TLS_KEY_AND_MAC_DERIVE: CkMechanismType = 0x0000_0376;
pub(crate) const CKM_TLS_PRF: CkMechanismType = 0x0000_0378;
pub(crate) const CKM_TLS12_KEY_AND_MAC_DERIVE: CkMechanismType = 0x0000_03E1;

// Cryptoki callback typedefs
pub(crate) type CkCreateMutex = Option<unsafe extern "C" fn(*mut *mut c_void) -> CkRv>;
pub(crate) type CkDestroyMutex = Option<unsafe extern "C" fn(*mut c_void) -> CkRv>;
pub(crate) type CkLockMutex = Option<unsafe extern "C" fn(*mut c_void) -> CkRv>;
pub(crate) type CkUnlockMutex = Option<unsafe extern "C" fn(*mut c_void) -> CkRv>;
pub(crate) type CkNotify =
    Option<unsafe extern "C" fn(CkSessionHandle, CkNotification, *mut c_void) -> CkRv>;

// Core Cryptoki structures — packed(1) on Windows, natural alignment on Unix
#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct CkVersion {
    pub(crate) major: CkByte,
    pub(crate) minor: CkByte,
}

#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy)]
pub(crate) struct CkInfo {
    pub(crate) cryptoki_version: CkVersion,
    pub(crate) manufacturer_id: [CkUtf8Char; 32],
    pub(crate) flags: CkFlags,
    pub(crate) library_description: [CkUtf8Char; 32],
    pub(crate) library_version: CkVersion,
}

#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy)]
pub(crate) struct CkSlotInfo {
    pub(crate) slot_description: [CkUtf8Char; 64],
    pub(crate) manufacturer_id: [CkUtf8Char; 32],
    pub(crate) flags: CkFlags,
    pub(crate) hardware_version: CkVersion,
    pub(crate) firmware_version: CkVersion,
}

#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy)]
pub(crate) struct CkTokenInfo {
    pub(crate) label: [CkUtf8Char; 32],
    pub(crate) manufacturer_id: [CkUtf8Char; 32],
    pub(crate) model: [CkUtf8Char; 16],
    pub(crate) serial_number: [CkChar; 16],
    pub(crate) flags: CkFlags,
    pub(crate) ul_max_session_count: CkUlong,
    pub(crate) ul_session_count: CkUlong,
    pub(crate) ul_max_rw_session_count: CkUlong,
    pub(crate) ul_rw_session_count: CkUlong,
    pub(crate) ul_max_pin_len: CkUlong,
    pub(crate) ul_min_pin_len: CkUlong,
    pub(crate) ul_total_public_memory: CkUlong,
    pub(crate) ul_free_public_memory: CkUlong,
    pub(crate) ul_total_private_memory: CkUlong,
    pub(crate) ul_free_private_memory: CkUlong,
    pub(crate) hardware_version: CkVersion,
    pub(crate) firmware_version: CkVersion,
    pub(crate) utc_time: [CkChar; 16],
}

#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy)]
pub(crate) struct CkMechanismInfo {
    pub(crate) ul_min_key_size: CkUlong,
    pub(crate) ul_max_key_size: CkUlong,
    pub(crate) flags: CkFlags,
}

#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy)]
pub(crate) struct CkSessionInfo {
    pub(crate) slot_id: CkSlotId,
    pub(crate) state: CkState,
    pub(crate) flags: CkFlags,
    pub(crate) ul_device_error: CkUlong,
}

#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy)]
pub(crate) struct CkDate {
    pub(crate) year: [CkChar; 4],
    pub(crate) month: [CkChar; 2],
    pub(crate) day: [CkChar; 2],
}

#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy)]
pub(crate) struct CkAttribute {
    pub(crate) type_: CkAttributeType,
    pub(crate) p_value: *mut c_void,
    pub(crate) ul_value_len: CkUlong,
}

#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy)]
pub(crate) struct CkMechanism {
    pub(crate) mechanism: CkMechanismType,
    pub(crate) p_parameter: *mut c_void,
    pub(crate) ul_parameter_len: CkUlong,
}

#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy)]
pub(crate) struct CkCInitializeArgs {
    pub(crate) create_mutex: CkCreateMutex,
    pub(crate) destroy_mutex: CkDestroyMutex,
    pub(crate) lock_mutex: CkLockMutex,
    pub(crate) unlock_mutex: CkUnlockMutex,
    pub(crate) flags: CkFlags,
    pub(crate) p_reserved: *mut c_void,
}

#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy)]
pub(crate) struct CkInterface {
    pub(crate) p_interface_name: *mut CkUtf8Char,
    pub(crate) p_function_list: *mut c_void,
    pub(crate) flags: CkFlags,
}

// Mechanism parameter structures
#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy)]
pub(crate) struct CkAesCtrParams {
    pub(crate) ul_counter_bits: CkUlong,
    pub(crate) cb: [CkByte; 16],
}

#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy)]
pub(crate) struct CkGcmParams {
    pub(crate) p_iv: *mut CkByte,
    pub(crate) ul_iv_len: CkUlong,
    pub(crate) ul_iv_bits: CkUlong,
    pub(crate) p_aad: *mut CkByte,
    pub(crate) ul_aad_len: CkUlong,
    pub(crate) ul_tag_bits: CkUlong,
}

#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy)]
pub(crate) struct CkGcmParamsNoIvBits {
    pub(crate) p_iv: *mut CkByte,
    pub(crate) ul_iv_len: CkUlong,
    pub(crate) p_aad: *mut CkByte,
    pub(crate) ul_aad_len: CkUlong,
    pub(crate) ul_tag_bits: CkUlong,
}

#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy)]
pub(crate) struct CkCcmParams {
    pub(crate) ul_data_len: CkUlong,
    pub(crate) p_nonce: *mut CkByte,
    pub(crate) ul_nonce_len: CkUlong,
    pub(crate) p_aad: *mut CkByte,
    pub(crate) ul_aad_len: CkUlong,
    pub(crate) ul_mac_len: CkUlong,
}

#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy)]
pub(crate) struct CkSalsa20Chacha20Poly1305Params {
    pub(crate) p_nonce: *mut CkByte,
    pub(crate) ul_nonce_len: CkUlong,
    pub(crate) p_aad: *mut CkByte,
    pub(crate) ul_aad_len: CkUlong,
}

#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy)]
pub(crate) struct CkRsaPkcsOaepParams {
    pub(crate) hash_alg: CkMechanismType,
    pub(crate) mgf: CkUlong,
    pub(crate) source: CkUlong,
    pub(crate) p_source_data: *mut c_void,
    pub(crate) ul_source_data_len: CkUlong,
}

#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy)]
pub(crate) struct CkRsaPkcsPssParams {
    pub(crate) hash_alg: CkMechanismType,
    pub(crate) mgf: CkUlong,
    pub(crate) s_len: CkUlong,
}

#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy)]
pub(crate) struct CkEcdh1DeriveParams {
    pub(crate) kdf: CkUlong,
    pub(crate) ul_shared_data_len: CkUlong,
    pub(crate) p_shared_data: *mut CkByte,
    pub(crate) ul_public_data_len: CkUlong,
    pub(crate) p_public_data: *mut CkByte,
}

#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy)]
pub(crate) struct CkEcdh2DeriveParams {
    pub(crate) kdf: CkUlong,
    pub(crate) ul_shared_data_len: CkUlong,
    pub(crate) p_shared_data: *mut CkByte,
    pub(crate) ul_public_data_len: CkUlong,
    pub(crate) p_public_data: *mut CkByte,
    pub(crate) ul_private_data_len: CkUlong,
    pub(crate) h_private_data: CkObjectHandle,
    pub(crate) ul_public_data_len2: CkUlong,
    pub(crate) p_public_data2: *mut CkByte,
}

#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy)]
pub(crate) struct CkPbeParams {
    pub(crate) p_init_vector: *mut CkByte,
    pub(crate) p_password: *mut CkUtf8Char,
    pub(crate) ul_password_len: CkUlong,
    pub(crate) p_salt: *mut CkByte,
    pub(crate) ul_salt_len: CkUlong,
    pub(crate) ul_iteration: CkUlong,
}

#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy)]
pub(crate) struct CkPkcs5Pbkd2Params {
    pub(crate) salt_source: CkUlong,
    pub(crate) p_salt_source_data: *mut c_void,
    pub(crate) ul_salt_source_data_len: CkUlong,
    pub(crate) iterations: CkUlong,
    pub(crate) prf: CkUlong,
    pub(crate) p_prf_data: *mut c_void,
    pub(crate) ul_prf_data_len: CkUlong,
    pub(crate) p_password: *mut CkUtf8Char,
    pub(crate) ul_password_len: *mut CkUlong,
}

#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy)]
pub(crate) struct CkPkcs5Pbkd2Params2 {
    pub(crate) salt_source: CkUlong,
    pub(crate) p_salt_source_data: *mut c_void,
    pub(crate) ul_salt_source_data_len: CkUlong,
    pub(crate) iterations: CkUlong,
    pub(crate) prf: CkUlong,
    pub(crate) p_prf_data: *mut c_void,
    pub(crate) ul_prf_data_len: CkUlong,
    pub(crate) p_password: *mut CkUtf8Char,
    pub(crate) ul_password_len: CkUlong,
}

#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy)]
pub(crate) struct CkSsl3RandomData {
    pub(crate) p_client_random: *mut CkByte,
    pub(crate) ul_client_random_len: CkUlong,
    pub(crate) p_server_random: *mut CkByte,
    pub(crate) ul_server_random_len: CkUlong,
}

#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy)]
pub(crate) struct CkSsl3MasterKeyDeriveParams {
    pub(crate) random_info: CkSsl3RandomData,
    pub(crate) p_version: *mut CkVersion,
}

#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy)]
pub(crate) struct CkTls12MasterKeyDeriveParams {
    pub(crate) random_info: CkSsl3RandomData,
    pub(crate) p_version: *mut CkVersion,
    pub(crate) prf_hash_mechanism: CkMechanismType,
}

#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy)]
pub(crate) struct CkTls12ExtendedMasterKeyDeriveParams {
    pub(crate) prf_hash_mechanism: CkMechanismType,
    pub(crate) p_session_hash: *mut CkByte,
    pub(crate) ul_session_hash_len: CkUlong,
    pub(crate) p_version: *mut CkVersion,
}

#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy)]
pub(crate) struct CkSsl3KeyMatOut {
    pub(crate) h_client_mac_secret: CkObjectHandle,
    pub(crate) h_server_mac_secret: CkObjectHandle,
    pub(crate) h_client_key: CkObjectHandle,
    pub(crate) h_server_key: CkObjectHandle,
    pub(crate) p_iv_client: *mut CkByte,
    pub(crate) p_iv_server: *mut CkByte,
}

#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy)]
pub(crate) struct CkSsl3KeyMatParams {
    pub(crate) ul_mac_size_in_bits: CkUlong,
    pub(crate) ul_key_size_in_bits: CkUlong,
    pub(crate) ul_iv_size_in_bits: CkUlong,
    pub(crate) b_is_export: CkBbool,
    pub(crate) random_info: CkSsl3RandomData,
    pub(crate) p_returned_key_material: *mut CkSsl3KeyMatOut,
}

#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy)]
pub(crate) struct CkTls12KeyMatParams {
    pub(crate) ul_mac_size_in_bits: CkUlong,
    pub(crate) ul_key_size_in_bits: CkUlong,
    pub(crate) ul_iv_size_in_bits: CkUlong,
    pub(crate) b_is_export: CkBbool,
    pub(crate) random_info: CkSsl3RandomData,
    pub(crate) p_returned_key_material: *mut CkSsl3KeyMatOut,
    pub(crate) prf_hash_mechanism: CkMechanismType,
}

#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy)]
pub(crate) struct CkTlsMacParams {
    pub(crate) prf_hash_mechanism: CkMechanismType,
    pub(crate) ul_mac_length: CkUlong,
    pub(crate) ul_server_or_client: CkUlong,
}

#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy)]
pub(crate) struct CkTlsPrfParams {
    pub(crate) p_seed: *mut CkByte,
    pub(crate) ul_seed_len: CkUlong,
    pub(crate) p_label: *mut CkByte,
    pub(crate) ul_label_len: CkUlong,
    pub(crate) p_output: *mut CkByte,
    pub(crate) pul_output_len: *mut CkUlong,
}

#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy)]
pub(crate) struct CkHkdfParams {
    pub(crate) b_extract: CkBbool,
    pub(crate) b_expand: CkBbool,
    pub(crate) prf_hash_mechanism: CkMechanismType,
    pub(crate) ul_salt_type: CkUlong,
    pub(crate) p_salt: *mut CkByte,
    pub(crate) ul_salt_len: CkUlong,
    pub(crate) h_salt_key: CkObjectHandle,
    pub(crate) p_info: *mut CkByte,
    pub(crate) ul_info_len: CkUlong,
}

#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy)]
pub(crate) struct CkKeyDerivationStringData {
    pub(crate) p_data: *mut CkByte,
    pub(crate) ul_len: CkUlong,
}

// Cryptoki v2.40 function pointer table (68 entries in exact pkcs11f.h order)
pub(crate) type FnCInitialize = Option<unsafe extern "C" fn(*mut c_void) -> CkRv>;
pub(crate) type FnCFinalize = Option<unsafe extern "C" fn(*mut c_void) -> CkRv>;
pub(crate) type FnCGetInfo = Option<unsafe extern "C" fn(*mut CkInfo) -> CkRv>;
pub(crate) type FnCGetFunctionList = Option<unsafe extern "C" fn(*mut *mut CkFunctionList) -> CkRv>;
pub(crate) type FnCGetSlotList =
    Option<unsafe extern "C" fn(CkBbool, *mut CkSlotId, *mut CkUlong) -> CkRv>;
pub(crate) type FnCGetSlotInfo = Option<unsafe extern "C" fn(CkSlotId, *mut CkSlotInfo) -> CkRv>;
pub(crate) type FnCGetTokenInfo = Option<unsafe extern "C" fn(CkSlotId, *mut CkTokenInfo) -> CkRv>;
pub(crate) type FnCGetMechanismList =
    Option<unsafe extern "C" fn(CkSlotId, *mut CkMechanismType, *mut CkUlong) -> CkRv>;
pub(crate) type FnCGetMechanismInfo =
    Option<unsafe extern "C" fn(CkSlotId, CkMechanismType, *mut CkMechanismInfo) -> CkRv>;
pub(crate) type FnCInitToken =
    Option<unsafe extern "C" fn(CkSlotId, *mut CkUtf8Char, CkUlong, *mut CkUtf8Char) -> CkRv>;
pub(crate) type FnCInitPin =
    Option<unsafe extern "C" fn(CkSessionHandle, *mut CkUtf8Char, CkUlong) -> CkRv>;
pub(crate) type FnCSetPin = Option<
    unsafe extern "C" fn(
        CkSessionHandle,
        *mut CkUtf8Char,
        CkUlong,
        *mut CkUtf8Char,
        CkUlong,
    ) -> CkRv,
>;
pub(crate) type FnCOpenSession = Option<
    unsafe extern "C" fn(CkSlotId, CkFlags, *mut c_void, CkNotify, *mut CkSessionHandle) -> CkRv,
>;
pub(crate) type FnCCloseSession = Option<unsafe extern "C" fn(CkSessionHandle) -> CkRv>;
pub(crate) type FnCCloseAllSessions = Option<unsafe extern "C" fn(CkSlotId) -> CkRv>;
pub(crate) type FnCGetSessionInfo =
    Option<unsafe extern "C" fn(CkSessionHandle, *mut CkSessionInfo) -> CkRv>;
pub(crate) type FnCGetOperationState =
    Option<unsafe extern "C" fn(CkSessionHandle, *mut CkByte, *mut CkUlong) -> CkRv>;
pub(crate) type FnCSetOperationState = Option<
    unsafe extern "C" fn(
        CkSessionHandle,
        *mut CkByte,
        CkUlong,
        CkObjectHandle,
        CkObjectHandle,
    ) -> CkRv,
>;
pub(crate) type FnCLogin =
    Option<unsafe extern "C" fn(CkSessionHandle, CkUserType, *mut CkUtf8Char, CkUlong) -> CkRv>;
pub(crate) type FnCLogout = Option<unsafe extern "C" fn(CkSessionHandle) -> CkRv>;
pub(crate) type FnCCreateObject = Option<
    unsafe extern "C" fn(CkSessionHandle, *mut CkAttribute, CkUlong, *mut CkObjectHandle) -> CkRv,
>;
pub(crate) type FnCCopyObject = Option<
    unsafe extern "C" fn(
        CkSessionHandle,
        CkObjectHandle,
        *mut CkAttribute,
        CkUlong,
        *mut CkObjectHandle,
    ) -> CkRv,
>;
pub(crate) type FnCDestroyObject =
    Option<unsafe extern "C" fn(CkSessionHandle, CkObjectHandle) -> CkRv>;
pub(crate) type FnCGetObjectSize =
    Option<unsafe extern "C" fn(CkSessionHandle, CkObjectHandle, *mut CkUlong) -> CkRv>;
pub(crate) type FnCGetAttributeValue = Option<
    unsafe extern "C" fn(CkSessionHandle, CkObjectHandle, *mut CkAttribute, CkUlong) -> CkRv,
>;
pub(crate) type FnCSetAttributeValue = Option<
    unsafe extern "C" fn(CkSessionHandle, CkObjectHandle, *mut CkAttribute, CkUlong) -> CkRv,
>;
pub(crate) type FnCFindObjectsInit =
    Option<unsafe extern "C" fn(CkSessionHandle, *mut CkAttribute, CkUlong) -> CkRv>;
pub(crate) type FnCFindObjects = Option<
    unsafe extern "C" fn(CkSessionHandle, *mut CkObjectHandle, CkUlong, *mut CkUlong) -> CkRv,
>;
pub(crate) type FnCFindObjectsFinal = Option<unsafe extern "C" fn(CkSessionHandle) -> CkRv>;
pub(crate) type FnCEncryptInit =
    Option<unsafe extern "C" fn(CkSessionHandle, *mut CkMechanism, CkObjectHandle) -> CkRv>;
pub(crate) type FnCEncrypt = Option<
    unsafe extern "C" fn(CkSessionHandle, *mut CkByte, CkUlong, *mut CkByte, *mut CkUlong) -> CkRv,
>;
pub(crate) type FnCEncryptUpdate = Option<
    unsafe extern "C" fn(CkSessionHandle, *mut CkByte, CkUlong, *mut CkByte, *mut CkUlong) -> CkRv,
>;
pub(crate) type FnCEncryptFinal =
    Option<unsafe extern "C" fn(CkSessionHandle, *mut CkByte, *mut CkUlong) -> CkRv>;
pub(crate) type FnCDecryptInit =
    Option<unsafe extern "C" fn(CkSessionHandle, *mut CkMechanism, CkObjectHandle) -> CkRv>;
pub(crate) type FnCDecrypt = Option<
    unsafe extern "C" fn(CkSessionHandle, *mut CkByte, CkUlong, *mut CkByte, *mut CkUlong) -> CkRv,
>;
pub(crate) type FnCDecryptUpdate = Option<
    unsafe extern "C" fn(CkSessionHandle, *mut CkByte, CkUlong, *mut CkByte, *mut CkUlong) -> CkRv,
>;
pub(crate) type FnCDecryptFinal =
    Option<unsafe extern "C" fn(CkSessionHandle, *mut CkByte, *mut CkUlong) -> CkRv>;
pub(crate) type FnCDigestInit =
    Option<unsafe extern "C" fn(CkSessionHandle, *mut CkMechanism) -> CkRv>;
pub(crate) type FnCDigest = Option<
    unsafe extern "C" fn(CkSessionHandle, *mut CkByte, CkUlong, *mut CkByte, *mut CkUlong) -> CkRv,
>;
pub(crate) type FnCDigestUpdate =
    Option<unsafe extern "C" fn(CkSessionHandle, *mut CkByte, CkUlong) -> CkRv>;
pub(crate) type FnCDigestKey =
    Option<unsafe extern "C" fn(CkSessionHandle, CkObjectHandle) -> CkRv>;
pub(crate) type FnCDigestFinal =
    Option<unsafe extern "C" fn(CkSessionHandle, *mut CkByte, *mut CkUlong) -> CkRv>;
pub(crate) type FnCSignInit =
    Option<unsafe extern "C" fn(CkSessionHandle, *mut CkMechanism, CkObjectHandle) -> CkRv>;
pub(crate) type FnCSign = Option<
    unsafe extern "C" fn(CkSessionHandle, *mut CkByte, CkUlong, *mut CkByte, *mut CkUlong) -> CkRv,
>;
pub(crate) type FnCSignUpdate =
    Option<unsafe extern "C" fn(CkSessionHandle, *mut CkByte, CkUlong) -> CkRv>;
pub(crate) type FnCSignFinal =
    Option<unsafe extern "C" fn(CkSessionHandle, *mut CkByte, *mut CkUlong) -> CkRv>;
pub(crate) type FnCSignRecoverInit =
    Option<unsafe extern "C" fn(CkSessionHandle, *mut CkMechanism, CkObjectHandle) -> CkRv>;
pub(crate) type FnCSignRecover = Option<
    unsafe extern "C" fn(CkSessionHandle, *mut CkByte, CkUlong, *mut CkByte, *mut CkUlong) -> CkRv,
>;
pub(crate) type FnCVerifyInit =
    Option<unsafe extern "C" fn(CkSessionHandle, *mut CkMechanism, CkObjectHandle) -> CkRv>;
pub(crate) type FnCVerify = Option<
    unsafe extern "C" fn(CkSessionHandle, *mut CkByte, CkUlong, *mut CkByte, CkUlong) -> CkRv,
>;
pub(crate) type FnCVerifyUpdate =
    Option<unsafe extern "C" fn(CkSessionHandle, *mut CkByte, CkUlong) -> CkRv>;
pub(crate) type FnCVerifyFinal =
    Option<unsafe extern "C" fn(CkSessionHandle, *mut CkByte, CkUlong) -> CkRv>;
pub(crate) type FnCVerifyRecoverInit =
    Option<unsafe extern "C" fn(CkSessionHandle, *mut CkMechanism, CkObjectHandle) -> CkRv>;
pub(crate) type FnCVerifyRecover = Option<
    unsafe extern "C" fn(CkSessionHandle, *mut CkByte, CkUlong, *mut CkByte, *mut CkUlong) -> CkRv,
>;
pub(crate) type FnCDualUpdate = Option<
    unsafe extern "C" fn(CkSessionHandle, *mut CkByte, CkUlong, *mut CkByte, *mut CkUlong) -> CkRv,
>;
pub(crate) type FnCGenerateKey = Option<
    unsafe extern "C" fn(
        CkSessionHandle,
        *mut CkMechanism,
        *mut CkAttribute,
        CkUlong,
        *mut CkObjectHandle,
    ) -> CkRv,
>;
pub(crate) type FnCGenerateKeyPair = Option<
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
>;
pub(crate) type FnCWrapKey = Option<
    unsafe extern "C" fn(
        CkSessionHandle,
        *mut CkMechanism,
        CkObjectHandle,
        CkObjectHandle,
        *mut CkByte,
        *mut CkUlong,
    ) -> CkRv,
>;
pub(crate) type FnCUnwrapKey = Option<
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
>;
pub(crate) type FnCDeriveKey = Option<
    unsafe extern "C" fn(
        CkSessionHandle,
        *mut CkMechanism,
        CkObjectHandle,
        *mut CkAttribute,
        CkUlong,
        *mut CkObjectHandle,
    ) -> CkRv,
>;
pub(crate) type FnCSeedRandom =
    Option<unsafe extern "C" fn(CkSessionHandle, *mut CkByte, CkUlong) -> CkRv>;
pub(crate) type FnCGenerateRandom =
    Option<unsafe extern "C" fn(CkSessionHandle, *mut CkByte, CkUlong) -> CkRv>;
pub(crate) type FnCGetFunctionStatus = Option<unsafe extern "C" fn(CkSessionHandle) -> CkRv>;
pub(crate) type FnCCancelFunction = Option<unsafe extern "C" fn(CkSessionHandle) -> CkRv>;
pub(crate) type FnCWaitForSlotEvent =
    Option<unsafe extern "C" fn(CkFlags, *mut CkSlotId, *mut c_void) -> CkRv>;
pub(crate) type FnCGetInterface = Option<
    unsafe extern "C" fn(*mut CkUtf8Char, *mut CkVersion, *mut *mut CkInterface, CkFlags) -> CkRv,
>;
pub(crate) type FnCSessionCancel = Option<unsafe extern "C" fn(CkSessionHandle, CkFlags) -> CkRv>;
pub(crate) type FnOpaque = Option<unsafe extern "C" fn() -> CkRv>;

#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy)]
pub(crate) struct CkFunctionList {
    pub(crate) version: CkVersion,
    pub(crate) c_initialize: FnCInitialize,
    pub(crate) c_finalize: FnCFinalize,
    pub(crate) c_get_info: FnCGetInfo,
    pub(crate) c_get_function_list: FnCGetFunctionList,
    pub(crate) c_get_slot_list: FnCGetSlotList,
    pub(crate) c_get_slot_info: FnCGetSlotInfo,
    pub(crate) c_get_token_info: FnCGetTokenInfo,
    pub(crate) c_get_mechanism_list: FnCGetMechanismList,
    pub(crate) c_get_mechanism_info: FnCGetMechanismInfo,
    pub(crate) c_init_token: FnCInitToken,
    pub(crate) c_init_pin: FnCInitPin,
    pub(crate) c_set_pin: FnCSetPin,
    pub(crate) c_open_session: FnCOpenSession,
    pub(crate) c_close_session: FnCCloseSession,
    pub(crate) c_close_all_sessions: FnCCloseAllSessions,
    pub(crate) c_get_session_info: FnCGetSessionInfo,
    pub(crate) c_get_operation_state: FnCGetOperationState,
    pub(crate) c_set_operation_state: FnCSetOperationState,
    pub(crate) c_login: FnCLogin,
    pub(crate) c_logout: FnCLogout,
    pub(crate) c_create_object: FnCCreateObject,
    pub(crate) c_copy_object: FnCCopyObject,
    pub(crate) c_destroy_object: FnCDestroyObject,
    pub(crate) c_get_object_size: FnCGetObjectSize,
    pub(crate) c_get_attribute_value: FnCGetAttributeValue,
    pub(crate) c_set_attribute_value: FnCSetAttributeValue,
    pub(crate) c_find_objects_init: FnCFindObjectsInit,
    pub(crate) c_find_objects: FnCFindObjects,
    pub(crate) c_find_objects_final: FnCFindObjectsFinal,
    pub(crate) c_encrypt_init: FnCEncryptInit,
    pub(crate) c_encrypt: FnCEncrypt,
    pub(crate) c_encrypt_update: FnCEncryptUpdate,
    pub(crate) c_encrypt_final: FnCEncryptFinal,
    pub(crate) c_decrypt_init: FnCDecryptInit,
    pub(crate) c_decrypt: FnCDecrypt,
    pub(crate) c_decrypt_update: FnCDecryptUpdate,
    pub(crate) c_decrypt_final: FnCDecryptFinal,
    pub(crate) c_digest_init: FnCDigestInit,
    pub(crate) c_digest: FnCDigest,
    pub(crate) c_digest_update: FnCDigestUpdate,
    pub(crate) c_digest_key: FnCDigestKey,
    pub(crate) c_digest_final: FnCDigestFinal,
    pub(crate) c_sign_init: FnCSignInit,
    pub(crate) c_sign: FnCSign,
    pub(crate) c_sign_update: FnCSignUpdate,
    pub(crate) c_sign_final: FnCSignFinal,
    pub(crate) c_sign_recover_init: FnCSignRecoverInit,
    pub(crate) c_sign_recover: FnCSignRecover,
    pub(crate) c_verify_init: FnCVerifyInit,
    pub(crate) c_verify: FnCVerify,
    pub(crate) c_verify_update: FnCVerifyUpdate,
    pub(crate) c_verify_final: FnCVerifyFinal,
    pub(crate) c_verify_recover_init: FnCVerifyRecoverInit,
    pub(crate) c_verify_recover: FnCVerifyRecover,
    pub(crate) c_digest_encrypt_update: FnCDualUpdate,
    pub(crate) c_decrypt_digest_update: FnCDualUpdate,
    pub(crate) c_sign_encrypt_update: FnCDualUpdate,
    pub(crate) c_decrypt_verify_update: FnCDualUpdate,
    pub(crate) c_generate_key: FnCGenerateKey,
    pub(crate) c_generate_key_pair: FnCGenerateKeyPair,
    pub(crate) c_wrap_key: FnCWrapKey,
    pub(crate) c_unwrap_key: FnCUnwrapKey,
    pub(crate) c_derive_key: FnCDeriveKey,
    pub(crate) c_seed_random: FnCSeedRandom,
    pub(crate) c_generate_random: FnCGenerateRandom,
    pub(crate) c_get_function_status: FnCGetFunctionStatus,
    pub(crate) c_cancel_function: FnCCancelFunction,
    pub(crate) c_wait_for_slot_event: FnCWaitForSlotEvent,
}

#[cfg_attr(windows, repr(C, packed(1)))]
#[cfg_attr(not(windows), repr(C))]
#[derive(Clone, Copy)]
pub(crate) struct CkFunctionList30 {
    pub(crate) base: CkFunctionList,
    pub(crate) c_get_interface_list: FnOpaque,
    pub(crate) c_get_interface: FnCGetInterface,
    pub(crate) c_login_user: FnOpaque,
    pub(crate) c_session_cancel: FnCSessionCancel,
    pub(crate) c_message_funcs: [FnOpaque; 20],
}

// NSS Secmod C ABI structures (normal #[repr(C)] alignment on all platforms)
#[repr(C)]
pub(crate) struct SecmodModuleList {
    pub(crate) next: *const Self,
    pub(crate) module: *const SecmodModule,
}

#[repr(C)]
pub(crate) struct SecmodModule {
    pub(crate) arena: *mut c_void,
    pub(crate) internal: c_int,
    pub(crate) loaded: c_int,
    pub(crate) is_fips: c_int,
    pub(crate) dll_name: *const c_char,
    pub(crate) common_name: *const c_char,
    pub(crate) library: *mut c_void,
    pub(crate) function_list: *mut c_void,
    pub(crate) ref_lock: *mut c_void,
    pub(crate) ref_count: c_int,
    pub(crate) slots: *const *const c_void,
    pub(crate) slot_count: c_int,
}

// Per-VM PKCS#11 module handle table
#[cfg(not(target_family = "wasm"))]
pub(crate) struct Pkcs11Module {
    pub(crate) fn_list: CkFunctionList,
    pub(crate) fn_list_30: Option<CkFunctionList30>,
    pub(crate) version: CkVersion,
    // Keep the loaded shared library alive for as long as function pointers are callable.
    _library: Library,
}

#[cfg(not(target_family = "wasm"))]
// SAFETY: Function pointers inside `CkFunctionList` refer to static code owned by `_library`.
unsafe impl Send for Pkcs11Module {}
#[cfg(not(target_family = "wasm"))]
// SAFETY: Cryptoki entrypoints are callable across threads for the lifetime of `_library`.
unsafe impl Sync for Pkcs11Module {}

#[cfg(not(target_family = "wasm"))]
impl fmt::Debug for Pkcs11Module {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Pkcs11Module")
            .field("version", &self.version)
            .field("has_v30", &self.fn_list_30.is_some())
            .finish_non_exhaustive()
    }
}

#[cfg(not(target_family = "wasm"))]
impl Pkcs11Module {
    fn open_library(path: &str) -> std::result::Result<Library, libloading::Error> {
        // A macOS provider can register pthread destructors that run after the VM drops its
        // module handle. Keep the image mapped so those native callbacks remain callable.
        #[cfg(target_os = "macos")]
        {
            let flags = libc::RTLD_LAZY | libc::RTLD_LOCAL | libc::RTLD_NODELETE;
            // SAFETY: Loads the configured Cryptoki provider and retains its executable image.
            unsafe { libloading::os::unix::Library::open(Some(path), flags) }.map(Library::from)
        }
        #[cfg(not(target_os = "macos"))]
        // SAFETY: Loads the requested PKCS#11 Cryptoki shared library.
        unsafe {
            Library::new(path)
        }
    }

    pub(crate) fn load(
        path: &str,
        custom_fn_list: Option<&str>,
    ) -> std::result::Result<Self, String> {
        let library = Self::open_library(path).map_err(|e| format!("{e}{path}"))?;

        if let Some(sym_name) = custom_fn_list {
            let mut sym_bytes = sym_name.as_bytes().to_vec();
            sym_bytes.push(0);
            // SAFETY: Resolves custom `C_GetFunctionList`-compatible symbol.
            let get_fn_list = unsafe {
                *library
                    .get::<unsafe extern "C" fn(*mut *mut CkFunctionList) -> CkRv>(
                        sym_bytes.as_slice(),
                    )
                    .map_err(|e| format!("{e}{path}"))?
            };
            let mut ptr: *mut CkFunctionList = std::ptr::null_mut();
            // SAFETY: Invokes custom function list getter.
            let rv = unsafe { get_fn_list(&raw mut ptr) };
            if rv != CKR_OK || ptr.is_null() {
                return Err(format!(
                    "PKCS#11 {sym_name} failed with CKR 0x{rv:x} for {path}"
                ));
            }
            // SAFETY: `ptr` points to a valid `CkFunctionList` inside `library`.
            let fn_list = unsafe { ptr.read_unaligned() };
            let version = fn_list.version;
            return Ok(Self {
                fn_list,
                fn_list_30: None,
                version,
                _library: library,
            });
        }

        // First try PKCS#11 v3.0 `C_GetInterface`.
        // SAFETY: Probing optional `C_GetInterface` symbol.
        let get_iface_opt = unsafe {
            library
                .get::<unsafe extern "C" fn(
                    *mut CkUtf8Char,
                    *mut CkVersion,
                    *mut *mut CkInterface,
                    CkFlags,
                ) -> CkRv>(b"C_GetInterface\0")
                .ok()
                .map(|sym| *sym)
        };
        if let Some(get_iface) = get_iface_opt {
            let mut p_iface: *mut CkInterface = std::ptr::null_mut();
            // SAFETY: Queries default Cryptoki interface.
            let rv = unsafe {
                get_iface(
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    &raw mut p_iface,
                    0,
                )
            };
            if rv == CKR_OK && !p_iface.is_null() {
                // SAFETY: `p_iface` is a valid `CkInterface` returned by `C_GetInterface`.
                let iface = unsafe { p_iface.read_unaligned() };
                if !iface.p_function_list.is_null() {
                    // SAFETY: `p_function_list` starts with a `CkFunctionList`.
                    let fn_list = unsafe {
                        iface
                            .p_function_list
                            .cast::<CkFunctionList>()
                            .read_unaligned()
                    };
                    let version = fn_list.version;
                    let fn_list_30 = (version.major >= 3).then(|| {
                        // SAFETY: Version 3.x interface returns a `CkFunctionList30`.
                        unsafe {
                            iface
                                .p_function_list
                                .cast::<CkFunctionList30>()
                                .read_unaligned()
                        }
                    });
                    return Ok(Self {
                        fn_list,
                        fn_list_30,
                        version,
                        _library: library,
                    });
                }
            }
        }

        // Fallback to standard `C_GetFunctionList`.
        // SAFETY: Resolves standard PKCS#11 `C_GetFunctionList`.
        let get_fn_list = unsafe {
            *library
                .get::<unsafe extern "C" fn(*mut *mut CkFunctionList) -> CkRv>(
                    b"C_GetFunctionList\0",
                )
                .map_err(|e| format!("{e}{path}"))?
        };
        let mut ptr: *mut CkFunctionList = std::ptr::null_mut();
        // SAFETY: Invokes `C_GetFunctionList`.
        let rv = unsafe { get_fn_list(&raw mut ptr) };
        if rv != CKR_OK || ptr.is_null() {
            return Err(format!(
                "PKCS#11 C_GetFunctionList failed with CKR 0x{rv:x} for {path}"
            ));
        }
        // SAFETY: `ptr` points to a valid `CkFunctionList`.
        let fn_list = unsafe { ptr.read_unaligned() };
        let version = fn_list.version;
        Ok(Self {
            fn_list,
            fn_list_30: None,
            version,
            _library: library,
        })
    }
}

pub(crate) struct Pkcs11State {
    next_handle: AtomicI64,
    debug: AtomicBool,
    #[cfg(not(target_family = "wasm"))]
    modules: RwLock<HashMap<i64, Arc<Pkcs11Module>>>,
}

impl Default for Pkcs11State {
    fn default() -> Self {
        Self {
            next_handle: AtomicI64::new(1),
            debug: AtomicBool::new(false),
            #[cfg(not(target_family = "wasm"))]
            modules: RwLock::new(HashMap::new()),
        }
    }
}

impl fmt::Debug for Pkcs11State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Pkcs11State")
            .field("next_handle", &self.next_handle.load(Ordering::Relaxed))
            .field("debug", &self.debug.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl Pkcs11State {
    pub(crate) fn set_debug(&self, enabled: bool) {
        self.debug.store(enabled, Ordering::Relaxed);
    }

    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn insert(&self, module: Pkcs11Module) -> i64 {
        let id = self.next_handle.fetch_add(1, Ordering::Relaxed);
        self.modules.write().insert(id, Arc::new(module));
        id
    }

    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn get(&self, id: i64) -> Option<Arc<Pkcs11Module>> {
        if id <= 0 {
            return None;
        }
        self.modules.read().get(&id).cloned()
    }

    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn remove(&self, id: i64) {
        if id > 0 {
            self.modules.write().remove(&id);
        }
    }
}

pub(crate) fn pkcs11_state<T: Thread + 'static>(thread: &T) -> Result<Arc<Pkcs11State>> {
    thread
        .vm()?
        .resource_manager()
        .get_or_init(Pkcs11State::default)
}

// Per-VM NSS Secmod library handle table
#[cfg(not(target_family = "wasm"))]
pub(crate) struct NssLibrary {
    pub(crate) library: Library,
}

#[cfg(not(target_family = "wasm"))]
impl fmt::Debug for NssLibrary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NssLibrary").finish_non_exhaustive()
    }
}

pub(crate) struct SecmodState {
    next_handle: AtomicI64,
    #[cfg(not(target_family = "wasm"))]
    libraries: RwLock<HashMap<i64, Arc<NssLibrary>>>,
}

impl Default for SecmodState {
    fn default() -> Self {
        Self {
            next_handle: AtomicI64::new(1),
            #[cfg(not(target_family = "wasm"))]
            libraries: RwLock::new(HashMap::new()),
        }
    }
}

impl fmt::Debug for SecmodState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecmodState")
            .field("next_handle", &self.next_handle.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl SecmodState {
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn insert(&self, library: Library) -> i64 {
        let id = self.next_handle.fetch_add(1, Ordering::Relaxed);
        self.libraries
            .write()
            .insert(id, Arc::new(NssLibrary { library }));
        id
    }

    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn get(&self, id: i64) -> Option<Arc<NssLibrary>> {
        if id <= 0 {
            return None;
        }
        self.libraries.read().get(&id).cloned()
    }
}

pub(crate) fn secmod_state<T: Thread + 'static>(thread: &T) -> Result<Arc<SecmodState>> {
    thread
        .vm()?
        .resource_manager()
        .get_or_init(SecmodState::default)
}

#[cfg(all(test, unix))]
impl Pkcs11Module {
    pub(crate) fn from_test_fns(
        fn_list: &CkFunctionList,
        fn_list_30: Option<&CkFunctionList30>,
        version: CkVersion,
    ) -> Self {
        let library = Library::from(libloading::os::unix::Library::this());
        Self {
            fn_list: *fn_list,
            fn_list_30: fn_list_30.copied(),
            version,
            _library: library,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_cryptoki_table_sizes() {
        assert_eq!(size_of::<CkVersion>(), 2);
        // 68 function pointers + 2-byte version (plus 6-byte padding on LP64 non-Windows)
        let fn_ptr_size = size_of::<FnCInitialize>();
        #[cfg(windows)]
        assert_eq!(size_of::<CkFunctionList>(), 2 + 68 * fn_ptr_size);
        #[cfg(not(windows))]
        assert_eq!(size_of::<CkFunctionList>(), fn_ptr_size + 68 * fn_ptr_size);
        assert_eq!(
            size_of::<CkFunctionList30>(),
            size_of::<CkFunctionList>() + 24 * fn_ptr_size
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_pkcs11_state_secmod_state_and_load_errors() {
        // Nonexistent library fails cleanly.
        assert!(Pkcs11Module::load("/nonexistent_pkcs11_test_lib.so", None).is_err());
        assert!(
            Pkcs11Module::load("/nonexistent_pkcs11_test_lib.so", Some("CustomGetFnList")).is_err()
        );
        // Existing system library without PKCS#11 symbols exercises both default and custom paths.
        #[cfg(target_os = "linux")]
        {
            assert!(Pkcs11Module::load("libc.so.6", None).is_err());
            assert!(Pkcs11Module::load("libc.so.6", Some("MissingSym")).is_err());
        }

        // SAFETY: `CkFunctionList` is a POD struct of Option<fn> and CkVersion where zero is valid.
        let fl: CkFunctionList = unsafe { std::mem::zeroed() };
        let module = Pkcs11Module::from_test_fns(
            &fl,
            None,
            CkVersion {
                major: 2,
                minor: 40,
            },
        );
        assert!(format!("{module:?}").contains("Pkcs11Module"));

        let state = Pkcs11State::default();
        state.set_debug(true);
        assert!(format!("{state:?}").contains("Pkcs11State"));
        assert!(state.get(0).is_none());
        assert!(state.get(-1).is_none());
        let id = state.insert(module);
        assert!(state.get(id).is_some());
        state.remove(0);
        state.remove(id);
        assert!(state.get(id).is_none());

        let secmod = SecmodState::default();
        assert!(format!("{secmod:?}").contains("SecmodState"));
        assert!(secmod.get(0).is_none());
        let lib = Library::from(libloading::os::unix::Library::this());
        let nss_id = secmod.insert(lib);
        let nss = secmod.get(nss_id).expect("nss lib");
        assert!(format!("{nss:?}").contains("NssLibrary"));
    }
}
