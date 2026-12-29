//! JNI version, class loading/definition, hierarchy, module (JNI 9), and virtual thread (JNI 21)
//! functions.

#![expect(
    unsafe_code,
    reason = "C-ABI JNIEnv functions dereference JNIEnv* and C byte/string buffers"
)]

use super::{
    cstr_to_string, env_ref, ffi_guard, resolve_jclass, run_async, set_error_as_exception,
    throw_java_error,
};
use crate::JavaError;
use crate::frame::Frame;
use crate::jni::types::{
    JNI_FALSE, JNI_TRUE, JNIEnv, jboolean, jbyte, jclass, jint, jobject, jsize,
};
use ristretto_classfile::JavaStr;
use ristretto_classloader::Class;
use ristretto_intrinsics::java::lang::classloader::define_class_from_bytes;
use ristretto_intrinsics::native_library::JniVersion;
use ristretto_types::{Assignable, JavaObject, Thread as _};
use std::ffi::c_char;
use std::ptr::null_mut;
use std::sync::Arc;

/// Validates and normalizes a JNI `FindClass` name per JNI Specification §4 and `HotSpot` parity:
/// must be non-empty, use internal `/` separators (never `.`), reject bare primitive names, and
/// accept `HotSpot`'s `L<internal_name>;` field-descriptor form (stripping `L` and `;`) when the
/// enclosed internal name is non-empty.
fn is_primitive_class_name(name: &str) -> bool {
    matches!(
        name,
        "boolean" | "byte" | "char" | "short" | "int" | "long" | "float" | "double" | "void"
    )
}

fn normalize_jni_find_class_name(name: &str) -> Option<&str> {
    if name.is_empty() || name.contains('.') || is_primitive_class_name(name) {
        return None;
    }
    if !name.starts_with('[')
        && let Some(inner) = name.strip_prefix('L').and_then(|s| s.strip_suffix(';'))
    {
        if inner.is_empty()
            || inner.starts_with('[')
            || inner.contains(';')
            || is_primitive_class_name(inner)
        {
            return None;
        }
        return Some(inner);
    }
    Some(name)
}

/// Returns `true` if `name` is an internal JDK native-library loader frame active while running
/// `JNI_OnLoad` / `JNI_OnUnload`.
fn is_native_library_loader_frame(name: &str) -> bool {
    matches!(
        name,
        "jdk/internal/loader/NativeLibraries"
            | "jdk/internal/loader/NativeLibraries$NativeLibraryImpl"
            | "java/lang/ClassLoader$NativeLibrary"
    )
}

/// Returns `true` if `name` is a JDK wrapper frame between the user class that invoked
/// `System.load`/`loadLibrary` and `JNI_OnLoad`/`JNI_OnUnload`.
fn is_library_load_wrapper_frame(name: &str) -> bool {
    is_native_library_loader_frame(name)
        || matches!(
            name,
            "java/lang/ClassLoader"
                | "java/lang/Runtime"
                | "java/lang/System"
                | "java/security/AccessController"
        )
        || name.starts_with("jdk/internal/loader/NativeLibraries$")
        || name.starts_with("java/lang/ClassLoader$")
}

/// Resolves the caller class whose defining class loader should be used by JNI `FindClass`.
///
/// For normal native methods this is the topmost Java frame's class. During `JNI_OnLoad` /
/// `JNI_OnUnload`, the topmost frame is an internal `java.base` library-loader helper, so we
/// unwind past the JDK library-loading wrappers to the class that initiated `System.load*`.
fn find_class_caller(frames: &[Arc<Frame>]) -> Option<Arc<Class>> {
    let top = frames.last()?.class();
    if is_native_library_loader_frame(top.name()) {
        for frame in frames.iter().rev() {
            if !is_library_load_wrapper_frame(frame.class().name()) {
                return Some(frame.class().clone());
            }
        }
        return None;
    }
    Some(top.clone())
}

/// `GetVersion(JNIEnv *env)`.
pub(crate) unsafe extern "system" fn get_version(env: *mut JNIEnv) -> jint {
    ffi_guard(0, || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return 0;
        };
        i32::from(JniVersion::max_for_java(env.runtime.java_major_version))
    })
}

