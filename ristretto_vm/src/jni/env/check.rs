//! `-Xcheck:jni` checked `JNINativeInterface_` dispatch table.
//!
//! When `-Xcheck:jni` (or `ConfigurationBuilder::check_jni(true)`) is disabled, threads receive
//! `JNI_NATIVE_INTERFACE` directly with zero validation overhead. When enabled, threads receive
//! `CHECKED_JNI_NATIVE_INTERFACE`, which validates JNI preconditions before delegating to the
//! standard implementation and emits HotSpot-style `WARNING in native method: ...` diagnostics to
//! the VM's stderr stream.

#![expect(
    unsafe_code,
    reason = "Checked C-ABI JNI wrapper table delegates to unchecked JNIEnv function pointers"
)]

use super::{
    arrays, env_ref, exceptions, fields, methods, native_misc, objects, references, reflection,
    run_async, strings, version_class,
};
use crate::jni::references::classify_ref;
use crate::jni::state::JniEnvBox;
use crate::jni::types::{
    JNIEnv, JObjectRefType, JValue, JavaVM, JniNativeInterface, JniNativeMethod, jarray, jboolean,
    jbooleanArray, jbyte, jbyteArray, jchar, jcharArray, jclass, jdouble, jdoubleArray, jfieldID,
    jfloat, jfloatArray, jint, jintArray, jlong, jlongArray, jmethodID, jobject, jobjectArray,
    jshort, jshortArray, jsize, jstring, jthrowable, jweak,
};
use ristretto_types::VM as _;
use std::ffi::{VaList, c_char, c_void};
use std::io::Write;
use std::ptr::null_mut;
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// Emits a `-Xcheck:jni` warning to the VM's stderr stream (falling back to process stderr).
fn warn_jni(env: &JniEnvBox, message: &str) {
    let line = format!("WARNING in native method: {message}\n");
    if let Some(vm) = env.vm() {
        let vm_clone = Arc::clone(&vm);
        run_async(env, async move {
            let stderr_lock = vm_clone.stderr();
            let mut stderr = stderr_lock.lock().await;
            let _ = stderr.write_all(line.as_bytes());
            let _ = stderr.flush();
        });
    } else {
        let mut stderr = std::io::stderr().lock();
        let _ = stderr.write_all(line.as_bytes());
        let _ = stderr.flush();
    }
}

/// Validates thread affinity, optional pending-exception rules, and optional critical-section rules.
fn check_env_call(
    env: *mut JNIEnv,
    func_name: &str,
    allow_pending_exception: bool,
    allow_in_critical: bool,
) -> Option<&'static JniEnvBox> {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let env_box = unsafe { env_ref(env) }?;
    if env_box.owner_os_thread != std::thread::current().id() {
        warn_jni(
            env_box,
            &format!("JNI call to {func_name} made with JNIEnv* from wrong thread"),
        );
    }
    if !allow_pending_exception && env_box.has_pending_exception() {
        warn_jni(
            env_box,
            &format!("JNI call to {func_name} made without checking exceptions"),
        );
    }
    if !allow_in_critical && env_box.critical_depth.load(Ordering::Relaxed) > 0 {
        warn_jni(
            env_box,
            &format!("JNI call to {func_name} made inside critical section"),
        );
    }
    Some(env_box)
}

/// Checks that a non-null `jobject` handle is live (not stale/deleted/garbage).
fn check_non_null_ref(env: &JniEnvBox, func_name: &str, handle: jobject) {
    if handle.is_null() {
        return;
    }
    let local = env.local_refs.lock();
    let kind = classify_ref(
        &local,
        &env.runtime.global_refs,
        &env.runtime.weak_global_refs,
        handle,
    );
    drop(local);
    if kind == JObjectRefType::Invalid {
        warn_jni(
            env,
            &format!("Invalid or deleted jobject passed to {func_name}"),
        );
    }
}

/// Checks local reference capacity warnings after creating a local reference.
fn check_local_capacity(env: &JniEnvBox, func_name: &str) {
    let (count, cap) = env.local_refs.lock().top_frame_count();
    if count > cap && (count == cap + 1 || count.is_multiple_of(32)) {
        warn_jni(
            env,
            &format!("JNI local refs: {count}, exceeds capacity: {cap} in {func_name}"),
        );
    }
}

unsafe extern "system" fn chk_get_version(env: *mut JNIEnv) -> jint {
    let _ = check_env_call(env, "GetVersion", true, true);
    // SAFETY: Delegating to standard implementation.
    unsafe { version_class::get_version(env) }
}

unsafe extern "system" fn chk_define_class(
    env: *mut JNIEnv,
    name: *const c_char,
    loader: jobject,
    buf: *const jbyte,
    len: jsize,
) -> jclass {
    if let Some(eb) = check_env_call(env, "DefineClass", false, false) {
        check_non_null_ref(eb, "DefineClass", loader);
    }
    // SAFETY: Delegating to standard implementation.
    let res = unsafe { version_class::define_class(env, name, loader, buf, len) };
    // SAFETY: `env` is a JNIEnv* passed by native code.
    if let Some(eb) = unsafe { env_ref(env) } {
        check_local_capacity(eb, "DefineClass");
    }
    res
}

unsafe extern "system" fn chk_find_class(env: *mut JNIEnv, name: *const c_char) -> jclass {
    let _ = check_env_call(env, "FindClass", false, false);
    // SAFETY: Delegating to standard implementation.
    let res = unsafe { version_class::find_class(env, name) };
    // SAFETY: `env` is a JNIEnv* passed by native code.
    if let Some(eb) = unsafe { env_ref(env) } {
        check_local_capacity(eb, "FindClass");
    }
    res
}

unsafe extern "system" fn chk_from_reflected_method(
    env: *mut JNIEnv,
    method: jobject,
) -> jmethodID {
    if let Some(eb) = check_env_call(env, "FromReflectedMethod", false, false) {
        check_non_null_ref(eb, "FromReflectedMethod", method);
    }
    // SAFETY: Delegating to standard implementation.
    unsafe { reflection::from_reflected_method(env, method) }
}

unsafe extern "system" fn chk_from_reflected_field(env: *mut JNIEnv, field: jobject) -> jfieldID {
    if let Some(eb) = check_env_call(env, "FromReflectedField", false, false) {
        check_non_null_ref(eb, "FromReflectedField", field);
    }
    // SAFETY: Delegating to standard implementation.
    unsafe { reflection::from_reflected_field(env, field) }
}

unsafe extern "system" fn chk_to_reflected_method(
    env: *mut JNIEnv,
    cls: jclass,
    mid: jmethodID,
    is_static: jboolean,
) -> jobject {
    if let Some(eb) = check_env_call(env, "ToReflectedMethod", false, false) {
        check_non_null_ref(eb, "ToReflectedMethod", cls);
        if !eb.runtime.ids.contains_method(mid) {
            warn_jni(eb, "Invalid jmethodID passed to ToReflectedMethod");
        }
    }
    // SAFETY: Delegating to standard implementation.
    unsafe { reflection::to_reflected_method(env, cls, mid, is_static) }
}

unsafe extern "system" fn chk_get_superclass(env: *mut JNIEnv, sub: jclass) -> jclass {
    if let Some(eb) = check_env_call(env, "GetSuperclass", false, false) {
        check_non_null_ref(eb, "GetSuperclass", sub);
    }
    // SAFETY: Delegating to standard implementation.
    unsafe { version_class::get_superclass(env, sub) }
}

unsafe extern "system" fn chk_is_assignable_from(
    env: *mut JNIEnv,
    sub: jclass,
    sup: jclass,
) -> jboolean {
    if let Some(eb) = check_env_call(env, "IsAssignableFrom", false, false) {
        check_non_null_ref(eb, "IsAssignableFrom", sub);
        check_non_null_ref(eb, "IsAssignableFrom", sup);
    }
    // SAFETY: Delegating to standard implementation.
    unsafe { version_class::is_assignable_from(env, sub, sup) }
}

unsafe extern "system" fn chk_to_reflected_field(
    env: *mut JNIEnv,
    cls: jclass,
    fid: jfieldID,
    is_static: jboolean,
) -> jobject {
    if let Some(eb) = check_env_call(env, "ToReflectedField", false, false) {
        check_non_null_ref(eb, "ToReflectedField", cls);
        if !eb.runtime.ids.contains_field(fid) {
            warn_jni(eb, "Invalid jfieldID passed to ToReflectedField");
        }
    }
    // SAFETY: Delegating to standard implementation.
    unsafe { reflection::to_reflected_field(env, cls, fid, is_static) }
}

