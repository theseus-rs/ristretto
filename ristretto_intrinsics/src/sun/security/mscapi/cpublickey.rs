use crate::sun::security::mscapi::ffi::{
    handle_from_jlong, hresult_message, last_error_message, new_byte_array, throw_exception,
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
    BCRYPT_ECCPUBLIC_BLOB, BCRYPT_RSAPUBLIC_BLOB, CryptExportKey, NCRYPT_ALGORITHM_GROUP_PROPERTY,
    NCryptExportKey, NCryptGetProperty, PUBLICKEYBLOB,
};

#[expect(
    unsafe_code,
    reason = "CPublicKey.getPublicKeyBlob exports public keys via CryptoAPI or CNG"
)]
#[expect(
    clippy::too_many_lines,
    reason = "exports both CryptoAPI and CNG RSA/EC public key blobs"
)]
fn export_public_key_blob_native(
    h_crypt_prov: usize,
    h_crypt_key: usize,
) -> std::result::Result<Vec<u8>, String> {
    if h_crypt_key != 0 {
        let mut blob_len: u32 = 0;
        // SAFETY: Sizing call for CryptoAPI `PUBLICKEYBLOB`.
        let ok = unsafe {
            CryptExportKey(
                h_crypt_key,
                0,
                PUBLICKEYBLOB,
                0,
                ptr::null_mut(),
                &raw mut blob_len,
            )
        };
        if ok == FALSE || blob_len == 0 {
            return Err(last_error_message("CryptExportKey sizing failed"));
        }
        let len = usize::try_from(blob_len).map_err(|_| "Invalid blob length".to_string())?;
        let mut buf = vec![0u8; len];
        // SAFETY: `buf` is sized to `blob_len`.
        let ok = unsafe {
            CryptExportKey(
                h_crypt_key,
                0,
                PUBLICKEYBLOB,
                0,
                buf.as_mut_ptr(),
                &raw mut blob_len,
            )
        };
        if ok == FALSE {
            return Err(last_error_message("CryptExportKey failed"));
        }
        let written = usize::try_from(blob_len)
            .unwrap_or(buf.len())
            .min(buf.len());
        buf.truncate(written);
        return Ok(buf);
    }

    if h_crypt_prov == 0 {
        return Err("Null key handle".to_string());
    }

    // CNG key stored in `h_crypt_prov` when `h_crypt_key == 0`.
    let mut alg_buf = [0u16; 32];
    let mut alg_bytes: u32 = 0;
    let alg_buf_len = u32::try_from(size_of_val(&alg_buf)).unwrap_or(64);
    // SAFETY: Queries the CNG algorithm group name (UTF-16).
    let hr = unsafe {
        NCryptGetProperty(
            h_crypt_prov,
            NCRYPT_ALGORITHM_GROUP_PROPERTY,
            alg_buf.as_mut_ptr().cast::<u8>(),
            alg_buf_len,
            &raw mut alg_bytes,
            0,
        )
    };
    if hr < 0 {
        return Err(hresult_message(
            "NCryptGetProperty(Algorithm Group) failed",
            hr,
        ));
    }
    let u16_count = (usize::try_from(alg_bytes).unwrap_or(0) / 2).min(alg_buf.len());
    let alg_group = String::from_utf16_lossy(alg_buf.get(..u16_count).unwrap_or(&[]))
        .trim_end_matches('\0')
        .to_string();

    let blob_type = match alg_group.as_str() {
        "RSA" => BCRYPT_RSAPUBLIC_BLOB,
        "ECDSA" | "ECDH" => BCRYPT_ECCPUBLIC_BLOB,
        other => return Err(format!("Unsupported CNG key algorithm group: {other}")),
    };

    let mut blob_len: u32 = 0;
    // SAFETY: Sizing call for `NCryptExportKey`.
    let hr = unsafe {
        NCryptExportKey(
            h_crypt_prov,
            0,
            blob_type,
            ptr::null(),
            ptr::null_mut(),
            0,
            &raw mut blob_len,
            0,
        )
    };
    if hr < 0 || blob_len == 0 {
        return Err(hresult_message("NCryptExportKey sizing failed", hr));
    }
    let len = usize::try_from(blob_len).map_err(|_| "Invalid CNG blob length".to_string())?;
    let mut buf = vec![0u8; len];
    // SAFETY: `buf` is sized to `blob_len`.
    let hr = unsafe {
        NCryptExportKey(
            h_crypt_prov,
            0,
            blob_type,
            ptr::null(),
            buf.as_mut_ptr(),
            blob_len,
            &raw mut blob_len,
            0,
        )
    };
    if hr < 0 {
        return Err(hresult_message("NCryptExportKey failed", hr));
    }
    let written = usize::try_from(blob_len)
        .unwrap_or(buf.len())
        .min(buf.len());
    buf.truncate(written);
    Ok(buf)
}

#[intrinsic_method(
    "sun/security/mscapi/CPublicKey.getPublicKeyBlob(JJ)[B",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_public_key_blob<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h_crypt_key = handle_from_jlong(parameters.pop_long()?);
    let h_crypt_prov = handle_from_jlong(parameters.pop_long()?);
    let _receiver = parameters.pop().ok();

    match export_public_key_blob_native(h_crypt_prov, h_crypt_key) {
        Ok(blob) => Ok(Some(new_byte_array(&thread, &blob).await?)),
        Err(message) => Err(throw_exception(&thread, "java/security/KeyException", &message).await),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_get_public_key_blob_null_handles() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_public_key_blob(
            thread,
            Parameters::new(vec![Value::Object(None), Value::Long(0), Value::Long(0)]),
        )
        .await;
        assert!(result.is_err());
    }
}