/// `DefineClass(JNIEnv *env, const char *name, jobject loader, const jbyte *buf, jsize bufLen)`.
pub(crate) unsafe extern "system" fn define_class(
    env: *mut JNIEnv,
    name: *const c_char,
    loader: jobject,
    buf: *const jbyte,
    buf_len: jsize,
) -> jclass {
    ffi_guard(null_mut(), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return null_mut();
        };
        if buf.is_null() {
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
            define_class_from_bytes(&thread, expected_name, &loader_val, &bytes).await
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

/// `FindClass(JNIEnv *env, const char *name)`.
pub(crate) unsafe extern "system" fn find_class(env: *mut JNIEnv, name: *const c_char) -> jclass {
    ffi_guard(null_mut(), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return null_mut();
        };
        // SAFETY: `name` is a NUL-terminated MUTF-8 class descriptor/name.
        let Some(raw_name) = (unsafe { cstr_to_string(name) }) else {
            throw_java_error(env, JavaError::NoClassDefFoundError("null".to_string()));
            return null_mut();
        };
        let Some(normalized) = normalize_jni_find_class_name(&raw_name) else {
            throw_java_error(env, JavaError::NoClassDefFoundError(raw_name));
            return null_mut();
        };
        let lookup_name = normalized.to_string();
        let thread = Arc::clone(&env.thread);
        let active_native_class = env.active_native_class_arc();
        let result = run_async(env, async move {
            // Per JNI spec, resolve through the defining class loader of the current native
            // method's class when a Java frame is active (honoring custom `ClassLoader.loadClass`),
            // falling back to the system class loader only when no Java frame is present (e.g.
            // attached foreign thread or `JNI_CreateJavaVM`).
            let caller_class = if let Some(native_cls) = active_native_class {
                Some(native_cls)
            } else {
                thread
                    .frames()
                    .await
                    .ok()
                    .and_then(|frames| find_class_caller(&frames))
            };
            let class_res = if let Some(ref_class) = caller_class {
                let jstr = JavaStr::cow_from_str(&lookup_name);
                match thread.load_referenced_class(&ref_class, &jstr).await {
                    Ok(class) => thread.resolve_class(&class, true).await,
                    Err(err) => Err(err),
                }
            } else {
                thread.class(&lookup_name).await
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
    })
}

/// `GetSuperclass(JNIEnv *env, jclass sub)`.
pub(crate) unsafe extern "system" fn get_superclass(env: *mut JNIEnv, sub: jclass) -> jclass {
    ffi_guard(null_mut(), || {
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
    })
}

/// `IsAssignableFrom(JNIEnv *env, jclass sub, jclass sup)`.
pub(crate) unsafe extern "system" fn is_assignable_from(
    env: *mut JNIEnv,
    sub: jclass,
    sup: jclass,
) -> jboolean {
    ffi_guard(JNI_FALSE, || {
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
    })
}

/// `GetModule(JNIEnv *env, jclass clazz)` (JNI 9+).
pub(crate) unsafe extern "system" fn get_module(env: *mut JNIEnv, clazz: jclass) -> jobject {
    ffi_guard(null_mut(), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return null_mut();
        };
        if env.runtime.java_major_version < 9 {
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
    })
}

/// `IsVirtualThread(JNIEnv *env, jobject obj)` (JNI 21+).
pub(crate) unsafe extern "system" fn is_virtual_thread(env: *mut JNIEnv, obj: jobject) -> jboolean {
    ffi_guard(JNI_FALSE, || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return JNI_FALSE;
        };
        if env.runtime.java_major_version < 21 {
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
            if super_name == "java/lang/VirtualThread"
                || super_name == "java/lang/BaseVirtualThread"
            {
                return JNI_TRUE;
            }
            current = super_cls.parent().ok().flatten();
        }
        JNI_FALSE
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ConfigurationBuilder, VM};
    use ristretto_classloader::{Reference, Value};
    use std::ptr::null;

    #[test]
    fn version_class_functions_handle_null_env_safely() {
        // SAFETY: Null `JNIEnv*` is safely rejected by `env_ref`.
        unsafe {
            assert_eq!(get_version(null_mut()), 0);
            assert!(define_class(null_mut(), null(), null_mut(), null(), 0).is_null());
            assert!(find_class(null_mut(), null()).is_null());
            assert!(get_superclass(null_mut(), null_mut()).is_null());
            assert_eq!(
                is_assignable_from(null_mut(), null_mut(), null_mut()),
                JNI_FALSE
            );
            assert!(get_module(null_mut(), null_mut()).is_null());
            assert_eq!(is_virtual_thread(null_mut(), null_mut()), JNI_FALSE);
        }
    }

    #[tokio::test]
    async fn version_class_edge_cases() -> crate::Result<()> {
        let vm = VM::new(ConfigurationBuilder::default().build()?).await?;
        let runtime = vm.jni_runtime().clone();
        let thread = vm.primordial_thread().await?;

        let str_cls = thread.class("java/lang/String").await?;
        let obj_cls = thread.class("java/lang/Object").await?;
        let run_cls = thread.class("java/lang/Runnable").await?;
        let str_cls_obj = str_cls.to_object(&*thread).await?;
        let obj_cls_obj = obj_cls.to_object(&*thread).await?;
        let run_cls_obj = run_cls.to_object(&*thread).await?;
        let arr_val = Value::new_object(vm.garbage_collector(), Reference::from(vec![1i32]));

        let guard = runtime.enter_native_call(thread);
        let env_box = guard.env_box();
        let env = guard.env_ptr();
        let str_cls_ref = env_box.new_local_ref(&str_cls_obj);
        let obj_cls_ref = env_box.new_local_ref(&obj_cls_obj);
        let run_cls_ref = env_box.new_local_ref(&run_cls_obj);
        let arr_ref = env_box.new_local_ref(&arr_val);

        // SAFETY: `env` and local refs are valid within this guard.
        unsafe {
            assert!(get_version(env) > 0);
            assert!(define_class(env, null(), null_mut(), null(), 0).is_null());
            assert!(env_box.take_pending_exception().is_some());
            assert!(define_class(env, null(), null_mut(), c"x".as_ptr().cast(), -1).is_null());
            assert!(env_box.take_pending_exception().is_some());

            assert!(find_class(env, null()).is_null());
            assert!(env_box.take_pending_exception().is_some());
            assert!(find_class(env, c"non/existent/MissingClass".as_ptr()).is_null());
            assert!(env_box.take_pending_exception().is_some());

            assert!(get_superclass(env, obj_cls_ref).is_null());
            assert!(get_superclass(env, run_cls_ref).is_null());
            assert!(!get_superclass(env, str_cls_ref).is_null());

            assert_eq!(is_assignable_from(env, str_cls_ref, obj_cls_ref), JNI_TRUE);
            assert_eq!(is_assignable_from(env, obj_cls_ref, str_cls_ref), JNI_FALSE);

            // `GetModule` on valid `Class`, null, and a `Class` mirror with unset `module` field
            // (exercises the `Class.getModule()` fallback).
            assert!(get_module(env, null_mut()).is_null());
            let _ = get_module(env, str_cls_ref);
            let _ = env_box.take_pending_exception();
            let class_cls = env_box
                .thread
                .class("java/lang/Class")
                .await
                .expect("java/lang/Class");
            let blank_mirror = Value::from_object(
                vm.garbage_collector(),
                ristretto_classloader::Object::new_in(vm.garbage_collector(), class_cls)?,
            );
            let blank_mirror_ref = env_box.new_local_ref(&blank_mirror);
            let _ = get_module(env, blank_mirror_ref);
            let _ = env_box.take_pending_exception();

            // `IsVirtualThread` on null, primitive array, and non-virtual object.
            assert_eq!(is_virtual_thread(env, null_mut()), JNI_FALSE);
            assert_eq!(is_virtual_thread(env, arr_ref), JNI_FALSE);
            assert_eq!(is_virtual_thread(env, str_cls_ref), JNI_FALSE);

            // `normalize_jni_find_class_name` edge cases (`L...;`, primitive, dotted, empty, nested `L[I;`).
            assert_eq!(
                normalize_jni_find_class_name("Ljava/lang/String;"),
                Some("java/lang/String")
            );
            assert_eq!(normalize_jni_find_class_name(""), None);
            assert_eq!(normalize_jni_find_class_name("java.lang.String"), None);
            assert_eq!(normalize_jni_find_class_name("int"), None);
            assert_eq!(normalize_jni_find_class_name("L;"), None);
            assert_eq!(normalize_jni_find_class_name("L[I;"), None);
            assert_eq!(normalize_jni_find_class_name("Lint;"), None);
            assert_eq!(normalize_jni_find_class_name("[I"), Some("[I"));
            assert!(is_native_library_loader_frame(
                "jdk/internal/loader/NativeLibraries"
            ));
            assert!(is_library_load_wrapper_frame("java/lang/System"));
            assert!(!is_library_load_wrapper_frame("com/example/App"));
        }

        drop(guard);
        Ok(())
    }
}
