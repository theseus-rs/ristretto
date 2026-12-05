use crate::sun::security::mscapi::ffi::{
    handle_from_jlong, new_byte_array, signed_to_bytes, throw_exception,
};
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classfile::{JAVA_11, JAVA_21};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::ptr;
use std::sync::Arc;
use windows_sys::Win32::Foundation::{FALSE, GetLastError, TRUE};
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_PAD_PKCS1, CryptDecrypt, CryptEncrypt, NCryptDecrypt, NCryptEncrypt,
};

#[expect(
    unsafe_code,
    reason = "CRSACipher invokes CryptoAPI CryptEncrypt/CryptDecrypt and CNG NCryptEncrypt/NCryptDecrypt"
)]
mod native {
    use super::{
        BCRYPT_PAD_PKCS1, CryptDecrypt, CryptEncrypt, FALSE, GetLastError, NCryptDecrypt,
        NCryptEncrypt, TRUE, ptr,
    };

    pub(super) fn capi_encrypt_decrypt(
        h_key: usize,
        input: &[u8],
        do_encrypt: bool,
    ) -> std::result::Result<Vec<u8>, i32> {
        let Ok(in_len) = u32::try_from(input.len()) else {
            return Err(0x57); // ERROR_INVALID_PARAMETER
        };
        if do_encrypt {
            let mut required_len = in_len;
            // SAFETY: Sizing call for `CryptEncrypt` with null buffer.
            let ok = unsafe {
                CryptEncrypt(h_key, 0, TRUE, 0, ptr::null_mut(), &raw mut required_len, 0)
            };
            if ok == FALSE {
                // SAFETY: Retrieves thread-local Win32 error code.
                return Err(unsafe { GetLastError() }.cast_signed());
            }
            let buf_cap = usize::try_from(required_len)
                .unwrap_or(input.len())
                .max(input.len());
            let Ok(buf_len_u32) = u32::try_from(buf_cap) else {
                return Err(0x57);
            };
            let mut buf = vec![0u8; buf_cap];
            if let Some(dst) = buf.get_mut(..input.len()) {
                dst.copy_from_slice(input);
            }
            let mut data_len = in_len;
            // SAFETY: Encrypts `buf[..data_len]` in place within `buf_len_u32` capacity.
            let ok = unsafe {
                CryptEncrypt(
                    h_key,
                    0,
                    TRUE,
                    0,
                    buf.as_mut_ptr(),
                    &raw mut data_len,
                    buf_len_u32,
                )
            };
            if ok == FALSE {
                // SAFETY: Retrieves thread-local Win32 error code.
                return Err(unsafe { GetLastError() }.cast_signed());
            }
            let out_len = usize::try_from(data_len).unwrap_or(0).min(buf.len());
            buf.truncate(out_len);
            // CryptoAPI returns ciphertext in little-endian order; Java expects big-endian.
            buf.reverse();
            return Ok(buf);
        }

        // Decrypt: reverse big-endian Java ciphertext to little-endian for CryptoAPI.
        let mut buf: Vec<u8> = input.iter().copied().rev().collect();
        let mut data_len = in_len;
        // SAFETY: Decrypts `buf[..data_len]` in place.
        let ok = unsafe { CryptDecrypt(h_key, 0, TRUE, 0, buf.as_mut_ptr(), &raw mut data_len) };
        if ok == FALSE {
            // SAFETY: Retrieves thread-local Win32 error code.
            return Err(unsafe { GetLastError() }.cast_signed());
        }
        let out_len = usize::try_from(data_len).unwrap_or(0).min(buf.len());
        buf.truncate(out_len);
        Ok(buf)
    }

