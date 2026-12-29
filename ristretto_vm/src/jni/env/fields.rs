//! JNI instance and static field lookup and getter/setter functions.

#![expect(
    unsafe_code,
    reason = "C-ABI JNI field accessors dereference JNIEnv* and opaque jfieldID pointers"
)]

use super::{
    cstr_to_string, env_ref, ffi_guard, resolve_jclass, run_async, set_error_as_exception,
    throw_java_error,
};
use crate::JavaError;
use crate::jni::state::JniEnvBox;
use crate::jni::types::{
    JNIEnv, jboolean, jbyte, jchar, jclass, jdouble, jfieldID, jfloat, jint, jlong, jobject, jshort,
};
use ristretto_classfile::{FieldAccessFlags, FieldType};
use ristretto_classloader::{Class, Field, Value};
use ristretto_types::Thread as _;
use std::ffi::c_char;
use std::ptr::null_mut;
use std::sync::Arc;

/// Resolves a field by `(name, field_type)` filtering by `want_static` (matching `HotSpot`'s
/// `InstanceKlass::find_field` so e.g. a subclass `static` field does not shadow a superclass
/// instance field of the same name and descriptor).
fn resolve_field_matching_static(
    class: &Arc<Class>,
    name: &str,
    field_type: &FieldType,
    want_static: bool,
) -> Option<(Arc<Class>, Arc<Field>)> {
    let candidates = if want_static {
        class.static_fields()
    } else {
        class.object_fields()
    };
    if let Some(field) = candidates.iter().find(|field| {
        field.name() == name
            && field.field_type() == field_type
            && field.access_flags().contains(FieldAccessFlags::STATIC) == want_static
    }) {
        return Some((Arc::clone(class), Arc::clone(field)));
    }
    if want_static && let Ok(interfaces) = class.interfaces() {
        for interface in interfaces {
            if let Some(found) =
                resolve_field_matching_static(&interface, name, field_type, want_static)
            {
                return Some(found);
            }
        }
    }
    if let Ok(Some(parent)) = class.parent() {
        return resolve_field_matching_static(&parent, name, field_type, want_static);
    }
    None
}

