#![cfg_attr(
    not(target_family = "wasm"),
    expect(
        unsafe_code,
        reason = "PKCS#11 wrapper intrinsics invoke native Cryptoki C function pointers"
    )
)]

#[cfg(target_family = "wasm")]
use super::wasm_unsupported;
#[cfg(not(target_family = "wasm"))]
use super::{buf_mut_ptr_or_dummy, check_rv, get_module, require_fn};
#[cfg(not(target_family = "wasm"))]
use crate::sun::security::pkcs11::convert::{
    jlong_to_ck_ulong, signed_to_bytes, usize_to_ck_ulong, write_output_bytes,
};
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaError::NullPointerException;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_SeedRandom(J[B)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_seed_random<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let seed = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    if seed.is_null() {
        return Err(NullPointerException(Some("seed is null".to_string())).into());
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(&thread, module.fn_list.c_seed_random, "C_SeedRandom").await?;
        let mut bytes = signed_to_bytes(&seed.as_byte_vec_ref()?);
        let mut dummy = 0u8;
        // SAFETY: Mixes `bytes` into token PRNG.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                buf_mut_ptr_or_dummy(&mut bytes, &mut dummy),
                usize_to_ck_ulong(bytes.len()),
            )
        };
        check_rv(&thread, rv).await?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (seed, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_GenerateRandom(J[B)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_generate_random<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let random_data = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    if random_data.is_null() {
        return Err(NullPointerException(Some("randomData is null".to_string())).into());
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(
            &thread,
            module.fn_list.c_generate_random,
            "C_GenerateRandom",
        )
        .await?;
        let len = random_data.as_byte_vec_ref()?.len();
        if len == 0 {
            return Ok(None);
        }
        let mut buf = vec![0u8; len];
        // SAFETY: Generates `len` random bytes into `buf`.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                buf.as_mut_ptr(),
                usize_to_ck_ulong(len),
            )
        };
        check_rv(&thread, rv).await?;
        write_output_bytes(thread.as_ref(), 0, &random_data, 0, &buf)?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (random_data, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}
