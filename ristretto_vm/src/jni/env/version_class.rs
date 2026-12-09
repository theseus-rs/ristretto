//! JNI version, class loading/definition, hierarchy, module (JNI 9), and virtual thread (JNI 21)
//! functions.

#![expect(
    unsafe_code,
    reason = "C-ABI JNIEnv functions dereference JNIEnv* and C byte/string buffers"
)]

use super::{
    cstr_to_string, env_ref, resolve_jclass, run_async, set_error_as_exception, throw_java_error,
};
use crate::JavaError;
use crate::jni::types::{
    JNI_FALSE, JNI_TRUE, JNIEnv, jboolean, jbyte, jclass, jint, jobject, jsize,
};
use ristretto_classfile::{ClassFile, JavaStr};
use ristretto_classloader::{Class, Value};
use ristretto_intrinsics::native_library::JniVersion;
use ristretto_types::{Assignable, ClassRegistry, JavaObject, Thread as _};
use std::ffi::c_char;
use std::ptr::null_mut;
use std::sync::Arc;

/// `GetVersion(JNIEnv *env)`.
pub(crate) unsafe extern "system" fn get_version(env: *mut JNIEnv) -> jint {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return 0;
    };
    let Some(vm) = env.vm() else {
        return i32::from(JniVersion::V1_8);
    };
    i32::from(JniVersion::max_for_java(vm.java_major_version()))
}

/// `DefineClass(JNIEnv *env, const char *name, jobject loader, const jbyte *buf, jsize bufLen)`.
pub(crate) unsafe extern "system" fn define_class(
    env: *mut JNIEnv,
    name: *const c_char,
    loader: jobject,
    buf: *const jbyte,
    buf_len: jsize,
) -> jclass {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return null_mut();
    };
    if buf.is_null() || buf_len < 0 {
        throw_java_error(
            env,
            JavaError::ClassFormatError("Invalid class buffer".to_string()),
        );
        return null_mut();
    }
    let Ok(len) = usize::try_from(buf_len) else {
        throw_java_error(
            env,
            JavaError::ClassFormatError("Negative class buffer length".to_string()),
        );
        return null_mut();
    };
    // SAFETY: `buf` is non-null and valid for `len` bytes per caller contract.
    let bytes: Vec<u8> = unsafe { std::slice::from_raw_parts(buf.cast::<u8>(), len) }.to_vec();
    // SAFETY: `name` is either null or a valid NUL-terminated MUTF-8 C string.
    let expected_name = unsafe { cstr_to_string(name) };
    let loader_val = env.resolve_value(loader);
    let thread = Arc::clone(&env.thread);

    let result = run_async(env, async move {
        let class_file = ClassFile::from_bytes(&bytes)
            .map_err(|err| crate::Error::JavaError(JavaError::ClassFormatError(err.to_string())))?;
        let actual_name = class_file
            .class_name()
            .map_err(|err| crate::Error::JavaError(JavaError::ClassFormatError(err.to_string())))?;
        if let Some(expected) = expected_name {
            let normalized = expected.replace('.', "/");
            if normalized != actual_name.as_str().unwrap_or("") {
                return Err(JavaError::NoClassDefFoundError(format!(
                    "{normalized} (wrong name: {actual_name})"
                ))
                .into());
            }
        }
        let class_loader = ClassRegistry::loader(&*thread, &loader_val).await?;
        let class = Class::from(Some(Arc::downgrade(&class_loader)), class_file)?;
        // Resolve superclass & interfaces before registering.
        if class.class_file().super_class != 0 {
            let super_name = class
                .class_file()
                .constant_pool
                .try_get_class(class.class_file().super_class)?;
            let super_class = thread.load_and_link_class(super_name).await?;
            class.set_parent(Some(super_class))?;
        }
        let mut interfaces = Vec::new();
        for iface_idx in &class.class_file().interfaces {
            let iface_name = class.class_file().constant_pool.try_get_class(*iface_idx)?;
            let iface_class = thread.load_and_link_class(iface_name).await?;
            interfaces.push(iface_class);
        }
        if !interfaces.is_empty() {
            class.set_interfaces(interfaces)?;
        }
        let class_mirror = class.to_object(&*thread).await?;
        if !loader_val.is_null() {
            let mut mirror_obj = class_mirror.as_object_mut()?;
            let _ = mirror_obj.set_value("classLoader", loader_val.clone());
        }
        class_loader.register(class.clone()).await?;
        let vm = thread.vm()?;
        ClassRegistry::for_vm(&*vm)?.register_mirror(&class_mirror, class);
        Ok::<Value, crate::Error>(class_mirror)
    });

    match result {
        Ok(mirror) => env.new_local_ref(&mirror),
        Err(error) => {
            set_error_as_exception(env, error);
            null_mut()
        }
    }
}