fn lookup_field_id(
    env: *mut JNIEnv,
    clazz: jclass,
    name: *const c_char,
    sig: *const c_char,
    want_static: bool,
) -> jfieldID {
    ffi_guard(null_mut(), || {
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
        if let Some((declaring_class, field)) =
            resolve_field_matching_static(&class, &field_name, &field_type, want_static)
        {
            env.runtime.ids.intern_field(declaring_class, field)
        } else {
            throw_java_error(
                env,
                JavaError::NoSuchFieldError(format!("{}.{field_name}:{field_sig}", class.name())),
            );
            null_mut()
        }
    })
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

fn set_field_error(env: &JniEnvBox, error: ristretto_classloader::Error) {
    match error {
        ristretto_classloader::Error::IllegalAccessError(msg) => {
            throw_java_error(env, JavaError::IllegalAccessError(msg));
        }
        ristretto_classloader::Error::FieldNotFound {
            class_name,
            field_name,
        } => {
            throw_java_error(
                env,
                JavaError::NoSuchFieldError(format!("{class_name}.{field_name}")),
            );
        }
        other => set_error_as_exception(env, other.into()),
    }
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
    let Some(entry) = (unsafe { env.runtime.ids.resolve_field(field_id) }) else {
        throw_java_error(
            env,
            JavaError::NullPointerException(Some("jfieldID is null".to_string())),
        );
        return None;
    };
    if entry.is_static {
        throw_java_error(
            env,
            JavaError::IncompatibleClassChangeError(format!(
                "Expected instance field, found static {}.{}",
                entry.declaring_class.name(),
                entry.name
            )),
        );
        return None;
    }
    let Ok(view) = gc_obj.as_object_view() else {
        throw_java_error(
            env,
            JavaError::IllegalArgumentException("Expected object instance in GetField".to_string()),
        );
        return None;
    };
    let Some(slot) = view
        .class()
        .object_field_layout()
        .ok()
        .and_then(|fields| fields.iter().position(|f| Arc::ptr_eq(f, &entry.field)))
    else {
        throw_java_error(
            env,
            JavaError::IllegalArgumentException(format!(
                "Object of type {} does not contain field {}.{}",
                view.class().name(),
                entry.declaring_class.name(),
                entry.name
            )),
        );
        return None;
    };
    match view.value_in_class(&entry.declaring_class, slot) {
        Ok(val) => Some(val),
        Err(error) => {
            set_field_error(env, error);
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
        throw_java_error(
            env,
            JavaError::NullPointerException(Some("jfieldID is null".to_string())),
        );
        return;
    };
    if entry.is_static {
        throw_java_error(
            env,
            JavaError::IncompatibleClassChangeError(format!(
                "Expected instance field, found static {}.{}",
                entry.declaring_class.name(),
                entry.name
            )),
        );
        return;
    }
    let Ok(mut view) = gc_obj.as_object_view() else {
        throw_java_error(
            env,
            JavaError::IllegalArgumentException("Expected object instance in SetField".to_string()),
        );
        return;
    };
    let Some(slot) = view
        .class()
        .object_field_layout()
        .ok()
        .and_then(|fields| fields.iter().position(|f| Arc::ptr_eq(f, &entry.field)))
    else {
        throw_java_error(
            env,
            JavaError::IllegalArgumentException(format!(
                "Object of type {} does not contain field {}.{}",
                view.class().name(),
                entry.declaring_class.name(),
                entry.name
            )),
        );
        return;
    };
    if let Err(error) = view.set_value_in_class(&entry.declaring_class, slot, value) {
        set_field_error(env, error);
    }
}

fn ensure_declaring_class_initialized(env: &JniEnvBox, declaring_class: &Arc<Class>) -> bool {
    if declaring_class.is_initialized().unwrap_or(false) {
        return true;
    }
    let thread = Arc::clone(&env.thread);
    let cls = Arc::clone(declaring_class);
    match run_async(env, async move { thread.resolve_class(&cls, true).await }) {
        Ok(_) => true,
        Err(error) => {
            set_error_as_exception(env, error);
            false
        }
    }
}

fn read_static_field(env: &JniEnvBox, field_id: jfieldID) -> Option<Value> {
    // SAFETY: `field_id` was issued by this VM's `IdRegistry`.
    let Some(entry) = (unsafe { env.runtime.ids.resolve_field(field_id) }) else {
        throw_java_error(
            env,
            JavaError::NullPointerException(Some("jfieldID is null".to_string())),
        );
        return None;
    };
    if !entry.is_static {
        throw_java_error(
            env,
            JavaError::IncompatibleClassChangeError(format!(
                "Expected static field, found instance {}.{}",
                entry.declaring_class.name(),
                entry.name
            )),
        );
        return None;
    }
    if !ensure_declaring_class_initialized(env, &entry.declaring_class) {
        return None;
    }
    let Some(slot) = entry
        .declaring_class
        .static_fields()
        .iter()
        .position(|f| Arc::ptr_eq(f, &entry.field))
    else {
        throw_java_error(
            env,
            JavaError::NoSuchFieldError(format!("{}.{}", entry.declaring_class.name(), entry.name)),
        );
        return None;
    };
    match entry.declaring_class.static_value(slot) {
        Ok(val) => Some(val),
        Err(error) => {
            set_field_error(env, error);
            None
        }
    }
}

fn write_static_field(env: &JniEnvBox, field_id: jfieldID, value: Value) {
    // SAFETY: `field_id` was issued by this VM's `IdRegistry`.
    let Some(entry) = (unsafe { env.runtime.ids.resolve_field(field_id) }) else {
        throw_java_error(
            env,
            JavaError::NullPointerException(Some("jfieldID is null".to_string())),
        );
        return;
    };
    if !entry.is_static {
        throw_java_error(
            env,
            JavaError::IncompatibleClassChangeError(format!(
                "Expected static field, found instance {}.{}",
                entry.declaring_class.name(),
                entry.name
            )),
        );
        return;
    }
    if !ensure_declaring_class_initialized(env, &entry.declaring_class) {
        return;
    }
    let Some(slot) = entry
        .declaring_class
        .static_fields()
        .iter()
        .position(|f| Arc::ptr_eq(f, &entry.field))
    else {
        throw_java_error(
            env,
            JavaError::NoSuchFieldError(format!("{}.{}", entry.declaring_class.name(), entry.name)),
        );
        return;
    };
    // `set_static_value` validates JVM value type and narrows sub-int widths via
    // `Field::checked_value` while still permitting writes to `final` static fields per JNI.
    if let Err(error) = entry.declaring_class.set_static_value(slot, value) {
        set_field_error(env, error);
    }
}

pub(crate) unsafe extern "system" fn get_object_field(
    env: *mut JNIEnv,
    obj: jobject,
    field_id: jfieldID,
) -> jobject {
    ffi_guard(null_mut(), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return null_mut();
        };
        read_instance_field(env, obj, field_id).map_or(null_mut(), |v| env.new_local_ref(&v))
    })
}

