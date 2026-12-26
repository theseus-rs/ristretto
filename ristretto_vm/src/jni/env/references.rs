//! JNI local, global, and weak-global reference management functions.

#![expect(
    unsafe_code,
    reason = "C-ABI JNI reference functions dereference JNIEnv* and manipulate opaque jobject handles"
)]

use super::{env_ref, ffi_guard, throw_java_error};
use crate::JavaError;
use crate::jni::references::{RefIdentity, classify_ref};
use crate::jni::types::{
    JNI_ERR, JNI_FALSE, JNI_OK, JNI_TRUE, JNIEnv, JObjectRefType, jboolean, jint, jobject, jweak,
};
use std::ptr::null_mut;

/// `PushLocalFrame(JNIEnv *env, jint capacity)`.
pub(crate) unsafe extern "system" fn push_local_frame(env: *mut JNIEnv, capacity: jint) -> jint {
    ffi_guard(JNI_ERR, || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return JNI_ERR;
        };
        if capacity < 0 {
            throw_java_error(
                env,
                JavaError::IllegalArgumentException(format!(
                    "Negative local frame capacity: {capacity}"
                )),
            );
            return JNI_ERR;
        }
        let cap = usize::try_from(capacity).unwrap_or(0);
        if !env.local_refs.lock().push_frame(cap) {
            throw_java_error(
                env,
                JavaError::OutOfMemoryError(
                    "Failed to reserve JNI local reference frame capacity".to_string(),
                ),
            );
            return JNI_ERR;
        }
        env.has_local_refs
            .store(true, std::sync::atomic::Ordering::Release);
        JNI_OK
    })
}

/// `PopLocalFrame(JNIEnv *env, jobject result)`.
pub(crate) unsafe extern "system" fn pop_local_frame(env: *mut JNIEnv, result: jobject) -> jobject {
    ffi_guard(null_mut(), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return null_mut();
        };
        let preserved = env.resolve_object(result);
        env.local_refs.lock().pop_frame(preserved)
    })
}

/// `NewGlobalRef(JNIEnv *env, jobject lobj)`.
pub(crate) unsafe extern "system" fn new_global_ref(env: *mut JNIEnv, lobj: jobject) -> jobject {
    ffi_guard(null_mut(), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return null_mut();
        };
        let Some(gc_obj) = env.resolve_object(lobj) else {
            return null_mut();
        };
        env.runtime.global_refs.add(gc_obj)
    })
}

/// `DeleteGlobalRef(JNIEnv *env, jobject gref)`.
pub(crate) unsafe extern "system" fn delete_global_ref(env: *mut JNIEnv, gref: jobject) {
    ffi_guard((), || {
        if gref.is_null() {
            return;
        }
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return;
        };
        let _ = env.runtime.global_refs.delete(gref);
    });
}

/// `DeleteLocalRef(JNIEnv *env, jobject obj)`.
pub(crate) unsafe extern "system" fn delete_local_ref(env: *mut JNIEnv, obj: jobject) {
    ffi_guard((), || {
        if obj.is_null() {
            return;
        }
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return;
        };
        let _ = env.local_refs.lock().delete(obj);
    });
}

/// `IsSameObject(JNIEnv *env, jobject obj1, jobject obj2)`.
///
/// Per JNI spec, a cleared weak global reference compares equal to `NULL`, and comparing a `jweak`
/// must not resurrect a weakly-reachable referent during concurrent GC marking.
pub(crate) unsafe extern "system" fn is_same_object(
    env: *mut JNIEnv,
    obj1: jobject,
    obj2: jobject,
) -> jboolean {
    ffi_guard(JNI_FALSE, || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return JNI_FALSE;
        };
        let same = match (env.resolve_identity(obj1), env.resolve_identity(obj2)) {
            (RefIdentity::Null, RefIdentity::Null) => true,
            (RefIdentity::Strong(a), RefIdentity::Strong(b)) => a.ptr_eq(&b),
            (RefIdentity::Weak(w), RefIdentity::Null)
            | (RefIdentity::Null, RefIdentity::Weak(w)) => w.is_cleared(),
            (RefIdentity::Weak(w), RefIdentity::Strong(s))
            | (RefIdentity::Strong(s), RefIdentity::Weak(w)) => w.refers_to(&s),
            (RefIdentity::Weak(w1), RefIdentity::Weak(w2)) => w1.same_target(&w2),
            (RefIdentity::Strong(_), RefIdentity::Null)
            | (RefIdentity::Null, RefIdentity::Strong(_)) => false,
        };
        if same { JNI_TRUE } else { JNI_FALSE }
    })
}

/// `NewLocalRef(JNIEnv *env, jobject ref)`.
pub(crate) unsafe extern "system" fn new_local_ref(env: *mut JNIEnv, ref_obj: jobject) -> jobject {
    ffi_guard(null_mut(), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return null_mut();
        };
        let Some(gc_obj) = env.resolve_object(ref_obj) else {
            return null_mut();
        };
        env.new_local_ref_gc(gc_obj)
    })
}

/// `EnsureLocalCapacity(JNIEnv *env, jint capacity)`.
pub(crate) unsafe extern "system" fn ensure_local_capacity(
    env: *mut JNIEnv,
    capacity: jint,
) -> jint {
    ffi_guard(JNI_ERR, || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return JNI_ERR;
        };
        if capacity < 0 {
            throw_java_error(
                env,
                JavaError::IllegalArgumentException(format!("Negative local capacity: {capacity}")),
            );
            return JNI_ERR;
        }
        let cap = usize::try_from(capacity).unwrap_or(0);
        if env.local_refs.lock().ensure_capacity(cap) {
            JNI_OK
        } else {
            throw_java_error(
                env,
                JavaError::OutOfMemoryError(
                    "Failed to reserve JNI local reference capacity".to_string(),
                ),
            );
            JNI_ERR
        }
    })
}

/// `NewWeakGlobalRef(JNIEnv *env, jobject obj)`.
pub(crate) unsafe extern "system" fn new_weak_global_ref(env: *mut JNIEnv, obj: jobject) -> jweak {
    ffi_guard(null_mut(), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return null_mut();
        };
        let Some(gc_obj) = env.resolve_object(obj) else {
            return null_mut();
        };
        env.runtime.weak_global_refs.add(&gc_obj)
    })
}

/// `DeleteWeakGlobalRef(JNIEnv *env, jweak ref)`.
pub(crate) unsafe extern "system" fn delete_weak_global_ref(env: *mut JNIEnv, weak_ref: jweak) {
    ffi_guard((), || {
        if weak_ref.is_null() {
            return;
        }
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return;
        };
        let _ = env.runtime.weak_global_refs.delete(weak_ref);
    });
}

/// `GetObjectRefType(JNIEnv *env, jobject obj)` (JNI 1.6+).
pub(crate) unsafe extern "system" fn get_object_ref_type(
    env: *mut JNIEnv,
    obj: jobject,
) -> JObjectRefType {
    ffi_guard(JObjectRefType::Invalid, || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return JObjectRefType::Invalid;
        };
        let local = env.local_refs.lock();
        classify_ref(
            &local,
            &env.runtime.global_refs,
            &env.runtime.weak_global_refs,
            obj,
        )
    })
}
