//! JNI object and primitive array functions (`GetArrayLength`, `New*Array`, `Get/Set*ArrayElement`,
//! `Get/Release*ArrayElements`, `Get/Set*ArrayRegion`, and `Get/ReleasePrimitiveArrayCritical`).

#![expect(
    unsafe_code,
    reason = "C-ABI JNI array functions copy between flat Immix array storage and C pointers"
)]

use super::{
    env_ref, ffi_guard, resolve_jclass, run_async, set_error_as_exception, throw_java_error,
};
use crate::JavaError;
use crate::jni::state::{ActiveArrayBuffer, JniEnvBox, PrimitiveArrayKind, RawOwnedSlice};
use crate::jni::types::{
    JNI_ABORT, JNI_COMMIT, JNI_FALSE, JNI_TRUE, JNIEnv, jarray, jboolean, jbooleanArray, jbyte,
    jbyteArray, jchar, jcharArray, jclass, jdouble, jdoubleArray, jfloat, jfloatArray, jint,
    jintArray, jlong, jlongArray, jobject, jobjectArray, jshort, jshortArray, jsize,
};
use ristretto_classfile::BaseType;
use ristretto_classloader::{FlatReference, GcObject, Value};
use ristretto_types::{Assignable, method_resolution};
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::Arc;
use std::sync::atomic::Ordering;

fn array_element_count(gc_obj: &GcObject) -> Option<usize> {
    match gc_obj.as_reference().ok()? {
        FlatReference::BooleanArray(s) | FlatReference::ByteArray(s) => Some(s.len()),
        FlatReference::CharArray(s) => Some(s.len()),
        FlatReference::ShortArray(s) => Some(s.len()),
        FlatReference::IntArray(s) => Some(s.len()),
        FlatReference::LongArray(s) => Some(s.len()),
        FlatReference::FloatArray(s) => Some(s.len()),
        FlatReference::DoubleArray(s) => Some(s.len()),
        FlatReference::Array(arr) => Some(arr.len()),
        FlatReference::Object(_) => None,
    }
}

pub(crate) fn primitive_array_kind(gc_obj: &GcObject) -> Option<PrimitiveArrayKind> {
    match gc_obj.as_reference().ok()? {
        FlatReference::BooleanArray(_) => Some(PrimitiveArrayKind::Boolean),
        FlatReference::ByteArray(_) => Some(PrimitiveArrayKind::Byte),
        FlatReference::CharArray(_) => Some(PrimitiveArrayKind::Char),
        FlatReference::ShortArray(_) => Some(PrimitiveArrayKind::Short),
        FlatReference::IntArray(_) => Some(PrimitiveArrayKind::Int),
        FlatReference::LongArray(_) => Some(PrimitiveArrayKind::Long),
        FlatReference::FloatArray(_) => Some(PrimitiveArrayKind::Float),
        FlatReference::DoubleArray(_) => Some(PrimitiveArrayKind::Double),
        FlatReference::Array(_) | FlatReference::Object(_) => None,
    }
}

/// `GetArrayLength(JNIEnv *env, jarray array)`.
pub(crate) unsafe extern "system" fn get_array_length(env: *mut JNIEnv, array: jarray) -> jsize {
    ffi_guard(0, || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return 0;
        };
        let Some(gc_obj) = env.resolve_object(array) else {
            return 0;
        };
        array_element_count(&gc_obj)
            .and_then(|n| jsize::try_from(n).ok())
            .unwrap_or(0)
    })
}

