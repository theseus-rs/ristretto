//! JNI string functions (UTF-16, Modified UTF-8, regions, critical zero-copy access, and JNI 24
//! `GetStringUTFLengthAsLong`) across Java 8 (`char[]`) and Java 11+ (compact `byte[]` + `coder`).

#![expect(
    unsafe_code,
    reason = "C-ABI JNI string functions read/write raw C char and jchar buffers"
)]

use super::{
    env_ref, run_async, set_error_as_exception, throw_exception_by_name, throw_java_error,
};
use crate::JavaError;
use crate::jni::state::{ActiveStringBuffer, JniEnvBox};
use crate::jni::types::{JNI_FALSE, JNI_TRUE, JNIEnv, jboolean, jchar, jlong, jsize, jstring};
use ristretto_classloader::{FlatReference, GcObject, Value};
use std::ffi::{CStr, c_char};
use std::ptr::{null, null_mut};
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// Extracts the exact UTF-16 code units from a `java.lang.String` (handling Java 8 `char[]` and
/// Java 9+ compact Latin-1 / UTF-16 `byte[]`, preserving lone surrogates).
fn read_string_utf16(str_obj: &GcObject) -> Option<Vec<u16>> {
    let view = str_obj.as_object_view().ok()?;
    let value_field = view.value("value").ok()?;
    let Value::Object(Some(backing)) = value_field else {
        return None;
    };
    match backing.as_reference().ok()? {
        FlatReference::CharArray(chars) => Some(chars.to_vec()),
        FlatReference::ByteArray(bytes) => {
            let coder = view.value("coder").and_then(|v| v.as_i32()).unwrap_or(0);
            if coder == 0 {
                // Latin-1: each byte zero-extends to a UTF-16 code unit.
                Some(
                    bytes
                        .iter()
                        .map(|&b| u16::from(b.cast_unsigned()))
                        .collect(),
                )
            } else {
                // Native-endian UTF-16 pairs inside `byte[]`.
                let (chunks, _) = bytes.as_chunks::<2>();
                let mut units = Vec::with_capacity(chunks.len());
                for &[b0, b1] in chunks {
                    units.push(u16::from_ne_bytes([b0.cast_unsigned(), b1.cast_unsigned()]));
                }
                Some(units)
            }
        }
        _ => None,
    }
}

/// Returns the UTF-16 length of a `java.lang.String` without copying.
fn string_utf16_len(str_obj: &GcObject) -> Option<usize> {
    let view = str_obj.as_object_view().ok()?;
    let value_field = view.value("value").ok()?;
    let Value::Object(Some(backing)) = value_field else {
        return None;
    };
    match backing.as_reference().ok()? {
        FlatReference::CharArray(chars) => Some(chars.len()),
        FlatReference::ByteArray(bytes) => {
            let coder = view.value("coder").and_then(|v| v.as_i32()).unwrap_or(0);
            if coder == 0 {
                Some(bytes.len())
            } else {
                Some(bytes.len() / 2)
            }
        }
        _ => None,
    }
}

/// Computes the exact Modified UTF-8 byte length for a slice of UTF-16 code units.
#[must_use]
pub(crate) fn mutf8_byte_len(units: &[u16]) -> usize {
    let mut len = 0usize;
    for &u in units {
        if (0x0001..=0x007F).contains(&u) {
            len += 1;
        } else if u <= 0x07FF {
            len += 2;
        } else {
            len += 3;
        }
    }
    len
}

/// Encodes a slice of UTF-16 code units into Modified UTF-8 bytes (preserving lone surrogates and
/// encoding U+0000 as `0xC0 0x80`).
#[expect(
    clippy::cast_possible_truncation,
    reason = "MUTF-8 bit-slicing produces valid byte sequences"
)]
#[must_use]
pub(crate) fn encode_utf16_to_mutf8(units: &[u16], with_nul: bool) -> Vec<u8> {
    let byte_len = mutf8_byte_len(units);
    let mut out = Vec::with_capacity(byte_len + usize::from(with_nul));
    for &u in units {
        if (0x0001..=0x007F).contains(&u) {
            out.push(u as u8);
        } else if u <= 0x07FF {
            out.push(0xC0 | ((u >> 6) as u8 & 0x1F));
            out.push(0x80 | (u as u8 & 0x3F));
        } else {
            out.push(0xE0 | ((u >> 12) as u8 & 0x0F));
            out.push(0x80 | ((u >> 6) as u8 & 0x3F));
            out.push(0x80 | (u as u8 & 0x3F));
        }
    }
    if with_nul {
        out.push(0);
    }
    out
}

