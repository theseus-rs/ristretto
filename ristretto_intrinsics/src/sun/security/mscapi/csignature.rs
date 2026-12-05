use crate::sun::security::mscapi::ffi::{
    handle_from_jlong, hresult_message, jlong_from_handle, last_error_message, new_byte_array,
    signed_to_bytes, throw_exception,
};
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::ptr;
use std::sync::Arc;
use windows_sys::Win32::Foundation::FALSE;
use windows_sys::Win32::Security::Cryptography::{
    AT_KEYEXCHANGE, AT_SIGNATURE, BCRYPT_ECCPUBLIC_BLOB, BCRYPT_MD2_ALGORITHM,
    BCRYPT_MD5_ALGORITHM, BCRYPT_PAD_PKCS1, BCRYPT_PAD_PSS, BCRYPT_PKCS1_PADDING_INFO,
    BCRYPT_PSS_PADDING_INFO, BCRYPT_SHA1_ALGORITHM, BCRYPT_SHA256_ALGORITHM,
    BCRYPT_SHA384_ALGORITHM, BCRYPT_SHA512_ALGORITHM, CALG_MD2, CALG_MD5, CALG_RSA_SIGN,
    CALG_SHA_256, CALG_SHA_384, CALG_SHA_512, CALG_SHA1, CALG_SSL3_SHAMD5, CRYPT_NOHASHOID,
    CRYPT_VERIFYCONTEXT, CryptAcquireContextW, CryptCreateHash, CryptDestroyHash, CryptGetKeyParam,
    CryptImportKey, CryptReleaseContext, CryptSetHashParam, CryptSignHashW, CryptVerifySignatureW,
    HP_HASHVAL, KP_ALGID, MS_KEY_STORAGE_PROVIDER, NCryptFreeObject, NCryptImportKey,
    NCryptOpenStorageProvider, NCryptSignHash, NCryptTranslateHandle, NCryptVerifySignature,
    PROV_RSA_AES, PROV_RSA_FULL,
};

#[expect(
    unsafe_code,
    reason = "CSignature invokes CryptoAPI and CNG key import, signing, and verification APIs"
)]
mod native {
    use super::{
        AT_KEYEXCHANGE, AT_SIGNATURE, BCRYPT_ECCPUBLIC_BLOB, BCRYPT_MD2_ALGORITHM,
        BCRYPT_MD5_ALGORITHM, BCRYPT_PAD_PKCS1, BCRYPT_PAD_PSS, BCRYPT_PKCS1_PADDING_INFO,
        BCRYPT_PSS_PADDING_INFO, BCRYPT_SHA1_ALGORITHM, BCRYPT_SHA256_ALGORITHM,
        BCRYPT_SHA384_ALGORITHM, BCRYPT_SHA512_ALGORITHM, CALG_MD2, CALG_MD5, CALG_RSA_SIGN,
        CALG_SHA_256, CALG_SHA_384, CALG_SHA_512, CALG_SHA1, CALG_SSL3_SHAMD5, CRYPT_NOHASHOID,
        CRYPT_VERIFYCONTEXT, CryptAcquireContextW, CryptCreateHash, CryptDestroyHash,
        CryptGetKeyParam, CryptImportKey, CryptReleaseContext, CryptSetHashParam, CryptSignHashW,
        CryptVerifySignatureW, FALSE, HP_HASHVAL, KP_ALGID, MS_KEY_STORAGE_PROVIDER,
        NCryptFreeObject, NCryptImportKey, NCryptOpenStorageProvider, NCryptSignHash,
        NCryptTranslateHandle, NCryptVerifySignature, PROV_RSA_AES, PROV_RSA_FULL, hresult_message,
        last_error_message, ptr,
    };

    struct OwnedHash(usize);

    impl Drop for OwnedHash {
        fn drop(&mut self) {
            if self.0 != 0 {
                // SAFETY: `self.0` was created by `CryptCreateHash`.
                unsafe {
                    let _ = CryptDestroyHash(self.0);
                }
            }
        }
    }

    struct OwnedNcryptObject(usize);

