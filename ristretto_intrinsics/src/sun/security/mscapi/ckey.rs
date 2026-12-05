use crate::sun::security::mscapi::ffi::handle_from_jlong;
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{JavaObject, Parameters, Result, Thread};
use std::ptr;
use std::sync::Arc;
use windows_sys::Win32::Foundation::FALSE;
use windows_sys::Win32::Security::Cryptography::{
    CALG_RSA_KEYX, CALG_RSA_SIGN, CryptDestroyKey, CryptGetKeyParam, CryptGetProvParam,
    CryptReleaseContext, KP_ALGID, NCryptFreeObject, PP_CONTAINER,
};

#[expect(
    unsafe_code,
    reason = "CKey cleanup and property queries invoke CryptoAPI and CNG handles directly"
)]
mod native {
    use super::{
        CALG_RSA_KEYX, CALG_RSA_SIGN, CryptDestroyKey, CryptGetKeyParam, CryptGetProvParam,
        CryptReleaseContext, FALSE, KP_ALGID, NCryptFreeObject, PP_CONTAINER, ptr,
    };

    pub(super) fn clean_up_handles(h_crypt_prov: usize, h_crypt_key: usize) {
        if h_crypt_key != 0 {
            // SAFETY: `h_crypt_key` is a CryptoAPI `HCRYPTKEY` owned by this `CKey`.
            unsafe {
                let _ = CryptDestroyKey(h_crypt_key);
            }
            if h_crypt_prov != 0 {
                // SAFETY: `h_crypt_prov` is a CryptoAPI `HCRYPTPROV` paired with `h_crypt_key`.
                unsafe {
                    let _ = CryptReleaseContext(h_crypt_prov, 0);
                }
            }
        } else if h_crypt_prov != 0 {
            // SAFETY: When `h_crypt_key == 0`, `h_crypt_prov` holds a CNG `NCRYPT_KEY_HANDLE`.
            unsafe {
                let _ = NCryptFreeObject(h_crypt_prov);
            }
        }
    }

    pub(super) fn query_container_name(h_crypt_prov: usize) -> Option<String> {
        if h_crypt_prov == 0 {
            return None;
        }
        let mut len: u32 = 0;
        // SAFETY: Sizing call with null output buffer.
        let ok = unsafe {
            CryptGetProvParam(h_crypt_prov, PP_CONTAINER, ptr::null_mut(), &raw mut len, 0)
        };
        if ok == FALSE || len == 0 {
            return None;
        }
        let mut buf = vec![0u8; usize::try_from(len).ok()?];
        // SAFETY: `buf` has capacity `len` bytes.
        let ok = unsafe {
            CryptGetProvParam(
                h_crypt_prov,
                PP_CONTAINER,
                buf.as_mut_ptr(),
                &raw mut len,
                0,
            )
        };
        if ok == FALSE {
            return None;
        }
        let end = usize::try_from(len).unwrap_or(buf.len()).min(buf.len());
        let slice = buf.get(..end).unwrap_or(&[]);
        let nul_trimmed = slice
            .iter()
            .copied()
            .take_while(|&byte| byte != 0)
            .collect::<Vec<u8>>();
        Some(String::from_utf8_lossy(&nul_trimmed).into_owned())
    }

    pub(super) fn query_key_type(h_crypt_key: usize) -> &'static str {
        if h_crypt_key == 0 {
            return "<Unknown>";
        }
        let mut alg_id: u32 = 0;
        let mut len = u32::try_from(size_of::<u32>()).unwrap_or(4);
        // SAFETY: `alg_id` is a valid 4-byte writable buffer for `KP_ALGID`.
        let ok = unsafe {
            CryptGetKeyParam(
                h_crypt_key,
                KP_ALGID,
                (&raw mut alg_id).cast::<u8>(),
                &raw mut len,
                0,
            )
        };
        if ok == FALSE {
            return "<Unknown>";
        }
        match alg_id {
            CALG_RSA_KEYX => "Exchange",
            CALG_RSA_SIGN => "Signature",
            _ => "<Unknown>",
        }
    }
}

#[intrinsic_method("sun/security/mscapi/CKey.cleanUp(JJ)V", GreaterThanOrEqual(JAVA_11))]
pub fn clean_up<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h_crypt_key = handle_from_jlong(parameters.pop_long()?);
    let h_crypt_prov = handle_from_jlong(parameters.pop_long()?);
    native::clean_up_handles(h_crypt_prov, h_crypt_key);
    Ok(None)
}

#[intrinsic_method(
    "sun/security/mscapi/CKey.getContainerName(J)Ljava/lang/String;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_container_name<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h_crypt_prov = handle_from_jlong(parameters.pop_long()?);
    match native::query_container_name(h_crypt_prov) {
        Some(name) => Ok(Some(name.to_object(&thread).await?)),
        None => Ok(Some(Value::Object(None))),
    }
}

#[intrinsic_method(
    "sun/security/mscapi/CKey.getKeyType(J)Ljava/lang/String;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_key_type<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h_crypt_key = handle_from_jlong(parameters.pop_long()?);
    let key_type = native::query_key_type(h_crypt_key);
    Ok(Some(key_type.to_object(&thread).await?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_clean_up_zero_handles() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = clean_up(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0)]),
        )?;
        assert_eq!(result, None);
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_get_container_name_null_handle() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_container_name(thread, Parameters::new(vec![Value::Long(0)]))
            .await?
            .expect("result");
        assert!(result.is_null());
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_get_key_type_unknown() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_key_type(thread, Parameters::new(vec![Value::Long(0)]))
            .await?
            .expect("result");
        assert_eq!(result.as_string()?, "<Unknown>");
        Ok(())
    }
}
