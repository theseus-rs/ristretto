//! JNI instance and static field lookup and getter/setter functions.

#![expect(
    unsafe_code,
    reason = "C-ABI JNI field accessors dereference JNIEnv* and opaque jfieldID pointers"
)]

use super::{cstr_to_string, env_ref, resolve_jclass, set_error_as_exception, throw_java_error};
use crate::JavaError;
use crate::jni::state::JniEnvBox;
use crate::jni::types::{
    JNIEnv, jboolean, jbyte, jchar, jclass, jdouble, jfieldID, jfloat, jint, jlong, jobject, jshort,
};
use ristretto_classfile::{FieldAccessFlags, FieldType};
use ristretto_classloader::Value;
use std::ffi::c_char;
use std::ptr::null_mut;

fn lookup_field_id(
    env: *mut JNIEnv,
    clazz: jclass,
    name: *const c_char,
    sig: *const c_char,
    want_static: bool,
) -> jfieldID {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return null_mut();
    };
    let Some(class) = resolve_jclass(env, clazz, true) else {
        return null_mut();
    };
    // SAFETY: `name` and `sig` are NUL-terminated MUTF-8 C strings.
    let (Some(field_name), Some(field_sig)) = (unsafe { cstr_to_string(name) }, unsafe {
        cstr_to_string(sig)
    }) else {
        throw_java_error(env, JavaError::NoSuchFieldError("null".to_string()));
        return null_mut();
    };
    let Ok(field_type) = FieldType::parse(&field_sig) else {
        throw_java_error(
            env,
            JavaError::NoSuchFieldError(format!("{}.{field_name}:{field_sig}", class.name())),
        );
        return null_mut();
    };
    match class.resolve_field(&field_name, Some(&field_type)) {
        Ok(Some((declaring_class, field)))
            if field.access_flags().contains(FieldAccessFlags::STATIC) == want_static =>
        {
            env.runtime.ids.intern_field(declaring_class, field)
        }
        _ => {
            throw_java_error(
                env,
                JavaError::NoSuchFieldError(format!("{}.{field_name}:{field_sig}", class.name())),
            );
            null_mut()
        }
    }
}

/// `GetFieldID(JNIEnv *env, jclass clazz, const char *name, const char *sig)`.
pub(crate) unsafe extern "system" fn get_field_id(
    env: *mut JNIEnv,
    clazz: jclass,
    name: *const c_char,
    sig: *const c_char,
) -> jfieldID {
    lookup_field_id(env, clazz, name, sig, false)
}

/// `GetStaticFieldID(JNIEnv *env, jclass clazz, const char *name, const char *sig)`.
pub(crate) unsafe extern "system" fn get_static_field_id(
    env: *mut JNIEnv,
    clazz: jclass,
    name: *const c_char,
    sig: *const c_char,
) -> jfieldID {
    lookup_field_id(env, clazz, name, sig, true)
}

fn read_instance_field(env: &JniEnvBox, obj: jobject, field_id: jfieldID) -> Option<Value> {
    let Some(gc_obj) = env.resolve_object(obj) else {
        throw_java_error(
            env,
            JavaError::NullPointerException(Some("null object in GetField".to_string())),
        );
        return None;
    };
    // SAFETY: `field_id` was issued by this VM's `IdRegistry`.
    let entry = (unsafe { env.runtime.ids.resolve_field(field_id) })?;
    let Ok(view) = gc_obj.as_object_view() else {
        return None;
    };
    match view.value_in_class(&entry.declaring_class, entry.name.as_str()) {
        Ok(val) => Some(val),
        Err(error) => {
            set_error_as_exception(env, error.into());
            None
        }
    }
}

fn write_instance_field(env: &JniEnvBox, obj: jobject, field_id: jfieldID, value: Value) {
    let Some(gc_obj) = env.resolve_object(obj) else {
        throw_java_error(
            env,
            JavaError::NullPointerException(Some("null object in SetField".to_string())),
        );
        return;
    };
    // SAFETY: `field_id` was issued by this VM's `IdRegistry`.
    let Some(entry) = (unsafe { env.runtime.ids.resolve_field(field_id) }) else {
        return;
    };
    let Ok(mut view) = gc_obj.as_object_view() else {
        return;
    };
    if let Err(error) = view.set_value_in_class(&entry.declaring_class, entry.name.as_str(), value)
    {
        set_error_as_exception(env, error.into());
    }
}

