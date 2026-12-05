//! Conversions between Java `sun.security.pkcs11.wrapper.CK_*` objects and native Cryptoki
//! C ABI structures, plus `DirectByteBuffer` memory I/O and exception helpers.

#![expect(
    unsafe_code,
    reason = "Marshaling Java CK_* objects to Cryptoki C structs uses raw pointers into owned buffers"
)]

use crate::sun::security::pkcs11::ffi::{
    CK_UNAVAILABLE_INFORMATION, CKA_ALLOWED_MECHANISMS, CKA_ALWAYS_AUTHENTICATE,
    CKA_ALWAYS_SENSITIVE, CKA_APPLICATION, CKA_AUTH_PIN_FLAGS, CKA_CERTIFICATE_CATEGORY,
    CKA_CERTIFICATE_TYPE, CKA_CLASS, CKA_COPYABLE, CKA_DECRYPT, CKA_DERIVE, CKA_DESTROYABLE,
    CKA_ENCRYPT, CKA_END_DATE, CKA_EXTRACTABLE, CKA_HAS_RESET, CKA_HW_FEATURE_TYPE,
    CKA_JAVA_MIDP_SECURITY_DOMAIN, CKA_KEY_GEN_MECHANISM, CKA_KEY_TYPE, CKA_LABEL, CKA_LOCAL,
    CKA_MODIFIABLE, CKA_MODULUS_BITS, CKA_NETSCAPE_TRUST_BASE, CKA_NETSCAPE_TRUST_END,
    CKA_NEVER_EXTRACTABLE, CKA_PRIME_BITS, CKA_PRIVATE, CKA_RESET_ON_INIT, CKA_SECONDARY_AUTH,
    CKA_SENSITIVE, CKA_SIGN, CKA_SIGN_RECOVER, CKA_START_DATE, CKA_SUBPRIME_BITS, CKA_TOKEN,
    CKA_TRUSTED, CKA_UNWRAP, CKA_URL, CKA_VALUE_BITS, CKA_VALUE_LEN, CKA_VERIFY,
    CKA_VERIFY_RECOVER, CKA_WRAP, CKA_WRAP_WITH_TRUSTED, CkAesCtrParams, CkAttribute,
    CkAttributeType, CkBbool, CkCcmParams, CkDate, CkEcdh1DeriveParams, CkEcdh2DeriveParams,
    CkGcmParams, CkGcmParamsNoIvBits, CkHkdfParams, CkInfo, CkKeyDerivationStringData, CkMechanism,
    CkMechanismInfo, CkMechanismType, CkPbeParams, CkPkcs5Pbkd2Params, CkPkcs5Pbkd2Params2,
    CkRsaPkcsOaepParams, CkRsaPkcsPssParams, CkRv, CkSalsa20Chacha20Poly1305Params, CkSessionInfo,
    CkSlotInfo, CkSsl3KeyMatOut, CkSsl3KeyMatParams, CkSsl3MasterKeyDeriveParams, CkSsl3RandomData,
    CkTls12ExtendedMasterKeyDeriveParams, CkTls12KeyMatParams, CkTls12MasterKeyDeriveParams,
    CkTlsMacParams, CkTlsPrfParams, CkTokenInfo, CkUlong, CkVersion,
};
use ristretto_classfile::JAVA_11;
use ristretto_classloader::{FlatReference, Reference, Value};
use ristretto_types::JavaError::{ArrayIndexOutOfBoundsException, NullPointerException};
use ristretto_types::{Error, JavaObject, Result, Thread, VM};
use std::ffi::c_void;
use std::ptr;
use std::sync::Arc;

pub(crate) fn bytes_to_signed(bytes: &[u8]) -> Vec<i8> {
    bytes.iter().map(|&b| b.cast_signed()).collect()
}

pub(crate) fn signed_to_bytes(bytes: &[i8]) -> Vec<u8> {
    bytes.iter().map(|&b| b.cast_unsigned()).collect()
}

pub(crate) fn jlong_to_ck_ulong(value: i64) -> CkUlong {
    #[cfg(target_family = "windows")]
    {
        #[expect(clippy::cast_possible_truncation)]
        {
            value.cast_unsigned() as CkUlong
        }
    }
    #[cfg(not(target_family = "windows"))]
    {
        CkUlong::try_from(value.cast_unsigned()).unwrap_or(0)
    }
}

pub(crate) fn ck_ulong_to_jlong(value: CkUlong) -> i64 {
    #[cfg(all(not(target_family = "windows"), target_pointer_width = "64"))]
    {
        value.cast_signed()
    }
    #[cfg(not(all(not(target_family = "windows"), target_pointer_width = "64")))]
    {
        i64::from(value)
    }
}

pub(crate) fn ck_ulong_special_to_jlong(value: CkUlong) -> i64 {
    if value == CK_UNAVAILABLE_INFORMATION {
        -1
    } else {
        ck_ulong_to_jlong(value)
    }
}

pub(crate) fn usize_to_ck_ulong(value: usize) -> CkUlong {
    CkUlong::try_from(value).unwrap_or(CkUlong::MAX)
}

pub(crate) fn ck_ulong_to_usize(value: CkUlong) -> usize {
    usize::try_from(value).unwrap_or(usize::MAX)
}

pub(crate) fn ck_ulong_to_u64(value: CkUlong) -> u64 {
    #[cfg(all(not(target_family = "windows"), target_pointer_width = "64"))]
    {
        value
    }
    #[cfg(not(all(not(target_family = "windows"), target_pointer_width = "64")))]
    {
        u64::from(value)
    }
}

pub(crate) fn u64_to_ck_ulong(value: u64) -> CkUlong {
    CkUlong::try_from(value).unwrap_or(0)
}

pub(crate) async fn new_byte_array<T: Thread + 'static>(
    thread: &Arc<T>,
    bytes: &[u8],
) -> Result<Value> {
    let vm = thread.vm()?;
    Ok(Value::try_new_object_async(
        vm.garbage_collector(),
        Reference::from(bytes_to_signed(bytes)),
    )
    .await?)
}

pub(crate) async fn new_char_array<T: Thread + 'static>(
    thread: &Arc<T>,
    bytes: &[u8],
) -> Result<Value> {
    let chars: Vec<u16> = bytes.iter().map(|&b| u16::from(b)).collect();
    let vm = thread.vm()?;
    Ok(Value::try_new_object_async(vm.garbage_collector(), Reference::CharArray(chars)).await?)
}

pub(crate) async fn new_long_array<T: Thread + 'static>(
    thread: &Arc<T>,
    longs: Vec<i64>,
) -> Result<Value> {
    let vm = thread.vm()?;
    Ok(Value::try_new_object_async(vm.garbage_collector(), Reference::from(longs)).await?)
}

/// Throw `sun.security.pkcs11.wrapper.PKCS11Exception`, adapting to the JDK ≤11 1-arg constructor
/// versus the JDK ≥17 2-arg `(long, String)` constructor.
pub(crate) async fn throw_pkcs11_exception<T: Thread + 'static>(
    thread: &Arc<T>,
    rv: CkRv,
    extra_info: Option<&str>,
) -> Error {
    let rv_long = ck_ulong_to_jlong(rv);
    let is_jdk11_or_older = thread
        .vm()
        .is_ok_and(|vm| vm.java_class_file_version() <= &JAVA_11);
    let exc_result = if is_jdk11_or_older {
        thread
            .object(
                "sun/security/pkcs11/wrapper/PKCS11Exception",
                "J",
                &[Value::Long(rv_long)],
            )
            .await
    } else {
        let extra_val = match extra_info {
            Some(text) => match text.to_object(thread).await {
                Ok(v) => v,
                Err(e) => return e,
            },
            None => Value::Object(None),
        };
        thread
            .object(
                "sun/security/pkcs11/wrapper/PKCS11Exception",
                "JLjava/lang/String;",
                &[Value::Long(rv_long), extra_val],
            )
            .await
    };
    match exc_result {
        Ok(exc) => Error::Throwable(exc),
        Err(err) => err,
    }
}

pub(crate) async fn throw_pkcs11_runtime_exception<T: Thread + 'static>(
    thread: &Arc<T>,
    message: &str,
) -> Error {
    match message.to_object(thread).await {
        Ok(msg) => match thread
            .object(
                "sun/security/pkcs11/wrapper/PKCS11RuntimeException",
                "Ljava/lang/String;",
                &[msg],
            )
            .await
        {
            Ok(exc) => Error::Throwable(exc),
            Err(err) => err,
        },
        Err(err) => err,
    }
}

/// Read input bytes either from a `DirectByteBuffer` handle (`vm.native_memory()`) or a Java `byte[]`.
pub(crate) fn read_input_bytes<T: Thread + 'static>(
    thread: &T,
    direct: i64,
    arr: &Value,
    ofs: i32,
    len: i32,
) -> Result<Vec<u8>> {
    if ofs < 0 || len < 0 {
        return Err(ArrayIndexOutOfBoundsException {
            index: ofs.min(len),
            length: 0,
        }
        .into());
    }
    let len_usize = usize::try_from(len).unwrap_or(0);
    if len_usize == 0 {
        return Ok(Vec::new());
    }
    if direct != 0 {
        let vm = thread.vm()?;
        let bytes = vm
            .native_memory()
            .read_bytes(direct.wrapping_add(i64::from(ofs)), len_usize);
        return Ok(bytes);
    }
    if arr.is_null() {
        return Err(NullPointerException(Some("input byte array is null".to_string())).into());
    }
    let slice = arr.as_byte_vec_ref()?;
    let ofs_usize = usize::try_from(ofs).unwrap_or(0);
    let end = ofs_usize
        .checked_add(len_usize)
        .filter(|&e| e <= slice.len())
        .ok_or_else(|| ArrayIndexOutOfBoundsException {
            index: ofs.saturating_add(len),
            length: slice.len(),
        })?;
    Ok(signed_to_bytes(slice.get(ofs_usize..end).unwrap_or(&[])))
}

/// Validate output buffer bounds before calling Cryptoki.
pub(crate) fn validate_output_bounds(
    direct: i64,
    arr: &Value,
    ofs: i32,
    len: i32,
) -> Result<usize> {
    if ofs < 0 || len < 0 {
        return Err(ArrayIndexOutOfBoundsException {
            index: ofs.min(len),
            length: 0,
        }
        .into());
    }
    let len_usize = usize::try_from(len).unwrap_or(0);
    if direct == 0 && len_usize > 0 {
        if arr.is_null() {
            return Err(NullPointerException(Some("output byte array is null".to_string())).into());
        }
        let arr_len = arr.as_byte_vec_ref()?.len();
        let ofs_usize = usize::try_from(ofs).unwrap_or(0);
        if ofs_usize.checked_add(len_usize).is_none_or(|e| e > arr_len) {
            return Err(ArrayIndexOutOfBoundsException {
                index: ofs.saturating_add(len),
                length: arr_len,
            }
            .into());
        }
    }
    Ok(len_usize)
}

