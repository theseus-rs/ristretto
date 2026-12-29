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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ConfigurationBuilder, VM};
    use ristretto_types::JavaObject as _;

    #[tokio::test]
    async fn reference_jni_null_env_and_edge_cases() -> crate::Result<()> {
        // SAFETY: Null `JNIEnv*` is safely rejected by `env_ref`.
        unsafe {
            assert_eq!(push_local_frame(null_mut(), 4), JNI_ERR);
            assert!(pop_local_frame(null_mut(), null_mut()).is_null());
            assert!(new_global_ref(null_mut(), null_mut()).is_null());
            delete_global_ref(null_mut(), std::ptr::without_provenance_mut(0x10));
            delete_local_ref(null_mut(), std::ptr::without_provenance_mut(0x10));
            assert_eq!(
                is_same_object(null_mut(), null_mut(), null_mut()),
                JNI_FALSE
            );
            assert!(new_local_ref(null_mut(), null_mut()).is_null());
            assert_eq!(ensure_local_capacity(null_mut(), 4), JNI_ERR);
            assert!(new_weak_global_ref(null_mut(), null_mut()).is_null());
            delete_weak_global_ref(null_mut(), std::ptr::without_provenance_mut(0x10));
            assert_eq!(
                get_object_ref_type(null_mut(), null_mut()),
                JObjectRefType::Invalid
            );
        }

        let vm = VM::new(ConfigurationBuilder::default().interpreted(true).build()?).await?;
        let runtime = vm.jni_runtime().clone();
        let thread = vm.primordial_thread().await?;
        let s1 = "one".to_object(&*thread).await?;
        let s2 = "two".to_object(&*thread).await?;
        let guard = runtime.enter_native_call(thread);
        let env_box = guard.env_box();
        let env = guard.env_ptr();
        let l1 = env_box.new_local_ref(&s1);
        let l2 = env_box.new_local_ref(&s2);

        // SAFETY: `env` and references are valid within this guard.
        unsafe {
            // Negative capacities throw IllegalArgumentException.
            assert_eq!(push_local_frame(env, -1), JNI_ERR);
            assert!(env_box.take_pending_exception().is_some());
            assert_eq!(ensure_local_capacity(env, -1), JNI_ERR);
            assert!(env_box.take_pending_exception().is_some());

            // Null refs are safe no-ops / return null.
            assert!(new_global_ref(env, null_mut()).is_null());
            assert!(new_local_ref(env, null_mut()).is_null());
            assert!(new_weak_global_ref(env, null_mut()).is_null());
            delete_global_ref(env, null_mut());
            delete_local_ref(env, null_mut());
            delete_weak_global_ref(env, null_mut());

            // `IsSameObject` across all Null / Strong / Weak combinations.
            let w1 = new_weak_global_ref(env, l1);
            let w2 = new_weak_global_ref(env, l2);
            assert_eq!(is_same_object(env, null_mut(), null_mut()), JNI_TRUE);
            assert_eq!(is_same_object(env, l1, null_mut()), JNI_FALSE);
            assert_eq!(is_same_object(env, null_mut(), l1), JNI_FALSE);
            assert_eq!(is_same_object(env, w1, null_mut()), JNI_FALSE);
            assert_eq!(is_same_object(env, null_mut(), w1), JNI_FALSE);
            assert_eq!(is_same_object(env, w1, l1), JNI_TRUE);
            assert_eq!(is_same_object(env, l1, w1), JNI_TRUE);
            assert_eq!(is_same_object(env, w1, w1), JNI_TRUE);
            assert_eq!(is_same_object(env, w1, w2), JNI_FALSE);
            delete_weak_global_ref(env, w1);
            delete_weak_global_ref(env, w2);
        }

        drop(guard);
        Ok(())
    }
}
