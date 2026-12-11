//! Conversions between Java `sun.security.pkcs11.wrapper.CK_*` objects and native Cryptoki
//! C ABI structures, plus `DirectByteBuffer` memory I/O and exception helpers.

mod attribute;
mod info;
mod mechanism;
#[cfg(test)]
mod tests;

#[cfg(any(test, not(target_family = "wasm")))]
pub(crate) use attribute::{NativeTemplate, ck_attr_bytes_to_java};
pub(crate) use info::new_ck_version;
#[cfg(any(test, not(target_family = "wasm")))]
pub(crate) use info::{deserialize_native_key_info, serialize_native_key_info};
#[cfg(not(target_family = "wasm"))]
pub(crate) use info::{
    new_ck_info, new_ck_mechanism_info, new_ck_session_info, new_ck_slot_info, new_ck_token_info,
};
#[cfg(any(test, not(target_family = "wasm")))]
pub(crate) use mechanism::NativeMechanism;

use crate::sun::security::pkcs11::ffi::{CK_UNAVAILABLE_INFORMATION, CkRv, CkUlong};
use ristretto_classfile::JAVA_11;
use ristretto_classloader::{Reference, Value};
use ristretto_types::JavaError::{ArrayIndexOutOfBoundsException, NullPointerException};
use ristretto_types::{Error, JavaObject, Result, Thread, VM};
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
    let Some(end) = ofs_usize
        .checked_add(data.len())
        .filter(|&e| e <= target.len())
    else {
        return Err(ArrayIndexOutOfBoundsException {
            index: ofs,
            length: target.len(),
        }
        .into());
    };
    if let Some(dst_slice) = target.get_mut(ofs_usize..end) {
        for (dst, &src) in dst_slice.iter_mut().zip(data.iter()) {
            *dst = src.cast_signed();
        }
    }
    Ok(())
}
