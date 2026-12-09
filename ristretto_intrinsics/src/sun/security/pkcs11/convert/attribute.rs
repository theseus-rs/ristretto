#![expect(
    unsafe_code,
    reason = "Marshaling Java CK_ATTRIBUTE arrays to Cryptoki C structs uses raw pointers into owned buffers"
)]

use super::{
    ck_ulong_to_jlong, jlong_to_ck_ulong, new_byte_array, new_char_array, new_long_array,
    signed_to_bytes, usize_to_ck_ulong,
};
use crate::sun::security::pkcs11::ffi::{
    CKA_ALLOWED_MECHANISMS, CKA_ALWAYS_AUTHENTICATE, CKA_ALWAYS_SENSITIVE, CKA_APPLICATION,
    CKA_AUTH_PIN_FLAGS, CKA_CERTIFICATE_CATEGORY, CKA_CERTIFICATE_TYPE, CKA_CLASS, CKA_COPYABLE,
    CKA_DECRYPT, CKA_DERIVE, CKA_DESTROYABLE, CKA_ENCRYPT, CKA_END_DATE, CKA_EXTRACTABLE,
    CKA_HAS_RESET, CKA_HW_FEATURE_TYPE, CKA_JAVA_MIDP_SECURITY_DOMAIN, CKA_KEY_GEN_MECHANISM,
    CKA_KEY_TYPE, CKA_LABEL, CKA_LOCAL, CKA_MODIFIABLE, CKA_MODULUS_BITS, CKA_NETSCAPE_TRUST_BASE,
    CKA_NETSCAPE_TRUST_END, CKA_NEVER_EXTRACTABLE, CKA_PRIME_BITS, CKA_PRIVATE, CKA_RESET_ON_INIT,
    CKA_SECONDARY_AUTH, CKA_SENSITIVE, CKA_SIGN, CKA_SIGN_RECOVER, CKA_START_DATE,
    CKA_SUBPRIME_BITS, CKA_TOKEN, CKA_TRUSTED, CKA_UNWRAP, CKA_URL, CKA_VALUE_BITS, CKA_VALUE_LEN,
    CKA_VERIFY, CKA_VERIFY_RECOVER, CKA_WRAP, CKA_WRAP_WITH_TRUSTED, CkAttribute, CkAttributeType,
    CkBbool, CkDate, CkUlong,
};
use ristretto_classloader::{FlatReference, Value};
use ristretto_types::{Result, Thread};
use std::ffi::c_void;
use std::ptr;
use std::sync::Arc;

/// Owned native Cryptoki attribute array with pinned backing buffers (zeroized on drop).
pub(crate) struct NativeTemplate {
    pub(crate) attrs: Vec<CkAttribute>,
    pub(super) buffers: Vec<Box<[u8]>>,
    pub(super) nested: Vec<Self>,
}

#[expect(
    clippy::non_send_fields_in_send_ty,
    reason = "All p_value pointers inside attrs point exclusively into owned buffers inside self"
)]
// SAFETY: All `p_value` pointers inside `attrs` point exclusively into owned buffers inside `self`.
unsafe impl Send for NativeTemplate {}

impl Drop for NativeTemplate {
    fn drop(&mut self) {
        for buf in &mut self.buffers {
            buf.fill(0);
        }
    }
}

impl NativeTemplate {
    pub(crate) fn from_java(val: &Value) -> Result<Self> {
        let mut out = Self {
            attrs: Vec::new(),
            buffers: Vec::new(),
            nested: Vec::new(),
        };
        if val.is_null() {
            return Ok(out);
        }
        let elements = {
            let reference = val.as_reference()?;
            match &*reference {
                FlatReference::Array(arr) => (0..arr.len())
                    .filter_map(|i| arr.get(i))
                    .collect::<Vec<_>>(),
                _ => return Ok(out),
            }
        };
        out.attrs.reserve(elements.len());
        for elem in elements {
            if elem.is_null() {
                continue;
            }
            let (attr_type, attr_val) = {
                let obj = elem.as_object_ref()?;
                (obj.value("type")?.as_i64()?, obj.value("pValue")?)
            };
            let ck_type = jlong_to_ck_ulong(attr_type);
            if attr_val.is_null() {
                out.attrs.push(CkAttribute {
                    type_: ck_type,
                    p_value: ptr::null_mut(),
                    ul_value_len: 0,
                });
                continue;
            }

            let encoded = encode_java_attr_value(&attr_val, &mut out.nested)?;
            match encoded {
                EncodedAttr::Bytes(bytes) => {
                    let len = usize_to_ck_ulong(bytes.len());
                    let mut boxed = bytes.into_boxed_slice();
                    let ptr = if boxed.is_empty() {
                        ptr::null_mut()
                    } else {
                        boxed.as_mut_ptr().cast::<c_void>()
                    };
                    out.buffers.push(boxed);
                    out.attrs.push(CkAttribute {
                        type_: ck_type,
                        p_value: ptr,
                        ul_value_len: len,
                    });
                }
                EncodedAttr::NestedIndex(idx) => {
                    if let Some(child) = out.nested.get_mut(idx) {
                        let byte_len = child.attrs.len() * size_of::<CkAttribute>();
                        let ptr = if child.attrs.is_empty() {
                            ptr::null_mut()
                        } else {
                            child.attrs.as_mut_ptr().cast::<c_void>()
                        };
                        out.attrs.push(CkAttribute {
                            type_: ck_type,
                            p_value: ptr,
                            ul_value_len: usize_to_ck_ulong(byte_len),
                        });
                    }
                }
            }
        }
        Ok(out)
    }