unsafe extern "system" fn chk_throw(env: *mut JNIEnv, obj: jthrowable) -> jint {
    if let Some(eb) = check_env_call(env, "Throw", false, false) {
        check_non_null_ref(eb, "Throw", obj);
    }
    // SAFETY: Delegating to standard implementation.
    unsafe { exceptions::throw(env, obj) }
}

unsafe extern "system" fn chk_throw_new(
    env: *mut JNIEnv,
    clazz: jclass,
    msg: *const c_char,
) -> jint {
    if let Some(eb) = check_env_call(env, "ThrowNew", false, false) {
        check_non_null_ref(eb, "ThrowNew", clazz);
    }
    // SAFETY: Delegating to standard implementation.
    unsafe { exceptions::throw_new(env, clazz, msg) }
}

unsafe extern "system" fn chk_exception_occurred(env: *mut JNIEnv) -> jthrowable {
    let _ = check_env_call(env, "ExceptionOccurred", true, false);
    // SAFETY: Delegating to standard implementation.
    unsafe { exceptions::exception_occurred(env) }
}

unsafe extern "system" fn chk_exception_describe(env: *mut JNIEnv) {
    let _ = check_env_call(env, "ExceptionDescribe", true, false);
    // SAFETY: Delegating to standard implementation.
    unsafe { exceptions::exception_describe(env) }
}

unsafe extern "system" fn chk_exception_clear(env: *mut JNIEnv) {
    let _ = check_env_call(env, "ExceptionClear", true, false);
    // SAFETY: Delegating to standard implementation.
    unsafe { exceptions::exception_clear(env) }
}

unsafe extern "system" fn chk_fatal_error(env: *mut JNIEnv, msg: *const c_char) {
    let _ = check_env_call(env, "FatalError", true, true);
    // SAFETY: Delegating to standard implementation.
    unsafe { exceptions::fatal_error(env, msg) }
}

unsafe extern "system" fn chk_push_local_frame(env: *mut JNIEnv, capacity: jint) -> jint {
    let _ = check_env_call(env, "PushLocalFrame", true, false);
    // SAFETY: Delegating to standard implementation.
    unsafe { references::push_local_frame(env, capacity) }
}

unsafe extern "system" fn chk_pop_local_frame(env: *mut JNIEnv, result: jobject) -> jobject {
    if let Some(eb) = check_env_call(env, "PopLocalFrame", true, false) {
        check_non_null_ref(eb, "PopLocalFrame", result);
    }
    // SAFETY: Delegating to standard implementation.
    unsafe { references::pop_local_frame(env, result) }
}

unsafe extern "system" fn chk_new_global_ref(env: *mut JNIEnv, lobj: jobject) -> jobject {
    if let Some(eb) = check_env_call(env, "NewGlobalRef", true, false) {
        check_non_null_ref(eb, "NewGlobalRef", lobj);
    }
    // SAFETY: Delegating to standard implementation.
    unsafe { references::new_global_ref(env, lobj) }
}

unsafe extern "system" fn chk_delete_global_ref(env: *mut JNIEnv, gref: jobject) {
    if let Some(eb) = check_env_call(env, "DeleteGlobalRef", true, true)
        && !gref.is_null()
        && !eb.runtime.global_refs.is_valid(gref)
    {
        warn_jni(
            eb,
            "DeleteGlobalRef called with non-global or already deleted reference",
        );
    }
    // SAFETY: Delegating to standard implementation.
    unsafe { references::delete_global_ref(env, gref) }
}

unsafe extern "system" fn chk_delete_local_ref(env: *mut JNIEnv, obj: jobject) {
    if let Some(eb) = check_env_call(env, "DeleteLocalRef", true, true)
        && !obj.is_null()
        && !eb.local_refs.lock().is_valid(obj)
    {
        warn_jni(
            eb,
            "DeleteLocalRef called with non-local or already deleted reference",
        );
    }
    // SAFETY: Delegating to standard implementation.
    unsafe { references::delete_local_ref(env, obj) }
}

unsafe extern "system" fn chk_is_same_object(
    env: *mut JNIEnv,
    obj1: jobject,
    obj2: jobject,
) -> jboolean {
    if let Some(eb) = check_env_call(env, "IsSameObject", true, false) {
        check_non_null_ref(eb, "IsSameObject", obj1);
        check_non_null_ref(eb, "IsSameObject", obj2);
    }
    // SAFETY: Delegating to standard implementation.
    unsafe { references::is_same_object(env, obj1, obj2) }
}

unsafe extern "system" fn chk_new_local_ref(env: *mut JNIEnv, r: jobject) -> jobject {
    if let Some(eb) = check_env_call(env, "NewLocalRef", true, false) {
        check_non_null_ref(eb, "NewLocalRef", r);
    }
    // SAFETY: Delegating to standard implementation.
    let res = unsafe { references::new_local_ref(env, r) };
    // SAFETY: `env` is a JNIEnv* passed by native code.
    if let Some(eb) = unsafe { env_ref(env) } {
        check_local_capacity(eb, "NewLocalRef");
    }
    res
}

unsafe extern "system" fn chk_ensure_local_capacity(env: *mut JNIEnv, cap: jint) -> jint {
    let _ = check_env_call(env, "EnsureLocalCapacity", true, false);
    // SAFETY: Delegating to standard implementation.
    unsafe { references::ensure_local_capacity(env, cap) }
}

unsafe extern "system" fn chk_alloc_object(env: *mut JNIEnv, clazz: jclass) -> jobject {
    if let Some(eb) = check_env_call(env, "AllocObject", false, false) {
        check_non_null_ref(eb, "AllocObject", clazz);
    }
    // SAFETY: Delegating to standard implementation.
    unsafe { objects::alloc_object(env, clazz) }
}

unsafe extern "C" fn chk_new_object(
    env: *mut JNIEnv,
    clazz: jclass,
    mid: jmethodID,
    args: ...
) -> jobject {
    // SAFETY: Forward C variadics to checked `NewObjectV`.
    unsafe { chk_new_object_v(env, clazz, mid, args) }
}

unsafe extern "system" fn chk_new_object_v(
    env: *mut JNIEnv,
    clazz: jclass,
    mid: jmethodID,
    args: VaList<'_>,
) -> jobject {
    if let Some(eb) = check_env_call(env, "NewObjectV", false, false) {
        check_non_null_ref(eb, "NewObjectV", clazz);
        if !eb.runtime.ids.contains_method(mid) {
            warn_jni(eb, "Invalid jmethodID passed to NewObject");
        }
    }
    // SAFETY: Delegating to standard implementation.
    unsafe { objects::new_object_v(env, clazz, mid, args) }
}

unsafe extern "system" fn chk_new_object_a(
    env: *mut JNIEnv,
    clazz: jclass,
    mid: jmethodID,
    args: *const JValue,
) -> jobject {
    if let Some(eb) = check_env_call(env, "NewObjectA", false, false) {
        check_non_null_ref(eb, "NewObjectA", clazz);
        if !eb.runtime.ids.contains_method(mid) {
            warn_jni(eb, "Invalid jmethodID passed to NewObjectA");
        }
    }
    // SAFETY: Delegating to standard implementation.
    unsafe { objects::new_object_a(env, clazz, mid, args) }
}

unsafe extern "system" fn chk_get_object_class(env: *mut JNIEnv, obj: jobject) -> jclass {
    if let Some(eb) = check_env_call(env, "GetObjectClass", false, false) {
        check_non_null_ref(eb, "GetObjectClass", obj);
    }
    // SAFETY: Delegating to standard implementation.
    unsafe { objects::get_object_class(env, obj) }
}

unsafe extern "system" fn chk_is_instance_of(
    env: *mut JNIEnv,
    obj: jobject,
    clazz: jclass,
) -> jboolean {
    if let Some(eb) = check_env_call(env, "IsInstanceOf", false, false) {
        check_non_null_ref(eb, "IsInstanceOf", obj);
        check_non_null_ref(eb, "IsInstanceOf", clazz);
    }
    // SAFETY: Delegating to standard implementation.
    unsafe { objects::is_instance_of(env, obj, clazz) }
}

unsafe extern "system" fn chk_get_method_id(
    env: *mut JNIEnv,
    clazz: jclass,
    name: *const c_char,
    sig: *const c_char,
) -> jmethodID {
    if let Some(eb) = check_env_call(env, "GetMethodID", false, false) {
        check_non_null_ref(eb, "GetMethodID", clazz);
    }
    // SAFETY: Delegating to standard implementation.
    unsafe { methods::get_method_id(env, clazz, name, sig) }
}