    impl Drop for OwnedNcryptObject {
        fn drop(&mut self) {
            if self.0 != 0 {
                // SAFETY: `self.0` is an owned CNG handle.
                unsafe {
                    let _ = NCryptFreeObject(self.0);
                }
            }
        }
    }

    fn map_capi_hash_alg(alg: &str) -> Option<u32> {
        match alg {
            "MD2" => Some(CALG_MD2),
            "MD5" => Some(CALG_MD5),
            "SHA" | "SHA1" | "SHA-1" => Some(CALG_SHA1),
            "SHA1+MD5" => Some(CALG_SSL3_SHAMD5),
            "SHA-256" | "SHA256" => Some(CALG_SHA_256),
            "SHA-384" | "SHA384" => Some(CALG_SHA_384),
            "SHA-512" | "SHA512" => Some(CALG_SHA_512),
            _ => None,
        }
    }

    fn map_cng_hash_alg(alg: &str) -> Option<windows_sys::core::PCWSTR> {
        match alg {
            "MD2" => Some(BCRYPT_MD2_ALGORITHM),
            "MD5" => Some(BCRYPT_MD5_ALGORITHM),
            "SHA" | "SHA1" | "SHA-1" => Some(BCRYPT_SHA1_ALGORITHM),
            "SHA-256" | "SHA256" => Some(BCRYPT_SHA256_ALGORITHM),
            "SHA-384" | "SHA384" => Some(BCRYPT_SHA384_ALGORITHM),
            "SHA-512" | "SHA512" => Some(BCRYPT_SHA512_ALGORITHM),
            _ => None,
        }
    }

    pub(super) fn import_capi_public_key(
        key_blob: &[u8],
    ) -> std::result::Result<(usize, usize), String> {
        let mut h_prov: usize = 0;
        // SAFETY: Acquires ephemeral verify-only provider context.
        let mut ok = unsafe {
            CryptAcquireContextW(
                &raw mut h_prov,
                ptr::null(),
                ptr::null(),
                PROV_RSA_AES,
                CRYPT_VERIFYCONTEXT,
            )
        };
        if ok == FALSE {
            // SAFETY: Fallback to `PROV_RSA_FULL`.
            ok = unsafe {
                CryptAcquireContextW(
                    &raw mut h_prov,
                    ptr::null(),
                    ptr::null(),
                    PROV_RSA_FULL,
                    CRYPT_VERIFYCONTEXT,
                )
            };
        }
        if ok == FALSE || h_prov == 0 {
            return Err(last_error_message("CryptAcquireContextW failed"));
        }
        let blob_len =
            u32::try_from(key_blob.len()).map_err(|_| "Key blob too large".to_string())?;
        let mut h_key: usize = 0;
        // SAFETY: Imports public key blob into `h_prov`.
        let import_ok =
            unsafe { CryptImportKey(h_prov, key_blob.as_ptr(), blob_len, 0, 0, &raw mut h_key) };
        if import_ok == FALSE || h_key == 0 {
            let msg = last_error_message("CryptImportKey failed");
            // SAFETY: Release provider on import failure.
            unsafe {
                let _ = CryptReleaseContext(h_prov, 0);
            }
            return Err(msg);
        }
        Ok((h_prov, h_key))
    }

    pub(super) fn import_cng_ec_public_key(key_blob: &[u8]) -> std::result::Result<usize, String> {
        let mut h_prov: usize = 0;
        // SAFETY: Opens Microsoft Software Key Storage Provider.
        let hr = unsafe { NCryptOpenStorageProvider(&raw mut h_prov, MS_KEY_STORAGE_PROVIDER, 0) };
        if hr < 0 || h_prov == 0 {
            return Err(hresult_message("NCryptOpenStorageProvider failed", hr));
        }
        let _prov_guard = OwnedNcryptObject(h_prov);
        let blob_len =
            u32::try_from(key_blob.len()).map_err(|_| "Key blob too large".to_string())?;
        let mut h_key: usize = 0;
        // SAFETY: Imports CNG ECC public key blob.
        let hr = unsafe {
            NCryptImportKey(
                h_prov,
                0,
                BCRYPT_ECCPUBLIC_BLOB,
                ptr::null(),
                &raw mut h_key,
                key_blob.as_ptr(),
                blob_len,
                0,
            )
        };
        if hr < 0 || h_key == 0 {
            return Err(hresult_message("NCryptImportKey failed", hr));
        }
        Ok(h_key)
    }

