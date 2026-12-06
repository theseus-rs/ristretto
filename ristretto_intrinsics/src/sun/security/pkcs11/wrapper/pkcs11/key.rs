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
    NativeMechanism, NativeTemplate, ck_ulong_to_jlong, ck_ulong_to_u64, ck_ulong_to_usize,
    deserialize_native_key_info, jlong_to_ck_ulong, new_byte_array, new_long_array,
    serialize_native_key_info, signed_to_bytes, throw_pkcs11_runtime_exception, u64_to_ck_ulong,
    usize_to_ck_ulong,
};
#[cfg(not(target_family = "wasm"))]
use crate::sun::security::pkcs11::ffi::{
    CK_UNAVAILABLE_INFORMATION, CKA_ALWAYS_SENSITIVE, CKA_BASE, CKA_CLASS, CKA_COEFFICIENT,
    CKA_DECRYPT, CKA_DERIVE, CKA_EC_PARAMS, CKA_EC_POINT, CKA_ENCRYPT, CKA_EXPONENT_1,
    CKA_EXPONENT_2, CKA_EXTRACTABLE, CKA_KEY_TYPE, CKA_LOCAL, CKA_MODIFIABLE, CKA_MODULUS,
    CKA_NEVER_EXTRACTABLE, CKA_PRIME, CKA_PRIME_1, CKA_PRIME_2, CKA_PRIVATE, CKA_PRIVATE_EXPONENT,
    CKA_PUBLIC_EXPONENT, CKA_SENSITIVE, CKA_SIGN, CKA_SUBPRIME, CKA_TOKEN, CKA_UNWRAP, CKA_VALUE,
    CKA_VALUE_BITS, CKA_VALUE_LEN, CKA_VERIFY, CKA_WRAP, CKK_DH, CKK_DSA, CKK_EC, CKK_RSA,
    CKM_SSL3_KEY_AND_MAC_DERIVE, CKM_TLS_KEY_AND_MAC_DERIVE, CKM_TLS_PRF,
    CKM_TLS12_KEY_AND_MAC_DERIVE, CKO_PRIVATE_KEY, CKO_PUBLIC_KEY, CKO_SECRET_KEY,
    CKR_BUFFER_TOO_SMALL, CKR_FUNCTION_FAILED, CKR_OK, CkAttribute, CkAttributeType,
    CkObjectHandle, CkRv, CkSessionHandle, CkUlong,
};
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaError::NullPointerException;
use ristretto_types::{Parameters, Result, Thread};
#[cfg(not(target_family = "wasm"))]
use std::ffi::c_void;
#[cfg(not(target_family = "wasm"))]
use std::ptr;
use std::sync::Arc;

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_GenerateKey(JLsun/security/pkcs11/wrapper/CK_MECHANISM;[Lsun/security/pkcs11/wrapper/CK_ATTRIBUTE;)J",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_generate_key<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let template = Value::Object(parameters.pop_reference()?);
    let j_mech = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(&thread, module.fn_list.c_generate_key, "C_GenerateKey").await?;
        let mut native_mech = NativeMechanism::from_java(&j_mech, false)?;
        let mut native_tmpl = NativeTemplate::from_java(&template)?;
        let mut h_key: CkObjectHandle = 0;
        // SAFETY: Generates a symmetric/secret key with pinned mechanism and template buffers.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                &raw mut native_mech.mech,
                native_tmpl.as_mut_ptr(),
                native_tmpl.len(),
                &raw mut h_key,
            )
        };
        drop(native_tmpl);
        check_rv(&thread, rv).await?;
        native_mech.write_back(&thread, &j_mech).await?;
        Ok(Some(Value::Long(ck_ulong_to_jlong(h_key))))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (template, j_mech, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_GenerateKeyPair(JLsun/security/pkcs11/wrapper/CK_MECHANISM;[Lsun/security/pkcs11/wrapper/CK_ATTRIBUTE;[Lsun/security/pkcs11/wrapper/CK_ATTRIBUTE;)[J",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_generate_key_pair<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let priv_tmpl = Value::Object(parameters.pop_reference()?);
    let pub_tmpl = Value::Object(parameters.pop_reference()?);
    let j_mech = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(
            &thread,
            module.fn_list.c_generate_key_pair,
            "C_GenerateKeyPair",
        )
        .await?;
        let mut native_mech = NativeMechanism::from_java(&j_mech, false)?;
        let mut native_pub = NativeTemplate::from_java(&pub_tmpl)?;
        let mut native_priv = NativeTemplate::from_java(&priv_tmpl)?;
        let sess = jlong_to_ck_ulong(h_session);
        let mut h_pub: CkObjectHandle = 0;
        let mut h_priv: CkObjectHandle = 0;
        let mut rv = CKR_OK;
        // OpenJDK NSS workaround: retry up to 3 times on `CKR_FUNCTION_FAILED`.
        for _ in 0..3 {
            // SAFETY: Generates asymmetric key pair with pinned templates and mechanism.
            rv = unsafe {
                func(
                    sess,
                    &raw mut native_mech.mech,
                    native_pub.as_mut_ptr(),
                    native_pub.len(),
                    native_priv.as_mut_ptr(),
                    native_priv.len(),
                    &raw mut h_pub,
                    &raw mut h_priv,
                )
            };
            if rv != CKR_FUNCTION_FAILED {
                break;
            }
        }
        drop(native_priv);
        drop(native_pub);
        drop(native_mech);
        check_rv(&thread, rv).await?;
        let pair = vec![ck_ulong_to_jlong(h_pub), ck_ulong_to_jlong(h_priv)];
        Ok(Some(new_long_array(&thread, pair).await?))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (priv_tmpl, pub_tmpl, j_mech, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_WrapKey(JLsun/security/pkcs11/wrapper/CK_MECHANISM;JJ)[B",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_wrap_key<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h_key = parameters.pop_long()?;
    let h_wrapping_key = parameters.pop_long()?;
    let j_mech = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(&thread, module.fn_list.c_wrap_key, "C_WrapKey").await?;
        let mut native_mech = NativeMechanism::from_java(&j_mech, false)?;
        let sess = jlong_to_ck_ulong(h_session);
        let wrap_key = jlong_to_ck_ulong(h_wrapping_key);
        let target_key = jlong_to_ck_ulong(h_key);
        let mut wrapped = vec![0u8; 4096];
        let mut wrapped_len = usize_to_ck_ulong(wrapped.len());
        // SAFETY: Wraps `target_key` under `wrap_key`.
        let mut rv = unsafe {
            func(
                sess,
                &raw mut native_mech.mech,
                wrap_key,
                target_key,
                wrapped.as_mut_ptr(),
                &raw mut wrapped_len,
            )
        };
        if rv == CKR_BUFFER_TOO_SMALL {
            let needed = ck_ulong_to_usize(wrapped_len);
            wrapped.resize(needed, 0);
            let mut dummy = 0u8;
            // SAFETY: Retries `C_WrapKey` with reported buffer length.
            rv = unsafe {
                func(
                    sess,
                    &raw mut native_mech.mech,
                    wrap_key,
                    target_key,
                    buf_mut_ptr_or_dummy(&mut wrapped, &mut dummy),
                    &raw mut wrapped_len,
                )
            };
        }
        drop(native_mech);
        check_rv(&thread, rv).await?;
        let actual = ck_ulong_to_usize(wrapped_len).min(wrapped.len());
        wrapped.truncate(actual);
        Ok(Some(new_byte_array(&thread, &wrapped).await?))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (h_key, h_wrapping_key, j_mech, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_UnwrapKey(JLsun/security/pkcs11/wrapper/CK_MECHANISM;J[B[Lsun/security/pkcs11/wrapper/CK_ATTRIBUTE;)J",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_unwrap_key<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let template = Value::Object(parameters.pop_reference()?);
    let wrapped_key = Value::Object(parameters.pop_reference()?);
    let h_unwrapping_key = parameters.pop_long()?;
    let j_mech = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    if wrapped_key.is_null() {
        return Err(NullPointerException(Some("wrappedKey is null".to_string())).into());
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(&thread, module.fn_list.c_unwrap_key, "C_UnwrapKey").await?;
        let mut native_mech = NativeMechanism::from_java(&j_mech, false)?;
        let mut native_tmpl = NativeTemplate::from_java(&template)?;
        let mut wrapped = signed_to_bytes(&wrapped_key.as_byte_vec_ref()?);
        let mut dummy = 0u8;
        let mut h_key: CkObjectHandle = 0;
        // SAFETY: Unwraps `wrapped` into a new Cryptoki key object.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                &raw mut native_mech.mech,
                jlong_to_ck_ulong(h_unwrapping_key),
                buf_mut_ptr_or_dummy(&mut wrapped, &mut dummy),
                usize_to_ck_ulong(wrapped.len()),
                native_tmpl.as_mut_ptr(),
                native_tmpl.len(),
                &raw mut h_key,
            )
        };
        drop(native_tmpl);
        drop(native_mech);
        check_rv(&thread, rv).await?;
        Ok(Some(Value::Long(ck_ulong_to_jlong(h_key))))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (
            template,
            wrapped_key,
            h_unwrapping_key,
            j_mech,
            h_session,
            receiver,
        );
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_DeriveKey(JLsun/security/pkcs11/wrapper/CK_MECHANISM;J[Lsun/security/pkcs11/wrapper/CK_ATTRIBUTE;)J",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_derive_key<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let template = Value::Object(parameters.pop_reference()?);
    let h_base_key = parameters.pop_long()?;
    let j_mech = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(&thread, module.fn_list.c_derive_key, "C_DeriveKey").await?;
        let mut native_mech = NativeMechanism::from_java(&j_mech, false)?;
        let mut native_tmpl = NativeTemplate::from_java(&template)?;
        let mech_id = native_mech.mech.mechanism;
        let null_out_key = matches!(
            mech_id,
            CKM_SSL3_KEY_AND_MAC_DERIVE
                | CKM_TLS_KEY_AND_MAC_DERIVE
                | CKM_TLS12_KEY_AND_MAC_DERIVE
                | CKM_TLS_PRF
        );
        let mut h_key: CkObjectHandle = 0;
        let ph_key = if null_out_key {
            ptr::null_mut()
        } else {
            &raw mut h_key
        };
        // SAFETY: Derives key material with pinned mechanism and template buffers.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                &raw mut native_mech.mech,
                jlong_to_ck_ulong(h_base_key),
                native_tmpl.as_mut_ptr(),
                native_tmpl.len(),
                ph_key,
            )
        };
        drop(native_tmpl);
        check_rv(&thread, rv).await?;
        native_mech.write_back(&thread, &j_mech).await?;
        Ok(Some(Value::Long(if null_out_key {
            0
        } else {
            ck_ulong_to_jlong(h_key)
        })))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (template, h_base_key, j_mech, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[cfg(not(target_family = "wasm"))]
fn probe_single_attr(
    get_attr: unsafe extern "C" fn(
        CkSessionHandle,
        CkObjectHandle,
        *mut CkAttribute,
        CkUlong,
    ) -> CkRv,
    sess: CkSessionHandle,
    obj: CkObjectHandle,
    attr_type: CkAttributeType,
) -> Option<Vec<u8>> {
    let mut attr = CkAttribute {
        type_: attr_type,
        p_value: ptr::null_mut(),
        ul_value_len: 0,
    };
    // SAFETY: Queries byte length of single attribute.
    let rv = unsafe { get_attr(sess, obj, &raw mut attr, 1) };
    if rv != CKR_OK || attr.ul_value_len == CK_UNAVAILABLE_INFORMATION {
        return None;
    }
    let len = ck_ulong_to_usize(attr.ul_value_len);
    let mut buf = vec![0u8; len];
    if len > 0 {
        attr.p_value = buf.as_mut_ptr().cast::<c_void>();
        // SAFETY: Reads attribute value into `buf`.
        let rv = unsafe { get_attr(sess, obj, &raw mut attr, 1) };
        if rv != CKR_OK || attr.ul_value_len == CK_UNAVAILABLE_INFORMATION {
            buf.fill(0);
            return None;
        }
        buf.truncate(ck_ulong_to_usize(attr.ul_value_len).min(buf.len()));
    }
    Some(buf)
}

#[cfg(not(target_family = "wasm"))]
fn read_ck_ulong_bytes(bytes: &[u8]) -> Option<CkUlong> {
    if bytes.len() < size_of::<CkUlong>() {
        return None;
    }
    let mut val: CkUlong = 0;
    // SAFETY: `bytes.len() >= size_of::<CkUlong>()`.
    unsafe {
        ptr::copy_nonoverlapping(
            bytes.as_ptr(),
            (&raw mut val).cast::<u8>(),
            size_of::<CkUlong>(),
        );
    }
    Some(val)
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.getNativeKeyInfo(JJJLsun/security/pkcs11/wrapper/CK_MECHANISM;)[B",
    GreaterThanOrEqual(JAVA_11)
)]
#[expect(clippy::too_many_lines)]
pub async fn get_native_key_info<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let wrapping_mech = Value::Object(parameters.pop_reference()?);
    let h_wrapping_key = parameters.pop_long()?;
    let h_key = parameters.pop_long()?;
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let get_attr = require_fn(
            &thread,
            module.fn_list.c_get_attribute_value,
            "C_GetAttributeValue",
        )
        .await?;
        let sess = jlong_to_ck_ulong(h_session);
        let key = jlong_to_ck_ulong(h_key);

        let key_class = probe_single_attr(get_attr, sess, key, CKA_CLASS)
            .and_then(|b| read_ck_ulong_bytes(&b))
            .unwrap_or(CKO_SECRET_KEY);
        let key_type = probe_single_attr(get_attr, sess, key, CKA_KEY_TYPE)
            .and_then(|b| read_ck_ulong_bytes(&b))
            .unwrap_or(0);
        let sensitive = probe_single_attr(get_attr, sess, key, CKA_SENSITIVE)
            .and_then(|b| b.first().copied())
            .is_some_and(|v| v != 0);

        let mut attr_types: Vec<CkAttributeType> = vec![
            CKA_CLASS,
            CKA_KEY_TYPE,
            CKA_TOKEN,
            CKA_PRIVATE,
            CKA_MODIFIABLE,
            CKA_DERIVE,
            CKA_LOCAL,
            CKA_ENCRYPT,
            CKA_DECRYPT,
            CKA_SIGN,
            CKA_VERIFY,
            CKA_WRAP,
            CKA_UNWRAP,
            CKA_SENSITIVE,
            CKA_EXTRACTABLE,
            CKA_ALWAYS_SENSITIVE,
            CKA_NEVER_EXTRACTABLE,
        ];

        match key_class {
            CKO_SECRET_KEY => {
                attr_types.push(CKA_VALUE_LEN);
                if !sensitive {
                    attr_types.push(CKA_VALUE);
                }
            }
            CKO_PUBLIC_KEY | CKO_PRIVATE_KEY => match key_type {
                CKK_RSA => {
                    attr_types.extend_from_slice(&[CKA_MODULUS, CKA_PUBLIC_EXPONENT]);
                    if key_class == CKO_PRIVATE_KEY && !sensitive {
                        attr_types.extend_from_slice(&[
                            CKA_PRIVATE_EXPONENT,
                            CKA_PRIME_1,
                            CKA_PRIME_2,
                            CKA_EXPONENT_1,
                            CKA_EXPONENT_2,
                            CKA_COEFFICIENT,
                        ]);
                    }
                }
                CKK_DSA => {
                    attr_types.extend_from_slice(&[CKA_PRIME, CKA_SUBPRIME, CKA_BASE]);
                    if !sensitive || key_class == CKO_PUBLIC_KEY {
                        attr_types.push(CKA_VALUE);
                    }
                }
                CKK_DH => {
                    attr_types.extend_from_slice(&[CKA_PRIME, CKA_BASE, CKA_VALUE_BITS]);
                    if !sensitive || key_class == CKO_PUBLIC_KEY {
                        attr_types.push(CKA_VALUE);
                    }
                }
                CKK_EC => {
                    attr_types.push(CKA_EC_PARAMS);
                    if key_class == CKO_PUBLIC_KEY {
                        attr_types.push(CKA_EC_POINT);
                    } else if !sensitive {
                        attr_types.push(CKA_VALUE);
                    }
                }
                _ => {
                    if !sensitive {
                        attr_types.push(CKA_VALUE);
                    }
                }
            },
            _ => {}
        }

        let mut collected: Vec<(u64, Vec<u8>)> = Vec::new();
        for attr_t in attr_types {
            if let Some(val) = probe_single_attr(get_attr, sess, key, attr_t) {
                collected.push((ck_ulong_to_u64(attr_t), val));
            }
        }

        let wrapped = if sensitive {
            if h_wrapping_key == 0 || wrapping_mech.is_null() {
                return Ok(Some(Value::Object(None)));
            }
            let wrap_fn = require_fn(&thread, module.fn_list.c_wrap_key, "C_WrapKey").await?;
            let mut native_mech = NativeMechanism::from_java(&wrapping_mech, false)?;
            let mut buf = vec![0u8; 4096];
            let mut len = usize_to_ck_ulong(buf.len());
            // SAFETY: Wraps sensitive key under `h_wrapping_key`.
            let mut rv = unsafe {
                wrap_fn(
                    sess,
                    &raw mut native_mech.mech,
                    jlong_to_ck_ulong(h_wrapping_key),
                    key,
                    buf.as_mut_ptr(),
                    &raw mut len,
                )
            };
            if rv == CKR_BUFFER_TOO_SMALL {
                buf.resize(ck_ulong_to_usize(len), 0);
                let mut dummy = 0u8;
                // SAFETY: Retries wrap with exact buffer length.
                rv = unsafe {
                    wrap_fn(
                        sess,
                        &raw mut native_mech.mech,
                        jlong_to_ck_ulong(h_wrapping_key),
                        key,
                        buf_mut_ptr_or_dummy(&mut buf, &mut dummy),
                        &raw mut len,
                    )
                };
            }
            drop(native_mech);
            if rv != CKR_OK {
                return Ok(Some(Value::Object(None)));
            }
            buf.truncate(ck_ulong_to_usize(len).min(buf.len()));
            Some(buf)
        } else {
            None
        };

        let serialized = serialize_native_key_info(&collected, wrapped.as_deref());
        for (_, mut v) in collected {
            v.fill(0);
        }
        Ok(Some(new_byte_array(&thread, &serialized).await?))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (wrapping_mech, h_wrapping_key, h_key, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.createNativeKey(J[BJLsun/security/pkcs11/wrapper/CK_MECHANISM;)J",
    GreaterThanOrEqual(JAVA_11)
)]
#[expect(clippy::too_many_lines)]
pub async fn create_native_key<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let wrapping_mech = Value::Object(parameters.pop_reference()?);
    let h_wrapping_key = parameters.pop_long()?;
    let key_info = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    if key_info.is_null() {
        return Err(NullPointerException(Some("keyInfo is null".to_string())).into());
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let raw_bytes = signed_to_bytes(&key_info.as_byte_vec_ref()?);
        let Some((attrs, wrapped)) = deserialize_native_key_info(&raw_bytes) else {
            return Err(throw_pkcs11_runtime_exception(
                &thread,
                "Invalid serialized native key info",
            )
            .await);
        };

        let sess = jlong_to_ck_ulong(h_session);
        let (rv, h_key) = if let Some(mut wrapped_bytes) = wrapped {
            let unwrap_fn = require_fn(&thread, module.fn_list.c_unwrap_key, "C_UnwrapKey").await?;
            let mut native_mech = NativeMechanism::from_java(&wrapping_mech, false)?;
            let mut owned_vals: Vec<Box<[u8]>> = Vec::new();
            let mut ck_attrs: Vec<CkAttribute> = Vec::new();
            for (attr_t_u64, val) in attrs {
                let attr_t = u64_to_ck_ulong(attr_t_u64);
                if matches!(
                    attr_t,
                    CKA_ALWAYS_SENSITIVE | CKA_NEVER_EXTRACTABLE | CKA_LOCAL
                ) {
                    continue;
                }
                let len = usize_to_ck_ulong(val.len());
                let mut boxed = val.into_boxed_slice();
                let ptr = if boxed.is_empty() {
                    ptr::null_mut()
                } else {
                    boxed.as_mut_ptr().cast::<c_void>()
                };
                owned_vals.push(boxed);
                ck_attrs.push(CkAttribute {
                    type_: attr_t,
                    p_value: ptr,
                    ul_value_len: len,
                });
            }
            let mut dummy = 0u8;
            let mut h_key: CkObjectHandle = 0;
            let tmpl_ptr = if ck_attrs.is_empty() {
                ptr::null_mut()
            } else {
                ck_attrs.as_mut_ptr()
            };
            // SAFETY: Unwraps serialized sensitive key back into `h_session`.
            let rv = unsafe {
                unwrap_fn(
                    sess,
                    &raw mut native_mech.mech,
                    jlong_to_ck_ulong(h_wrapping_key),
                    buf_mut_ptr_or_dummy(&mut wrapped_bytes, &mut dummy),
                    usize_to_ck_ulong(wrapped_bytes.len()),
                    tmpl_ptr,
                    usize_to_ck_ulong(ck_attrs.len()),
                    &raw mut h_key,
                )
            };
            for buf in &mut owned_vals {
                buf.fill(0);
            }
            (rv, h_key)
        } else {
            let create_fn =
                require_fn(&thread, module.fn_list.c_create_object, "C_CreateObject").await?;
            let mut owned_vals: Vec<Box<[u8]>> = Vec::new();
            let mut ck_attrs: Vec<CkAttribute> = Vec::new();
            for (attr_t_u64, val) in attrs {
                let attr_t = u64_to_ck_ulong(attr_t_u64);
                if matches!(
                    attr_t,
                    CKA_ALWAYS_SENSITIVE | CKA_NEVER_EXTRACTABLE | CKA_LOCAL
                ) {
                    continue;
                }
                let len = usize_to_ck_ulong(val.len());
                let mut boxed = val.into_boxed_slice();
                let ptr = if boxed.is_empty() {
                    ptr::null_mut()
                } else {
                    boxed.as_mut_ptr().cast::<c_void>()
                };
                owned_vals.push(boxed);
                ck_attrs.push(CkAttribute {
                    type_: attr_t,
                    p_value: ptr,
                    ul_value_len: len,
                });
            }
            let mut h_key: CkObjectHandle = 0;
            let tmpl_ptr = if ck_attrs.is_empty() {
                ptr::null_mut()
            } else {
                ck_attrs.as_mut_ptr()
            };
            // SAFETY: Recreates non-sensitive key object in `h_session`.
            let rv = unsafe {
                create_fn(
                    sess,
                    tmpl_ptr,
                    usize_to_ck_ulong(ck_attrs.len()),
                    &raw mut h_key,
                )
            };
            for buf in &mut owned_vals {
                buf.fill(0);
            }
            (rv, h_key)
        };
        check_rv(&thread, rv).await?;
        Ok(Some(Value::Long(ck_ulong_to_jlong(h_key))))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (wrapping_mech, h_wrapping_key, key_info, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}