unsafe extern "system" fn chk_get_static_method_id(
    env: *mut JNIEnv,
    clazz: jclass,
    name: *const c_char,
    sig: *const c_char,
) -> jmethodID {
    if let Some(eb) = check_env_call(env, "GetStaticMethodID", false, false) {
        check_non_null_ref(eb, "GetStaticMethodID", clazz);
    }
    // SAFETY: Delegating to standard implementation.
    unsafe { methods::get_static_method_id(env, clazz, name, sig) }
}

unsafe extern "system" fn chk_get_field_id(
    env: *mut JNIEnv,
    clazz: jclass,
    name: *const c_char,
    sig: *const c_char,
) -> jfieldID {
    if let Some(eb) = check_env_call(env, "GetFieldID", false, false) {
        check_non_null_ref(eb, "GetFieldID", clazz);
    }
    // SAFETY: Delegating to standard implementation.
    unsafe { fields::get_field_id(env, clazz, name, sig) }
}

unsafe extern "system" fn chk_get_static_field_id(
    env: *mut JNIEnv,
    clazz: jclass,
    name: *const c_char,
    sig: *const c_char,
) -> jfieldID {
    if let Some(eb) = check_env_call(env, "GetStaticFieldID", false, false) {
        check_non_null_ref(eb, "GetStaticFieldID", clazz);
    }
    // SAFETY: Delegating to standard implementation.
    unsafe { fields::get_static_field_id(env, clazz, name, sig) }
}

macro_rules! define_checked_call {
    ($chk_v:ident, $chk:ident, $chk_a:ident, $inner_v:path, $inner_a:path, $ret:ty, $label:literal) => {
        unsafe extern "C" fn $chk(
            env: *mut JNIEnv,
            obj: jobject,
            mid: jmethodID,
            args: ...
        ) -> $ret {
            // SAFETY: Forward C variadics to checked V variant.
            unsafe { $chk_v(env, obj, mid, args) }
        }
        unsafe extern "system" fn $chk_v(
            env: *mut JNIEnv,
            obj: jobject,
            mid: jmethodID,
            args: VaList<'_>,
        ) -> $ret {
            if let Some(eb) = check_env_call(env, $label, false, false) {
                check_non_null_ref(eb, $label, obj);
                if !eb.runtime.ids.contains_method(mid) {
                    warn_jni(eb, concat!("Invalid jmethodID passed to ", $label));
                }
            }
            // SAFETY: Delegating to standard implementation.
            unsafe { $inner_v(env, obj, mid, args) }
        }
        unsafe extern "system" fn $chk_a(
            env: *mut JNIEnv,
            obj: jobject,
            mid: jmethodID,
            args: *const JValue,
        ) -> $ret {
            if let Some(eb) = check_env_call(env, $label, false, false) {
                check_non_null_ref(eb, $label, obj);
                if !eb.runtime.ids.contains_method(mid) {
                    warn_jni(eb, concat!("Invalid jmethodID passed to ", $label));
                }
            }
            // SAFETY: Delegating to standard implementation.
            unsafe { $inner_a(env, obj, mid, args) }
        }
    };
}

macro_rules! define_checked_nonvirtual_call {
    ($chk_v:ident, $chk:ident, $chk_a:ident, $inner_v:path, $inner_a:path, $ret:ty, $label:literal) => {
        unsafe extern "C" fn $chk(
            env: *mut JNIEnv,
            obj: jobject,
            cls: jclass,
            mid: jmethodID,
            args: ...
        ) -> $ret {
            // SAFETY: Forward C variadics to checked V variant.
            unsafe { $chk_v(env, obj, cls, mid, args) }
        }
        unsafe extern "system" fn $chk_v(
            env: *mut JNIEnv,
            obj: jobject,
            cls: jclass,
            mid: jmethodID,
            args: VaList<'_>,
        ) -> $ret {
            if let Some(eb) = check_env_call(env, $label, false, false) {
                check_non_null_ref(eb, $label, obj);
                check_non_null_ref(eb, $label, cls);
                if !eb.runtime.ids.contains_method(mid) {
                    warn_jni(eb, concat!("Invalid jmethodID passed to ", $label));
                }
            }
            // SAFETY: Delegating to standard implementation.
            unsafe { $inner_v(env, obj, cls, mid, args) }
        }
        unsafe extern "system" fn $chk_a(
            env: *mut JNIEnv,
            obj: jobject,
            cls: jclass,
            mid: jmethodID,
            args: *const JValue,
        ) -> $ret {
            if let Some(eb) = check_env_call(env, $label, false, false) {
                check_non_null_ref(eb, $label, obj);
                check_non_null_ref(eb, $label, cls);
                if !eb.runtime.ids.contains_method(mid) {
                    warn_jni(eb, concat!("Invalid jmethodID passed to ", $label));
                }
            }
            // SAFETY: Delegating to standard implementation.
            unsafe { $inner_a(env, obj, cls, mid, args) }
        }
    };
}

define_checked_call!(
    chk_call_object_method_v,
    chk_call_object_method,
    chk_call_object_method_a,
    methods::call_object_method_v,
    methods::call_object_method_a,
    jobject,
    "CallObjectMethod"
);
define_checked_call!(
    chk_call_boolean_method_v,
    chk_call_boolean_method,
    chk_call_boolean_method_a,
    methods::call_boolean_method_v,
    methods::call_boolean_method_a,
    jboolean,
    "CallBooleanMethod"
);
define_checked_call!(
    chk_call_byte_method_v,
    chk_call_byte_method,
    chk_call_byte_method_a,
    methods::call_byte_method_v,
    methods::call_byte_method_a,
    jbyte,
    "CallByteMethod"
);
define_checked_call!(
    chk_call_char_method_v,
    chk_call_char_method,
    chk_call_char_method_a,
    methods::call_char_method_v,
    methods::call_char_method_a,
    jchar,
    "CallCharMethod"
);
define_checked_call!(
    chk_call_short_method_v,
    chk_call_short_method,
    chk_call_short_method_a,
    methods::call_short_method_v,
    methods::call_short_method_a,
    jshort,
    "CallShortMethod"
);
define_checked_call!(
    chk_call_int_method_v,
    chk_call_int_method,
    chk_call_int_method_a,
    methods::call_int_method_v,
    methods::call_int_method_a,
    jint,
    "CallIntMethod"
);
define_checked_call!(
    chk_call_long_method_v,
    chk_call_long_method,
    chk_call_long_method_a,
    methods::call_long_method_v,
    methods::call_long_method_a,
    jlong,
    "CallLongMethod"
);
define_checked_call!(
    chk_call_float_method_v,
    chk_call_float_method,
    chk_call_float_method_a,
    methods::call_float_method_v,
    methods::call_float_method_a,
    jfloat,
    "CallFloatMethod"
);
define_checked_call!(
    chk_call_double_method_v,
    chk_call_double_method,
    chk_call_double_method_a,
    methods::call_double_method_v,
    methods::call_double_method_a,
    jdouble,
    "CallDoubleMethod"
);
define_checked_call!(
    chk_call_void_method_v,
    chk_call_void_method,
    chk_call_void_method_a,
    methods::call_void_method_v,
    methods::call_void_method_a,
    (),
    "CallVoidMethod"
);

define_checked_nonvirtual_call!(
    chk_call_nv_object_v,
    chk_call_nv_object,
    chk_call_nv_object_a,
    methods::call_nonvirtual_object_method_v,
    methods::call_nonvirtual_object_method_a,
    jobject,
    "CallNonvirtualObjectMethod"
);
define_checked_nonvirtual_call!(
    chk_call_nv_boolean_v,
    chk_call_nv_boolean,
    chk_call_nv_boolean_a,
    methods::call_nonvirtual_boolean_method_v,
    methods::call_nonvirtual_boolean_method_a,
    jboolean,
    "CallNonvirtualBooleanMethod"
);
define_checked_nonvirtual_call!(
    chk_call_nv_byte_v,
    chk_call_nv_byte,
    chk_call_nv_byte_a,
    methods::call_nonvirtual_byte_method_v,
    methods::call_nonvirtual_byte_method_a,
    jbyte,
    "CallNonvirtualByteMethod"
);
define_checked_nonvirtual_call!(
    chk_call_nv_char_v,
    chk_call_nv_char,
    chk_call_nv_char_a,
    methods::call_nonvirtual_char_method_v,
    methods::call_nonvirtual_char_method_a,
    jchar,
    "CallNonvirtualCharMethod"
);
define_checked_nonvirtual_call!(
    chk_call_nv_short_v,
    chk_call_nv_short,
    chk_call_nv_short_a,
    methods::call_nonvirtual_short_method_v,
    methods::call_nonvirtual_short_method_a,
    jshort,
    "CallNonvirtualShortMethod"
);
define_checked_nonvirtual_call!(
    chk_call_nv_int_v,
    chk_call_nv_int,
    chk_call_nv_int_a,
    methods::call_nonvirtual_int_method_v,
    methods::call_nonvirtual_int_method_a,
    jint,
    "CallNonvirtualIntMethod"
);
define_checked_nonvirtual_call!(
    chk_call_nv_long_v,
    chk_call_nv_long,
    chk_call_nv_long_a,
    methods::call_nonvirtual_long_method_v,
    methods::call_nonvirtual_long_method_a,
    jlong,
    "CallNonvirtualLongMethod"
);
define_checked_nonvirtual_call!(
    chk_call_nv_float_v,
    chk_call_nv_float,
    chk_call_nv_float_a,
    methods::call_nonvirtual_float_method_v,
    methods::call_nonvirtual_float_method_a,
    jfloat,
    "CallNonvirtualFloatMethod"
);
define_checked_nonvirtual_call!(
    chk_call_nv_double_v,
    chk_call_nv_double,
    chk_call_nv_double_a,
    methods::call_nonvirtual_double_method_v,
    methods::call_nonvirtual_double_method_a,
    jdouble,
    "CallNonvirtualDoubleMethod"
);
define_checked_nonvirtual_call!(
    chk_call_nv_void_v,
    chk_call_nv_void,
    chk_call_nv_void_a,
    methods::call_nonvirtual_void_method_v,
    methods::call_nonvirtual_void_method_a,
    (),
    "CallNonvirtualVoidMethod"
);