/// Write output bytes either to `vm.native_memory()` (when `direct != 0`) or into a Java `byte[]`.
pub(crate) fn write_output_bytes<T: Thread + 'static>(
    thread: &T,
    direct: i64,
    arr: &Value,
    ofs: i32,
    data: &[u8],
) -> Result<()> {
    if data.is_empty() {
        return Ok(());
    }
    if direct != 0 {
        let vm = thread.vm()?;
        vm.native_memory()
            .write_bytes(direct.wrapping_add(i64::from(ofs)), data);
        return Ok(());
    }
    if arr.is_null() {
        return Err(NullPointerException(Some("output byte array is null".to_string())).into());
    }
    let ofs_usize = usize::try_from(ofs).map_err(|_| ArrayIndexOutOfBoundsException {
        index: ofs,
        length: 0,
    })?;
    let mut target = arr.as_byte_vec_mut()?;
    let end = ofs_usize
        .checked_add(data.len())
        .filter(|&e| e <= target.len())
        .ok_or(ArrayIndexOutOfBoundsException {
            index: ofs,
            length: target.len(),
        })?;
    if let Some(dst_slice) = target.get_mut(ofs_usize..end) {
        for (dst, &src) in dst_slice.iter_mut().zip(data.iter()) {
            *dst = src.cast_signed();
        }
    }
    Ok(())
}

// Java CK_* info constructors
pub(crate) async fn new_ck_version<T: Thread + 'static>(
    thread: &Arc<T>,
    version: CkVersion,
) -> Result<Value> {
    thread
        .object(
            "sun/security/pkcs11/wrapper/CK_VERSION",
            "II",
            &[
                Value::Int(i32::from(version.major)),
                Value::Int(i32::from(version.minor)),
            ],
        )
        .await
}

pub(crate) async fn new_ck_info<T: Thread + 'static>(
    thread: &Arc<T>,
    info: CkInfo,
) -> Result<Value> {
    let ck_ver = new_ck_version(thread, info.cryptoki_version).await?;
    let mfg = new_char_array(thread, &info.manufacturer_id).await?;
    let desc = new_char_array(thread, &info.library_description).await?;
    let lib_ver = new_ck_version(thread, info.library_version).await?;
    thread
        .object(
            "sun/security/pkcs11/wrapper/CK_INFO",
            "Lsun/security/pkcs11/wrapper/CK_VERSION;[CJ[CLsun/security/pkcs11/wrapper/CK_VERSION;",
            &[
                ck_ver,
                mfg,
                Value::Long(ck_ulong_to_jlong(info.flags)),
                desc,
                lib_ver,
            ],
        )
        .await
}

pub(crate) async fn new_ck_slot_info<T: Thread + 'static>(
    thread: &Arc<T>,
    info: CkSlotInfo,
) -> Result<Value> {
    let desc = new_char_array(thread, &info.slot_description).await?;
    let mfg = new_char_array(thread, &info.manufacturer_id).await?;
    let hw = new_ck_version(thread, info.hardware_version).await?;
    let fw = new_ck_version(thread, info.firmware_version).await?;
    thread
        .object(
            "sun/security/pkcs11/wrapper/CK_SLOT_INFO",
            "[C[CJLsun/security/pkcs11/wrapper/CK_VERSION;Lsun/security/pkcs11/wrapper/CK_VERSION;",
            &[
                desc,
                mfg,
                Value::Long(ck_ulong_to_jlong(info.flags)),
                hw,
                fw,
            ],
        )
        .await
}

pub(crate) async fn new_ck_token_info<T: Thread + 'static>(
    thread: &Arc<T>,
    info: CkTokenInfo,
) -> Result<Value> {
    let label = new_char_array(thread, &info.label).await?;
    let mfg = new_char_array(thread, &info.manufacturer_id).await?;
    let model = new_char_array(thread, &info.model).await?;
    let serial = new_char_array(thread, &info.serial_number).await?;
    let hw = new_ck_version(thread, info.hardware_version).await?;
    let fw = new_ck_version(thread, info.firmware_version).await?;
    let utc = new_char_array(thread, &info.utc_time).await?;
    thread
        .object(
            "sun/security/pkcs11/wrapper/CK_TOKEN_INFO",
            "[C[C[C[CJJJJJJJJJJJLsun/security/pkcs11/wrapper/CK_VERSION;Lsun/security/pkcs11/wrapper/CK_VERSION;[C",
            &[
                label,
                mfg,
                model,
                serial,
                Value::Long(ck_ulong_to_jlong(info.flags)),
                Value::Long(ck_ulong_special_to_jlong(info.ul_max_session_count)),
                Value::Long(ck_ulong_special_to_jlong(info.ul_session_count)),
                Value::Long(ck_ulong_special_to_jlong(info.ul_max_rw_session_count)),
                Value::Long(ck_ulong_special_to_jlong(info.ul_rw_session_count)),
                Value::Long(ck_ulong_to_jlong(info.ul_max_pin_len)),
                Value::Long(ck_ulong_to_jlong(info.ul_min_pin_len)),
                Value::Long(ck_ulong_special_to_jlong(info.ul_total_public_memory)),
                Value::Long(ck_ulong_special_to_jlong(info.ul_free_public_memory)),
                Value::Long(ck_ulong_special_to_jlong(info.ul_total_private_memory)),
                Value::Long(ck_ulong_special_to_jlong(info.ul_free_private_memory)),
                hw,
                fw,
                utc,
            ],
        )
        .await
}

pub(crate) async fn new_ck_mechanism_info<T: Thread + 'static>(
    thread: &Arc<T>,
    info: CkMechanismInfo,
) -> Result<Value> {
    thread
        .object(
            "sun/security/pkcs11/wrapper/CK_MECHANISM_INFO",
            "JJJ",
            &[
                Value::Long(ck_ulong_to_jlong(info.ul_min_key_size)),
                Value::Long(ck_ulong_to_jlong(info.ul_max_key_size)),
                Value::Long(ck_ulong_to_jlong(info.flags)),
            ],
        )
        .await
}

pub(crate) async fn new_ck_session_info<T: Thread + 'static>(
    thread: &Arc<T>,
    info: CkSessionInfo,
) -> Result<Value> {
    thread
        .object(
            "sun/security/pkcs11/wrapper/CK_SESSION_INFO",
            "JJJJ",
            &[
                Value::Long(ck_ulong_to_jlong(info.slot_id)),
                Value::Long(ck_ulong_to_jlong(info.state)),
                Value::Long(ck_ulong_to_jlong(info.flags)),
                Value::Long(ck_ulong_to_jlong(info.ul_device_error)),
            ],
        )
        .await
}

