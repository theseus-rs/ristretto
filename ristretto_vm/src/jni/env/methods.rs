//! JNI method lookup and invocation functions (`GetMethodID`, `GetStaticMethodID`, and all 90
//! `Call*Method{,V,A}`, `CallNonvirtual*Method{,V,A}`, and `CallStatic*Method{,V,A}` variants).

#![expect(
    unsafe_code,
    reason = "C-ABI JNI method call trampolines unpack C variadics, VaList, and jvalue arrays"
)]

use super::{
    cstr_to_string, env_ref, ffi_guard, resolve_jclass, run_async, set_error_as_exception,
    throw_java_error,
};
use crate::JavaError;
use crate::jni::state::JniEnvBox;
use crate::jni::types::{
    JNIEnv, JValue, JniCInt, jboolean, jbyte, jchar, jclass, jdouble, jfloat, jint, jlong,
    jmethodID, jobject, jshort,
};
use ristretto_classfile::{BaseType, CLASS_INITIALIZER_NAME, CONSTRUCTOR_NAME, FieldType};
use ristretto_classloader::{Class, Method, ResolvedMethod, Value};
use ristretto_types::{Thread as _, method_resolution};
use std::ffi::{VaList, c_char, c_double, c_longlong, c_void};
use std::ptr::null_mut;
use std::sync::Arc;

/// Unpacks JNI arguments from a C `va_list` according to `param_types`, respecting C default
/// argument promotions (`boolean`/`byte`/`char`/`short`/`int` -> `c_int`, `long` -> `c_longlong`,
/// `float`/`double` -> `c_double`, references -> `*mut c_void`).
///
/// # Safety
/// `va` must contain arguments matching `param_types` per the JNI C variadic convention.
#[expect(
    clippy::cast_possible_truncation,
    reason = "C default argument promotion narrows c_int/c_double back to JNI byte/char/short/float"
)]
pub(crate) unsafe fn unpack_va_args(
    env: &JniEnvBox,
    param_types: &[FieldType],
    va: &mut VaList<'_>,
) -> Vec<Value> {
    let mut values = Vec::with_capacity(param_types.len());
    for param_type in param_types {
        let value = match param_type {
            FieldType::Base(BaseType::Boolean) => {
                // SAFETY: Caller passes promoted `c_int` for `jboolean`.
                let v = unsafe { va.next_arg::<JniCInt>() };
                Value::Int(i32::from((v & 0xFF) != 0))
            }
            FieldType::Base(BaseType::Byte) => {
                // SAFETY: Caller passes promoted `c_int` for `jbyte`.
                let v = unsafe { va.next_arg::<JniCInt>() };
                Value::Int(i32::from(v as i8))
            }
            FieldType::Base(BaseType::Char) => {
                // SAFETY: Caller passes promoted `c_int` for `jchar`.
                let v = unsafe { va.next_arg::<JniCInt>() };
                Value::Int(i32::from(v.cast_unsigned() as u16))
            }
            FieldType::Base(BaseType::Short) => {
                // SAFETY: Caller passes promoted `c_int` for `jshort`.
                let v = unsafe { va.next_arg::<JniCInt>() };
                Value::Int(i32::from(v as i16))
            }
            FieldType::Base(BaseType::Int) => {
                // SAFETY: Caller passes `c_int` for `jint`.
                let v = unsafe { va.next_arg::<JniCInt>() };
                Value::Int(v)
            }
            FieldType::Base(BaseType::Long) => {
                // SAFETY: Caller passes 64-bit `c_longlong` for `jlong`.
                let v = unsafe { va.next_arg::<c_longlong>() };
                Value::Long(v)
            }
            FieldType::Base(BaseType::Float) => {
                // SAFETY: C default argument promotion promotes `float` to `double` in varargs.
                let v = unsafe { va.next_arg::<c_double>() };
                Value::Float(v as f32)
            }
            FieldType::Base(BaseType::Double) => {
                // SAFETY: Caller passes `c_double` for `jdouble`.
                let v = unsafe { va.next_arg::<c_double>() };
                Value::Double(v)
            }
            FieldType::Object(_) | FieldType::Array(_) => {
                // SAFETY: Caller passes `jobject` (`*mut c_void`).
                let handle = unsafe { va.next_arg::<*mut c_void>() };
                env.resolve_value(handle)
            }
        };
        values.push(value);
    }
    values
}