/// Decodes Modified UTF-8 (and standard 4-byte UTF-8 as a permissive fallback) into UTF-16 code
/// units, preserving lone surrogates and embedded NUL (`0xC0 0x80`).
#[expect(
    clippy::cast_possible_truncation,
    reason = "UTF-16 surrogate pair bit masking fits in u16"
)]
#[must_use]
pub(crate) fn decode_mutf8_to_utf16(bytes: &[u8]) -> Vec<u16> {
    let mut units = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while let Some(&b0) = bytes.get(i) {
        if b0 < 0x80 {
            units.push(u16::from(b0));
            i += 1;
        } else if (b0 & 0xE0) == 0xC0
            && let Some(&b1) = bytes.get(i + 1)
        {
            let unit = (u16::from(b0 & 0x1F) << 6) | u16::from(b1 & 0x3F);
            units.push(unit);
            i += 2;
        } else if (b0 & 0xF0) == 0xE0
            && let (Some(&b1), Some(&b2)) = (bytes.get(i + 1), bytes.get(i + 2))
        {
            let unit =
                (u16::from(b0 & 0x0F) << 12) | (u16::from(b1 & 0x3F) << 6) | u16::from(b2 & 0x3F);
            units.push(unit);
            i += 3;
        } else if (b0 & 0xF8) == 0xF0
            && let (Some(&b1), Some(&b2), Some(&b3)) =
                (bytes.get(i + 1), bytes.get(i + 2), bytes.get(i + 3))
        {
            // Standard 4-byte UTF-8 supplementary code point -> UTF-16 surrogate pair.
            let cp = (u32::from(b0 & 0x07) << 18)
                | (u32::from(b1 & 0x3F) << 12)
                | (u32::from(b2 & 0x3F) << 6)
                | u32::from(b3 & 0x3F);
            if cp >= 0x1_0000 {
                let adj = cp - 0x1_0000;
                units.push((0xD800 | (adj >> 10)) as u16);
                units.push((0xDC00 | (adj & 0x3FF)) as u16);
            } else {
                units.push(cp as u16);
            }
            i += 4;
        } else {
            units.push(0xFFFD);
            i += 1;
        }
    }
    units
}

fn create_java_string_from_utf16(env: &JniEnvBox, units: Vec<u16>) -> jstring {
    let Some(vm) = env.vm() else {
        return null_mut();
    };
    let thread = Arc::clone(&env.thread);
    let factory = vm.string_factory().clone();
    let gc = vm.garbage_collector().clone();
    let result = run_async(env, async move {
        let string_class = thread.class("java/lang/String").await?;
        factory.create_utf16_async(string_class, &gc, units).await
    });
    match result {
        Ok(val) => env.new_local_ref(&val),
        Err(error) => {
            set_error_as_exception(env, error);
            null_mut()
        }
    }
}

/// `NewString(JNIEnv *env, const jchar *unicodeChars, jsize len)`.
pub(crate) unsafe extern "system" fn new_string(
    env: *mut JNIEnv,
    unicode_chars: *const jchar,
    len: jsize,
) -> jstring {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return null_mut();
    };
    if len < 0 {
        throw_java_error(env, JavaError::NegativeArraySizeException(len.to_string()));
        return null_mut();
    }
    let count = usize::try_from(len).unwrap_or(0);
    let units = if count == 0 || unicode_chars.is_null() {
        Vec::new()
    } else {
        // SAFETY: Caller provides `count` readable `jchar` elements.
        unsafe { std::slice::from_raw_parts(unicode_chars, count) }.to_vec()
    };
    create_java_string_from_utf16(env, units)
}

/// `GetStringLength(JNIEnv *env, jstring str)`.
pub(crate) unsafe extern "system" fn get_string_length(
    env: *mut JNIEnv,
    str_ref: jstring,
) -> jsize {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return 0;
    };
    let Some(gc_obj) = env.resolve_object(str_ref) else {
        return 0;
    };
    string_utf16_len(&gc_obj)
        .and_then(|len| jsize::try_from(len).ok())
        .unwrap_or(0)
}

