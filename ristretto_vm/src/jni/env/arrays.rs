//! JNI object and primitive array functions (`GetArrayLength`, `New*Array`, `Get/Set*ArrayElement`,
//! `Get/Release*ArrayElements`, `Get/Set*ArrayRegion`, and `Get/ReleasePrimitiveArrayCritical`).

#![expect(
    unsafe_code,
    reason = "C-ABI JNI array functions copy between flat Immix array storage and C pointers"
)]

use super::{env_ref, resolve_jclass, run_async, set_error_as_exception, throw_java_error};
use crate::JavaError;
use crate::jni::state::{ActiveArrayBuffer, JniEnvBox, PrimitiveArrayKind};
use crate::jni::types::{
    JNI_ABORT, JNI_COMMIT, JNI_FALSE, JNI_TRUE, JNIEnv, jarray, jboolean, jbooleanArray, jbyte,
    jbyteArray, jchar, jcharArray, jclass, jdouble, jdoubleArray, jfloat, jfloatArray, jint,
    jintArray, jlong, jlongArray, jobject, jobjectArray, jshort, jshortArray, jsize,
};
use ristretto_classloader::{FlatReference, GcObject, Reference, Value};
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

fn primitive_array_kind(gc_obj: &GcObject) -> Option<PrimitiveArrayKind> {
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
}

/// `NewObjectArray(JNIEnv *env, jsize len, jclass elementClass, jobject initialElement)`.
pub(crate) unsafe extern "system" fn new_object_array(
    env: *mut JNIEnv,
    len: jsize,
    element_class: jclass,
    initial_element: jobject,
) -> jobjectArray {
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
    let count = usize::try_from(len).unwrap_or(0);
    let init_val = env.resolve_value(initial_element);
    let array_class_name = if elem_cls.is_array() {
        format!("[{}", elem_cls.name())
    } else {
        format!("[L{};", elem_cls.name())
    };
    let Some(vm) = env.vm() else {
        return null_mut();
    };
    let gc = vm.garbage_collector().clone();
    let thread = Arc::clone(&env.thread);
    let result = run_async(env, async move {
        let array_class = thread.class(&array_class_name).await?;
        let elements = vec![init_val; count];
        let reference = Reference::try_from((array_class, elements))?;
        Ok::<Value, crate::Error>(Value::try_new_object_async(&gc, reference).await?)
    });
    match result {
        Ok(val) => env.new_local_ref(&val),
        Err(error) => {
            set_error_as_exception(env, error);
            null_mut()
        }
    }
}

/// `GetObjectArrayElement(JNIEnv *env, jobjectArray array, jsize index)`.
pub(crate) unsafe extern "system" fn get_object_array_element(
    env: *mut JNIEnv,
    array: jobjectArray,
    index: jsize,
) -> jobject {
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
}