/// Unpacks JNI arguments from a `const jvalue *` array according to `param_types`.
///
/// Returns `None` (setting a pending `NullPointerException`) if `args` is `NULL` when
/// `param_types` is non-empty.
///
/// # Safety
/// If `param_types` is non-empty, `args` must point to at least `param_types.len()` readable
/// `JValue` elements.
pub(crate) unsafe fn unpack_jvalue_args(
    env: &JniEnvBox,
    param_types: &[FieldType],
    args: *const JValue,
) -> Option<Vec<Value>> {
    if param_types.is_empty() {
        return Some(Vec::new());
    }
    if args.is_null() {
        throw_java_error(
            env,
            JavaError::NullPointerException(Some(
                "Null jvalue* argument array for parameterized JNI call".to_string(),
            )),
        );
        return None;
    }
    // SAFETY: Caller guarantees `args` has at least `param_types.len()` initialized entries.
    let slice = unsafe { std::slice::from_raw_parts(args, param_types.len()) };
    let mut values = Vec::with_capacity(param_types.len());
    for (param_type, jval) in param_types.iter().zip(slice.iter()) {
        // SAFETY: Each `JValue` union field matches the corresponding Java parameter descriptor.
        let value = unsafe {
            match param_type {
                FieldType::Base(BaseType::Boolean) => Value::Int(i32::from(jval.z != 0)),
                FieldType::Base(BaseType::Byte) => Value::Int(i32::from(jval.b)),
                FieldType::Base(BaseType::Char) => Value::Int(i32::from(jval.c)),
                FieldType::Base(BaseType::Short) => Value::Int(i32::from(jval.s)),
                FieldType::Base(BaseType::Int) => Value::Int(jval.i),
                FieldType::Base(BaseType::Long) => Value::Long(jval.j),
                FieldType::Base(BaseType::Float) => Value::Float(jval.f),
                FieldType::Base(BaseType::Double) => Value::Double(jval.d),
                FieldType::Object(_) | FieldType::Array(_) => env.resolve_value(jval.l),
            }
        };
        values.push(value);
    }
    Some(values)
}

/// Resolves an instance or static method ID on `clazz`.
fn lookup_method_id(
    env: *mut JNIEnv,
    clazz: jclass,
    name: *const c_char,
    sig: *const c_char,
    want_static: bool,
) -> jmethodID {
    ffi_guard(null_mut(), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return null_mut();
        };
        let Some(class) = resolve_jclass(env, clazz, true) else {
            return null_mut();
        };
        // SAFETY: `name` and `sig` are NUL-terminated MUTF-8 C strings.
        let (Some(method_name), Some(method_sig)) = (unsafe { cstr_to_string(name) }, unsafe {
            cstr_to_string(sig)
        }) else {
            throw_java_error(env, JavaError::NoSuchMethodError("null".to_string()));
            return null_mut();
        };

        // `<clinit>` cannot be looked up via `GetMethodID` / `GetStaticMethodID`.
        if method_name == CLASS_INITIALIZER_NAME {
            throw_java_error(
                env,
                JavaError::NoSuchMethodError(format!("{}.{method_name}{method_sig}", class.name())),
            );
            return null_mut();
        }

        // Constructors are looked up only on `clazz` itself (never inherited).
        if method_name == CONSTRUCTOR_NAME {
            if want_static {
                throw_java_error(
                    env,
                    JavaError::NoSuchMethodError(format!(
                        "{}.{method_name}{method_sig}",
                        class.name()
                    )),
                );
                return null_mut();
            }
            if let Some(ctor) = class.object_initializer(&method_sig) {
                return env.runtime.ids.intern_method(class, ctor);
            }
            throw_java_error(
                env,
                JavaError::NoSuchMethodError(format!("{}.{method_name}{method_sig}", class.name())),
            );
            return null_mut();
        }

        let resolved = if class.is_interface() {
            class.resolve_interface_method(&method_name, &method_sig)
        } else {
            class.resolve_method(&method_name, &method_sig)
        };
        match resolved {
            Ok(resolved) if resolved.method.is_static() == want_static => env
                .runtime
                .ids
                .intern_method(resolved.declaring_class, resolved.method),
            _ => {
                throw_java_error(
                    env,
                    JavaError::NoSuchMethodError(format!(
                        "{}.{method_name}{method_sig}",
                        class.name()
                    )),
                );
                null_mut()
            }
        }
    })
}

/// `GetMethodID(JNIEnv *env, jclass clazz, const char *name, const char *sig)`.
pub(crate) unsafe extern "system" fn get_method_id(
    env: *mut JNIEnv,
    clazz: jclass,
    name: *const c_char,
    sig: *const c_char,
) -> jmethodID {
    lookup_method_id(env, clazz, name, sig, false)
}

/// `GetStaticMethodID(JNIEnv *env, jclass clazz, const char *name, const char *sig)`.
pub(crate) unsafe extern "system" fn get_static_method_id(
    env: *mut JNIEnv,
    clazz: jclass,
    name: *const c_char,
    sig: *const c_char,
) -> jmethodID {
    lookup_method_id(env, clazz, name, sig, true)
}

#[derive(Clone, Copy)]
enum CallMode {
    Virtual,
    Nonvirtual,
    Static,
}