define_checked_call!(
    chk_call_static_object_v,
    chk_call_static_object,
    chk_call_static_object_a,
    methods::call_static_object_method_v,
    methods::call_static_object_method_a,
    jobject,
    "CallStaticObjectMethod"
);
define_checked_call!(
    chk_call_static_boolean_v,
    chk_call_static_boolean,
    chk_call_static_boolean_a,
    methods::call_static_boolean_method_v,
    methods::call_static_boolean_method_a,
    jboolean,
    "CallStaticBooleanMethod"
);
define_checked_call!(
    chk_call_static_byte_v,
    chk_call_static_byte,
    chk_call_static_byte_a,
    methods::call_static_byte_method_v,
    methods::call_static_byte_method_a,
    jbyte,
    "CallStaticByteMethod"
);
define_checked_call!(
    chk_call_static_char_v,
    chk_call_static_char,
    chk_call_static_char_a,
    methods::call_static_char_method_v,
    methods::call_static_char_method_a,
    jchar,
    "CallStaticCharMethod"
);
define_checked_call!(
    chk_call_static_short_v,
    chk_call_static_short,
    chk_call_static_short_a,
    methods::call_static_short_method_v,
    methods::call_static_short_method_a,
    jshort,
    "CallStaticShortMethod"
);
define_checked_call!(
    chk_call_static_int_v,
    chk_call_static_int,
    chk_call_static_int_a,
    methods::call_static_int_method_v,
    methods::call_static_int_method_a,
    jint,
    "CallStaticIntMethod"
);
define_checked_call!(
    chk_call_static_long_v,
    chk_call_static_long,
    chk_call_static_long_a,
    methods::call_static_long_method_v,
    methods::call_static_long_method_a,
    jlong,
    "CallStaticLongMethod"
);
define_checked_call!(
    chk_call_static_float_v,
    chk_call_static_float,
    chk_call_static_float_a,
    methods::call_static_float_method_v,
    methods::call_static_float_method_a,
    jfloat,
    "CallStaticFloatMethod"
);
define_checked_call!(
    chk_call_static_double_v,
    chk_call_static_double,
    chk_call_static_double_a,
    methods::call_static_double_method_v,
    methods::call_static_double_method_a,
    jdouble,
    "CallStaticDoubleMethod"
);
define_checked_call!(
    chk_call_static_void_v,
    chk_call_static_void,
    chk_call_static_void_a,
    methods::call_static_void_method_v,
    methods::call_static_void_method_a,
    (),
    "CallStaticVoidMethod"
);

macro_rules! define_checked_field_get {
    ($chk:ident, $inner:path, $ret:ty, $label:literal) => {
        unsafe extern "system" fn $chk(env: *mut JNIEnv, target: jobject, fid: jfieldID) -> $ret {
            if let Some(eb) = check_env_call(env, $label, false, false) {
                check_non_null_ref(eb, $label, target);
                if !eb.runtime.ids.contains_field(fid) {
                    warn_jni(eb, concat!("Invalid jfieldID passed to ", $label));
                }
            }
            // SAFETY: Delegating to standard implementation.
            unsafe { $inner(env, target, fid) }
        }
    };
}

macro_rules! define_checked_field_set {
    ($chk:ident, $inner:path, $val:ty, $label:literal) => {
        unsafe extern "system" fn $chk(
            env: *mut JNIEnv,
            target: jobject,
            fid: jfieldID,
            value: $val,
        ) {
            if let Some(eb) = check_env_call(env, $label, false, false) {
                check_non_null_ref(eb, $label, target);
                if !eb.runtime.ids.contains_field(fid) {
                    warn_jni(eb, concat!("Invalid jfieldID passed to ", $label));
                }
            }
            // SAFETY: Delegating to standard implementation.
            unsafe { $inner(env, target, fid, value) }
        }
    };
}

define_checked_field_get!(
    chk_get_object_field,
    fields::get_object_field,
    jobject,
    "GetObjectField"
);
define_checked_field_get!(
    chk_get_boolean_field,
    fields::get_boolean_field,
    jboolean,
    "GetBooleanField"
);
define_checked_field_get!(
    chk_get_byte_field,
    fields::get_byte_field,
    jbyte,
    "GetByteField"
);
define_checked_field_get!(
    chk_get_char_field,
    fields::get_char_field,
    jchar,
    "GetCharField"
);
define_checked_field_get!(
    chk_get_short_field,
    fields::get_short_field,
    jshort,
    "GetShortField"
);
define_checked_field_get!(
    chk_get_int_field,
    fields::get_int_field,
    jint,
    "GetIntField"
);
define_checked_field_get!(
    chk_get_long_field,
    fields::get_long_field,
    jlong,
    "GetLongField"
);
define_checked_field_get!(
    chk_get_float_field,
    fields::get_float_field,
    jfloat,
    "GetFloatField"
);
define_checked_field_get!(
    chk_get_double_field,
    fields::get_double_field,
    jdouble,
    "GetDoubleField"
);

define_checked_field_set!(
    chk_set_object_field,
    fields::set_object_field,
    jobject,
    "SetObjectField"
);
define_checked_field_set!(
    chk_set_boolean_field,
    fields::set_boolean_field,
    jboolean,
    "SetBooleanField"
);
define_checked_field_set!(
    chk_set_byte_field,
    fields::set_byte_field,
    jbyte,
    "SetByteField"
);
define_checked_field_set!(
    chk_set_char_field,
    fields::set_char_field,
    jchar,
    "SetCharField"
);
define_checked_field_set!(
    chk_set_short_field,
    fields::set_short_field,
    jshort,
    "SetShortField"
);
define_checked_field_set!(
    chk_set_int_field,
    fields::set_int_field,
    jint,
    "SetIntField"
);
define_checked_field_set!(
    chk_set_long_field,
    fields::set_long_field,
    jlong,
    "SetLongField"
);
define_checked_field_set!(
    chk_set_float_field,
    fields::set_float_field,
    jfloat,
    "SetFloatField"
);
define_checked_field_set!(
    chk_set_double_field,
    fields::set_double_field,
    jdouble,
    "SetDoubleField"
);

define_checked_field_get!(
    chk_get_static_object_field,
    fields::get_static_object_field,
    jobject,
    "GetStaticObjectField"
);
define_checked_field_get!(
    chk_get_static_boolean_field,
    fields::get_static_boolean_field,
    jboolean,
    "GetStaticBooleanField"
);
define_checked_field_get!(
    chk_get_static_byte_field,
    fields::get_static_byte_field,
    jbyte,
    "GetStaticByteField"
);
define_checked_field_get!(
    chk_get_static_char_field,
    fields::get_static_char_field,
    jchar,
    "GetStaticCharField"
);
define_checked_field_get!(
    chk_get_static_short_field,
    fields::get_static_short_field,
    jshort,
    "GetStaticShortField"
);
define_checked_field_get!(
    chk_get_static_int_field,
    fields::get_static_int_field,
    jint,
    "GetStaticIntField"
);
define_checked_field_get!(
    chk_get_static_long_field,
    fields::get_static_long_field,
    jlong,
    "GetStaticLongField"
);
define_checked_field_get!(
    chk_get_static_float_field,
    fields::get_static_float_field,
    jfloat,
    "GetStaticFloatField"
);
define_checked_field_get!(
    chk_get_static_double_field,
    fields::get_static_double_field,
    jdouble,
    "GetStaticDoubleField"
);

