//! JNI string functions (UTF-16, Modified UTF-8, regions, critical zero-copy access, and JNI 24
//! `GetStringUTFLengthAsLong`) across Java 8 (`char[]`) and Java 11+ (compact `byte[]` + `coder`).

#![expect(
    unsafe_code,
    reason = "C-ABI JNI string functions read/write raw C char and jchar buffers"
)]

use super::{
    env_ref, ffi_guard, run_async, set_error_as_exception, throw_exception_by_name,
    throw_java_error,
};
use crate::JavaError;
use crate::jni::state::{ActiveStringBuffer, JniEnvBox, RawOwnedSlice};
use crate::jni::types::{JNI_FALSE, JNI_TRUE, JNIEnv, jboolean, jchar, jlong, jsize, jstring};
use ristretto_classloader::{FlatReference, GcObject, Value};
use std::ffi::{CStr, c_char};
use std::ptr::{null, null_mut};
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// Extracts the exact UTF-16 code units from a `java.lang.String` (handling Java 8 `char[]` and
/// Java 9+ compact Latin-1 / UTF-16 `byte[]`, preserving lone surrogates). Rejects non-`String`
/// objects (e.g., `StringBuilder`/`StringBuffer`).
fn read_string_utf16(str_obj: &GcObject) -> Option<Vec<u16>> {
    let view = str_obj.as_object_view().ok()?;
    if view.class().name() != "java/lang/String" {
        return None;
    }
    let value_field = view.value("value").ok()?;
    let Value::Object(Some(backing)) = value_field else {
        return None;
    };
    match backing.as_reference().ok()? {
        FlatReference::CharArray(chars) => {
            let mut units = Vec::new();
            units.try_reserve_exact(chars.len()).ok()?;
            units.extend_from_slice(chars);
            Some(units)
        }
        FlatReference::ByteArray(bytes) => {
            let coder = view.value("coder").and_then(|v| v.as_i32()).unwrap_or(0);
            if coder == 0 {
                let mut units = Vec::new();
                units.try_reserve_exact(bytes.len()).ok()?;
                units.extend(bytes.iter().map(|&b| u16::from(b.cast_unsigned())));
                Some(units)
            } else {
                let (chunks, _) = bytes.as_chunks::<2>();
                let mut units = Vec::new();
                units.try_reserve_exact(chunks.len()).ok()?;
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
    if view.class().name() != "java/lang/String" {
        return None;
    }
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

/// Computes the exact Modified UTF-8 byte length for a slice of UTF-16 code units in `u64`
/// (avoiding `usize` overflow on 32-bit targets for `GetStringUTFLengthAsLong`).
#[must_use]
pub(crate) fn mutf8_byte_len(units: &[u16]) -> u64 {
    let mut len = 0u64;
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
/// encoding U+0000 as `0xC0 0x80`), returning `None` on allocation failure.
#[expect(
    clippy::cast_possible_truncation,
    reason = "MUTF-8 bit-slicing produces valid byte sequences"
)]
fn try_encode_utf16_to_mutf8(units: &[u16], with_nul: bool) -> Option<Vec<u8>> {
    let byte_len = usize::try_from(mutf8_byte_len(units)).ok()?;
    let total = byte_len.checked_add(usize::from(with_nul))?;
    let mut out = Vec::new();
    out.try_reserve_exact(total).ok()?;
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
    Some(out)
}

/// Encodes UTF-16 code units into Modified UTF-8 bytes for fuzzing entry points.
#[must_use]
pub(crate) fn encode_utf16_to_mutf8(units: &[u16], with_nul: bool) -> Vec<u8> {
    try_encode_utf16_to_mutf8(units, with_nul).unwrap_or_default()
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
            && (b1 & 0xC0) == 0x80
        {
            let unit = (u16::from(b0 & 0x1F) << 6) | u16::from(b1 & 0x3F);
            units.push(unit);
            i += 2;
        } else if (b0 & 0xF0) == 0xE0
            && let (Some(&b1), Some(&b2)) = (bytes.get(i + 1), bytes.get(i + 2))
            && (b1 & 0xC0) == 0x80
            && (b2 & 0xC0) == 0x80
        {
            let unit =
                (u16::from(b0 & 0x0F) << 12) | (u16::from(b1 & 0x3F) << 6) | u16::from(b2 & 0x3F);
            units.push(unit);
            i += 3;
        } else if (b0 & 0xF8) == 0xF0
            && let (Some(&b1), Some(&b2), Some(&b3)) =
                (bytes.get(i + 1), bytes.get(i + 2), bytes.get(i + 3))
            && (b1 & 0xC0) == 0x80
            && (b2 & 0xC0) == 0x80
            && (b3 & 0xC0) == 0x80
        {
            // Standard 4-byte UTF-8 supplementary code point -> UTF-16 surrogate pair.
            let cp = (u32::from(b0 & 0x07) << 18)
                | (u32::from(b1 & 0x3F) << 12)
                | (u32::from(b2 & 0x3F) << 6)
                | u32::from(b3 & 0x3F);
            if (0x1_0000..=0x10_FFFF).contains(&cp) {
                let adj = cp - 0x1_0000;
                units.push((0xD800 | (adj >> 10)) as u16);
                units.push((0xDC00 | (adj & 0x3FF)) as u16);
            } else if cp < 0x1_0000 {
                units.push(cp as u16);
            } else {
                units.push(0xFFFD);
            }
            i += 4;
        } else {
            units.push(0xFFFD);
            i += 1;
        }
    }
    units
}

/// Validates strict Modified UTF-8 encoding (used by `-Xcheck:jni` `NewStringUTF`).
pub(crate) fn is_valid_mutf8(bytes: &[u8]) -> bool {
    let mut i = 0;
    while let Some(&b0) = bytes.get(i) {
        if b0 == 0 {
            return false;
        } else if b0 < 0x80 {
            i += 1;
        } else if (b0 & 0xE0) == 0xC0 {
            let Some(&b1) = bytes.get(i + 1) else {
                return false;
            };
            if (b1 & 0xC0) != 0x80 {
                return false;
            }
            let unit = (u16::from(b0 & 0x1F) << 6) | u16::from(b1 & 0x3F);
            // Only U+0000 and U+0080..=U+07FF are valid 2-byte MUTF-8 sequences.
            if unit != 0 && unit < 0x0080 {
                return false;
            }
            i += 2;
        } else if (b0 & 0xF0) == 0xE0 {
            let (Some(&b1), Some(&b2)) = (bytes.get(i + 1), bytes.get(i + 2)) else {
                return false;
            };
            if (b1 & 0xC0) != 0x80 || (b2 & 0xC0) != 0x80 {
                return false;
            }
            let unit =
                (u16::from(b0 & 0x0F) << 12) | (u16::from(b1 & 0x3F) << 6) | u16::from(b2 & 0x3F);
            if unit < 0x0800 {
                return false;
            }
            i += 3;
        } else {
            // Standard 4-byte UTF-8 (0xF0..0xF7) and invalid lead/continuation bytes are not
            // valid Modified UTF-8.
            return false;
        }
    }
    true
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
    ffi_guard(null_mut(), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return null_mut();
        };
        if len < 0 {
            throw_java_error(env, JavaError::NegativeArraySizeException(len.to_string()));
            return null_mut();
        }
        let count = usize::try_from(len).unwrap_or(0);
        if count > 0 && unicode_chars.is_null() {
            throw_java_error(
                env,
                JavaError::NullPointerException(Some("NewString unicodeChars is null".to_string())),
            );
            return null_mut();
        }
        let units = if count == 0 {
            Vec::new()
        } else {
            let mut buf: Vec<u16> = Vec::new();
            if buf.try_reserve_exact(count).is_err() {
                throw_java_error(
                    env,
                    JavaError::OutOfMemoryError("Failed to allocate string buffer".to_string()),
                );
                return null_mut();
            }
            // SAFETY: Caller provides `count` readable `jchar` elements.
            let slice = unsafe { std::slice::from_raw_parts(unicode_chars, count) };
            buf.extend_from_slice(slice);
            buf
        };
        create_java_string_from_utf16(env, units)
    })
}