    pub(super) fn sign_capi_hash(
        h_prov: usize,
        h_key: usize,
        hash_alg: &str,
        hash: &[u8],
        no_hash_oid: bool,
    ) -> std::result::Result<Vec<u8>, String> {
        let alg_id = map_capi_hash_alg(hash_alg)
            .ok_or_else(|| format!("Unsupported hash algorithm: {hash_alg}"))?;
        let mut h_hash: usize = 0;
        // SAFETY: Creates a CryptoAPI hash object on `h_prov`.
        let ok = unsafe { CryptCreateHash(h_prov, alg_id, 0, 0, &raw mut h_hash) };
        if ok == FALSE || h_hash == 0 {
            return Err(last_error_message("CryptCreateHash failed"));
        }
        let hash_guard = OwnedHash(h_hash);

        // SAFETY: Injects precomputed digest bytes into `h_hash`.
        let ok = unsafe { CryptSetHashParam(hash_guard.0, HP_HASHVAL, hash.as_ptr(), 0) };
        if ok == FALSE {
            return Err(last_error_message("CryptSetHashParam failed"));
        }

        let mut key_alg: u32 = 0;
        let mut key_alg_len = u32::try_from(size_of::<u32>()).unwrap_or(4);
        // SAFETY: Determines whether key uses `AT_SIGNATURE` or `AT_KEYEXCHANGE`.
        let _ = unsafe {
            CryptGetKeyParam(
                h_key,
                KP_ALGID,
                (&raw mut key_alg).cast::<u8>(),
                &raw mut key_alg_len,
                0,
            )
        };
        let key_spec = if key_alg == CALG_RSA_SIGN {
            AT_SIGNATURE
        } else {
            AT_KEYEXCHANGE
        };
        let flags = if no_hash_oid { CRYPT_NOHASHOID } else { 0 };

        let mut sig_len: u32 = 0;
        // SAFETY: Sizing call for `CryptSignHashW`.
        let ok = unsafe {
            CryptSignHashW(
                hash_guard.0,
                key_spec,
                ptr::null(),
                flags,
                ptr::null_mut(),
                &raw mut sig_len,
            )
        };
        if ok == FALSE || sig_len == 0 {
            return Err(last_error_message("CryptSignHashW sizing failed"));
        }
        let cap = usize::try_from(sig_len).map_err(|_| "Signature length overflow".to_string())?;
        let mut sig = vec![0u8; cap];
        // SAFETY: Signs hash into `sig` (raw little-endian; Java reverses).
        let ok = unsafe {
            CryptSignHashW(
                hash_guard.0,
                key_spec,
                ptr::null(),
                flags,
                sig.as_mut_ptr(),
                &raw mut sig_len,
            )
        };
        if ok == FALSE {
            return Err(last_error_message("CryptSignHashW failed"));
        }
        let written = usize::try_from(sig_len).unwrap_or(sig.len()).min(sig.len());
        sig.truncate(written);
        Ok(sig)
    }