/// `GetStringChars(JNIEnv *env, jstring str, jboolean *isCopy)`.
///
/// Uses copy semantics (`*isCopy = JNI_TRUE`) for isolation across concurrent Java/native access.
pub(crate) unsafe extern "system" fn get_string_chars(
    env: *mut JNIEnv,
    str_ref: jstring,
    is_copy: *mut jboolean,
) -> *const jchar {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return null();
    };
    let Some(gc_obj) = env.resolve_object(str_ref) else {
        return null();
    };
    let Some(mut units) = read_string_utf16(&gc_obj) else {
        return null();
    };
    units.push(0);
    let boxed = units.into_boxed_slice();
    let ptr = boxed.as_ptr();
    let addr = ptr.expose_provenance();
    env.runtime
        .active_strings
        .lock()
        .insert(addr, ActiveStringBuffer::Utf16Copy(boxed));
    if !is_copy.is_null() {
        // SAFETY: Caller provided a writable `isCopy` pointer.
        unsafe {
            *is_copy = JNI_TRUE;
        }
    }
    ptr
}

/// `ReleaseStringChars(JNIEnv *env, jstring str, const jchar *chars)`.
pub(crate) unsafe extern "system" fn release_string_chars(
    env: *mut JNIEnv,
    _str_ref: jstring,
    chars: *const jchar,
) {
    if chars.is_null() {
        return;
    }
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return;
    };
    let _ = env.runtime.active_strings.lock().remove(&chars.addr());
}

/// `NewStringUTF(JNIEnv *env, const char *bytes)`.
pub(crate) unsafe extern "system" fn new_string_utf(
    env: *mut JNIEnv,
    bytes: *const c_char,
) -> jstring {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return null_mut();
    };
    if bytes.is_null() {
        return null_mut();
    }
    // SAFETY: Caller supplies a NUL-terminated Modified UTF-8 C string.
    let raw = unsafe { CStr::from_ptr(bytes) }.to_bytes();
    let units = decode_mutf8_to_utf16(raw);
    create_java_string_from_utf16(env, units)
}

/// `GetStringUTFLength(JNIEnv *env, jstring str)`.
pub(crate) unsafe extern "system" fn get_string_utf_length(
    env: *mut JNIEnv,
    str_ref: jstring,
) -> jsize {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return 0;
    };
    let Some(gc_obj) = env.resolve_object(str_ref) else {
        return 0;
    };
    let Some(units) = read_string_utf16(&gc_obj) else {
        return 0;
    };
    jsize::try_from(mutf8_byte_len(&units)).unwrap_or(jsize::MAX)
}

/// `GetStringUTFLengthAsLong(JNIEnv *env, jstring str)` (JNI 24 / Java 25).
pub(crate) unsafe extern "system" fn get_string_utf_length_as_long(
    env: *mut JNIEnv,
    str_ref: jstring,
) -> jlong {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return 0;
    };
    let Some(gc_obj) = env.resolve_object(str_ref) else {
        return 0;
    };
    let Some(units) = read_string_utf16(&gc_obj) else {
        return 0;
    };
    jlong::try_from(mutf8_byte_len(&units)).unwrap_or(jlong::MAX)
}

/// `GetStringUTFChars(JNIEnv *env, jstring str, jboolean *isCopy)`.
pub(crate) unsafe extern "system" fn get_string_utf_chars(
    env: *mut JNIEnv,
    str_ref: jstring,
    is_copy: *mut jboolean,
) -> *const c_char {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return null();
    };
    let Some(gc_obj) = env.resolve_object(str_ref) else {
        return null();
    };
    let Some(units) = read_string_utf16(&gc_obj) else {
        return null();
    };
    let boxed = encode_utf16_to_mutf8(&units, true).into_boxed_slice();
    let ptr = boxed.as_ptr().cast::<c_char>();
    let addr = ptr.expose_provenance();
    env.runtime
        .active_strings
        .lock()
        .insert(addr, ActiveStringBuffer::Mutf8Copy(boxed));
    if !is_copy.is_null() {
        // SAFETY: Caller provided a writable `isCopy` pointer.
        unsafe {
            *is_copy = JNI_TRUE;
        }
    }
    ptr
}

