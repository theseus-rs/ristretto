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
    arrays, env_ref, exceptions, ffi_guard, fields, methods, native_misc, objects, references,
    reflection, run_async, strings, version_class,
};
use crate::jni::references::classify_ref;
use crate::jni::state::{ActiveArrayBuffer, ActiveStringBuffer, JniEnvBox, PrimitiveArrayKind};
use crate::jni::types::{
    JNI_ABORT, JNI_COMMIT, JNI_ERR, JNI_FALSE, JNIEnv, JObjectRefType, JValue, JavaVM,
    JniNativeInterface, JniNativeMethod, jarray, jboolean, jbooleanArray, jbyte, jbyteArray, jchar,
    jcharArray, jclass, jdouble, jdoubleArray, jfieldID, jfloat, jfloatArray, jint, jintArray,
    jlong, jlongArray, jmethodID, jobject, jobjectArray, jshort, jshortArray, jsize, jstring,
    jthrowable, jweak,
};
use ristretto_classfile::{BaseType, CONSTRUCTOR_NAME, FieldType};
use ristretto_classloader::{Class, FlatReference, GcObject, Value};
use ristretto_intrinsics::java::lang::class::get_class_no_init;
use ristretto_types::VM as _;
use std::ffi::{CStr, VaList, c_char, c_void};
use std::io::Write;
use std::ptr::{null, null_mut};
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
        warn_jni_stderr(message);
    }
}

/// Emits a `-Xcheck:jni` warning directly to process stderr (used when `JNIEnv*` is `NULL`).
fn warn_jni_stderr(message: &str) {
    let line = format!("WARNING in native method: {message}\n");
    let mut stderr = std::io::stderr().lock();
    let _ = stderr.write_all(line.as_bytes());
    let _ = stderr.flush();
}