    pub(super) fn verify_capi_hash(
        h_prov: usize,
        h_key: usize,
        hash_alg: &str,
        hash: &[u8],
        sig: &[u8],
    ) -> std::result::Result<bool, String> {
        let alg_id = map_capi_hash_alg(hash_alg)
            .ok_or_else(|| format!("Unsupported hash algorithm: {hash_alg}"))?;
        let mut h_hash: usize = 0;
        // SAFETY: Creates a CryptoAPI hash object on `h_prov`.
        let ok = unsafe { CryptCreateHash(h_prov, alg_id, 0, 0, &raw mut h_hash) };
        if ok == FALSE || h_hash == 0 {
            return Err(last_error_message("CryptCreateHash failed"));
        }
        let hash_guard = OwnedHash(h_hash);

        // SAFETY: Injects precomputed digest bytes into `h_hash`.
        let ok = unsafe { CryptSetHashParam(hash_guard.0, HP_HASHVAL, hash.as_ptr(), 0) };
        if ok == FALSE {
            return Err(last_error_message("CryptSetHashParam failed"));
        }
        let sig_len = u32::try_from(sig.len()).map_err(|_| "Signature too large".to_string())?;
        // SAFETY: Verifies signature against `h_key`.
        let verified = unsafe {
            CryptVerifySignatureW(hash_guard.0, sig.as_ptr(), sig_len, h_key, ptr::null(), 0)
        };
        Ok(verified != FALSE)
    }

    fn resolve_cng_key(
        h_prov: usize,
        h_key: usize,
    ) -> std::result::Result<(usize, Option<OwnedNcryptObject>), String> {
        if h_key != 0 {
            let mut translated: usize = 0;
            // SAFETY: Translates legacy CAPI key handles into a temporary CNG key handle.
            let hr = unsafe {
                NCryptTranslateHandle(ptr::null_mut(), &raw mut translated, h_prov, h_key, 0, 0)
            };
            if hr < 0 || translated == 0 {
                return Err(hresult_message("NCryptTranslateHandle failed", hr));
            }
            Ok((translated, Some(OwnedNcryptObject(translated))))
        } else if h_prov != 0 {
            Ok((h_prov, None))
        } else {
            Err("Null CNG key handle".to_string())
        }
    }

    pub(super) fn sign_cng_hash(
        type_code: i32,
        hash: &[u8],
        salt_len: i32,
        hash_alg: Option<&str>,
        h_prov: usize,
        h_key: usize,
    ) -> std::result::Result<Vec<u8>, String> {
        let (cng_key, _translated_guard) = resolve_cng_key(h_prov, h_key)?;
        let alg_w = match hash_alg {
            Some(name) => map_cng_hash_alg(name)
                .ok_or_else(|| format!("Unsupported CNG hash algorithm: {name}"))?,
            None => ptr::null(),
        };
        let hash_len = u32::try_from(hash.len()).map_err(|_| "Hash too large".to_string())?;

        let pkcs1_info = BCRYPT_PKCS1_PADDING_INFO { pszAlgId: alg_w };
        let pss_info = BCRYPT_PSS_PADDING_INFO {
            pszAlgId: alg_w,
            cbSalt: u32::try_from(salt_len).unwrap_or(0),
        };
        let (padding_ptr, flags): (*const core::ffi::c_void, u32) = match type_code {
            0 => (ptr::null(), 0),
            1 => ((&raw const pkcs1_info).cast(), BCRYPT_PAD_PKCS1),
            2 => ((&raw const pss_info).cast(), BCRYPT_PAD_PSS),
            other => return Err(format!("Unsupported CNG signature type: {other}")),
        };

        let mut sig_len: u32 = 0;
        // SAFETY: Sizing call for `NCryptSignHash`.
        let hr = unsafe {
            NCryptSignHash(
                cng_key,
                padding_ptr,
                hash.as_ptr(),
                hash_len,
                ptr::null_mut(),
                0,
                &raw mut sig_len,
                flags,
            )
        };
        if hr < 0 || sig_len == 0 {
            return Err(hresult_message("NCryptSignHash sizing failed", hr));
        }
        let cap = usize::try_from(sig_len).map_err(|_| "Signature length overflow".to_string())?;
        let mut sig = vec![0u8; cap];
        // SAFETY: Signs hash into `sig` (big-endian directly).
        let hr = unsafe {
            NCryptSignHash(
                cng_key,
                padding_ptr,
                hash.as_ptr(),
                hash_len,
                sig.as_mut_ptr(),
                sig_len,
                &raw mut sig_len,
                flags,
            )
        };
        if hr < 0 {
            return Err(hresult_message("NCryptSignHash failed", hr));
        }
        let written = usize::try_from(sig_len).unwrap_or(sig.len()).min(sig.len());
        sig.truncate(written);
        Ok(sig)
    }