/// `GetStringLength(JNIEnv *env, jstring str)`.
pub(crate) unsafe extern "system" fn get_string_length(
    env: *mut JNIEnv,
    str_ref: jstring,
) -> jsize {
    ffi_guard(0, || {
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
    })
}

/// `GetStringChars(JNIEnv *env, jstring str, jboolean *isCopy)`.
///
/// Uses copy semantics (`*isCopy = JNI_TRUE`) for isolation across concurrent Java/native access.
pub(crate) unsafe extern "system" fn get_string_chars(
    env: *mut JNIEnv,
    str_ref: jstring,
    is_copy: *mut jboolean,
) -> *const jchar {
    ffi_guard(null(), || {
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
        if units.try_reserve_exact(1).is_err() {
            throw_java_error(
                env,
                JavaError::OutOfMemoryError("Failed to allocate GetStringChars copy".to_string()),
            );
            return null();
        }
        units.push(0);
        let storage = RawOwnedSlice::from_boxed_slice(units.into_boxed_slice());
        let ptr = storage.as_ptr();
        let addr = ptr.expose_provenance();
        env.runtime.active_strings.lock().insert(
            addr,
            ActiveStringBuffer::Utf16Copy {
                string: gc_obj,
                storage,
            },
        );
        if !is_copy.is_null() {
            // SAFETY: Caller provided a writable `isCopy` pointer.
            unsafe {
                *is_copy = JNI_TRUE;
            }
        }
        ptr
    })
}