pub(crate) unsafe extern "system" fn get_boolean_field(
    env: *mut JNIEnv,
    obj: jobject,
    field_id: jfieldID,
) -> jboolean {
    ffi_guard(0, || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return 0;
        };
        read_instance_field(env, obj, field_id)
            .and_then(|v| v.as_i32().ok())
            .map_or(0, |i| u8::from(i != 0))
    })
}

#[expect(clippy::cast_possible_truncation, reason = "JVM int narrows to jbyte")]
pub(crate) unsafe extern "system" fn get_byte_field(
    env: *mut JNIEnv,
    obj: jobject,
    field_id: jfieldID,
) -> jbyte {
    ffi_guard(0, || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return 0;
        };
        read_instance_field(env, obj, field_id)
            .and_then(|v| v.as_i32().ok())
            .map_or(0, |i| i as jbyte)
    })
}

#[expect(clippy::cast_possible_truncation, reason = "JVM int narrows to jchar")]
pub(crate) unsafe extern "system" fn get_char_field(
    env: *mut JNIEnv,
    obj: jobject,
    field_id: jfieldID,
) -> jchar {
    ffi_guard(0, || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return 0;
        };
        read_instance_field(env, obj, field_id)
            .and_then(|v| v.as_i32().ok())
            .map_or(0, |i| i.cast_unsigned() as jchar)
    })
}

#[expect(clippy::cast_possible_truncation, reason = "JVM int narrows to jshort")]
pub(crate) unsafe extern "system" fn get_short_field(
    env: *mut JNIEnv,
    obj: jobject,
    field_id: jfieldID,
) -> jshort {
    ffi_guard(0, || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return 0;
        };
        read_instance_field(env, obj, field_id)
            .and_then(|v| v.as_i32().ok())
            .map_or(0, |i| i as jshort)
    })
}

pub(crate) unsafe extern "system" fn get_int_field(
    env: *mut JNIEnv,
    obj: jobject,
    field_id: jfieldID,
) -> jint {
    ffi_guard(0, || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return 0;
        };
        read_instance_field(env, obj, field_id)
            .and_then(|v| v.as_i32().ok())
            .unwrap_or(0)
    })
}

pub(crate) unsafe extern "system" fn get_long_field(
    env: *mut JNIEnv,
    obj: jobject,
    field_id: jfieldID,
) -> jlong {
    ffi_guard(0, || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return 0;
        };
        read_instance_field(env, obj, field_id)
            .and_then(|v| v.as_i64().ok())
            .unwrap_or(0)
    })
}

pub(crate) unsafe extern "system" fn get_float_field(
    env: *mut JNIEnv,
    obj: jobject,
    field_id: jfieldID,
) -> jfloat {
    ffi_guard(0.0, || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return 0.0;
        };
        read_instance_field(env, obj, field_id)
            .and_then(|v| v.as_f32().ok())
            .unwrap_or(0.0)
    })
}

