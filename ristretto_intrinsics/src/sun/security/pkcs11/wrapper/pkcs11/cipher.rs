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
#[cfg(not(target_family = "wasm"))]
use crate::sun::security::pkcs11::ffi::{CKR_ARGUMENTS_BAD, CKR_MECHANISM_PARAM_INVALID};
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_EncryptInit(JLsun/security/pkcs11/wrapper/CK_MECHANISM;J)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_encrypt_init<T: Thread + 'static>(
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
        let func = require_fn(&thread, module.fn_list.c_encrypt_init, "C_EncryptInit").await?;
        let mut native_mech = NativeMechanism::from_java(&j_mech, false)?;
        // SAFETY: `native_mech` pins parameter memory for the duration of `C_EncryptInit`.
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
    "sun/security/pkcs11/wrapper/PKCS11.C_GCMEncryptInitWithRetry(JLsun/security/pkcs11/wrapper/CK_MECHANISM;JZ)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_gcm_encrypt_init_with_retry<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let use_norm_ver_first = parameters.pop_bool()?;
    let h_key = parameters.pop_long()?;
    let j_mech = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(&thread, module.fn_list.c_encrypt_init, "C_EncryptInit").await?;
        let sess = jlong_to_ck_ulong(h_session);
        let key = jlong_to_ck_ulong(h_key);

        let mut rv = {
            let mut native_mech = NativeMechanism::from_java(&j_mech, !use_norm_ver_first)?;
            // SAFETY: Calls `C_EncryptInit` with initial GCM struct variant.
            unsafe { func(sess, &raw mut native_mech.mech, key) }
        };
        if !use_norm_ver_first && (rv == CKR_ARGUMENTS_BAD || rv == CKR_MECHANISM_PARAM_INVALID) {
            let mut retry_mech = NativeMechanism::from_java(&j_mech, false)?;
            // SAFETY: Retries `C_EncryptInit` with normative `CkGcmParams` (with `ulIvBits`).
            rv = unsafe { func(sess, &raw mut retry_mech.mech, key) };
        }
        check_rv(&thread, rv).await?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (use_norm_ver_first, h_key, j_mech, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_Encrypt(JJ[BIIJ[BII)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_encrypt<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let out_len = parameters.pop_int()?;
    let out_ofs = parameters.pop_int()?;
    let out_arr = Value::Object(parameters.pop_reference()?);
    let direct_out = parameters.pop_long()?;
    let in_len = parameters.pop_int()?;
    let in_ofs = parameters.pop_int()?;
    let in_arr = Value::Object(parameters.pop_reference()?);
    let direct_in = parameters.pop_long()?;
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(&thread, module.fn_list.c_encrypt, "C_Encrypt").await?;
        let mut input = read_input_bytes(thread.as_ref(), direct_in, &in_arr, in_ofs, in_len)?;
        let out_cap = validate_output_bounds(direct_out, &out_arr, out_ofs, out_len)?;
        let mut output = vec![0u8; out_cap];
        let mut ck_out_len = usize_to_ck_ulong(out_cap);
        let mut dummy_in = 0u8;
        let mut dummy_out = 0u8;
        // SAFETY: `input` and `output` remain valid for the duration of `C_Encrypt`.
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
            direct_out,
            &out_arr,
            out_ofs,
            output.get(..written).unwrap_or(&[]),
        )?;
        Ok(Some(Value::Int(i32::try_from(written).unwrap_or(i32::MAX))))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (
            out_len, out_ofs, out_arr, direct_out, in_len, in_ofs, in_arr, direct_in, h_session,
            receiver,
        );
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_EncryptUpdate(JJ[BIIJ[BII)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_encrypt_update<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let out_len = parameters.pop_int()?;
    let out_ofs = parameters.pop_int()?;
    let out_arr = Value::Object(parameters.pop_reference()?);
    let direct_out = parameters.pop_long()?;
    let in_len = parameters.pop_int()?;
    let in_ofs = parameters.pop_int()?;
    let in_arr = Value::Object(parameters.pop_reference()?);
    let direct_in = parameters.pop_long()?;
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(&thread, module.fn_list.c_encrypt_update, "C_EncryptUpdate").await?;
        let mut input = read_input_bytes(thread.as_ref(), direct_in, &in_arr, in_ofs, in_len)?;
        let out_cap = validate_output_bounds(direct_out, &out_arr, out_ofs, out_len)?;
        let mut output = vec![0u8; out_cap];
        let mut ck_out_len = usize_to_ck_ulong(out_cap);
        let mut dummy_in = 0u8;
        let mut dummy_out = 0u8;
        // SAFETY: `input` and `output` remain valid for `C_EncryptUpdate`.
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
            direct_out,
            &out_arr,
            out_ofs,
            output.get(..written).unwrap_or(&[]),
        )?;
        Ok(Some(Value::Int(i32::try_from(written).unwrap_or(i32::MAX))))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (
            out_len, out_ofs, out_arr, direct_out, in_len, in_ofs, in_arr, direct_in, h_session,
            receiver,
        );
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_EncryptFinal(JJ[BII)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_encrypt_final<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let out_len = parameters.pop_int()?;
    let out_ofs = parameters.pop_int()?;
    let out_arr = Value::Object(parameters.pop_reference()?);
    let direct_out = parameters.pop_long()?;
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(&thread, module.fn_list.c_encrypt_final, "C_EncryptFinal").await?;
        let out_cap = validate_output_bounds(direct_out, &out_arr, out_ofs, out_len)?;
        let mut output = vec![0u8; out_cap];
        let mut ck_out_len = usize_to_ck_ulong(out_cap);
        let mut dummy_out = 0u8;
        // SAFETY: `output` remains valid for `C_EncryptFinal`.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                buf_mut_ptr_or_dummy(&mut output, &mut dummy_out),
                &raw mut ck_out_len,
            )
        };
        check_rv(&thread, rv).await?;
        let written = ck_ulong_to_usize(ck_out_len).min(output.len());
        write_output_bytes(
            thread.as_ref(),
            direct_out,
            &out_arr,
            out_ofs,
            output.get(..written).unwrap_or(&[]),
        )?;
        Ok(Some(Value::Int(i32::try_from(written).unwrap_or(i32::MAX))))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (out_len, out_ofs, out_arr, direct_out, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_DecryptInit(JLsun/security/pkcs11/wrapper/CK_MECHANISM;J)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_decrypt_init<T: Thread + 'static>(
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
        let func = require_fn(&thread, module.fn_list.c_decrypt_init, "C_DecryptInit").await?;
        let mut native_mech = NativeMechanism::from_java(&j_mech, false)?;
        // SAFETY: `native_mech` pins parameter memory for `C_DecryptInit`.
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
    "sun/security/pkcs11/wrapper/PKCS11.C_GCMDecryptInitWithRetry(JLsun/security/pkcs11/wrapper/CK_MECHANISM;JZ)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_gcm_decrypt_init_with_retry<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let use_norm_ver_first = parameters.pop_bool()?;
    let h_key = parameters.pop_long()?;
    let j_mech = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(&thread, module.fn_list.c_decrypt_init, "C_DecryptInit").await?;
        let sess = jlong_to_ck_ulong(h_session);
        let key = jlong_to_ck_ulong(h_key);

        let mut rv = {
            let mut native_mech = NativeMechanism::from_java(&j_mech, !use_norm_ver_first)?;
            // SAFETY: Calls `C_DecryptInit` with initial GCM struct variant.
            unsafe { func(sess, &raw mut native_mech.mech, key) }
        };
        if !use_norm_ver_first && (rv == CKR_ARGUMENTS_BAD || rv == CKR_MECHANISM_PARAM_INVALID) {
            let mut retry_mech = NativeMechanism::from_java(&j_mech, false)?;
            // SAFETY: Retries `C_DecryptInit` with normative `CkGcmParams` (with `ulIvBits`).
            rv = unsafe { func(sess, &raw mut retry_mech.mech, key) };
        }
        check_rv(&thread, rv).await?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (use_norm_ver_first, h_key, j_mech, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_Decrypt(JJ[BIIJ[BII)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_decrypt<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let out_len = parameters.pop_int()?;
    let out_ofs = parameters.pop_int()?;
    let out_arr = Value::Object(parameters.pop_reference()?);
    let direct_out = parameters.pop_long()?;
    let in_len = parameters.pop_int()?;
    let in_ofs = parameters.pop_int()?;
    let in_arr = Value::Object(parameters.pop_reference()?);
    let direct_in = parameters.pop_long()?;
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(&thread, module.fn_list.c_decrypt, "C_Decrypt").await?;
        let mut input = read_input_bytes(thread.as_ref(), direct_in, &in_arr, in_ofs, in_len)?;
        let out_cap = validate_output_bounds(direct_out, &out_arr, out_ofs, out_len)?;
        let mut output = vec![0u8; out_cap];
        let mut ck_out_len = usize_to_ck_ulong(out_cap);
        let mut dummy_in = 0u8;
        let mut dummy_out = 0u8;
        // SAFETY: `input` and `output` remain valid for `C_Decrypt`.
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
            direct_out,
            &out_arr,
            out_ofs,
            output.get(..written).unwrap_or(&[]),
        )?;
        Ok(Some(Value::Int(i32::try_from(written).unwrap_or(i32::MAX))))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (
            out_len, out_ofs, out_arr, direct_out, in_len, in_ofs, in_arr, direct_in, h_session,
            receiver,
        );
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_DecryptUpdate(JJ[BIIJ[BII)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_decrypt_update<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let out_len = parameters.pop_int()?;
    let out_ofs = parameters.pop_int()?;
    let out_arr = Value::Object(parameters.pop_reference()?);
    let direct_out = parameters.pop_long()?;
    let in_len = parameters.pop_int()?;
    let in_ofs = parameters.pop_int()?;
    let in_arr = Value::Object(parameters.pop_reference()?);
    let direct_in = parameters.pop_long()?;
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(&thread, module.fn_list.c_decrypt_update, "C_DecryptUpdate").await?;
        let mut input = read_input_bytes(thread.as_ref(), direct_in, &in_arr, in_ofs, in_len)?;
        let out_cap = validate_output_bounds(direct_out, &out_arr, out_ofs, out_len)?;
        let mut output = vec![0u8; out_cap];
        let mut ck_out_len = usize_to_ck_ulong(out_cap);
        let mut dummy_in = 0u8;
        let mut dummy_out = 0u8;
        // SAFETY: `input` and `output` remain valid for `C_DecryptUpdate`.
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
            direct_out,
            &out_arr,
            out_ofs,
            output.get(..written).unwrap_or(&[]),
        )?;
        Ok(Some(Value::Int(i32::try_from(written).unwrap_or(i32::MAX))))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (
            out_len, out_ofs, out_arr, direct_out, in_len, in_ofs, in_arr, direct_in, h_session,
            receiver,
        );
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_DecryptFinal(JJ[BII)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_decrypt_final<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let out_len = parameters.pop_int()?;
    let out_ofs = parameters.pop_int()?;
    let out_arr = Value::Object(parameters.pop_reference()?);
    let direct_out = parameters.pop_long()?;
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(&thread, module.fn_list.c_decrypt_final, "C_DecryptFinal").await?;
        let out_cap = validate_output_bounds(direct_out, &out_arr, out_ofs, out_len)?;
        let mut output = vec![0u8; out_cap];
        let mut ck_out_len = usize_to_ck_ulong(out_cap);
        let mut dummy_out = 0u8;
        // SAFETY: `output` remains valid for `C_DecryptFinal`.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                buf_mut_ptr_or_dummy(&mut output, &mut dummy_out),
                &raw mut ck_out_len,
            )
        };
        check_rv(&thread, rv).await?;
        let written = ck_ulong_to_usize(ck_out_len).min(output.len());
        write_output_bytes(
            thread.as_ref(),
            direct_out,
            &out_arr,
            out_ofs,
            output.get(..written).unwrap_or(&[]),
        )?;
        Ok(Some(Value::Int(i32::try_from(written).unwrap_or(i32::MAX))))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (out_len, out_ofs, out_arr, direct_out, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}