/// `NewObjectArray(JNIEnv *env, jsize len, jclass elementClass, jobject initialElement)`.
pub(crate) unsafe extern "system" fn new_object_array(
    env: *mut JNIEnv,
    len: jsize,
    element_class: jclass,
    initial_element: jobject,
) -> jobjectArray {
    ffi_guard(null_mut(), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return null_mut();
        };
        if len < 0 {
            throw_java_error(env, JavaError::NegativeArraySizeException(len.to_string()));
            return null_mut();
        }
        let Some(elem_cls) = resolve_jclass(env, element_class, false) else {
            return null_mut();
        };
        if elem_cls.is_primitive() {
            throw_java_error(
                env,
                JavaError::IllegalArgumentException(format!(
                    "NewObjectArray element class cannot be primitive: {}",
                    elem_cls.name()
                )),
            );
            return null_mut();
        }
        if elem_cls.name().bytes().take_while(|&b| b == b'[').count() >= 255 {
            throw_java_error(
                env,
                JavaError::IllegalArgumentException(
                    "Array dimensions exceed maximum of 255".to_string(),
                ),
            );
            return null_mut();
        }
        let count = usize::try_from(len).unwrap_or(0);
        let init_val = env.resolve_value(initial_element);
        let Some(vm) = env.vm() else {
            return null_mut();
        };
        let gc = vm.garbage_collector().clone();
        let thread = Arc::clone(&env.thread);
        let result = run_async(env, async move {
            if count > 0 && !init_val.is_null() {
                let val_cls = method_resolution::receiver_class(&*thread, &init_val).await?;
                if !elem_cls.is_assignable_from(&*thread, &val_cls).await? {
                    return Err(JavaError::ArrayStoreException(val_cls.name().to_string()).into());
                }
            }
            let array_class = thread.array_class(&elem_cls, 1).await?;
            let array_val = Value::try_new_reference_array_async(&gc, &array_class, count).await?;
            if !init_val.is_null()
                && count > 0
                && let Value::Object(Some(arr_gc)) = &array_val
                && let Ok(FlatReference::Array(arr)) = arr_gc.as_reference()
            {
                for idx in 0..count {
                    arr.set(idx, init_val.clone())?;
                }
            }
            Ok::<Value, crate::Error>(array_val)
        });
        match result {
            Ok(val) => env.new_local_ref(&val),
            Err(error) => {
                set_error_as_exception(env, error);
                null_mut()
            }
        }
    })
}

/// `GetObjectArrayElement(JNIEnv *env, jobjectArray array, jsize index)`.
pub(crate) unsafe extern "system" fn get_object_array_element(
    env: *mut JNIEnv,
    array: jobjectArray,
    index: jsize,
) -> jobject {
    ffi_guard(null_mut(), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return null_mut();
        };
        let Some(gc_obj) = env.resolve_object(array) else {
            throw_java_error(env, JavaError::NullPointerException(None));
            return null_mut();
        };
        let Ok(FlatReference::Array(arr)) = gc_obj.as_reference() else {
            return null_mut();
        };
        let Ok(idx) = usize::try_from(index) else {
            throw_java_error(
                env,
                JavaError::ArrayIndexOutOfBoundsException {
                    index,
                    length: arr.len(),
                },
            );
            return null_mut();
        };
        let Some(val) = arr.get(idx) else {
            throw_java_error(
                env,
                JavaError::ArrayIndexOutOfBoundsException {
                    index,
                    length: arr.len(),
                },
            );
            return null_mut();
        };
        env.new_local_ref(&val)
    })
}