pub(crate) unsafe extern "system" fn get_double_field(
    env: *mut JNIEnv,
    obj: jobject,
    field_id: jfieldID,
) -> jdouble {
    ffi_guard(0.0, || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return 0.0;
        };
        read_instance_field(env, obj, field_id)
            .and_then(|v| v.as_f64().ok())
            .unwrap_or(0.0)
    })
}

pub(crate) unsafe extern "system" fn set_object_field(
    env: *mut JNIEnv,
    obj: jobject,
    field_id: jfieldID,
    val: jobject,
) {
    ffi_guard((), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return;
        };
        let value = env.resolve_value(val);
        write_instance_field(env, obj, field_id, value);
    });
}

pub(crate) unsafe extern "system" fn set_boolean_field(
    env: *mut JNIEnv,
    obj: jobject,
    field_id: jfieldID,
    val: jboolean,
) {
    ffi_guard((), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return;
        };
        write_instance_field(env, obj, field_id, Value::Int(i32::from(val != 0)));
    });
}

pub(crate) unsafe extern "system" fn set_byte_field(
    env: *mut JNIEnv,
    obj: jobject,
    field_id: jfieldID,
    val: jbyte,
) {
    ffi_guard((), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return;
        };
        write_instance_field(env, obj, field_id, Value::Int(i32::from(val)));
    });
}

pub(crate) unsafe extern "system" fn set_char_field(
    env: *mut JNIEnv,
    obj: jobject,
    field_id: jfieldID,
    val: jchar,
) {
    ffi_guard((), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return;
        };
        write_instance_field(env, obj, field_id, Value::Int(i32::from(val)));
    });
}

pub(crate) unsafe extern "system" fn set_short_field(
    env: *mut JNIEnv,
    obj: jobject,
    field_id: jfieldID,
    val: jshort,
) {
    ffi_guard((), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return;
        };
        write_instance_field(env, obj, field_id, Value::Int(i32::from(val)));
    });
}

pub(crate) unsafe extern "system" fn set_int_field(
    env: *mut JNIEnv,
    obj: jobject,
    field_id: jfieldID,
    val: jint,
) {
    ffi_guard((), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return;
        };
        write_instance_field(env, obj, field_id, Value::Int(val));
    });
}

pub(crate) unsafe extern "system" fn set_long_field(
    env: *mut JNIEnv,
    obj: jobject,
    field_id: jfieldID,
    val: jlong,
) {
    ffi_guard((), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return;
        };
        write_instance_field(env, obj, field_id, Value::Long(val));
    });
}

pub(crate) unsafe extern "system" fn set_float_field(
    env: *mut JNIEnv,
    obj: jobject,
    field_id: jfieldID,
    val: jfloat,
) {
    ffi_guard((), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return;
        };
        write_instance_field(env, obj, field_id, Value::Float(val));
    });
}

pub(crate) unsafe extern "system" fn set_double_field(
    env: *mut JNIEnv,
    obj: jobject,
    field_id: jfieldID,
    val: jdouble,
) {
    ffi_guard((), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return;
        };
        write_instance_field(env, obj, field_id, Value::Double(val));
    });
}

pub(crate) unsafe extern "system" fn get_static_object_field(
    env: *mut JNIEnv,
    _clazz: jclass,
    field_id: jfieldID,
) -> jobject {
    ffi_guard(null_mut(), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return null_mut();
        };
        read_static_field(env, field_id).map_or(null_mut(), |v| env.new_local_ref(&v))
    })
}

pub(crate) unsafe extern "system" fn get_static_boolean_field(
    env: *mut JNIEnv,
    _clazz: jclass,
    field_id: jfieldID,
) -> jboolean {
    ffi_guard(0, || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return 0;
        };
        read_static_field(env, field_id)
            .and_then(|v| v.as_i32().ok())
            .map_or(0, |i| u8::from(i != 0))
    })
}

#[expect(clippy::cast_possible_truncation, reason = "JVM int narrows to jbyte")]
pub(crate) unsafe extern "system" fn get_static_byte_field(
    env: *mut JNIEnv,
    _clazz: jclass,
    field_id: jfieldID,
) -> jbyte {
    ffi_guard(0, || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return 0;
        };
        read_static_field(env, field_id)
            .and_then(|v| v.as_i32().ok())
            .map_or(0, |i| i as jbyte)
    })
}