/// `FindClass(JNIEnv *env, const char *name)`.
pub(crate) unsafe extern "system" fn find_class(env: *mut JNIEnv, name: *const c_char) -> jclass {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return null_mut();
    };
    // SAFETY: `name` is a NUL-terminated MUTF-8 class descriptor/name.
    let Some(raw_name) = (unsafe { cstr_to_string(name) }) else {
        throw_java_error(env, JavaError::NoClassDefFoundError("null".to_string()));
        return null_mut();
    };
    let thread = Arc::clone(&env.thread);
    let result = run_async(env, async move {
        // Per JNI spec, use the defining class loader of the current native method's class when
        // invoked from a Java frame, falling back to the system class loader otherwise.
        let caller_loader = thread
            .frames()
            .await
            .ok()
            .and_then(|frames| frames.last().cloned())
            .and_then(|frame| frame.class().class_loader().ok().flatten());
        let class_res = if let Some(loader) = caller_loader {
            let jstr = JavaStr::cow_from_str(&raw_name);
            match loader.load_with_status(&jstr).await {
                Ok((class, _)) => thread.resolve_class(&class, true).await,
                Err(_) => thread.class(&raw_name).await,
            }
        } else {
            thread.class(&raw_name).await
        };
        let class = match class_res {
            Ok(class) => class,
            Err(crate::Error::JavaError(JavaError::ClassNotFoundException(msg))) => {
                return Err(JavaError::NoClassDefFoundError(msg).into());
            }
            Err(crate::Error::ClassLoaderError(err)) => {
                return Err(JavaError::NoClassDefFoundError(err.to_string()).into());
            }
            Err(crate::Error::Throwable(throwable)) => {
                if throwable
                    .as_object_ref()
                    .is_ok_and(|obj| obj.class().name() == "java/lang/ClassNotFoundException")
                {
                    return Err(JavaError::NoClassDefFoundError(raw_name).into());
                }
                return Err(crate::Error::Throwable(throwable));
            }
            Err(other) => return Err(other),
        };
        class.to_object(&*thread).await
    });

    match result {
        Ok(mirror) => env.new_local_ref(&mirror),
        Err(error) => {
            set_error_as_exception(env, error);
            null_mut()
        }
    }
}

/// `GetSuperclass(JNIEnv *env, jclass sub)`.
pub(crate) unsafe extern "system" fn get_superclass(env: *mut JNIEnv, sub: jclass) -> jclass {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return null_mut();
    };
    let Some(class) = resolve_jclass(env, sub, false) else {
        return null_mut();
    };
    if class.is_interface() || class.is_primitive() {
        return null_mut();
    }
    let Ok(Some(parent)) = class.parent() else {
        return null_mut();
    };
    let thread = Arc::clone(&env.thread);
    match run_async(env, async move { parent.to_object(&*thread).await }) {
        Ok(mirror) => env.new_local_ref(&mirror),
        Err(error) => {
            set_error_as_exception(env, error);
            null_mut()
        }
    }
}

/// `IsAssignableFrom(JNIEnv *env, jclass sub, jclass sup)`.
pub(crate) unsafe extern "system" fn is_assignable_from(
    env: *mut JNIEnv,
    sub: jclass,
    sup: jclass,
) -> jboolean {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return JNI_FALSE;
    };
    let Some(derived_class) = resolve_jclass(env, sub, false) else {
        return JNI_FALSE;
    };
    let Some(base_class) = resolve_jclass(env, sup, false) else {
        return JNI_FALSE;
    };
    let thread = Arc::clone(&env.thread);
    match run_async(env, async move {
        base_class
            .is_assignable_from(&*thread, &derived_class)
            .await
    }) {
        Ok(true) => JNI_TRUE,
        Ok(false) => JNI_FALSE,
        Err(error) => {
            set_error_as_exception(env, error);
            JNI_FALSE
        }
    }
}

/// `GetModule(JNIEnv *env, jclass clazz)` (JNI 9+).
pub(crate) unsafe extern "system" fn get_module(env: *mut JNIEnv, clazz: jclass) -> jobject {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return null_mut();
    };
    let Some(vm) = env.vm() else {
        return null_mut();
    };
    if vm.java_major_version() < 9 {
        return null_mut();
    }
    let class_val = env.resolve_value(clazz);
    if class_val.is_null() {
        return null_mut();
    }
    // Try reading the `module` field directly from the `java.lang.Class` mirror first; if unset,
    // invoke `Class.getModule()`.
    if let Ok(obj) = class_val.as_object_ref()
        && let Ok(module) = obj.value("module")
        && !module.is_null()
    {
        return env.new_local_ref(&module);
    }
    let thread = Arc::clone(&env.thread);
    match run_async(env, async move {
        thread
            .invoke(
                "java/lang/Class",
                "getModule()Ljava/lang/Module;",
                &[class_val],
            )
            .await
    }) {
        Ok(Some(module)) => env.new_local_ref(&module),
        Ok(None) => null_mut(),
        Err(error) => {
            set_error_as_exception(env, error);
            null_mut()
        }
    }
}

/// `IsVirtualThread(JNIEnv *env, jobject obj)` (JNI 21+).
pub(crate) unsafe extern "system" fn is_virtual_thread(env: *mut JNIEnv, obj: jobject) -> jboolean {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return JNI_FALSE;
    };
    let Some(vm) = env.vm() else {
        return JNI_FALSE;
    };
    if vm.java_major_version() < 21 {
        return JNI_FALSE;
    }
    let Some(gc_obj) = env.resolve_object(obj) else {
        return JNI_FALSE;
    };
    let Ok(view) = gc_obj.as_object_view() else {
        return JNI_FALSE;
    };
    let class = view.class();
    let name = class.name();
    if name == "java/lang/VirtualThread" || name == "java/lang/BaseVirtualThread" {
        return JNI_TRUE;
    }
    // Check superclass chain in case of internal subclasses of BaseVirtualThread.
    let mut current = class.parent().ok().flatten();
    while let Some(super_cls) = current {
        let super_name = super_cls.name();
        if super_name == "java/lang/VirtualThread" || super_name == "java/lang/BaseVirtualThread" {
            return JNI_TRUE;
        }
        current = super_cls.parent().ok().flatten();
    }
    JNI_FALSE
}