/// `SetObjectArrayElement(JNIEnv *env, jobjectArray array, jsize index, jobject val)`.
pub(crate) unsafe extern "system" fn set_object_array_element(
    env: *mut JNIEnv,
    array: jobjectArray,
    index: jsize,
    val: jobject,
) {
    ffi_guard((), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return;
        };
        let Some(gc_obj) = env.resolve_object(array) else {
            throw_java_error(env, JavaError::NullPointerException(None));
            return;
        };
        let Ok(FlatReference::Array(arr)) = gc_obj.as_reference() else {
            return;
        };
        let Ok(idx) = usize::try_from(index) else {
            throw_java_error(
                env,
                JavaError::ArrayIndexOutOfBoundsException {
                    index,
                    length: arr.len(),
                },
            );
            return;
        };
        if idx >= arr.len() {
            throw_java_error(
                env,
                JavaError::ArrayIndexOutOfBoundsException {
                    index,
                    length: arr.len(),
                },
            );
            return;
        }
        let value = env.resolve_value(val);
        if !value.is_null() {
            // Validate component assignability via the array's defining loader (without running
            // `<clinit>` on the component class) -> `ArrayStoreException` per JNI spec.
            let arr_class = Arc::clone(&arr.class);
            let thread = Arc::clone(&env.thread);
            let val_clone = value.clone();
            let check = run_async(env, async move {
                let component_cls = thread.array_component_class(&arr_class).await?;
                let val_cls = method_resolution::receiver_class(&*thread, &val_clone).await?;
                let ok = component_cls.is_assignable_from(&*thread, &val_cls).await?;
                Ok::<(bool, String), crate::Error>((ok, val_cls.name().to_string()))
            });
            match check {
                Ok((true, _)) => {}
                Ok((false, actual)) => {
                    throw_java_error(env, JavaError::ArrayStoreException(actual));
                    return;
                }
                Err(error) => {
                    set_error_as_exception(env, error);
                    return;
                }
            }
        }
        if let Err(error) = arr.set(idx, value) {
            set_error_as_exception(env, error.into());
        }
    });
}

fn new_primitive_array(env: &JniEnvBox, len: jsize, kind: PrimitiveArrayKind) -> jarray {
    if len < 0 {
        throw_java_error(env, JavaError::NegativeArraySizeException(len.to_string()));
        return null_mut();
    }
    let count = usize::try_from(len).unwrap_or(0);
    let Some(vm) = env.vm() else {
        return null_mut();
    };
    let gc = vm.garbage_collector().clone();
    let base_type = match kind {
        PrimitiveArrayKind::Boolean => BaseType::Boolean,
        PrimitiveArrayKind::Byte => BaseType::Byte,
        PrimitiveArrayKind::Char => BaseType::Char,
        PrimitiveArrayKind::Short => BaseType::Short,
        PrimitiveArrayKind::Int => BaseType::Int,
        PrimitiveArrayKind::Long => BaseType::Long,
        PrimitiveArrayKind::Float => BaseType::Float,
        PrimitiveArrayKind::Double => BaseType::Double,
    };
    match run_async(env, async move {
        Value::try_new_primitive_array_async(&gc, &base_type, count).await
    }) {
        Ok(val) => env.new_local_ref(&val),
        Err(error) => {
            set_error_as_exception(env, error.into());
            null_mut()
        }
    }
}

/// Allocates an 8-byte-aligned copy buffer for `Get<Type>ArrayElements`, always setting
/// `*isCopy = JNI_TRUE` so `JNI_ABORT` strictly discards uncommitted edits.
fn get_array_elements_copy(
    env: &JniEnvBox,
    array: jarray,
    expected_kind: PrimitiveArrayKind,
    is_copy: *mut jboolean,
) -> *mut c_void {
    let Some(gc_obj) = env.resolve_object(array) else {
        return null_mut();
    };
    if primitive_array_kind(&gc_obj) != Some(expected_kind) {
        return null_mut();
    }
    let Ok((_, byte_len)) = gc_obj.primitive_array_raw_bytes() else {
        return null_mut();
    };
    let word_len = byte_len.div_ceil(8).max(1);
    let mut vec_buf: Vec<u64> = Vec::new();
    if vec_buf.try_reserve_exact(word_len).is_err() {
        throw_java_error(
            env,
            JavaError::OutOfMemoryError("Failed to allocate JNI array elements copy".to_string()),
        );
        return null_mut();
    }
    vec_buf.resize(word_len, 0u64);
    let storage = RawOwnedSlice::from_boxed_slice(vec_buf.into_boxed_slice());
    let ptr = storage.as_mut_ptr().cast::<c_void>();
    if byte_len > 0 {
        // SAFETY: `storage` holds at least `byte_len` writable bytes disjoint from Immix, and
        // `atomic_read_primitive_bytes` uses element-width `Ordering::Relaxed` atomics (no `&[u8]`
        // aliasing or data-race UB with concurrent Java/JNI mutators).
        if unsafe { gc_obj.atomic_read_primitive_bytes(0, ptr.cast::<u8>(), byte_len) }.is_err() {
            return null_mut();
        }
    }
    let addr = ptr.expose_provenance();
    env.runtime.active_arrays.lock().insert(
        addr,
        ActiveArrayBuffer::Copy {
            array: gc_obj,
            kind: expected_kind,
            storage,
            byte_len,
        },
    );
    if !is_copy.is_null() {
        // SAFETY: Caller supplied writable `isCopy` pointer.
        unsafe {
            *is_copy = JNI_TRUE;
        }
    }
    ptr
}