/// `ReleaseStringUTFChars(JNIEnv *env, jstring str, const char *utf)`.
pub(crate) unsafe extern "system" fn release_string_utf_chars(
    env: *mut JNIEnv,
    _str_ref: jstring,
    utf: *const c_char,
) {
    if utf.is_null() {
        return;
    }
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return;
    };
    let _ = env.runtime.active_strings.lock().remove(&utf.addr());
}

/// `GetStringRegion(JNIEnv *env, jstring str, jsize start, jsize len, jchar *buf)`.
pub(crate) unsafe extern "system" fn get_string_region(
    env: *mut JNIEnv,
    str_ref: jstring,
    start: jsize,
    len: jsize,
    buf: *mut jchar,
) {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return;
    };
    let Some(gc_obj) = env.resolve_object(str_ref) else {
        throw_java_error(env, JavaError::NullPointerException(None));
        return;
    };
    let Some(units) = read_string_utf16(&gc_obj) else {
        return;
    };
    let Ok(start_u) = usize::try_from(start) else {
        throw_exception_by_name(
            env,
            "java/lang/StringIndexOutOfBoundsException",
            format!(
                "Range [{start}, {start} + {len}) out of bounds for length {}",
                units.len()
            ),
        );
        return;
    };
    let Ok(len_u) = usize::try_from(len) else {
        throw_exception_by_name(
            env,
            "java/lang/StringIndexOutOfBoundsException",
            format!(
                "Range [{start}, {start} + {len}) out of bounds for length {}",
                units.len()
            ),
        );
        return;
    };
    let Some(end_u) = start_u.checked_add(len_u).filter(|&e| e <= units.len()) else {
        throw_exception_by_name(
            env,
            "java/lang/StringIndexOutOfBoundsException",
            format!(
                "Range [{start}, {start} + {len}) out of bounds for length {}",
                units.len()
            ),
        );
        return;
    };
    if len_u == 0 || buf.is_null() {
        return;
    }
    if let Some(slice) = units.get(start_u..end_u) {
        // SAFETY: Caller supplies a writable buffer of at least `len_u` `jchar` elements.
        unsafe {
            std::ptr::copy_nonoverlapping(slice.as_ptr(), buf, len_u);
        }
    }
}

/// `GetStringUTFRegion(JNIEnv *env, jstring str, jsize start, jsize len, char *buf)`.
pub(crate) unsafe extern "system" fn get_string_utf_region(
    env: *mut JNIEnv,
    str_ref: jstring,
    start: jsize,
    len: jsize,
    buf: *mut c_char,
) {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return;
    };
    let Some(gc_obj) = env.resolve_object(str_ref) else {
        throw_java_error(env, JavaError::NullPointerException(None));
        return;
    };
    let Some(units) = read_string_utf16(&gc_obj) else {
        return;
    };
    let Ok(start_u) = usize::try_from(start) else {
        throw_exception_by_name(
            env,
            "java/lang/StringIndexOutOfBoundsException",
            format!(
                "Range [{start}, {start} + {len}) out of bounds for length {}",
                units.len()
            ),
        );
        return;
    };
    let Ok(len_u) = usize::try_from(len) else {
        throw_exception_by_name(
            env,
            "java/lang/StringIndexOutOfBoundsException",
            format!(
                "Range [{start}, {start} + {len}) out of bounds for length {}",
                units.len()
            ),
        );
        return;
    };
    let Some(end_u) = start_u.checked_add(len_u).filter(|&e| e <= units.len()) else {
        throw_exception_by_name(
            env,
            "java/lang/StringIndexOutOfBoundsException",
            format!(
                "Range [{start}, {start} + {len}) out of bounds for length {}",
                units.len()
            ),
        );
        return;
    };
    if buf.is_null() {
        return;
    }
    let Some(slice) = units.get(start_u..end_u) else {
        return;
    };
    let encoded = encode_utf16_to_mutf8(slice, true);
    // SAFETY: Caller guarantees `buf` is large enough for the MUTF-8 encoded slice + NUL byte.
    unsafe {
        std::ptr::copy_nonoverlapping(encoded.as_ptr(), buf.cast::<u8>(), encoded.len());
    }
}