    pub(crate) fn as_mut_ptr(&mut self) -> *mut CkAttribute {
        if self.attrs.is_empty() {
            ptr::null_mut()
        } else {
            self.attrs.as_mut_ptr()
        }
    }

    pub(crate) fn len(&self) -> CkUlong {
        usize_to_ck_ulong(self.attrs.len())
    }
}

pub(super) enum EncodedAttr {
    Bytes(Vec<u8>),
    NestedIndex(usize),
}

pub(super) fn encode_java_attr_value(
    val: &Value,
    nested: &mut Vec<NativeTemplate>,
) -> Result<EncodedAttr> {
    let reference = val.as_reference()?;
    match &*reference {
        FlatReference::ByteArray(arr) => Ok(EncodedAttr::Bytes(signed_to_bytes(arr))),
        FlatReference::CharArray(arr) => {
            let bytes: Vec<u8> = arr.iter().map(|&c| (c & 0xFF) as u8).collect();
            Ok(EncodedAttr::Bytes(bytes))
        }
        FlatReference::LongArray(arr) => {
            let mut bytes = Vec::with_capacity(arr.len() * size_of::<CkUlong>());
            for &v in *arr {
                let ck = jlong_to_ck_ulong(v);
                bytes.extend_from_slice(&ck.to_ne_bytes());
            }
            Ok(EncodedAttr::Bytes(bytes))
        }
        FlatReference::Array(arr)
            if arr.class.name() == "[Lsun/security/pkcs11/wrapper/CK_ATTRIBUTE;" =>
        {
            drop(reference);
            let child = NativeTemplate::from_java(val)?;
            let idx = nested.len();
            nested.push(child);
            Ok(EncodedAttr::NestedIndex(idx))
        }
        FlatReference::Object(obj) => {
            let class_name = obj.class().name();
            match class_name {
                "java/lang/Boolean" => {
                    let b = obj.value("value")?.as_bool()?;
                    Ok(EncodedAttr::Bytes(vec![CkBbool::from(b)]))
                }
                "java/lang/Long" => {
                    let v = obj.value("value")?.as_i64()?;
                    let ck = jlong_to_ck_ulong(v);
                    Ok(EncodedAttr::Bytes(ck.to_ne_bytes().to_vec()))
                }
                "java/lang/Integer" => {
                    let v = obj.value("value")?.as_i32()?;
                    let ck = jlong_to_ck_ulong(i64::from(v));
                    Ok(EncodedAttr::Bytes(ck.to_ne_bytes().to_vec()))
                }
                "java/lang/String" => {
                    drop(reference);
                    let text = val.as_string()?;
                    Ok(EncodedAttr::Bytes(text.into_bytes()))
                }
                "sun/security/pkcs11/wrapper/CK_DATE" => {
                    let y = obj.value("year")?;
                    let m = obj.value("month")?;
                    let d = obj.value("day")?;
                    let mut date = CkDate {
                        year: [0; 4],
                        month: [0; 2],
                        day: [0; 2],
                    };
                    if !y.is_null() {
                        for (dst, &ch) in date.year.iter_mut().zip(y.as_char_vec_ref()?.iter()) {
                            *dst = (ch & 0xFF) as u8;
                        }
                    }
                    if !m.is_null() {
                        for (dst, &ch) in date.month.iter_mut().zip(m.as_char_vec_ref()?.iter()) {
                            *dst = (ch & 0xFF) as u8;
                        }
                    }
                    if !d.is_null() {
                        for (dst, &ch) in date.day.iter_mut().zip(d.as_char_vec_ref()?.iter()) {
                            *dst = (ch & 0xFF) as u8;
                        }
                    }
                    let mut bytes = Vec::with_capacity(8);
                    bytes.extend_from_slice(&date.year);
                    bytes.extend_from_slice(&date.month);
                    bytes.extend_from_slice(&date.day);
                    Ok(EncodedAttr::Bytes(bytes))
                }
                _ => Ok(EncodedAttr::Bytes(Vec::new())),
            }
        }
        _ => Ok(EncodedAttr::Bytes(Vec::new())),
    }
}