/// Releases or commits a buffer returned by `Get<Type>ArrayElements`.
fn release_array_elements_copy(
    env: &JniEnvBox,
    expected_kind: PrimitiveArrayKind,
    elems: *mut c_void,
    mode: jint,
) {
    if elems.is_null() {
        return;
    }
    let addr = elems.addr();
    let mut map = env.runtime.active_arrays.lock();
    let should_commit = mode == 0 || mode == JNI_COMMIT;
    let should_free = mode == 0 || mode == JNI_ABORT;
    let matches_copy = matches!(
        map.get(&addr),
        Some(ActiveArrayBuffer::Copy { kind, .. }) if *kind == expected_kind
    );
    if !matches_copy {
        return;
    }
    if should_commit
        && let Some(ActiveArrayBuffer::Copy {
            array,
            kind,
            storage,
            byte_len,
        }) = map.get(&addr)
        && let Ok((_, dst_len)) = array.primitive_array_raw_bytes()
    {
        let copy_len = (*byte_len).min(dst_len);
        if copy_len > 0 {
            let src_ptr = storage.as_ptr().cast::<u8>();
            // SAFETY: `src_ptr` is valid for `copy_len` readable bytes disjoint from Immix, and
            // `atomic_write_primitive_bytes` uses element-width `Ordering::Relaxed` atomics with
            // boolean normalization when `kind == Boolean`.
            let _ = unsafe {
                array.atomic_write_primitive_bytes(
                    0,
                    src_ptr,
                    copy_len,
                    *kind == PrimitiveArrayKind::Boolean,
                )
            };
        }
    }
    if should_free {
        map.remove(&addr);
    }
}

fn get_array_region_bytes(
    env: &JniEnvBox,
    array: jarray,
    kind: PrimitiveArrayKind,
    start: jsize,
    len: jsize,
    buf: *mut u8,
) {
    let Some(gc_obj) = env.resolve_object(array) else {
        throw_java_error(env, JavaError::NullPointerException(None));
        return;
    };
    if primitive_array_kind(&gc_obj) != Some(kind) {
        return;
    }
    let elem_size = kind.element_size();
    let Ok((_, total_bytes)) = gc_obj.primitive_array_raw_bytes() else {
        return;
    };
    let total_elems = total_bytes / elem_size;
    let Ok(start_u) = usize::try_from(start) else {
        throw_java_error(
            env,
            JavaError::ArrayIndexOutOfBoundsException {
                index: start,
                length: total_elems,
            },
        );
        return;
    };
    let Ok(len_u) = usize::try_from(len) else {
        throw_java_error(
            env,
            JavaError::ArrayIndexOutOfBoundsException {
                index: len,
                length: total_elems,
            },
        );
        return;
    };
    let Some(end_u) = start_u.checked_add(len_u).filter(|&e| e <= total_elems) else {
        throw_java_error(
            env,
            JavaError::ArrayIndexOutOfBoundsException {
                index: start.saturating_add(len),
                length: total_elems,
            },
        );
        return;
    };
    if len_u == 0 || buf.is_null() {
        return;
    }
    let byte_start = start_u * elem_size;
    let byte_len = (end_u - start_u) * elem_size;
    // SAFETY: Caller supplies a writable buffer of at least `byte_len` bytes disjoint from Immix;
    // `atomic_read_primitive_bytes` avoids `&[u8]` aliasing and non-atomic data races.
    let _ = unsafe { gc_obj.atomic_read_primitive_bytes(byte_start, buf, byte_len) };
}

