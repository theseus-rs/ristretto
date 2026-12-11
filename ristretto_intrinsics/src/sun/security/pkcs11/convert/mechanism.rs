#![expect(
    unsafe_code,
    reason = "Marshaling Java CK_MECHANISM objects to Cryptoki C structs uses raw pointers into owned buffers"
)]

use super::{
    ck_ulong_to_jlong, ck_ulong_to_usize, jlong_to_ck_ulong, new_byte_array, signed_to_bytes,
    usize_to_ck_ulong,
};
use crate::sun::security::pkcs11::ffi::{
    CkAesCtrParams, CkBbool, CkCcmParams, CkEcdh1DeriveParams, CkEcdh2DeriveParams, CkGcmParams,
    CkGcmParamsNoIvBits, CkHkdfParams, CkKeyDerivationStringData, CkMechanism, CkMechanismType,
    CkPbeParams, CkPkcs5Pbkd2Params, CkPkcs5Pbkd2Params2, CkRsaPkcsOaepParams, CkRsaPkcsPssParams,
    CkSalsa20Chacha20Poly1305Params, CkSsl3KeyMatOut, CkSsl3KeyMatParams,
    CkSsl3MasterKeyDeriveParams, CkSsl3RandomData, CkTls12ExtendedMasterKeyDeriveParams,
    CkTls12KeyMatParams, CkTls12MasterKeyDeriveParams, CkTlsMacParams, CkTlsPrfParams, CkUlong,
    CkVersion,
};
use ristretto_classloader::{FlatReference, Value};
use ristretto_types::JavaError::NullPointerException;
use ristretto_types::{Result, Thread};
use std::ffi::c_void;
use std::ptr;
use std::sync::Arc;

// Mechanism marshaling (all 28 OpenJDK parameter classes + write-backs)
enum MechWriteback {
    None,
    PbeIv {
        iv_buf_idx: usize,
    },
    Version {
        ver_buf_idx: usize,
    },
    KeyMat {
        out_buf_idx: usize,
        iv_client_idx: Option<usize>,
        iv_server_idx: Option<usize>,
    },
    TlsPrf {
        out_buf_idx: usize,
        out_len_idx: usize,
    },
}

pub(crate) struct NativeMechanism {
    pub(crate) mech: CkMechanism,
    pub(super) buffers: Vec<Box<[u8]>>,
    writeback: MechWriteback,
}

// SAFETY: All internal pointers inside `mech` point exclusively into owned `Box<[u8]>` buffers inside `self`.
unsafe impl Send for NativeMechanism {}

impl Drop for NativeMechanism {
    fn drop(&mut self) {
        for buf in &mut self.buffers {
            buf.fill(0);
        }
    }
}

fn push_bytes(buffers: &mut Vec<Box<[u8]>>, data: Vec<u8>) -> (*mut u8, CkUlong, usize) {
    let len = usize_to_ck_ulong(data.len());
    let mut boxed = data.into_boxed_slice();
    let ptr = if boxed.is_empty() {
        ptr::null_mut()
    } else {
        boxed.as_mut_ptr()
    };
    let idx = buffers.len();
    buffers.push(boxed);
    (ptr, len, idx)
}

fn push_struct<T: Copy>(buffers: &mut Vec<Box<[u8]>>, value: T) -> (*mut T, CkUlong, usize) {
    let len = size_of::<T>();
    let mut raw = vec![0u8; len].into_boxed_slice();
    // SAFETY: `raw` is a fresh byte buffer of exact size `size_of::<T>()`.
    unsafe {
        ptr::copy_nonoverlapping((&raw const value).cast::<u8>(), raw.as_mut_ptr(), len);
    }
    let ptr = raw.as_mut_ptr().cast::<T>();
    let idx = buffers.len();
    buffers.push(raw);
    (ptr, usize_to_ck_ulong(len), idx)
}

fn read_opt_byte_array(val: &Value) -> Result<Option<Vec<u8>>> {
    if val.is_null() {
        return Ok(None);
    }
    Ok(Some(signed_to_bytes(&val.as_byte_vec_ref()?)))
}

fn read_opt_byte_or_char_array(val: &Value) -> Result<Option<Vec<u8>>> {
    if val.is_null() {
        return Ok(None);
    }
    let reference = val.as_reference()?;
    match &*reference {
        FlatReference::ByteArray(arr) => Ok(Some(signed_to_bytes(arr))),
        FlatReference::CharArray(arr) => Ok(Some(arr.iter().map(|&c| (c & 0xFF) as u8).collect())),
        _ => Ok(None),
    }
}