fn read_static_field(env: &JniEnvBox, field_id: jfieldID) -> Option<Value> {
    // SAFETY: `field_id` was issued by this VM's `IdRegistry`.
    let entry = (unsafe { env.runtime.ids.resolve_field(field_id) })?;
    match entry.declaring_class.static_value(entry.name.as_str()) {
        Ok(val) => Some(val),
        Err(error) => {
            set_error_as_exception(env, error.into());
            None
        }
    }
}

fn write_static_field(env: &JniEnvBox, field_id: jfieldID, value: Value) {
    // SAFETY: `field_id` was issued by this VM's `IdRegistry`.
    let Some(entry) = (unsafe { env.runtime.ids.resolve_field(field_id) }) else {
        return;
    };
    // Use `set_static_value_unchecked` because JNI `SetStatic<Type>Field` permits writing even
    // `final` static fields (matching HotSpot).
    if let Err(error) = entry
        .declaring_class
        .set_static_value_unchecked(entry.name.as_str(), value)
    {
        set_error_as_exception(env, error.into());
    }
}

pub(crate) unsafe extern "system" fn get_object_field(
    env: *mut JNIEnv,
    obj: jobject,
    field_id: jfieldID,
) -> jobject {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return null_mut();
    };
    read_instance_field(env, obj, field_id).map_or(null_mut(), |v| env.new_local_ref(&v))
}

pub(crate) unsafe extern "system" fn get_boolean_field(
    env: *mut JNIEnv,
    obj: jobject,
    field_id: jfieldID,
) -> jboolean {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return 0;
    };
    read_instance_field(env, obj, field_id)
        .and_then(|v| v.as_i32().ok())
        .map_or(0, |i| u8::from(i != 0))
}

#[expect(clippy::cast_possible_truncation, reason = "JVM int narrows to jbyte")]
pub(crate) unsafe extern "system" fn get_byte_field(
    env: *mut JNIEnv,
    obj: jobject,
    field_id: jfieldID,
) -> jbyte {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return 0;
    };
    read_instance_field(env, obj, field_id)
        .and_then(|v| v.as_i32().ok())
        .map_or(0, |i| i as jbyte)
}

#[expect(clippy::cast_possible_truncation, reason = "JVM int narrows to jchar")]
pub(crate) unsafe extern "system" fn get_char_field(
    env: *mut JNIEnv,
    obj: jobject,
    field_id: jfieldID,
) -> jchar {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return 0;
    };
    read_instance_field(env, obj, field_id)
        .and_then(|v| v.as_i32().ok())
        .map_or(0, |i| i.cast_unsigned() as jchar)
}

#[expect(clippy::cast_possible_truncation, reason = "JVM int narrows to jshort")]
pub(crate) unsafe extern "system" fn get_short_field(
    env: *mut JNIEnv,
    obj: jobject,
    field_id: jfieldID,
) -> jshort {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return 0;
    };
    read_instance_field(env, obj, field_id)
        .and_then(|v| v.as_i32().ok())
        .map_or(0, |i| i as jshort)
}

pub(crate) unsafe extern "system" fn get_int_field(
    env: *mut JNIEnv,
    obj: jobject,
    field_id: jfieldID,
) -> jint {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return 0;
    };
    read_instance_field(env, obj, field_id)
        .and_then(|v| v.as_i32().ok())
        .unwrap_or(0)
}

pub(crate) unsafe extern "system" fn get_long_field(
    env: *mut JNIEnv,
    obj: jobject,
    field_id: jfieldID,
) -> jlong {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return 0;
    };
    read_instance_field(env, obj, field_id)
        .and_then(|v| v.as_i64().ok())
        .unwrap_or(0)
}

pub(crate) unsafe extern "system" fn get_float_field(
    env: *mut JNIEnv,
    obj: jobject,
    field_id: jfieldID,
) -> jfloat {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return 0.0;
    };
    read_instance_field(env, obj, field_id)
        .and_then(|v| v.as_f32().ok())
        .unwrap_or(0.0)
}