/// `SetObjectArrayElement(JNIEnv *env, jobjectArray array, jsize index, jobject val)`.
pub(crate) unsafe extern "system" fn set_object_array_element(
    env: *mut JNIEnv,
    array: jobjectArray,
    index: jsize,
    val: jobject,
) {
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
        // Validate component assignability -> `ArrayStoreException` per JNI spec.
        let component_name = arr.class.array_component_type().to_string();
        let thread = Arc::clone(&env.thread);
        let val_clone = value.clone();
        let check = run_async(env, async move {
            let component_cls = thread.class(&component_name).await?;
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
    let reference = match kind {
        PrimitiveArrayKind::Boolean => Reference::BooleanArray(vec![0i8; count]),
        PrimitiveArrayKind::Byte => Reference::ByteArray(vec![0i8; count]),
        PrimitiveArrayKind::Char => Reference::CharArray(vec![0u16; count]),
        PrimitiveArrayKind::Short => Reference::ShortArray(vec![0i16; count]),
        PrimitiveArrayKind::Int => Reference::IntArray(vec![0i32; count]),
        PrimitiveArrayKind::Long => Reference::LongArray(vec![0i64; count]),
        PrimitiveArrayKind::Float => Reference::FloatArray(vec![0.0f32; count]),
        PrimitiveArrayKind::Double => Reference::DoubleArray(vec![0.0f64; count]),
    };
    match run_async(env, async move {
        Value::try_new_object_async(&gc, reference).await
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
    let Ok(bytes_view) = gc_obj.as_bytes_mut() else {
        return null_mut();
    };
    let byte_len = bytes_view.len();
    let word_len = byte_len.div_ceil(8).max(1);
    let mut storage = vec![0u64; word_len].into_boxed_slice();
    if byte_len > 0 {
        // SAFETY: `storage` holds at least `byte_len` writable bytes and does not overlap Immix.
        unsafe {
            std::ptr::copy_nonoverlapping(
                bytes_view.as_ptr(),
                storage.as_mut_ptr().cast::<u8>(),
                byte_len,
            );
        }
    }
    let ptr = storage.as_mut_ptr().cast::<c_void>();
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
fn release_array_elements_copy(env: &JniEnvBox, elems: *mut c_void, mode: jint) {
    if elems.is_null() {
        return;
    }
    let addr = elems.addr();
    let mut map = env.runtime.active_arrays.lock();
    let should_commit = mode == 0 || mode == JNI_COMMIT;
    let should_free = mode == 0 || mode == JNI_ABORT;
    if should_commit
        && let Some(ActiveArrayBuffer::Copy {
            array,
            kind,
            storage,
            byte_len,
        }) = map.get(&addr)
        && let Ok(mut dst) = array.as_bytes_mut()
    {
        let copy_len = (*byte_len).min(dst.len());
        if copy_len > 0 {
            let src_ptr = storage.as_ptr().cast::<u8>();
            // SAFETY: `src_ptr` holds `copy_len` readable bytes from `storage`, disjoint from `dst`.
            let src_slice = unsafe { std::slice::from_raw_parts(src_ptr, copy_len) };
            if let Some(dst_slice) = dst.get_mut(..copy_len) {
                if *kind == PrimitiveArrayKind::Boolean {
                    // Normalize JNI boolean bytes to 0 or 1.
                    for (d, &s) in dst_slice.iter_mut().zip(src_slice.iter()) {
                        *d = u8::from(s != 0);
                    }
                } else {
                    dst_slice.copy_from_slice(src_slice);
                }
            }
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
    let elem_size = kind.element_size();
    let Ok(bytes) = gc_obj.as_bytes_mut() else {
        return;
    };
    let total_elems = bytes.len() / elem_size;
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
    if let Some(src_slice) = bytes.get(byte_start..byte_start + byte_len) {
        // SAFETY: Caller supplies a writable buffer of at least `byte_len` bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(src_slice.as_ptr(), buf, byte_len);
        }
    }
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
    let elem_size = kind.element_size();
    let Ok(mut bytes) = gc_obj.as_bytes_mut() else {
        return;
    };
    let total_elems = bytes.len() / elem_size;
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
    // SAFETY: Caller supplies a readable buffer of at least `byte_len` bytes.
    let src = unsafe { std::slice::from_raw_parts(buf, byte_len) };
    if let Some(dst_slice) = bytes.get_mut(byte_start..byte_start + byte_len) {
        if kind == PrimitiveArrayKind::Boolean {
            for (d, &s) in dst_slice.iter_mut().zip(src.iter()) {
                *d = u8::from(s != 0);
            }
        } else {
            dst_slice.copy_from_slice(src);
        }
    }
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
            // SAFETY: `env` is a JNIEnv* passed by native code.
            let Some(env) = (unsafe { env_ref(env) }) else {
                return null_mut();
            };
            new_primitive_array(env, len, PrimitiveArrayKind::$kind)
        }

        pub(crate) unsafe extern "system" fn $get_elems_fn(
            env: *mut JNIEnv,
            array: $arr_ty,
            is_copy: *mut jboolean,
        ) -> *mut $elem_ty {
            // SAFETY: `env` is a JNIEnv* passed by native code.
            let Some(env) = (unsafe { env_ref(env) }) else {
                return null_mut();
            };
            get_array_elements_copy(env, array, PrimitiveArrayKind::$kind, is_copy)
                .cast::<$elem_ty>()
        }

        pub(crate) unsafe extern "system" fn $rel_elems_fn(
            env: *mut JNIEnv,
            _array: $arr_ty,
            elems: *mut $elem_ty,
            mode: jint,
        ) {
            // SAFETY: `env` is a JNIEnv* passed by native code.
            let Some(env) = (unsafe { env_ref(env) }) else {
                return;
            };
            release_array_elements_copy(env, elems.cast::<c_void>(), mode);
        }

        pub(crate) unsafe extern "system" fn $get_region_fn(
            env: *mut JNIEnv,
            array: $arr_ty,
            start: jsize,
            len: jsize,
            buf: *mut $elem_ty,
        ) {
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
        }

        pub(crate) unsafe extern "system" fn $set_region_fn(
            env: *mut JNIEnv,
            array: $arr_ty,
            start: jsize,
            len: jsize,
            buf: *const $elem_ty,
        ) {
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
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return null_mut();
    };
    let Some(gc_obj) = env.resolve_object(array) else {
        return null_mut();
    };
    if primitive_array_kind(&gc_obj).is_none() {
        return null_mut();
    }
    let ptr = {
        let Ok(mut bytes) = gc_obj.as_bytes_mut() else {
            return null_mut();
        };
        bytes.as_mut_ptr().cast::<c_void>()
    };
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
                    _array: gc_obj,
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
}

/// `ReleasePrimitiveArrayCritical(JNIEnv *env, jarray array, void *carray, jint mode)`.
pub(crate) unsafe extern "system" fn release_primitive_array_critical(
    env: *mut JNIEnv,
    _array: jarray,
    carray: *mut c_void,
    mode: jint,
) {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return;
    };
    if mode != JNI_COMMIT {
        let _ = env
            .critical_depth
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |d| {
                Some(d.saturating_sub(1))
            });
    }
    if carray.is_null() || mode == JNI_COMMIT {
        return;
    }
    let addr = carray.addr();
    let mut map = env.runtime.active_arrays.lock();
    let remove = match map.get_mut(&addr) {
        Some(ActiveArrayBuffer::Pinned { pin_count, .. }) => {
            *pin_count = pin_count.saturating_sub(1);
            *pin_count == 0
        }
        Some(ActiveArrayBuffer::Copy { .. }) => true,
        None => false,
    };
    if remove {
        map.remove(&addr);
    }
}