fn push_opt_bytes(buffers: &mut Vec<Box<[u8]>>, opt: Option<Vec<u8>>) -> (*mut u8, CkUlong) {
    match opt {
        Some(v) if !v.is_empty() => {
            let (ptr, len, _) = push_bytes(buffers, v);
            (ptr, len)
        }
        _ => (ptr::null_mut(), 0),
    }
}

fn read_ssl3_random(val: &Value, buffers: &mut Vec<Box<[u8]>>) -> Result<CkSsl3RandomData> {
    if val.is_null() {
        return Ok(CkSsl3RandomData {
            p_client_random: ptr::null_mut(),
            ul_client_random_len: 0,
            p_server_random: ptr::null_mut(),
            ul_server_random_len: 0,
        });
    }
    let obj = val.as_object_ref()?;
    let client = read_opt_byte_array(&obj.value("pClientRandom")?)?;
    let server = read_opt_byte_array(&obj.value("pServerRandom")?)?;
    let (p_client, ul_client) = push_opt_bytes(buffers, client);
    let (p_server, ul_server) = push_opt_bytes(buffers, server);
    Ok(CkSsl3RandomData {
        p_client_random: p_client,
        ul_client_random_len: ul_client,
        p_server_random: p_server,
        ul_server_random_len: ul_server,
    })
}

fn read_opt_ck_version(
    val: &Value,
    buffers: &mut Vec<Box<[u8]>>,
) -> Result<(*mut CkVersion, Option<usize>)> {
    if val.is_null() {
        return Ok((ptr::null_mut(), None));
    }
    let obj = val.as_object_ref()?;
    let major = u8::try_from(obj.value("major")?.as_i32()? & 0xFF).unwrap_or(0);
    let minor = u8::try_from(obj.value("minor")?.as_i32()? & 0xFF).unwrap_or(0);
    let (ptr, _, idx) = push_struct(buffers, CkVersion { major, minor });
    Ok((ptr, Some(idx)))
}