#[expect(
    clippy::too_many_lines,
    reason = "handles Virtual, Nonvirtual, and Static dispatch with static/instance and <clinit> checks"
)]
fn invoke_method_core(
    env: &JniEnvBox,
    mode: CallMode,
    obj_or_cls: jobject,
    nonvirtual_cls: Option<jclass>,
    method_id: jmethodID,
    args: Vec<Value>,
) -> Option<Value> {
    // SAFETY: `method_id` was issued by this VM's `IdRegistry`.
    let Some(entry) = (unsafe { env.runtime.ids.resolve_method(method_id) }) else {
        throw_java_error(
            env,
            JavaError::NullPointerException(Some("jmethodID is null".to_string())),
        );
        return None;
    };
    let declaring_class = Arc::clone(&entry.declaring_class);
    let method = Arc::clone(&entry.method);

    let (target_class, target_method, params) = match mode {
        CallMode::Static => {
            if !entry.is_static {
                throw_java_error(
                    env,
                    JavaError::IncompatibleClassChangeError(format!(
                        "Expected static method: {}.{}{}",
                        declaring_class.name(),
                        method.name(),
                        method.descriptor()
                    )),
                );
                return None;
            }
            // Ensure declaring class is initialized (e.g. `jmethodID` from `FromReflectedMethod`).
            if !declaring_class.is_initialized().unwrap_or(false) {
                let thread = Arc::clone(&env.thread);
                let cls_clone = Arc::clone(&declaring_class);
                if let Err(error) =
                    run_async(
                        env,
                        async move { thread.resolve_class(&cls_clone, true).await },
                    )
                {
                    set_error_as_exception(env, error);
                    return None;
                }
            }
            (declaring_class, method, args)
        }
        CallMode::Nonvirtual => {
            if entry.is_static {
                throw_java_error(
                    env,
                    JavaError::IncompatibleClassChangeError(format!(
                        "Expected instance method: {}.{}{}",
                        declaring_class.name(),
                        method.name(),
                        method.descriptor()
                    )),
                );
                return None;
            }
            let receiver = env.resolve_value(obj_or_cls);
            if receiver.is_null() {
                throw_java_error(
                    env,
                    JavaError::NullPointerException(Some("null receiver".to_string())),
                );
                return None;
            }
            let dispatch_class = if let Some(cls) = nonvirtual_cls {
                resolve_jclass(env, cls, false)?
            } else {
                Arc::clone(&declaring_class)
            };
            // For non-virtual calls, select the method on `dispatch_class` (or declaring class).
            let (cls, meth): (Arc<Class>, Arc<Method>) =
                if method.name() == CONSTRUCTOR_NAME || method.is_private() {
                    (declaring_class, method)
                } else {
                    let resolved = ResolvedMethod {
                        declaring_class: Arc::clone(&declaring_class),
                        method: Arc::clone(&method),
                    };
                    match dispatch_class.select_concrete_method(&resolved) {
                        Ok(selected) => (selected.declaring_class, selected.method),
                        Err(error) => {
                            set_error_as_exception(env, error.into());
                            return None;
                        }
                    }
                };
            let mut full = Vec::with_capacity(1 + args.len());
            full.push(receiver);
            full.extend(args);
            (cls, meth, full)
        }
        CallMode::Virtual => {
            if entry.is_static {
                throw_java_error(
                    env,
                    JavaError::IncompatibleClassChangeError(format!(
                        "Expected instance method: {}.{}{}",
                        declaring_class.name(),
                        method.name(),
                        method.descriptor()
                    )),
                );
                return None;
            }
            let receiver = env.resolve_value(obj_or_cls);
            if receiver.is_null() {
                throw_java_error(
                    env,
                    JavaError::NullPointerException(Some("null receiver".to_string())),
                );
                return None;
            }
            let thread = Arc::clone(&env.thread);
            let recv_clone = receiver.clone();
            let resolved_pair = if method.name() == CONSTRUCTOR_NAME || method.is_private() {
                Ok((declaring_class, method))
            } else {
                let resolved = ResolvedMethod {
                    declaring_class: Arc::clone(&declaring_class),
                    method: Arc::clone(&method),
                };
                run_async(env, async move {
                    let recv_class =
                        method_resolution::receiver_class(&*thread, &recv_clone).await?;
                    let selected = recv_class.select_concrete_method(&resolved)?;
                    Ok::<(Arc<Class>, Arc<Method>), crate::Error>((
                        selected.declaring_class,
                        selected.method,
                    ))
                })
            };
            let (cls, meth) = match resolved_pair {
                Ok(pair) => pair,
                Err(error) => {
                    set_error_as_exception(env, error);
                    return None;
                }
            };
            let mut full = Vec::with_capacity(1 + args.len());
            full.push(receiver);
            full.extend(args);
            (cls, meth, full)
        }
    };

    let thread = Arc::clone(&env.thread);
    let result = run_async(env, async move {
        thread.execute(&target_class, &target_method, &params).await
    });
    match result {
        Ok(value) => value,
        Err(error) => {
            set_error_as_exception(env, error);
            None
        }
    }
}