fn set_array_region_bytes(
    env: &JniEnvBox,
    array: jarray,
    kind: PrimitiveArrayKind,
    start: jsize,
    len: jsize,
    buf: *const u8,
) {
    let Some(gc_obj) = env.resolve_object(array) else {
        throw_java_error(env, JavaError::NullPointerException(None));
        return;
    };
    if primitive_array_kind(&gc_obj) != Some(kind) {
        return;
    }
    let elem_size = kind.element_size();
    let Ok((_, dst_total_bytes)) = gc_obj.primitive_array_raw_bytes() else {
        return;
    };
    let total_elems = dst_total_bytes / elem_size;
    let Ok(start_u) = usize::try_from(start) else {
        throw_java_error(
            env,
            JavaError::ArrayIndexOutOfBoundsException {
                index: start,
                length: total_elems,
            },
        );
        return;
    };
    let Ok(len_u) = usize::try_from(len) else {
        throw_java_error(
            env,
            JavaError::ArrayIndexOutOfBoundsException {
                index: len,
                length: total_elems,
            },
        );
        return;
    };
    let Some(end_u) = start_u.checked_add(len_u).filter(|&e| e <= total_elems) else {
        throw_java_error(
            env,
            JavaError::ArrayIndexOutOfBoundsException {
                index: start.saturating_add(len),
                length: total_elems,
            },
        );
        return;
    };
    if len_u == 0 || buf.is_null() {
        return;
    }
    let byte_start = start_u * elem_size;
    let byte_len = (end_u - start_u) * elem_size;
    // SAFETY: Caller supplies `byte_len` readable bytes at `buf` disjoint from Immix;
    // `atomic_write_primitive_bytes` uses element-width `Ordering::Relaxed` atomics with boolean
    // normalization when `kind == Boolean`.
    let _ = unsafe {
        gc_obj.atomic_write_primitive_bytes(
            byte_start,
            buf,
            byte_len,
            kind == PrimitiveArrayKind::Boolean,
        )
    };
}

macro_rules! define_primitive_array_ops {
    (
        $kind:ident,
        $arr_ty:ty,
        $elem_ty:ty,
        $new_fn:ident,
        $get_elems_fn:ident,
        $rel_elems_fn:ident,
        $get_region_fn:ident,
        $set_region_fn:ident
    ) => {
        pub(crate) unsafe extern "system" fn $new_fn(env: *mut JNIEnv, len: jsize) -> $arr_ty {
            ffi_guard(null_mut(), || {
                // SAFETY: `env` is a JNIEnv* passed by native code.
                let Some(env) = (unsafe { env_ref(env) }) else {
                    return null_mut();
                };
                new_primitive_array(env, len, PrimitiveArrayKind::$kind)
            })
        }

        pub(crate) unsafe extern "system" fn $get_elems_fn(
            env: *mut JNIEnv,
            array: $arr_ty,
            is_copy: *mut jboolean,
        ) -> *mut $elem_ty {
            ffi_guard(null_mut(), || {
                // SAFETY: `env` is a JNIEnv* passed by native code.
                let Some(env) = (unsafe { env_ref(env) }) else {
                    return null_mut();
                };
                get_array_elements_copy(env, array, PrimitiveArrayKind::$kind, is_copy)
                    .cast::<$elem_ty>()
            })
        }

        pub(crate) unsafe extern "system" fn $rel_elems_fn(
            env: *mut JNIEnv,
            _array: $arr_ty,
            elems: *mut $elem_ty,
            mode: jint,
        ) {
            ffi_guard((), || {
                // SAFETY: `env` is a JNIEnv* passed by native code.
                let Some(env) = (unsafe { env_ref(env) }) else {
                    return;
                };
                release_array_elements_copy(
                    env,
                    PrimitiveArrayKind::$kind,
                    elems.cast::<c_void>(),
                    mode,
                );
            });
        }

        pub(crate) unsafe extern "system" fn $get_region_fn(
            env: *mut JNIEnv,
            array: $arr_ty,
            start: jsize,
            len: jsize,
            buf: *mut $elem_ty,
        ) {
            ffi_guard((), || {
                // SAFETY: `env` is a JNIEnv* passed by native code.
                let Some(env) = (unsafe { env_ref(env) }) else {
                    return;
                };
                get_array_region_bytes(
                    env,
                    array,
                    PrimitiveArrayKind::$kind,
                    start,
                    len,
                    buf.cast::<u8>(),
                );
            });
        }

        pub(crate) unsafe extern "system" fn $set_region_fn(
            env: *mut JNIEnv,
            array: $arr_ty,
            start: jsize,
            len: jsize,
            buf: *const $elem_ty,
        ) {
            ffi_guard((), || {
                // SAFETY: `env` is a JNIEnv* passed by native code.
                let Some(env) = (unsafe { env_ref(env) }) else {
                    return;
                };
                set_array_region_bytes(
                    env,
                    array,
                    PrimitiveArrayKind::$kind,
                    start,
                    len,
                    buf.cast::<u8>(),
                );
            });
        }
    };
}