define_checked_field_set!(
    chk_set_static_object_field,
    fields::set_static_object_field,
    jobject,
    "SetStaticObjectField"
);
define_checked_field_set!(
    chk_set_static_boolean_field,
    fields::set_static_boolean_field,
    jboolean,
    "SetStaticBooleanField"
);
define_checked_field_set!(
    chk_set_static_byte_field,
    fields::set_static_byte_field,
    jbyte,
    "SetStaticByteField"
);
define_checked_field_set!(
    chk_set_static_char_field,
    fields::set_static_char_field,
    jchar,
    "SetStaticCharField"
);
define_checked_field_set!(
    chk_set_static_short_field,
    fields::set_static_short_field,
    jshort,
    "SetStaticShortField"
);
define_checked_field_set!(
    chk_set_static_int_field,
    fields::set_static_int_field,
    jint,
    "SetStaticIntField"
);
define_checked_field_set!(
    chk_set_static_long_field,
    fields::set_static_long_field,
    jlong,
    "SetStaticLongField"
);
define_checked_field_set!(
    chk_set_static_float_field,
    fields::set_static_float_field,
    jfloat,
    "SetStaticFloatField"
);
define_checked_field_set!(
    chk_set_static_double_field,
    fields::set_static_double_field,
    jdouble,
    "SetStaticDoubleField"
);

unsafe extern "system" fn chk_new_string(
    env: *mut JNIEnv,
    chars: *const jchar,
    len: jsize,
) -> jstring {
    let _ = check_env_call(env, "NewString", false, false);
    // SAFETY: Delegating to standard implementation.
    unsafe { strings::new_string(env, chars, len) }
}
unsafe extern "system" fn chk_get_string_length(env: *mut JNIEnv, s: jstring) -> jsize {
    if let Some(eb) = check_env_call(env, "GetStringLength", false, false) {
        check_non_null_ref(eb, "GetStringLength", s);
    }
    // SAFETY: Delegating to standard implementation.
    unsafe { strings::get_string_length(env, s) }
}
unsafe extern "system" fn chk_get_string_chars(
    env: *mut JNIEnv,
    s: jstring,
    is_copy: *mut jboolean,
) -> *const jchar {
    if let Some(eb) = check_env_call(env, "GetStringChars", false, false) {
        check_non_null_ref(eb, "GetStringChars", s);
    }
    // SAFETY: Delegating to standard implementation.
    unsafe { strings::get_string_chars(env, s, is_copy) }
}
unsafe extern "system" fn chk_release_string_chars(
    env: *mut JNIEnv,
    s: jstring,
    chars: *const jchar,
) {
    if let Some(eb) = check_env_call(env, "ReleaseStringChars", true, false)
        && !chars.is_null()
        && !eb.runtime.active_strings.lock().contains_key(&chars.addr())
    {
        warn_jni(
            eb,
            "ReleaseStringChars called with unknown or already released buffer",
        );
    }
    // SAFETY: Delegating to standard implementation.
    unsafe { strings::release_string_chars(env, s, chars) }
}
unsafe extern "system" fn chk_new_string_utf(env: *mut JNIEnv, utf: *const c_char) -> jstring {
    let _ = check_env_call(env, "NewStringUTF", false, false);
    // SAFETY: Delegating to standard implementation.
    unsafe { strings::new_string_utf(env, utf) }
}
unsafe extern "system" fn chk_get_string_utf_length(env: *mut JNIEnv, s: jstring) -> jsize {
    if let Some(eb) = check_env_call(env, "GetStringUTFLength", false, false) {
        check_non_null_ref(eb, "GetStringUTFLength", s);
    }
    // SAFETY: Delegating to standard implementation.
    unsafe { strings::get_string_utf_length(env, s) }
}
unsafe extern "system" fn chk_get_string_utf_length_as_long(env: *mut JNIEnv, s: jstring) -> jlong {
    if let Some(eb) = check_env_call(env, "GetStringUTFLengthAsLong", false, false) {
        check_non_null_ref(eb, "GetStringUTFLengthAsLong", s);
    }
    // SAFETY: Delegating to standard implementation.
    unsafe { strings::get_string_utf_length_as_long(env, s) }
}
unsafe extern "system" fn chk_get_string_utf_chars(
    env: *mut JNIEnv,
    s: jstring,
    is_copy: *mut jboolean,
) -> *const c_char {
    if let Some(eb) = check_env_call(env, "GetStringUTFChars", false, false) {
        check_non_null_ref(eb, "GetStringUTFChars", s);
    }
    // SAFETY: Delegating to standard implementation.
    unsafe { strings::get_string_utf_chars(env, s, is_copy) }
}
unsafe extern "system" fn chk_release_string_utf_chars(
    env: *mut JNIEnv,
    s: jstring,
    utf: *const c_char,
) {
    if let Some(eb) = check_env_call(env, "ReleaseStringUTFChars", true, false)
        && !utf.is_null()
        && !eb.runtime.active_strings.lock().contains_key(&utf.addr())
    {
        warn_jni(
            eb,
            "ReleaseStringUTFChars called with unknown or already released buffer",
        );
    }
    // SAFETY: Delegating to standard implementation.
    unsafe { strings::release_string_utf_chars(env, s, utf) }
}
unsafe extern "system" fn chk_get_string_region(
    env: *mut JNIEnv,
    s: jstring,
    start: jsize,
    len: jsize,
    buf: *mut jchar,
) {
    if let Some(eb) = check_env_call(env, "GetStringRegion", false, false) {
        check_non_null_ref(eb, "GetStringRegion", s);
    }
    // SAFETY: Delegating to standard implementation.
    unsafe { strings::get_string_region(env, s, start, len, buf) }
}
unsafe extern "system" fn chk_get_string_utf_region(
    env: *mut JNIEnv,
    s: jstring,
    start: jsize,
    len: jsize,
    buf: *mut c_char,
) {
    if let Some(eb) = check_env_call(env, "GetStringUTFRegion", false, false) {
        check_non_null_ref(eb, "GetStringUTFRegion", s);
    }
    // SAFETY: Delegating to standard implementation.
    unsafe { strings::get_string_utf_region(env, s, start, len, buf) }
}
unsafe extern "system" fn chk_get_string_critical(
    env: *mut JNIEnv,
    s: jstring,
    is_copy: *mut jboolean,
) -> *const jchar {
    if let Some(eb) = check_env_call(env, "GetStringCritical", false, true) {
        check_non_null_ref(eb, "GetStringCritical", s);
    }
    // SAFETY: Delegating to standard implementation.
    unsafe { strings::get_string_critical(env, s, is_copy) }
}
unsafe extern "system" fn chk_release_string_critical(
    env: *mut JNIEnv,
    s: jstring,
    cstring: *const jchar,
) {
    let _ = check_env_call(env, "ReleaseStringCritical", true, true);
    // SAFETY: Delegating to standard implementation.
    unsafe { strings::release_string_critical(env, s, cstring) }
}

unsafe extern "system" fn chk_get_array_length(env: *mut JNIEnv, arr: jarray) -> jsize {
    if let Some(eb) = check_env_call(env, "GetArrayLength", false, false) {
        check_non_null_ref(eb, "GetArrayLength", arr);
    }
    // SAFETY: Delegating to standard implementation.
    unsafe { arrays::get_array_length(env, arr) }
}
unsafe extern "system" fn chk_new_object_array(
    env: *mut JNIEnv,
    len: jsize,
    cls: jclass,
    init: jobject,
) -> jobjectArray {
    if let Some(eb) = check_env_call(env, "NewObjectArray", false, false) {
        check_non_null_ref(eb, "NewObjectArray", cls);
        check_non_null_ref(eb, "NewObjectArray", init);
    }
    // SAFETY: Delegating to standard implementation.
    unsafe { arrays::new_object_array(env, len, cls, init) }
}
unsafe extern "system" fn chk_get_object_array_element(
    env: *mut JNIEnv,
    arr: jobjectArray,
    index: jsize,
) -> jobject {
    if let Some(eb) = check_env_call(env, "GetObjectArrayElement", false, false) {
        check_non_null_ref(eb, "GetObjectArrayElement", arr);
    }
    // SAFETY: Delegating to standard implementation.
    unsafe { arrays::get_object_array_element(env, arr, index) }
}
unsafe extern "system" fn chk_set_object_array_element(
    env: *mut JNIEnv,
    arr: jobjectArray,
    index: jsize,
    val: jobject,
) {
    if let Some(eb) = check_env_call(env, "SetObjectArrayElement", false, false) {
        check_non_null_ref(eb, "SetObjectArrayElement", arr);
        check_non_null_ref(eb, "SetObjectArrayElement", val);
    }
    // SAFETY: Delegating to standard implementation.
    unsafe { arrays::set_object_array_element(env, arr, index, val) }
}