    pub(super) fn verify_cng_hash(
        type_code: i32,
        hash: &[u8],
        sig: &[u8],
        salt_len: i32,
        hash_alg: Option<&str>,
        h_prov: usize,
        h_key: usize,
    ) -> std::result::Result<bool, String> {
        let (cng_key, _translated_guard) = resolve_cng_key(h_prov, h_key)?;
        let alg_w = match hash_alg {
            Some(name) => map_cng_hash_alg(name)
                .ok_or_else(|| format!("Unsupported CNG hash algorithm: {name}"))?,
            None => ptr::null(),
        };
        let hash_len = u32::try_from(hash.len()).map_err(|_| "Hash too large".to_string())?;
        let sig_len = u32::try_from(sig.len()).map_err(|_| "Signature too large".to_string())?;

        let pkcs1_info = BCRYPT_PKCS1_PADDING_INFO { pszAlgId: alg_w };
        let pss_info = BCRYPT_PSS_PADDING_INFO {
            pszAlgId: alg_w,
            cbSalt: u32::try_from(salt_len).unwrap_or(0),
        };
        let (padding_ptr, flags): (*const core::ffi::c_void, u32) = match type_code {
            0 => (ptr::null(), 0),
            1 => ((&raw const pkcs1_info).cast(), BCRYPT_PAD_PKCS1),
            2 => ((&raw const pss_info).cast(), BCRYPT_PAD_PSS),
            other => return Err(format!("Unsupported CNG signature type: {other}")),
        };

        // SAFETY: Verifies CNG signature against `cng_key`.
        let hr = unsafe {
            NCryptVerifySignature(
                cng_key,
                padding_ptr,
                hash.as_ptr(),
                hash_len,
                sig.as_ptr(),
                sig_len,
                flags,
            )
        };
        Ok(hr == 0)
    }
}

#[intrinsic_method(
    "sun/security/mscapi/CSignature.importECPublicKey(Ljava/lang/String;[BI)Lsun/security/mscapi/CPublicKey;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn import_ecpublic_key<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let key_size = parameters.pop_int()?;
    let key_blob = Value::Object(parameters.pop_reference()?);
    let alg = Value::Object(parameters.pop_reference()?);

    if key_blob.is_null() {
        return Err(throw_exception(
            &thread,
            "java/security/KeyStoreException",
            "EC public key blob is null",
        )
        .await);
    }
    let blob_bytes = signed_to_bytes(&key_blob.as_byte_vec_ref()?);
    let h_key = match native::import_cng_ec_public_key(&blob_bytes) {
        Ok(handle) => handle,
        Err(message) => {
            return Err(
                throw_exception(&thread, "java/security/KeyStoreException", &message).await,
            );
        }
    };

    let class = thread.class("sun/security/mscapi/CPublicKey").await?;
    let of_method = class.try_get_method(
        "of",
        "(Ljava/lang/String;JJI)Lsun/security/mscapi/CPublicKey;",
    )?;
    let key = thread
        .execute(
            &class,
            &of_method,
            &[
                alg,
                Value::Long(jlong_from_handle(h_key)),
                Value::Long(0),
                Value::Int(key_size),
            ],
        )
        .await?;
    Ok(key)
}

#[intrinsic_method(
    "sun/security/mscapi/CSignature.importPublicKey(Ljava/lang/String;[BI)Lsun/security/mscapi/CPublicKey;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn import_public_key<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let key_size = parameters.pop_int()?;
    let key_blob = Value::Object(parameters.pop_reference()?);
    let alg = Value::Object(parameters.pop_reference()?);

    if key_blob.is_null() {
        return Err(throw_exception(
            &thread,
            "java/security/KeyStoreException",
            "Public key blob is null",
        )
        .await);
    }
    let blob_bytes = signed_to_bytes(&key_blob.as_byte_vec_ref()?);
    let (h_prov, h_key) = match native::import_capi_public_key(&blob_bytes) {
        Ok(handles) => handles,
        Err(message) => {
            return Err(
                throw_exception(&thread, "java/security/KeyStoreException", &message).await,
            );
        }
    };

    let class = thread.class("sun/security/mscapi/CPublicKey").await?;
    let of_method = class.try_get_method(
        "of",
        "(Ljava/lang/String;JJI)Lsun/security/mscapi/CPublicKey;",
    )?;
    let key = thread
        .execute(
            &class,
            &of_method,
            &[
                alg,
                Value::Long(jlong_from_handle(h_prov)),
                Value::Long(jlong_from_handle(h_key)),
                Value::Int(key_size),
            ],
        )
        .await?;
    Ok(key)
}