#[inline]
fn extract_return_object(env: &JniEnvBox, val: Option<Value>) -> jobject {
    val.map_or(null_mut(), |v| env.new_local_ref(&v))
}
#[inline]
fn extract_return_boolean(_env: &JniEnvBox, val: Option<Value>) -> jboolean {
    val.and_then(|v| v.as_i32().ok())
        .map_or(0, |i| u8::from(i != 0))
}
#[inline]
#[expect(clippy::cast_possible_truncation, reason = "JVM int narrows to jbyte")]
fn extract_return_byte(_env: &JniEnvBox, val: Option<Value>) -> jbyte {
    val.and_then(|v| v.as_i32().ok()).map_or(0, |i| i as jbyte)
}
#[inline]
#[expect(clippy::cast_possible_truncation, reason = "JVM int narrows to jchar")]
fn extract_return_char(_env: &JniEnvBox, val: Option<Value>) -> jchar {
    val.and_then(|v| v.as_i32().ok())
        .map_or(0, |i| i.cast_unsigned() as jchar)
}
#[inline]
#[expect(clippy::cast_possible_truncation, reason = "JVM int narrows to jshort")]
fn extract_return_short(_env: &JniEnvBox, val: Option<Value>) -> jshort {
    val.and_then(|v| v.as_i32().ok()).map_or(0, |i| i as jshort)
}
#[inline]
fn extract_return_int(_env: &JniEnvBox, val: Option<Value>) -> jint {
    val.and_then(|v| v.as_i32().ok()).unwrap_or(0)
}
#[inline]
fn extract_return_long(_env: &JniEnvBox, val: Option<Value>) -> jlong {
    val.and_then(|v| v.as_i64().ok()).unwrap_or(0)
}
#[inline]
fn extract_return_float(_env: &JniEnvBox, val: Option<Value>) -> jfloat {
    val.and_then(|v| v.as_f32().ok()).unwrap_or(0.0)
}
#[inline]
fn extract_return_double(_env: &JniEnvBox, val: Option<Value>) -> jdouble {
    val.and_then(|v| v.as_f64().ok()).unwrap_or(0.0)
}
#[inline]
fn extract_return_void(_env: &JniEnvBox, _val: Option<Value>) {}

macro_rules! define_virtual_call_family {
    ($name:ident, $name_v:ident, $name_a:ident, $ret:ty, $default:expr, $extract:ident) => {
        pub(crate) unsafe extern "C" fn $name(
            env: *mut JNIEnv,
            obj: jobject,
            method_id: jmethodID,
            args: ...
        ) -> $ret {
            // SAFETY: Forward C variadic `VaList` directly to the `V` variant.
            unsafe { $name_v(env, obj, method_id, args) }
        }

        pub(crate) unsafe extern "system" fn $name_v(
            env: *mut JNIEnv,
            obj: jobject,
            method_id: jmethodID,
            mut args: VaList<'_>,
        ) -> $ret {
            ffi_guard($default, || {
                // SAFETY: `env` is a JNIEnv* passed by native code.
                let Some(env) = (unsafe { env_ref(env) }) else {
                    return $default;
                };
                // SAFETY: `method_id` was issued by this VM's `IdRegistry`.
                let Some(entry) = (unsafe { env.runtime.ids.resolve_method(method_id) }) else {
                    throw_java_error(
                        env,
                        JavaError::NullPointerException(Some("jmethodID is null".to_string())),
                    );
                    return $default;
                };
                // SAFETY: Variadic arguments match `entry.method.parameters()`.
                let unpacked = unsafe { unpack_va_args(env, entry.method.parameters(), &mut args) };
                let ret =
                    invoke_method_core(env, CallMode::Virtual, obj, None, method_id, unpacked);
                $extract(env, ret)
            })
        }

        pub(crate) unsafe extern "system" fn $name_a(
            env: *mut JNIEnv,
            obj: jobject,
            method_id: jmethodID,
            args: *const JValue,
        ) -> $ret {
            ffi_guard($default, || {
                // SAFETY: `env` is a JNIEnv* passed by native code.
                let Some(env) = (unsafe { env_ref(env) }) else {
                    return $default;
                };
                // SAFETY: `method_id` was issued by this VM's `IdRegistry`.
                let Some(entry) = (unsafe { env.runtime.ids.resolve_method(method_id) }) else {
                    throw_java_error(
                        env,
                        JavaError::NullPointerException(Some("jmethodID is null".to_string())),
                    );
                    return $default;
                };
                // SAFETY: `args` points to `jvalue` array matching `entry.method.parameters()`.
                let unpacked = unsafe { unpack_jvalue_args(env, entry.method.parameters(), args) };
                let Some(unpacked) = unpacked else {
                    return $default;
                };
                let ret =
                    invoke_method_core(env, CallMode::Virtual, obj, None, method_id, unpacked);
                $extract(env, ret)
            })
        }
    };
}

