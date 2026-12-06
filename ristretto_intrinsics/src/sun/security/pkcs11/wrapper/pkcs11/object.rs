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
use super::{check_rv, get_module, require_fn};
#[cfg(not(target_family = "wasm"))]
use crate::sun::security::pkcs11::convert::{
    NativeTemplate, ck_attr_bytes_to_java, ck_ulong_to_jlong, ck_ulong_to_usize, jlong_to_ck_ulong,
    new_long_array, throw_pkcs11_exception, usize_to_ck_ulong,
};
#[cfg(not(target_family = "wasm"))]
use crate::sun::security::pkcs11::ffi::{
    CK_UNAVAILABLE_INFORMATION, CKR_ATTRIBUTE_SENSITIVE, CKR_ATTRIBUTE_TYPE_INVALID, CKR_OK,
    CkAttribute, CkAttributeType, CkObjectHandle, CkRv, CkUlong,
};
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
#[cfg(not(target_family = "wasm"))]
use ristretto_classloader::FlatReference;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
#[cfg(not(target_family = "wasm"))]
use std::ffi::c_void;
#[cfg(not(target_family = "wasm"))]
use std::ptr;
use std::sync::Arc;

#[cfg(not(target_family = "wasm"))]
fn format_unavailable_attrs(attrs: &[CkAttribute]) -> Option<String> {
    let mut parts = Vec::new();
    for attr in attrs {
        let len = attr.ul_value_len;
        if len == CK_UNAVAILABLE_INFORMATION {
            let t = attr.type_;
            parts.push(format!("0x{t:X}"));
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(format!(" {}", parts.join(" ")))
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_CreateObject(J[Lsun/security/pkcs11/wrapper/CK_ATTRIBUTE;)J",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_create_object<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let template = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(&thread, module.fn_list.c_create_object, "C_CreateObject").await?;
        let mut native_tmpl = NativeTemplate::from_java(&template)?;
        let mut h_obj: CkObjectHandle = 0;
        // SAFETY: `native_tmpl` pins all attribute value buffers for the duration of the call.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                native_tmpl.as_mut_ptr(),
                native_tmpl.len(),
                &raw mut h_obj,
            )
        };
        drop(native_tmpl);
        check_rv(&thread, rv).await?;
        Ok(Some(Value::Long(ck_ulong_to_jlong(h_obj))))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (template, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_CopyObject(JJ[Lsun/security/pkcs11/wrapper/CK_ATTRIBUTE;)J",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_copy_object<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let template = Value::Object(parameters.pop_reference()?);
    let h_object = parameters.pop_long()?;
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(&thread, module.fn_list.c_copy_object, "C_CopyObject").await?;
        let mut native_tmpl = NativeTemplate::from_java(&template)?;
        let mut h_new: CkObjectHandle = 0;
        // SAFETY: Copies `h_object` with optional attribute overrides in `native_tmpl`.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                jlong_to_ck_ulong(h_object),
                native_tmpl.as_mut_ptr(),
                native_tmpl.len(),
                &raw mut h_new,
            )
        };
        drop(native_tmpl);
        check_rv(&thread, rv).await?;
        Ok(Some(Value::Long(ck_ulong_to_jlong(h_new))))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (template, h_object, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_DestroyObject(JJ)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_destroy_object<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h_object = parameters.pop_long()?;
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(&thread, module.fn_list.c_destroy_object, "C_DestroyObject").await?;
        // SAFETY: Destroys `h_object` in `h_session`.
        let rv = unsafe { func(jlong_to_ck_ulong(h_session), jlong_to_ck_ulong(h_object)) };
        check_rv(&thread, rv).await?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (h_object, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[cfg(not(target_family = "wasm"))]
type FetchedAttrs =
    std::result::Result<Vec<(CkAttributeType, Option<Vec<u8>>)>, (CkRv, Option<String>)>;

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_GetAttributeValue(JJ[Lsun/security/pkcs11/wrapper/CK_ATTRIBUTE;)V",
    GreaterThanOrEqual(JAVA_11)
)]
#[expect(clippy::too_many_lines)]
pub async fn c_get_attribute_value<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let template = Value::Object(parameters.pop_reference()?);
    let h_object = parameters.pop_long()?;
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    if template.is_null() {
        return Ok(None);
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(
            &thread,
            module.fn_list.c_get_attribute_value,
            "C_GetAttributeValue",
        )
        .await?;

        let elements: Vec<Value> = {
            let reference = template.as_reference()?;
            match &*reference {
                FlatReference::Array(arr) => (0..arr.len()).filter_map(|i| arr.get(i)).collect(),
                _ => return Ok(None),
            }
        };
        if elements.is_empty() {
            return Ok(None);
        }

        let attr_types: Vec<CkAttributeType> = elements
            .iter()
            .map(|elem| {
                if elem.is_null() {
                    Ok(0)
                } else {
                    Ok(jlong_to_ck_ulong(
                        elem.as_object_ref()?.value("type")?.as_i64()?,
                    ))
                }
            })
            .collect::<Result<Vec<_>>>()?;

        let fetched: FetchedAttrs = {
            let mut ck_attrs: Vec<CkAttribute> = attr_types
                .iter()
                .map(|&t| CkAttribute {
                    type_: t,
                    p_value: ptr::null_mut(),
                    ul_value_len: 0,
                })
                .collect();

            let sess = jlong_to_ck_ulong(h_session);
            let obj = jlong_to_ck_ulong(h_object);
            let count = usize_to_ck_ulong(ck_attrs.len());

            // Pass 1: query attribute byte lengths
            // SAFETY: `ck_attrs` has `count` valid entries with null `p_value`.
            let rv1 = unsafe { func(sess, obj, ck_attrs.as_mut_ptr(), count) };
            if rv1 == CKR_OK {
                // Allocate buffers and perform Pass 2
                let mut bufs: Vec<Vec<u8>> = Vec::with_capacity(ck_attrs.len());
                for attr in &mut ck_attrs {
                    let len = attr.ul_value_len;
                    if len > 0 && len != CK_UNAVAILABLE_INFORMATION {
                        let mut buf = vec![0u8; ck_ulong_to_usize(len)];
                        attr.p_value = buf.as_mut_ptr().cast::<c_void>();
                        bufs.push(buf);
                    } else {
                        attr.p_value = ptr::null_mut();
                        bufs.push(Vec::new());
                    }
                }

                // SAFETY: Each non-null `p_value` points to its owned buffer in `bufs`.
                let rv2 = unsafe { func(sess, obj, ck_attrs.as_mut_ptr(), count) };
                if rv2 == CKR_OK {
                    let mut out = Vec::with_capacity(ck_attrs.len());
                    for (attr, mut buf) in ck_attrs.into_iter().zip(bufs) {
                        let raw_len = attr.ul_value_len;
                        if raw_len == CK_UNAVAILABLE_INFORMATION {
                            buf.fill(0);
                            out.push((attr.type_, None));
                        } else {
                            let actual = ck_ulong_to_usize(raw_len).min(buf.len());
                            buf.truncate(actual);
                            out.push((attr.type_, Some(buf)));
                        }
                    }
                    Ok(out)
                } else {
                    let extra =
                        if rv2 == CKR_ATTRIBUTE_SENSITIVE || rv2 == CKR_ATTRIBUTE_TYPE_INVALID {
                            format_unavailable_attrs(&ck_attrs)
                        } else {
                            None
                        };
                    for buf in &mut bufs {
                        buf.fill(0);
                    }
                    Err((rv2, extra))
                }
            } else {
                let extra = if rv1 == CKR_ATTRIBUTE_SENSITIVE || rv1 == CKR_ATTRIBUTE_TYPE_INVALID {
                    format_unavailable_attrs(&ck_attrs)
                } else {
                    None
                };
                Err((rv1, extra))
            }
        };

        let results = match fetched {
            Ok(r) => r,
            Err((rv, extra)) => {
                return Err(throw_pkcs11_exception(&thread, rv, extra.as_deref()).await);
            }
        };

        for (elem, (attr_type, maybe_buf)) in elements.iter().zip(results) {
            if elem.is_null() {
                continue;
            }
            let java_val = match maybe_buf {
                None => Value::Object(None),
                Some(mut buf) => {
                    let val = ck_attr_bytes_to_java(&thread, attr_type, &buf).await?;
                    buf.fill(0);
                    val
                }
            };
            elem.as_object_mut()?.set_value("pValue", java_val)?;
        }
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (template, h_object, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_SetAttributeValue(JJ[Lsun/security/pkcs11/wrapper/CK_ATTRIBUTE;)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_set_attribute_value<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let template = Value::Object(parameters.pop_reference()?);
    let h_object = parameters.pop_long()?;
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(
            &thread,
            module.fn_list.c_set_attribute_value,
            "C_SetAttributeValue",
        )
        .await?;
        let mut native_tmpl = NativeTemplate::from_java(&template)?;
        // SAFETY: Updates attributes on `h_object` using pinned buffers in `native_tmpl`.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                jlong_to_ck_ulong(h_object),
                native_tmpl.as_mut_ptr(),
                native_tmpl.len(),
            )
        };
        drop(native_tmpl);
        check_rv(&thread, rv).await?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (template, h_object, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_FindObjectsInit(J[Lsun/security/pkcs11/wrapper/CK_ATTRIBUTE;)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_find_objects_init<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let template = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(
            &thread,
            module.fn_list.c_find_objects_init,
            "C_FindObjectsInit",
        )
        .await?;
        let mut native_tmpl = NativeTemplate::from_java(&template)?;
        // SAFETY: Initializes object search with `native_tmpl`.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                native_tmpl.as_mut_ptr(),
                native_tmpl.len(),
            )
        };
        drop(native_tmpl);
        check_rv(&thread, rv).await?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (template, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_FindObjects(JJ)[J",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_find_objects<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let max_count = parameters.pop_long()?;
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(&thread, module.fn_list.c_find_objects, "C_FindObjects").await?;
        let cap = usize::try_from(max_count.max(0)).unwrap_or(0);
        if cap == 0 {
            return Ok(Some(new_long_array(&thread, Vec::new()).await?));
        }
        let mut handles = vec![0 as CkObjectHandle; cap];
        let mut found: CkUlong = 0;
        // SAFETY: `handles` has capacity `cap`.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                handles.as_mut_ptr(),
                usize_to_ck_ulong(cap),
                &raw mut found,
            )
        };
        check_rv(&thread, rv).await?;
        let n = ck_ulong_to_usize(found).min(handles.len());
        let longs: Vec<i64> = handles.into_iter().take(n).map(ck_ulong_to_jlong).collect();
        Ok(Some(new_long_array(&thread, longs).await?))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (max_count, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_FindObjectsFinal(J)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_find_objects_final<T: Thread + 'static>(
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
            module.fn_list.c_find_objects_final,
            "C_FindObjectsFinal",
        )
        .await?;
        // SAFETY: Terminates object search on `h_session`.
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