#[expect(clippy::cast_possible_truncation, reason = "JVM int narrows to jchar")]
pub(crate) unsafe extern "system" fn get_static_char_field(
    env: *mut JNIEnv,
    _clazz: jclass,
    field_id: jfieldID,
) -> jchar {
    ffi_guard(0, || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return 0;
        };
        read_static_field(env, field_id)
            .and_then(|v| v.as_i32().ok())
            .map_or(0, |i| i.cast_unsigned() as jchar)
    })
}

#[expect(clippy::cast_possible_truncation, reason = "JVM int narrows to jshort")]
pub(crate) unsafe extern "system" fn get_static_short_field(
    env: *mut JNIEnv,
    _clazz: jclass,
    field_id: jfieldID,
) -> jshort {
    ffi_guard(0, || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return 0;
        };
        read_static_field(env, field_id)
            .and_then(|v| v.as_i32().ok())
            .map_or(0, |i| i as jshort)
    })
}

pub(crate) unsafe extern "system" fn get_static_int_field(
    env: *mut JNIEnv,
    _clazz: jclass,
    field_id: jfieldID,
) -> jint {
    ffi_guard(0, || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return 0;
        };
        read_static_field(env, field_id)
            .and_then(|v| v.as_i32().ok())
            .unwrap_or(0)
    })
}

pub(crate) unsafe extern "system" fn get_static_long_field(
    env: *mut JNIEnv,
    _clazz: jclass,
    field_id: jfieldID,
) -> jlong {
    ffi_guard(0, || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return 0;
        };
        read_static_field(env, field_id)
            .and_then(|v| v.as_i64().ok())
            .unwrap_or(0)
    })
}

pub(crate) unsafe extern "system" fn get_static_float_field(
    env: *mut JNIEnv,
    _clazz: jclass,
    field_id: jfieldID,
) -> jfloat {
    ffi_guard(0.0, || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return 0.0;
        };
        read_static_field(env, field_id)
            .and_then(|v| v.as_f32().ok())
            .unwrap_or(0.0)
    })
}

pub(crate) unsafe extern "system" fn get_static_double_field(
    env: *mut JNIEnv,
    _clazz: jclass,
    field_id: jfieldID,
) -> jdouble {
    ffi_guard(0.0, || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return 0.0;
        };
        read_static_field(env, field_id)
            .and_then(|v| v.as_f64().ok())
            .unwrap_or(0.0)
    })
}

pub(crate) unsafe extern "system" fn set_static_object_field(
    env: *mut JNIEnv,
    _clazz: jclass,
    field_id: jfieldID,
    value: jobject,
) {
    ffi_guard((), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return;
        };
        let val = env.resolve_value(value);
        write_static_field(env, field_id, val);
    });
}

pub(crate) unsafe extern "system" fn set_static_boolean_field(
    env: *mut JNIEnv,
    _clazz: jclass,
    field_id: jfieldID,
    value: jboolean,
) {
    ffi_guard((), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return;
        };
        write_static_field(env, field_id, Value::Int(i32::from(value != 0)));
    });
}

pub(crate) unsafe extern "system" fn set_static_byte_field(
    env: *mut JNIEnv,
    _clazz: jclass,
    field_id: jfieldID,
    value: jbyte,
) {
    ffi_guard((), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return;
        };
        write_static_field(env, field_id, Value::Int(i32::from(value)));
    });
}

pub(crate) unsafe extern "system" fn set_static_char_field(
    env: *mut JNIEnv,
    _clazz: jclass,
    field_id: jfieldID,
    value: jchar,
) {
    ffi_guard((), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return;
        };
        write_static_field(env, field_id, Value::Int(i32::from(value)));
    });
}

pub(crate) unsafe extern "system" fn set_static_short_field(
    env: *mut JNIEnv,
    _clazz: jclass,
    field_id: jfieldID,
    value: jshort,
) {
    ffi_guard((), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return;
        };
        write_static_field(env, field_id, Value::Int(i32::from(value)));
    });
}