macro_rules! define_nonvirtual_call_family {
    ($name:ident, $name_v:ident, $name_a:ident, $ret:ty, $default:expr, $extract:ident) => {
        pub(crate) unsafe extern "C" fn $name(
            env: *mut JNIEnv,
            obj: jobject,
            clazz: jclass,
            method_id: jmethodID,
            args: ...
        ) -> $ret {
            // SAFETY: Forward C variadic `VaList` directly to the `V` variant.
            unsafe { $name_v(env, obj, clazz, method_id, args) }
        }

        pub(crate) unsafe extern "system" fn $name_v(
            env: *mut JNIEnv,
            obj: jobject,
            clazz: jclass,
            method_id: jmethodID,
            mut args: VaList<'_>,
        ) -> $ret {
            ffi_guard($default, || {
                // SAFETY: `env` is a JNIEnv* passed by native code.
                let Some(env) = (unsafe { env_ref(env) }) else {
                    return $default;
                };
                // SAFETY: `method_id` was issued by this VM's `IdRegistry`.
                let Some(entry) = (unsafe { env.runtime.ids.resolve_method(method_id) }) else {
                    throw_java_error(
                        env,
                        JavaError::NullPointerException(Some("jmethodID is null".to_string())),
                    );
                    return $default;
                };
                // SAFETY: Variadic arguments match `entry.method.parameters()`.
                let unpacked = unsafe { unpack_va_args(env, entry.method.parameters(), &mut args) };
                let ret = invoke_method_core(
                    env,
                    CallMode::Nonvirtual,
                    obj,
                    Some(clazz),
                    method_id,
                    unpacked,
                );
                $extract(env, ret)
            })
        }

        pub(crate) unsafe extern "system" fn $name_a(
            env: *mut JNIEnv,
            obj: jobject,
            clazz: jclass,
            method_id: jmethodID,
            args: *const JValue,
        ) -> $ret {
            ffi_guard($default, || {
                // SAFETY: `env` is a JNIEnv* passed by native code.
                let Some(env) = (unsafe { env_ref(env) }) else {
                    return $default;
                };
                // SAFETY: `method_id` was issued by this VM's `IdRegistry`.
                let Some(entry) = (unsafe { env.runtime.ids.resolve_method(method_id) }) else {
                    throw_java_error(
                        env,
                        JavaError::NullPointerException(Some("jmethodID is null".to_string())),
                    );
                    return $default;
                };
                // SAFETY: `args` points to `jvalue` array matching `entry.method.parameters()`.
                let unpacked = unsafe { unpack_jvalue_args(env, entry.method.parameters(), args) };
                let Some(unpacked) = unpacked else {
                    return $default;
                };
                let ret = invoke_method_core(
                    env,
                    CallMode::Nonvirtual,
                    obj,
                    Some(clazz),
                    method_id,
                    unpacked,
                );
                $extract(env, ret)
            })
        }
    };
}

macro_rules! define_static_call_family {
    ($name:ident, $name_v:ident, $name_a:ident, $ret:ty, $default:expr, $extract:ident) => {
        pub(crate) unsafe extern "C" fn $name(
            env: *mut JNIEnv,
            clazz: jclass,
            method_id: jmethodID,
            args: ...
        ) -> $ret {
            // SAFETY: Forward C variadic `VaList` directly to the `V` variant.
            unsafe { $name_v(env, clazz, method_id, args) }
        }

        pub(crate) unsafe extern "system" fn $name_v(
            env: *mut JNIEnv,
            clazz: jclass,
            method_id: jmethodID,
            mut args: VaList<'_>,
        ) -> $ret {
            ffi_guard($default, || {
                // SAFETY: `env` is a JNIEnv* passed by native code.
                let Some(env) = (unsafe { env_ref(env) }) else {
                    return $default;
                };
                // SAFETY: `method_id` was issued by this VM's `IdRegistry`.
                let Some(entry) = (unsafe { env.runtime.ids.resolve_method(method_id) }) else {
                    throw_java_error(
                        env,
                        JavaError::NullPointerException(Some("jmethodID is null".to_string())),
                    );
                    return $default;
                };
                // SAFETY: Variadic arguments match `entry.method.parameters()`.
                let unpacked = unsafe { unpack_va_args(env, entry.method.parameters(), &mut args) };
                let ret =
                    invoke_method_core(env, CallMode::Static, clazz, None, method_id, unpacked);
                $extract(env, ret)
            })
        }

        pub(crate) unsafe extern "system" fn $name_a(
            env: *mut JNIEnv,
            clazz: jclass,
            method_id: jmethodID,
            args: *const JValue,
        ) -> $ret {
            ffi_guard($default, || {
                // SAFETY: `env` is a JNIEnv* passed by native code.
                let Some(env) = (unsafe { env_ref(env) }) else {
                    return $default;
                };
                // SAFETY: `method_id` was issued by this VM's `IdRegistry`.
                let Some(entry) = (unsafe { env.runtime.ids.resolve_method(method_id) }) else {
                    throw_java_error(
                        env,
                        JavaError::NullPointerException(Some("jmethodID is null".to_string())),
                    );
                    return $default;
                };
                // SAFETY: `args` points to `jvalue` array matching `entry.method.parameters()`.
                let unpacked = unsafe { unpack_jvalue_args(env, entry.method.parameters(), args) };
                let Some(unpacked) = unpacked else {
                    return $default;
                };
                let ret =
                    invoke_method_core(env, CallMode::Static, clazz, None, method_id, unpacked);
                $extract(env, ret)
            })
        }
    };
}