pub(crate) unsafe extern "system" fn get_double_field(
    env: *mut JNIEnv,
    obj: jobject,
    field_id: jfieldID,
) -> jdouble {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return 0.0;
    };
    read_instance_field(env, obj, field_id)
        .and_then(|v| v.as_f64().ok())
        .unwrap_or(0.0)
}

pub(crate) unsafe extern "system" fn set_object_field(
    env: *mut JNIEnv,
    obj: jobject,
    field_id: jfieldID,
    val: jobject,
) {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return;
    };
    let value = env.resolve_value(val);
    write_instance_field(env, obj, field_id, value);
}

pub(crate) unsafe extern "system" fn set_boolean_field(
    env: *mut JNIEnv,
    obj: jobject,
    field_id: jfieldID,
    val: jboolean,
) {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return;
    };
    write_instance_field(env, obj, field_id, Value::Int(i32::from(val != 0)));
}

pub(crate) unsafe extern "system" fn set_byte_field(
    env: *mut JNIEnv,
    obj: jobject,
    field_id: jfieldID,
    val: jbyte,
) {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return;
    };
    write_instance_field(env, obj, field_id, Value::Int(i32::from(val)));
}

pub(crate) unsafe extern "system" fn set_char_field(
    env: *mut JNIEnv,
    obj: jobject,
    field_id: jfieldID,
    val: jchar,
) {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return;
    };
    write_instance_field(env, obj, field_id, Value::Int(i32::from(val)));
}

pub(crate) unsafe extern "system" fn set_short_field(
    env: *mut JNIEnv,
    obj: jobject,
    field_id: jfieldID,
    val: jshort,
) {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return;
    };
    write_instance_field(env, obj, field_id, Value::Int(i32::from(val)));
}

pub(crate) unsafe extern "system" fn set_int_field(
    env: *mut JNIEnv,
    obj: jobject,
    field_id: jfieldID,
    val: jint,
) {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return;
    };
    write_instance_field(env, obj, field_id, Value::Int(val));
}

pub(crate) unsafe extern "system" fn set_long_field(
    env: *mut JNIEnv,
    obj: jobject,
    field_id: jfieldID,
    val: jlong,
) {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return;
    };
    write_instance_field(env, obj, field_id, Value::Long(val));
}

pub(crate) unsafe extern "system" fn set_float_field(
    env: *mut JNIEnv,
    obj: jobject,
    field_id: jfieldID,
    val: jfloat,
) {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return;
    };
    write_instance_field(env, obj, field_id, Value::Float(val));
}

pub(crate) unsafe extern "system" fn set_double_field(
    env: *mut JNIEnv,
    obj: jobject,
    field_id: jfieldID,
    val: jdouble,
) {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return;
    };
    write_instance_field(env, obj, field_id, Value::Double(val));
}

pub(crate) unsafe extern "system" fn get_static_object_field(
    env: *mut JNIEnv,
    _clazz: jclass,
    field_id: jfieldID,
) -> jobject {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return null_mut();
    };
    read_static_field(env, field_id).map_or(null_mut(), |v| env.new_local_ref(&v))
}

pub(crate) unsafe extern "system" fn get_static_boolean_field(
    env: *mut JNIEnv,
    _clazz: jclass,
    field_id: jfieldID,
) -> jboolean {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return 0;
    };
    read_static_field(env, field_id)
        .and_then(|v| v.as_i32().ok())
        .map_or(0, |i| u8::from(i != 0))
}

#[expect(clippy::cast_possible_truncation, reason = "JVM int narrows to jbyte")]
pub(crate) unsafe extern "system" fn get_static_byte_field(
    env: *mut JNIEnv,
    _clazz: jclass,
    field_id: jfieldID,
) -> jbyte {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return 0;
    };
    read_static_field(env, field_id)
        .and_then(|v| v.as_i32().ok())
        .map_or(0, |i| i as jbyte)
}

#[expect(clippy::cast_possible_truncation, reason = "JVM int narrows to jchar")]
pub(crate) unsafe extern "system" fn get_static_char_field(
    env: *mut JNIEnv,
    _clazz: jclass,
    field_id: jfieldID,
) -> jchar {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return 0;
    };
    read_static_field(env, field_id)
        .and_then(|v| v.as_i32().ok())
        .map_or(0, |i| i.cast_unsigned() as jchar)
}