impl NativeMechanism {
    #[expect(clippy::too_many_lines)]
    pub(crate) fn from_java(j_mech: &Value, gcm_no_iv_bits: bool) -> Result<Self> {
        if j_mech.is_null() {
            return Err(NullPointerException(Some("CK_MECHANISM is null".to_string())).into());
        }
        let (mech_id, param_val) = {
            let obj = j_mech.as_object_ref()?;
            (obj.value("mechanism")?.as_i64()?, obj.value("pParameter")?)
        };
        let ck_mech_id: CkMechanismType = jlong_to_ck_ulong(mech_id);
        let mut buffers: Vec<Box<[u8]>> = Vec::new();
        let mut writeback = MechWriteback::None;

        if param_val.is_null() {
            return Ok(Self {
                mech: CkMechanism {
                    mechanism: ck_mech_id,
                    p_parameter: ptr::null_mut(),
                    ul_parameter_len: 0,
                },
                buffers,
                writeback,
            });
        }

        let (p_param, ul_len): (*mut c_void, CkUlong) = {
            let reference = param_val.as_reference()?;
            match &*reference {
                FlatReference::ByteArray(arr) => {
                    let bytes = signed_to_bytes(arr);
                    let (p, l, _) = push_bytes(&mut buffers, bytes);
                    (p.cast(), l)
                }
                FlatReference::Object(obj) => {
                    let class_name = obj.class().name();
                    match class_name {
                        "java/lang/Long" => {
                            let val = jlong_to_ck_ulong(obj.value("value")?.as_i64()?);
                            let (p, l, _) = push_struct(&mut buffers, val);
                            (p.cast(), l)
                        }
                        "sun/security/pkcs11/wrapper/CK_VERSION" => {
                            let major =
                                u8::try_from(obj.value("major")?.as_i32()? & 0xFF).unwrap_or(0);
                            let minor =
                                u8::try_from(obj.value("minor")?.as_i32()? & 0xFF).unwrap_or(0);
                            let (p, l, _) = push_struct(&mut buffers, CkVersion { major, minor });
                            (p.cast(), l)
                        }
                        "sun/security/pkcs11/wrapper/CK_AES_CTR_PARAMS" => {
                            let bits = jlong_to_ck_ulong(obj.value("ulCounterBits")?.as_i64()?);
                            let mut cb = [0u8; 16];
                            if let Some(src) = read_opt_byte_array(&obj.value("cb")?)? {
                                for (dst, &byte) in cb.iter_mut().zip(src.iter()) {
                                    *dst = byte;
                                }
                            }
                            let (p, l, _) = push_struct(
                                &mut buffers,
                                CkAesCtrParams {
                                    ul_counter_bits: bits,
                                    cb,
                                },
                            );
                            (p.cast(), l)
                        }
                        "sun/security/pkcs11/wrapper/CK_GCM_PARAMS" => {
                            let iv = read_opt_byte_array(&obj.value("iv")?)?;
                            let aad = read_opt_byte_array(&obj.value("aad")?)?;
                            let tag_bits = jlong_to_ck_ulong(obj.value("tagBits")?.as_i64()?);
                            let (p_iv, ul_iv_len) = push_opt_bytes(&mut buffers, iv);
                            let (p_aad, ul_aad_len) = push_opt_bytes(&mut buffers, aad);
                            if gcm_no_iv_bits {
                                let (p, l, _) = push_struct(
                                    &mut buffers,
                                    CkGcmParamsNoIvBits {
                                        p_iv,
                                        ul_iv_len,
                                        p_aad,
                                        ul_aad_len,
                                        ul_tag_bits: tag_bits,
                                    },
                                );
                                (p.cast(), l)
                            } else {
                                let (p, l, _) = push_struct(
                                    &mut buffers,
                                    CkGcmParams {
                                        p_iv,
                                        ul_iv_len,
                                        ul_iv_bits: ul_iv_len << 3,
                                        p_aad,
                                        ul_aad_len,
                                        ul_tag_bits: tag_bits,
                                    },
                                );
                                (p.cast(), l)
                            }
                        }
                        "sun/security/pkcs11/wrapper/CK_CCM_PARAMS" => {
                            let data_len = jlong_to_ck_ulong(obj.value("dataLen")?.as_i64()?);
                            let nonce = read_opt_byte_array(&obj.value("nonce")?)?;
                            let aad = read_opt_byte_array(&obj.value("aad")?)?;
                            let mac_len = jlong_to_ck_ulong(obj.value("macLen")?.as_i64()?);
                            let (p_nonce, ul_nonce_len) = push_opt_bytes(&mut buffers, nonce);
                            let (p_aad, ul_aad_len) = push_opt_bytes(&mut buffers, aad);
                            let (p, l, _) = push_struct(
                                &mut buffers,
                                CkCcmParams {
                                    ul_data_len: data_len,
                                    p_nonce,
                                    ul_nonce_len,
                                    p_aad,
                                    ul_aad_len,
                                    ul_mac_len: mac_len,
                                },
                            );
                            (p.cast(), l)
                        }
                        "sun/security/pkcs11/wrapper/CK_SALSA20_CHACHA20_POLY1305_PARAMS" => {
                            let nonce = read_opt_byte_array(&obj.value("nonce")?)?;
                            let aad = read_opt_byte_array(&obj.value("aad")?)?;
                            let (p_nonce, ul_nonce_len) = push_opt_bytes(&mut buffers, nonce);
                            let (p_aad, ul_aad_len) = push_opt_bytes(&mut buffers, aad);
                            let (p, l, _) = push_struct(
                                &mut buffers,
                                CkSalsa20Chacha20Poly1305Params {
                                    p_nonce,
                                    ul_nonce_len,
                                    p_aad,
                                    ul_aad_len,
                                },
                            );
                            (p.cast(), l)
                        }
                        "sun/security/pkcs11/wrapper/CK_RSA_PKCS_OAEP_PARAMS" => {
                            let hash_alg = jlong_to_ck_ulong(obj.value("hashAlg")?.as_i64()?);
                            let mgf = jlong_to_ck_ulong(obj.value("mgf")?.as_i64()?);
                            let source = jlong_to_ck_ulong(obj.value("source")?.as_i64()?);
                            let src_data = read_opt_byte_array(&obj.value("pSourceData")?)?;
                            let (p_src, ul_src) = push_opt_bytes(&mut buffers, src_data);
                            let (p, l, _) = push_struct(
                                &mut buffers,
                                CkRsaPkcsOaepParams {
                                    hash_alg,
                                    mgf,
                                    source,
                                    p_source_data: p_src.cast(),
                                    ul_source_data_len: ul_src,
                                },
                            );
                            (p.cast(), l)
                        }
                        "sun/security/pkcs11/wrapper/CK_RSA_PKCS_PSS_PARAMS" => {
                            let hash_alg = jlong_to_ck_ulong(obj.value("hashAlg")?.as_i64()?);
                            let mgf = jlong_to_ck_ulong(obj.value("mgf")?.as_i64()?);
                            let s_len = jlong_to_ck_ulong(obj.value("sLen")?.as_i64()?);
                            let (p, l, _) = push_struct(
                                &mut buffers,
                                CkRsaPkcsPssParams {
                                    hash_alg,
                                    mgf,
                                    s_len,
                                },
                            );
                            (p.cast(), l)
                        }
                        "sun/security/pkcs11/wrapper/CK_ECDH1_DERIVE_PARAMS"
                        | "sun/security/pkcs11/wrapper/CK_X9_42_DH1_DERIVE_PARAMS" => {
                            let kdf = jlong_to_ck_ulong(obj.value("kdf")?.as_i64()?);
                            let shared = if class_name.contains("ECDH1") {
                                read_opt_byte_array(&obj.value("pSharedData")?)?
                            } else {
                                read_opt_byte_array(&obj.value("pOtherInfo")?)?
                            };
                            let pub_data = read_opt_byte_array(&obj.value("pPublicData")?)?;
                            let (p_shared, ul_shared) = push_opt_bytes(&mut buffers, shared);
                            let (p_pub, ul_pub) = push_opt_bytes(&mut buffers, pub_data);
                            let (p, l, _) = push_struct(
                                &mut buffers,
                                CkEcdh1DeriveParams {
                                    kdf,
                                    ul_shared_data_len: ul_shared,
                                    p_shared_data: p_shared,
                                    ul_public_data_len: ul_pub,
                                    p_public_data: p_pub,
                                },
                            );
                            (p.cast(), l)
                        }
                        "sun/security/pkcs11/wrapper/CK_ECDH2_DERIVE_PARAMS"
                        | "sun/security/pkcs11/wrapper/CK_X9_42_DH2_DERIVE_PARAMS" => {
                            let kdf = jlong_to_ck_ulong(obj.value("kdf")?.as_i64()?);
                            let shared = if class_name.contains("ECDH2") {
                                read_opt_byte_array(&obj.value("pSharedData")?)?
                            } else {
                                read_opt_byte_array(&obj.value("pOtherInfo")?)?
                            };
                            let pub_data = read_opt_byte_array(&obj.value("pPublicData")?)?;
                            let priv_len =
                                jlong_to_ck_ulong(obj.value("ulPrivateDataLen")?.as_i64()?);
                            let h_priv = jlong_to_ck_ulong(obj.value("hPrivateData")?.as_i64()?);
                            let pub_data2 = read_opt_byte_array(&obj.value("pPublicData2")?)?;
                            let (p_shared, ul_shared) = push_opt_bytes(&mut buffers, shared);
                            let (p_pub, ul_pub) = push_opt_bytes(&mut buffers, pub_data);
                            let (p_pub2, ul_pub2) = push_opt_bytes(&mut buffers, pub_data2);
                            let (p, l, _) = push_struct(
                                &mut buffers,
                                CkEcdh2DeriveParams {
                                    kdf,
                                    ul_shared_data_len: ul_shared,
                                    p_shared_data: p_shared,
                                    ul_public_data_len: ul_pub,
                                    p_public_data: p_pub,
                                    ul_private_data_len: priv_len,
                                    h_private_data: h_priv,
                                    ul_public_data_len2: ul_pub2,
                                    p_public_data2: p_pub2,
                                },
                            );
                            (p.cast(), l)
                        }
                        "sun/security/pkcs11/wrapper/CK_PBE_PARAMS" => {
                            let iv = read_opt_byte_or_char_array(&obj.value("pInitVector")?)?;
                            let pw = read_opt_byte_or_char_array(&obj.value("pPassword")?)?;
                            let salt = read_opt_byte_or_char_array(&obj.value("pSalt")?)?;
                            let iter = jlong_to_ck_ulong(obj.value("ulIteration")?.as_i64()?);
                            let p_iv = match iv {
                                Some(v) if !v.is_empty() => {
                                    let (p, _, idx) = push_bytes(&mut buffers, v);
                                    writeback = MechWriteback::PbeIv { iv_buf_idx: idx };
                                    p
                                }
                                _ => ptr::null_mut(),
                            };
                            let (p_pw, ul_pw) = push_opt_bytes(&mut buffers, pw);
                            let (p_salt, ul_salt) = push_opt_bytes(&mut buffers, salt);
                            let (p, l, _) = push_struct(
                                &mut buffers,
                                CkPbeParams {
                                    p_init_vector: p_iv,
                                    p_password: p_pw,
                                    ul_password_len: ul_pw,
                                    p_salt,
                                    ul_salt_len: ul_salt,
                                    ul_iteration: iter,
                                },
                            );
                            (p.cast(), l)
                        }
                        "sun/security/pkcs11/wrapper/CK_PKCS5_PBKD2_PARAMS" => {
                            let salt_source = jlong_to_ck_ulong(obj.value("saltSource")?.as_i64()?);
                            let salt_data = read_opt_byte_array(&obj.value("pSaltSourceData")?)?;
                            let iterations = jlong_to_ck_ulong(obj.value("iterations")?.as_i64()?);
                            let prf = jlong_to_ck_ulong(obj.value("prf")?.as_i64()?);
                            let prf_data = read_opt_byte_array(&obj.value("pPrfData")?)?;
                            let pw = obj
                                .value("pPassword")
                                .ok()
                                .map(|v| read_opt_byte_or_char_array(&v))
                                .transpose()?
                                .flatten();
                            let (p_salt, ul_salt) = push_opt_bytes(&mut buffers, salt_data);
                            let (p_prf, ul_prf) = push_opt_bytes(&mut buffers, prf_data);
                            let (p_pw, ul_pw_ptr) = match pw {
                                Some(v) => {
                                    let (p, l, _) = push_bytes(&mut buffers, v);
                                    let (l_ptr, _, _) = push_struct(&mut buffers, l);
                                    (p, l_ptr)
                                }
                                None => (ptr::null_mut(), ptr::null_mut()),
                            };
                            let (p, l, _) = push_struct(
                                &mut buffers,
                                CkPkcs5Pbkd2Params {
                                    salt_source,
                                    p_salt_source_data: p_salt.cast(),
                                    ul_salt_source_data_len: ul_salt,
                                    iterations,
                                    prf,
                                    p_prf_data: p_prf.cast(),
                                    ul_prf_data_len: ul_prf,
                                    p_password: p_pw,
                                    ul_password_len: ul_pw_ptr,
                                },
                            );
                            (p.cast(), l)
                        }
                        "sun/security/pkcs11/wrapper/CK_PKCS5_PBKD2_PARAMS2" => {
                            let salt_source = jlong_to_ck_ulong(obj.value("saltSource")?.as_i64()?);
                            let salt_data = read_opt_byte_array(&obj.value("pSaltSourceData")?)?;
                            let iterations = jlong_to_ck_ulong(obj.value("iterations")?.as_i64()?);
                            let prf = jlong_to_ck_ulong(obj.value("prf")?.as_i64()?);
                            let prf_data = read_opt_byte_array(&obj.value("pPrfData")?)?;
                            let pw = obj
                                .value("pPassword")
                                .ok()
                                .map(|v| read_opt_byte_or_char_array(&v))
                                .transpose()?
                                .flatten();
                            let (p_salt, ul_salt) = push_opt_bytes(&mut buffers, salt_data);
                            let (p_prf, ul_prf) = push_opt_bytes(&mut buffers, prf_data);
                            let (p_pw, ul_pw) = push_opt_bytes(&mut buffers, pw);
                            let (p, l, _) = push_struct(
                                &mut buffers,
                                CkPkcs5Pbkd2Params2 {
                                    salt_source,
                                    p_salt_source_data: p_salt.cast(),
                                    ul_salt_source_data_len: ul_salt,
                                    iterations,
                                    prf,
                                    p_prf_data: p_prf.cast(),
                                    ul_prf_data_len: ul_prf,
                                    p_password: p_pw,
                                    ul_password_len: ul_pw,
                                },
                            );
                            (p.cast(), l)
                        }
                        "sun/security/pkcs11/wrapper/CK_SSL3_MASTER_KEY_DERIVE_PARAMS" => {
                            let random_info =
                                read_ssl3_random(&obj.value("RandomInfo")?, &mut buffers)?;
                            let (p_version, ver_idx) =
                                read_opt_ck_version(&obj.value("pVersion")?, &mut buffers)?;
                            if let Some(idx) = ver_idx {
                                writeback = MechWriteback::Version { ver_buf_idx: idx };
                            }
                            let (p, l, _) = push_struct(
                                &mut buffers,
                                CkSsl3MasterKeyDeriveParams {
                                    random_info,
                                    p_version,
                                },
                            );
                            (p.cast(), l)
                        }
                        "sun/security/pkcs11/wrapper/CK_TLS12_MASTER_KEY_DERIVE_PARAMS" => {
                            let random_info =
                                read_ssl3_random(&obj.value("RandomInfo")?, &mut buffers)?;
                            let (p_version, ver_idx) =
                                read_opt_ck_version(&obj.value("pVersion")?, &mut buffers)?;
                            let prf_hash =
                                jlong_to_ck_ulong(obj.value("prfHashMechanism")?.as_i64()?);
                            if let Some(idx) = ver_idx {
                                writeback = MechWriteback::Version { ver_buf_idx: idx };
                            }
                            let (p, l, _) = push_struct(
                                &mut buffers,
                                CkTls12MasterKeyDeriveParams {
                                    random_info,
                                    p_version,
                                    prf_hash_mechanism: prf_hash,
                                },
                            );
                            (p.cast(), l)
                        }
                        "sun/security/pkcs11/wrapper/CK_TLS12_EXTENDED_MASTER_KEY_DERIVE_PARAMS" => {
                            let prf_hash =
                                jlong_to_ck_ulong(obj.value("prfHashMechanism")?.as_i64()?);
                            let hash = read_opt_byte_array(&obj.value("pSessionHash")?)?;
                            let (p_hash, ul_hash) = push_opt_bytes(&mut buffers, hash);
                            let (p_version, ver_idx) =
                                read_opt_ck_version(&obj.value("pVersion")?, &mut buffers)?;
                            if let Some(idx) = ver_idx {
                                writeback = MechWriteback::Version { ver_buf_idx: idx };
                            }
                            let (p, l, _) = push_struct(
                                &mut buffers,
                                CkTls12ExtendedMasterKeyDeriveParams {
                                    prf_hash_mechanism: prf_hash,
                                    p_session_hash: p_hash,
                                    ul_session_hash_len: ul_hash,
                                    p_version,
                                },
                            );
                            (p.cast(), l)
                        }
                        "sun/security/pkcs11/wrapper/CK_SSL3_KEY_MAT_PARAMS"
                        | "sun/security/pkcs11/wrapper/CK_TLS12_KEY_MAT_PARAMS" => {
                            let mac_bits =
                                jlong_to_ck_ulong(obj.value("ulMacSizeInBits")?.as_i64()?);
                            let key_bits =
                                jlong_to_ck_ulong(obj.value("ulKeySizeInBits")?.as_i64()?);
                            let iv_bits = jlong_to_ck_ulong(obj.value("ulIVSizeInBits")?.as_i64()?);
                            let is_export = CkBbool::from(obj.value("bIsExport")?.as_bool()?);
                            let random_info =
                                read_ssl3_random(&obj.value("RandomInfo")?, &mut buffers)?;
                            let iv_bytes = ck_ulong_to_usize(iv_bits) / 8;
                            let (client_iv_ptr, client_iv_idx) = if iv_bytes > 0 {
                                let (p, _, idx) = push_bytes(&mut buffers, vec![0u8; iv_bytes]);
                                (p, Some(idx))
                            } else {
                                (ptr::null_mut(), None)
                            };
                            let (server_iv_ptr, server_iv_idx) = if iv_bytes > 0 {
                                let (p, _, idx) = push_bytes(&mut buffers, vec![0u8; iv_bytes]);
                                (p, Some(idx))
                            } else {
                                (ptr::null_mut(), None)
                            };
                            let (p_out, _, out_idx) = push_struct(
                                &mut buffers,
                                CkSsl3KeyMatOut {
                                    h_client_mac_secret: 0,
                                    h_server_mac_secret: 0,
                                    h_client_key: 0,
                                    h_server_key: 0,
                                    p_iv_client: client_iv_ptr,
                                    p_iv_server: server_iv_ptr,
                                },
                            );
                            writeback = MechWriteback::KeyMat {
                                out_buf_idx: out_idx,
                                iv_client_idx: client_iv_idx,
                                iv_server_idx: server_iv_idx,
                            };
                            if class_name.contains("TLS12") {
                                let prf_hash =
                                    jlong_to_ck_ulong(obj.value("prfHashMechanism")?.as_i64()?);
                                let (p, l, _) = push_struct(
                                    &mut buffers,
                                    CkTls12KeyMatParams {
                                        ul_mac_size_in_bits: mac_bits,
                                        ul_key_size_in_bits: key_bits,
                                        ul_iv_size_in_bits: iv_bits,
                                        b_is_export: is_export,
                                        random_info,
                                        p_returned_key_material: p_out,
                                        prf_hash_mechanism: prf_hash,
                                    },
                                );
                                (p.cast(), l)
                            } else {
                                let (p, l, _) = push_struct(
                                    &mut buffers,
                                    CkSsl3KeyMatParams {
                                        ul_mac_size_in_bits: mac_bits,
                                        ul_key_size_in_bits: key_bits,
                                        ul_iv_size_in_bits: iv_bits,
                                        b_is_export: is_export,
                                        random_info,
                                        p_returned_key_material: p_out,
                                    },
                                );
                                (p.cast(), l)
                            }
                        }
                        "sun/security/pkcs11/wrapper/CK_TLS_MAC_PARAMS" => {
                            let prf_mech = jlong_to_ck_ulong(obj.value("prfMechanism")?.as_i64()?);
                            let mac_len = jlong_to_ck_ulong(obj.value("ulMacLength")?.as_i64()?);
                            let server_or_client =
                                jlong_to_ck_ulong(obj.value("ulServerOrClient")?.as_i64()?);
                            let (p, l, _) = push_struct(
                                &mut buffers,
                                CkTlsMacParams {
                                    prf_hash_mechanism: prf_mech,
                                    ul_mac_length: mac_len,
                                    ul_server_or_client: server_or_client,
                                },
                            );
                            (p.cast(), l)
                        }
                        "sun/security/pkcs11/wrapper/CK_TLS_PRF_PARAMS" => {
                            let seed = read_opt_byte_array(&obj.value("pSeed")?)?;
                            let label = read_opt_byte_array(&obj.value("pLabel")?)?;
                            let out = read_opt_byte_array(&obj.value("pOutput")?)?;
                            let (p_seed, ul_seed) = push_opt_bytes(&mut buffers, seed);
                            let (p_label, ul_label) = push_opt_bytes(&mut buffers, label);
                            let out_vec = out.unwrap_or_default();
                            let (p_out, ul_out, out_idx) = push_bytes(&mut buffers, out_vec);
                            let (p_out_len, _, out_len_idx) = push_struct(&mut buffers, ul_out);
                            writeback = MechWriteback::TlsPrf {
                                out_buf_idx: out_idx,
                                out_len_idx,
                            };
                            let (p, l, _) = push_struct(
                                &mut buffers,
                                CkTlsPrfParams {
                                    p_seed,
                                    ul_seed_len: ul_seed,
                                    p_label,
                                    ul_label_len: ul_label,
                                    p_output: p_out,
                                    pul_output_len: p_out_len,
                                },
                            );
                            (p.cast(), l)
                        }
                        "sun/security/pkcs11/wrapper/CK_HKDF_PARAMS" => {
                            let b_extract = CkBbool::from(obj.value("bExtract")?.as_bool()?);
                            let b_expand = CkBbool::from(obj.value("bExpand")?.as_bool()?);
                            let prf_hash =
                                jlong_to_ck_ulong(obj.value("prfHashMechanism")?.as_i64()?);
                            let salt_type = jlong_to_ck_ulong(obj.value("ulSaltType")?.as_i64()?);
                            let salt = read_opt_byte_array(&obj.value("pSalt")?)?;
                            let h_salt_key = jlong_to_ck_ulong(obj.value("hSaltKey")?.as_i64()?);
                            let info = read_opt_byte_array(&obj.value("pInfo")?)?;
                            let (p_salt, ul_salt) = push_opt_bytes(&mut buffers, salt);
                            let (p_info, ul_info) = push_opt_bytes(&mut buffers, info);
                            let (p, l, _) = push_struct(
                                &mut buffers,
                                CkHkdfParams {
                                    b_extract,
                                    b_expand,
                                    prf_hash_mechanism: prf_hash,
                                    ul_salt_type: salt_type,
                                    p_salt,
                                    ul_salt_len: ul_salt,
                                    h_salt_key,
                                    p_info,
                                    ul_info_len: ul_info,
                                },
                            );
                            (p.cast(), l)
                        }
                        "sun/security/pkcs11/wrapper/CK_KEY_DERIVATION_STRING_DATA" => {
                            let data = read_opt_byte_array(&obj.value("pData")?)?;
                            let (p_data, ul_len) = push_opt_bytes(&mut buffers, data);
                            let (p, l, _) = push_struct(
                                &mut buffers,
                                CkKeyDerivationStringData { p_data, ul_len },
                            );
                            (p.cast(), l)
                        }
                        _ => (ptr::null_mut(), 0),
                    }
                }
                _ => (ptr::null_mut(), 0),
            }
        };

        Ok(Self {
            mech: CkMechanism {
                mechanism: ck_mech_id,
                p_parameter: p_param,
                ul_parameter_len: ul_len,
            },
            buffers,
            writeback,
        })
    }