#[intrinsic_method(
    "sun/security/mscapi/CSignature.signCngHash(I[BIILjava/lang/String;JJ)[B",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn sign_cng_hash<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h_crypt_key = handle_from_jlong(parameters.pop_long()?);
    let h_crypt_prov = handle_from_jlong(parameters.pop_long()?);
    let hash_algorithm = Value::Object(parameters.pop_reference()?);
    let salt_len = parameters.pop_int()?;
    let hash_size = parameters.pop_int()?;
    let hash = Value::Object(parameters.pop_reference()?);
    let type_ = parameters.pop_int()?;

    if hash.is_null() || hash_size < 0 {
        return Err(throw_exception(
            &thread,
            "java/security/SignatureException",
            "Invalid hash buffer",
        )
        .await);
    }
    let hash_bytes = signed_to_bytes(&hash.as_byte_vec_ref()?);
    let len = usize::try_from(hash_size)
        .unwrap_or(0)
        .min(hash_bytes.len());
    let alg_str = if hash_algorithm.is_null() {
        None
    } else {
        Some(hash_algorithm.as_string()?)
    };

    match native::sign_cng_hash(
        type_,
        hash_bytes.get(..len).unwrap_or(&[]),
        salt_len,
        alg_str.as_deref(),
        h_crypt_prov,
        h_crypt_key,
    ) {
        Ok(sig) => Ok(Some(new_byte_array(&thread, &sig).await?)),
        Err(message) => {
            Err(throw_exception(&thread, "java/security/SignatureException", &message).await)
        }
    }
}

#[intrinsic_method(
    "sun/security/mscapi/CSignature.signHash(Z[BILjava/lang/String;JJ)[B",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn sign_hash<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h_crypt_key = handle_from_jlong(parameters.pop_long()?);
    let h_crypt_prov = handle_from_jlong(parameters.pop_long()?);
    let hash_algorithm = Value::Object(parameters.pop_reference()?);
    let hash_size = parameters.pop_int()?;
    let hash = Value::Object(parameters.pop_reference()?);
    let no_hash_oid = parameters.pop_bool()?;

    if hash.is_null() || hash_algorithm.is_null() || hash_size < 0 {
        return Err(throw_exception(
            &thread,
            "java/security/SignatureException",
            "Invalid arguments to signHash",
        )
        .await);
    }
    let hash_bytes = signed_to_bytes(&hash.as_byte_vec_ref()?);
    let len = usize::try_from(hash_size)
        .unwrap_or(0)
        .min(hash_bytes.len());
    let alg_str = hash_algorithm.as_string()?;

    match native::sign_capi_hash(
        h_crypt_prov,
        h_crypt_key,
        &alg_str,
        hash_bytes.get(..len).unwrap_or(&[]),
        no_hash_oid,
    ) {
        Ok(sig) => Ok(Some(new_byte_array(&thread, &sig).await?)),
        Err(message) => {
            Err(throw_exception(&thread, "java/security/SignatureException", &message).await)
        }
    }
}