#[expect(clippy::cast_possible_truncation, reason = "JVM int narrows to jshort")]
pub(crate) unsafe extern "system" fn get_static_short_field(
    env: *mut JNIEnv,
    _clazz: jclass,
    field_id: jfieldID,
) -> jshort {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return 0;
    };
    read_static_field(env, field_id)
        .and_then(|v| v.as_i32().ok())
        .map_or(0, |i| i as jshort)
}

pub(crate) unsafe extern "system" fn get_static_int_field(
    env: *mut JNIEnv,
    _clazz: jclass,
    field_id: jfieldID,
) -> jint {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return 0;
    };
    read_static_field(env, field_id)
        .and_then(|v| v.as_i32().ok())
        .unwrap_or(0)
}

pub(crate) unsafe extern "system" fn get_static_long_field(
    env: *mut JNIEnv,
    _clazz: jclass,
    field_id: jfieldID,
) -> jlong {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return 0;
    };
    read_static_field(env, field_id)
        .and_then(|v| v.as_i64().ok())
        .unwrap_or(0)
}

pub(crate) unsafe extern "system" fn get_static_float_field(
    env: *mut JNIEnv,
    _clazz: jclass,
    field_id: jfieldID,
) -> jfloat {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return 0.0;
    };
    read_static_field(env, field_id)
        .and_then(|v| v.as_f32().ok())
        .unwrap_or(0.0)
}

pub(crate) unsafe extern "system" fn get_static_double_field(
    env: *mut JNIEnv,
    _clazz: jclass,
    field_id: jfieldID,
) -> jdouble {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return 0.0;
    };
    read_static_field(env, field_id)
        .and_then(|v| v.as_f64().ok())
        .unwrap_or(0.0)
}

pub(crate) unsafe extern "system" fn set_static_object_field(
    env: *mut JNIEnv,
    _clazz: jclass,
    field_id: jfieldID,
    value: jobject,
) {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return;
    };
    let val = env.resolve_value(value);
    write_static_field(env, field_id, val);
}

pub(crate) unsafe extern "system" fn set_static_boolean_field(
    env: *mut JNIEnv,
    _clazz: jclass,
    field_id: jfieldID,
    value: jboolean,
) {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return;
    };
    write_static_field(env, field_id, Value::Int(i32::from(value != 0)));
}

pub(crate) unsafe extern "system" fn set_static_byte_field(
    env: *mut JNIEnv,
    _clazz: jclass,
    field_id: jfieldID,
    value: jbyte,
) {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return;
    };
    write_static_field(env, field_id, Value::Int(i32::from(value)));
}

pub(crate) unsafe extern "system" fn set_static_char_field(
    env: *mut JNIEnv,
    _clazz: jclass,
    field_id: jfieldID,
    value: jchar,
) {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return;
    };
    write_static_field(env, field_id, Value::Int(i32::from(value)));
}

pub(crate) unsafe extern "system" fn set_static_short_field(
    env: *mut JNIEnv,
    _clazz: jclass,
    field_id: jfieldID,
    value: jshort,
) {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return;
    };
    write_static_field(env, field_id, Value::Int(i32::from(value)));
}

pub(crate) unsafe extern "system" fn set_static_int_field(
    env: *mut JNIEnv,
    _clazz: jclass,
    field_id: jfieldID,
    value: jint,
) {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return;
    };
    write_static_field(env, field_id, Value::Int(value));
}

pub(crate) unsafe extern "system" fn set_static_long_field(
    env: *mut JNIEnv,
    _clazz: jclass,
    field_id: jfieldID,
    value: jlong,
) {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return;
    };
    write_static_field(env, field_id, Value::Long(value));
}

pub(crate) unsafe extern "system" fn set_static_float_field(
    env: *mut JNIEnv,
    _clazz: jclass,
    field_id: jfieldID,
    value: jfloat,
) {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return;
    };
    write_static_field(env, field_id, Value::Float(value));
}

pub(crate) unsafe extern "system" fn set_static_double_field(
    env: *mut JNIEnv,
    _clazz: jclass,
    field_id: jfieldID,
    value: jdouble,
) {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return;
    };
    write_static_field(env, field_id, Value::Double(value));
}