fn is_boolean_attr(t: CkAttributeType) -> bool {
    matches!(
        t,
        CKA_TOKEN
            | CKA_PRIVATE
            | CKA_TRUSTED
            | CKA_SENSITIVE
            | CKA_ENCRYPT
            | CKA_DECRYPT
            | CKA_WRAP
            | CKA_UNWRAP
            | CKA_SIGN
            | CKA_SIGN_RECOVER
            | CKA_VERIFY
            | CKA_VERIFY_RECOVER
            | CKA_DERIVE
            | CKA_EXTRACTABLE
            | CKA_LOCAL
            | CKA_NEVER_EXTRACTABLE
            | CKA_ALWAYS_SENSITIVE
            | CKA_MODIFIABLE
            | CKA_COPYABLE
            | CKA_DESTROYABLE
            | CKA_SECONDARY_AUTH
            | CKA_ALWAYS_AUTHENTICATE
            | CKA_WRAP_WITH_TRUSTED
            | CKA_RESET_ON_INIT
            | CKA_HAS_RESET
    )
}

fn is_ulong_attr(t: CkAttributeType) -> bool {
    matches!(
        t,
        CKA_CLASS
            | CKA_CERTIFICATE_TYPE
            | CKA_KEY_TYPE
            | CKA_MODULUS_BITS
            | CKA_PRIME_BITS
            | CKA_SUBPRIME_BITS
            | CKA_VALUE_BITS
            | CKA_VALUE_LEN
            | CKA_KEY_GEN_MECHANISM
            | CKA_AUTH_PIN_FLAGS
            | CKA_HW_FEATURE_TYPE
            | CKA_CERTIFICATE_CATEGORY
            | CKA_JAVA_MIDP_SECURITY_DOMAIN
    ) || (CKA_NETSCAPE_TRUST_BASE..=CKA_NETSCAPE_TRUST_END).contains(&t)
}

fn is_char_array_attr(t: CkAttributeType) -> bool {
    matches!(t, CKA_LABEL | CKA_APPLICATION | CKA_URL)
}

fn is_date_attr(t: CkAttributeType) -> bool {
    matches!(t, CKA_START_DATE | CKA_END_DATE)
}

/// Convert raw bytes read from `C_GetAttributeValue` into the expected Java `CK_ATTRIBUTE.pValue`.
pub(crate) async fn ck_attr_bytes_to_java<T: Thread + 'static>(
    thread: &Arc<T>,
    attr_type: CkAttributeType,
    bytes: &[u8],
) -> Result<Value> {
    if is_boolean_attr(attr_type) {
        let Some(&b) = bytes.first() else {
            return Ok(Value::Object(None));
        };
        return thread
            .object("java/lang/Boolean", "Z", &[Value::from(b != 0)])
            .await;
    }
    if is_ulong_attr(attr_type) {
        let ul_size = size_of::<CkUlong>();
        if bytes.len() < ul_size {
            return Ok(Value::Object(None));
        }
        let mut raw: CkUlong = 0;
        // SAFETY: `bytes.len() >= size_of::<CkUlong>()`.
        unsafe {
            ptr::copy_nonoverlapping(bytes.as_ptr(), (&raw mut raw).cast::<u8>(), ul_size);
        }
        return thread
            .object(
                "java/lang/Long",
                "J",
                &[Value::Long(ck_ulong_to_jlong(raw))],
            )
            .await;
    }
    if is_char_array_attr(attr_type) {
        return new_char_array(thread, bytes).await;
    }
    if is_date_attr(attr_type) {
        if bytes.len() < 8 {
            return Ok(Value::Object(None));
        }
        let y = new_char_array(thread, bytes.get(0..4).unwrap_or(&[])).await?;
        let m = new_char_array(thread, bytes.get(4..6).unwrap_or(&[])).await?;
        let d = new_char_array(thread, bytes.get(6..8).unwrap_or(&[])).await?;
        return thread
            .object("sun/security/pkcs11/wrapper/CK_DATE", "[C[C[C", &[y, m, d])
            .await;
    }
    if attr_type == CKA_ALLOWED_MECHANISMS {
        let ul_size = size_of::<CkUlong>();
        let count = bytes.len() / ul_size;
        let mut longs = Vec::with_capacity(count);
        for chunk in bytes.chunks_exact(ul_size) {
            let mut raw: CkUlong = 0;
            // SAFETY: `chunk.len() == ul_size`.
            unsafe {
                ptr::copy_nonoverlapping(chunk.as_ptr(), (&raw mut raw).cast::<u8>(), ul_size);
            }
            longs.push(ck_ulong_to_jlong(raw));
        }
        return new_long_array(thread, longs).await;
    }
    new_byte_array(thread, bytes).await
}