define_virtual_call_family!(
    call_object_method,
    call_object_method_v,
    call_object_method_a,
    jobject,
    null_mut(),
    extract_return_object
);
define_virtual_call_family!(
    call_boolean_method,
    call_boolean_method_v,
    call_boolean_method_a,
    jboolean,
    0,
    extract_return_boolean
);
define_virtual_call_family!(
    call_byte_method,
    call_byte_method_v,
    call_byte_method_a,
    jbyte,
    0,
    extract_return_byte
);
define_virtual_call_family!(
    call_char_method,
    call_char_method_v,
    call_char_method_a,
    jchar,
    0,
    extract_return_char
);
define_virtual_call_family!(
    call_short_method,
    call_short_method_v,
    call_short_method_a,
    jshort,
    0,
    extract_return_short
);
define_virtual_call_family!(
    call_int_method,
    call_int_method_v,
    call_int_method_a,
    jint,
    0,
    extract_return_int
);
define_virtual_call_family!(
    call_long_method,
    call_long_method_v,
    call_long_method_a,
    jlong,
    0,
    extract_return_long
);
define_virtual_call_family!(
    call_float_method,
    call_float_method_v,
    call_float_method_a,
    jfloat,
    0.0,
    extract_return_float
);
define_virtual_call_family!(
    call_double_method,
    call_double_method_v,
    call_double_method_a,
    jdouble,
    0.0,
    extract_return_double
);
define_virtual_call_family!(
    call_void_method,
    call_void_method_v,
    call_void_method_a,
    (),
    Default::default(),
    extract_return_void
);

define_nonvirtual_call_family!(
    call_nonvirtual_object_method,
    call_nonvirtual_object_method_v,
    call_nonvirtual_object_method_a,
    jobject,
    null_mut(),
    extract_return_object
);
define_nonvirtual_call_family!(
    call_nonvirtual_boolean_method,
    call_nonvirtual_boolean_method_v,
    call_nonvirtual_boolean_method_a,
    jboolean,
    0,
    extract_return_boolean
);
define_nonvirtual_call_family!(
    call_nonvirtual_byte_method,
    call_nonvirtual_byte_method_v,
    call_nonvirtual_byte_method_a,
    jbyte,
    0,
    extract_return_byte
);
define_nonvirtual_call_family!(
    call_nonvirtual_char_method,
    call_nonvirtual_char_method_v,
    call_nonvirtual_char_method_a,
    jchar,
    0,
    extract_return_char
);
define_nonvirtual_call_family!(
    call_nonvirtual_short_method,
    call_nonvirtual_short_method_v,
    call_nonvirtual_short_method_a,
    jshort,
    0,
    extract_return_short
);
define_nonvirtual_call_family!(
    call_nonvirtual_int_method,
    call_nonvirtual_int_method_v,
    call_nonvirtual_int_method_a,
    jint,
    0,
    extract_return_int
);
define_nonvirtual_call_family!(
    call_nonvirtual_long_method,
    call_nonvirtual_long_method_v,
    call_nonvirtual_long_method_a,
    jlong,
    0,
    extract_return_long
);
define_nonvirtual_call_family!(
    call_nonvirtual_float_method,
    call_nonvirtual_float_method_v,
    call_nonvirtual_float_method_a,
    jfloat,
    0.0,
    extract_return_float
);
define_nonvirtual_call_family!(
    call_nonvirtual_double_method,
    call_nonvirtual_double_method_v,
    call_nonvirtual_double_method_a,
    jdouble,
    0.0,
    extract_return_double
);
define_nonvirtual_call_family!(
    call_nonvirtual_void_method,
    call_nonvirtual_void_method_v,
    call_nonvirtual_void_method_a,
    (),
    Default::default(),
    extract_return_void
);