    /// Perform output write-backs after `C_GenerateKey` or `C_DeriveKey` succeeds.
    #[expect(clippy::too_many_lines)]
    pub(crate) async fn write_back<T: Thread + 'static>(
        self,
        thread: &Arc<T>,
        j_mech: &Value,
    ) -> Result<()> {
        if j_mech.is_null() {
            return Ok(());
        }
        let param_val = j_mech.as_object_ref()?.value("pParameter")?;
        if param_val.is_null() {
            return Ok(());
        }

        match self.writeback {
            MechWriteback::None => {}
            MechWriteback::PbeIv { iv_buf_idx } => {
                if let Some(iv_bytes) = self.buffers.get(iv_buf_idx) {
                    let iv_field = param_val.as_object_ref()?.value("pInitVector")?;
                    if !iv_field.is_null() {
                        let is_char_arr =
                            matches!(&*iv_field.as_reference()?, FlatReference::CharArray(_));
                        if is_char_arr {
                            let mut target = iv_field.as_char_vec_mut()?;
                            for (dst, &src) in target.iter_mut().zip(iv_bytes.iter()) {
                                *dst = u16::from(src);
                            }
                        } else {
                            let mut target = iv_field.as_byte_vec_mut()?;
                            for (dst, &src) in target.iter_mut().zip(iv_bytes.iter()) {
                                *dst = src.cast_signed();
                            }
                        }
                    }
                }
            }
            MechWriteback::Version { ver_buf_idx } => {
                if let Some(raw) = self.buffers.get(ver_buf_idx)
                    && raw.len() >= size_of::<CkVersion>()
                {
                    // SAFETY: Buffer holds a `CkVersion`.
                    let ver = unsafe { ptr::read_unaligned(raw.as_ptr().cast::<CkVersion>()) };
                    let ver_field = param_val.as_object_ref()?.value("pVersion")?;
                    if !ver_field.is_null() {
                        let mut ver_obj = ver_field.as_object_mut()?;
                        ver_obj.set_value("major", Value::Int(i32::from(ver.major)))?;
                        ver_obj.set_value("minor", Value::Int(i32::from(ver.minor)))?;
                    }
                }
            }
            MechWriteback::KeyMat {
                out_buf_idx,
                iv_client_idx,
                iv_server_idx,
            } => {
                let extracted = self.buffers.get(out_buf_idx).and_then(|raw| {
                    if raw.len() < size_of::<CkSsl3KeyMatOut>() {
                        return None;
                    }
                    // SAFETY: Buffer holds a `CkSsl3KeyMatOut`.
                    let out =
                        unsafe { ptr::read_unaligned(raw.as_ptr().cast::<CkSsl3KeyMatOut>()) };
                    Some((
                        ck_ulong_to_jlong(out.h_client_mac_secret),
                        ck_ulong_to_jlong(out.h_server_mac_secret),
                        ck_ulong_to_jlong(out.h_client_key),
                        ck_ulong_to_jlong(out.h_server_key),
                        iv_client_idx.and_then(|i| self.buffers.get(i).map(|b| b.to_vec())),
                        iv_server_idx.and_then(|i| self.buffers.get(i).map(|b| b.to_vec())),
                    ))
                });
                if let Some((
                    h_client_mac,
                    h_server_mac,
                    h_client_key,
                    h_server_key,
                    iv_client,
                    iv_server,
                )) = extracted
                {
                    let client_iv_val = match iv_client {
                        Some(b) => new_byte_array(thread, &b).await?,
                        None => Value::Object(None),
                    };
                    let server_iv_val = match iv_server {
                        Some(b) => new_byte_array(thread, &b).await?,
                        None => Value::Object(None),
                    };
                    let mut mat_out = param_val.as_object_ref()?.value("pReturnedKeyMaterial")?;
                    if mat_out.is_null() {
                        mat_out = thread
                            .object("sun/security/pkcs11/wrapper/CK_SSL3_KEY_MAT_OUT", "", &[])
                            .await?;
                        param_val
                            .as_object_mut()?
                            .set_value("pReturnedKeyMaterial", mat_out.clone())?;
                    }
                    let mut out_obj = mat_out.as_object_mut()?;
                    out_obj.set_value("hClientMacSecret", Value::Long(h_client_mac))?;
                    out_obj.set_value("hServerMacSecret", Value::Long(h_server_mac))?;
                    out_obj.set_value("hClientKey", Value::Long(h_client_key))?;
                    out_obj.set_value("hServerKey", Value::Long(h_server_key))?;
                    out_obj.set_value("pIVClient", client_iv_val)?;
                    out_obj.set_value("pIVServer", server_iv_val)?;
                }
            }
            MechWriteback::TlsPrf {
                out_buf_idx,
                out_len_idx,
            } => {
                if let (Some(out_buf), Some(len_buf)) =
                    (self.buffers.get(out_buf_idx), self.buffers.get(out_len_idx))
                    && len_buf.len() >= size_of::<CkUlong>()
                {
                    // SAFETY: `len_buf` holds a `CkUlong`.
                    let actual_len =
                        unsafe { ptr::read_unaligned(len_buf.as_ptr().cast::<CkUlong>()) };
                    let count = ck_ulong_to_usize(actual_len).min(out_buf.len());
                    let out_field = param_val.as_object_ref()?.value("pOutput")?;
                    if !out_field.is_null() {
                        let mut target = out_field.as_byte_vec_mut()?;
                        for (dst, &src) in target.iter_mut().zip(out_buf.iter().take(count)) {
                            *dst = src.cast_signed();
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
