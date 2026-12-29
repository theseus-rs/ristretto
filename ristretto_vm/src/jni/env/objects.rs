//! JNI object allocation, construction, runtime class lookup, and `instanceof` functions.

#![expect(
    unsafe_code,
    reason = "C-ABI JNI object functions accept JNIEnv*, VaList, and jvalue pointers"
)]

use super::methods::{unpack_jvalue_args, unpack_va_args};
use super::{
    env_ref, ffi_guard, resolve_jclass, run_async, set_error_as_exception, throw_exception_by_name,
    throw_java_error,
};
use crate::JavaError;
use crate::jni::state::JniEnvBox;
use crate::jni::types::{
    JNI_FALSE, JNI_TRUE, JNIEnv, JValue, jboolean, jclass, jmethodID, jobject,
};
use ristretto_classfile::{CONSTRUCTOR_NAME, ClassAccessFlags};
use ristretto_classloader::{Object, Value};
use ristretto_types::{Assignable, JavaObject, Thread as _, method_resolution};
use std::ffi::VaList;
use std::ptr::null_mut;
use std::sync::Arc;

/// `AllocObject(JNIEnv *env, jclass clazz)`.
pub(crate) unsafe extern "system" fn alloc_object(env: *mut JNIEnv, clazz: jclass) -> jobject {
    ffi_guard(null_mut(), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return null_mut();
        };
        // Validate instantiability BEFORE initializing `<clinit>` per JVMS / JNI spec.
        let Some(class) = resolve_jclass(env, clazz, false) else {
            return null_mut();
        };
        if class.is_interface()
            || class.is_array()
            || class.is_primitive()
            || class
                .class_file()
                .access_flags
                .contains(ClassAccessFlags::ABSTRACT)
        {
            throw_exception_by_name(
                env,
                "java/lang/InstantiationException",
                class.name().to_string(),
            );
            return null_mut();
        }
        let Some(vm) = env.vm() else {
            return null_mut();
        };
        let gc = vm.garbage_collector().clone();
        let thread = Arc::clone(&env.thread);
        let result = run_async(env, async move {
            let class = thread.resolve_class(&class, true).await?;
            let obj = Object::new_in_async(&gc, class).await?;
            Ok::<Value, crate::Error>(Value::try_from_object_async(&gc, obj).await?)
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

fn new_object_with_args(
    env: &JniEnvBox,
    clazz: jclass,
    method_id: jmethodID,
    args: Vec<Value>,
) -> jobject {
    // Validate instantiability BEFORE initializing `<clinit>` per JVMS / JNI spec.
    let Some(class) = resolve_jclass(env, clazz, false) else {
        return null_mut();
    };
    if class.is_interface()
        || class.is_array()
        || class.is_primitive()
        || class
            .class_file()
            .access_flags
            .contains(ClassAccessFlags::ABSTRACT)
    {
        throw_exception_by_name(
            env,
            "java/lang/InstantiationException",
            class.name().to_string(),
        );
        return null_mut();
    }
    // SAFETY: `method_id` was issued by this VM's `IdRegistry`.
    let Some(entry) = (unsafe { env.runtime.ids.resolve_method(method_id) }) else {
        throw_java_error(
            env,
            JavaError::NullPointerException(Some("jmethodID is null".to_string())),
        );
        return null_mut();
    };
    if entry.method.name() != CONSTRUCTOR_NAME
        || entry.is_static
        || entry.method.return_type().is_some()
        || !Arc::ptr_eq(&entry.declaring_class, &class)
    {
        throw_java_error(
            env,
            JavaError::NoSuchMethodError(format!(
                "Method {}.{}{} is not a constructor of {}",
                entry.declaring_class.name(),
                entry.method.name(),
                entry.method.descriptor(),
                class.name()
            )),
        );
        return null_mut();
    }
    let Some(vm) = env.vm() else {
        return null_mut();
    };
    let gc = vm.garbage_collector().clone();
    let thread = Arc::clone(&env.thread);
    let ctor_class = Arc::clone(&entry.declaring_class);
    let ctor_method = Arc::clone(&entry.method);

    let result = run_async(env, async move {
        let class = thread.resolve_class(&class, true).await?;
        let obj = Object::new_in_async(&gc, class).await?;
        let instance = Value::try_from_object_async(&gc, obj).await?;
        let mut params = Vec::with_capacity(1 + args.len());
        params.push(instance.clone());
        params.extend(args);
        let _ = thread.execute(&ctor_class, &ctor_method, &params).await?;
        Ok::<Value, crate::Error>(instance)
    });

    match result {
        Ok(instance) => env.new_local_ref(&instance),
        Err(error) => {
            set_error_as_exception(env, error);
            null_mut()
        }
    }
}

/// `NewObject(JNIEnv *env, jclass clazz, jmethodID methodID, ...)`.
pub(crate) unsafe extern "C" fn new_object(
    env: *mut JNIEnv,
    clazz: jclass,
    method_id: jmethodID,
    args: ...
) -> jobject {
    // SAFETY: Forward C variadic `VaList` directly to `new_object_v`.
    unsafe { new_object_v(env, clazz, method_id, args) }
}

/// `NewObjectV(JNIEnv *env, jclass clazz, jmethodID methodID, va_list args)`.
pub(crate) unsafe extern "system" fn new_object_v(
    env: *mut JNIEnv,
    clazz: jclass,
    method_id: jmethodID,
    mut args: VaList<'_>,
) -> jobject {
    ffi_guard(null_mut(), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return null_mut();
        };
        // SAFETY: `method_id` was issued by this VM's `IdRegistry`.
        let Some(entry) = (unsafe { env.runtime.ids.resolve_method(method_id) }) else {
            throw_java_error(
                env,
                JavaError::NullPointerException(Some("jmethodID is null".to_string())),
            );
            return null_mut();
        };
        // SAFETY: Caller supplies variadic arguments matching `entry.method.parameters()`.
        let unpacked = unsafe { unpack_va_args(env, entry.method.parameters(), &mut args) };
        new_object_with_args(env, clazz, method_id, unpacked)
    })
}

/// `NewObjectA(JNIEnv *env, jclass clazz, jmethodID methodID, const jvalue *args)`.
pub(crate) unsafe extern "system" fn new_object_a(
    env: *mut JNIEnv,
    clazz: jclass,
    method_id: jmethodID,
    args: *const JValue,
) -> jobject {
    ffi_guard(null_mut(), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return null_mut();
        };
        // SAFETY: `method_id` was issued by this VM's `IdRegistry`.
        let Some(entry) = (unsafe { env.runtime.ids.resolve_method(method_id) }) else {
            throw_java_error(
                env,
                JavaError::NullPointerException(Some("jmethodID is null".to_string())),
            );
            return null_mut();
        };
        // SAFETY: Caller supplies `jvalue` array matching `entry.method.parameters()`.
        let Some(unpacked) = (unsafe { unpack_jvalue_args(env, entry.method.parameters(), args) })
        else {
            return null_mut();
        };
        new_object_with_args(env, clazz, method_id, unpacked)
    })
}