define_static_call_family!(
    call_static_object_method,
    call_static_object_method_v,
    call_static_object_method_a,
    jobject,
    null_mut(),
    extract_return_object
);
define_static_call_family!(
    call_static_boolean_method,
    call_static_boolean_method_v,
    call_static_boolean_method_a,
    jboolean,
    0,
    extract_return_boolean
);
define_static_call_family!(
    call_static_byte_method,
    call_static_byte_method_v,
    call_static_byte_method_a,
    jbyte,
    0,
    extract_return_byte
);
define_static_call_family!(
    call_static_char_method,
    call_static_char_method_v,
    call_static_char_method_a,
    jchar,
    0,
    extract_return_char
);
define_static_call_family!(
    call_static_short_method,
    call_static_short_method_v,
    call_static_short_method_a,
    jshort,
    0,
    extract_return_short
);
define_static_call_family!(
    call_static_int_method,
    call_static_int_method_v,
    call_static_int_method_a,
    jint,
    0,
    extract_return_int
);
define_static_call_family!(
    call_static_long_method,
    call_static_long_method_v,
    call_static_long_method_a,
    jlong,
    0,
    extract_return_long
);
define_static_call_family!(
    call_static_float_method,
    call_static_float_method_v,
    call_static_float_method_a,
    jfloat,
    0.0,
    extract_return_float
);
define_static_call_family!(
    call_static_double_method,
    call_static_double_method_v,
    call_static_double_method_a,
    jdouble,
    0.0,
    extract_return_double
);
define_static_call_family!(
    call_static_void_method,
    call_static_void_method_v,
    call_static_void_method_a,
    (),
    Default::default(),
    extract_return_void
);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ConfigurationBuilder, VM};
    use ristretto_types::JavaObject;
    use std::ptr::null;

    #[test]
    fn method_calls_handle_null_env_safely() {
        // SAFETY: Null `JNIEnv*` is rejected by `env_ref` before any dereference.
        unsafe {
            call_void_method(null_mut(), null_mut(), null_mut());
            call_void_method_a(null_mut(), null_mut(), null_mut(), null());
            call_nonvirtual_void_method(null_mut(), null_mut(), null_mut(), null_mut());
            call_nonvirtual_void_method_a(null_mut(), null_mut(), null_mut(), null_mut(), null());
            call_static_void_method(null_mut(), null_mut(), null_mut());
            call_static_void_method_a(null_mut(), null_mut(), null_mut(), null());
            assert!(call_object_method(null_mut(), null_mut(), null_mut()).is_null());
            assert_eq!(
                call_int_method_a(null_mut(), null_mut(), null_mut(), null()),
                0
            );
            assert!(
                call_nonvirtual_object_method(null_mut(), null_mut(), null_mut(), null_mut())
                    .is_null()
            );
            assert_eq!(
                call_static_int_method(null_mut(), null_mut(), null_mut()),
                0
            );
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "covers method call mismatch, null ID, null receiver, and lazy class initialization paths"
    )]
    #[tokio::test]
    async fn method_call_mismatch_null_id_and_null_args_paths() -> crate::Result<()> {
        let vm = VM::new(ConfigurationBuilder::default().build()?).await?;
        let runtime = vm.jni_runtime().clone();
        let thread = vm.primordial_thread().await?;
        let str_cls = thread.class("java/lang/String").await?;
        let str_cls_obj = str_cls.to_object(&*thread).await?;
        let str_val = "hello".to_object(&*thread).await?;

        let inst_method = str_cls
            .method("length", "()I")
            .ok_or_else(|| crate::Error::InternalError("missing String.length()I".to_string()))?;
        let inst_param_method = str_cls
            .method("charAt", "(I)C")
            .ok_or_else(|| crate::Error::InternalError("missing String.charAt(I)C".to_string()))?;
        let static_method = str_cls
            .method("valueOf", "(I)Ljava/lang/String;")
            .ok_or_else(|| crate::Error::InternalError("missing String.valueOf".to_string()))?;

        let inst_mid = runtime.ids.intern_method(Arc::clone(&str_cls), inst_method);
        let inst_param_mid = runtime
            .ids
            .intern_method(Arc::clone(&str_cls), inst_param_method);
        let static_mid = runtime
            .ids
            .intern_method(Arc::clone(&str_cls), static_method);

        let guard = runtime.enter_native_call(thread);
        let env_box = guard.env_box();
        let env = guard.env_ptr();
        let str_cls_ref = env_box.new_local_ref(&str_cls_obj);
        let str_ref = env_box.new_local_ref(&str_val);

        // Null `jmethodID` on nonvirtual/static variadic calls throws NPE.
        // SAFETY: `env`, `str_ref`, `str_cls_ref` are valid within this native call guard.
        unsafe {
            call_nonvirtual_void_method(env, str_ref, str_cls_ref, null_mut());
        }
        assert!(env_box.take_pending_exception().is_some());
        // SAFETY: `env` and `str_cls_ref` are valid within this native call guard.
        unsafe {
            call_static_void_method(env, str_cls_ref, null_mut());
        }
        assert!(env_box.take_pending_exception().is_some());

        // Null `JValue*` args for parameterized methods returns default + throws NPE.
        // SAFETY: `env`, `str_ref`, `str_cls_ref`, `inst_param_mid` are valid.
        let ch = unsafe {
            call_nonvirtual_char_method_a(env, str_ref, str_cls_ref, inst_param_mid, null())
        };
        assert_eq!(ch, 0);
        assert!(env_box.take_pending_exception().is_some());
        // SAFETY: `env`, `str_cls_ref`, `static_mid` are valid.
        let res = unsafe { call_static_object_method_a(env, str_cls_ref, static_mid, null()) };
        assert!(res.is_null());
        assert!(env_box.take_pending_exception().is_some());

        // Static call with instance method -> IncompatibleClassChangeError.
        assert!(
            invoke_method_core(
                env_box,
                CallMode::Static,
                str_cls_ref,
                None,
                inst_mid,
                vec![]
            )
            .is_none()
        );
        assert!(env_box.take_pending_exception().is_some());

        // Nonvirtual call with static method -> IncompatibleClassChangeError.
        assert!(
            invoke_method_core(
                env_box,
                CallMode::Nonvirtual,
                str_ref,
                Some(str_cls_ref),
                static_mid,
                vec![]
            )
            .is_none()
        );
        assert!(env_box.take_pending_exception().is_some());

        // Virtual call with static method -> IncompatibleClassChangeError.
        assert!(
            invoke_method_core(
                env_box,
                CallMode::Virtual,
                str_ref,
                None,
                static_mid,
                vec![]
            )
            .is_none()
        );
        assert!(env_box.take_pending_exception().is_some());

        // Nonvirtual call with `nonvirtual_cls = None` uses declaring class.
        let len_val = invoke_method_core(
            env_box,
            CallMode::Nonvirtual,
            str_ref,
            None,
            inst_mid,
            vec![],
        );
        assert_eq!(len_val, Some(Value::Int(5)));

        // Null `jmethodID` and null receiver in `invoke_method_core` throw NPE.
        assert!(
            invoke_method_core(
                env_box,
                CallMode::Virtual,
                str_ref,
                None,
                null_mut(),
                vec![]
            )
            .is_none()
        );
        assert!(env_box.take_pending_exception().is_some());
        assert!(
            invoke_method_core(
                env_box,
                CallMode::Virtual,
                null_mut(),
                None,
                inst_mid,
                vec![]
            )
            .is_none()
        );
        assert!(env_box.take_pending_exception().is_some());

        // Static call on an uninitialized synthetic class triggers `resolve_class(..., true)`.
        let mut cf = ristretto_classfile::ClassFile {
            version: ristretto_classfile::JAVA_21,
            access_flags: ristretto_classfile::ClassAccessFlags::PUBLIC
                | ristretto_classfile::ClassAccessFlags::SUPER,
            ..Default::default()
        };
        let this_idx = cf.constant_pool.add_class("JniMethodLazyInit")?;
        let super_idx = cf.constant_pool.add_class("java/lang/Object")?;
        let m_name = cf.constant_pool.add_utf8("ping")?;
        let m_desc = cf.constant_pool.add_utf8("()I")?;
        let code_idx = cf.constant_pool.add_utf8("Code")?;
        cf.this_class = this_idx;
        cf.super_class = super_idx;
        cf.methods.push(ristretto_classfile::Method {
            access_flags: ristretto_classfile::MethodAccessFlags::PUBLIC
                | ristretto_classfile::MethodAccessFlags::STATIC,
            name_index: m_name,
            descriptor_index: m_desc,
            attributes: vec![ristretto_classfile::attributes::Attribute::Code {
                name_index: code_idx,
                max_stack: 1,
                max_locals: 0,
                code: vec![
                    ristretto_classfile::attributes::Instruction::Bipush(9),
                    ristretto_classfile::attributes::Instruction::Ireturn,
                ],
                exception_table: Vec::new(),
                attributes: Vec::new(),
            }],
        });
        let lazy_cls = Class::from(None, cf)?;
        let obj_cls = env_box.thread.class("java/lang/Object").await?;
        lazy_cls.set_parent(Some(obj_cls))?;
        lazy_cls.finalize_field_layout()?;
        env_box.thread.register_class(Arc::clone(&lazy_cls)).await?;
        let ping_m = lazy_cls.try_get_method("ping", "()I")?;
        let ping_mid = runtime.ids.intern_method(Arc::clone(&lazy_cls), ping_m);
        let lazy_cls_obj = lazy_cls.to_object(&*env_box.thread).await?;
        let lazy_cls_ref = env_box.new_local_ref(&lazy_cls_obj);
        let ping_res = invoke_method_core(
            env_box,
            CallMode::Static,
            lazy_cls_ref,
            None,
            ping_mid,
            vec![],
        );
        assert_eq!(ping_res, Some(Value::Int(9)));

        drop(guard);
        Ok(())
    }
}
