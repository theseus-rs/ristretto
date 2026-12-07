//! JNI reflection conversion functions (`FromReflectedMethod`, `FromReflectedField`,
//! `ToReflectedMethod`, `ToReflectedField`).

#![expect(
    unsafe_code,
    reason = "C-ABI JNI reflection functions convert between jobject and jmethodID/jfieldID"
)]

use super::{env_ref, resolve_jclass, run_async, set_error_as_exception, throw_java_error};
use crate::JavaError;
use crate::jni::types::{JNIEnv, jboolean, jclass, jfieldID, jmethodID, jobject};
use ristretto_classfile::{CONSTRUCTOR_NAME, FieldAccessFlags, JAVA_11, JavaStr};
use ristretto_classloader::{Reference, Value};
use ristretto_intrinsics::java::lang::class::get_class_no_init;
use ristretto_types::{JavaObject, Thread as _};
use std::ptr::null_mut;
use std::sync::Arc;

/// `FromReflectedMethod(JNIEnv *env, jobject method)`.
pub(crate) unsafe extern "system" fn from_reflected_method(
    env: *mut JNIEnv,
    method: jobject,
) -> jmethodID {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return null_mut();
    };
    let Some(gc_obj) = env.resolve_object(method) else {
        return null_mut();
    };
    let (clazz_val, slot) = {
        let Ok(obj) = gc_obj.as_object_view() else {
            return null_mut();
        };
        let class_name = obj.class().name();
        if class_name != "java/lang/reflect/Method" && class_name != "java/lang/reflect/Constructor"
        {
            return null_mut();
        }
        let Ok(clazz_val) = obj.value("clazz") else {
            return null_mut();
        };
        let Ok(slot) = obj.value("slot").and_then(|v| v.as_i32()) else {
            return null_mut();
        };
        (clazz_val, slot)
    };
    let Ok(slot_idx) = usize::try_from(slot) else {
        return null_mut();
    };
    let thread = Arc::clone(&env.thread);
    let declaring_class =
        match run_async(
            env,
            async move { get_class_no_init(&*thread, &clazz_val).await },
        ) {
            Ok(class) => class,
            Err(error) => {
                set_error_as_exception(env, error);
                return null_mut();
            }
        };
    let Some(resolved_method) = declaring_class.methods().get(slot_idx).cloned() else {
        return null_mut();
    };
    env.runtime
        .ids
        .intern_method(declaring_class, resolved_method)
}

/// `FromReflectedField(JNIEnv *env, jobject field)`.
pub(crate) unsafe extern "system" fn from_reflected_field(
    env: *mut JNIEnv,
    field: jobject,
) -> jfieldID {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return null_mut();
    };
    let Some(gc_obj) = env.resolve_object(field) else {
        return null_mut();
    };
    let (clazz_val, field_name) = {
        let Ok(obj) = gc_obj.as_object_view() else {
            return null_mut();
        };
        if obj.class().name() != "java/lang/reflect/Field" {
            return null_mut();
        }
        let Ok(clazz_val) = obj.value("clazz") else {
            return null_mut();
        };
        let Ok(field_name) = obj.value("name").and_then(|v| v.as_string()) else {
            return null_mut();
        };
        (clazz_val, field_name)
    };
    let thread = Arc::clone(&env.thread);
    let declaring_class =
        match run_async(
            env,
            async move { get_class_no_init(&*thread, &clazz_val).await },
        ) {
            Ok(class) => class,
            Err(error) => {
                set_error_as_exception(env, error);
                return null_mut();
            }
        };
    let Ok(resolved_field) = declaring_class.declared_field(&field_name) else {
        return null_mut();
    };
    env.runtime
        .ids
        .intern_field(declaring_class, resolved_field)
}

/// Constructs a `java.lang.reflect.Constructor` or `java.lang.reflect.Method` object for `method`.
async fn build_reflected_executable(
    thread: &Arc<crate::Thread>,
    declaring_class: &Arc<ristretto_classloader::Class>,
    method: &Arc<ristretto_classloader::Method>,
    slot: usize,
) -> crate::Result<Value> {
    let vm = thread.vm()?;
    let collector = vm.garbage_collector();
    let class_object = declaring_class.to_object(&**thread).await?;
    let class_array = thread.class("[Ljava/lang/Class;").await?;

    let mut param_classes = Vec::with_capacity(method.parameters().len());
    for parameter in method.parameters() {
        let class_name = parameter.class_name();
        let param_class = thread
            .load_referenced_class(declaring_class, &JavaStr::cow_from_str(&class_name))
            .await?;
        param_classes.push(param_class.to_object(&**thread).await?);
    }
    let parameter_types = Value::try_new_object_async(
        collector,
        Reference::try_from((class_array.clone(), param_classes))?,
    )
    .await?;
    let checked_exceptions = Value::try_new_object_async(
        collector,
        Reference::try_from((class_array, Vec::<Value>::new()))?,
    )
    .await?;
    let modifiers = Value::Int(i32::from(method.access_flags().bits()));
    let slot_val = Value::Int(i32::try_from(slot).unwrap_or(0));

    if method.name() == CONSTRUCTOR_NAME {
        thread
            .object(
                "java/lang/reflect/Constructor",
                "Ljava/lang/Class;[Ljava/lang/Class;[Ljava/lang/Class;IILjava/lang/String;[B[B",
                &[
                    class_object,
                    parameter_types,
                    checked_exceptions,
                    modifiers,
                    slot_val,
                    Value::Object(None),
                    Value::Object(None),
                    Value::Object(None),
                ],
            )
            .await
    } else {
        let method_name = thread.intern_string(method.name()).await?;
        let return_type = if let Some(ret) = method.return_type() {
            let class_name = ret.class_name();
            let ret_class = thread
                .load_referenced_class(declaring_class, &JavaStr::cow_from_str(&class_name))
                .await?;
            ret_class.to_object(&**thread).await?
        } else {
            let void_class = thread.class("void").await?;
            void_class.to_object(&**thread).await?
        };
        thread
            .object(
                "java/lang/reflect/Method",
                "Ljava/lang/Class;Ljava/lang/String;[Ljava/lang/Class;Ljava/lang/Class;[Ljava/lang/Class;IILjava/lang/String;[B[B[B",
                &[
                    class_object,
                    method_name,
                    parameter_types,
                    return_type,
                    checked_exceptions,
                    modifiers,
                    slot_val,
                    Value::Object(None),
                    Value::Object(None),
                    Value::Object(None),
                    Value::Object(None),
                ],
            )
            .await
    }
}