pub(crate) unsafe extern "system" fn set_static_int_field(
    env: *mut JNIEnv,
    _clazz: jclass,
    field_id: jfieldID,
    value: jint,
) {
    ffi_guard((), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return;
        };
        write_static_field(env, field_id, Value::Int(value));
    });
}

pub(crate) unsafe extern "system" fn set_static_long_field(
    env: *mut JNIEnv,
    _clazz: jclass,
    field_id: jfieldID,
    value: jlong,
) {
    ffi_guard((), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return;
        };
        write_static_field(env, field_id, Value::Long(value));
    });
}

pub(crate) unsafe extern "system" fn set_static_float_field(
    env: *mut JNIEnv,
    _clazz: jclass,
    field_id: jfieldID,
    value: jfloat,
) {
    ffi_guard((), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return;
        };
        write_static_field(env, field_id, Value::Float(value));
    });
}

pub(crate) unsafe extern "system" fn set_static_double_field(
    env: *mut JNIEnv,
    _clazz: jclass,
    field_id: jfieldID,
    value: jdouble,
) {
    ffi_guard((), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return;
        };
        write_static_field(env, field_id, Value::Double(value));
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ConfigurationBuilder, VM};
    use ristretto_types::JavaObject;

    #[test]
    fn field_accessors_handle_null_env_safely() {
        // SAFETY: Null `JNIEnv*` is safely rejected by `env_ref` before any dereference.
        unsafe {
            assert!(get_field_id(null_mut(), null_mut(), c"x".as_ptr(), c"I".as_ptr()).is_null());
            assert!(
                get_static_field_id(null_mut(), null_mut(), c"x".as_ptr(), c"I".as_ptr()).is_null()
            );
            assert!(get_object_field(null_mut(), null_mut(), null_mut()).is_null());
            assert_eq!(get_boolean_field(null_mut(), null_mut(), null_mut()), 0);
            assert_eq!(get_byte_field(null_mut(), null_mut(), null_mut()), 0);
            assert_eq!(get_char_field(null_mut(), null_mut(), null_mut()), 0);
            assert_eq!(get_short_field(null_mut(), null_mut(), null_mut()), 0);
            assert_eq!(get_int_field(null_mut(), null_mut(), null_mut()), 0);
            assert_eq!(get_long_field(null_mut(), null_mut(), null_mut()), 0);
            assert_eq!(
                get_float_field(null_mut(), null_mut(), null_mut()).to_bits(),
                0
            );
            assert_eq!(
                get_double_field(null_mut(), null_mut(), null_mut()).to_bits(),
                0
            );
            set_object_field(null_mut(), null_mut(), null_mut(), null_mut());
            set_boolean_field(null_mut(), null_mut(), null_mut(), 1);
            set_byte_field(null_mut(), null_mut(), null_mut(), 1);
            set_char_field(null_mut(), null_mut(), null_mut(), 1);
            set_short_field(null_mut(), null_mut(), null_mut(), 1);
            set_int_field(null_mut(), null_mut(), null_mut(), 1);
            set_long_field(null_mut(), null_mut(), null_mut(), 1);
            set_float_field(null_mut(), null_mut(), null_mut(), 1.0);
            set_double_field(null_mut(), null_mut(), null_mut(), 1.0);

            assert!(get_static_object_field(null_mut(), null_mut(), null_mut()).is_null());
            assert_eq!(
                get_static_boolean_field(null_mut(), null_mut(), null_mut()),
                0
            );
            assert_eq!(get_static_byte_field(null_mut(), null_mut(), null_mut()), 0);
            assert_eq!(get_static_char_field(null_mut(), null_mut(), null_mut()), 0);
            assert_eq!(
                get_static_short_field(null_mut(), null_mut(), null_mut()),
                0
            );
            assert_eq!(get_static_int_field(null_mut(), null_mut(), null_mut()), 0);
            assert_eq!(get_static_long_field(null_mut(), null_mut(), null_mut()), 0);
            assert_eq!(
                get_static_float_field(null_mut(), null_mut(), null_mut()).to_bits(),
                0
            );
            assert_eq!(
                get_static_double_field(null_mut(), null_mut(), null_mut()).to_bits(),
                0
            );
            set_static_object_field(null_mut(), null_mut(), null_mut(), null_mut());
            set_static_boolean_field(null_mut(), null_mut(), null_mut(), 1);
            set_static_byte_field(null_mut(), null_mut(), null_mut(), 1);
            set_static_char_field(null_mut(), null_mut(), null_mut(), 1);
            set_static_short_field(null_mut(), null_mut(), null_mut(), 1);
            set_static_int_field(null_mut(), null_mut(), null_mut(), 1);
            set_static_long_field(null_mut(), null_mut(), null_mut(), 1);
            set_static_float_field(null_mut(), null_mut(), null_mut(), 1.0);
            set_static_double_field(null_mut(), null_mut(), null_mut(), 1.0);
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "covers field mismatch errors and null-env guards across all 38 JNI field entry points"
    )]
    #[tokio::test]
    async fn field_error_and_mismatch_paths() -> crate::Result<()> {
        let vm = VM::new(ConfigurationBuilder::default().build()?).await?;
        let runtime = vm.jni_runtime().clone();
        let thread = vm.primordial_thread().await?;
        let integer_cls = thread.class("java/lang/Integer").await?;
        let string_cls = thread.class("java/lang/String").await?;
        let obj_val = thread
            .object("java/lang/Object", "", &[] as &[Value])
            .await?;
        let str_val = "hello".to_object(&*thread).await?;

        // Interface static field resolution via `java/io/ObjectInputStream` -> `ObjectStreamConstants`.
        let ois_cls = thread.class("java/io/ObjectInputStream").await?;
        let iface_field =
            resolve_field_matching_static(&ois_cls, "STREAM_MAGIC", &FieldType::parse("S")?, true);
        assert!(iface_field.is_some());

        let guard = runtime.enter_native_call(thread);
        let env_box = guard.env_box();
        let env = guard.env_ptr();

        // Direct `set_field_error` branches.
        set_field_error(
            env_box,
            ristretto_classloader::Error::FieldNotFound {
                class_name: "Foo".to_string(),
                field_name: "bar".to_string(),
            },
        );
        assert!(env_box.take_pending_exception().is_some());
        set_field_error(
            env_box,
            ristretto_classloader::Error::InvalidValueType("bad".to_string()),
        );
        assert!(env_box.take_pending_exception().is_some());

        let int_instance_field = integer_cls.declared_field("value")?;
        let int_static_field = integer_cls.declared_field("MAX_VALUE")?;
        let inst_fid = runtime
            .ids
            .intern_field(Arc::clone(&integer_cls), Arc::clone(&int_instance_field));
        let static_fid = runtime
            .ids
            .intern_field(Arc::clone(&integer_cls), Arc::clone(&int_static_field));
        // Forged static field id whose `Arc<Field>` does not belong to `string_cls.static_fields()`.
        let mismatched_static_fid = runtime
            .ids
            .intern_field(Arc::clone(&string_cls), Arc::clone(&int_static_field));

        let obj_ref = env_box.new_local_ref(&obj_val);
        let str_ref = env_box.new_local_ref(&str_val);

        // Read/write instance field on wrong class object -> IllegalArgumentException.
        assert!(read_instance_field(env_box, str_ref, inst_fid).is_none());
        assert!(env_box.take_pending_exception().is_some());
        write_instance_field(env_box, str_ref, inst_fid, Value::Int(5));
        assert!(env_box.take_pending_exception().is_some());

        // Write instance field with static jfieldID -> IncompatibleClassChangeError.
        write_instance_field(env_box, obj_ref, static_fid, Value::Int(5));
        assert!(env_box.take_pending_exception().is_some());

        // Write static field with instance jfieldID -> IncompatibleClassChangeError.
        // SAFETY: `env` and `inst_fid` are valid within this native call guard.
        unsafe {
            set_static_int_field(env, null_mut(), inst_fid, 7);
        }
        assert!(env_box.take_pending_exception().is_some());

        // Read/write static field when `Arc<Field>` isn't in `declaring_class.static_fields()`.
        assert!(read_static_field(env_box, mismatched_static_fid).is_none());
        assert!(env_box.take_pending_exception().is_some());
        write_static_field(env_box, mismatched_static_fid, Value::Int(1));
        assert!(env_box.take_pending_exception().is_some());

        // Null `JNIEnv*` early returns across all 38 JNI field lookup / get / set entry points.
        // SAFETY: Passing null `JNIEnv*` is guarded by `env_ref`.
        unsafe {
            assert!(
                get_field_id(null_mut(), null_mut(), std::ptr::null(), std::ptr::null()).is_null()
            );
            assert!(
                get_static_field_id(null_mut(), null_mut(), std::ptr::null(), std::ptr::null())
                    .is_null()
            );
            assert!(get_object_field(null_mut(), null_mut(), null_mut()).is_null());
            assert_eq!(get_boolean_field(null_mut(), null_mut(), null_mut()), 0);
            assert_eq!(get_byte_field(null_mut(), null_mut(), null_mut()), 0);
            assert_eq!(get_char_field(null_mut(), null_mut(), null_mut()), 0);
            assert_eq!(get_short_field(null_mut(), null_mut(), null_mut()), 0);
            assert_eq!(get_int_field(null_mut(), null_mut(), null_mut()), 0);
            assert_eq!(get_long_field(null_mut(), null_mut(), null_mut()), 0);
            assert_eq!(get_float_field(null_mut(), null_mut(), null_mut()), 0.0);
            assert_eq!(get_double_field(null_mut(), null_mut(), null_mut()), 0.0);
            set_object_field(null_mut(), null_mut(), null_mut(), null_mut());
            set_boolean_field(null_mut(), null_mut(), null_mut(), 0);
            set_byte_field(null_mut(), null_mut(), null_mut(), 0);
            set_char_field(null_mut(), null_mut(), null_mut(), 0);
            set_short_field(null_mut(), null_mut(), null_mut(), 0);
            set_int_field(null_mut(), null_mut(), null_mut(), 0);
            set_long_field(null_mut(), null_mut(), null_mut(), 0);
            set_float_field(null_mut(), null_mut(), null_mut(), 0.0);
            set_double_field(null_mut(), null_mut(), null_mut(), 0.0);
            assert!(get_static_object_field(null_mut(), null_mut(), null_mut()).is_null());
            assert_eq!(
                get_static_boolean_field(null_mut(), null_mut(), null_mut()),
                0
            );
            assert_eq!(get_static_byte_field(null_mut(), null_mut(), null_mut()), 0);
            assert_eq!(get_static_char_field(null_mut(), null_mut(), null_mut()), 0);
            assert_eq!(
                get_static_short_field(null_mut(), null_mut(), null_mut()),
                0
            );
            assert_eq!(get_static_int_field(null_mut(), null_mut(), null_mut()), 0);
            assert_eq!(get_static_long_field(null_mut(), null_mut(), null_mut()), 0);
            assert_eq!(
                get_static_float_field(null_mut(), null_mut(), null_mut()),
                0.0
            );
            assert_eq!(
                get_static_double_field(null_mut(), null_mut(), null_mut()),
                0.0
            );
            set_static_object_field(null_mut(), null_mut(), null_mut(), null_mut());
            set_static_boolean_field(null_mut(), null_mut(), null_mut(), 0);
            set_static_byte_field(null_mut(), null_mut(), null_mut(), 0);
            set_static_char_field(null_mut(), null_mut(), null_mut(), 0);
            set_static_short_field(null_mut(), null_mut(), null_mut(), 0);
            set_static_int_field(null_mut(), null_mut(), null_mut(), 0);
            set_static_long_field(null_mut(), null_mut(), null_mut(), 0);
            set_static_float_field(null_mut(), null_mut(), null_mut(), 0.0);
            set_static_double_field(null_mut(), null_mut(), null_mut(), 0.0);
        }

        drop(guard);
        Ok(())
    }
}