macro_rules! define_checked_prim_array {
    (
        $arr_ty:ty, $elem_ty:ty,
        $chk_new:ident, $chk_get:ident, $chk_rel:ident, $chk_get_reg:ident, $chk_set_reg:ident,
        $in_new:path, $in_get:path, $in_rel:path, $in_get_reg:path, $in_set_reg:path,
        $label:literal
    ) => {
        unsafe extern "system" fn $chk_new(env: *mut JNIEnv, len: jsize) -> $arr_ty {
            let _ = check_env_call(env, concat!("New", $label, "Array"), false, false);
            // SAFETY: Delegating to standard implementation.
            unsafe { $in_new(env, len) }
        }
        unsafe extern "system" fn $chk_get(
            env: *mut JNIEnv,
            arr: $arr_ty,
            is_copy: *mut jboolean,
        ) -> *mut $elem_ty {
            if let Some(eb) =
                check_env_call(env, concat!("Get", $label, "ArrayElements"), false, false)
            {
                check_non_null_ref(eb, concat!("Get", $label, "ArrayElements"), arr);
            }
            // SAFETY: Delegating to standard implementation.
            unsafe { $in_get(env, arr, is_copy) }
        }
        unsafe extern "system" fn $chk_rel(
            env: *mut JNIEnv,
            arr: $arr_ty,
            elems: *mut $elem_ty,
            mode: jint,
        ) {
            if let Some(eb) = check_env_call(
                env,
                concat!("Release", $label, "ArrayElements"),
                true,
                false,
            ) && !elems.is_null()
                && !eb.runtime.active_arrays.lock().contains_key(&elems.addr())
            {
                warn_jni(
                    eb,
                    concat!(
                        "Release",
                        $label,
                        "ArrayElements called with unknown or already released buffer"
                    ),
                );
            }
            // SAFETY: Delegating to standard implementation.
            unsafe { $in_rel(env, arr, elems, mode) }
        }
        unsafe extern "system" fn $chk_get_reg(
            env: *mut JNIEnv,
            arr: $arr_ty,
            start: jsize,
            len: jsize,
            buf: *mut $elem_ty,
        ) {
            if let Some(eb) =
                check_env_call(env, concat!("Get", $label, "ArrayRegion"), false, false)
            {
                check_non_null_ref(eb, concat!("Get", $label, "ArrayRegion"), arr);
            }
            // SAFETY: Delegating to standard implementation.
            unsafe { $in_get_reg(env, arr, start, len, buf) }
        }
        unsafe extern "system" fn $chk_set_reg(
            env: *mut JNIEnv,
            arr: $arr_ty,
            start: jsize,
            len: jsize,
            buf: *const $elem_ty,
        ) {
            if let Some(eb) =
                check_env_call(env, concat!("Set", $label, "ArrayRegion"), false, false)
            {
                check_non_null_ref(eb, concat!("Set", $label, "ArrayRegion"), arr);
            }
            // SAFETY: Delegating to standard implementation.
            unsafe { $in_set_reg(env, arr, start, len, buf) }
        }
    };
}

define_checked_prim_array!(
    jbooleanArray,
    jboolean,
    chk_new_boolean_array,
    chk_get_boolean_array_elements,
    chk_release_boolean_array_elements,
    chk_get_boolean_array_region,
    chk_set_boolean_array_region,
    arrays::new_boolean_array,
    arrays::get_boolean_array_elements,
    arrays::release_boolean_array_elements,
    arrays::get_boolean_array_region,
    arrays::set_boolean_array_region,
    "Boolean"
);
define_checked_prim_array!(
    jbyteArray,
    jbyte,
    chk_new_byte_array,
    chk_get_byte_array_elements,
    chk_release_byte_array_elements,
    chk_get_byte_array_region,
    chk_set_byte_array_region,
    arrays::new_byte_array,
    arrays::get_byte_array_elements,
    arrays::release_byte_array_elements,
    arrays::get_byte_array_region,
    arrays::set_byte_array_region,
    "Byte"
);
define_checked_prim_array!(
    jcharArray,
    jchar,
    chk_new_char_array,
    chk_get_char_array_elements,
    chk_release_char_array_elements,
    chk_get_char_array_region,
    chk_set_char_array_region,
    arrays::new_char_array,
    arrays::get_char_array_elements,
    arrays::release_char_array_elements,
    arrays::get_char_array_region,
    arrays::set_char_array_region,
    "Char"
);
define_checked_prim_array!(
    jshortArray,
    jshort,
    chk_new_short_array,
    chk_get_short_array_elements,
    chk_release_short_array_elements,
    chk_get_short_array_region,
    chk_set_short_array_region,
    arrays::new_short_array,
    arrays::get_short_array_elements,
    arrays::release_short_array_elements,
    arrays::get_short_array_region,
    arrays::set_short_array_region,
    "Short"
);
define_checked_prim_array!(
    jintArray,
    jint,
    chk_new_int_array,
    chk_get_int_array_elements,
    chk_release_int_array_elements,
    chk_get_int_array_region,
    chk_set_int_array_region,
    arrays::new_int_array,
    arrays::get_int_array_elements,
    arrays::release_int_array_elements,
    arrays::get_int_array_region,
    arrays::set_int_array_region,
    "Int"
);
define_checked_prim_array!(
    jlongArray,
    jlong,
    chk_new_long_array,
    chk_get_long_array_elements,
    chk_release_long_array_elements,
    chk_get_long_array_region,
    chk_set_long_array_region,
    arrays::new_long_array,
    arrays::get_long_array_elements,
    arrays::release_long_array_elements,
    arrays::get_long_array_region,
    arrays::set_long_array_region,
    "Long"
);
define_checked_prim_array!(
    jfloatArray,
    jfloat,
    chk_new_float_array,
    chk_get_float_array_elements,
    chk_release_float_array_elements,
    chk_get_float_array_region,
    chk_set_float_array_region,
    arrays::new_float_array,
    arrays::get_float_array_elements,
    arrays::release_float_array_elements,
    arrays::get_float_array_region,
    arrays::set_float_array_region,
    "Float"
);
define_checked_prim_array!(
    jdoubleArray,
    jdouble,
    chk_new_double_array,
    chk_get_double_array_elements,
    chk_release_double_array_elements,
    chk_get_double_array_region,
    chk_set_double_array_region,
    arrays::new_double_array,
    arrays::get_double_array_elements,
    arrays::release_double_array_elements,
    arrays::get_double_array_region,
    arrays::set_double_array_region,
    "Double"
);

