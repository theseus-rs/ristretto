use crate::sun::security::mscapi::ffi::{
    jlong_from_handle, last_error_message, throw_exception, to_wide_null,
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
    AT_KEYEXCHANGE, CRYPT_EXPORTABLE, CRYPT_NEWKEYSET, CryptAcquireContextW, CryptGenKey,
    CryptGetKeyParam, CryptReleaseContext, KP_KEYLEN, PROV_RSA_AES, PROV_RSA_FULL,
};

#[expect(
    unsafe_code,
    reason = "RSA key pair generation calls CryptoAPI CryptAcquireContextW and CryptGenKey"
)]
fn generate_rsa_key_pair_native(
    container_name: &str,
    key_size: i32,
) -> std::result::Result<(usize, usize, i32), String> {
    let key_bits = u32::try_from(key_size)
        .ok()
        .filter(|&bits| bits > 0)
        .ok_or_else(|| "Invalid RSA key size".to_string())?;
    let container_w = to_wide_null(container_name);
    let mut h_prov: usize = 0;

    // SAFETY: `container_w` is NUL-terminated UTF-16; `h_prov` is a valid out-pointer.
    let mut ok = unsafe {
        CryptAcquireContextW(
            &raw mut h_prov,
            container_w.as_ptr(),
            ptr::null(),
            PROV_RSA_AES,
            CRYPT_NEWKEYSET,
        )
    };
    if ok == FALSE {
        // SAFETY: Retry with `PROV_RSA_FULL` when `PROV_RSA_AES` is unavailable.
        ok = unsafe {
            CryptAcquireContextW(
                &raw mut h_prov,
                container_w.as_ptr(),
                ptr::null(),
                PROV_RSA_FULL,
                CRYPT_NEWKEYSET,
            )
        };
    }
    if ok == FALSE || h_prov == 0 {
        return Err(last_error_message("CryptAcquireContextW failed"));
    }

    let mut h_key: usize = 0;
    let flags = (key_bits << 16) | CRYPT_EXPORTABLE;
    // SAFETY: `h_prov` is a valid CryptoAPI provider handle.
    let gen_ok = unsafe { CryptGenKey(h_prov, AT_KEYEXCHANGE, flags, &raw mut h_key) };
    if gen_ok == FALSE || h_key == 0 {
        let msg = last_error_message("CryptGenKey failed");
        // SAFETY: Release `h_prov` on key generation failure.
        unsafe {
            let _ = CryptReleaseContext(h_prov, 0);
        }
        return Err(msg);
    }

    let mut actual_bits: u32 = key_bits;
    let mut param_len = u32::try_from(size_of::<u32>()).unwrap_or(4);
    // SAFETY: Queries actual generated key length in bits.
    let _ = unsafe {
        CryptGetKeyParam(
            h_key,
            KP_KEYLEN,
            (&raw mut actual_bits).cast::<u8>(),
            &raw mut param_len,
            0,
        )
    };
    let actual_key_size = i32::try_from(actual_bits).unwrap_or(key_size);
    Ok((h_prov, h_key, actual_key_size))
}

#[intrinsic_method(
    "sun/security/mscapi/CKeyPairGenerator$RSA.generateCKeyPair(Ljava/lang/String;ILjava/lang/String;)Lsun/security/mscapi/CKeyPair;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn generate_ckey_pair<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let key_container_name = Value::Object(parameters.pop_reference()?);
    let key_size = parameters.pop_int()?;
    let alg = Value::Object(parameters.pop_reference()?);

    if key_container_name.is_null() {
        return Err(throw_exception(
            &thread,
            "java/security/KeyException",
            "Key container name is null",
        )
        .await);
    }
    let container_str = key_container_name.as_string()?;
    let (h_prov, h_key, actual_size) = match generate_rsa_key_pair_native(&container_str, key_size)
    {
        Ok(result) => result,
        Err(message) => {
            return Err(throw_exception(&thread, "java/security/KeyException", &message).await);
        }
    };

    let key_pair = thread
        .object(
            "sun/security/mscapi/CKeyPair",
            "Ljava/lang/String;JJI",
            &[
                alg,
                Value::Long(jlong_from_handle(h_prov)),
                Value::Long(jlong_from_handle(h_key)),
                Value::Int(actual_size),
            ],
        )
        .await?;
    Ok(Some(key_pair))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_generate_ckey_pair_invalid_size() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = generate_ckey_pair(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Int(0),
                Value::Object(None),
            ]),
        )
        .await;
        assert!(result.is_err());
    }
}
