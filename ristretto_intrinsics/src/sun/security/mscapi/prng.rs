use crate::sun::security::mscapi::ffi::{
    handle_from_jlong, jlong_from_handle, last_error_message, new_byte_array, signed_to_bytes,
    throw_exception,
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
    CRYPT_SILENT, CRYPT_VERIFYCONTEXT, CryptAcquireContextW, CryptGenRandom, CryptReleaseContext,
    PROV_RSA_FULL,
};

#[expect(
    unsafe_code,
    reason = "SunMSCAPI PRNG calls CryptoAPI CryptAcquireContextW, CryptGenRandom, and CryptReleaseContext"
)]
mod native {
    use super::{
        CRYPT_SILENT, CRYPT_VERIFYCONTEXT, CryptAcquireContextW, CryptGenRandom,
        CryptReleaseContext, FALSE, PROV_RSA_FULL, last_error_message, ptr,
    };

    pub(super) fn acquire_context() -> std::result::Result<usize, String> {
        let mut h_prov: usize = 0;
        // SAFETY: Acquires a verify-only CryptoAPI context for `CryptGenRandom`.
        let mut ok = unsafe {
            CryptAcquireContextW(
                &raw mut h_prov,
                ptr::null(),
                ptr::null(),
                PROV_RSA_FULL,
                CRYPT_VERIFYCONTEXT | CRYPT_SILENT,
            )
        };
        if ok == FALSE {
            // SAFETY: Fallback without `CRYPT_SILENT`.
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
        Ok(h_prov)
    }

    pub(super) fn release_context(h_prov: usize) {
        if h_prov != 0 {
            // SAFETY: `h_prov` was acquired by `CryptAcquireContextW`.
            unsafe {
                let _ = CryptReleaseContext(h_prov, 0);
            }
        }
    }

    pub(super) fn gen_random(h_prov: usize, buf: &mut [u8]) -> bool {
        if h_prov == 0 {
            return false;
        }
        let Ok(len) = u32::try_from(buf.len()) else {
            return false;
        };
        // SAFETY: `h_prov` is a valid provider handle and `buf` is writable for `len` bytes.
        unsafe { CryptGenRandom(h_prov, len, buf.as_mut_ptr()) != FALSE }
    }
}

#[intrinsic_method(
    "sun/security/mscapi/PRNG.generateSeed(JI[B)[B",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn generate_seed<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let seed = Value::Object(parameters.pop_reference()?);
    let length = parameters.pop_int()?;
    let ctxt = handle_from_jlong(parameters.pop_long()?);

    if ctxt == 0 {
        return Ok(Some(Value::Object(None)));
    }

    // Mode 1: length < 0 (engineSetSeed) — mix entropy without mutating caller's `seed` array.
    if length < 0 {
        if !seed.is_null() {
            let mut temp = signed_to_bytes(&seed.as_byte_vec_ref()?);
            if !temp.is_empty() && !native::gen_random(ctxt, &mut temp) {
                return Ok(Some(Value::Object(None)));
            }
        }
        return Ok(Some(seed));
    }

    // Mode 2: length == 0 and non-null `seed` (engineNextBytes) — fill `seed` in-place.
    if length == 0 && !seed.is_null() {
        let len = seed.as_byte_vec_ref()?.len();
        let mut buf = vec![0u8; len];
        if !buf.is_empty() && !native::gen_random(ctxt, &mut buf) {
            return Ok(Some(Value::Object(None)));
        }
        {
            let mut target = seed.as_byte_vec_mut()?;
            for (dst, &src) in target.iter_mut().zip(buf.iter()) {
                *dst = src.cast_signed();
            }
        }
        return Ok(Some(seed));
    }

    // Mode 3: length >= 0 and null `seed` (engineGenerateSeed) — allocate & fill new byte[length].
    let Ok(out_len) = usize::try_from(length) else {
        return Ok(Some(Value::Object(None)));
    };
    let mut buf = vec![0u8; out_len];
    if !buf.is_empty() && !native::gen_random(ctxt, &mut buf) {
        return Ok(Some(Value::Object(None)));
    }
    Ok(Some(new_byte_array(&thread, &buf).await?))
}

#[intrinsic_method("sun/security/mscapi/PRNG.getContext()J", GreaterThanOrEqual(JAVA_11))]
pub async fn get_context<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    match native::acquire_context() {
        Ok(handle) => Ok(Some(Value::Long(jlong_from_handle(handle)))),
        Err(message) => {
            Err(throw_exception(&thread, "java/security/ProviderException", &message).await)
        }
    }
}

#[intrinsic_method(
    "sun/security/mscapi/PRNG.releaseContext(J)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn release_context<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let ctxt = handle_from_jlong(parameters.pop_long()?);
    native::release_context(ctxt);
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classloader::Reference;
    use ristretto_types::VM;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_prng_lifecycle() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let ctxt = get_context(thread.clone(), Parameters::default())
            .await?
            .expect("context")
            .as_i64()?;
        assert_ne!(ctxt, 0);

        let generated = generate_seed(
            thread.clone(),
            Parameters::new(vec![Value::Long(ctxt), Value::Int(32), Value::Object(None)]),
        )
        .await?
        .expect("seed");
        assert_eq!(generated.as_byte_vec_ref()?.len(), 32);

        let caller_seed =
            Value::new_object(vm.garbage_collector(), Reference::from(vec![1i8, 2, 3, 4]));
        let mixed = generate_seed(
            thread.clone(),
            Parameters::new(vec![Value::Long(ctxt), Value::Int(-1), caller_seed.clone()]),
        )
        .await?
        .expect("mixed");
        assert_eq!(&*mixed.as_byte_vec_ref()?, &[1i8, 2, 3, 4]);

        let filled = generate_seed(
            thread.clone(),
            Parameters::new(vec![Value::Long(ctxt), Value::Int(0), caller_seed]),
        )
        .await?
        .expect("filled");
        assert_eq!(filled.as_byte_vec_ref()?.len(), 4);

        release_context(thread, Parameters::new(vec![Value::Long(ctxt)]))?;
        Ok(())
    }
}