/// Owned native Cryptoki attribute array with pinned backing buffers (zeroized on drop).
pub(crate) struct NativeTemplate {
    pub(crate) attrs: Vec<CkAttribute>,
    buffers: Vec<Box<[u8]>>,
    nested: Vec<Self>,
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

enum EncodedAttr {
    Bytes(Vec<u8>),
    NestedIndex(usize),
}

fn encode_java_attr_value(val: &Value, nested: &mut Vec<NativeTemplate>) -> Result<EncodedAttr> {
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

// Mechanism marshaling (all 28 OpenJDK parameter classes + write-backs)
enum MechWriteback {
    None,
    PbeIv {
        iv_buf_idx: usize,
    },
    Version {
        ver_buf_idx: usize,
    },
    KeyMat {
        out_buf_idx: usize,
        iv_client_idx: Option<usize>,
        iv_server_idx: Option<usize>,
    },
    TlsPrf {
        out_buf_idx: usize,
        out_len_idx: usize,
    },
}

pub(crate) struct NativeMechanism {
    pub(crate) mech: CkMechanism,
    buffers: Vec<Box<[u8]>>,
    writeback: MechWriteback,
}

// SAFETY: All internal pointers inside `mech` point exclusively into owned `Box<[u8]>` buffers inside `self`.
unsafe impl Send for NativeMechanism {}

impl Drop for NativeMechanism {
    fn drop(&mut self) {
        for buf in &mut self.buffers {
            buf.fill(0);
        }
    }
}

fn push_bytes(buffers: &mut Vec<Box<[u8]>>, data: Vec<u8>) -> (*mut u8, CkUlong, usize) {
    let len = usize_to_ck_ulong(data.len());
    let mut boxed = data.into_boxed_slice();
    let ptr = if boxed.is_empty() {
        ptr::null_mut()
    } else {
        boxed.as_mut_ptr()
    };
    let idx = buffers.len();
    buffers.push(boxed);
    (ptr, len, idx)
}

fn push_struct<T: Copy>(buffers: &mut Vec<Box<[u8]>>, value: T) -> (*mut T, CkUlong, usize) {
    let len = size_of::<T>();
    let mut raw = vec![0u8; len].into_boxed_slice();
    // SAFETY: `raw` is a fresh byte buffer of exact size `size_of::<T>()`.
    unsafe {
        ptr::copy_nonoverlapping((&raw const value).cast::<u8>(), raw.as_mut_ptr(), len);
    }
    let ptr = raw.as_mut_ptr().cast::<T>();
    let idx = buffers.len();
    buffers.push(raw);
    (ptr, usize_to_ck_ulong(len), idx)
}

fn read_opt_byte_array(val: &Value) -> Result<Option<Vec<u8>>> {
    if val.is_null() {
        return Ok(None);
    }
    Ok(Some(signed_to_bytes(&val.as_byte_vec_ref()?)))
}

fn read_opt_byte_or_char_array(val: &Value) -> Result<Option<Vec<u8>>> {
    if val.is_null() {
        return Ok(None);
    }
    let reference = val.as_reference()?;
    match &*reference {
        FlatReference::ByteArray(arr) => Ok(Some(signed_to_bytes(arr))),
        FlatReference::CharArray(arr) => Ok(Some(arr.iter().map(|&c| (c & 0xFF) as u8).collect())),
        _ => Ok(None),
    }
}

fn push_opt_bytes(buffers: &mut Vec<Box<[u8]>>, opt: Option<Vec<u8>>) -> (*mut u8, CkUlong) {
    match opt {
        Some(v) if !v.is_empty() => {
            let (ptr, len, _) = push_bytes(buffers, v);
            (ptr, len)
        }
        _ => (ptr::null_mut(), 0),
    }
}

fn read_ssl3_random(val: &Value, buffers: &mut Vec<Box<[u8]>>) -> Result<CkSsl3RandomData> {
    if val.is_null() {
        return Ok(CkSsl3RandomData {
            p_client_random: ptr::null_mut(),
            ul_client_random_len: 0,
            p_server_random: ptr::null_mut(),
            ul_server_random_len: 0,
        });
    }
    let obj = val.as_object_ref()?;
    let client = read_opt_byte_array(&obj.value("pClientRandom")?)?;
    let server = read_opt_byte_array(&obj.value("pServerRandom")?)?;
    let (p_client, ul_client) = push_opt_bytes(buffers, client);
    let (p_server, ul_server) = push_opt_bytes(buffers, server);
    Ok(CkSsl3RandomData {
        p_client_random: p_client,
        ul_client_random_len: ul_client,
        p_server_random: p_server,
        ul_server_random_len: ul_server,
    })
}

fn read_opt_ck_version(
    val: &Value,
    buffers: &mut Vec<Box<[u8]>>,
) -> Result<(*mut CkVersion, Option<usize>)> {
    if val.is_null() {
        return Ok((ptr::null_mut(), None));
    }
    let obj = val.as_object_ref()?;
    let major = u8::try_from(obj.value("major")?.as_i32()? & 0xFF).unwrap_or(0);
    let minor = u8::try_from(obj.value("minor")?.as_i32()? & 0xFF).unwrap_or(0);
    let (ptr, _, idx) = push_struct(buffers, CkVersion { major, minor });
    Ok((ptr, Some(idx)))
}

impl NativeMechanism {
    #[expect(clippy::too_many_lines)]
    pub(crate) fn from_java(j_mech: &Value, gcm_no_iv_bits: bool) -> Result<Self> {
        if j_mech.is_null() {
            return Err(NullPointerException(Some("CK_MECHANISM is null".to_string())).into());
        }
        let (mech_id, param_val) = {
            let obj = j_mech.as_object_ref()?;
            (obj.value("mechanism")?.as_i64()?, obj.value("pParameter")?)
        };
        let ck_mech_id: CkMechanismType = jlong_to_ck_ulong(mech_id);
        let mut buffers: Vec<Box<[u8]>> = Vec::new();
        let mut writeback = MechWriteback::None;

        if param_val.is_null() {
            return Ok(Self {
                mech: CkMechanism {
                    mechanism: ck_mech_id,
                    p_parameter: ptr::null_mut(),
                    ul_parameter_len: 0,
                },
                buffers,
                writeback,
            });
        }

        let (p_param, ul_len): (*mut c_void, CkUlong) = {
            let reference = param_val.as_reference()?;
            match &*reference {
                FlatReference::ByteArray(arr) => {
                    let bytes = signed_to_bytes(arr);
                    let (p, l, _) = push_bytes(&mut buffers, bytes);
                    (p.cast(), l)
                }
                FlatReference::Object(obj) => {
                    let class_name = obj.class().name();
                    match class_name {
                        "java/lang/Long" => {
                            let val = jlong_to_ck_ulong(obj.value("value")?.as_i64()?);
                            let (p, l, _) = push_struct(&mut buffers, val);
                            (p.cast(), l)
                        }
                        "sun/security/pkcs11/wrapper/CK_VERSION" => {
                            let major =
                                u8::try_from(obj.value("major")?.as_i32()? & 0xFF).unwrap_or(0);
                            let minor =
                                u8::try_from(obj.value("minor")?.as_i32()? & 0xFF).unwrap_or(0);
                            let (p, l, _) = push_struct(&mut buffers, CkVersion { major, minor });
                            (p.cast(), l)
                        }
                        "sun/security/pkcs11/wrapper/CK_AES_CTR_PARAMS" => {
                            let bits = jlong_to_ck_ulong(obj.value("ulCounterBits")?.as_i64()?);
                            let mut cb = [0u8; 16];
                            if let Some(src) = read_opt_byte_array(&obj.value("cb")?)? {
                                for (dst, &byte) in cb.iter_mut().zip(src.iter()) {
                                    *dst = byte;
                                }
                            }
                            let (p, l, _) = push_struct(
                                &mut buffers,
                                CkAesCtrParams {
                                    ul_counter_bits: bits,
                                    cb,
                                },
                            );
                            (p.cast(), l)
                        }
                        "sun/security/pkcs11/wrapper/CK_GCM_PARAMS" => {
                            let iv = read_opt_byte_array(&obj.value("iv")?)?;
                            let aad = read_opt_byte_array(&obj.value("aad")?)?;
                            let tag_bits = jlong_to_ck_ulong(obj.value("tagBits")?.as_i64()?);
                            let (p_iv, ul_iv_len) = push_opt_bytes(&mut buffers, iv);
                            let (p_aad, ul_aad_len) = push_opt_bytes(&mut buffers, aad);
                            if gcm_no_iv_bits {
                                let (p, l, _) = push_struct(
                                    &mut buffers,
                                    CkGcmParamsNoIvBits {
                                        p_iv,
                                        ul_iv_len,
                                        p_aad,
                                        ul_aad_len,
                                        ul_tag_bits: tag_bits,
                                    },
                                );
                                (p.cast(), l)
                            } else {
                                let (p, l, _) = push_struct(
                                    &mut buffers,
                                    CkGcmParams {
                                        p_iv,
                                        ul_iv_len,
                                        ul_iv_bits: ul_iv_len << 3,
                                        p_aad,
                                        ul_aad_len,
                                        ul_tag_bits: tag_bits,
                                    },
                                );
                                (p.cast(), l)
                            }
                        }
                        "sun/security/pkcs11/wrapper/CK_CCM_PARAMS" => {
                            let data_len = jlong_to_ck_ulong(obj.value("dataLen")?.as_i64()?);
                            let nonce = read_opt_byte_array(&obj.value("nonce")?)?;
                            let aad = read_opt_byte_array(&obj.value("aad")?)?;
                            let mac_len = jlong_to_ck_ulong(obj.value("macLen")?.as_i64()?);
                            let (p_nonce, ul_nonce_len) = push_opt_bytes(&mut buffers, nonce);
                            let (p_aad, ul_aad_len) = push_opt_bytes(&mut buffers, aad);
                            let (p, l, _) = push_struct(
                                &mut buffers,
                                CkCcmParams {
                                    ul_data_len: data_len,
                                    p_nonce,
                                    ul_nonce_len,
                                    p_aad,
                                    ul_aad_len,
                                    ul_mac_len: mac_len,
                                },
                            );
                            (p.cast(), l)
                        }
                        "sun/security/pkcs11/wrapper/CK_SALSA20_CHACHA20_POLY1305_PARAMS" => {
                            let nonce = read_opt_byte_array(&obj.value("nonce")?)?;
                            let aad = read_opt_byte_array(&obj.value("aad")?)?;
                            let (p_nonce, ul_nonce_len) = push_opt_bytes(&mut buffers, nonce);
                            let (p_aad, ul_aad_len) = push_opt_bytes(&mut buffers, aad);
                            let (p, l, _) = push_struct(
                                &mut buffers,
                                CkSalsa20Chacha20Poly1305Params {
                                    p_nonce,
                                    ul_nonce_len,
                                    p_aad,
                                    ul_aad_len,
                                },
                            );
                            (p.cast(), l)
                        }
                        "sun/security/pkcs11/wrapper/CK_RSA_PKCS_OAEP_PARAMS" => {
                            let hash_alg = jlong_to_ck_ulong(obj.value("hashAlg")?.as_i64()?);
                            let mgf = jlong_to_ck_ulong(obj.value("mgf")?.as_i64()?);
                            let source = jlong_to_ck_ulong(obj.value("source")?.as_i64()?);
                            let src_data = read_opt_byte_array(&obj.value("pSourceData")?)?;
                            let (p_src, ul_src) = push_opt_bytes(&mut buffers, src_data);
                            let (p, l, _) = push_struct(
                                &mut buffers,
                                CkRsaPkcsOaepParams {
                                    hash_alg,
                                    mgf,
                                    source,
                                    p_source_data: p_src.cast(),
                                    ul_source_data_len: ul_src,
                                },
                            );
                            (p.cast(), l)
                        }
                        "sun/security/pkcs11/wrapper/CK_RSA_PKCS_PSS_PARAMS" => {
                            let hash_alg = jlong_to_ck_ulong(obj.value("hashAlg")?.as_i64()?);
                            let mgf = jlong_to_ck_ulong(obj.value("mgf")?.as_i64()?);
                            let s_len = jlong_to_ck_ulong(obj.value("sLen")?.as_i64()?);
                            let (p, l, _) = push_struct(
                                &mut buffers,
                                CkRsaPkcsPssParams {
                                    hash_alg,
                                    mgf,
                                    s_len,
                                },
                            );
                            (p.cast(), l)
                        }
                        "sun/security/pkcs11/wrapper/CK_ECDH1_DERIVE_PARAMS"
                        | "sun/security/pkcs11/wrapper/CK_X9_42_DH1_DERIVE_PARAMS" => {
                            let kdf = jlong_to_ck_ulong(obj.value("kdf")?.as_i64()?);
                            let shared = if class_name.contains("ECDH1") {
                                read_opt_byte_array(&obj.value("pSharedData")?)?
                            } else {
                                read_opt_byte_array(&obj.value("pOtherInfo")?)?
                            };
                            let pub_data = read_opt_byte_array(&obj.value("pPublicData")?)?;
                            let (p_shared, ul_shared) = push_opt_bytes(&mut buffers, shared);
                            let (p_pub, ul_pub) = push_opt_bytes(&mut buffers, pub_data);
                            let (p, l, _) = push_struct(
                                &mut buffers,
                                CkEcdh1DeriveParams {
                                    kdf,
                                    ul_shared_data_len: ul_shared,
                                    p_shared_data: p_shared,
                                    ul_public_data_len: ul_pub,
                                    p_public_data: p_pub,
                                },
                            );
                            (p.cast(), l)
                        }
                        "sun/security/pkcs11/wrapper/CK_ECDH2_DERIVE_PARAMS"
                        | "sun/security/pkcs11/wrapper/CK_X9_42_DH2_DERIVE_PARAMS" => {
                            let kdf = jlong_to_ck_ulong(obj.value("kdf")?.as_i64()?);
                            let shared = if class_name.contains("ECDH2") {
                                read_opt_byte_array(&obj.value("pSharedData")?)?
                            } else {
                                read_opt_byte_array(&obj.value("pOtherInfo")?)?
                            };
                            let pub_data = read_opt_byte_array(&obj.value("pPublicData")?)?;
                            let priv_len =
                                jlong_to_ck_ulong(obj.value("ulPrivateDataLen")?.as_i64()?);
                            let h_priv = jlong_to_ck_ulong(obj.value("hPrivateData")?.as_i64()?);
                            let pub_data2 = read_opt_byte_array(&obj.value("pPublicData2")?)?;
                            let (p_shared, ul_shared) = push_opt_bytes(&mut buffers, shared);
                            let (p_pub, ul_pub) = push_opt_bytes(&mut buffers, pub_data);
                            let (p_pub2, ul_pub2) = push_opt_bytes(&mut buffers, pub_data2);
                            let (p, l, _) = push_struct(
                                &mut buffers,
                                CkEcdh2DeriveParams {
                                    kdf,
                                    ul_shared_data_len: ul_shared,
                                    p_shared_data: p_shared,
                                    ul_public_data_len: ul_pub,
                                    p_public_data: p_pub,
                                    ul_private_data_len: priv_len,
                                    h_private_data: h_priv,
                                    ul_public_data_len2: ul_pub2,
                                    p_public_data2: p_pub2,
                                },
                            );
                            (p.cast(), l)
                        }
                        "sun/security/pkcs11/wrapper/CK_PBE_PARAMS" => {
                            let iv = read_opt_byte_or_char_array(&obj.value("pInitVector")?)?;
                            let pw = read_opt_byte_or_char_array(&obj.value("pPassword")?)?;
                            let salt = read_opt_byte_or_char_array(&obj.value("pSalt")?)?;
                            let iter = jlong_to_ck_ulong(obj.value("ulIteration")?.as_i64()?);
                            let p_iv = match iv {
                                Some(v) if !v.is_empty() => {
                                    let (p, _, idx) = push_bytes(&mut buffers, v);
                                    writeback = MechWriteback::PbeIv { iv_buf_idx: idx };
                                    p
                                }
                                _ => ptr::null_mut(),
                            };
                            let (p_pw, ul_pw) = push_opt_bytes(&mut buffers, pw);
                            let (p_salt, ul_salt) = push_opt_bytes(&mut buffers, salt);
                            let (p, l, _) = push_struct(
                                &mut buffers,
                                CkPbeParams {
                                    p_init_vector: p_iv,
                                    p_password: p_pw,
                                    ul_password_len: ul_pw,
                                    p_salt,
                                    ul_salt_len: ul_salt,
                                    ul_iteration: iter,
                                },
                            );
                            (p.cast(), l)
                        }
                        "sun/security/pkcs11/wrapper/CK_PKCS5_PBKD2_PARAMS" => {
                            let salt_source = jlong_to_ck_ulong(obj.value("saltSource")?.as_i64()?);
                            let salt_data = read_opt_byte_array(&obj.value("pSaltSourceData")?)?;
                            let iterations = jlong_to_ck_ulong(obj.value("iterations")?.as_i64()?);
                            let prf = jlong_to_ck_ulong(obj.value("prf")?.as_i64()?);
                            let prf_data = read_opt_byte_array(&obj.value("pPrfData")?)?;
                            let pw = obj
                                .value("pPassword")
                                .ok()
                                .map(|v| read_opt_byte_or_char_array(&v))
                                .transpose()?
                                .flatten();
                            let (p_salt, ul_salt) = push_opt_bytes(&mut buffers, salt_data);
                            let (p_prf, ul_prf) = push_opt_bytes(&mut buffers, prf_data);
                            let (p_pw, ul_pw_ptr) = match pw {
                                Some(v) => {
                                    let (p, l, _) = push_bytes(&mut buffers, v);
                                    let (l_ptr, _, _) = push_struct(&mut buffers, l);
                                    (p, l_ptr)
                                }
                                None => (ptr::null_mut(), ptr::null_mut()),
                            };
                            let (p, l, _) = push_struct(
                                &mut buffers,
                                CkPkcs5Pbkd2Params {
                                    salt_source,
                                    p_salt_source_data: p_salt.cast(),
                                    ul_salt_source_data_len: ul_salt,
                                    iterations,
                                    prf,
                                    p_prf_data: p_prf.cast(),
                                    ul_prf_data_len: ul_prf,
                                    p_password: p_pw,
                                    ul_password_len: ul_pw_ptr,
                                },
                            );
                            (p.cast(), l)
                        }
                        "sun/security/pkcs11/wrapper/CK_PKCS5_PBKD2_PARAMS2" => {
                            let salt_source = jlong_to_ck_ulong(obj.value("saltSource")?.as_i64()?);
                            let salt_data = read_opt_byte_array(&obj.value("pSaltSourceData")?)?;
                            let iterations = jlong_to_ck_ulong(obj.value("iterations")?.as_i64()?);
                            let prf = jlong_to_ck_ulong(obj.value("prf")?.as_i64()?);
                            let prf_data = read_opt_byte_array(&obj.value("pPrfData")?)?;
                            let pw = obj
                                .value("pPassword")
                                .ok()
                                .map(|v| read_opt_byte_or_char_array(&v))
                                .transpose()?
                                .flatten();
                            let (p_salt, ul_salt) = push_opt_bytes(&mut buffers, salt_data);
                            let (p_prf, ul_prf) = push_opt_bytes(&mut buffers, prf_data);
                            let (p_pw, ul_pw) = push_opt_bytes(&mut buffers, pw);
                            let (p, l, _) = push_struct(
                                &mut buffers,
                                CkPkcs5Pbkd2Params2 {
                                    salt_source,
                                    p_salt_source_data: p_salt.cast(),
                                    ul_salt_source_data_len: ul_salt,
                                    iterations,
                                    prf,
                                    p_prf_data: p_prf.cast(),
                                    ul_prf_data_len: ul_prf,
                                    p_password: p_pw,
                                    ul_password_len: ul_pw,
                                },
                            );
                            (p.cast(), l)
                        }
                        "sun/security/pkcs11/wrapper/CK_SSL3_MASTER_KEY_DERIVE_PARAMS" => {
                            let random_info =
                                read_ssl3_random(&obj.value("RandomInfo")?, &mut buffers)?;
                            let (p_version, ver_idx) =
                                read_opt_ck_version(&obj.value("pVersion")?, &mut buffers)?;
                            if let Some(idx) = ver_idx {
                                writeback = MechWriteback::Version { ver_buf_idx: idx };
                            }
                            let (p, l, _) = push_struct(
                                &mut buffers,
                                CkSsl3MasterKeyDeriveParams {
                                    random_info,
                                    p_version,
                                },
                            );
                            (p.cast(), l)
                        }
                        "sun/security/pkcs11/wrapper/CK_TLS12_MASTER_KEY_DERIVE_PARAMS" => {
                            let random_info =
                                read_ssl3_random(&obj.value("RandomInfo")?, &mut buffers)?;
                            let (p_version, ver_idx) =
                                read_opt_ck_version(&obj.value("pVersion")?, &mut buffers)?;
                            let prf_hash =
                                jlong_to_ck_ulong(obj.value("prfHashMechanism")?.as_i64()?);
                            if let Some(idx) = ver_idx {
                                writeback = MechWriteback::Version { ver_buf_idx: idx };
                            }
                            let (p, l, _) = push_struct(
                                &mut buffers,
                                CkTls12MasterKeyDeriveParams {
                                    random_info,
                                    p_version,
                                    prf_hash_mechanism: prf_hash,
                                },
                            );
                            (p.cast(), l)
                        }
                        "sun/security/pkcs11/wrapper/CK_TLS12_EXTENDED_MASTER_KEY_DERIVE_PARAMS" => {
                            let prf_hash =
                                jlong_to_ck_ulong(obj.value("prfHashMechanism")?.as_i64()?);
                            let hash = read_opt_byte_array(&obj.value("pSessionHash")?)?;
                            let (p_hash, ul_hash) = push_opt_bytes(&mut buffers, hash);
                            let (p_version, ver_idx) =
                                read_opt_ck_version(&obj.value("pVersion")?, &mut buffers)?;
                            if let Some(idx) = ver_idx {
                                writeback = MechWriteback::Version { ver_buf_idx: idx };
                            }
                            let (p, l, _) = push_struct(
                                &mut buffers,
                                CkTls12ExtendedMasterKeyDeriveParams {
                                    prf_hash_mechanism: prf_hash,
                                    p_session_hash: p_hash,
                                    ul_session_hash_len: ul_hash,
                                    p_version,
                                },
                            );
                            (p.cast(), l)
                        }
                        "sun/security/pkcs11/wrapper/CK_SSL3_KEY_MAT_PARAMS"
                        | "sun/security/pkcs11/wrapper/CK_TLS12_KEY_MAT_PARAMS" => {
                            let mac_bits =
                                jlong_to_ck_ulong(obj.value("ulMacSizeInBits")?.as_i64()?);
                            let key_bits =
                                jlong_to_ck_ulong(obj.value("ulKeySizeInBits")?.as_i64()?);
                            let iv_bits = jlong_to_ck_ulong(obj.value("ulIVSizeInBits")?.as_i64()?);
                            let is_export = CkBbool::from(obj.value("bIsExport")?.as_bool()?);
                            let random_info =
                                read_ssl3_random(&obj.value("RandomInfo")?, &mut buffers)?;
                            let iv_bytes = ck_ulong_to_usize(iv_bits) / 8;
                            let (client_iv_ptr, client_iv_idx) = if iv_bytes > 0 {
                                let (p, _, idx) = push_bytes(&mut buffers, vec![0u8; iv_bytes]);
                                (p, Some(idx))
                            } else {
                                (ptr::null_mut(), None)
                            };
                            let (server_iv_ptr, server_iv_idx) = if iv_bytes > 0 {
                                let (p, _, idx) = push_bytes(&mut buffers, vec![0u8; iv_bytes]);
                                (p, Some(idx))
                            } else {
                                (ptr::null_mut(), None)
                            };
                            let (p_out, _, out_idx) = push_struct(
                                &mut buffers,
                                CkSsl3KeyMatOut {
                                    h_client_mac_secret: 0,
                                    h_server_mac_secret: 0,
                                    h_client_key: 0,
                                    h_server_key: 0,
                                    p_iv_client: client_iv_ptr,
                                    p_iv_server: server_iv_ptr,
                                },
                            );
                            writeback = MechWriteback::KeyMat {
                                out_buf_idx: out_idx,
                                iv_client_idx: client_iv_idx,
                                iv_server_idx: server_iv_idx,
                            };
                            if class_name.contains("TLS12") {
                                let prf_hash =
                                    jlong_to_ck_ulong(obj.value("prfHashMechanism")?.as_i64()?);
                                let (p, l, _) = push_struct(
                                    &mut buffers,
                                    CkTls12KeyMatParams {
                                        ul_mac_size_in_bits: mac_bits,
                                        ul_key_size_in_bits: key_bits,
                                        ul_iv_size_in_bits: iv_bits,
                                        b_is_export: is_export,
                                        random_info,
                                        p_returned_key_material: p_out,
                                        prf_hash_mechanism: prf_hash,
                                    },
                                );
                                (p.cast(), l)
                            } else {
                                let (p, l, _) = push_struct(
                                    &mut buffers,
                                    CkSsl3KeyMatParams {
                                        ul_mac_size_in_bits: mac_bits,
                                        ul_key_size_in_bits: key_bits,
                                        ul_iv_size_in_bits: iv_bits,
                                        b_is_export: is_export,
                                        random_info,
                                        p_returned_key_material: p_out,
                                    },
                                );
                                (p.cast(), l)
                            }
                        }
                        "sun/security/pkcs11/wrapper/CK_TLS_MAC_PARAMS" => {
                            let prf_mech = jlong_to_ck_ulong(obj.value("prfMechanism")?.as_i64()?);
                            let mac_len = jlong_to_ck_ulong(obj.value("ulMacLength")?.as_i64()?);
                            let server_or_client =
                                jlong_to_ck_ulong(obj.value("ulServerOrClient")?.as_i64()?);
                            let (p, l, _) = push_struct(
                                &mut buffers,
                                CkTlsMacParams {
                                    prf_hash_mechanism: prf_mech,
                                    ul_mac_length: mac_len,
                                    ul_server_or_client: server_or_client,
                                },
                            );
                            (p.cast(), l)
                        }
                        "sun/security/pkcs11/wrapper/CK_TLS_PRF_PARAMS" => {
                            let seed = read_opt_byte_array(&obj.value("pSeed")?)?;
                            let label = read_opt_byte_array(&obj.value("pLabel")?)?;
                            let out = read_opt_byte_array(&obj.value("pOutput")?)?;
                            let (p_seed, ul_seed) = push_opt_bytes(&mut buffers, seed);
                            let (p_label, ul_label) = push_opt_bytes(&mut buffers, label);
                            let out_vec = out.unwrap_or_default();
                            let (p_out, ul_out, out_idx) = push_bytes(&mut buffers, out_vec);
                            let (p_out_len, _, out_len_idx) = push_struct(&mut buffers, ul_out);
                            writeback = MechWriteback::TlsPrf {
                                out_buf_idx: out_idx,
                                out_len_idx,
                            };
                            let (p, l, _) = push_struct(
                                &mut buffers,
                                CkTlsPrfParams {
                                    p_seed,
                                    ul_seed_len: ul_seed,
                                    p_label,
                                    ul_label_len: ul_label,
                                    p_output: p_out,
                                    pul_output_len: p_out_len,
                                },
                            );
                            (p.cast(), l)
                        }
                        "sun/security/pkcs11/wrapper/CK_HKDF_PARAMS" => {
                            let b_extract = CkBbool::from(obj.value("bExtract")?.as_bool()?);
                            let b_expand = CkBbool::from(obj.value("bExpand")?.as_bool()?);
                            let prf_hash =
                                jlong_to_ck_ulong(obj.value("prfHashMechanism")?.as_i64()?);
                            let salt_type = jlong_to_ck_ulong(obj.value("ulSaltType")?.as_i64()?);
                            let salt = read_opt_byte_array(&obj.value("pSalt")?)?;
                            let h_salt_key = jlong_to_ck_ulong(obj.value("hSaltKey")?.as_i64()?);
                            let info = read_opt_byte_array(&obj.value("pInfo")?)?;
                            let (p_salt, ul_salt) = push_opt_bytes(&mut buffers, salt);
                            let (p_info, ul_info) = push_opt_bytes(&mut buffers, info);
                            let (p, l, _) = push_struct(
                                &mut buffers,
                                CkHkdfParams {
                                    b_extract,
                                    b_expand,
                                    prf_hash_mechanism: prf_hash,
                                    ul_salt_type: salt_type,
                                    p_salt,
                                    ul_salt_len: ul_salt,
                                    h_salt_key,
                                    p_info,
                                    ul_info_len: ul_info,
                                },
                            );
                            (p.cast(), l)
                        }
                        "sun/security/pkcs11/wrapper/CK_KEY_DERIVATION_STRING_DATA" => {
                            let data = read_opt_byte_array(&obj.value("pData")?)?;
                            let (p_data, ul_len) = push_opt_bytes(&mut buffers, data);
                            let (p, l, _) = push_struct(
                                &mut buffers,
                                CkKeyDerivationStringData { p_data, ul_len },
                            );
                            (p.cast(), l)
                        }
                        _ => (ptr::null_mut(), 0),
                    }
                }
                _ => (ptr::null_mut(), 0),
            }
        };

        Ok(Self {
            mech: CkMechanism {
                mechanism: ck_mech_id,
                p_parameter: p_param,
                ul_parameter_len: ul_len,
            },
            buffers,
            writeback,
        })
    }

    /// Perform output write-backs after `C_GenerateKey` or `C_DeriveKey` succeeds.
    #[expect(clippy::too_many_lines)]
    pub(crate) async fn write_back<T: Thread + 'static>(
        self,
        thread: &Arc<T>,
        j_mech: &Value,
    ) -> Result<()> {
        if j_mech.is_null() {
            return Ok(());
        }
        let param_val = j_mech.as_object_ref()?.value("pParameter")?;
        if param_val.is_null() {
            return Ok(());
        }

        match self.writeback {
            MechWriteback::None => {}
            MechWriteback::PbeIv { iv_buf_idx } => {
                if let Some(iv_bytes) = self.buffers.get(iv_buf_idx) {
                    let iv_field = param_val.as_object_ref()?.value("pInitVector")?;
                    if !iv_field.is_null() {
                        let is_char_arr =
                            matches!(&*iv_field.as_reference()?, FlatReference::CharArray(_));
                        if is_char_arr {
                            let mut target = iv_field.as_char_vec_mut()?;
                            for (dst, &src) in target.iter_mut().zip(iv_bytes.iter()) {
                                *dst = u16::from(src);
                            }
                        } else {
                            let mut target = iv_field.as_byte_vec_mut()?;
                            for (dst, &src) in target.iter_mut().zip(iv_bytes.iter()) {
                                *dst = src.cast_signed();
                            }
                        }
                    }
                }
            }
            MechWriteback::Version { ver_buf_idx } => {
                if let Some(raw) = self.buffers.get(ver_buf_idx)
                    && raw.len() >= size_of::<CkVersion>()
                {
                    // SAFETY: Buffer holds a `CkVersion`.
                    let ver = unsafe { ptr::read_unaligned(raw.as_ptr().cast::<CkVersion>()) };
                    let ver_field = param_val.as_object_ref()?.value("pVersion")?;
                    if !ver_field.is_null() {
                        let mut ver_obj = ver_field.as_object_mut()?;
                        ver_obj.set_value("major", Value::Int(i32::from(ver.major)))?;
                        ver_obj.set_value("minor", Value::Int(i32::from(ver.minor)))?;
                    }
                }
            }
            MechWriteback::KeyMat {
                out_buf_idx,
                iv_client_idx,
                iv_server_idx,
            } => {
                let extracted = self.buffers.get(out_buf_idx).and_then(|raw| {
                    if raw.len() < size_of::<CkSsl3KeyMatOut>() {
                        return None;
                    }
                    // SAFETY: Buffer holds a `CkSsl3KeyMatOut`.
                    let out =
                        unsafe { ptr::read_unaligned(raw.as_ptr().cast::<CkSsl3KeyMatOut>()) };
                    Some((
                        ck_ulong_to_jlong(out.h_client_mac_secret),
                        ck_ulong_to_jlong(out.h_server_mac_secret),
                        ck_ulong_to_jlong(out.h_client_key),
                        ck_ulong_to_jlong(out.h_server_key),
                        iv_client_idx.and_then(|i| self.buffers.get(i).map(|b| b.to_vec())),
                        iv_server_idx.and_then(|i| self.buffers.get(i).map(|b| b.to_vec())),
                    ))
                });
                if let Some((
                    h_client_mac,
                    h_server_mac,
                    h_client_key,
                    h_server_key,
                    iv_client,
                    iv_server,
                )) = extracted
                {
                    let client_iv_val = match iv_client {
                        Some(b) => new_byte_array(thread, &b).await?,
                        None => Value::Object(None),
                    };
                    let server_iv_val = match iv_server {
                        Some(b) => new_byte_array(thread, &b).await?,
                        None => Value::Object(None),
                    };
                    let mut mat_out = param_val.as_object_ref()?.value("pReturnedKeyMaterial")?;
                    if mat_out.is_null() {
                        mat_out = thread
                            .object("sun/security/pkcs11/wrapper/CK_SSL3_KEY_MAT_OUT", "", &[])
                            .await?;
                        param_val
                            .as_object_mut()?
                            .set_value("pReturnedKeyMaterial", mat_out.clone())?;
                    }
                    let mut out_obj = mat_out.as_object_mut()?;
                    out_obj.set_value("hClientMacSecret", Value::Long(h_client_mac))?;
                    out_obj.set_value("hServerMacSecret", Value::Long(h_server_mac))?;
                    out_obj.set_value("hClientKey", Value::Long(h_client_key))?;
                    out_obj.set_value("hServerKey", Value::Long(h_server_key))?;
                    out_obj.set_value("pIVClient", client_iv_val)?;
                    out_obj.set_value("pIVServer", server_iv_val)?;
                }
            }
            MechWriteback::TlsPrf {
                out_buf_idx,
                out_len_idx,
            } => {
                if let (Some(out_buf), Some(len_buf)) =
                    (self.buffers.get(out_buf_idx), self.buffers.get(out_len_idx))
                    && len_buf.len() >= size_of::<CkUlong>()
                {
                    // SAFETY: `len_buf` holds a `CkUlong`.
                    let actual_len =
                        unsafe { ptr::read_unaligned(len_buf.as_ptr().cast::<CkUlong>()) };
                    let count = ck_ulong_to_usize(actual_len).min(out_buf.len());
                    let out_field = param_val.as_object_ref()?.value("pOutput")?;
                    if !out_field.is_null() {
                        let mut target = out_field.as_byte_vec_mut()?;
                        for (dst, &src) in target.iter_mut().zip(out_buf.iter().take(count)) {
                            *dst = src.cast_signed();
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

// Endian-safe binary serialization for getNativeKeyInfo / createNativeKey ("RPK1")
const NATIVE_KEY_MAGIC: &[u8; 4] = b"RPK1";

pub(crate) fn serialize_native_key_info(
    attrs: &[(u64, Vec<u8>)],
    wrapped: Option<&[u8]>,
) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(NATIVE_KEY_MAGIC);
    let count = u32::try_from(attrs.len()).unwrap_or(0);
    out.extend_from_slice(&count.to_le_bytes());
    for (attr_type, val) in attrs {
        out.extend_from_slice(&attr_type.to_le_bytes());
        let len = u32::try_from(val.len()).unwrap_or(0);
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(val);
    }
    match wrapped {
        Some(w) => {
            out.push(1);
            let len = u32::try_from(w.len()).unwrap_or(0);
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(w);
        }
        None => {
            out.push(0);
        }
    }
    out
}

pub(crate) type NativeKeyInfo = (Vec<(u64, Vec<u8>)>, Option<Vec<u8>>);

pub(crate) fn deserialize_native_key_info(bytes: &[u8]) -> Option<NativeKeyInfo> {
    if bytes.get(0..4) != Some(NATIVE_KEY_MAGIC.as_slice()) {
        return None;
    }
    let mut pos = 4usize;
    let count = u32::from_le_bytes(bytes.get(pos..pos + 4)?.try_into().ok()?);
    pos += 4;
    let mut attrs = Vec::with_capacity(usize::try_from(count).ok()?);
    for _ in 0..count {
        let attr_type = u64::from_le_bytes(bytes.get(pos..pos + 8)?.try_into().ok()?);
        pos += 8;
        let len = usize::try_from(u32::from_le_bytes(
            bytes.get(pos..pos + 4)?.try_into().ok()?,
        ))
        .ok()?;
        pos += 4;
        let data = bytes.get(pos..pos + len)?.to_vec();
        pos += len;
        attrs.push((attr_type, data));
    }
    let has_wrapped = *bytes.get(pos)?;
    pos += 1;
    let wrapped = if has_wrapped != 0 {
        let len = usize::try_from(u32::from_le_bytes(
            bytes.get(pos..pos + 4)?.try_into().ok()?,
        ))
        .ok()?;
        pos += 4;
        Some(bytes.get(pos..pos + len)?.to_vec())
    } else {
        None
    };
    Some((attrs, wrapped))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_native_key_info_roundtrip() {
        let attrs = vec![(0u64, vec![4, 0, 0, 0]), (0x100u64, vec![0x1F, 0, 0, 0])];
        let wrapped = vec![0xAAu8, 0xBB, 0xCC];
        let blob = serialize_native_key_info(&attrs, Some(&wrapped));
        let (decoded_attrs, decoded_wrapped) =
            deserialize_native_key_info(&blob).expect("deserialize");
        assert_eq!(decoded_attrs, attrs);
        assert_eq!(decoded_wrapped, Some(wrapped));

        let unwrapped_blob = serialize_native_key_info(&attrs, None);
        let (decoded_attrs2, decoded_wrapped2) =
            deserialize_native_key_info(&unwrapped_blob).expect("deserialize");
        assert_eq!(decoded_attrs2, attrs);
        assert_eq!(decoded_wrapped2, None);

        assert!(deserialize_native_key_info(b"BAD!").is_none());
    }

    #[tokio::test]
    async fn attribute_types_survive_a_native_round_trip() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let mechanisms = [CkUlong::from(1u8), CkUlong::from(0x1234u16)]
            .into_iter()
            .flat_map(CkUlong::to_ne_bytes)
            .collect::<Vec<_>>();
        for (kind, bytes) in [
            (CKA_TOKEN, vec![1]),
            (CKA_CLASS, CkUlong::from(42u8).to_ne_bytes().to_vec()),
            (CKA_LABEL, b"test token".to_vec()),
            (CKA_ALLOWED_MECHANISMS, mechanisms),
            (CKA_START_DATE, b"20261205".to_vec()),
            (0x8000_0123, vec![0, 0x80, 0xff]),
        ] {
            let value = ck_attr_bytes_to_java(&thread, kind, &bytes).await?;
            let EncodedAttr::Bytes(encoded) = encode_java_attr_value(&value, &mut Vec::new())?
            else {
                panic!("expected a scalar or primitive-array attribute");
            };
            assert_eq!(encoded, bytes, "attribute {kind:#x}");
        }
        for kind in [CKA_PRIVATE, CKA_KEY_TYPE, CKA_END_DATE] {
            assert!(ck_attr_bytes_to_java(&thread, kind, &[]).await?.is_null());
        }
        Ok(())
    }

    #[tokio::test]
    async fn nested_template_keeps_child_attributes_alive() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let array_class = thread
            .class("[Lsun/security/pkcs11/wrapper/CK_ATTRIBUTE;")
            .await?;
        let wrap_array = |values: Vec<Value>| -> Result<Value> {
            let reference = Reference::try_from((array_class.clone(), values))?;
            Ok(Value::try_new_object(vm.garbage_collector(), reference)?)
        };
        let label = new_char_array(&thread, b"nested").await?;
        let child = thread
            .object(
                "sun/security/pkcs11/wrapper/CK_ATTRIBUTE",
                "JLjava/lang/Object;",
                &[Value::Long(ck_ulong_to_jlong(CKA_LABEL)), label],
            )
            .await?;
        let children = wrap_array(vec![Value::Object(None), child])?;
        let parent = thread
            .object(
                "sun/security/pkcs11/wrapper/CK_ATTRIBUTE",
                "JLjava/lang/Object;",
                &[Value::Long(0x4000_0211), children],
            )
            .await?;
        let native = NativeTemplate::from_java(&wrap_array(vec![parent])?)?;
        assert_eq!(native.len(), 1);
        let attr = native.attrs.first().expect("outer attribute");
        let nested = native.nested.first().expect("owned child template");
        assert_eq!(
            { attr.ul_value_len },
            usize_to_ck_ulong(size_of::<CkAttribute>())
        );
        assert_eq!(attr.p_value.cast_const(), nested.attrs.as_ptr().cast());
        assert_eq!({ nested.attrs.first().expect("label").type_ }, CKA_LABEL);
        assert_eq!(
            nested.buffers.first().expect("owned label").as_ref(),
            b"nested"
        );
        Ok(())
    }

    #[tokio::test]
    async fn heap_and_direct_buffers_respect_offsets_and_empty_ranges() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let heap = new_byte_array(&thread, &[7, 8, 9, 10]).await?;
        let direct = vm.native_memory().allocate(4).expect("four native bytes");
        vm.native_memory().write_bytes(direct, &[7, 8, 9, 10]);
        for (address, array) in [(0, heap.clone()), (direct, Value::Object(None))] {
            assert_eq!(
                read_input_bytes(thread.as_ref(), address, &array, 1, 2)?,
                [8, 9]
            );
            assert_eq!(validate_output_bounds(address, &array, 1, 2)?, 2);
            write_output_bytes(thread.as_ref(), address, &array, 1, &[0xff, 0x80])?;
            assert_eq!(
                read_input_bytes(thread.as_ref(), address, &array, 0, 4)?,
                [7, 0xff, 0x80, 10]
            );
        }
        vm.native_memory().free(direct);
        let null = Value::Object(None);
        assert_eq!(validate_output_bounds(0, &null, 0, 0)?, 0);
        assert_eq!(read_input_bytes(thread.as_ref(), 0, &null, 0, 0)?, [0u8; 0]);
        write_output_bytes(thread.as_ref(), 0, &null, 0, &[])?;
        for (array, offset, length) in
            [(&heap, -1, 1), (&heap, 0, -1), (&heap, 3, 2), (&null, 0, 1)]
        {
            assert!(read_input_bytes(thread.as_ref(), 0, array, offset, length).is_err());
            assert!(validate_output_bounds(0, array, offset, length).is_err());
        }
        assert!(write_output_bytes(thread.as_ref(), 0, &heap, 3, &[1, 2]).is_err());
        assert_eq!(heap.as_byte_vec_ref()?.as_ref(), &[7, -1, -128, 10]);
        Ok(())
    }

    #[tokio::test]
    async fn chacha_poly1305_preserves_nonce_and_optional_associated_data() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let nonce = [0x81; 12];
        for associated in [None, Some(&[0x80, 0, 0xff][..])] {
            let aad = match associated {
                Some(bytes) => new_byte_array(&thread, bytes).await?,
                None => Value::Object(None),
            };
            let parameters = thread
                .object(
                    "sun/security/pkcs11/wrapper/CK_SALSA20_CHACHA20_POLY1305_PARAMS",
                    "[B[B",
                    &[new_byte_array(&thread, &nonce).await?, aad],
                )
                .await?;
            let mechanism = thread
                .object(
                    "sun/security/pkcs11/wrapper/CK_MECHANISM",
                    "JLsun/security/pkcs11/wrapper/CK_SALSA20_CHACHA20_POLY1305_PARAMS;",
                    &[Value::Long(16417), parameters],
                )
                .await?;
            let native = NativeMechanism::from_java(&mechanism, false)?;
            assert_eq!(
                { native.mech.ul_parameter_len },
                usize_to_ck_ulong(size_of::<CkSalsa20Chacha20Poly1305Params>())
            );
            assert!(!native.mech.p_parameter.is_null());
            // SAFETY: the mechanism owns the checked parameter structure and both payloads.
            unsafe {
                let raw = native
                    .mech
                    .p_parameter
                    .cast::<CkSalsa20Chacha20Poly1305Params>()
                    .read_unaligned();
                assert_eq!({ raw.ul_nonce_len }, 12);
                assert_eq!(std::slice::from_raw_parts(raw.p_nonce, nonce.len()), nonce);
                assert_eq!(
                    { raw.ul_aad_len },
                    usize_to_ck_ulong(associated.unwrap_or_default().len())
                );
                if let Some(expected) = associated {
                    assert!(!raw.p_aad.is_null());
                    assert_eq!(
                        std::slice::from_raw_parts(raw.p_aad, expected.len()),
                        expected
                    );
                } else {
                    assert!(raw.p_aad.is_null());
                }
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn tls_mac_parameters_preserve_the_side_and_requested_length() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        for side in [1, 2] {
            let parameters = thread
                .object(
                    "sun/security/pkcs11/wrapper/CK_TLS_MAC_PARAMS",
                    "JJJ",
                    &[Value::Long(0x250), Value::Long(12), Value::Long(side)],
                )
                .await?;
            let mechanism = thread
                .object(
                    "sun/security/pkcs11/wrapper/CK_MECHANISM",
                    "JLsun/security/pkcs11/wrapper/CK_TLS_MAC_PARAMS;",
                    &[Value::Long(984), parameters],
                )
                .await?;
            let native = NativeMechanism::from_java(&mechanism, false)?;
            assert_eq!(
                { native.mech.ul_parameter_len },
                usize_to_ck_ulong(size_of::<CkTlsMacParams>())
            );
            assert!(!native.mech.p_parameter.is_null());
            // SAFETY: the mechanism owns a TLS MAC structure of the checked size.
            let params = unsafe {
                native
                    .mech
                    .p_parameter
                    .cast::<CkTlsMacParams>()
                    .read_unaligned()
            };
            assert_eq!(
                (
                    params.prf_hash_mechanism,
                    params.ul_mac_length,
                    params.ul_server_or_client
                ),
                (0x250, 12, jlong_to_ck_ulong(side))
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn gcm_uses_the_provider_selected_parameter_layout() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let iv = new_byte_array(&thread, &[0x81; 12]).await?;
        let aad = new_byte_array(&thread, &[7, 8]).await?;
        let params = thread
            .object(
                "sun/security/pkcs11/wrapper/CK_GCM_PARAMS",
                "I[B[B",
                &[Value::Int(128), iv, aad],
            )
            .await?;
        let mechanism = thread
            .object(
                "sun/security/pkcs11/wrapper/CK_MECHANISM",
                "JLsun/security/pkcs11/wrapper/CK_GCM_PARAMS;",
                &[Value::Long(0x1087), params],
            )
            .await?;
        for legacy in [false, true] {
            let native = NativeMechanism::from_java(&mechanism, legacy)?;
            // SAFETY: the mechanism owns both byte arrays and the selected provider layout.
            let (iv, aad, lengths) = unsafe {
                if legacy {
                    assert_eq!(
                        { native.mech.ul_parameter_len },
                        usize_to_ck_ulong(size_of::<CkGcmParamsNoIvBits>())
                    );
                    let gcm = native
                        .mech
                        .p_parameter
                        .cast::<CkGcmParamsNoIvBits>()
                        .read_unaligned();
                    (
                        gcm.p_iv,
                        gcm.p_aad,
                        (gcm.ul_iv_len, gcm.ul_aad_len, gcm.ul_tag_bits),
                    )
                } else {
                    assert_eq!(
                        { native.mech.ul_parameter_len },
                        usize_to_ck_ulong(size_of::<CkGcmParams>())
                    );
                    let gcm = native
                        .mech
                        .p_parameter
                        .cast::<CkGcmParams>()
                        .read_unaligned();
                    assert_eq!({ gcm.ul_iv_bits }, 96);
                    (
                        gcm.p_iv,
                        gcm.p_aad,
                        (gcm.ul_iv_len, gcm.ul_aad_len, gcm.ul_tag_bits),
                    )
                }
            };
            assert_eq!(lengths, (12, 2, 128));
            // SAFETY: the two input buffers remain owned by native and have the verified lengths.
            unsafe {
                assert_eq!(std::slice::from_raw_parts(iv, 12), &[0x81; 12]);
                assert_eq!(std::slice::from_raw_parts(aad, 2), &[7, 8]);
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn ccm_preserves_message_and_tag_lengths_without_associated_data() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let nonce = new_byte_array(&thread, &[0xba; 11]).await?;
        let params = thread
            .object(
                "sun/security/pkcs11/wrapper/CK_CCM_PARAMS",
                "I[B[BI",
                &[Value::Int(12), nonce, Value::Object(None), Value::Int(513)],
            )
            .await?;
        let mechanism = thread
            .object(
                "sun/security/pkcs11/wrapper/CK_MECHANISM",
                "JLsun/security/pkcs11/wrapper/CK_CCM_PARAMS;",
                &[Value::Long(0x1088), params],
            )
            .await?;
        let native = NativeMechanism::from_java(&mechanism, false)?;
        assert_eq!(
            { native.mech.ul_parameter_len },
            usize_to_ck_ulong(size_of::<CkCcmParams>())
        );
        // SAFETY: this mechanism owns a CCM parameter structure and its eleven-byte nonce.
        unsafe {
            let ccm = native
                .mech
                .p_parameter
                .cast::<CkCcmParams>()
                .read_unaligned();
            assert_eq!(
                (ccm.ul_data_len, ccm.ul_mac_len, ccm.ul_nonce_len),
                (513, 12, 11)
            );
            assert!(ccm.p_aad.is_null());
            assert_eq!({ ccm.ul_aad_len }, 0);
            assert_eq!(std::slice::from_raw_parts(ccm.p_nonce, 11), &[0xba; 11]);
        }
        Ok(())
    }

    #[tokio::test]
    async fn oaep_retains_binary_labels_and_distinguishes_an_empty_label() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let label = [0, 0x80, 0xff];
        for bytes in [Some(label.as_slice()), None] {
            let params = thread
                .object(
                    "sun/security/pkcs11/wrapper/CK_RSA_PKCS_OAEP_PARAMS",
                    "",
                    &[],
                )
                .await?;
            let data = match bytes {
                Some(bytes) => new_byte_array(&thread, bytes).await?,
                None => Value::Object(None),
            };
            {
                let mut params = params.as_object_mut()?;
                params.set_value("hashAlg", Value::Long(0x250))?;
                params.set_value("mgf", Value::Long(2))?;
                params.set_value("source", Value::Long(1))?;
                params.set_value("pSourceData", data)?;
            }
            let mechanism = thread
                .object(
                    "sun/security/pkcs11/wrapper/CK_MECHANISM",
                    "J",
                    &[Value::Long(9)],
                )
                .await?;
            mechanism.as_object_mut()?.set_value("pParameter", params)?;
            let native = NativeMechanism::from_java(&mechanism, false)?;
            assert_eq!(
                { native.mech.ul_parameter_len },
                usize_to_ck_ulong(size_of::<CkRsaPkcsOaepParams>())
            );
            // SAFETY: the owned OAEP parameter buffer has the size checked above.
            let oaep = unsafe {
                native
                    .mech
                    .p_parameter
                    .cast::<CkRsaPkcsOaepParams>()
                    .read_unaligned()
            };
            assert_eq!((oaep.hash_alg, oaep.mgf, oaep.source), (0x250, 2, 1));
            assert_eq!(
                { oaep.ul_source_data_len },
                usize_to_ck_ulong(bytes.map_or(0, <[u8]>::len))
            );
            let owned = native
                .buffers
                .iter()
                .find(|b| b.as_ptr().cast() == oaep.p_source_data.cast_const());
            assert_eq!(owned.map(AsRef::as_ref), bytes);
            assert_eq!(oaep.p_source_data.is_null(), bytes.is_none());
        }
        Ok(())
    }

    #[tokio::test]
    async fn dual_public_key_derivation_uses_distinct_inputs_and_the_private_handle() -> Result<()>
    {
        let (_vm, thread) = crate::test::thread().await?;
        for (class, shared_field, id) in [
            ("CK_ECDH2_DERIVE_PARAMS", "pSharedData", 0x1052),
            ("CK_X9_42_DH2_DERIVE_PARAMS", "pOtherInfo", 0x32),
        ] {
            let params = thread
                .object(&format!("sun/security/pkcs11/wrapper/{class}"), "", &[])
                .await?;
            let shared = new_byte_array(&thread, &[7, 8]).await?;
            let first = new_byte_array(&thread, &[0x80, 2, 3]).await?;
            let second = new_byte_array(&thread, &[0xff, 4, 5, 6]).await?;
            {
                let mut params = params.as_object_mut()?;
                params.set_value("kdf", Value::Long(2))?;
                params.set_value(shared_field, shared)?;
                params.set_value("pPublicData", first)?;
                params.set_value("pPublicData2", second)?;
                params.set_value("ulPrivateDataLen", Value::Long(32))?;
                params.set_value("hPrivateData", Value::Long(0x127))?;
            }
            let mechanism = thread
                .object(
                    "sun/security/pkcs11/wrapper/CK_MECHANISM",
                    "J",
                    &[Value::Long(id)],
                )
                .await?;
            mechanism.as_object_mut()?.set_value("pParameter", params)?;
            let native = NativeMechanism::from_java(&mechanism, false)?;
            assert_eq!(
                { native.mech.ul_parameter_len },
                usize_to_ck_ulong(size_of::<CkEcdh2DeriveParams>())
            );
            // SAFETY: both JDK wrappers use this owned two-public-value parameter layout.
            let params = unsafe {
                native
                    .mech
                    .p_parameter
                    .cast::<CkEcdh2DeriveParams>()
                    .read_unaligned()
            };
            assert_eq!(
                (
                    params.kdf,
                    params.ul_private_data_len,
                    params.h_private_data
                ),
                (2, 32, 0x127)
            );
            for (ptr, length, expected) in [
                (
                    params.p_shared_data,
                    params.ul_shared_data_len,
                    &[7u8, 8][..],
                ),
                (
                    params.p_public_data,
                    params.ul_public_data_len,
                    &[0x80, 2, 3][..],
                ),
                (
                    params.p_public_data2,
                    params.ul_public_data_len2,
                    &[0xff, 4, 5, 6][..],
                ),
            ] {
                assert_eq!(length, usize_to_ck_ulong(expected.len()));
                let owned = native
                    .buffers
                    .iter()
                    .find(|b| b.as_ptr() == ptr.cast_const())
                    .expect("owned parameter bytes");
                assert_eq!(owned.as_ref(), expected);
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn hkdf_preserves_salt_source_and_extract_expand_modes() -> Result<()> {
        let (_vm, thread) = crate::test::java25_thread().await?;
        let salt = new_byte_array(&thread, &[0x80, 0xff]).await?;
        let info = new_byte_array(&thread, b"context").await?;
        for (extract, expand, salt_type, salt_bytes, key, info_bytes) in [
            (true, true, 2, salt, 0, info.clone()),
            (true, false, 4, Value::Object(None), 37, Value::Object(None)),
            (false, true, 1, Value::Object(None), 0, info),
        ] {
            let params = thread
                .object(
                    "sun/security/pkcs11/wrapper/CK_HKDF_PARAMS",
                    "ZZJJ[BJ[B",
                    &[
                        Value::from(extract),
                        Value::from(expand),
                        Value::Long(0x250),
                        Value::Long(salt_type),
                        salt_bytes,
                        Value::Long(key),
                        info_bytes,
                    ],
                )
                .await?;
            let mechanism = thread
                .object(
                    "sun/security/pkcs11/wrapper/CK_MECHANISM",
                    "JLsun/security/pkcs11/wrapper/CK_HKDF_PARAMS;",
                    &[Value::Long(0x402a), params],
                )
                .await?;
            let native = NativeMechanism::from_java(&mechanism, false)?;
            assert_eq!(
                { native.mech.ul_parameter_len },
                usize_to_ck_ulong(size_of::<CkHkdfParams>())
            );
            assert!(!native.mech.p_parameter.is_null());
            // SAFETY: native owns the HKDF layout and the buffers referenced by its pointers.
            unsafe {
                let p = native
                    .mech
                    .p_parameter
                    .cast::<CkHkdfParams>()
                    .read_unaligned();
                assert_eq!(
                    (p.b_extract, p.b_expand),
                    (u8::from(extract), u8::from(expand))
                );
                assert_eq!({ p.prf_hash_mechanism }, 0x250);
                assert_eq!({ p.ul_salt_type }, jlong_to_ck_ulong(salt_type));
                assert_eq!({ p.h_salt_key }, jlong_to_ck_ulong(key));
                if salt_type == 2 {
                    assert!(!p.p_salt.is_null());
                    assert_eq!({ p.ul_salt_len }, 2);
                    assert_eq!(std::slice::from_raw_parts(p.p_salt, 2), &[0x80, 0xff]);
                } else {
                    assert!(p.p_salt.is_null());
                    assert_eq!({ p.ul_salt_len }, 0);
                }
                if expand {
                    assert!(!p.p_info.is_null());
                    assert_eq!({ p.ul_info_len }, 7);
                    assert_eq!(std::slice::from_raw_parts(p.p_info, 7), b"context");
                } else {
                    assert!(p.p_info.is_null());
                    assert_eq!({ p.ul_info_len }, 0);
                }
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn password_based_key_generation_returns_the_provider_iv() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let password = new_char_array(&thread, &[65, 0xe9]).await?;
        let salt = new_byte_array(&thread, &[9, 8, 7]).await?;
        let iv = new_byte_array(&thread, &[0; 8]).await?;
        let params = thread
            .object(
                "sun/security/pkcs11/wrapper/CK_PBE_PARAMS",
                "[C[BJ",
                &[password, salt, Value::Long(1024)],
            )
            .await?;
        params
            .as_object_mut()?
            .set_value("pInitVector", iv.clone())?;
        let mechanism = thread
            .object(
                "sun/security/pkcs11/wrapper/CK_MECHANISM",
                "JLsun/security/pkcs11/wrapper/CK_PBE_PARAMS;",
                &[Value::Long(0x3a9), params],
            )
            .await?;
        let native = NativeMechanism::from_java(&mechanism, false)?;
        assert_eq!(
            { native.mech.ul_parameter_len },
            usize_to_ck_ulong(size_of::<CkPbeParams>())
        );
        // SAFETY: the structure and its password, salt and writable IV belong to the mechanism.
        unsafe {
            let pbe = native
                .mech
                .p_parameter
                .cast::<CkPbeParams>()
                .read_unaligned();
            assert_eq!(
                (pbe.ul_password_len, pbe.ul_salt_len, pbe.ul_iteration),
                (2, 3, 1024)
            );
            assert_eq!(std::slice::from_raw_parts(pbe.p_password, 2), &[65, 0xe9]);
            assert_eq!(std::slice::from_raw_parts(pbe.p_salt, 3), &[9, 8, 7]);
            pbe.p_init_vector
                .copy_from_nonoverlapping([0xa5; 8].as_ptr(), 8);
        }
        native.write_back(&thread, &mechanism).await?;
        assert_eq!(&*iv.as_byte_vec_ref()?, &[-91; 8]);
        Ok(())
    }

    #[tokio::test]
    async fn pbkdf2_keeps_salt_and_password_in_both_cryptoki_layouts() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        for suffix in ["CK_PKCS5_PBKD2_PARAMS", "CK_PKCS5_PBKD2_PARAMS2"] {
            let class = format!("sun/security/pkcs11/wrapper/{suffix}");
            let param = thread
                .object(
                    &class,
                    "[C[BJJ",
                    &[
                        new_char_array(&thread, &[112, 0, 113]).await?,
                        new_byte_array(&thread, &[0x81, 0xff]).await?,
                        Value::Long(4096),
                        Value::Long(4),
                    ],
                )
                .await?;
            let mech = thread
                .object(
                    "sun/security/pkcs11/wrapper/CK_MECHANISM",
                    &format!("JL{class};"),
                    &[Value::Long(0x3b0), param],
                )
                .await?;
            let native = NativeMechanism::from_java(&mech, false)?;
            let raw = native.mech.p_parameter;
            assert!(!raw.is_null());
            // Cryptoki's original layout stores a pointer to the length. The revised layout
            // embeds the length itself. Both must keep the exact bytes, including embedded NUL.
            // SAFETY: each parameter block belongs to native and is checked against its declared size.
            let (salt, salt_len, password, password_len, iterations, prf) = unsafe {
                if suffix == "CK_PKCS5_PBKD2_PARAMS" {
                    assert_eq!(
                        { native.mech.ul_parameter_len },
                        usize_to_ck_ulong(size_of::<CkPkcs5Pbkd2Params>())
                    );
                    let p = raw.cast::<CkPkcs5Pbkd2Params>().read_unaligned();
                    assert!(!p.ul_password_len.is_null());
                    (
                        p.p_salt_source_data,
                        p.ul_salt_source_data_len,
                        p.p_password,
                        p.ul_password_len.read_unaligned(),
                        p.iterations,
                        p.prf,
                    )
                } else {
                    assert_eq!(
                        { native.mech.ul_parameter_len },
                        usize_to_ck_ulong(size_of::<CkPkcs5Pbkd2Params2>())
                    );
                    let p = raw.cast::<CkPkcs5Pbkd2Params2>().read_unaligned();
                    (
                        p.p_salt_source_data,
                        p.ul_salt_source_data_len,
                        p.p_password,
                        p.ul_password_len,
                        p.iterations,
                        p.prf,
                    )
                }
            };
            assert_eq!((salt_len, password_len, iterations, prf), (2, 3, 4096, 4));
            assert!(!salt.is_null() && !password.is_null());
            // SAFETY: the arrays have the verified lengths and remain owned by native.
            unsafe {
                assert_eq!(
                    std::slice::from_raw_parts(salt.cast::<u8>(), 2),
                    [0x81, 0xff]
                );
                assert_eq!(std::slice::from_raw_parts(password, 3), b"p\0q");
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn master_key_derivation_returns_the_providers_negotiated_version() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let random = thread
            .object(
                "sun/security/pkcs11/wrapper/CK_SSL3_RANDOM_DATA",
                "[B[B",
                &[
                    new_byte_array(&thread, &[0x11; 32]).await?,
                    new_byte_array(&thread, &[0x22; 32]).await?,
                ],
            )
            .await?;
        for (suffix, mech_id) in [
            ("CK_SSL3_MASTER_KEY_DERIVE_PARAMS", 0x371),
            ("CK_TLS12_MASTER_KEY_DERIVE_PARAMS", 0x3e0),
        ] {
            let version = thread
                .object(
                    "sun/security/pkcs11/wrapper/CK_VERSION",
                    "II",
                    &[Value::Int(3), Value::Int(1)],
                )
                .await?;
            let class = format!("sun/security/pkcs11/wrapper/{suffix}");
            let mut descriptor = "Lsun/security/pkcs11/wrapper/CK_SSL3_RANDOM_DATA;Lsun/security/pkcs11/wrapper/CK_VERSION;".to_string();
            let mut args = vec![random.clone(), version.clone()];
            if mech_id == 0x3e0 {
                descriptor.push('J');
                args.push(Value::Long(0x250));
            }
            let param = thread.object(&class, &descriptor, &args).await?;
            let mech = thread
                .object(
                    "sun/security/pkcs11/wrapper/CK_MECHANISM",
                    &format!("JL{class};"),
                    &[Value::Long(mech_id), param],
                )
                .await?;
            let native = NativeMechanism::from_java(&mech, false)?;
            let raw = native.mech.p_parameter;
            assert!(!raw.is_null());
            // SAFETY: native owns the correctly sized layout, random data and writable version.
            unsafe {
                let (random, ver) = if mech_id == 0x3e0 {
                    assert_eq!(
                        { native.mech.ul_parameter_len },
                        usize_to_ck_ulong(size_of::<CkTls12MasterKeyDeriveParams>())
                    );
                    let p = raw.cast::<CkTls12MasterKeyDeriveParams>().read_unaligned();
                    assert_eq!({ p.prf_hash_mechanism }, 0x250);
                    (p.random_info, p.p_version)
                } else {
                    assert_eq!(
                        { native.mech.ul_parameter_len },
                        usize_to_ck_ulong(size_of::<CkSsl3MasterKeyDeriveParams>())
                    );
                    let p = raw.cast::<CkSsl3MasterKeyDeriveParams>().read_unaligned();
                    (p.random_info, p.p_version)
                };
                assert_eq!(
                    (random.ul_client_random_len, random.ul_server_random_len),
                    (32, 32)
                );
                assert!(!random.p_client_random.is_null() && !random.p_server_random.is_null());
                assert_eq!(
                    std::slice::from_raw_parts(random.p_client_random, 32),
                    [0x11; 32]
                );
                assert_eq!(
                    std::slice::from_raw_parts(random.p_server_random, 32),
                    [0x22; 32]
                );
                assert!(!ver.is_null());
                let initial = ver.read_unaligned();
                assert_eq!((initial.major, initial.minor), (3, 1));
                ver.write_unaligned(CkVersion { major: 3, minor: 3 });
            }
            native.write_back(&thread, &mech).await?;
            let v = version.as_object_ref()?;
            assert_eq!(v.value("major")?.as_i32()?, 3);
            assert_eq!(v.value("minor")?.as_i32()?, 3);
        }
        Ok(())
    }

    #[tokio::test]
    async fn tls_prf_writeback_uses_provider_output_length() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let seed = new_byte_array(&thread, &[1, 2]).await?;
        let label = new_byte_array(&thread, b"label").await?;
        let output = new_byte_array(&thread, &[7; 4]).await?;
        let params = thread
            .object(
                "sun/security/pkcs11/wrapper/CK_TLS_PRF_PARAMS",
                "[B[B[B",
                &[seed, label, output.clone()],
            )
            .await?;
        let mechanism = thread
            .object(
                "sun/security/pkcs11/wrapper/CK_MECHANISM",
                "JLsun/security/pkcs11/wrapper/CK_TLS_PRF_PARAMS;",
                &[Value::Long(0x378), params],
            )
            .await?;
        let native = NativeMechanism::from_java(&mechanism, false)?;
        assert_eq!(
            { native.mech.ul_parameter_len },
            usize_to_ck_ulong(size_of::<CkTlsPrfParams>())
        );
        // SAFETY: this CK_TLS_PRF_PARAMS owns a four-byte output buffer and a CK_ULONG length.
        unsafe {
            let prf = native
                .mech
                .p_parameter
                .cast::<CkTlsPrfParams>()
                .read_unaligned();
            assert_eq!(({ prf.ul_seed_len }, { prf.ul_label_len }), (2, 5));
            assert_eq!(prf.pul_output_len.read_unaligned(), 4);
            prf.p_output.copy_from_nonoverlapping([9, 8].as_ptr(), 2);
            prf.pul_output_len.write_unaligned(2);
        }
        native.write_back(&thread, &mechanism).await?;
        assert_eq!(&*output.as_byte_vec_ref()?, &[9, 8, 7, 7]);
        Ok(())
    }

    #[tokio::test]
    async fn tls_key_material_writes_handles_and_initialization_vectors() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let random = thread
            .object(
                "sun/security/pkcs11/wrapper/CK_SSL3_RANDOM_DATA",
                "[B[B",
                &[
                    new_byte_array(&thread, &[0x41; 32]).await?,
                    new_byte_array(&thread, &[0x42; 32]).await?,
                ],
            )
            .await?;
        let params = thread
            .object(
                "sun/security/pkcs11/wrapper/CK_TLS12_KEY_MAT_PARAMS",
                "IIIZLsun/security/pkcs11/wrapper/CK_SSL3_RANDOM_DATA;J",
                &[
                    Value::Int(256),
                    Value::Int(128),
                    Value::Int(16),
                    Value::from(false),
                    random,
                    Value::Long(0x250),
                ],
            )
            .await?;
        let mechanism = thread
            .object(
                "sun/security/pkcs11/wrapper/CK_MECHANISM",
                "JLsun/security/pkcs11/wrapper/CK_TLS12_KEY_MAT_PARAMS;",
                &[Value::Long(0x3e1), params.clone()],
            )
            .await?;
        let native = NativeMechanism::from_java(&mechanism, false)?;
        assert_eq!(
            { native.mech.ul_parameter_len },
            usize_to_ck_ulong(size_of::<CkTls12KeyMatParams>())
        );
        // SAFETY: the typed parameter, returned key material and two-byte IVs are owned
        // by this mechanism for the duration of the simulated provider call.
        unsafe {
            let mat = native
                .mech
                .p_parameter
                .cast::<CkTls12KeyMatParams>()
                .read_unaligned();
            assert_eq!(
                ({ mat.ul_iv_size_in_bits }, { mat.prf_hash_mechanism }),
                (16, 0x250)
            );
            assert_eq!(
                ({ mat.random_info.ul_client_random_len }, {
                    mat.random_info.ul_server_random_len
                }),
                (32, 32)
            );
            let mut out = mat.p_returned_key_material.read_unaligned();
            out.h_client_mac_secret = 11;
            out.h_server_mac_secret = 12;
            out.h_client_key = 13;
            out.h_server_key = 14;
            out.p_iv_client.copy_from_nonoverlapping([1, 2].as_ptr(), 2);
            out.p_iv_server.copy_from_nonoverlapping([3, 4].as_ptr(), 2);
            mat.p_returned_key_material.write_unaligned(out);
        }
        native.write_back(&thread, &mechanism).await?;
        let out = params.as_object_ref()?.value("pReturnedKeyMaterial")?;
        let out = out.as_object_ref()?;
        for (field, expected) in [
            ("hClientMacSecret", 11),
            ("hServerMacSecret", 12),
            ("hClientKey", 13),
            ("hServerKey", 14),
        ] {
            assert_eq!(out.value(field)?.as_i64()?, expected, "{field}");
        }
        assert_eq!(&*out.value("pIVClient")?.as_byte_vec_ref()?, &[1, 2]);
        assert_eq!(&*out.value("pIVServer")?.as_byte_vec_ref()?, &[3, 4]);
        Ok(())
    }

    #[test]
    fn test_ck_ulong_special_to_jlong() {
        assert_eq!(ck_ulong_special_to_jlong(CK_UNAVAILABLE_INFORMATION), -1);
        assert_eq!(ck_ulong_special_to_jlong(0), 0);
        assert_eq!(ck_ulong_special_to_jlong(42), 42);
    }
}
