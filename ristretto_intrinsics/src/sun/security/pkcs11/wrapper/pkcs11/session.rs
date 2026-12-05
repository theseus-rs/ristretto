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
    ck_ulong_to_jlong, ck_ulong_to_usize, jlong_to_ck_ulong, new_byte_array, new_ck_session_info,
    signed_to_bytes, usize_to_ck_ulong,
};
#[cfg(not(target_family = "wasm"))]
use crate::sun::security::pkcs11::ffi::{CkSessionHandle, CkSessionInfo, CkUlong};
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classfile::{JAVA_11, JAVA_21};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaError::NullPointerException;
use ristretto_types::{Parameters, Result, Thread};
#[cfg(not(target_family = "wasm"))]
use std::ptr;
use std::sync::Arc;

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_OpenSession(JJLjava/lang/Object;Lsun/security/pkcs11/wrapper/CK_NOTIFY;)J",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_open_session<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _notify = parameters.pop_reference()?;
    let _application = parameters.pop_reference()?;
    let flags = parameters.pop_long()?;
    let slot_id = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(&thread, module.fn_list.c_open_session, "C_OpenSession").await?;
        let mut h_session: CkSessionHandle = 0;
        // SAFETY: Opens a Cryptoki session on `slot_id`.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(slot_id),
                jlong_to_ck_ulong(flags),
                ptr::null_mut(),
                None,
                &raw mut h_session,
            )
        };
        check_rv(&thread, rv).await?;
        Ok(Some(Value::Long(ck_ulong_to_jlong(h_session))))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (flags, slot_id, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_CloseSession(J)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_close_session<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(&thread, module.fn_list.c_close_session, "C_CloseSession").await?;
        // SAFETY: Closes Cryptoki session `h_session`.
        let rv = unsafe { func(jlong_to_ck_ulong(h_session)) };
        check_rv(&thread, rv).await?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_GetSessionInfo(J)Lsun/security/pkcs11/wrapper/CK_SESSION_INFO;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_get_session_info<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(
            &thread,
            module.fn_list.c_get_session_info,
            "C_GetSessionInfo",
        )
        .await?;
        // SAFETY: `CkSessionInfo` is a plain Cryptoki POD struct.
        let mut info: CkSessionInfo = unsafe { std::mem::zeroed() };
        // SAFETY: Queries session info into `info`.
        let rv = unsafe { func(jlong_to_ck_ulong(h_session), &raw mut info) };
        check_rv(&thread, rv).await?;
        Ok(Some(new_ck_session_info(&thread, info).await?))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_SessionCancel(JJ)V",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn c_session_cancel<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let flags = parameters.pop_long()?;
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let Some(list30) = &module.fn_list_30 else {
            return Ok(None);
        };
        let Some(func) = list30.c_session_cancel else {
            return Ok(None);
        };
        // SAFETY: Cancels pending operations on PKCS#11 v3.0 session.
        let rv = unsafe { func(jlong_to_ck_ulong(h_session), jlong_to_ck_ulong(flags)) };
        check_rv(&thread, rv).await?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (flags, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_GetOperationState(J)[B",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_get_operation_state<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(
            &thread,
            module.fn_list.c_get_operation_state,
            "C_GetOperationState",
        )
        .await?;
        let sess = jlong_to_ck_ulong(h_session);
        let mut len: CkUlong = 0;
        // SAFETY: Sizing pass for `C_GetOperationState`.
        let rv = unsafe { func(sess, ptr::null_mut(), &raw mut len) };
        check_rv(&thread, rv).await?;
        let n = ck_ulong_to_usize(len);
        let mut buf = vec![0u8; n];
        let mut dummy = 0u8;
        // SAFETY: Copies serialized operation state into `buf`.
        let rv = unsafe {
            func(
                sess,
                buf_mut_ptr_or_dummy(&mut buf, &mut dummy),
                &raw mut len,
            )
        };
        check_rv(&thread, rv).await?;
        let actual = ck_ulong_to_usize(len).min(buf.len());
        buf.truncate(actual);
        Ok(Some(new_byte_array(&thread, &buf).await?))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_SetOperationState(J[BJJ)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_set_operation_state<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h_auth_key = parameters.pop_long()?;
    let h_enc_key = parameters.pop_long()?;
    let op_state = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    if op_state.is_null() {
        return Err(NullPointerException(Some("operationState is null".to_string())).into());
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(
            &thread,
            module.fn_list.c_set_operation_state,
            "C_SetOperationState",
        )
        .await?;
        let mut bytes = signed_to_bytes(&op_state.as_byte_vec_ref()?);
        let mut dummy = 0u8;
        // SAFETY: Restores operation state into `h_session`.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                buf_mut_ptr_or_dummy(&mut bytes, &mut dummy),
                usize_to_ck_ulong(bytes.len()),
                jlong_to_ck_ulong(h_enc_key),
                jlong_to_ck_ulong(h_auth_key),
            )
        };
        check_rv(&thread, rv).await?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (h_auth_key, h_enc_key, op_state, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_Login(JJ[C)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_login<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let pin = Value::Object(parameters.pop_reference()?);
    let user_type = parameters.pop_long()?;
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(&thread, module.fn_list.c_login, "C_Login").await?;
        let rv = if pin.is_null() {
            // SAFETY: Protected authentication path login (`NULL`, 0).
            unsafe {
                func(
                    jlong_to_ck_ulong(h_session),
                    jlong_to_ck_ulong(user_type),
                    ptr::null_mut(),
                    0,
                )
            }
        } else {
            let mut pin_bytes: Vec<u8> = pin
                .as_char_vec_ref()?
                .iter()
                .map(|&c| (c & 0xFF) as u8)
                .collect();
            let mut dummy = 0u8;
            // SAFETY: Passes UTF-8 PIN bytes to `C_Login`.
            let rv = unsafe {
                func(
                    jlong_to_ck_ulong(h_session),
                    jlong_to_ck_ulong(user_type),
                    buf_mut_ptr_or_dummy(&mut pin_bytes, &mut dummy),
                    usize_to_ck_ulong(pin_bytes.len()),
                )
            };
            pin_bytes.fill(0);
            rv
        };
        check_rv(&thread, rv).await?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (pin, user_type, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_Logout(J)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_logout<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(&thread, module.fn_list.c_logout, "C_Logout").await?;
        // SAFETY: Logs out of Cryptoki session.
        let rv = unsafe { func(jlong_to_ck_ulong(h_session)) };
        check_rv(&thread, rv).await?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}