/// `ReleaseStringChars(JNIEnv *env, jstring str, const jchar *chars)`.
pub(crate) unsafe extern "system" fn release_string_chars(
    env: *mut JNIEnv,
    _str_ref: jstring,
    chars: *const jchar,
) {
    ffi_guard((), || {
        if chars.is_null() {
            return;
        }
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return;
        };
        let addr = chars.addr();
        let mut map = env.runtime.active_strings.lock();
        if matches!(map.get(&addr), Some(ActiveStringBuffer::Utf16Copy { .. })) {
            map.remove(&addr);
        }
    });
}

/// `NewStringUTF(JNIEnv *env, const char *bytes)`.
pub(crate) unsafe extern "system" fn new_string_utf(
    env: *mut JNIEnv,
    bytes: *const c_char,
) -> jstring {
    ffi_guard(null_mut(), || {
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
    })
}

/// `GetStringUTFLength(JNIEnv *env, jstring str)`.
pub(crate) unsafe extern "system" fn get_string_utf_length(
    env: *mut JNIEnv,
    str_ref: jstring,
) -> jsize {
    ffi_guard(0, || {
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
    })
}

/// `GetStringUTFLengthAsLong(JNIEnv *env, jstring str)` (JNI 24 / Java 25).
pub(crate) unsafe extern "system" fn get_string_utf_length_as_long(
    env: *mut JNIEnv,
    str_ref: jstring,
) -> jlong {
    ffi_guard(0, || {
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
    })
}

/// `GetStringUTFChars(JNIEnv *env, jstring str, jboolean *isCopy)`.
pub(crate) unsafe extern "system" fn get_string_utf_chars(
    env: *mut JNIEnv,
    str_ref: jstring,
    is_copy: *mut jboolean,
) -> *const c_char {
    ffi_guard(null(), || {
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
        let Some(encoded) = try_encode_utf16_to_mutf8(&units, true) else {
            throw_java_error(
                env,
                JavaError::OutOfMemoryError(
                    "Failed to allocate GetStringUTFChars copy".to_string(),
                ),
            );
            return null();
        };
        let storage = RawOwnedSlice::from_boxed_slice(encoded.into_boxed_slice());
        let ptr = storage.as_ptr().cast::<c_char>();
        let addr = ptr.expose_provenance();
        env.runtime.active_strings.lock().insert(
            addr,
            ActiveStringBuffer::Mutf8Copy {
                string: gc_obj,
                storage,
            },
        );
        if !is_copy.is_null() {
            // SAFETY: Caller provided a writable `isCopy` pointer.
            unsafe {
                *is_copy = JNI_TRUE;
            }
        }
        ptr
    })
}

/// `ReleaseStringUTFChars(JNIEnv *env, jstring str, const char *utf)`.
pub(crate) unsafe extern "system" fn release_string_utf_chars(
    env: *mut JNIEnv,
    _str_ref: jstring,
    utf: *const c_char,
) {
    ffi_guard((), || {
        if utf.is_null() {
            return;
        }
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return;
        };
        let addr = utf.addr();
        let mut map = env.runtime.active_strings.lock();
        if matches!(map.get(&addr), Some(ActiveStringBuffer::Mutf8Copy { .. })) {
            map.remove(&addr);
        }
    });
}