unsafe extern "system" fn chk_register_natives(
    env: *mut JNIEnv,
    cls: jclass,
    methods_ptr: *const JniNativeMethod,
    n: jint,
) -> jint {
    if let Some(eb) = check_env_call(env, "RegisterNatives", false, false) {
        check_non_null_ref(eb, "RegisterNatives", cls);
    }
    // SAFETY: Delegating to standard implementation.
    unsafe { native_misc::register_natives(env, cls, methods_ptr, n) }
}
unsafe extern "system" fn chk_unregister_natives(env: *mut JNIEnv, cls: jclass) -> jint {
    if let Some(eb) = check_env_call(env, "UnregisterNatives", false, false) {
        check_non_null_ref(eb, "UnregisterNatives", cls);
    }
    // SAFETY: Delegating to standard implementation.
    unsafe { native_misc::unregister_natives(env, cls) }
}
unsafe extern "system" fn chk_monitor_enter(env: *mut JNIEnv, obj: jobject) -> jint {
    if let Some(eb) = check_env_call(env, "MonitorEnter", false, false) {
        check_non_null_ref(eb, "MonitorEnter", obj);
    }
    // SAFETY: Delegating to standard implementation.
    unsafe { native_misc::monitor_enter(env, obj) }
}
unsafe extern "system" fn chk_monitor_exit(env: *mut JNIEnv, obj: jobject) -> jint {
    if let Some(eb) = check_env_call(env, "MonitorExit", true, false) {
        check_non_null_ref(eb, "MonitorExit", obj);
    }
    // SAFETY: Delegating to standard implementation.
    unsafe { native_misc::monitor_exit(env, obj) }
}
unsafe extern "system" fn chk_get_java_vm(env: *mut JNIEnv, vm: *mut *mut JavaVM) -> jint {
    let _ = check_env_call(env, "GetJavaVM", true, true);
    // SAFETY: Delegating to standard implementation.
    unsafe { native_misc::get_java_vm(env, vm) }
}
unsafe extern "system" fn chk_get_primitive_array_critical(
    env: *mut JNIEnv,
    arr: jarray,
    is_copy: *mut jboolean,
) -> *mut c_void {
    if let Some(eb) = check_env_call(env, "GetPrimitiveArrayCritical", false, true) {
        check_non_null_ref(eb, "GetPrimitiveArrayCritical", arr);
    }
    // SAFETY: Delegating to standard implementation.
    unsafe { arrays::get_primitive_array_critical(env, arr, is_copy) }
}
unsafe extern "system" fn chk_release_primitive_array_critical(
    env: *mut JNIEnv,
    arr: jarray,
    carray: *mut c_void,
    mode: jint,
) {
    let _ = check_env_call(env, "ReleasePrimitiveArrayCritical", true, true);
    // SAFETY: Delegating to standard implementation.
    unsafe { arrays::release_primitive_array_critical(env, arr, carray, mode) }
}
unsafe extern "system" fn chk_new_weak_global_ref(env: *mut JNIEnv, obj: jobject) -> jweak {
    if let Some(eb) = check_env_call(env, "NewWeakGlobalRef", true, false) {
        check_non_null_ref(eb, "NewWeakGlobalRef", obj);
    }
    // SAFETY: Delegating to standard implementation.
    unsafe { references::new_weak_global_ref(env, obj) }
}
unsafe extern "system" fn chk_delete_weak_global_ref(env: *mut JNIEnv, r: jweak) {
    if let Some(eb) = check_env_call(env, "DeleteWeakGlobalRef", true, true)
        && !r.is_null()
        && !eb.runtime.weak_global_refs.is_valid(r)
    {
        warn_jni(
            eb,
            "DeleteWeakGlobalRef called with non-weak or already deleted reference",
        );
    }
    // SAFETY: Delegating to standard implementation.
    unsafe { references::delete_weak_global_ref(env, r) }
}
unsafe extern "system" fn chk_exception_check(env: *mut JNIEnv) -> jboolean {
    let _ = check_env_call(env, "ExceptionCheck", true, true);
    // SAFETY: Delegating to standard implementation.
    unsafe { exceptions::exception_check(env) }
}
unsafe extern "system" fn chk_new_direct_byte_buffer(
    env: *mut JNIEnv,
    addr: *mut c_void,
    cap: jlong,
) -> jobject {
    let _ = check_env_call(env, "NewDirectByteBuffer", false, false);
    // SAFETY: Delegating to standard implementation.
    unsafe { native_misc::new_direct_byte_buffer(env, addr, cap) }
}
unsafe extern "system" fn chk_get_direct_buffer_address(
    env: *mut JNIEnv,
    buf: jobject,
) -> *mut c_void {
    if let Some(eb) = check_env_call(env, "GetDirectBufferAddress", false, false) {
        check_non_null_ref(eb, "GetDirectBufferAddress", buf);
    }
    // SAFETY: Delegating to standard implementation.
    unsafe { native_misc::get_direct_buffer_address(env, buf) }
}
unsafe extern "system" fn chk_get_direct_buffer_capacity(env: *mut JNIEnv, buf: jobject) -> jlong {
    if let Some(eb) = check_env_call(env, "GetDirectBufferCapacity", false, false) {
        check_non_null_ref(eb, "GetDirectBufferCapacity", buf);
    }
    // SAFETY: Delegating to standard implementation.
    unsafe { native_misc::get_direct_buffer_capacity(env, buf) }
}
unsafe extern "system" fn chk_get_object_ref_type(
    env: *mut JNIEnv,
    obj: jobject,
) -> JObjectRefType {
    let _ = check_env_call(env, "GetObjectRefType", true, true);
    // SAFETY: Delegating to standard implementation.
    unsafe { references::get_object_ref_type(env, obj) }
}
unsafe extern "system" fn chk_get_module(env: *mut JNIEnv, cls: jclass) -> jobject {
    if let Some(eb) = check_env_call(env, "GetModule", false, false) {
        check_non_null_ref(eb, "GetModule", cls);
    }
    // SAFETY: Delegating to standard implementation.
    unsafe { version_class::get_module(env, cls) }
}
unsafe extern "system" fn chk_is_virtual_thread(env: *mut JNIEnv, obj: jobject) -> jboolean {
    if let Some(eb) = check_env_call(env, "IsVirtualThread", true, false) {
        check_non_null_ref(eb, "IsVirtualThread", obj);
    }
    // SAFETY: Delegating to standard implementation.
    unsafe { version_class::is_virtual_thread(env, obj) }
}