/// `ToReflectedMethod(JNIEnv *env, jclass cls, jmethodID methodID, jboolean isStatic)`.
pub(crate) unsafe extern "system" fn to_reflected_method(
    env: *mut JNIEnv,
    cls: jclass,
    method_id: jmethodID,
    _is_static: jboolean,
) -> jobject {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return null_mut();
    };
    let _ = resolve_jclass(env, cls, false);
    // SAFETY: `method_id` was issued by this VM's `IdRegistry`.
    let Some(entry) = (unsafe { env.runtime.ids.resolve_method(method_id) }) else {
        throw_java_error(
            env,
            JavaError::NullPointerException(Some("jmethodID is null".to_string())),
        );
        return null_mut();
    };
    let declaring_class = Arc::clone(&entry.declaring_class);
    let method = Arc::clone(&entry.method);
    let slot = declaring_class
        .methods()
        .iter()
        .position(|m| Arc::ptr_eq(m, &method))
        .unwrap_or(0);
    let thread = Arc::clone(&env.thread);

    let result = run_async(env, async move {
        build_reflected_executable(&thread, &declaring_class, &method, slot).await
    });

    match result {
        Ok(obj) => env.new_local_ref(&obj),
        Err(error) => {
            set_error_as_exception(env, error);
            null_mut()
        }
    }
}

/// `ToReflectedField(JNIEnv *env, jclass cls, jfieldID fieldID, jboolean isStatic)`.
pub(crate) unsafe extern "system" fn to_reflected_field(
    env: *mut JNIEnv,
    cls: jclass,
    field_id: jfieldID,
    _is_static: jboolean,
) -> jobject {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return null_mut();
    };
    let _ = resolve_jclass(env, cls, false);
    // SAFETY: `field_id` was issued by this VM's `IdRegistry`.
    let Some(entry) = (unsafe { env.runtime.ids.resolve_field(field_id) }) else {
        throw_java_error(
            env,
            JavaError::NullPointerException(Some("jfieldID is null".to_string())),
        );
        return null_mut();
    };
    let declaring_class = Arc::clone(&entry.declaring_class);
    let field = Arc::clone(&entry.field);
    let slot = declaring_class
        .declared_fields()
        .iter()
        .position(|f| f.name() == field.name())
        .unwrap_or(0);
    let thread = Arc::clone(&env.thread);

    let result = run_async(env, async move {
        let vm = thread.vm()?;
        let class_object = declaring_class.to_object(&*thread).await?;
        let field_name = thread.intern_string(field.name()).await?;
        let field_type_class_name = field.field_type().class_name();
        let field_type = thread
            .load_referenced_class(
                &declaring_class,
                &JavaStr::cow_from_str(&field_type_class_name),
            )
            .await?
            .to_object(&*thread)
            .await?;
        let access_flags = field.access_flags();
        let modifiers = Value::Int(i32::from(access_flags.bits()));
        let slot_val = Value::Int(i32::try_from(slot).unwrap_or(0));

        if vm.java_major_version() <= JAVA_11.java() {
            thread
                .object(
                    "java/lang/reflect/Field",
                    "Ljava/lang/Class;Ljava/lang/String;Ljava/lang/Class;IILjava/lang/String;[B",
                    &[
                        class_object,
                        field_name,
                        field_type,
                        modifiers,
                        slot_val,
                        Value::Object(None),
                        Value::Object(None),
                    ],
                )
                .await
        } else {
            let trusted_final =
                access_flags.contains(FieldAccessFlags::FINAL | FieldAccessFlags::STATIC);
            thread
                .object(
                    "java/lang/reflect/Field",
                    "Ljava/lang/Class;Ljava/lang/String;Ljava/lang/Class;IZILjava/lang/String;[B",
                    &[
                        class_object,
                        field_name,
                        field_type,
                        modifiers,
                        Value::from(trusted_final),
                        slot_val,
                        Value::Object(None),
                        Value::Object(None),
                    ],
                )
                .await
        }
    });

    match result {
        Ok(obj) => env.new_local_ref(&obj),
        Err(error) => {
            set_error_as_exception(env, error);
            null_mut()
        }
    }
}