/// `GetStringCritical(JNIEnv *env, jstring string, jboolean *isCopy)`.
///
/// Returns a zero-copy pinned pointer (`*isCopy = JNI_FALSE`) when the backing storage is already
/// UTF-16 (`char[]` on Java 8 or `coder == 1` `byte[]` on Java 11+), and falls back to a UTF-16
/// copy (`*isCopy = JNI_TRUE`) for Java 11+ Latin-1 compact strings.
pub(crate) unsafe extern "system" fn get_string_critical(
    env: *mut JNIEnv,
    str_ref: jstring,
    is_copy: *mut jboolean,
) -> *const jchar {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return null();
    };
    let Some(gc_obj) = env.resolve_object(str_ref) else {
        return null();
    };
    let Ok(view) = gc_obj.as_object_view() else {
        return null();
    };
    let Ok(Value::Object(Some(backing))) = view.value("value") else {
        return null();
    };
    let direct_ptr: Option<*const jchar> = match backing.as_reference().ok() {
        Some(FlatReference::CharArray(chars)) => Some(chars.as_ptr()),
        Some(FlatReference::ByteArray(bytes)) => {
            let coder = view.value("coder").and_then(|v| v.as_i32()).unwrap_or(0);
            #[expect(
                clippy::cast_ptr_alignment,
                reason = "alignment to align_of::<jchar>() is verified before casting"
            )]
            (coder != 0 && bytes.as_ptr().addr().is_multiple_of(align_of::<jchar>()))
                .then(|| bytes.as_ptr().cast::<jchar>())
        }
        _ => None,
    };

    env.critical_depth.fetch_add(1, Ordering::Relaxed);
    if let Some(ptr) = direct_ptr {
        let addr = ptr.expose_provenance();
        let mut map = env.runtime.active_strings.lock();
        if let Some(ActiveStringBuffer::Pinned { pin_count, .. }) = map.get_mut(&addr) {
            *pin_count += 1;
        } else {
            map.insert(
                addr,
                ActiveStringBuffer::Pinned {
                    _backing_array: backing,
                    pin_count: 1,
                },
            );
        }
        if !is_copy.is_null() {
            // SAFETY: Caller provided a writable `isCopy` pointer.
            unsafe {
                *is_copy = JNI_FALSE;
            }
        }
        return ptr;
    }

    // Latin-1 compact string fallback: widen to UTF-16 copy.
    let Some(mut units) = read_string_utf16(&gc_obj) else {
        env.critical_depth.fetch_sub(1, Ordering::Relaxed);
        return null();
    };
    units.push(0);
    let boxed = units.into_boxed_slice();
    let ptr = boxed.as_ptr();
    let addr = ptr.expose_provenance();
    env.runtime
        .active_strings
        .lock()
        .insert(addr, ActiveStringBuffer::Utf16Copy(boxed));
    if !is_copy.is_null() {
        // SAFETY: Caller provided a writable `isCopy` pointer.
        unsafe {
            *is_copy = JNI_TRUE;
        }
    }
    ptr
}

/// `ReleaseStringCritical(JNIEnv *env, jstring string, const jchar *cstring)`.
pub(crate) unsafe extern "system" fn release_string_critical(
    env: *mut JNIEnv,
    _str_ref: jstring,
    cstring: *const jchar,
) {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return;
    };
    let _ = env
        .critical_depth
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |d| {
            Some(d.saturating_sub(1))
        });
    if cstring.is_null() {
        return;
    }
    let addr = cstring.addr();
    let mut map = env.runtime.active_strings.lock();
    let remove = match map.get_mut(&addr) {
        Some(ActiveStringBuffer::Pinned { pin_count, .. }) => {
            *pin_count = pin_count.saturating_sub(1);
            *pin_count == 0
        }
        Some(_) => true,
        None => false,
    };
    if remove {
        map.remove(&addr);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_mutf8_handles_all_widths_and_malformed_bytes() {
        let input: &[u8] = &[
            b'A', 0xC0, 0x80, 0xC3, 0xA9, 0xE2, 0x82, 0xAC, 0xF0, 0x9F, 0x98, 0x80, 0xF0, 0x80,
            0x81, 0x81, 0xFF,
        ];
        let units = decode_mutf8_to_utf16(input);
        assert_eq!(
            units,
            vec![
                u16::from(b'A'),
                0x0000,
                0x00E9,
                0x20AC,
                0xD83D,
                0xDE00,
                0x0041,
                0xFFFD,
            ]
        );
    }
}