/// `GetObjectClass(JNIEnv *env, jobject obj)`.
pub(crate) unsafe extern "system" fn get_object_class(env: *mut JNIEnv, obj: jobject) -> jclass {
    ffi_guard(null_mut(), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return null_mut();
        };
        let val = env.resolve_value(obj);
        if val.is_null() {
            return null_mut();
        }
        let thread = Arc::clone(&env.thread);
        let result = run_async(env, async move {
            let class = method_resolution::receiver_class(&*thread, &val).await?;
            class.to_object(&*thread).await
        });
        match result {
            Ok(mirror) => env.new_local_ref(&mirror),
            Err(error) => {
                set_error_as_exception(env, error);
                null_mut()
            }
        }
    })
}

/// `IsInstanceOf(JNIEnv *env, jobject obj, jclass clazz)`.
///
/// Per JNI spec, `NULL` is an instance of any class (returns `JNI_TRUE`).
pub(crate) unsafe extern "system" fn is_instance_of(
    env: *mut JNIEnv,
    obj: jobject,
    clazz: jclass,
) -> jboolean {
    ffi_guard(JNI_FALSE, || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return JNI_FALSE;
        };
        let Some(target_class) = resolve_jclass(env, clazz, false) else {
            return JNI_FALSE;
        };
        let val = env.resolve_value(obj);
        if val.is_null() {
            return JNI_TRUE;
        }
        let thread = Arc::clone(&env.thread);
        let result = run_async(env, async move {
            let obj_class = method_resolution::receiver_class(&*thread, &val).await?;
            target_class.is_assignable_from(&*thread, &obj_class).await
        });
        match result {
            Ok(true) => JNI_TRUE,
            Ok(false) => JNI_FALSE,
            Err(error) => {
                set_error_as_exception(env, error);
                JNI_FALSE
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ConfigurationBuilder, VM};
    use std::ptr::null;

    #[tokio::test]
    async fn objects_null_env_and_error_branches() -> crate::Result<()> {
        // SAFETY: Null `JNIEnv*` is safely rejected by `env_ref`.
        unsafe {
            assert!(alloc_object(null_mut(), null_mut()).is_null());
            assert!(new_object(null_mut(), null_mut(), null_mut()).is_null());
            assert!(new_object_a(null_mut(), null_mut(), null_mut(), null()).is_null());
            assert!(get_object_class(null_mut(), null_mut()).is_null());
            assert_eq!(
                is_instance_of(null_mut(), null_mut(), null_mut()),
                JNI_FALSE
            );
        }

        let vm = VM::new(ConfigurationBuilder::default().interpreted(true).build()?).await?;
        let runtime = vm.jni_runtime().clone();
        let thread = vm.primordial_thread().await?;

        let iface_cls = thread.class("java/lang/Runnable").await?;
        let abs_cls = thread.class("java/lang/Number").await?;
        let str_cls = thread.class("java/lang/String").await?;
        let iface_obj = iface_cls.to_object(&*thread).await?;
        let abs_obj = abs_cls.to_object(&*thread).await?;
        let str_cls_obj = str_cls.to_object(&*thread).await?;
        let len_method = str_cls
            .method("length", "()I")
            .ok_or_else(|| crate::Error::InternalError("missing String.length".to_string()))?;
        let len_mid = runtime.ids.intern_method(Arc::clone(&str_cls), len_method);
        let ctor_method = str_cls
            .method(CONSTRUCTOR_NAME, "(Ljava/lang/String;)V")
            .ok_or_else(|| crate::Error::InternalError("missing String.<init>".to_string()))?;
        let ctor_mid = runtime.ids.intern_method(Arc::clone(&str_cls), ctor_method);

        let guard = runtime.enter_native_call(thread);
        let env_box = guard.env_box();
        let env = guard.env_ptr();
        let iface_ref = env_box.new_local_ref(&iface_obj);
        let abs_ref = env_box.new_local_ref(&abs_obj);
        let str_cls_ref = env_box.new_local_ref(&str_cls_obj);

        // SAFETY: `env` and local refs are valid within this guard.
        unsafe {
            // AllocObject / NewObjectA on interface and abstract classes throw InstantiationException.
            assert!(alloc_object(env, iface_ref).is_null());
            assert!(env_box.take_pending_exception().is_some());
            assert!(alloc_object(env, abs_ref).is_null());
            assert!(env_box.take_pending_exception().is_some());
            assert!(new_object_a(env, iface_ref, ctor_mid, null()).is_null());
            assert!(env_box.take_pending_exception().is_some());
            assert!(new_object_a(env, str_cls_ref, null_mut(), null()).is_null());
            assert!(env_box.take_pending_exception().is_some());
            // Non-constructor jmethodID throws NoSuchMethodError.
            assert!(new_object_a(env, str_cls_ref, len_mid, null()).is_null());
            assert!(env_box.take_pending_exception().is_some());
            // Null JValue* for 1-arg constructor throws NPE.
            assert!(new_object_a(env, str_cls_ref, ctor_mid, null()).is_null());
            assert!(env_box.take_pending_exception().is_some());
            // Null jobject for GetObjectClass returns null; IsInstanceOf(null, cls) == JNI_TRUE.
            assert!(get_object_class(env, null_mut()).is_null());
            assert_eq!(is_instance_of(env, null_mut(), str_cls_ref), JNI_TRUE);
            assert_eq!(is_instance_of(env, str_cls_ref, null_mut()), JNI_FALSE);
            assert!(env_box.take_pending_exception().is_some());
        }

        drop(guard);
        Ok(())
    }
}
