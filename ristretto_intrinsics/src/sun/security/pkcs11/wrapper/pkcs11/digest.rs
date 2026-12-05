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
    NativeMechanism, ck_ulong_to_usize, jlong_to_ck_ulong, read_input_bytes, usize_to_ck_ulong,
    validate_output_bounds, write_output_bytes,
};
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_DigestInit(JLsun/security/pkcs11/wrapper/CK_MECHANISM;)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_digest_init<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let j_mech = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(&thread, module.fn_list.c_digest_init, "C_DigestInit").await?;
        let mut native_mech = NativeMechanism::from_java(&j_mech, false)?;
        // SAFETY: Calls `C_DigestInit` with pinned mechanism parameters.
        let rv = unsafe { func(jlong_to_ck_ulong(h_session), &raw mut native_mech.mech) };
        drop(native_mech);
        check_rv(&thread, rv).await?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (j_mech, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_DigestSingle(JLsun/security/pkcs11/wrapper/CK_MECHANISM;[BII[BII)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_digest_single<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let digest_len = parameters.pop_int()?;
    let digest_ofs = parameters.pop_int()?;
    let digest_arr = Value::Object(parameters.pop_reference()?);
    let in_len = parameters.pop_int()?;
    let in_ofs = parameters.pop_int()?;
    let in_arr = Value::Object(parameters.pop_reference()?);
    let j_mech = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let init_fn = require_fn(&thread, module.fn_list.c_digest_init, "C_DigestInit").await?;
        let digest_fn = require_fn(&thread, module.fn_list.c_digest, "C_Digest").await?;
        let sess = jlong_to_ck_ulong(h_session);
        let mut input = read_input_bytes(thread.as_ref(), 0, &in_arr, in_ofs, in_len)?;
        let out_cap = validate_output_bounds(0, &digest_arr, digest_ofs, digest_len)?;
        let mut output = vec![0u8; out_cap];
        let mut ck_digest_len = usize_to_ck_ulong(out_cap);

        {
            let mut native_mech = NativeMechanism::from_java(&j_mech, false)?;
            // SAFETY: Initializes single-shot digest operation.
            let rv = unsafe { init_fn(sess, &raw mut native_mech.mech) };
            check_rv(&thread, rv).await?;
        }

        let mut dummy_in = 0u8;
        let mut dummy_out = 0u8;
        // SAFETY: Computes single-shot digest into `output`.
        let rv = unsafe {
            digest_fn(
                sess,
                buf_mut_ptr_or_dummy(&mut input, &mut dummy_in),
                usize_to_ck_ulong(input.len()),
                buf_mut_ptr_or_dummy(&mut output, &mut dummy_out),
                &raw mut ck_digest_len,
            )
        };
        check_rv(&thread, rv).await?;
        let written = ck_ulong_to_usize(ck_digest_len).min(output.len());
        write_output_bytes(
            thread.as_ref(),
            0,
            &digest_arr,
            digest_ofs,
            output.get(..written).unwrap_or(&[]),
        )?;
        Ok(Some(Value::Int(i32::try_from(written).unwrap_or(i32::MAX))))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (
            digest_len, digest_ofs, digest_arr, in_len, in_ofs, in_arr, j_mech, h_session, receiver,
        );
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_DigestUpdate(JJ[BII)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_digest_update<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let in_len = parameters.pop_int()?;
    let in_ofs = parameters.pop_int()?;
    let in_arr = Value::Object(parameters.pop_reference()?);
    let direct_in = parameters.pop_long()?;
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(&thread, module.fn_list.c_digest_update, "C_DigestUpdate").await?;
        let mut input = read_input_bytes(thread.as_ref(), direct_in, &in_arr, in_ofs, in_len)?;
        let mut dummy = 0u8;
        // SAFETY: Updates digest state with `input`.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                buf_mut_ptr_or_dummy(&mut input, &mut dummy),
                usize_to_ck_ulong(input.len()),
            )
        };
        check_rv(&thread, rv).await?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (in_len, in_ofs, in_arr, direct_in, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_DigestKey(JJ)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_digest_key<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h_key = parameters.pop_long()?;
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(&thread, module.fn_list.c_digest_key, "C_DigestKey").await?;
        // SAFETY: Digests secret key `h_key` directly into active digest operation.
        let rv = unsafe { func(jlong_to_ck_ulong(h_session), jlong_to_ck_ulong(h_key)) };
        check_rv(&thread, rv).await?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (h_key, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_DigestFinal(J[BII)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_digest_final<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let digest_len = parameters.pop_int()?;
    let digest_ofs = parameters.pop_int()?;
    let digest_arr = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(&thread, module.fn_list.c_digest_final, "C_DigestFinal").await?;
        let out_cap = validate_output_bounds(0, &digest_arr, digest_ofs, digest_len)?;
        let mut output = vec![0u8; out_cap];
        let mut ck_len = usize_to_ck_ulong(out_cap);
        let mut dummy = 0u8;
        // SAFETY: Finalizes active digest into `output`.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                buf_mut_ptr_or_dummy(&mut output, &mut dummy),
                &raw mut ck_len,
            )
        };
        check_rv(&thread, rv).await?;
        let written = ck_ulong_to_usize(ck_len).min(output.len());
        write_output_bytes(
            thread.as_ref(),
            0,
            &digest_arr,
            digest_ofs,
            output.get(..written).unwrap_or(&[]),
        )?;
        Ok(Some(Value::Int(i32::try_from(written).unwrap_or(i32::MAX))))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (digest_len, digest_ofs, digest_arr, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}
