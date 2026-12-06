use super::crypto_asym::{
    BigUint, EcPoint, P256_OID_DER, RSA_D_HEX, RSA_DP_HEX, RSA_DQ_HEX, RSA_E_BYTES, RSA_N_HEX,
    RSA_P_HEX, RSA_Q_HEX, RSA_QI_HEX, SHA256_DIGEST_INFO_PREFIX, ec_scalar_mul, ecdsa_p256_sign,
    ecdsa_p256_verify, hex_to_bytes, p256, rsa_sign_crt, rsa_verify_pub,
};
use super::crypto_sym::{
    Sha256, aes_cbc_decrypt, aes_cbc_encrypt, aes_gcm_decrypt, aes_gcm_encrypt, hmac_sha256, sha256,
};
use super::session_objects::{
    CipherOp, SignVerifyOp, TokenState, decode_ck_ulong, encode_ck_ulong, insert_object,
    read_template, state, write_out_slice,
};
use super::{
    CKA_CLASS, CKA_COEFFICIENT, CKA_DECRYPT, CKA_EC_PARAMS, CKA_EC_POINT, CKA_ENCRYPT,
    CKA_EXPONENT_1, CKA_EXPONENT_2, CKA_KEY_TYPE, CKA_LOCAL, CKA_MODULUS, CKA_MODULUS_BITS,
    CKA_PRIME_1, CKA_PRIME_2, CKA_PRIVATE_EXPONENT, CKA_PUBLIC_EXPONENT, CKA_SIGN, CKA_UNWRAP,
    CKA_VALUE, CKA_VALUE_LEN, CKA_VERIFY, CKA_WRAP, CKK_AES, CKK_EC, CKK_RSA, CKM_AES_CBC,
    CKM_AES_CBC_PAD, CKM_AES_GCM, CKM_AES_KEY_GEN, CKM_EC_KEY_PAIR_GEN, CKM_ECDSA,
    CKM_ECDSA_SHA256, CKM_RSA_PKCS, CKM_RSA_PKCS_KEY_PAIR_GEN, CKM_SHA256, CKM_SHA256_HMAC,
    CKM_SHA256_RSA_PKCS, CKO_PRIVATE_KEY, CKO_PUBLIC_KEY, CKO_SECRET_KEY, CKR_ARGUMENTS_BAD,
    CKR_FUNCTION_NOT_SUPPORTED, CKR_KEY_HANDLE_INVALID, CKR_MECHANISM_INVALID,
    CKR_MECHANISM_PARAM_INVALID, CKR_OK, CKR_OPERATION_NOT_INITIALIZED, CKR_SESSION_HANDLE_INVALID,
    CKR_SIGNATURE_INVALID, CkAttribute, CkByte, CkGcmParams, CkMechanism, CkObjectHandle, CkRv,
    CkSessionHandle, CkUlong,
};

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
            let iv =
                unsafe { std::slice::from_raw_parts(mech.p_parameter.cast::<u8>(), 16) }.to_vec();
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
            let iv = unsafe { std::slice::from_raw_parts(params.p_iv, params.ul_iv_len as usize) }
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

pub(crate) unsafe extern "C" fn c_encrypt_init(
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

pub(crate) unsafe extern "C" fn c_encrypt(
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

pub(crate) unsafe extern "C" fn c_encrypt_update(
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

pub(crate) unsafe extern "C" fn c_encrypt_final(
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

pub(crate) unsafe extern "C" fn c_decrypt_init(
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

pub(crate) unsafe extern "C" fn c_decrypt(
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

pub(crate) unsafe extern "C" fn c_decrypt_update(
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

pub(crate) unsafe extern "C" fn c_decrypt_final(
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

pub(crate) unsafe extern "C" fn c_digest_init(
    h_session: CkSessionHandle,
    p_mech: *mut CkMechanism,
) -> CkRv {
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

pub(crate) unsafe extern "C" fn c_digest(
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

pub(crate) unsafe extern "C" fn c_digest_update(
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

pub(crate) unsafe extern "C" fn c_digest_key(
    h_session: CkSessionHandle,
    h_key: CkObjectHandle,
) -> CkRv {
    let mut st = state().lock().unwrap();
    let Some(val) = st
        .objects
        .get(&h_key)
        .and_then(|o| o.get(&CKA_VALUE))
        .cloned()
    else {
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

pub(crate) unsafe extern "C" fn c_digest_final(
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

fn compute_signature(st: &TokenState, op: &SignVerifyOp) -> Result<Vec<u8>, CkRv> {
    let obj = st
        .objects
        .get(&op.key_handle)
        .ok_or(CKR_KEY_HANDLE_INVALID)?;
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
    let obj = st
        .objects
        .get(&op.key_handle)
        .ok_or(CKR_KEY_HANDLE_INVALID)?;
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

pub(crate) unsafe extern "C" fn c_sign_init(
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

pub(crate) unsafe extern "C" fn c_sign(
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
    let Some(mut op) = st
        .sessions
        .get_mut(&h_session)
        .and_then(|s| s.sign_op.take())
    else {
        return CKR_OPERATION_NOT_INITIALIZED;
    };
    op.buf.extend_from_slice(input);
    match compute_signature(&st, &op) {
        Ok(sig) => unsafe { write_out_slice(p_sig, pul_sig_len, &sig) },
        Err(rv) => rv,
    }
}

pub(crate) unsafe extern "C" fn c_sign_update(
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

pub(crate) unsafe extern "C" fn c_sign_final(
    h_session: CkSessionHandle,
    p_sig: *mut CkByte,
    pul_sig_len: *mut CkUlong,
) -> CkRv {
    let mut st = state().lock().unwrap();
    let Some(op) = st
        .sessions
        .get_mut(&h_session)
        .and_then(|s| s.sign_op.take())
    else {
        return CKR_OPERATION_NOT_INITIALIZED;
    };
    match compute_signature(&st, &op) {
        Ok(sig) => unsafe { write_out_slice(p_sig, pul_sig_len, &sig) },
        Err(rv) => rv,
    }
}

pub(crate) unsafe extern "C" fn c_verify_init(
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

pub(crate) unsafe extern "C" fn c_verify(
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
    let Some(mut op) = st
        .sessions
        .get_mut(&h_session)
        .and_then(|s| s.verify_op.take())
    else {
        return CKR_OPERATION_NOT_INITIALIZED;
    };
    op.buf.extend_from_slice(input);
    match check_signature(&st, &op, sig) {
        Ok(()) => CKR_OK,
        Err(rv) => rv,
    }
}

pub(crate) unsafe extern "C" fn c_verify_update(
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

pub(crate) unsafe extern "C" fn c_verify_final(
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
    let Some(op) = st
        .sessions
        .get_mut(&h_session)
        .and_then(|s| s.verify_op.take())
    else {
        return CKR_OPERATION_NOT_INITIALIZED;
    };
    match check_signature(&st, &op, sig) {
        Ok(()) => CKR_OK,
        Err(rv) => rv,
    }
}

// ---- Key Generation, Wrap/Unwrap, RNG ----

pub(crate) unsafe extern "C" fn c_generate_key(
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

pub(crate) unsafe extern "C" fn c_generate_key_pair(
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

pub(crate) unsafe extern "C" fn c_wrap_key(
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

pub(crate) unsafe extern "C" fn c_unwrap_key(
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

pub(crate) unsafe extern "C" fn c_seed_random(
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

pub(crate) unsafe extern "C" fn c_generate_random(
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