define_primitive_array_ops!(
    Boolean,
    jbooleanArray,
    jboolean,
    new_boolean_array,
    get_boolean_array_elements,
    release_boolean_array_elements,
    get_boolean_array_region,
    set_boolean_array_region
);
define_primitive_array_ops!(
    Byte,
    jbyteArray,
    jbyte,
    new_byte_array,
    get_byte_array_elements,
    release_byte_array_elements,
    get_byte_array_region,
    set_byte_array_region
);
define_primitive_array_ops!(
    Char,
    jcharArray,
    jchar,
    new_char_array,
    get_char_array_elements,
    release_char_array_elements,
    get_char_array_region,
    set_char_array_region
);
define_primitive_array_ops!(
    Short,
    jshortArray,
    jshort,
    new_short_array,
    get_short_array_elements,
    release_short_array_elements,
    get_short_array_region,
    set_short_array_region
);
define_primitive_array_ops!(
    Int,
    jintArray,
    jint,
    new_int_array,
    get_int_array_elements,
    release_int_array_elements,
    get_int_array_region,
    set_int_array_region
);
define_primitive_array_ops!(
    Long,
    jlongArray,
    jlong,
    new_long_array,
    get_long_array_elements,
    release_long_array_elements,
    get_long_array_region,
    set_long_array_region
);
define_primitive_array_ops!(
    Float,
    jfloatArray,
    jfloat,
    new_float_array,
    get_float_array_elements,
    release_float_array_elements,
    get_float_array_region,
    set_float_array_region
);
define_primitive_array_ops!(
    Double,
    jdoubleArray,
    jdouble,
    new_double_array,
    get_double_array_elements,
    release_double_array_elements,
    get_double_array_region,
    set_double_array_region
);

/// `GetPrimitiveArrayCritical(JNIEnv *env, jarray array, jboolean *isCopy)`.
///
/// Pins the non-moving flat Immix primitive array in place and returns a direct zero-copy pointer
/// (`*isCopy = JNI_FALSE`).
pub(crate) unsafe extern "system" fn get_primitive_array_critical(
    env: *mut JNIEnv,
    array: jarray,
    is_copy: *mut jboolean,
) -> *mut c_void {
    ffi_guard(null_mut(), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return null_mut();
        };
        let Some(gc_obj) = env.resolve_object(array) else {
            return null_mut();
        };
        let Some(kind) = primitive_array_kind(&gc_obj) else {
            return null_mut();
        };
        // Obtain raw payload pointer directly without creating an aliasing `&mut [u8]` reference.
        let Ok((raw_ptr, _)) = gc_obj.primitive_array_raw_bytes() else {
            return null_mut();
        };
        let ptr = raw_ptr.cast::<c_void>();
        let addr = ptr.expose_provenance();
        env.critical_depth.fetch_add(1, Ordering::Relaxed);
        {
            let mut map = env.runtime.active_arrays.lock();
            if let Some(ActiveArrayBuffer::Pinned { pin_count, .. }) = map.get_mut(&addr) {
                *pin_count += 1;
            } else {
                map.insert(
                    addr,
                    ActiveArrayBuffer::Pinned {
                        array: gc_obj,
                        kind,
                        pin_count: 1,
                    },
                );
            }
        }
        if !is_copy.is_null() {
            // SAFETY: Caller supplied writable `isCopy` pointer.
            unsafe {
                *is_copy = JNI_FALSE;
            }
        }
        ptr
    })
}