/// Validates non-null `JNIEnv*`, thread affinity, optional pending-exception rules, and optional
/// critical-section rules.
fn check_env_call<'a>(
    env: *mut JNIEnv,
    func_name: &str,
    allow_pending_exception: bool,
    allow_in_critical: bool,
) -> Option<&'a JniEnvBox> {
    if env.is_null() {
        warn_jni_stderr(&format!("NULL JNIEnv* passed to {func_name}"));
        return None;
    }
    // SAFETY: `env` is a non-null JNIEnv* passed by native code.
    let env_box = unsafe { env_ref(env) }?;
    if *env_box.owner_os_thread.lock() != std::thread::current().id() {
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

/// Checks that an optional (nullable) `jobject` handle is live when non-null.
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

/// Checks that a required (non-null per JNI spec) `jobject` handle is non-null and live.
fn check_required_ref(env: &JniEnvBox, func_name: &str, arg_name: &str, handle: jobject) {
    if handle.is_null() {
        warn_jni(env, &format!("NULL {arg_name} passed to {func_name}"));
        return;
    }
    check_non_null_ref(env, func_name, handle);
}

/// Checks that a required `jclass` handle is non-null, live, and actually a `java.lang.Class`.
fn check_required_class(env: &JniEnvBox, func_name: &str, arg_name: &str, handle: jclass) {
    if handle.is_null() {
        warn_jni(env, &format!("NULL {arg_name} passed to {func_name}"));
        return;
    }
    check_non_null_ref(env, func_name, handle);
    if let Some(gc_obj) = env.resolve_object(handle)
        && !gc_obj
            .as_object_view()
            .is_ok_and(|view| view.class().name() == "java/lang/Class")
    {
        warn_jni(
            env,
            &format!("Non-Class object passed as {arg_name} to {func_name}"),
        );
    }
}

/// Checks that a required `jstring` handle is non-null, live, and actually a `java.lang.String`.
fn check_required_string(env: &JniEnvBox, func_name: &str, handle: jstring) {
    if handle.is_null() {
        warn_jni(env, &format!("NULL jstring passed to {func_name}"));
        return;
    }
    check_non_null_ref(env, func_name, handle);
    if let Some(gc_obj) = env.resolve_object(handle)
        && !gc_obj
            .as_object_view()
            .is_ok_and(|view| view.class().name() == "java/lang/String")
    {
        warn_jni(
            env,
            &format!("Non-String object passed as jstring to {func_name}"),
        );
    }
}

/// Checks that a required `jthrowable` handle is non-null, live, and extends `java.lang.Throwable`.
fn check_required_throwable(env: &JniEnvBox, func_name: &str, handle: jthrowable) {
    if handle.is_null() {
        warn_jni(env, &format!("NULL jthrowable passed to {func_name}"));
        return;
    }
    check_non_null_ref(env, func_name, handle);
    if let Some(gc_obj) = env.resolve_object(handle)
        && !gc_obj
            .as_object_view()
            .is_ok_and(|view| exceptions::is_throwable_class(view.class()))
    {
        warn_jni(env, &format!("Non-Throwable object passed to {func_name}"));
    }
}

/// Checks that a required `jarray` handle is non-null, live, and actually a Java array.
fn check_required_array(env: &JniEnvBox, func_name: &str, handle: jarray) {
    if handle.is_null() {
        warn_jni(env, &format!("NULL jarray passed to {func_name}"));
        return;
    }
    check_non_null_ref(env, func_name, handle);
    if let Some(gc_obj) = env.resolve_object(handle)
        && matches!(gc_obj.as_reference(), Ok(FlatReference::Object(_)))
    {
        warn_jni(env, &format!("Non-array object passed to {func_name}"));
    }
}

/// Checks that a required `jobjectArray` handle is non-null, live, and an object array.
fn check_required_object_array(env: &JniEnvBox, func_name: &str, handle: jobjectArray) {
    if handle.is_null() {
        warn_jni(env, &format!("NULL jobjectArray passed to {func_name}"));
        return;
    }
    check_non_null_ref(env, func_name, handle);
    if let Some(gc_obj) = env.resolve_object(handle)
        && !matches!(gc_obj.as_reference(), Ok(FlatReference::Array(_)))
    {
        warn_jni(env, &format!("Non-object-array passed to {func_name}"));
    }
}

/// Checks that a required `jarray` handle is non-null, live, and a primitive array.
fn check_any_primitive_array(env: &JniEnvBox, func_name: &str, handle: jarray) {
    if handle.is_null() {
        warn_jni(env, &format!("NULL jarray passed to {func_name}"));
        return;
    }
    check_non_null_ref(env, func_name, handle);
    if let Some(gc_obj) = env.resolve_object(handle)
        && arrays::primitive_array_kind(&gc_obj).is_none()
    {
        warn_jni(env, &format!("Non-primitive array passed to {func_name}"));
    }
}

/// Synchronous class hierarchy assignability check (`sub` implements or subclasses `sup`).
fn is_class_assignable_sync(sub: &Arc<Class>, sup: &Arc<Class>) -> bool {
    if Arc::ptr_eq(sub, sup) || sup.name() == "java/lang/Object" {
        return true;
    }
    if let Ok(interfaces) = sub.interfaces() {
        for iface in interfaces {
            if is_class_assignable_sync(&iface, sup) {
                return true;
            }
        }
    }
    if let Ok(Some(parent)) = sub.parent() {
        return is_class_assignable_sync(&parent, sup);
    }
    false
}

/// Checks whether a class hierarchy contains a class/interface named `target_name`.
fn is_named_class_assignable_sync(sub: &Arc<Class>, target_name: &str) -> bool {
    if sub.name() == target_name || target_name == "java/lang/Object" {
        return true;
    }
    if let Ok(interfaces) = sub.interfaces() {
        for iface in interfaces {
            if is_named_class_assignable_sync(&iface, target_name) {
                return true;
            }
        }
    }
    if let Ok(Some(parent)) = sub.parent() {
        return is_named_class_assignable_sync(&parent, target_name);
    }
    false
}

/// Checks that an instance call/field receiver object is compatible with `declaring_class`.
fn check_receiver_compatible(
    eb: &JniEnvBox,
    func_name: &str,
    obj: jobject,
    declaring_class: &Arc<Class>,
) {
    if let Some(gc_obj) = eb.resolve_object(obj) {
        let compatible = match gc_obj.as_object_view() {
            Ok(view) => is_class_assignable_sync(view.class(), declaring_class),
            Err(_) => {
                // Arrays are instances of `java.lang.Object`, `Cloneable`, and `Serializable`.
                matches!(
                    declaring_class.name(),
                    "java/lang/Object" | "java/lang/Cloneable" | "java/io/Serializable"
                )
            }
        };
        if !compatible {
            warn_jni(
                eb,
                &format!(
                    "Receiver object is not compatible with declaring class {} in {func_name}",
                    declaring_class.name()
                ),
            );
        }
    }
}

/// Checks that a non-null `jobject` written to an object/array field is compatible with `field_type`.
fn check_object_field_value_compatible(
    eb: &JniEnvBox,
    func_name: &str,
    field_type: &FieldType,
    value: jobject,
) {
    if value.is_null() {
        return;
    }
    let Some(gc_obj) = eb.resolve_object(value) else {
        return;
    };
    match field_type {
        FieldType::Object(target_name) => {
            let target_str = target_name.to_str_lossy();
            let compatible = match gc_obj.as_object_view() {
                Ok(view) => is_named_class_assignable_sync(view.class(), target_str.as_ref()),
                Err(_) => matches!(
                    target_str.as_ref(),
                    "java/lang/Object" | "java/lang/Cloneable" | "java/io/Serializable"
                ),
            };
            if !compatible {
                warn_jni(
                    eb,
                    &format!(
                        "Value object is not assignable to field type {target_str} in {func_name}"
                    ),
                );
            }
        }
        FieldType::Array(_) => {
            if matches!(gc_obj.as_reference(), Ok(FlatReference::Object(_))) {
                warn_jni(
                    eb,
                    &format!("Non-array value assigned to array field in {func_name}"),
                );
            }
        }
        FieldType::Base(_) => {}
    }
}

/// Checks whether a pre-resolved `jstring` shares the same backing `value` array as `expected_backing`
/// (handles `new String(s1)` which shares the backing array with `s1` under `GetStringCritical`).
fn resolved_string_matches_backing(
    resolved: Option<&GcObject>,
    expected_backing: &GcObject,
) -> bool {
    resolved.is_some_and(|obj| {
        obj.as_object_view()
            .ok()
            .and_then(|view| view.value("value").ok())
            .is_some_and(
                |val| matches!(val, Value::Object(Some(arr)) if arr.ptr_eq(expected_backing)),
            )
    })
}

/// Checks local reference capacity warnings after creating a non-null local reference.
fn check_local_capacity(env: *mut JNIEnv, func_name: &str, res: jobject) {
    if res.is_null() {
        return;
    }
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(eb) = (unsafe { env_ref(env) }) else {
        return;
    };
    let (count, cap) = eb.local_refs.lock().top_frame_count();
    if count > cap && (count == cap + 1 || count.is_multiple_of(32)) {
        warn_jni(
            eb,
            &format!("JNI local refs: {count}, exceeds capacity: {cap} in {func_name}"),
        );
    }
}

/// Validates a JNI array release `mode` argument (`0`, `JNI_COMMIT`, or `JNI_ABORT`).
fn check_release_mode(eb: &JniEnvBox, func_name: &str, mode: jint) {
    if mode != 0 && mode != JNI_COMMIT && mode != JNI_ABORT {
        warn_jni(
            eb,
            &format!("Invalid release mode {mode} passed to {func_name}"),
        );
    }
}

#[derive(Clone, Copy)]
enum ExpectedReturnType {
    Constructor,
    Void,
    Object,
    Boolean,
    Byte,
    Char,
    Short,
    Int,
    Long,
    Float,
    Double,
}

impl ExpectedReturnType {
    fn matches(self, method: &ristretto_classloader::Method) -> bool {
        match self {
            Self::Constructor => {
                method.name() == CONSTRUCTOR_NAME && method.return_type().is_none()
            }
            Self::Void => method.return_type().is_none(),
            Self::Object => matches!(
                method.return_type(),
                Some(FieldType::Object(_) | FieldType::Array(_))
            ),
            Self::Boolean => matches!(
                method.return_type(),
                Some(FieldType::Base(BaseType::Boolean))
            ),
            Self::Byte => matches!(method.return_type(), Some(FieldType::Base(BaseType::Byte))),
            Self::Char => matches!(method.return_type(), Some(FieldType::Base(BaseType::Char))),
            Self::Short => matches!(method.return_type(), Some(FieldType::Base(BaseType::Short))),
            Self::Int => matches!(method.return_type(), Some(FieldType::Base(BaseType::Int))),
            Self::Long => matches!(method.return_type(), Some(FieldType::Base(BaseType::Long))),
            Self::Float => matches!(method.return_type(), Some(FieldType::Base(BaseType::Float))),
            Self::Double => matches!(
                method.return_type(),
                Some(FieldType::Base(BaseType::Double))
            ),
        }
    }
}

#[derive(Clone, Copy)]
enum ExpectedFieldType {
    Object,
    Boolean,
    Byte,
    Char,
    Short,
    Int,
    Long,
    Float,
    Double,
}

impl ExpectedFieldType {
    fn matches(self, field_type: &FieldType) -> bool {
        match self {
            Self::Object => matches!(field_type, FieldType::Object(_) | FieldType::Array(_)),
            Self::Boolean => matches!(field_type, FieldType::Base(BaseType::Boolean)),
            Self::Byte => matches!(field_type, FieldType::Base(BaseType::Byte)),
            Self::Char => matches!(field_type, FieldType::Base(BaseType::Char)),
            Self::Short => matches!(field_type, FieldType::Base(BaseType::Short)),
            Self::Int => matches!(field_type, FieldType::Base(BaseType::Int)),
            Self::Long => matches!(field_type, FieldType::Base(BaseType::Long)),
            Self::Float => matches!(field_type, FieldType::Base(BaseType::Float)),
            Self::Double => matches!(field_type, FieldType::Base(BaseType::Double)),
        }
    }
}

/// Validates a `jmethodID` against the VM's `IdRegistry`, checking static/instance kind and
/// expected return type. Returns `false` if `mid` is a non-null unregistered pointer (caller MUST
/// NOT delegate to avoid dereferencing a bogus pointer); returns `true` for `NULL` after warning
/// so delegation throws `NullPointerException` identically to unchecked mode.
fn validate_method_id(
    eb: &JniEnvBox,
    func_name: &str,
    mid: jmethodID,
    expected_static: bool,
    expected_return: ExpectedReturnType,
    instance_receiver: Option<jobject>,
) -> bool {
    if mid.is_null() {
        warn_jni(eb, &format!("Invalid jmethodID passed to {func_name}"));
        return true;
    }
    if !eb.runtime.ids.contains_method(mid) {
        warn_jni(eb, &format!("Invalid jmethodID passed to {func_name}"));
        return false;
    }
    // SAFETY: `contains_method(mid)` verified `mid` was issued by this live `IdRegistry`.
    if let Some(entry) = unsafe { eb.runtime.ids.resolve_method(mid) } {
        if entry.is_static != expected_static {
            warn_jni(
                eb,
                &format!("Static/instance mismatch for jmethodID passed to {func_name}"),
            );
        }
        if !expected_return.matches(&entry.method) {
            warn_jni(
                eb,
                &format!("Return type mismatch for jmethodID passed to {func_name}"),
            );
        }
        if !expected_static && let Some(obj) = instance_receiver {
            check_receiver_compatible(eb, func_name, obj, &entry.declaring_class);
        }
    }
    true
}

/// Validates object reference elements inside a `JValue*` argument array for `*A` calls.
/// Assumes `mid` has already been verified via [`validate_method_id`].
unsafe fn check_jvalue_object_args(
    eb: &JniEnvBox,
    func_name: &str,
    mid: jmethodID,
    args: *const JValue,
) {
    if mid.is_null() {
        return;
    }
    // SAFETY: Caller verified `mid` via `validate_method_id`.
    let Some(entry) = (unsafe { eb.runtime.ids.resolve_method(mid) }) else {
        return;
    };
    let params = entry.method.parameters();
    if args.is_null() {
        if !params.is_empty() {
            warn_jni(eb, &format!("NULL jvalue* args passed to {func_name}"));
        }
        return;
    }
    for (i, param) in params.iter().enumerate() {
        if matches!(param, FieldType::Object(_) | FieldType::Array(_)) {
            // SAFETY: Caller passes at least `params.len()` `JValue` elements.
            let obj = unsafe { (*args.add(i)).l };
            check_non_null_ref(eb, func_name, obj);
        }
    }
}

/// Validates a `jfieldID` against the VM's `IdRegistry`, checking static/instance kind, expected
/// field type, optional receiver compatibility, and optional assigned object compatibility.
/// Returns `false` if `fid` is a non-null unregistered pointer; returns `true` for `NULL` after
/// warning so delegation throws `NullPointerException` identically to unchecked mode.
fn validate_field_id(
    eb: &JniEnvBox,
    func_name: &str,
    fid: jfieldID,
    expected_static: bool,
    expected_type: ExpectedFieldType,
    instance_receiver: Option<jobject>,
    assigned_object: Option<jobject>,
) -> bool {
    if fid.is_null() {
        warn_jni(eb, &format!("Invalid jfieldID passed to {func_name}"));
        return true;
    }
    if !eb.runtime.ids.contains_field(fid) {
        warn_jni(eb, &format!("Invalid jfieldID passed to {func_name}"));
        return false;
    }
    // SAFETY: `contains_field(fid)` verified `fid` was issued by this live `IdRegistry`.
    if let Some(entry) = unsafe { eb.runtime.ids.resolve_field(fid) } {
        if entry.is_static != expected_static {
            warn_jni(
                eb,
                &format!("Static/instance mismatch for jfieldID passed to {func_name}"),
            );
        }
        if !expected_type.matches(entry.field.field_type()) {
            warn_jni(
                eb,
                &format!("Field type mismatch for jfieldID passed to {func_name}"),
            );
        }
        if !expected_static && let Some(obj) = instance_receiver {
            check_receiver_compatible(eb, func_name, obj, &entry.declaring_class);
        }
        if let Some(val) = assigned_object {
            check_object_field_value_compatible(eb, func_name, entry.field.field_type(), val);
        }
    }
    true
}

/// Checks that a non-null `arr` handle actually refers to a primitive array of `expected` kind.
fn check_primitive_array_kind(
    eb: &JniEnvBox,
    func_name: &str,
    arr: jarray,
    expected: PrimitiveArrayKind,
) {
    if let Some(gc_obj) = eb.resolve_object(arr)
        && arrays::primitive_array_kind(&gc_obj) != Some(expected)
    {
        warn_jni(
            eb,
            &format!("Array type mismatch: expected {expected:?} array in {func_name}"),
        );
    }
}

unsafe extern "system" fn chk_get_version(env: *mut JNIEnv) -> jint {
    ffi_guard(0, || {
        let _ = check_env_call(env, "GetVersion", true, false);
        // SAFETY: Delegating to standard implementation.
        unsafe { version_class::get_version(env) }
    })
}

unsafe extern "system" fn chk_define_class(
    env: *mut JNIEnv,
    name: *const c_char,
    loader: jobject,
    buf: *const jbyte,
    len: jsize,
) -> jclass {
    ffi_guard(null_mut(), || {
        if let Some(eb) = check_env_call(env, "DefineClass", false, false) {
            check_non_null_ref(eb, "DefineClass", loader);
            if buf.is_null() && len > 0 {
                warn_jni(eb, "NULL buffer passed to DefineClass with positive length");
            }
        }
        // SAFETY: Delegating to standard implementation.
        let res = unsafe { version_class::define_class(env, name, loader, buf, len) };
        check_local_capacity(env, "DefineClass", res);
        res
    })
}

unsafe extern "system" fn chk_find_class(env: *mut JNIEnv, name: *const c_char) -> jclass {
    ffi_guard(null_mut(), || {
        if let Some(eb) = check_env_call(env, "FindClass", false, false)
            && name.is_null()
        {
            warn_jni(eb, "NULL class name passed to FindClass");
        }
        // SAFETY: Delegating to standard implementation.
        let res = unsafe { version_class::find_class(env, name) };
        check_local_capacity(env, "FindClass", res);
        res
    })
}

unsafe extern "system" fn chk_from_reflected_method(
    env: *mut JNIEnv,
    method: jobject,
) -> jmethodID {
    ffi_guard(null_mut(), || {
        if let Some(eb) = check_env_call(env, "FromReflectedMethod", false, false) {
            check_required_ref(eb, "FromReflectedMethod", "method", method);
        }
        // SAFETY: Delegating to standard implementation.
        unsafe { reflection::from_reflected_method(env, method) }
    })
}

unsafe extern "system" fn chk_from_reflected_field(env: *mut JNIEnv, field: jobject) -> jfieldID {
    ffi_guard(null_mut(), || {
        if let Some(eb) = check_env_call(env, "FromReflectedField", false, false) {
            check_required_ref(eb, "FromReflectedField", "field", field);
        }
        // SAFETY: Delegating to standard implementation.
        unsafe { reflection::from_reflected_field(env, field) }
    })
}

unsafe extern "system" fn chk_to_reflected_method(
    env: *mut JNIEnv,
    cls: jclass,
    mid: jmethodID,
    is_static: jboolean,
) -> jobject {
    ffi_guard(null_mut(), || {
        if let Some(eb) = check_env_call(env, "ToReflectedMethod", false, false) {
            check_required_class(eb, "ToReflectedMethod", "jclass", cls);
            if mid.is_null() {
                warn_jni(eb, "Invalid jmethodID passed to ToReflectedMethod");
            } else if !eb.runtime.ids.contains_method(mid) {
                warn_jni(eb, "Invalid jmethodID passed to ToReflectedMethod");
                return null_mut();
            } else if let Some(entry) =
                // SAFETY: `contains_method(mid)` verified `mid` is registered.
                unsafe { eb.runtime.ids.resolve_method(mid) }
                && entry.is_static != (is_static != 0)
            {
                warn_jni(
                    eb,
                    "Static/instance mismatch for isStatic argument in ToReflectedMethod",
                );
            }
        } else {
            return null_mut();
        }
        // SAFETY: Delegating to standard implementation after verifying `mid` is null or registered.
        let res = unsafe { reflection::to_reflected_method(env, cls, mid, is_static) };
        check_local_capacity(env, "ToReflectedMethod", res);
        res
    })
}

unsafe extern "system" fn chk_get_superclass(env: *mut JNIEnv, sub: jclass) -> jclass {
    ffi_guard(null_mut(), || {
        if let Some(eb) = check_env_call(env, "GetSuperclass", false, false) {
            check_required_class(eb, "GetSuperclass", "jclass", sub);
        }
        // SAFETY: Delegating to standard implementation.
        let res = unsafe { version_class::get_superclass(env, sub) };
        check_local_capacity(env, "GetSuperclass", res);
        res
    })
}

unsafe extern "system" fn chk_is_assignable_from(
    env: *mut JNIEnv,
    sub: jclass,
    sup: jclass,
) -> jboolean {
    ffi_guard(JNI_FALSE, || {
        if let Some(eb) = check_env_call(env, "IsAssignableFrom", false, false) {
            check_required_class(eb, "IsAssignableFrom", "sub jclass", sub);
            check_required_class(eb, "IsAssignableFrom", "sup jclass", sup);
        }
        // SAFETY: Delegating to standard implementation.
        unsafe { version_class::is_assignable_from(env, sub, sup) }
    })
}

unsafe extern "system" fn chk_to_reflected_field(
    env: *mut JNIEnv,
    cls: jclass,
    fid: jfieldID,
    is_static: jboolean,
) -> jobject {
    ffi_guard(null_mut(), || {
        if let Some(eb) = check_env_call(env, "ToReflectedField", false, false) {
            check_required_class(eb, "ToReflectedField", "jclass", cls);
            if fid.is_null() {
                warn_jni(eb, "Invalid jfieldID passed to ToReflectedField");
            } else if !eb.runtime.ids.contains_field(fid) {
                warn_jni(eb, "Invalid jfieldID passed to ToReflectedField");
                return null_mut();
            } else if let Some(entry) =
                // SAFETY: `contains_field(fid)` verified `fid` is registered.
                unsafe { eb.runtime.ids.resolve_field(fid) }
                && entry.is_static != (is_static != 0)
            {
                warn_jni(
                    eb,
                    "Static/instance mismatch for isStatic argument in ToReflectedField",
                );
            }
        } else {
            return null_mut();
        }
        // SAFETY: Delegating to standard implementation after verifying `fid` is null or registered.
        let res = unsafe { reflection::to_reflected_field(env, cls, fid, is_static) };
        check_local_capacity(env, "ToReflectedField", res);
        res
    })
}

unsafe extern "system" fn chk_throw(env: *mut JNIEnv, obj: jthrowable) -> jint {
    ffi_guard(JNI_ERR, || {
        if let Some(eb) = check_env_call(env, "Throw", false, false) {
            check_required_throwable(eb, "Throw", obj);
        }
        // SAFETY: Delegating to standard implementation.
        unsafe { exceptions::throw(env, obj) }
    })
}

unsafe extern "system" fn chk_throw_new(
    env: *mut JNIEnv,
    clazz: jclass,
    msg: *const c_char,
) -> jint {
    ffi_guard(JNI_ERR, || {
        if let Some(eb) = check_env_call(env, "ThrowNew", false, false) {
            check_required_class(eb, "ThrowNew", "jclass", clazz);
            if let Some(gc_obj) = eb.resolve_object(clazz)
                && gc_obj
                    .as_object_view()
                    .is_ok_and(|view| view.class().name() == "java/lang/Class")
            {
                let thread = Arc::clone(&eb.thread);
                let val = Value::Object(Some(gc_obj));
                if let Ok(cls) =
                    run_async(eb, async move { get_class_no_init(&*thread, &val).await })
                    && !exceptions::is_throwable_class(&cls)
                {
                    warn_jni(eb, "Non-Throwable jclass passed to ThrowNew");
                }
            }
        }
        // SAFETY: Delegating to standard implementation.
        unsafe { exceptions::throw_new(env, clazz, msg) }
    })
}

unsafe extern "system" fn chk_exception_occurred(env: *mut JNIEnv) -> jthrowable {
    ffi_guard(null_mut(), || {
        let _ = check_env_call(env, "ExceptionOccurred", true, false);
        // SAFETY: Delegating to standard implementation.
        let res = unsafe { exceptions::exception_occurred(env) };
        check_local_capacity(env, "ExceptionOccurred", res);
        res
    })
}

unsafe extern "system" fn chk_exception_describe(env: *mut JNIEnv) {
    ffi_guard((), || {
        let _ = check_env_call(env, "ExceptionDescribe", true, false);
        // SAFETY: Delegating to standard implementation.
        unsafe { exceptions::exception_describe(env) }
    });
}

unsafe extern "system" fn chk_exception_clear(env: *mut JNIEnv) {
    ffi_guard((), || {
        let _ = check_env_call(env, "ExceptionClear", true, false);
        // SAFETY: Delegating to standard implementation.
        unsafe { exceptions::exception_clear(env) }
    });
}

unsafe extern "system" fn chk_fatal_error(env: *mut JNIEnv, msg: *const c_char) {
    ffi_guard((), || {
        let _ = check_env_call(env, "FatalError", true, true);
        // SAFETY: Delegating to standard implementation.
        unsafe { exceptions::fatal_error(env, msg) }
    });
}

unsafe extern "system" fn chk_push_local_frame(env: *mut JNIEnv, capacity: jint) -> jint {
    ffi_guard(JNI_ERR, || {
        let _ = check_env_call(env, "PushLocalFrame", true, false);
        // SAFETY: Delegating to standard implementation.
        unsafe { references::push_local_frame(env, capacity) }
    })
}

unsafe extern "system" fn chk_pop_local_frame(env: *mut JNIEnv, result: jobject) -> jobject {
    ffi_guard(null_mut(), || {
        if let Some(eb) = check_env_call(env, "PopLocalFrame", true, false) {
            check_non_null_ref(eb, "PopLocalFrame", result);
            if !eb.local_refs.lock().can_pop_user_frame() {
                warn_jni(
                    eb,
                    "PopLocalFrame called without matching PushLocalFrame (root frame underflow)",
                );
            }
        }
        // SAFETY: Delegating to standard implementation.
        let res = unsafe { references::pop_local_frame(env, result) };
        check_local_capacity(env, "PopLocalFrame", res);
        res
    })
}

unsafe extern "system" fn chk_new_global_ref(env: *mut JNIEnv, lobj: jobject) -> jobject {
    ffi_guard(null_mut(), || {
        if let Some(eb) = check_env_call(env, "NewGlobalRef", false, false) {
            check_non_null_ref(eb, "NewGlobalRef", lobj);
        }
        // SAFETY: Delegating to standard implementation.
        unsafe { references::new_global_ref(env, lobj) }
    })
}

unsafe extern "system" fn chk_delete_global_ref(env: *mut JNIEnv, gref: jobject) {
    ffi_guard((), || {
        if let Some(eb) = check_env_call(env, "DeleteGlobalRef", true, false)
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
    });
}

unsafe extern "system" fn chk_delete_local_ref(env: *mut JNIEnv, obj: jobject) {
    ffi_guard((), || {
        if let Some(eb) = check_env_call(env, "DeleteLocalRef", true, false)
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
    });
}

unsafe extern "system" fn chk_is_same_object(
    env: *mut JNIEnv,
    obj1: jobject,
    obj2: jobject,
) -> jboolean {
    ffi_guard(JNI_FALSE, || {
        if let Some(eb) = check_env_call(env, "IsSameObject", false, false) {
            check_non_null_ref(eb, "IsSameObject", obj1);
            check_non_null_ref(eb, "IsSameObject", obj2);
        }
        // SAFETY: Delegating to standard implementation.
        unsafe { references::is_same_object(env, obj1, obj2) }
    })
}

unsafe extern "system" fn chk_new_local_ref(env: *mut JNIEnv, r: jobject) -> jobject {
    ffi_guard(null_mut(), || {
        if let Some(eb) = check_env_call(env, "NewLocalRef", false, false) {
            check_non_null_ref(eb, "NewLocalRef", r);
        }
        // SAFETY: Delegating to standard implementation.
        let res = unsafe { references::new_local_ref(env, r) };
        check_local_capacity(env, "NewLocalRef", res);
        res
    })
}

unsafe extern "system" fn chk_ensure_local_capacity(env: *mut JNIEnv, cap: jint) -> jint {
    ffi_guard(JNI_ERR, || {
        let _ = check_env_call(env, "EnsureLocalCapacity", false, false);
        // SAFETY: Delegating to standard implementation.
        unsafe { references::ensure_local_capacity(env, cap) }
    })
}

unsafe extern "system" fn chk_alloc_object(env: *mut JNIEnv, clazz: jclass) -> jobject {
    ffi_guard(null_mut(), || {
        if let Some(eb) = check_env_call(env, "AllocObject", false, false) {
            check_required_class(eb, "AllocObject", "jclass", clazz);
        }
        // SAFETY: Delegating to standard implementation.
        let res = unsafe { objects::alloc_object(env, clazz) };
        check_local_capacity(env, "AllocObject", res);
        res
    })
}

/// Validates that a constructor `jmethodID` belongs to `clazz` when both resolve cleanly.
fn check_constructor_class_match(eb: &JniEnvBox, func_name: &str, clazz: jclass, mid: jmethodID) {
    if mid.is_null() {
        return;
    }
    // SAFETY: Caller verified `mid` via `validate_method_id`.
    let Some(entry) = (unsafe { eb.runtime.ids.resolve_method(mid) }) else {
        return;
    };
    if let Some(gc_obj) = eb.resolve_object(clazz)
        && gc_obj
            .as_object_view()
            .is_ok_and(|view| view.class().name() == "java/lang/Class")
    {
        let thread = Arc::clone(&eb.thread);
        let val = Value::Object(Some(gc_obj));
        if let Ok(cls) = run_async(eb, async move { get_class_no_init(&*thread, &val).await })
            && !Arc::ptr_eq(&entry.declaring_class, &cls)
        {
            warn_jni(
                eb,
                &format!("Constructor jmethodID does not belong to jclass in {func_name}"),
            );
        }
    }
}

unsafe fn chk_new_object_v_named(
    env: *mut JNIEnv,
    clazz: jclass,
    mid: jmethodID,
    args: VaList<'_>,
    func_name: &str,
) -> jobject {
    ffi_guard(null_mut(), || {
        let Some(eb) = check_env_call(env, func_name, false, false) else {
            return null_mut();
        };
        check_required_class(eb, func_name, "jclass", clazz);
        if !validate_method_id(
            eb,
            func_name,
            mid,
            false,
            ExpectedReturnType::Constructor,
            None,
        ) {
            return null_mut();
        }
        check_constructor_class_match(eb, func_name, clazz, mid);
        // SAFETY: Delegating to standard implementation after verifying `mid` is null or registered.
        let res = unsafe { objects::new_object_v(env, clazz, mid, args) };
        check_local_capacity(env, func_name, res);
        res
    })
}

unsafe extern "C" fn chk_new_object(
    env: *mut JNIEnv,
    clazz: jclass,
    mid: jmethodID,
    args: ...
) -> jobject {
    // SAFETY: Forward C variadics with exact diagnostic name `"NewObject"`.
    unsafe { chk_new_object_v_named(env, clazz, mid, args, "NewObject") }
}

unsafe extern "system" fn chk_new_object_v(
    env: *mut JNIEnv,
    clazz: jclass,
    mid: jmethodID,
    args: VaList<'_>,
) -> jobject {
    // SAFETY: Forward `VaList` with exact diagnostic name `"NewObjectV"`.
    unsafe { chk_new_object_v_named(env, clazz, mid, args, "NewObjectV") }
}

unsafe extern "system" fn chk_new_object_a(
    env: *mut JNIEnv,
    clazz: jclass,
    mid: jmethodID,
    args: *const JValue,
) -> jobject {
    ffi_guard(null_mut(), || {
        let Some(eb) = check_env_call(env, "NewObjectA", false, false) else {
            return null_mut();
        };
        check_required_class(eb, "NewObjectA", "jclass", clazz);
        if !validate_method_id(
            eb,
            "NewObjectA",
            mid,
            false,
            ExpectedReturnType::Constructor,
            None,
        ) {
            return null_mut();
        }
        check_constructor_class_match(eb, "NewObjectA", clazz, mid);
        // SAFETY: `mid` was verified by `validate_method_id`.
        unsafe {
            check_jvalue_object_args(eb, "NewObjectA", mid, args);
        }
        // SAFETY: Delegating to standard implementation after verifying `mid` is null or registered.
        let res = unsafe { objects::new_object_a(env, clazz, mid, args) };
        check_local_capacity(env, "NewObjectA", res);
        res
    })
}

unsafe extern "system" fn chk_get_object_class(env: *mut JNIEnv, obj: jobject) -> jclass {
    ffi_guard(null_mut(), || {
        if let Some(eb) = check_env_call(env, "GetObjectClass", false, false) {
            check_required_ref(eb, "GetObjectClass", "jobject", obj);
        }
        // SAFETY: Delegating to standard implementation.
        let res = unsafe { objects::get_object_class(env, obj) };
        check_local_capacity(env, "GetObjectClass", res);
        res
    })
}

unsafe extern "system" fn chk_is_instance_of(
    env: *mut JNIEnv,
    obj: jobject,
    clazz: jclass,
) -> jboolean {
    ffi_guard(JNI_FALSE, || {
        if let Some(eb) = check_env_call(env, "IsInstanceOf", false, false) {
            check_non_null_ref(eb, "IsInstanceOf", obj);
            check_required_class(eb, "IsInstanceOf", "jclass", clazz);
        }
        // SAFETY: Delegating to standard implementation.
        unsafe { objects::is_instance_of(env, obj, clazz) }
    })
}

unsafe extern "system" fn chk_get_method_id(
    env: *mut JNIEnv,
    clazz: jclass,
    name: *const c_char,
    sig: *const c_char,
) -> jmethodID {
    ffi_guard(null_mut(), || {
        if let Some(eb) = check_env_call(env, "GetMethodID", false, false) {
            check_required_class(eb, "GetMethodID", "jclass", clazz);
            if name.is_null() || sig.is_null() {
                warn_jni(eb, "NULL name or signature passed to GetMethodID");
            }
        }
        // SAFETY: Delegating to standard implementation.
        unsafe { methods::get_method_id(env, clazz, name, sig) }
    })
}

unsafe extern "system" fn chk_get_static_method_id(
    env: *mut JNIEnv,
    clazz: jclass,
    name: *const c_char,
    sig: *const c_char,
) -> jmethodID {
    ffi_guard(null_mut(), || {
        if let Some(eb) = check_env_call(env, "GetStaticMethodID", false, false) {
            check_required_class(eb, "GetStaticMethodID", "jclass", clazz);
            if name.is_null() || sig.is_null() {
                warn_jni(eb, "NULL name or signature passed to GetStaticMethodID");
            }
        }
        // SAFETY: Delegating to standard implementation.
        unsafe { methods::get_static_method_id(env, clazz, name, sig) }
    })
}

unsafe extern "system" fn chk_get_field_id(
    env: *mut JNIEnv,
    clazz: jclass,
    name: *const c_char,
    sig: *const c_char,
) -> jfieldID {
    ffi_guard(null_mut(), || {
        if let Some(eb) = check_env_call(env, "GetFieldID", false, false) {
            check_required_class(eb, "GetFieldID", "jclass", clazz);
            if name.is_null() || sig.is_null() {
                warn_jni(eb, "NULL name or signature passed to GetFieldID");
            }
        }
        // SAFETY: Delegating to standard implementation.
        unsafe { fields::get_field_id(env, clazz, name, sig) }
    })
}

unsafe extern "system" fn chk_get_static_field_id(
    env: *mut JNIEnv,
    clazz: jclass,
    name: *const c_char,
    sig: *const c_char,
) -> jfieldID {
    ffi_guard(null_mut(), || {
        if let Some(eb) = check_env_call(env, "GetStaticFieldID", false, false) {
            check_required_class(eb, "GetStaticFieldID", "jclass", clazz);
            if name.is_null() || sig.is_null() {
                warn_jni(eb, "NULL name or signature passed to GetStaticFieldID");
            }
        }
        // SAFETY: Delegating to standard implementation.
        unsafe { fields::get_static_field_id(env, clazz, name, sig) }
    })
}

macro_rules! define_checked_call {
    (
        void,
        $chk_v:ident, $chk:ident, $chk_a:ident,
        $inner_v:path, $inner_a:path,
        $is_static:expr, $target_name:literal,
        $label:literal
    ) => {
        unsafe extern "C" fn $chk(env: *mut JNIEnv, obj: jobject, mid: jmethodID, args: ...) {
            ffi_guard((), || {
                let Some(eb) = check_env_call(env, $label, false, false) else {
                    return;
                };
                if $is_static {
                    check_required_class(eb, $label, $target_name, obj);
                } else {
                    check_required_ref(eb, $label, $target_name, obj);
                }
                if !validate_method_id(
                    eb,
                    $label,
                    mid,
                    $is_static,
                    ExpectedReturnType::Void,
                    (!$is_static).then_some(obj),
                ) {
                    return;
                }
                // SAFETY: Delegating to standard implementation after verifying `mid`.
                unsafe {
                    $inner_v(env, obj, mid, args);
                }
            });
        }
        unsafe extern "system" fn $chk_v(
            env: *mut JNIEnv,
            obj: jobject,
            mid: jmethodID,
            args: VaList<'_>,
        ) {
            ffi_guard((), || {
                let Some(eb) = check_env_call(env, concat!($label, "V"), false, false) else {
                    return;
                };
                if $is_static {
                    check_required_class(eb, concat!($label, "V"), $target_name, obj);
                } else {
                    check_required_ref(eb, concat!($label, "V"), $target_name, obj);
                }
                if !validate_method_id(
                    eb,
                    concat!($label, "V"),
                    mid,
                    $is_static,
                    ExpectedReturnType::Void,
                    (!$is_static).then_some(obj),
                ) {
                    return;
                }
                // SAFETY: Delegating to standard implementation after verifying `mid`.
                unsafe {
                    $inner_v(env, obj, mid, args);
                }
            });
        }
        unsafe extern "system" fn $chk_a(
            env: *mut JNIEnv,
            obj: jobject,
            mid: jmethodID,
            args: *const JValue,
        ) {
            ffi_guard((), || {
                let Some(eb) = check_env_call(env, concat!($label, "A"), false, false) else {
                    return;
                };
                if $is_static {
                    check_required_class(eb, concat!($label, "A"), $target_name, obj);
                } else {
                    check_required_ref(eb, concat!($label, "A"), $target_name, obj);
                }
                if !validate_method_id(
                    eb,
                    concat!($label, "A"),
                    mid,
                    $is_static,
                    ExpectedReturnType::Void,
                    (!$is_static).then_some(obj),
                ) {
                    return;
                }
                // SAFETY: `mid` was verified by `validate_method_id`.
                unsafe {
                    check_jvalue_object_args(eb, concat!($label, "A"), mid, args);
                }
                // SAFETY: Delegating to standard implementation after verifying `mid`.
                unsafe {
                    $inner_a(env, obj, mid, args);
                }
            });
        }
    };
    (
        $chk_v:ident, $chk:ident, $chk_a:ident,
        $inner_v:path, $inner_a:path,
        $ret:ty, $default:expr,
        $is_static:expr, $target_name:literal, $expected_ret:expr, $check_cap:expr,
        $label:literal
    ) => {
        unsafe extern "C" fn $chk(
            env: *mut JNIEnv,
            obj: jobject,
            mid: jmethodID,
            args: ...
        ) -> $ret {
            ffi_guard($default, || {
                let Some(eb) = check_env_call(env, $label, false, false) else {
                    return $default;
                };
                if $is_static {
                    check_required_class(eb, $label, $target_name, obj);
                } else {
                    check_required_ref(eb, $label, $target_name, obj);
                }
                if !validate_method_id(
                    eb,
                    $label,
                    mid,
                    $is_static,
                    $expected_ret,
                    (!$is_static).then_some(obj),
                ) {
                    return $default;
                }
                // SAFETY: Delegating to standard implementation after verifying `mid`.
                let res = unsafe { $inner_v(env, obj, mid, args) };
                $check_cap(env, $label, res);
                res
            })
        }
        unsafe extern "system" fn $chk_v(
            env: *mut JNIEnv,
            obj: jobject,
            mid: jmethodID,
            args: VaList<'_>,
        ) -> $ret {
            ffi_guard($default, || {
                let Some(eb) = check_env_call(env, concat!($label, "V"), false, false) else {
                    return $default;
                };
                if $is_static {
                    check_required_class(eb, concat!($label, "V"), $target_name, obj);
                } else {
                    check_required_ref(eb, concat!($label, "V"), $target_name, obj);
                }
                if !validate_method_id(
                    eb,
                    concat!($label, "V"),
                    mid,
                    $is_static,
                    $expected_ret,
                    (!$is_static).then_some(obj),
                ) {
                    return $default;
                }
                // SAFETY: Delegating to standard implementation after verifying `mid`.
                let res = unsafe { $inner_v(env, obj, mid, args) };
                $check_cap(env, concat!($label, "V"), res);
                res
            })
        }
        unsafe extern "system" fn $chk_a(
            env: *mut JNIEnv,
            obj: jobject,
            mid: jmethodID,
            args: *const JValue,
        ) -> $ret {
            ffi_guard($default, || {
                let Some(eb) = check_env_call(env, concat!($label, "A"), false, false) else {
                    return $default;
                };
                if $is_static {
                    check_required_class(eb, concat!($label, "A"), $target_name, obj);
                } else {
                    check_required_ref(eb, concat!($label, "A"), $target_name, obj);
                }
                if !validate_method_id(
                    eb,
                    concat!($label, "A"),
                    mid,
                    $is_static,
                    $expected_ret,
                    (!$is_static).then_some(obj),
                ) {
                    return $default;
                }
                // SAFETY: `mid` was verified by `validate_method_id`.
                unsafe {
                    check_jvalue_object_args(eb, concat!($label, "A"), mid, args);
                }
                // SAFETY: Delegating to standard implementation after verifying `mid`.
                let res = unsafe { $inner_a(env, obj, mid, args) };
                $check_cap(env, concat!($label, "A"), res);
                res
            })
        }
    };
}

macro_rules! define_checked_nonvirtual_call {
    (
        void,
        $chk_v:ident, $chk:ident, $chk_a:ident,
        $inner_v:path, $inner_a:path,
        $label:literal
    ) => {
        unsafe extern "C" fn $chk(
            env: *mut JNIEnv,
            obj: jobject,
            cls: jclass,
            mid: jmethodID,
            args: ...
        ) {
            ffi_guard((), || {
                let Some(eb) = check_env_call(env, $label, false, false) else {
                    return;
                };
                check_required_ref(eb, $label, "jobject", obj);
                check_required_class(eb, $label, "jclass", cls);
                if !validate_method_id(eb, $label, mid, false, ExpectedReturnType::Void, Some(obj))
                {
                    return;
                }
                // SAFETY: Delegating to standard implementation after verifying `mid`.
                unsafe {
                    $inner_v(env, obj, cls, mid, args);
                }
            });
        }
        unsafe extern "system" fn $chk_v(
            env: *mut JNIEnv,
            obj: jobject,
            cls: jclass,
            mid: jmethodID,
            args: VaList<'_>,
        ) {
            ffi_guard((), || {
                let Some(eb) = check_env_call(env, concat!($label, "V"), false, false) else {
                    return;
                };
                check_required_ref(eb, concat!($label, "V"), "jobject", obj);
                check_required_class(eb, concat!($label, "V"), "jclass", cls);
                if !validate_method_id(
                    eb,
                    concat!($label, "V"),
                    mid,
                    false,
                    ExpectedReturnType::Void,
                    Some(obj),
                ) {
                    return;
                }
                // SAFETY: Delegating to standard implementation after verifying `mid`.
                unsafe {
                    $inner_v(env, obj, cls, mid, args);
                }
            });
        }
        unsafe extern "system" fn $chk_a(
            env: *mut JNIEnv,
            obj: jobject,
            cls: jclass,
            mid: jmethodID,
            args: *const JValue,
        ) {
            ffi_guard((), || {
                let Some(eb) = check_env_call(env, concat!($label, "A"), false, false) else {
                    return;
                };
                check_required_ref(eb, concat!($label, "A"), "jobject", obj);
                check_required_class(eb, concat!($label, "A"), "jclass", cls);
                if !validate_method_id(
                    eb,
                    concat!($label, "A"),
                    mid,
                    false,
                    ExpectedReturnType::Void,
                    Some(obj),
                ) {
                    return;
                }
                // SAFETY: `mid` was verified by `validate_method_id`.
                unsafe {
                    check_jvalue_object_args(eb, concat!($label, "A"), mid, args);
                }
                // SAFETY: Delegating to standard implementation after verifying `mid`.
                unsafe {
                    $inner_a(env, obj, cls, mid, args);
                }
            });
        }
    };
    (
        $chk_v:ident, $chk:ident, $chk_a:ident,
        $inner_v:path, $inner_a:path,
        $ret:ty, $default:expr,
        $expected_ret:expr, $check_cap:expr,
        $label:literal
    ) => {
        unsafe extern "C" fn $chk(
            env: *mut JNIEnv,
            obj: jobject,
            cls: jclass,
            mid: jmethodID,
            args: ...
        ) -> $ret {
            ffi_guard($default, || {
                let Some(eb) = check_env_call(env, $label, false, false) else {
                    return $default;
                };
                check_required_ref(eb, $label, "jobject", obj);
                check_required_class(eb, $label, "jclass", cls);
                if !validate_method_id(eb, $label, mid, false, $expected_ret, Some(obj)) {
                    return $default;
                }
                // SAFETY: Delegating to standard implementation after verifying `mid`.
                let res = unsafe { $inner_v(env, obj, cls, mid, args) };
                $check_cap(env, $label, res);
                res
            })
        }
        unsafe extern "system" fn $chk_v(
            env: *mut JNIEnv,
            obj: jobject,
            cls: jclass,
            mid: jmethodID,
            args: VaList<'_>,
        ) -> $ret {
            ffi_guard($default, || {
                let Some(eb) = check_env_call(env, concat!($label, "V"), false, false) else {
                    return $default;
                };
                check_required_ref(eb, concat!($label, "V"), "jobject", obj);
                check_required_class(eb, concat!($label, "V"), "jclass", cls);
                if !validate_method_id(
                    eb,
                    concat!($label, "V"),
                    mid,
                    false,
                    $expected_ret,
                    Some(obj),
                ) {
                    return $default;
                }
                // SAFETY: Delegating to standard implementation after verifying `mid`.
                let res = unsafe { $inner_v(env, obj, cls, mid, args) };
                $check_cap(env, concat!($label, "V"), res);
                res
            })
        }
        unsafe extern "system" fn $chk_a(
            env: *mut JNIEnv,
            obj: jobject,
            cls: jclass,
            mid: jmethodID,
            args: *const JValue,
        ) -> $ret {
            ffi_guard($default, || {
                let Some(eb) = check_env_call(env, concat!($label, "A"), false, false) else {
                    return $default;
                };
                check_required_ref(eb, concat!($label, "A"), "jobject", obj);
                check_required_class(eb, concat!($label, "A"), "jclass", cls);
                if !validate_method_id(
                    eb,
                    concat!($label, "A"),
                    mid,
                    false,
                    $expected_ret,
                    Some(obj),
                ) {
                    return $default;
                }
                // SAFETY: `mid` was verified by `validate_method_id`.
                unsafe {
                    check_jvalue_object_args(eb, concat!($label, "A"), mid, args);
                }
                // SAFETY: Delegating to standard implementation after verifying `mid`.
                let res = unsafe { $inner_a(env, obj, cls, mid, args) };
                $check_cap(env, concat!($label, "A"), res);
                res
            })
        }
    };
}

#[inline]
fn noop_cap_check<T>(_env: *mut JNIEnv, _func_name: &str, _res: T) {}

define_checked_call!(
    chk_call_object_method_v,
    chk_call_object_method,
    chk_call_object_method_a,
    methods::call_object_method_v,
    methods::call_object_method_a,
    jobject,
    null_mut(),
    false,
    "jobject",
    ExpectedReturnType::Object,
    check_local_capacity,
    "CallObjectMethod"
);
define_checked_call!(
    chk_call_boolean_method_v,
    chk_call_boolean_method,
    chk_call_boolean_method_a,
    methods::call_boolean_method_v,
    methods::call_boolean_method_a,
    jboolean,
    JNI_FALSE,
    false,
    "jobject",
    ExpectedReturnType::Boolean,
    noop_cap_check,
    "CallBooleanMethod"
);
define_checked_call!(
    chk_call_byte_method_v,
    chk_call_byte_method,
    chk_call_byte_method_a,
    methods::call_byte_method_v,
    methods::call_byte_method_a,
    jbyte,
    0,
    false,
    "jobject",
    ExpectedReturnType::Byte,
    noop_cap_check,
    "CallByteMethod"
);
define_checked_call!(
    chk_call_char_method_v,
    chk_call_char_method,
    chk_call_char_method_a,
    methods::call_char_method_v,
    methods::call_char_method_a,
    jchar,
    0,
    false,
    "jobject",
    ExpectedReturnType::Char,
    noop_cap_check,
    "CallCharMethod"
);
define_checked_call!(
    chk_call_short_method_v,
    chk_call_short_method,
    chk_call_short_method_a,
    methods::call_short_method_v,
    methods::call_short_method_a,
    jshort,
    0,
    false,
    "jobject",
    ExpectedReturnType::Short,
    noop_cap_check,
    "CallShortMethod"
);
define_checked_call!(
    chk_call_int_method_v,
    chk_call_int_method,
    chk_call_int_method_a,
    methods::call_int_method_v,
    methods::call_int_method_a,
    jint,
    0,
    false,
    "jobject",
    ExpectedReturnType::Int,
    noop_cap_check,
    "CallIntMethod"
);
define_checked_call!(
    chk_call_long_method_v,
    chk_call_long_method,
    chk_call_long_method_a,
    methods::call_long_method_v,
    methods::call_long_method_a,
    jlong,
    0,
    false,
    "jobject",
    ExpectedReturnType::Long,
    noop_cap_check,
    "CallLongMethod"
);
define_checked_call!(
    chk_call_float_method_v,
    chk_call_float_method,
    chk_call_float_method_a,
    methods::call_float_method_v,
    methods::call_float_method_a,
    jfloat,
    0.0,
    false,
    "jobject",
    ExpectedReturnType::Float,
    noop_cap_check,
    "CallFloatMethod"
);
define_checked_call!(
    chk_call_double_method_v,
    chk_call_double_method,
    chk_call_double_method_a,
    methods::call_double_method_v,
    methods::call_double_method_a,
    jdouble,
    0.0,
    false,
    "jobject",
    ExpectedReturnType::Double,
    noop_cap_check,
    "CallDoubleMethod"
);
define_checked_call!(
    void,
    chk_call_void_method_v,
    chk_call_void_method,
    chk_call_void_method_a,
    methods::call_void_method_v,
    methods::call_void_method_a,
    false,
    "jobject",
    "CallVoidMethod"
);

define_checked_nonvirtual_call!(
    chk_call_nv_object_v,
    chk_call_nv_object,
    chk_call_nv_object_a,
    methods::call_nonvirtual_object_method_v,
    methods::call_nonvirtual_object_method_a,
    jobject,
    null_mut(),
    ExpectedReturnType::Object,
    check_local_capacity,
    "CallNonvirtualObjectMethod"
);
define_checked_nonvirtual_call!(
    chk_call_nv_boolean_v,
    chk_call_nv_boolean,
    chk_call_nv_boolean_a,
    methods::call_nonvirtual_boolean_method_v,
    methods::call_nonvirtual_boolean_method_a,
    jboolean,
    JNI_FALSE,
    ExpectedReturnType::Boolean,
    noop_cap_check,
    "CallNonvirtualBooleanMethod"
);
define_checked_nonvirtual_call!(
    chk_call_nv_byte_v,
    chk_call_nv_byte,
    chk_call_nv_byte_a,
    methods::call_nonvirtual_byte_method_v,
    methods::call_nonvirtual_byte_method_a,
    jbyte,
    0,
    ExpectedReturnType::Byte,
    noop_cap_check,
    "CallNonvirtualByteMethod"
);
define_checked_nonvirtual_call!(
    chk_call_nv_char_v,
    chk_call_nv_char,
    chk_call_nv_char_a,
    methods::call_nonvirtual_char_method_v,
    methods::call_nonvirtual_char_method_a,
    jchar,
    0,
    ExpectedReturnType::Char,
    noop_cap_check,
    "CallNonvirtualCharMethod"
);
define_checked_nonvirtual_call!(
    chk_call_nv_short_v,
    chk_call_nv_short,
    chk_call_nv_short_a,
    methods::call_nonvirtual_short_method_v,
    methods::call_nonvirtual_short_method_a,
    jshort,
    0,
    ExpectedReturnType::Short,
    noop_cap_check,
    "CallNonvirtualShortMethod"
);
define_checked_nonvirtual_call!(
    chk_call_nv_int_v,
    chk_call_nv_int,
    chk_call_nv_int_a,
    methods::call_nonvirtual_int_method_v,
    methods::call_nonvirtual_int_method_a,
    jint,
    0,
    ExpectedReturnType::Int,
    noop_cap_check,
    "CallNonvirtualIntMethod"
);
define_checked_nonvirtual_call!(
    chk_call_nv_long_v,
    chk_call_nv_long,
    chk_call_nv_long_a,
    methods::call_nonvirtual_long_method_v,
    methods::call_nonvirtual_long_method_a,
    jlong,
    0,
    ExpectedReturnType::Long,
    noop_cap_check,
    "CallNonvirtualLongMethod"
);
define_checked_nonvirtual_call!(
    chk_call_nv_float_v,
    chk_call_nv_float,
    chk_call_nv_float_a,
    methods::call_nonvirtual_float_method_v,
    methods::call_nonvirtual_float_method_a,
    jfloat,
    0.0,
    ExpectedReturnType::Float,
    noop_cap_check,
    "CallNonvirtualFloatMethod"
);
define_checked_nonvirtual_call!(
    chk_call_nv_double_v,
    chk_call_nv_double,
    chk_call_nv_double_a,
    methods::call_nonvirtual_double_method_v,
    methods::call_nonvirtual_double_method_a,
    jdouble,
    0.0,
    ExpectedReturnType::Double,
    noop_cap_check,
    "CallNonvirtualDoubleMethod"
);
define_checked_nonvirtual_call!(
    void,
    chk_call_nv_void_v,
    chk_call_nv_void,
    chk_call_nv_void_a,
    methods::call_nonvirtual_void_method_v,
    methods::call_nonvirtual_void_method_a,
    "CallNonvirtualVoidMethod"
);

define_checked_call!(
    chk_call_static_object_v,
    chk_call_static_object,
    chk_call_static_object_a,
    methods::call_static_object_method_v,
    methods::call_static_object_method_a,
    jobject,
    null_mut(),
    true,
    "jclass",
    ExpectedReturnType::Object,
    check_local_capacity,
    "CallStaticObjectMethod"
);
define_checked_call!(
    chk_call_static_boolean_v,
    chk_call_static_boolean,
    chk_call_static_boolean_a,
    methods::call_static_boolean_method_v,
    methods::call_static_boolean_method_a,
    jboolean,
    JNI_FALSE,
    true,
    "jclass",
    ExpectedReturnType::Boolean,
    noop_cap_check,
    "CallStaticBooleanMethod"
);
define_checked_call!(
    chk_call_static_byte_v,
    chk_call_static_byte,
    chk_call_static_byte_a,
    methods::call_static_byte_method_v,
    methods::call_static_byte_method_a,
    jbyte,
    0,
    true,
    "jclass",
    ExpectedReturnType::Byte,
    noop_cap_check,
    "CallStaticByteMethod"
);
define_checked_call!(
    chk_call_static_char_v,
    chk_call_static_char,
    chk_call_static_char_a,
    methods::call_static_char_method_v,
    methods::call_static_char_method_a,
    jchar,
    0,
    true,
    "jclass",
    ExpectedReturnType::Char,
    noop_cap_check,
    "CallStaticCharMethod"
);
define_checked_call!(
    chk_call_static_short_v,
    chk_call_static_short,
    chk_call_static_short_a,
    methods::call_static_short_method_v,
    methods::call_static_short_method_a,
    jshort,
    0,
    true,
    "jclass",
    ExpectedReturnType::Short,
    noop_cap_check,
    "CallStaticShortMethod"
);
define_checked_call!(
    chk_call_static_int_v,
    chk_call_static_int,
    chk_call_static_int_a,
    methods::call_static_int_method_v,
    methods::call_static_int_method_a,
    jint,
    0,
    true,
    "jclass",
    ExpectedReturnType::Int,
    noop_cap_check,
    "CallStaticIntMethod"
);
define_checked_call!(
    chk_call_static_long_v,
    chk_call_static_long,
    chk_call_static_long_a,
    methods::call_static_long_method_v,
    methods::call_static_long_method_a,
    jlong,
    0,
    true,
    "jclass",
    ExpectedReturnType::Long,
    noop_cap_check,
    "CallStaticLongMethod"
);
define_checked_call!(
    chk_call_static_float_v,
    chk_call_static_float,
    chk_call_static_float_a,
    methods::call_static_float_method_v,
    methods::call_static_float_method_a,
    jfloat,
    0.0,
    true,
    "jclass",
    ExpectedReturnType::Float,
    noop_cap_check,
    "CallStaticFloatMethod"
);
define_checked_call!(
    chk_call_static_double_v,
    chk_call_static_double,
    chk_call_static_double_a,
    methods::call_static_double_method_v,
    methods::call_static_double_method_a,
    jdouble,
    0.0,
    true,
    "jclass",
    ExpectedReturnType::Double,
    noop_cap_check,
    "CallStaticDoubleMethod"
);
define_checked_call!(
    void,
    chk_call_static_void_v,
    chk_call_static_void,
    chk_call_static_void_a,
    methods::call_static_void_method_v,
    methods::call_static_void_method_a,
    true,
    "jclass",
    "CallStaticVoidMethod"
);

macro_rules! define_checked_field_get {
    (
        $chk:ident, $inner:path, $ret:ty, $default:expr,
        $is_static:expr, $target_name:literal, $expected_ty:expr, $check_cap:expr,
        $label:literal
    ) => {
        unsafe extern "system" fn $chk(env: *mut JNIEnv, target: jobject, fid: jfieldID) -> $ret {
            ffi_guard($default, || {
                let Some(eb) = check_env_call(env, $label, false, false) else {
                    return $default;
                };
                if $is_static {
                    check_required_class(eb, $label, $target_name, target);
                } else {
                    check_required_ref(eb, $label, $target_name, target);
                }
                if !validate_field_id(
                    eb,
                    $label,
                    fid,
                    $is_static,
                    $expected_ty,
                    (!$is_static).then_some(target),
                    None,
                ) {
                    return $default;
                }
                // SAFETY: Delegating to standard implementation after verifying `fid`.
                let res = unsafe { $inner(env, target, fid) };
                $check_cap(env, $label, res);
                res
            })
        }
    };
}

macro_rules! define_checked_field_set {
    (
        $chk:ident, $inner:path, $val:ty,
        $is_static:expr, $target_name:literal, $expected_ty:expr,
        $label:literal
    ) => {
        unsafe extern "system" fn $chk(
            env: *mut JNIEnv,
            target: jobject,
            fid: jfieldID,
            value: $val,
        ) {
            ffi_guard((), || {
                let Some(eb) = check_env_call(env, $label, false, false) else {
                    return;
                };
                if $is_static {
                    check_required_class(eb, $label, $target_name, target);
                } else {
                    check_required_ref(eb, $label, $target_name, target);
                }
                if !validate_field_id(
                    eb,
                    $label,
                    fid,
                    $is_static,
                    $expected_ty,
                    (!$is_static).then_some(target),
                    None,
                ) {
                    return;
                }
                // SAFETY: Delegating to standard implementation after verifying `fid`.
                unsafe { $inner(env, target, fid, value) }
            });
        }
    };
}

define_checked_field_get!(
    chk_get_object_field,
    fields::get_object_field,
    jobject,
    null_mut(),
    false,
    "jobject",
    ExpectedFieldType::Object,
    check_local_capacity,
    "GetObjectField"
);
define_checked_field_get!(
    chk_get_boolean_field,
    fields::get_boolean_field,
    jboolean,
    JNI_FALSE,
    false,
    "jobject",
    ExpectedFieldType::Boolean,
    noop_cap_check,
    "GetBooleanField"
);
define_checked_field_get!(
    chk_get_byte_field,
    fields::get_byte_field,
    jbyte,
    0,
    false,
    "jobject",
    ExpectedFieldType::Byte,
    noop_cap_check,
    "GetByteField"
);
define_checked_field_get!(
    chk_get_char_field,
    fields::get_char_field,
    jchar,
    0,
    false,
    "jobject",
    ExpectedFieldType::Char,
    noop_cap_check,
    "GetCharField"
);
define_checked_field_get!(
    chk_get_short_field,
    fields::get_short_field,
    jshort,
    0,
    false,
    "jobject",
    ExpectedFieldType::Short,
    noop_cap_check,
    "GetShortField"
);
define_checked_field_get!(
    chk_get_int_field,
    fields::get_int_field,
    jint,
    0,
    false,
    "jobject",
    ExpectedFieldType::Int,
    noop_cap_check,
    "GetIntField"
);
define_checked_field_get!(
    chk_get_long_field,
    fields::get_long_field,
    jlong,
    0,
    false,
    "jobject",
    ExpectedFieldType::Long,
    noop_cap_check,
    "GetLongField"
);
define_checked_field_get!(
    chk_get_float_field,
    fields::get_float_field,
    jfloat,
    0.0,
    false,
    "jobject",
    ExpectedFieldType::Float,
    noop_cap_check,
    "GetFloatField"
);
define_checked_field_get!(
    chk_get_double_field,
    fields::get_double_field,
    jdouble,
    0.0,
    false,
    "jobject",
    ExpectedFieldType::Double,
    noop_cap_check,
    "GetDoubleField"
);

unsafe extern "system" fn chk_set_object_field(
    env: *mut JNIEnv,
    target: jobject,
    fid: jfieldID,
    value: jobject,
) {
    ffi_guard((), || {
        let Some(eb) = check_env_call(env, "SetObjectField", false, false) else {
            return;
        };
        check_required_ref(eb, "SetObjectField", "jobject", target);
        check_non_null_ref(eb, "SetObjectField", value);
        if !validate_field_id(
            eb,
            "SetObjectField",
            fid,
            false,
            ExpectedFieldType::Object,
            Some(target),
            Some(value),
        ) {
            return;
        }
        // SAFETY: Delegating to standard implementation after verifying `fid`.
        unsafe { fields::set_object_field(env, target, fid, value) }
    });
}
define_checked_field_set!(
    chk_set_boolean_field,
    fields::set_boolean_field,
    jboolean,
    false,
    "jobject",
    ExpectedFieldType::Boolean,
    "SetBooleanField"
);
define_checked_field_set!(
    chk_set_byte_field,
    fields::set_byte_field,
    jbyte,
    false,
    "jobject",
    ExpectedFieldType::Byte,
    "SetByteField"
);
define_checked_field_set!(
    chk_set_char_field,
    fields::set_char_field,
    jchar,
    false,
    "jobject",
    ExpectedFieldType::Char,
    "SetCharField"
);
define_checked_field_set!(
    chk_set_short_field,
    fields::set_short_field,
    jshort,
    false,
    "jobject",
    ExpectedFieldType::Short,
    "SetShortField"
);
define_checked_field_set!(
    chk_set_int_field,
    fields::set_int_field,
    jint,
    false,
    "jobject",
    ExpectedFieldType::Int,
    "SetIntField"
);
define_checked_field_set!(
    chk_set_long_field,
    fields::set_long_field,
    jlong,
    false,
    "jobject",
    ExpectedFieldType::Long,
    "SetLongField"
);
define_checked_field_set!(
    chk_set_float_field,
    fields::set_float_field,
    jfloat,
    false,
    "jobject",
    ExpectedFieldType::Float,
    "SetFloatField"
);
define_checked_field_set!(
    chk_set_double_field,
    fields::set_double_field,
    jdouble,
    false,
    "jobject",
    ExpectedFieldType::Double,
    "SetDoubleField"
);

define_checked_field_get!(
    chk_get_static_object_field,
    fields::get_static_object_field,
    jobject,
    null_mut(),
    true,
    "jclass",
    ExpectedFieldType::Object,
    check_local_capacity,
    "GetStaticObjectField"
);
define_checked_field_get!(
    chk_get_static_boolean_field,
    fields::get_static_boolean_field,
    jboolean,
    JNI_FALSE,
    true,
    "jclass",
    ExpectedFieldType::Boolean,
    noop_cap_check,
    "GetStaticBooleanField"
);
define_checked_field_get!(
    chk_get_static_byte_field,
    fields::get_static_byte_field,
    jbyte,
    0,
    true,
    "jclass",
    ExpectedFieldType::Byte,
    noop_cap_check,
    "GetStaticByteField"
);
define_checked_field_get!(
    chk_get_static_char_field,
    fields::get_static_char_field,
    jchar,
    0,
    true,
    "jclass",
    ExpectedFieldType::Char,
    noop_cap_check,
    "GetStaticCharField"
);
define_checked_field_get!(
    chk_get_static_short_field,
    fields::get_static_short_field,
    jshort,
    0,
    true,
    "jclass",
    ExpectedFieldType::Short,
    noop_cap_check,
    "GetStaticShortField"
);
define_checked_field_get!(
    chk_get_static_int_field,
    fields::get_static_int_field,
    jint,
    0,
    true,
    "jclass",
    ExpectedFieldType::Int,
    noop_cap_check,
    "GetStaticIntField"
);
define_checked_field_get!(
    chk_get_static_long_field,
    fields::get_static_long_field,
    jlong,
    0,
    true,
    "jclass",
    ExpectedFieldType::Long,
    noop_cap_check,
    "GetStaticLongField"
);
define_checked_field_get!(
    chk_get_static_float_field,
    fields::get_static_float_field,
    jfloat,
    0.0,
    true,
    "jclass",
    ExpectedFieldType::Float,
    noop_cap_check,
    "GetStaticFloatField"
);
define_checked_field_get!(
    chk_get_static_double_field,
    fields::get_static_double_field,
    jdouble,
    0.0,
    true,
    "jclass",
    ExpectedFieldType::Double,
    noop_cap_check,
    "GetStaticDoubleField"
);

unsafe extern "system" fn chk_set_static_object_field(
    env: *mut JNIEnv,
    target: jobject,
    fid: jfieldID,
    value: jobject,
) {
    ffi_guard((), || {
        let Some(eb) = check_env_call(env, "SetStaticObjectField", false, false) else {
            return;
        };
        check_required_class(eb, "SetStaticObjectField", "jclass", target);
        check_non_null_ref(eb, "SetStaticObjectField", value);
        if !validate_field_id(
            eb,
            "SetStaticObjectField",
            fid,
            true,
            ExpectedFieldType::Object,
            None,
            Some(value),
        ) {
            return;
        }
        // SAFETY: Delegating to standard implementation after verifying `fid`.
        unsafe { fields::set_static_object_field(env, target, fid, value) }
    });
}
define_checked_field_set!(
    chk_set_static_boolean_field,
    fields::set_static_boolean_field,
    jboolean,
    true,
    "jclass",
    ExpectedFieldType::Boolean,
    "SetStaticBooleanField"
);
define_checked_field_set!(
    chk_set_static_byte_field,
    fields::set_static_byte_field,
    jbyte,
    true,
    "jclass",
    ExpectedFieldType::Byte,
    "SetStaticByteField"
);
define_checked_field_set!(
    chk_set_static_char_field,
    fields::set_static_char_field,
    jchar,
    true,
    "jclass",
    ExpectedFieldType::Char,
    "SetStaticCharField"
);
define_checked_field_set!(
    chk_set_static_short_field,
    fields::set_static_short_field,
    jshort,
    true,
    "jclass",
    ExpectedFieldType::Short,
    "SetStaticShortField"
);
define_checked_field_set!(
    chk_set_static_int_field,
    fields::set_static_int_field,
    jint,
    true,
    "jclass",
    ExpectedFieldType::Int,
    "SetStaticIntField"
);
define_checked_field_set!(
    chk_set_static_long_field,
    fields::set_static_long_field,
    jlong,
    true,
    "jclass",
    ExpectedFieldType::Long,
    "SetStaticLongField"
);
define_checked_field_set!(
    chk_set_static_float_field,
    fields::set_static_float_field,
    jfloat,
    true,
    "jclass",
    ExpectedFieldType::Float,
    "SetStaticFloatField"
);
define_checked_field_set!(
    chk_set_static_double_field,
    fields::set_static_double_field,
    jdouble,
    true,
    "jclass",
    ExpectedFieldType::Double,
    "SetStaticDoubleField"
);

unsafe extern "system" fn chk_new_string(
    env: *mut JNIEnv,
    chars: *const jchar,
    len: jsize,
) -> jstring {
    ffi_guard(null_mut(), || {
        if let Some(eb) = check_env_call(env, "NewString", false, false)
            && chars.is_null()
            && len > 0
        {
            warn_jni(
                eb,
                "NULL unicodeChars passed to NewString with positive length",
            );
        }
        // SAFETY: Delegating to standard implementation.
        let res = unsafe { strings::new_string(env, chars, len) };
        check_local_capacity(env, "NewString", res);
        res
    })
}

unsafe extern "system" fn chk_get_string_length(env: *mut JNIEnv, s: jstring) -> jsize {
    ffi_guard(0, || {
        if let Some(eb) = check_env_call(env, "GetStringLength", false, false) {
            check_required_string(eb, "GetStringLength", s);
        }
        // SAFETY: Delegating to standard implementation.
        unsafe { strings::get_string_length(env, s) }
    })
}

unsafe extern "system" fn chk_get_string_chars(
    env: *mut JNIEnv,
    s: jstring,
    is_copy: *mut jboolean,
) -> *const jchar {
    ffi_guard(null(), || {
        if let Some(eb) = check_env_call(env, "GetStringChars", false, false) {
            check_required_string(eb, "GetStringChars", s);
        }
        // SAFETY: Delegating to standard implementation.
        unsafe { strings::get_string_chars(env, s, is_copy) }
    })
}

unsafe extern "system" fn chk_release_string_chars(
    env: *mut JNIEnv,
    s: jstring,
    chars: *const jchar,
) {
    ffi_guard((), || {
        if let Some(eb) = check_env_call(env, "ReleaseStringChars", true, false) {
            check_required_string(eb, "ReleaseStringChars", s);
            if !chars.is_null() {
                // Resolve handle BEFORE locking `active_strings` to avoid nested locks / GC rooting.
                let resolved_s = eb.resolve_object(s);
                let warning = {
                    let map = eb.runtime.active_strings.lock();
                    match map.get(&chars.addr()) {
                        Some(ActiveStringBuffer::Utf16Copy { string, .. }) => {
                            if resolved_s.as_ref().is_some_and(|obj| obj.ptr_eq(string)) {
                                None
                            } else {
                                Some("ReleaseStringChars called with mismatched jstring handle")
                            }
                        }
                        Some(_) => Some(
                            "ReleaseStringChars called on buffer not acquired via GetStringChars",
                        ),
                        None => Some(
                            "ReleaseStringChars called with unknown or already released buffer",
                        ),
                    }
                };
                if let Some(msg) = warning {
                    warn_jni(eb, msg);
                }
            }
        }
        // SAFETY: Delegating to standard implementation.
        unsafe { strings::release_string_chars(env, s, chars) }
    });
}

unsafe extern "system" fn chk_new_string_utf(env: *mut JNIEnv, utf: *const c_char) -> jstring {
    ffi_guard(null_mut(), || {
        if let Some(eb) = check_env_call(env, "NewStringUTF", false, false)
            && !utf.is_null()
        {
            // SAFETY: Caller passes a NUL-terminated C string.
            let bytes = unsafe { CStr::from_ptr(utf) }.to_bytes();
            if !strings::is_valid_mutf8(bytes) {
                warn_jni(eb, "Invalid Modified UTF-8 string passed to NewStringUTF");
            }
        }
        // SAFETY: Delegating to standard implementation.
        let res = unsafe { strings::new_string_utf(env, utf) };
        check_local_capacity(env, "NewStringUTF", res);
        res
    })
}

unsafe extern "system" fn chk_get_string_utf_length(env: *mut JNIEnv, s: jstring) -> jsize {
    ffi_guard(0, || {
        if let Some(eb) = check_env_call(env, "GetStringUTFLength", false, false) {
            check_required_string(eb, "GetStringUTFLength", s);
        }
        // SAFETY: Delegating to standard implementation.
        unsafe { strings::get_string_utf_length(env, s) }
    })
}

unsafe extern "system" fn chk_get_string_utf_length_as_long(env: *mut JNIEnv, s: jstring) -> jlong {
    ffi_guard(0, || {
        if let Some(eb) = check_env_call(env, "GetStringUTFLengthAsLong", false, false) {
            check_required_string(eb, "GetStringUTFLengthAsLong", s);
        }
        // SAFETY: Delegating to standard implementation.
        unsafe { strings::get_string_utf_length_as_long(env, s) }
    })
}

unsafe extern "system" fn chk_get_string_utf_chars(
    env: *mut JNIEnv,
    s: jstring,
    is_copy: *mut jboolean,
) -> *const c_char {
    ffi_guard(null(), || {
        if let Some(eb) = check_env_call(env, "GetStringUTFChars", false, false) {
            check_required_string(eb, "GetStringUTFChars", s);
        }
        // SAFETY: Delegating to standard implementation.
        unsafe { strings::get_string_utf_chars(env, s, is_copy) }
    })
}

unsafe extern "system" fn chk_release_string_utf_chars(
    env: *mut JNIEnv,
    s: jstring,
    utf: *const c_char,
) {
    ffi_guard((), || {
        if let Some(eb) = check_env_call(env, "ReleaseStringUTFChars", true, false) {
            check_required_string(eb, "ReleaseStringUTFChars", s);
            if !utf.is_null() {
                let resolved_s = eb.resolve_object(s);
                let warning = {
                    let map = eb.runtime.active_strings.lock();
                    match map.get(&utf.addr()) {
                        Some(ActiveStringBuffer::Mutf8Copy { string, .. }) => {
                            if resolved_s.as_ref().is_some_and(|obj| obj.ptr_eq(string)) {
                                None
                            } else {
                                Some("ReleaseStringUTFChars called with mismatched jstring handle")
                            }
                        }
                        Some(_) => Some(
                            "ReleaseStringUTFChars called on buffer not acquired via GetStringUTFChars",
                        ),
                        None => Some(
                            "ReleaseStringUTFChars called with unknown or already released buffer",
                        ),
                    }
                };
                if let Some(msg) = warning {
                    warn_jni(eb, msg);
                }
            }
        }
        // SAFETY: Delegating to standard implementation.
        unsafe { strings::release_string_utf_chars(env, s, utf) }
    });
}

unsafe extern "system" fn chk_get_string_region(
    env: *mut JNIEnv,
    s: jstring,
    start: jsize,
    len: jsize,
    buf: *mut jchar,
) {
    ffi_guard((), || {
        if let Some(eb) = check_env_call(env, "GetStringRegion", false, false) {
            check_required_string(eb, "GetStringRegion", s);
            if buf.is_null() && len > 0 {
                warn_jni(
                    eb,
                    "NULL buffer passed to GetStringRegion with positive length",
                );
            }
        }
        // SAFETY: Delegating to standard implementation.
        unsafe { strings::get_string_region(env, s, start, len, buf) }
    });
}

unsafe extern "system" fn chk_get_string_utf_region(
    env: *mut JNIEnv,
    s: jstring,
    start: jsize,
    len: jsize,
    buf: *mut c_char,
) {
    ffi_guard((), || {
        if let Some(eb) = check_env_call(env, "GetStringUTFRegion", false, false) {
            check_required_string(eb, "GetStringUTFRegion", s);
            // HotSpot unconditionally writes a trailing NUL byte to `buf` even when `len == 0`.
            if buf.is_null() {
                warn_jni(eb, "NULL buffer passed to GetStringUTFRegion");
            }
        }
        // SAFETY: Delegating to standard implementation.
        unsafe { strings::get_string_utf_region(env, s, start, len, buf) }
    });
}

unsafe extern "system" fn chk_get_string_critical(
    env: *mut JNIEnv,
    s: jstring,
    is_copy: *mut jboolean,
) -> *const jchar {
    ffi_guard(null(), || {
        if let Some(eb) = check_env_call(env, "GetStringCritical", false, true) {
            check_required_string(eb, "GetStringCritical", s);
        }
        // SAFETY: Delegating to standard implementation.
        unsafe { strings::get_string_critical(env, s, is_copy) }
    })
}

unsafe extern "system" fn chk_release_string_critical(
    env: *mut JNIEnv,
    s: jstring,
    cstring: *const jchar,
) {
    ffi_guard((), || {
        if let Some(eb) = check_env_call(env, "ReleaseStringCritical", true, true) {
            check_required_string(eb, "ReleaseStringCritical", s);
            if eb.critical_depth.load(Ordering::Relaxed) == 0 {
                warn_jni(
                    eb,
                    "ReleaseStringCritical called outside of a critical section",
                );
            }
            if !cstring.is_null() {
                let resolved_s = eb.resolve_object(s);
                let warning = {
                    let map = eb.runtime.active_strings.lock();
                    match map.get(&cstring.addr()) {
                        Some(ActiveStringBuffer::Pinned { backing_array, .. }) => {
                            // Compare backing array so `new String(s1)` sharing `s1`'s `value`
                            // array does not trigger a false positive.
                            if resolved_string_matches_backing(resolved_s.as_ref(), backing_array) {
                                None
                            } else {
                                Some("ReleaseStringCritical called with mismatched jstring handle")
                            }
                        }
                        Some(ActiveStringBuffer::CriticalUtf16Copy { string, .. }) => {
                            if resolved_s.as_ref().is_some_and(|obj| obj.ptr_eq(string)) {
                                None
                            } else {
                                Some("ReleaseStringCritical called with mismatched jstring handle")
                            }
                        }
                        Some(_) => Some(
                            "ReleaseStringCritical called on buffer not acquired via GetStringCritical",
                        ),
                        None => Some(
                            "ReleaseStringCritical called with unknown or already released buffer",
                        ),
                    }
                };
                if let Some(msg) = warning {
                    warn_jni(eb, msg);
                }
            }
        }
        // SAFETY: Delegating to standard implementation.
        unsafe { strings::release_string_critical(env, s, cstring) }
    });
}

unsafe extern "system" fn chk_get_array_length(env: *mut JNIEnv, arr: jarray) -> jsize {
    ffi_guard(0, || {
        if let Some(eb) = check_env_call(env, "GetArrayLength", false, false) {
            check_required_array(eb, "GetArrayLength", arr);
        }
        // SAFETY: Delegating to standard implementation.
        unsafe { arrays::get_array_length(env, arr) }
    })
}

unsafe extern "system" fn chk_new_object_array(
    env: *mut JNIEnv,
    len: jsize,
    cls: jclass,
    init: jobject,
) -> jobjectArray {
    ffi_guard(null_mut(), || {
        if let Some(eb) = check_env_call(env, "NewObjectArray", false, false) {
            check_required_class(eb, "NewObjectArray", "element jclass", cls);
            check_non_null_ref(eb, "NewObjectArray", init);
        }
        // SAFETY: Delegating to standard implementation.
        let res = unsafe { arrays::new_object_array(env, len, cls, init) };
        check_local_capacity(env, "NewObjectArray", res);
        res
    })
}

unsafe extern "system" fn chk_get_object_array_element(
    env: *mut JNIEnv,
    arr: jobjectArray,
    index: jsize,
) -> jobject {
    ffi_guard(null_mut(), || {
        if let Some(eb) = check_env_call(env, "GetObjectArrayElement", false, false) {
            check_required_object_array(eb, "GetObjectArrayElement", arr);
        }
        // SAFETY: Delegating to standard implementation.
        let res = unsafe { arrays::get_object_array_element(env, arr, index) };
        check_local_capacity(env, "GetObjectArrayElement", res);
        res
    })
}

unsafe extern "system" fn chk_set_object_array_element(
    env: *mut JNIEnv,
    arr: jobjectArray,
    index: jsize,
    val: jobject,
) {
    ffi_guard((), || {
        if let Some(eb) = check_env_call(env, "SetObjectArrayElement", false, false) {
            check_required_object_array(eb, "SetObjectArrayElement", arr);
            check_non_null_ref(eb, "SetObjectArrayElement", val);
        }
        // SAFETY: Delegating to standard implementation.
        unsafe { arrays::set_object_array_element(env, arr, index, val) }
    });
}

macro_rules! define_checked_prim_array {
    (
        $arr_ty:ty, $elem_ty:ty, $kind:ident,
        $chk_new:ident, $chk_get:ident, $chk_rel:ident, $chk_get_reg:ident, $chk_set_reg:ident,
        $in_new:path, $in_get:path, $in_rel:path, $in_get_reg:path, $in_set_reg:path,
        $label:literal
    ) => {
        unsafe extern "system" fn $chk_new(env: *mut JNIEnv, len: jsize) -> $arr_ty {
            ffi_guard(null_mut(), || {
                let _ = check_env_call(env, concat!("New", $label, "Array"), false, false);
                // SAFETY: Delegating to standard implementation.
                let res = unsafe { $in_new(env, len) };
                check_local_capacity(env, concat!("New", $label, "Array"), res);
                res
            })
        }
        unsafe extern "system" fn $chk_get(
            env: *mut JNIEnv,
            arr: $arr_ty,
            is_copy: *mut jboolean,
        ) -> *mut $elem_ty {
            ffi_guard(null_mut(), || {
                if let Some(eb) =
                    check_env_call(env, concat!("Get", $label, "ArrayElements"), false, false)
                {
                    check_required_ref(eb, concat!("Get", $label, "ArrayElements"), "jarray", arr);
                    check_primitive_array_kind(
                        eb,
                        concat!("Get", $label, "ArrayElements"),
                        arr,
                        PrimitiveArrayKind::$kind,
                    );
                }
                // SAFETY: Delegating to standard implementation.
                unsafe { $in_get(env, arr, is_copy) }
            })
        }
        unsafe extern "system" fn $chk_rel(
            env: *mut JNIEnv,
            arr: $arr_ty,
            elems: *mut $elem_ty,
            mode: jint,
        ) {
            ffi_guard((), || {
                if let Some(eb) = check_env_call(
                    env,
                    concat!("Release", $label, "ArrayElements"),
                    true,
                    false,
                ) {
                    check_required_ref(
                        eb,
                        concat!("Release", $label, "ArrayElements"),
                        "jarray",
                        arr,
                    );
                    check_release_mode(eb, concat!("Release", $label, "ArrayElements"), mode);
                    if !elems.is_null() {
                        let resolved_arr = eb.resolve_object(arr);
                        let warning = {
                            let map = eb.runtime.active_arrays.lock();
                            match map.get(&elems.addr()) {
                                Some(ActiveArrayBuffer::Copy { array, kind, .. }) => {
                                    if *kind != PrimitiveArrayKind::$kind {
                                        Some(concat!(
                                            "Release",
                                            $label,
                                            "ArrayElements called with buffer of wrong element type"
                                        ))
                                    } else if !resolved_arr
                                        .as_ref()
                                        .is_some_and(|obj| obj.ptr_eq(array))
                                    {
                                        Some(concat!(
                                            "Release",
                                            $label,
                                            "ArrayElements called with mismatched array handle"
                                        ))
                                    } else {
                                        None
                                    }
                                }
                                Some(ActiveArrayBuffer::Pinned { .. }) => Some(concat!(
                                    "Release",
                                    $label,
                                    "ArrayElements called on critical pinned buffer"
                                )),
                                None => Some(concat!(
                                    "Release",
                                    $label,
                                    "ArrayElements called with unknown or already released buffer"
                                )),
                            }
                        };
                        if let Some(msg) = warning {
                            warn_jni(eb, msg);
                        }
                    }
                }
                // SAFETY: Delegating to standard implementation.
                unsafe { $in_rel(env, arr, elems, mode) }
            });
        }
        unsafe extern "system" fn $chk_get_reg(
            env: *mut JNIEnv,
            arr: $arr_ty,
            start: jsize,
            len: jsize,
            buf: *mut $elem_ty,
        ) {
            ffi_guard((), || {
                if let Some(eb) =
                    check_env_call(env, concat!("Get", $label, "ArrayRegion"), false, false)
                {
                    check_required_ref(eb, concat!("Get", $label, "ArrayRegion"), "jarray", arr);
                    check_primitive_array_kind(
                        eb,
                        concat!("Get", $label, "ArrayRegion"),
                        arr,
                        PrimitiveArrayKind::$kind,
                    );
                    if buf.is_null() && len > 0 {
                        warn_jni(
                            eb,
                            concat!(
                                "NULL buffer passed to Get",
                                $label,
                                "ArrayRegion with positive length"
                            ),
                        );
                    }
                }
                // SAFETY: Delegating to standard implementation.
                unsafe { $in_get_reg(env, arr, start, len, buf) }
            });
        }
        unsafe extern "system" fn $chk_set_reg(
            env: *mut JNIEnv,
            arr: $arr_ty,
            start: jsize,
            len: jsize,
            buf: *const $elem_ty,
        ) {
            ffi_guard((), || {
                if let Some(eb) =
                    check_env_call(env, concat!("Set", $label, "ArrayRegion"), false, false)
                {
                    check_required_ref(eb, concat!("Set", $label, "ArrayRegion"), "jarray", arr);
                    check_primitive_array_kind(
                        eb,
                        concat!("Set", $label, "ArrayRegion"),
                        arr,
                        PrimitiveArrayKind::$kind,
                    );
                    if buf.is_null() && len > 0 {
                        warn_jni(
                            eb,
                            concat!(
                                "NULL buffer passed to Set",
                                $label,
                                "ArrayRegion with positive length"
                            ),
                        );
                    }
                }
                // SAFETY: Delegating to standard implementation.
                unsafe { $in_set_reg(env, arr, start, len, buf) }
            });
        }
    };
}

define_checked_prim_array!(
    jbooleanArray,
    jboolean,
    Boolean,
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
    Byte,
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
    Char,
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
    Short,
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
    Int,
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
    Long,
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
    Float,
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
    Double,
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
    ffi_guard(JNI_ERR, || {
        if let Some(eb) = check_env_call(env, "RegisterNatives", false, false) {
            check_required_class(eb, "RegisterNatives", "jclass", cls);
            if methods_ptr.is_null() && n > 0 {
                warn_jni(eb, "NULL methods pointer passed to RegisterNatives");
            }
        }
        // SAFETY: Delegating to standard implementation.
        unsafe { native_misc::register_natives(env, cls, methods_ptr, n) }
    })
}

unsafe extern "system" fn chk_unregister_natives(env: *mut JNIEnv, cls: jclass) -> jint {
    ffi_guard(JNI_ERR, || {
        if let Some(eb) = check_env_call(env, "UnregisterNatives", false, false) {
            check_required_class(eb, "UnregisterNatives", "jclass", cls);
        }
        // SAFETY: Delegating to standard implementation.
        unsafe { native_misc::unregister_natives(env, cls) }
    })
}

unsafe extern "system" fn chk_monitor_enter(env: *mut JNIEnv, obj: jobject) -> jint {
    ffi_guard(JNI_ERR, || {
        if let Some(eb) = check_env_call(env, "MonitorEnter", false, false) {
            check_required_ref(eb, "MonitorEnter", "jobject", obj);
        }
        // SAFETY: Delegating to standard implementation.
        unsafe { native_misc::monitor_enter(env, obj) }
    })
}

unsafe extern "system" fn chk_monitor_exit(env: *mut JNIEnv, obj: jobject) -> jint {
    ffi_guard(JNI_ERR, || {
        if let Some(eb) = check_env_call(env, "MonitorExit", true, false) {
            check_required_ref(eb, "MonitorExit", "jobject", obj);
        }
        // SAFETY: Delegating to standard implementation.
        unsafe { native_misc::monitor_exit(env, obj) }
    })
}

unsafe extern "system" fn chk_get_java_vm(env: *mut JNIEnv, vm: *mut *mut JavaVM) -> jint {
    ffi_guard(JNI_ERR, || {
        if let Some(eb) = check_env_call(env, "GetJavaVM", true, false)
            && vm.is_null()
        {
            warn_jni(eb, "NULL vm output pointer passed to GetJavaVM");
        }
        // SAFETY: Delegating to standard implementation.
        unsafe { native_misc::get_java_vm(env, vm) }
    })
}

unsafe extern "system" fn chk_get_primitive_array_critical(
    env: *mut JNIEnv,
    arr: jarray,
    is_copy: *mut jboolean,
) -> *mut c_void {
    ffi_guard(null_mut(), || {
        if let Some(eb) = check_env_call(env, "GetPrimitiveArrayCritical", false, true) {
            check_any_primitive_array(eb, "GetPrimitiveArrayCritical", arr);
        }
        // SAFETY: Delegating to standard implementation.
        unsafe { arrays::get_primitive_array_critical(env, arr, is_copy) }
    })
}

unsafe extern "system" fn chk_release_primitive_array_critical(
    env: *mut JNIEnv,
    arr: jarray,
    carray: *mut c_void,
    mode: jint,
) {
    ffi_guard((), || {
        if let Some(eb) = check_env_call(env, "ReleasePrimitiveArrayCritical", true, true) {
            check_required_ref(eb, "ReleasePrimitiveArrayCritical", "jarray", arr);
            check_release_mode(eb, "ReleasePrimitiveArrayCritical", mode);
            if eb.critical_depth.load(Ordering::Relaxed) == 0 {
                warn_jni(
                    eb,
                    "ReleasePrimitiveArrayCritical called outside of a critical section",
                );
            }
            if !carray.is_null() {
                let resolved_arr = eb.resolve_object(arr);
                let warning = {
                    let map = eb.runtime.active_arrays.lock();
                    match map.get(&carray.addr()) {
                        Some(ActiveArrayBuffer::Pinned { array, .. }) => {
                            if resolved_arr.as_ref().is_some_and(|obj| obj.ptr_eq(array)) {
                                None
                            } else {
                                Some(
                                    "ReleasePrimitiveArrayCritical called with mismatched array handle",
                                )
                            }
                        }
                        Some(ActiveArrayBuffer::Copy { .. }) => Some(
                            "ReleasePrimitiveArrayCritical called on non-critical array buffer",
                        ),
                        None => Some(
                            "ReleasePrimitiveArrayCritical called with unknown or already released buffer",
                        ),
                    }
                };
                if let Some(msg) = warning {
                    warn_jni(eb, msg);
                }
            }
        }
        // SAFETY: Delegating to standard implementation.
        unsafe { arrays::release_primitive_array_critical(env, arr, carray, mode) }
    });
}

unsafe extern "system" fn chk_new_weak_global_ref(env: *mut JNIEnv, obj: jobject) -> jweak {
    ffi_guard(null_mut(), || {
        if let Some(eb) = check_env_call(env, "NewWeakGlobalRef", false, false) {
            check_non_null_ref(eb, "NewWeakGlobalRef", obj);
        }
        // SAFETY: Delegating to standard implementation.
        unsafe { references::new_weak_global_ref(env, obj) }
    })
}

unsafe extern "system" fn chk_delete_weak_global_ref(env: *mut JNIEnv, r: jweak) {
    ffi_guard((), || {
        if let Some(eb) = check_env_call(env, "DeleteWeakGlobalRef", true, false)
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
    });
}

unsafe extern "system" fn chk_exception_check(env: *mut JNIEnv) -> jboolean {
    ffi_guard(JNI_FALSE, || {
        let _ = check_env_call(env, "ExceptionCheck", true, false);
        // SAFETY: Delegating to standard implementation.
        unsafe { exceptions::exception_check(env) }
    })
}

unsafe extern "system" fn chk_new_direct_byte_buffer(
    env: *mut JNIEnv,
    addr: *mut c_void,
    cap: jlong,
) -> jobject {
    ffi_guard(null_mut(), || {
        let _ = check_env_call(env, "NewDirectByteBuffer", false, false);
        // SAFETY: Delegating to standard implementation.
        let res = unsafe { native_misc::new_direct_byte_buffer(env, addr, cap) };
        check_local_capacity(env, "NewDirectByteBuffer", res);
        res
    })
}

unsafe extern "system" fn chk_get_direct_buffer_address(
    env: *mut JNIEnv,
    buf: jobject,
) -> *mut c_void {
    ffi_guard(null_mut(), || {
        if let Some(eb) = check_env_call(env, "GetDirectBufferAddress", false, false) {
            check_required_ref(eb, "GetDirectBufferAddress", "buf", buf);
        }
        // SAFETY: Delegating to standard implementation.
        unsafe { native_misc::get_direct_buffer_address(env, buf) }
    })
}

unsafe extern "system" fn chk_get_direct_buffer_capacity(env: *mut JNIEnv, buf: jobject) -> jlong {
    ffi_guard(-1, || {
        if let Some(eb) = check_env_call(env, "GetDirectBufferCapacity", false, false) {
            check_required_ref(eb, "GetDirectBufferCapacity", "buf", buf);
        }
        // SAFETY: Delegating to standard implementation.
        unsafe { native_misc::get_direct_buffer_capacity(env, buf) }
    })
}

unsafe extern "system" fn chk_get_object_ref_type(
    env: *mut JNIEnv,
    obj: jobject,
) -> JObjectRefType {
    ffi_guard(JObjectRefType::Invalid, || {
        let _ = check_env_call(env, "GetObjectRefType", true, false);
        // SAFETY: Delegating to standard implementation.
        unsafe { references::get_object_ref_type(env, obj) }
    })
}

unsafe extern "system" fn chk_get_module(env: *mut JNIEnv, cls: jclass) -> jobject {
    ffi_guard(null_mut(), || {
        if let Some(eb) = check_env_call(env, "GetModule", false, false) {
            check_required_class(eb, "GetModule", "jclass", cls);
        }
        // SAFETY: Delegating to standard implementation.
        let res = unsafe { version_class::get_module(env, cls) };
        check_local_capacity(env, "GetModule", res);
        res
    })
}

unsafe extern "system" fn chk_is_virtual_thread(env: *mut JNIEnv, obj: jobject) -> jboolean {
    ffi_guard(JNI_FALSE, || {
        if let Some(eb) = check_env_call(env, "IsVirtualThread", false, false) {
            check_non_null_ref(eb, "IsVirtualThread", obj);
        }
        // SAFETY: Delegating to standard implementation.
        unsafe { version_class::is_virtual_thread(env, obj) }
    })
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ConfigurationBuilder, VM};
    use ristretto_classfile::JavaString;
    use ristretto_classloader::Reference;
    use ristretto_types::JavaObject as _;

    #[tokio::test]
    async fn checked_jni_assignability_and_method_field_diagnostics() -> crate::Result<()> {
        let vm = VM::new(ConfigurationBuilder::default().check_jni(true).build()?).await?;
        let runtime = vm.jni_runtime().clone();
        let thread = vm.primordial_thread().await?;

        let str_cls = thread.class("java/lang/String").await?;
        let char_seq_cls = thread.class("java/lang/CharSequence").await?;
        let int_cls = thread.class("java/lang/Integer").await?;
        let num_cls = thread.class("java/lang/Number").await?;
        let run_cls = thread.class("java/lang/Runnable").await?;

        assert!(is_class_assignable_sync(&str_cls, &char_seq_cls));
        assert!(is_class_assignable_sync(&int_cls, &num_cls));
        assert!(!is_class_assignable_sync(&str_cls, &run_cls));
        assert!(is_named_class_assignable_sync(
            &str_cls,
            "java/lang/CharSequence"
        ));
        assert!(is_named_class_assignable_sync(&int_cls, "java/lang/Number"));
        assert!(!is_named_class_assignable_sync(
            &str_cls,
            "java/lang/Runnable"
        ));

        let str_val = "hello".to_object(&*thread).await?;
        let arr_val = Value::new_object(vm.garbage_collector(), Reference::from(vec![1i32]));
        let str_len = str_cls
            .method("length", "()I")
            .ok_or_else(|| crate::Error::InternalError("missing String.length".to_string()))?;
        let str_concat = str_cls
            .method("concat", "(Ljava/lang/String;)Ljava/lang/String;")
            .ok_or_else(|| crate::Error::InternalError("missing String.concat".to_string()))?;
        let len_mid = runtime.ids.intern_method(Arc::clone(&str_cls), str_len);
        let concat_mid = runtime.ids.intern_method(Arc::clone(&str_cls), str_concat);

        let guard = runtime.enter_native_call(thread);
        let env_box = guard.env_box();
        let env = guard.env_ptr();
        let str_ref = env_box.new_local_ref(&str_val);
        let arr_ref = env_box.new_local_ref(&arr_val);

        // `check_local_capacity` ignores null env.
        check_local_capacity(null_mut(), "Test", str_ref);

        // `check_object_field_value_compatible` across null, invalid ref, array/object mismatches.
        let string_ft = FieldType::Object(JavaString::from("java/lang/String"));
        let serializable_ft = FieldType::Object(JavaString::from("java/io/Serializable"));
        let array_ft = FieldType::Array(Box::new(FieldType::Base(BaseType::Int)));
        check_object_field_value_compatible(env_box, "SetObjectField", &string_ft, null_mut());
        let bogus_ref = std::ptr::without_provenance_mut::<c_void>(0x10);
        check_object_field_value_compatible(env_box, "SetObjectField", &string_ft, bogus_ref);
        check_object_field_value_compatible(env_box, "SetObjectField", &serializable_ft, arr_ref);
        check_object_field_value_compatible(env_box, "SetObjectField", &string_ft, arr_ref);
        check_object_field_value_compatible(env_box, "SetObjectField", &array_ft, str_ref);

        // `validate_method_id` mismatches (static/instance and return type) + `check_jvalue_object_args`.
        assert!(validate_method_id(
            env_box,
            "CallStaticVoidMethod",
            len_mid,
            true,
            ExpectedReturnType::Void,
            None,
        ));
        let jval_arg = JValue { l: str_ref };
        // SAFETY: `concat_mid` takes 1 object parameter matching `jval_arg`.
        unsafe {
            check_jvalue_object_args(
                env_box,
                "CallObjectMethodA",
                concat_mid,
                &raw const jval_arg,
            );
            check_jvalue_object_args(env_box, "CallObjectMethodA", concat_mid, null());
            check_jvalue_object_args(env_box, "CallObjectMethodA", null_mut(), null());
            let _ = chk_define_class(env, null(), null_mut(), null(), 4);
            let _ = env_box.take_pending_exception();
            let _ = chk_register_natives(env, null_mut(), null(), 1);
            let _ = env_box.take_pending_exception();
        }

        drop(guard);
        Ok(())
    }

    #[tokio::test]
    async fn checked_jni_string_and_array_buffer_diagnostics() -> crate::Result<()> {
        let vm = VM::new(ConfigurationBuilder::default().check_jni(true).build()?).await?;
        let runtime = vm.jni_runtime().clone();
        let thread = vm.primordial_thread().await?;

        let s1 = "latin1".to_object(&*thread).await?;
        let s2 = "other".to_object(&*thread).await?;
        let utf16 = "\u{4E2D}\u{6587}".to_object(&*thread).await?;

        let guard = runtime.enter_native_call(thread);
        let env_box = guard.env_box();
        let env = guard.env_ptr();
        let s1_ref = env_box.new_local_ref(&s1);
        let s2_ref = env_box.new_local_ref(&s2);
        let u16_ref = env_box.new_local_ref(&utf16);

        // SAFETY: `env` and local refs are valid within this guard.
        unsafe {
            // Null buffer with positive length warnings on strings.
            assert!(chk_new_string(env, null(), 2).is_null());
            let _ = env_box.take_pending_exception();
            chk_get_string_region(env, s1_ref, 0, 2, null_mut());

            // Mismatched string handles and wrong buffer kinds for ReleaseString* APIs.
            let chars = chk_get_string_chars(env, s1_ref, null_mut());
            let utf = chk_get_string_utf_chars(env, s1_ref, null_mut());
            chk_release_string_chars(env, s1_ref, utf.cast());
            chk_release_string_utf_chars(env, s1_ref, chars.cast());
            chk_release_string_chars(env, s2_ref, chars);
            chk_release_string_utf_chars(env, s2_ref, utf);

            // Critical string release diagnostics (copy fallback, pinned UTF-16, wrong kind, unknown).
            let crit_copy = chk_get_string_critical(env, s1_ref, null_mut());
            let crit_pin = chk_get_string_critical(env, u16_ref, null_mut());
            let dummy_u16: u16 = 0;
            chk_release_string_critical(env, s1_ref, &raw const dummy_u16);
            chk_release_string_critical(env, s2_ref, crit_copy);
            chk_release_string_critical(env, s2_ref, crit_pin);
            let chars2 = chk_get_string_chars(env, s1_ref, null_mut());
            chk_release_string_critical(env, s1_ref, chars2);
            chk_release_string_chars(env, s1_ref, chars2);

            // Primitive array diagnostics (null regions, wrong element type, critical vs copy).
            let int_arr1 = chk_new_int_array(env, 4);
            let int_arr2 = chk_new_int_array(env, 4);
            let byte_arr = chk_new_byte_array(env, 4);
            chk_get_int_array_region(env, int_arr1, 0, 2, null_mut());
            chk_set_int_array_region(env, int_arr1, 0, 2, null());

            let byte_elems = chk_get_byte_array_elements(env, byte_arr, null_mut());
            chk_release_int_array_elements(env, int_arr1, byte_elems.cast(), 0);
            chk_release_primitive_array_critical(env, byte_arr, byte_elems.cast(), 0);
            chk_release_byte_array_elements(env, byte_arr, byte_elems, 0);

            let crit_arr = chk_get_primitive_array_critical(env, int_arr1, null_mut());
            chk_release_int_array_elements(env, int_arr1, crit_arr.cast(), 0);
            let mut dummy_u8: u8 = 0;
            chk_release_primitive_array_critical(env, int_arr1, (&raw mut dummy_u8).cast(), 0);
            chk_release_primitive_array_critical(env, int_arr2, crit_arr, 0);
        }

        drop(guard);
        Ok(())
    }
}
