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
    NativeMechanism, ck_ulong_to_usize, jlong_to_ck_ulong, new_byte_array, read_input_bytes,
    signed_to_bytes, usize_to_ck_ulong, validate_output_bounds, write_output_bytes,
};
#[cfg(not(target_family = "wasm"))]
use crate::sun::security::pkcs11::ffi::CKR_BUFFER_TOO_SMALL;
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaError::NullPointerException;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_SignInit(JLsun/security/pkcs11/wrapper/CK_MECHANISM;J)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_sign_init<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h_key = parameters.pop_long()?;
    let j_mech = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(&thread, module.fn_list.c_sign_init, "C_SignInit").await?;
        let mut native_mech = NativeMechanism::from_java(&j_mech, false)?;
        // SAFETY: Initializes signing operation on `h_session`.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                &raw mut native_mech.mech,
                jlong_to_ck_ulong(h_key),
            )
        };
        drop(native_mech);
        check_rv(&thread, rv).await?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (h_key, j_mech, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_Sign(J[B)[B",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_sign<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let data = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    if data.is_null() {
        return Err(NullPointerException(Some("data is null".to_string())).into());
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(&thread, module.fn_list.c_sign, "C_Sign").await?;
        let mut input = signed_to_bytes(&data.as_byte_vec_ref()?);
        let mut sig = vec![0u8; 4096];
        let mut sig_len = usize_to_ck_ulong(sig.len());
        let mut dummy_in = 0u8;
        let sess = jlong_to_ck_ulong(h_session);
        // SAFETY: Signs `input` into `sig`.
        let mut rv = unsafe {
            func(
                sess,
                buf_mut_ptr_or_dummy(&mut input, &mut dummy_in),
                usize_to_ck_ulong(input.len()),
                sig.as_mut_ptr(),
                &raw mut sig_len,
            )
        };
        if rv == CKR_BUFFER_TOO_SMALL {
            let needed = ck_ulong_to_usize(sig_len);
            sig.resize(needed, 0);
            let mut dummy_out = 0u8;
            // SAFETY: Retries `C_Sign` with exact reported buffer size.
            rv = unsafe {
                func(
                    sess,
                    buf_mut_ptr_or_dummy(&mut input, &mut dummy_in),
                    usize_to_ck_ulong(input.len()),
                    buf_mut_ptr_or_dummy(&mut sig, &mut dummy_out),
                    &raw mut sig_len,
                )
            };
        }
        check_rv(&thread, rv).await?;
        let written = ck_ulong_to_usize(sig_len).min(sig.len());
        sig.truncate(written);
        Ok(Some(new_byte_array(&thread, &sig).await?))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (data, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_SignUpdate(JJ[BII)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_sign_update<T: Thread + 'static>(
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
        let func = require_fn(&thread, module.fn_list.c_sign_update, "C_SignUpdate").await?;
        let mut input = read_input_bytes(thread.as_ref(), direct_in, &in_arr, in_ofs, in_len)?;
        let mut dummy = 0u8;
        // SAFETY: Updates signing state with `input`.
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
    "sun/security/pkcs11/wrapper/PKCS11.C_SignFinal(JI)[B",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_sign_final<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let expected_len = parameters.pop_int()?;
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(&thread, module.fn_list.c_sign_final, "C_SignFinal").await?;
        let init_cap = if expected_len > 0 && expected_len < 4096 {
            usize::try_from(expected_len).unwrap_or(4096)
        } else {
            4096
        };
        let mut sig = vec![0u8; init_cap];
        let mut sig_len = usize_to_ck_ulong(sig.len());
        let sess = jlong_to_ck_ulong(h_session);
        // SAFETY: Finalizes active signature operation into `sig`.
        let mut rv = unsafe { func(sess, sig.as_mut_ptr(), &raw mut sig_len) };
        if rv == CKR_BUFFER_TOO_SMALL {
            let needed = ck_ulong_to_usize(sig_len);
            sig.resize(needed, 0);
            let mut dummy = 0u8;
            // SAFETY: Retries `C_SignFinal` with reported size.
            rv = unsafe {
                func(
                    sess,
                    buf_mut_ptr_or_dummy(&mut sig, &mut dummy),
                    &raw mut sig_len,
                )
            };
        }
        check_rv(&thread, rv).await?;
        let written = ck_ulong_to_usize(sig_len).min(sig.len());
        sig.truncate(written);
        Ok(Some(new_byte_array(&thread, &sig).await?))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (expected_len, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_SignRecoverInit(JLsun/security/pkcs11/wrapper/CK_MECHANISM;J)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_sign_recover_init<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h_key = parameters.pop_long()?;
    let j_mech = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(
            &thread,
            module.fn_list.c_sign_recover_init,
            "C_SignRecoverInit",
        )
        .await?;
        let mut native_mech = NativeMechanism::from_java(&j_mech, false)?;
        // SAFETY: Initializes sign-with-recovery operation.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                &raw mut native_mech.mech,
                jlong_to_ck_ulong(h_key),
            )
        };
        drop(native_mech);
        check_rv(&thread, rv).await?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (h_key, j_mech, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_SignRecover(J[BII[BII)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_sign_recover<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let out_len = parameters.pop_int()?;
    let out_ofs = parameters.pop_int()?;
    let out_arr = Value::Object(parameters.pop_reference()?);
    let in_len = parameters.pop_int()?;
    let in_ofs = parameters.pop_int()?;
    let in_arr = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(&thread, module.fn_list.c_sign_recover, "C_SignRecover").await?;
        let mut input = read_input_bytes(thread.as_ref(), 0, &in_arr, in_ofs, in_len)?;
        let out_cap = validate_output_bounds(0, &out_arr, out_ofs, out_len)?;
        let mut output = vec![0u8; out_cap];
        let mut ck_out_len = usize_to_ck_ulong(out_cap);
        let mut dummy_in = 0u8;
        let mut dummy_out = 0u8;
        // SAFETY: Signs `input` with recovery into `output`.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                buf_mut_ptr_or_dummy(&mut input, &mut dummy_in),
                usize_to_ck_ulong(input.len()),
                buf_mut_ptr_or_dummy(&mut output, &mut dummy_out),
                &raw mut ck_out_len,
            )
        };
        check_rv(&thread, rv).await?;
        let written = ck_ulong_to_usize(ck_out_len).min(output.len());
        write_output_bytes(
            thread.as_ref(),
            0,
            &out_arr,
            out_ofs,
            output.get(..written).unwrap_or(&[]),
        )?;
        Ok(Some(Value::Int(i32::try_from(written).unwrap_or(i32::MAX))))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (
            out_len, out_ofs, out_arr, in_len, in_ofs, in_arr, h_session, receiver,
        );
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_VerifyInit(JLsun/security/pkcs11/wrapper/CK_MECHANISM;J)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_verify_init<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h_key = parameters.pop_long()?;
    let j_mech = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(&thread, module.fn_list.c_verify_init, "C_VerifyInit").await?;
        let mut native_mech = NativeMechanism::from_java(&j_mech, false)?;
        // SAFETY: Initializes verification operation on `h_session`.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                &raw mut native_mech.mech,
                jlong_to_ck_ulong(h_key),
            )
        };
        drop(native_mech);
        check_rv(&thread, rv).await?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (h_key, j_mech, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_Verify(J[B[B)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_verify<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let signature = Value::Object(parameters.pop_reference()?);
    let data = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    if data.is_null() || signature.is_null() {
        return Err(NullPointerException(Some("data or signature is null".to_string())).into());
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(&thread, module.fn_list.c_verify, "C_Verify").await?;
        let mut input = signed_to_bytes(&data.as_byte_vec_ref()?);
        let mut sig = signed_to_bytes(&signature.as_byte_vec_ref()?);
        let mut dummy_in = 0u8;
        let mut dummy_sig = 0u8;
        // SAFETY: Verifies `sig` over `input`.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                buf_mut_ptr_or_dummy(&mut input, &mut dummy_in),
                usize_to_ck_ulong(input.len()),
                buf_mut_ptr_or_dummy(&mut sig, &mut dummy_sig),
                usize_to_ck_ulong(sig.len()),
            )
        };
        check_rv(&thread, rv).await?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (signature, data, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_VerifyUpdate(JJ[BII)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_verify_update<T: Thread + 'static>(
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
        let func = require_fn(&thread, module.fn_list.c_verify_update, "C_VerifyUpdate").await?;
        let mut input = read_input_bytes(thread.as_ref(), direct_in, &in_arr, in_ofs, in_len)?;
        let mut dummy = 0u8;
        // SAFETY: Updates verification state with `input`.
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
    "sun/security/pkcs11/wrapper/PKCS11.C_VerifyFinal(J[B)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_verify_final<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let signature = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    if signature.is_null() {
        return Err(NullPointerException(Some("signature is null".to_string())).into());
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(&thread, module.fn_list.c_verify_final, "C_VerifyFinal").await?;
        let mut sig = signed_to_bytes(&signature.as_byte_vec_ref()?);
        let mut dummy = 0u8;
        // SAFETY: Finalizes active verification against `sig`.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                buf_mut_ptr_or_dummy(&mut sig, &mut dummy),
                usize_to_ck_ulong(sig.len()),
            )
        };
        check_rv(&thread, rv).await?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (signature, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_VerifyRecoverInit(JLsun/security/pkcs11/wrapper/CK_MECHANISM;J)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_verify_recover_init<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h_key = parameters.pop_long()?;
    let j_mech = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(
            &thread,
            module.fn_list.c_verify_recover_init,
            "C_VerifyRecoverInit",
        )
        .await?;
        let mut native_mech = NativeMechanism::from_java(&j_mech, false)?;
        // SAFETY: Initializes verify-with-recovery operation.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                &raw mut native_mech.mech,
                jlong_to_ck_ulong(h_key),
            )
        };
        drop(native_mech);
        check_rv(&thread, rv).await?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (h_key, j_mech, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_VerifyRecover(J[BII[BII)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_verify_recover<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let out_len = parameters.pop_int()?;
    let out_ofs = parameters.pop_int()?;
    let out_arr = Value::Object(parameters.pop_reference()?);
    let in_len = parameters.pop_int()?;
    let in_ofs = parameters.pop_int()?;
    let in_arr = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(&thread, module.fn_list.c_verify_recover, "C_VerifyRecover").await?;
        let mut input = read_input_bytes(thread.as_ref(), 0, &in_arr, in_ofs, in_len)?;
        let out_cap = validate_output_bounds(0, &out_arr, out_ofs, out_len)?;
        let mut output = vec![0u8; out_cap];
        let mut ck_out_len = usize_to_ck_ulong(out_cap);
        let mut dummy_in = 0u8;
        let mut dummy_out = 0u8;
        // SAFETY: Recovers signed message into `output`.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                buf_mut_ptr_or_dummy(&mut input, &mut dummy_in),
                usize_to_ck_ulong(input.len()),
                buf_mut_ptr_or_dummy(&mut output, &mut dummy_out),
                &raw mut ck_out_len,
            )
        };
        check_rv(&thread, rv).await?;
        let written = ck_ulong_to_usize(ck_out_len).min(output.len());
        write_output_bytes(
            thread.as_ref(),
            0,
            &out_arr,
            out_ofs,
            output.get(..written).unwrap_or(&[]),
        )?;
        Ok(Some(Value::Int(i32::try_from(written).unwrap_or(i32::MAX))))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (
            out_len, out_ofs, out_arr, in_len, in_ofs, in_arr, h_session, receiver,
        );
        Err(wasm_unsupported(&thread).await)
    }
}