/// `ReleasePrimitiveArrayCritical(JNIEnv *env, jarray array, void *carray, jint mode)`.
pub(crate) unsafe extern "system" fn release_primitive_array_critical(
    env: *mut JNIEnv,
    _array: jarray,
    carray: *mut c_void,
    mode: jint,
) {
    ffi_guard((), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return;
        };
        if carray.is_null() || mode == JNI_COMMIT {
            return;
        }
        let addr = carray.addr();
        let mut map = env.runtime.active_arrays.lock();
        let (was_critical, remove) = match map.get_mut(&addr) {
            Some(ActiveArrayBuffer::Pinned { pin_count, .. }) => {
                *pin_count = pin_count.saturating_sub(1);
                (true, *pin_count == 0)
            }
            Some(ActiveArrayBuffer::Copy { .. }) | None => (false, false),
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
    use crate::{ConfigurationBuilder, VM};
    use ristretto_types::JavaObject as _;

    #[tokio::test]
    async fn object_array_dimension_limit_and_store_type_errors() -> crate::Result<()> {
        let vm = VM::new(ConfigurationBuilder::default().build()?).await?;
        let runtime = vm.jni_runtime().clone();
        let thread = vm.primordial_thread().await?;

        let str_cls = thread.class("java/lang/String").await?;
        let str_cls_obj = str_cls.to_object(&*thread).await?;
        // Build a 255-dim array class iteratively so each `to_object` call has recursion depth 1.
        let mut deep_cls = thread.class("java/lang/Object").await?;
        for _ in 0..255 {
            deep_cls = thread.array_class(&deep_cls, 1).await?;
            let _ = deep_cls.to_object(&*thread).await?;
        }
        let deep_cls_obj = deep_cls.to_object(&*thread).await?;
        let int_obj = thread
            .object("java/lang/Integer", "I", &[Value::Int(7)])
            .await?;

        let guard = runtime.enter_native_call(thread);
        let env_box = guard.env_box();
        let env = guard.env_ptr();
        let str_cls_ref = env_box.new_local_ref(&str_cls_obj);
        let deep_cls_ref = env_box.new_local_ref(&deep_cls_obj);
        let int_ref = env_box.new_local_ref(&int_obj);

        // SAFETY: `env` and local refs are valid within this guard.
        unsafe {
            // 255-dim element class rejects creating a 256-dim array.
            assert!(new_object_array(env, 1, deep_cls_ref, null_mut()).is_null());
            assert!(env_box.take_pending_exception().is_some());

            // Incompatible initial element throws ArrayStoreException.
            assert!(new_object_array(env, 1, str_cls_ref, int_ref).is_null());
            assert!(env_box.take_pending_exception().is_some());

            // Valid array followed by incompatible SetObjectArrayElement throws ArrayStoreException.
            let arr = new_object_array(env, 1, str_cls_ref, null_mut());
            assert!(!arr.is_null());
            set_object_array_element(env, arr, 0, int_ref);
            assert!(env_box.take_pending_exception().is_some());

            // GetPrimitiveArrayCritical on non-primitive object array returns null.
            assert!(get_primitive_array_critical(env, arr, null_mut()).is_null());

            // ReleasePrimitiveArrayCritical on unknown pointer is a safe no-op.
            let mut dummy: u8 = 0;
            release_primitive_array_critical(env, arr, (&raw mut dummy).cast(), 0);
        }

        drop(guard);
        Ok(())
    }
}