    pub(super) fn cng_encrypt_decrypt(
        h_key: usize,
        input: &[u8],
        do_encrypt: bool,
    ) -> std::result::Result<Vec<u8>, i32> {
        let Ok(in_len) = u32::try_from(input.len()) else {
            return Err(0x8009_0027u32.cast_signed()); // NTE_INVALID_PARAMETER
        };
        let mut out_len: u32 = 0;
        // SAFETY: Sizing call for CNG RSA PKCS#1 encryption/decryption (big-endian directly).
        let hr = unsafe {
            if do_encrypt {
                NCryptEncrypt(
                    h_key,
                    input.as_ptr(),
                    in_len,
                    ptr::null(),
                    ptr::null_mut(),
                    0,
                    &raw mut out_len,
                    BCRYPT_PAD_PKCS1,
                )
            } else {
                NCryptDecrypt(
                    h_key,
                    input.as_ptr(),
                    in_len,
                    ptr::null(),
                    ptr::null_mut(),
                    0,
                    &raw mut out_len,
                    BCRYPT_PAD_PKCS1,
                )
            }
        };
        if hr < 0 {
            return Err(hr);
        }
        let cap = usize::try_from(out_len).unwrap_or(0);
        let mut buf = vec![0u8; cap];
        // SAFETY: `buf` is sized to `out_len`.
        let hr = unsafe {
            if do_encrypt {
                NCryptEncrypt(
                    h_key,
                    input.as_ptr(),
                    in_len,
                    ptr::null(),
                    buf.as_mut_ptr(),
                    out_len,
                    &raw mut out_len,
                    BCRYPT_PAD_PKCS1,
                )
            } else {
                NCryptDecrypt(
                    h_key,
                    input.as_ptr(),
                    in_len,
                    ptr::null(),
                    buf.as_mut_ptr(),
                    out_len,
                    &raw mut out_len,
                    BCRYPT_PAD_PKCS1,
                )
            }
        };
        if hr < 0 {
            return Err(hr);
        }
        let written = usize::try_from(out_len).unwrap_or(0).min(buf.len());
        buf.truncate(written);
        Ok(buf)
    }
}

fn write_status(result_status: &Value, status: i32) -> Result<()> {
    if !result_status.is_null() {
        let mut ints = result_status.as_int_vec_mut()?;
        if let Some(first) = ints.first_mut() {
            *first = status;
        }
    }
    Ok(())
}

#[intrinsic_method(
    "sun/security/mscapi/CRSACipher.cngEncryptDecrypt([I[BIJZ)[B",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn cng_encrypt_decrypt<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let do_encrypt = parameters.pop_bool()?;
    let h_key = handle_from_jlong(parameters.pop_long()?);
    let data_size = parameters.pop_int()?;
    let data = Value::Object(parameters.pop_reference()?);
    let result_status = Value::Object(parameters.pop_reference()?);

    write_status(&result_status, 0)?;
    if data.is_null() || data_size < 0 {
        return Err(
            throw_exception(&thread, "java/security/KeyException", "Invalid input data").await,
        );
    }
    let raw = signed_to_bytes(&data.as_byte_vec_ref()?);
    let len = usize::try_from(data_size).unwrap_or(0).min(raw.len());
    match native::cng_encrypt_decrypt(h_key, raw.get(..len).unwrap_or(&[]), do_encrypt) {
        Ok(out) => Ok(Some(new_byte_array(&thread, &out).await?)),
        Err(hr) => {
            write_status(&result_status, hr)?;
            Ok(Some(Value::Object(None)))
        }
    }
}

#[intrinsic_method(
    "sun/security/mscapi/CRSACipher.encryptDecrypt([I[BIJZ)[B",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn encrypt_decrypt<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let do_encrypt = parameters.pop_bool()?;
    let h_key = handle_from_jlong(parameters.pop_long()?);
    let data_size = parameters.pop_int()?;
    let data = Value::Object(parameters.pop_reference()?);
    let result_status = Value::Object(parameters.pop_reference()?);

    write_status(&result_status, 0)?;
    if data.is_null() || data_size < 0 {
        return Err(
            throw_exception(&thread, "java/security/KeyException", "Invalid input data").await,
        );
    }
    let raw = signed_to_bytes(&data.as_byte_vec_ref()?);
    let len = usize::try_from(data_size).unwrap_or(0).min(raw.len());
    match native::capi_encrypt_decrypt(h_key, raw.get(..len).unwrap_or(&[]), do_encrypt) {
        Ok(out) => Ok(Some(new_byte_array(&thread, &out).await?)),
        Err(err_code) => {
            write_status(&result_status, err_code)?;
            Ok(Some(Value::Object(None)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_encrypt_decrypt_invalid_args() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        assert!(
            encrypt_decrypt(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Object(None),
                    Value::Int(0),
                    Value::Long(0),
                    Value::from(false),
                ]),
            )
            .await
            .is_err()
        );
        assert!(
            cng_encrypt_decrypt(
                thread,
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Object(None),
                    Value::Int(0),
                    Value::Long(0),
                    Value::from(false),
                ]),
            )
            .await
            .is_err()
        );
    }
}