/// Checked 236-slot `JNINativeInterface_` function table used when `-Xcheck:jni` is enabled.
pub(crate) static CHECKED_JNI_NATIVE_INTERFACE: JniNativeInterface = JniNativeInterface {
    reserved0: null_mut(),
    reserved1: null_mut(),
    reserved2: null_mut(),
    reserved3: null_mut(),
    get_version: chk_get_version,
    define_class: chk_define_class,
    find_class: chk_find_class,
    from_reflected_method: chk_from_reflected_method,
    from_reflected_field: chk_from_reflected_field,
    to_reflected_method: chk_to_reflected_method,
    get_superclass: chk_get_superclass,
    is_assignable_from: chk_is_assignable_from,
    to_reflected_field: chk_to_reflected_field,
    throw: chk_throw,
    throw_new: chk_throw_new,
    exception_occurred: chk_exception_occurred,
    exception_describe: chk_exception_describe,
    exception_clear: chk_exception_clear,
    fatal_error: chk_fatal_error,
    push_local_frame: chk_push_local_frame,
    pop_local_frame: chk_pop_local_frame,
    new_global_ref: chk_new_global_ref,
    delete_global_ref: chk_delete_global_ref,
    delete_local_ref: chk_delete_local_ref,
    is_same_object: chk_is_same_object,
    new_local_ref: chk_new_local_ref,
    ensure_local_capacity: chk_ensure_local_capacity,
    alloc_object: chk_alloc_object,
    new_object: chk_new_object,
    new_object_v: chk_new_object_v,
    new_object_a: chk_new_object_a,
    get_object_class: chk_get_object_class,
    is_instance_of: chk_is_instance_of,
    get_method_id: chk_get_method_id,

    call_object_method: chk_call_object_method,
    call_object_method_v: chk_call_object_method_v,
    call_object_method_a: chk_call_object_method_a,
    call_boolean_method: chk_call_boolean_method,
    call_boolean_method_v: chk_call_boolean_method_v,
    call_boolean_method_a: chk_call_boolean_method_a,
    call_byte_method: chk_call_byte_method,
    call_byte_method_v: chk_call_byte_method_v,
    call_byte_method_a: chk_call_byte_method_a,
    call_char_method: chk_call_char_method,
    call_char_method_v: chk_call_char_method_v,
    call_char_method_a: chk_call_char_method_a,
    call_short_method: chk_call_short_method,
    call_short_method_v: chk_call_short_method_v,
    call_short_method_a: chk_call_short_method_a,
    call_int_method: chk_call_int_method,
    call_int_method_v: chk_call_int_method_v,
    call_int_method_a: chk_call_int_method_a,
    call_long_method: chk_call_long_method,
    call_long_method_v: chk_call_long_method_v,
    call_long_method_a: chk_call_long_method_a,
    call_float_method: chk_call_float_method,
    call_float_method_v: chk_call_float_method_v,
    call_float_method_a: chk_call_float_method_a,
    call_double_method: chk_call_double_method,
    call_double_method_v: chk_call_double_method_v,
    call_double_method_a: chk_call_double_method_a,
    call_void_method: chk_call_void_method,
    call_void_method_v: chk_call_void_method_v,
    call_void_method_a: chk_call_void_method_a,

    call_nonvirtual_object_method: chk_call_nv_object,
    call_nonvirtual_object_method_v: chk_call_nv_object_v,
    call_nonvirtual_object_method_a: chk_call_nv_object_a,
    call_nonvirtual_boolean_method: chk_call_nv_boolean,
    call_nonvirtual_boolean_method_v: chk_call_nv_boolean_v,
    call_nonvirtual_boolean_method_a: chk_call_nv_boolean_a,
    call_nonvirtual_byte_method: chk_call_nv_byte,
    call_nonvirtual_byte_method_v: chk_call_nv_byte_v,
    call_nonvirtual_byte_method_a: chk_call_nv_byte_a,
    call_nonvirtual_char_method: chk_call_nv_char,
    call_nonvirtual_char_method_v: chk_call_nv_char_v,
    call_nonvirtual_char_method_a: chk_call_nv_char_a,
    call_nonvirtual_short_method: chk_call_nv_short,
    call_nonvirtual_short_method_v: chk_call_nv_short_v,
    call_nonvirtual_short_method_a: chk_call_nv_short_a,
    call_nonvirtual_int_method: chk_call_nv_int,
    call_nonvirtual_int_method_v: chk_call_nv_int_v,
    call_nonvirtual_int_method_a: chk_call_nv_int_a,
    call_nonvirtual_long_method: chk_call_nv_long,
    call_nonvirtual_long_method_v: chk_call_nv_long_v,
    call_nonvirtual_long_method_a: chk_call_nv_long_a,
    call_nonvirtual_float_method: chk_call_nv_float,
    call_nonvirtual_float_method_v: chk_call_nv_float_v,
    call_nonvirtual_float_method_a: chk_call_nv_float_a,
    call_nonvirtual_double_method: chk_call_nv_double,
    call_nonvirtual_double_method_v: chk_call_nv_double_v,
    call_nonvirtual_double_method_a: chk_call_nv_double_a,
    call_nonvirtual_void_method: chk_call_nv_void,
    call_nonvirtual_void_method_v: chk_call_nv_void_v,
    call_nonvirtual_void_method_a: chk_call_nv_void_a,

    get_field_id: chk_get_field_id,
    get_object_field: chk_get_object_field,
    get_boolean_field: chk_get_boolean_field,
    get_byte_field: chk_get_byte_field,
    get_char_field: chk_get_char_field,
    get_short_field: chk_get_short_field,
    get_int_field: chk_get_int_field,
    get_long_field: chk_get_long_field,
    get_float_field: chk_get_float_field,
    get_double_field: chk_get_double_field,

    set_object_field: chk_set_object_field,
    set_boolean_field: chk_set_boolean_field,
    set_byte_field: chk_set_byte_field,
    set_char_field: chk_set_char_field,
    set_short_field: chk_set_short_field,
    set_int_field: chk_set_int_field,
    set_long_field: chk_set_long_field,
    set_float_field: chk_set_float_field,
    set_double_field: chk_set_double_field,

    get_static_method_id: chk_get_static_method_id,
    call_static_object_method: chk_call_static_object,
    call_static_object_method_v: chk_call_static_object_v,
    call_static_object_method_a: chk_call_static_object_a,
    call_static_boolean_method: chk_call_static_boolean,
    call_static_boolean_method_v: chk_call_static_boolean_v,
    call_static_boolean_method_a: chk_call_static_boolean_a,
    call_static_byte_method: chk_call_static_byte,
    call_static_byte_method_v: chk_call_static_byte_v,
    call_static_byte_method_a: chk_call_static_byte_a,
    call_static_char_method: chk_call_static_char,
    call_static_char_method_v: chk_call_static_char_v,
    call_static_char_method_a: chk_call_static_char_a,
    call_static_short_method: chk_call_static_short,
    call_static_short_method_v: chk_call_static_short_v,
    call_static_short_method_a: chk_call_static_short_a,
    call_static_int_method: chk_call_static_int,
    call_static_int_method_v: chk_call_static_int_v,
    call_static_int_method_a: chk_call_static_int_a,
    call_static_long_method: chk_call_static_long,
    call_static_long_method_v: chk_call_static_long_v,
    call_static_long_method_a: chk_call_static_long_a,
    call_static_float_method: chk_call_static_float,
    call_static_float_method_v: chk_call_static_float_v,
    call_static_float_method_a: chk_call_static_float_a,
    call_static_double_method: chk_call_static_double,
    call_static_double_method_v: chk_call_static_double_v,
    call_static_double_method_a: chk_call_static_double_a,
    call_static_void_method: chk_call_static_void,
    call_static_void_method_v: chk_call_static_void_v,
    call_static_void_method_a: chk_call_static_void_a,

    get_static_field_id: chk_get_static_field_id,
    get_static_object_field: chk_get_static_object_field,
    get_static_boolean_field: chk_get_static_boolean_field,
    get_static_byte_field: chk_get_static_byte_field,
    get_static_char_field: chk_get_static_char_field,
    get_static_short_field: chk_get_static_short_field,
    get_static_int_field: chk_get_static_int_field,
    get_static_long_field: chk_get_static_long_field,
    get_static_float_field: chk_get_static_float_field,
    get_static_double_field: chk_get_static_double_field,

    set_static_object_field: chk_set_static_object_field,
    set_static_boolean_field: chk_set_static_boolean_field,
    set_static_byte_field: chk_set_static_byte_field,
    set_static_char_field: chk_set_static_char_field,
    set_static_short_field: chk_set_static_short_field,
    set_static_int_field: chk_set_static_int_field,
    set_static_long_field: chk_set_static_long_field,
    set_static_float_field: chk_set_static_float_field,
    set_static_double_field: chk_set_static_double_field,

    new_string: chk_new_string,
    get_string_length: chk_get_string_length,
    get_string_chars: chk_get_string_chars,
    release_string_chars: chk_release_string_chars,
    new_string_utf: chk_new_string_utf,
    get_string_utf_length: chk_get_string_utf_length,
    get_string_utf_chars: chk_get_string_utf_chars,
    release_string_utf_chars: chk_release_string_utf_chars,

    get_array_length: chk_get_array_length,
    new_object_array: chk_new_object_array,
    get_object_array_element: chk_get_object_array_element,
    set_object_array_element: chk_set_object_array_element,

    new_boolean_array: chk_new_boolean_array,
    new_byte_array: chk_new_byte_array,
    new_char_array: chk_new_char_array,
    new_short_array: chk_new_short_array,
    new_int_array: chk_new_int_array,
    new_long_array: chk_new_long_array,
    new_float_array: chk_new_float_array,
    new_double_array: chk_new_double_array,

    get_boolean_array_elements: chk_get_boolean_array_elements,
    get_byte_array_elements: chk_get_byte_array_elements,
    get_char_array_elements: chk_get_char_array_elements,
    get_short_array_elements: chk_get_short_array_elements,
    get_int_array_elements: chk_get_int_array_elements,
    get_long_array_elements: chk_get_long_array_elements,
    get_float_array_elements: chk_get_float_array_elements,
    get_double_array_elements: chk_get_double_array_elements,

    release_boolean_array_elements: chk_release_boolean_array_elements,
    release_byte_array_elements: chk_release_byte_array_elements,
    release_char_array_elements: chk_release_char_array_elements,
    release_short_array_elements: chk_release_short_array_elements,
    release_int_array_elements: chk_release_int_array_elements,
    release_long_array_elements: chk_release_long_array_elements,
    release_float_array_elements: chk_release_float_array_elements,
    release_double_array_elements: chk_release_double_array_elements,

    get_boolean_array_region: chk_get_boolean_array_region,
    get_byte_array_region: chk_get_byte_array_region,
    get_char_array_region: chk_get_char_array_region,
    get_short_array_region: chk_get_short_array_region,
    get_int_array_region: chk_get_int_array_region,
    get_long_array_region: chk_get_long_array_region,
    get_float_array_region: chk_get_float_array_region,
    get_double_array_region: chk_get_double_array_region,

    set_boolean_array_region: chk_set_boolean_array_region,
    set_byte_array_region: chk_set_byte_array_region,
    set_char_array_region: chk_set_char_array_region,
    set_short_array_region: chk_set_short_array_region,
    set_int_array_region: chk_set_int_array_region,
    set_long_array_region: chk_set_long_array_region,
    set_float_array_region: chk_set_float_array_region,
    set_double_array_region: chk_set_double_array_region,

    register_natives: chk_register_natives,
    unregister_natives: chk_unregister_natives,
    monitor_enter: chk_monitor_enter,
    monitor_exit: chk_monitor_exit,
    get_java_vm: chk_get_java_vm,
    get_string_region: chk_get_string_region,
    get_string_utf_region: chk_get_string_utf_region,
    get_primitive_array_critical: chk_get_primitive_array_critical,
    release_primitive_array_critical: chk_release_primitive_array_critical,
    get_string_critical: chk_get_string_critical,
    release_string_critical: chk_release_string_critical,
    new_weak_global_ref: chk_new_weak_global_ref,
    delete_weak_global_ref: chk_delete_weak_global_ref,
    exception_check: chk_exception_check,
    new_direct_byte_buffer: chk_new_direct_byte_buffer,
    get_direct_buffer_address: chk_get_direct_buffer_address,
    get_direct_buffer_capacity: chk_get_direct_buffer_capacity,
    get_object_ref_type: chk_get_object_ref_type,
    get_module: chk_get_module,
    is_virtual_thread: chk_is_virtual_thread,
    get_string_utf_length_as_long: chk_get_string_utf_length_as_long,
};