/// `GetStringRegion(JNIEnv *env, jstring str, jsize start, jsize len, jchar *buf)`.
pub(crate) unsafe extern "system" fn get_string_region(
    env: *mut JNIEnv,
    str_ref: jstring,
    start: jsize,
    len: jsize,
    buf: *mut jchar,
) {
    ffi_guard((), || {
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
    });
}

/// `GetStringUTFRegion(JNIEnv *env, jstring str, jsize start, jsize len, char *buf)`.
pub(crate) unsafe extern "system" fn get_string_utf_region(
    env: *mut JNIEnv,
    str_ref: jstring,
    start: jsize,
    len: jsize,
    buf: *mut c_char,
) {
    ffi_guard((), || {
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
        let Some(encoded) = try_encode_utf16_to_mutf8(slice, true) else {
            throw_java_error(
                env,
                JavaError::OutOfMemoryError(
                    "Failed to allocate GetStringUTFRegion buffer".to_string(),
                ),
            );
            return;
        };
        // SAFETY: Caller guarantees `buf` is large enough for the MUTF-8 encoded slice + NUL byte.
        unsafe {
            std::ptr::copy_nonoverlapping(encoded.as_ptr(), buf.cast::<u8>(), encoded.len());
        }
    });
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
    ffi_guard(null(), || {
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
        if view.class().name() != "java/lang/String" {
            return null();
        }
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

        if let Some(ptr) = direct_ptr {
            env.critical_depth.fetch_add(1, Ordering::Relaxed);
            let addr = ptr.expose_provenance();
            let mut map = env.runtime.active_strings.lock();
            if let Some(ActiveStringBuffer::Pinned { pin_count, .. }) = map.get_mut(&addr) {
                *pin_count += 1;
            } else {
                map.insert(
                    addr,
                    ActiveStringBuffer::Pinned {
                        string: gc_obj,
                        backing_array: backing,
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
            return null();
        };
        if units.try_reserve_exact(1).is_err() {
            throw_java_error(
                env,
                JavaError::OutOfMemoryError(
                    "Failed to allocate GetStringCritical copy".to_string(),
                ),
            );
            return null();
        }
        units.push(0);
        let storage = RawOwnedSlice::from_boxed_slice(units.into_boxed_slice());
        let ptr = storage.as_ptr();
        let addr = ptr.expose_provenance();
        env.critical_depth.fetch_add(1, Ordering::Relaxed);
        env.runtime.active_strings.lock().insert(
            addr,
            ActiveStringBuffer::CriticalUtf16Copy {
                string: gc_obj,
                storage,
            },
        );
        if !is_copy.is_null() {
            // SAFETY: Caller provided a writable `isCopy` pointer.
            unsafe {
                *is_copy = JNI_TRUE;
            }
        }
        ptr
    })
}

/// `ReleaseStringCritical(JNIEnv *env, jstring string, const jchar *cstring)`.
pub(crate) unsafe extern "system" fn release_string_critical(
    env: *mut JNIEnv,
    _str_ref: jstring,
    cstring: *const jchar,
) {
    ffi_guard((), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return;
        };
        if cstring.is_null() {
            return;
        }
        let addr = cstring.addr();
        let mut map = env.runtime.active_strings.lock();
        let (was_critical, remove) = match map.get_mut(&addr) {
            Some(ActiveStringBuffer::Pinned { pin_count, .. }) => {
                *pin_count = pin_count.saturating_sub(1);
                (true, *pin_count == 0)
            }
            Some(ActiveStringBuffer::CriticalUtf16Copy { .. }) => (true, true),
            Some(ActiveStringBuffer::Utf16Copy { .. } | ActiveStringBuffer::Mutf8Copy { .. })
            | None => (false, false),
        };
        if remove {
            map.remove(&addr);
        }
        drop(map);
        if was_critical {
            let _ = env
                .critical_depth
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |d| {
                    Some(d.saturating_sub(1))
                });
        }
    });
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
        // Out-of-range 4-byte UTF-8 (> U+10FFFF) decodes to replacement char U+FFFD.
        assert_eq!(
            decode_mutf8_to_utf16(&[0xF4, 0x90, 0x80, 0x80]),
            vec![0xFFFD]
        );
    }

    #[test]
    fn is_valid_mutf8_validates_all_encodings_and_rejects_malformed() {
        assert!(is_valid_mutf8(b"Hello"));
        assert!(is_valid_mutf8(&[0xC0, 0x80])); // Valid MUTF-8 U+0000.
        assert!(is_valid_mutf8(&[0xC3, 0xA9])); // Valid 2-byte U+00E9.
        assert!(is_valid_mutf8(&[0xE2, 0x82, 0xAC])); // Valid 3-byte U+20AC.
        assert!(is_valid_mutf8(&[0xED, 0xA0, 0xBD, 0xED, 0xB8, 0x80])); // Valid 6-byte surrogate pair.

        assert!(!is_valid_mutf8(&[0x00])); // Raw NUL byte disallowed.
        assert!(!is_valid_mutf8(&[0xC0])); // Truncated 2-byte.
        assert!(!is_valid_mutf8(&[0xC0, 0x41])); // Non-continuation byte in 2-byte.
        assert!(!is_valid_mutf8(&[0xC0, 0x81])); // Overlong 2-byte for U+0001.
        assert!(!is_valid_mutf8(&[0xE0, 0x80])); // Truncated 3-byte.
        assert!(!is_valid_mutf8(&[0xE0, 0x41, 0x80])); // Bad first continuation in 3-byte.
        assert!(!is_valid_mutf8(&[0xE0, 0x80, 0x41])); // Bad second continuation in 3-byte.
        assert!(!is_valid_mutf8(&[0xE0, 0x80, 0x80])); // Overlong 3-byte (< 0x0800).
        assert!(!is_valid_mutf8(&[0xF0, 0x9F, 0x98, 0x80])); // Standard 4-byte UTF-8 invalid in MUTF-8.
    }

    #[tokio::test]
    async fn string_jni_null_env_and_edge_cases() -> crate::Result<()> {
        let vm = crate::VM::new(crate::ConfigurationBuilder::default().build()?).await?;
        let runtime = vm.jni_runtime().clone();
        let thread = vm.primordial_thread().await?;
        let guard = runtime.enter_native_call(thread);
        let env = guard.env_ptr();

        let sample_utf16: jchar = 65;
        let sample_utf8: c_char = 65;
        // SAFETY: Passing null `JNIEnv*` is guarded by `env_ref`.
        unsafe {
            assert!(new_string(null_mut(), &raw const sample_utf16, 1).is_null());
            assert_eq!(get_string_length(null_mut(), null_mut()), 0);
            assert!(get_string_chars(null_mut(), null_mut(), null_mut()).is_null());
            release_string_chars(null_mut(), null_mut(), &raw const sample_utf16);
            assert!(new_string_utf(null_mut(), &raw const sample_utf8).is_null());
            assert!(get_string_utf_chars(null_mut(), null_mut(), null_mut()).is_null());
            release_string_utf_chars(null_mut(), null_mut(), &raw const sample_utf8);
            get_string_region(null_mut(), null_mut(), 0, 0, null_mut());
            get_string_utf_region(null_mut(), null_mut(), 0, 0, null_mut());
            assert!(get_string_critical(null_mut(), null_mut(), null_mut()).is_null());
            release_string_critical(null_mut(), null_mut(), &raw const sample_utf16);
        }

        // Non-object (primitive array) passed to GetStringCritical returns null.
        let arr_val = Value::new_object(
            vm.garbage_collector(),
            ristretto_classloader::Reference::from(vec![1i32]),
        );
        let arr_ref = guard.env_box().new_local_ref(&arr_val);
        // SAFETY: `env` and `arr_ref` are valid within this native call guard.
        unsafe {
            assert!(get_string_critical(env, arr_ref, null_mut()).is_null());
            // Releasing an untracked non-critical pointer is a safe no-op.
            release_string_critical(env, null_mut(), &raw const sample_utf16);
            release_string_critical(env, null_mut(), null());
        }

        // Create a valid String and exercise GetStringChars + ReleaseStringCritical mismatch,
        // plus GetStringRegion / GetStringUTFRegion with null output buffer.
        let s = unsafe {
            // SAFETY: `env` and C-string literal are valid.
            new_string_utf(env, c"abc".as_ptr())
        };
        assert!(!s.is_null());
        let chars_ptr = unsafe {
            // SAFETY: `env` and `s` are valid.
            get_string_chars(env, s, null_mut())
        };
        assert!(!chars_ptr.is_null());
        // SAFETY: passing a non-critical `GetStringChars` pointer to `ReleaseStringCritical` is a no-op.
        unsafe {
            release_string_critical(env, s, chars_ptr);
            release_string_chars(env, s, chars_ptr);
            get_string_region(env, s, 0, 1, null_mut());
            get_string_utf_region(env, s, 0, 1, null_mut());
        }

        // UTF-16 (coder == 1) string with BMP 3-byte char (U+20AC) and supplementary surrogate
        // pair (U+1F600): exercises UTF-16 read, MUTF-8 encoding, regions, critical pin, and OOB.
        let utf16_units: [u16; 4] = [0x20AC, 0xD83D, 0xDE00, u16::from(b'Z')];
        // SAFETY: `env` and `utf16_units` are valid; negative len and null ptr are guarded.
        unsafe {
            assert!(new_string(env, null(), 2).is_null());
            assert!(new_string(env, utf16_units.as_ptr(), -1).is_null());
            assert!(guard.env_box().take_pending_exception().is_some());
            assert!(!new_string(env, null(), 0).is_null());

            let s16 = new_string(env, utf16_units.as_ptr(), 4);
            assert!(!s16.is_null());
            assert_eq!(get_string_length(env, s16), 4);
            assert!(get_string_utf_length(env, s16) >= 10);

            let mut is_copy: jboolean = 0;
            let p16 = get_string_chars(env, s16, &raw mut is_copy);
            assert!(!p16.is_null());
            release_string_chars(env, s16, p16);

            let mut is_utf_copy: jboolean = 0;
            let putf = get_string_utf_chars(env, s16, &raw mut is_utf_copy);
            assert!(!putf.is_null());
            release_string_utf_chars(env, s16, putf);

            // Valid & out-of-bounds `GetStringRegion` and `GetStringUTFRegion`.
            let mut reg16 = [0u16; 4];
            get_string_region(env, s16, 0, 4, reg16.as_mut_ptr());
            assert_eq!(reg16, utf16_units);
            get_string_region(env, s16, -1, 2, reg16.as_mut_ptr());
            assert!(guard.env_box().take_pending_exception().is_some());
            get_string_region(env, s16, 2, 5, reg16.as_mut_ptr());
            assert!(guard.env_box().take_pending_exception().is_some());

            let mut reg8: [c_char; 32] = [0; 32];
            get_string_utf_region(env, s16, 0, 4, reg8.as_mut_ptr());
            get_string_utf_region(env, s16, -1, 2, reg8.as_mut_ptr());
            assert!(guard.env_box().take_pending_exception().is_some());
            get_string_utf_region(env, s16, 2, 5, reg8.as_mut_ptr());
            assert!(guard.env_box().take_pending_exception().is_some());

            // Nested `GetStringCritical` on UTF-16 string (pinned direct) AND Latin-1 string (copy).
            let mut c1_copy: jboolean = 0;
            let c1 = get_string_critical(env, s16, &raw mut c1_copy);
            assert!(!c1.is_null());
            let c2 = get_string_critical(env, s16, &raw mut c1_copy);
            assert!(!c2.is_null());
            release_string_critical(env, s16, c2);
            release_string_critical(env, s16, c1);

            let mut latin1_copy: jboolean = 0;
            let latin1_ptr = get_string_critical(env, s, &raw mut latin1_copy);
            assert!(!latin1_ptr.is_null());
            release_string_critical(env, s, latin1_ptr);

            // Error cases on null / non-string objects.
            assert!(get_string_chars(env, null_mut(), null_mut()).is_null());
            assert!(get_string_utf_chars(env, null_mut(), null_mut()).is_null());
            assert!(get_string_critical(env, null_mut(), null_mut()).is_null());
            assert_eq!(get_string_length(env, arr_ref), 0);
            assert_eq!(get_string_utf_length(env, arr_ref), 0);
            assert!(get_string_chars(env, arr_ref, null_mut()).is_null());
            assert!(get_string_utf_chars(env, arr_ref, null_mut()).is_null());
        }

        drop(guard);
        Ok(())
    }
}