#[intrinsic_method(
    "sun/security/mscapi/CSignature.verifyCngSignedHash(I[BI[BIILjava/lang/String;JJ)Z",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn verify_cng_signed_hash<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h_crypt_key = handle_from_jlong(parameters.pop_long()?);
    let h_crypt_prov = handle_from_jlong(parameters.pop_long()?);
    let hash_algorithm = Value::Object(parameters.pop_reference()?);
    let salt_len = parameters.pop_int()?;
    let signed_hash_size = parameters.pop_int()?;
    let signed_hash = Value::Object(parameters.pop_reference()?);
    let hash_size = parameters.pop_int()?;
    let hash = Value::Object(parameters.pop_reference()?);
    let type_ = parameters.pop_int()?;

    if hash.is_null() || signed_hash.is_null() || hash_size < 0 || signed_hash_size < 0 {
        return Err(throw_exception(
            &thread,
            "java/security/SignatureException",
            "Invalid arguments to verifyCngSignedHash",
        )
        .await);
    }
    let hash_bytes = signed_to_bytes(&hash.as_byte_vec_ref()?);
    let sig_bytes = signed_to_bytes(&signed_hash.as_byte_vec_ref()?);
    let h_len = usize::try_from(hash_size)
        .unwrap_or(0)
        .min(hash_bytes.len());
    let s_len = usize::try_from(signed_hash_size)
        .unwrap_or(0)
        .min(sig_bytes.len());
    let alg_str = if hash_algorithm.is_null() {
        None
    } else {
        Some(hash_algorithm.as_string()?)
    };

    match native::verify_cng_hash(
        type_,
        hash_bytes.get(..h_len).unwrap_or(&[]),
        sig_bytes.get(..s_len).unwrap_or(&[]),
        salt_len,
        alg_str.as_deref(),
        h_crypt_prov,
        h_crypt_key,
    ) {
        Ok(valid) => Ok(Some(Value::from(valid))),
        Err(message) => {
            Err(throw_exception(&thread, "java/security/SignatureException", &message).await)
        }
    }
}

#[intrinsic_method(
    "sun/security/mscapi/CSignature.verifySignedHash([BILjava/lang/String;[BIJJ)Z",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn verify_signed_hash<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h_crypt_key = handle_from_jlong(parameters.pop_long()?);
    let h_crypt_prov = handle_from_jlong(parameters.pop_long()?);
    let signed_hash_size = parameters.pop_int()?;
    let signed_hash = Value::Object(parameters.pop_reference()?);
    let hash_algorithm = Value::Object(parameters.pop_reference()?);
    let hash_size = parameters.pop_int()?;
    let hash = Value::Object(parameters.pop_reference()?);

    if hash.is_null()
        || signed_hash.is_null()
        || hash_algorithm.is_null()
        || hash_size < 0
        || signed_hash_size < 0
    {
        return Err(throw_exception(
            &thread,
            "java/security/SignatureException",
            "Invalid arguments to verifySignedHash",
        )
        .await);
    }
    let hash_bytes = signed_to_bytes(&hash.as_byte_vec_ref()?);
    let sig_bytes = signed_to_bytes(&signed_hash.as_byte_vec_ref()?);
    let h_len = usize::try_from(hash_size)
        .unwrap_or(0)
        .min(hash_bytes.len());
    let s_len = usize::try_from(signed_hash_size)
        .unwrap_or(0)
        .min(sig_bytes.len());
    let alg_str = hash_algorithm.as_string()?;

    match native::verify_capi_hash(
        h_crypt_prov,
        h_crypt_key,
        &alg_str,
        hash_bytes.get(..h_len).unwrap_or(&[]),
        sig_bytes.get(..s_len).unwrap_or(&[]),
    ) {
        Ok(valid) => Ok(Some(Value::from(valid))),
        Err(message) => {
            Err(throw_exception(&thread, "java/security/SignatureException", &message).await)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_signature_null_arguments_throw() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        assert!(
            import_public_key(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Object(None),
                    Value::Int(0)
                ]),
            )
            .await
            .is_err()
        );
        assert!(
            import_ecpublic_key(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Object(None),
                    Value::Int(0)
                ]),
            )
            .await
            .is_err()
        );
        assert!(
            sign_hash(
                thread,
                Parameters::new(vec![
                    Value::from(false),
                    Value::Object(None),
                    Value::Int(0),
                    Value::Object(None),
                    Value::Long(0),
                    Value::Long(0),
                ]),
            )
            .await
            .is_err()
        );
    }
}
