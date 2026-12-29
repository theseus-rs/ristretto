//! JNI exception handling functions (`Throw`, `ThrowNew`, `ExceptionOccurred`,
//! `ExceptionDescribe`, `ExceptionClear`, `FatalError`, `ExceptionCheck`).

#![expect(
    unsafe_code,
    reason = "C-ABI JNI exception functions dereference JNIEnv* and C message strings"
)]

use super::strings::decode_mutf8_to_utf16;
use super::{
    cstr_to_string, env_ref, ffi_guard, resolve_jclass, run_async, set_error_as_exception,
    throw_exception_by_name, throw_java_error,
};
use crate::JavaError;
use crate::jni::types::{
    JNI_ERR, JNI_FALSE, JNI_OK, JNI_TRUE, JNIEnv, jboolean, jclass, jint, jthrowable,
};
use ristretto_classfile::ClassAccessFlags;
use ristretto_classloader::{Class, Object, Value};
use ristretto_types::{Thread as _, VM as _};
use std::ffi::{CStr, c_char};
use std::io::Write;
use std::ptr::null_mut;
use std::sync::Arc;

/// Returns `true` if `class` is `java.lang.Throwable` or a subclass of it.
pub(crate) fn is_throwable_class(class: &Arc<Class>) -> bool {
    let mut cur = Some(Arc::clone(class));
    while let Some(cls) = cur {
        if cls.name() == "java/lang/Throwable" {
            return true;
        }
        cur = cls.parent().ok().flatten();
    }
    false
}

/// `Throw(JNIEnv *env, jthrowable obj)`.
pub(crate) unsafe extern "system" fn throw(env: *mut JNIEnv, obj: jthrowable) -> jint {
    ffi_guard(JNI_ERR, || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return JNI_ERR;
        };
        let Some(gc_obj) = env.resolve_object(obj) else {
            return JNI_ERR;
        };
        if !gc_obj
            .as_object_view()
            .is_ok_and(|view| is_throwable_class(view.class()))
        {
            throw_java_error(
                env,
                JavaError::IllegalArgumentException(
                    "Throw requires a java.lang.Throwable instance".to_string(),
                ),
            );
            return JNI_ERR;
        }
        env.set_pending_exception(Value::Object(Some(gc_obj)));
        JNI_OK
    })
}

/// `ThrowNew(JNIEnv *env, jclass clazz, const char *message)`.
pub(crate) unsafe extern "system" fn throw_new(
    env: *mut JNIEnv,
    clazz: jclass,
    message: *const c_char,
) -> jint {
    ffi_guard(JNI_ERR, || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return JNI_ERR;
        };
        // Resolve WITHOUT initializing first so non-instantiable / non-Throwable classes fail
        // before running `<clinit>`.
        let Some(class) = resolve_jclass(env, clazz, false) else {
            return JNI_ERR;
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
            return JNI_ERR;
        }
        if !is_throwable_class(&class) {
            throw_java_error(
                env,
                JavaError::IllegalArgumentException(format!(
                    "{} is not a subclass of java.lang.Throwable",
                    class.name()
                )),
            );
            return JNI_ERR;
        }
        let Some(vm) = env.vm() else {
            return JNI_ERR;
        };
        // Preserve MUTF-8 lone surrogates and embedded NULs by decoding directly to UTF-16.
        let msg_units = if message.is_null() {
            None
        } else {
            // SAFETY: `message` is a non-null NUL-terminated MUTF-8 C string.
            let raw = unsafe { CStr::from_ptr(message) }.to_bytes();
            Some(decode_mutf8_to_utf16(raw))
        };
        let thread = Arc::clone(&env.thread);
        let gc = vm.garbage_collector().clone();
        let factory = vm.string_factory().clone();

        let result = run_async(env, async move {
            let class = thread.resolve_class(&class, true).await?;
            // Instantiate directly on `class` so custom-ClassLoader and `DefineClass` exception
            // classes work without re-looking up by name on the system classloader.
            let (ctor, arg) = if let Some(units) = msg_units {
                let Some(ctor) = class.object_initializer("(Ljava/lang/String;)V") else {
                    return Err(JavaError::NoSuchMethodError(format!(
                        "{}.<init>(Ljava/lang/String;)V",
                        class.name()
                    ))
                    .into());
                };
                let string_class = thread.class("java/lang/String").await?;
                let msg_obj = factory.create_utf16_async(string_class, &gc, units).await?;
                (ctor, Some(msg_obj))
            } else if let Some(ctor) = class.object_initializer("()V") {
                (ctor, None)
            } else if let Some(ctor) = class.object_initializer("(Ljava/lang/String;)V") {
                (ctor, Some(Value::Object(None)))
            } else {
                return Err(
                    JavaError::NoSuchMethodError(format!("{}.<init>()V", class.name())).into(),
                );
            };
            let obj = Object::new_in_async(&gc, Arc::clone(&class)).await?;
            let instance = Value::try_from_object_async(&gc, obj).await?;
            let mut params = Vec::with_capacity(2);
            params.push(instance.clone());
            if let Some(arg) = arg {
                params.push(arg);
            }
            let _ = thread.execute(&class, &ctor, &params).await?;
            Ok::<Value, crate::Error>(instance)
        });

        match result {
            Ok(throwable) => {
                env.set_pending_exception(throwable);
                JNI_OK
            }
            Err(error) => {
                set_error_as_exception(env, error);
                JNI_ERR
            }
        }
    })
}

/// `ExceptionOccurred(JNIEnv *env)`.
pub(crate) unsafe extern "system" fn exception_occurred(env: *mut JNIEnv) -> jthrowable {
    ffi_guard(null_mut(), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return null_mut();
        };
        let Some(throwable) = env.peek_pending_exception() else {
            return null_mut();
        };
        env.new_local_ref(&throwable)
    })
}

/// `ExceptionDescribe(JNIEnv *env)`.
///
/// Per JNI spec, prints the pending exception and its stack trace to the system error stream and
/// clears the pending exception.
pub(crate) unsafe extern "system" fn exception_describe(env: *mut JNIEnv) {
    ffi_guard((), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return;
        };
        let Some(throwable) = env.take_pending_exception() else {
            return;
        };
        let thread = Arc::clone(&env.thread);
        run_async(env, async move {
            let _ = thread
                .invoke("java/lang/Throwable", "printStackTrace()V", &[throwable])
                .await;
        });
    });
}

/// `ExceptionClear(JNIEnv *env)`.
pub(crate) unsafe extern "system" fn exception_clear(env: *mut JNIEnv) {
    ffi_guard((), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return;
        };
        let _ = env.take_pending_exception();
    });
}

/// `FatalError(JNIEnv *env, const char *msg)`.
///
/// Prints a fatal diagnostic to the VM's error stream and terminates the process with exit code 1
/// (matching `HotSpot`'s `jni_FatalError`). Never returns.
#[expect(
    clippy::exit,
    reason = "JNI specification mandates FatalError terminates the VM process and does not return"
)]
pub(crate) unsafe extern "system" fn fatal_error(env: *mut JNIEnv, msg: *const c_char) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `msg` is null or a NUL-terminated C string.
        let text = unsafe { cstr_to_string(msg) }.unwrap_or_else(|| "unknown error".to_string());
        let line = format!("FATAL ERROR in native method: {text}\n");
        // SAFETY: `env` is a JNIEnv* passed by native code.
        if let Some(env_box) = unsafe { env_ref(env) }
            && let Some(vm) = env_box.vm()
        {
            let vm_clone = Arc::clone(&vm);
            run_async(env_box, async move {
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
        let _ = std::io::stdout().flush();
    }));
    std::process::exit(1);
}

/// `ExceptionCheck(JNIEnv *env)`.
pub(crate) unsafe extern "system" fn exception_check(env: *mut JNIEnv) -> jboolean {
    ffi_guard(JNI_FALSE, || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return JNI_FALSE;
        };
        if env.has_pending_exception() {
            JNI_TRUE
        } else {
            JNI_FALSE
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ConfigurationBuilder, VM};
    use ristretto_types::JavaObject;
    use std::ptr::null;

    #[tokio::test]
    async fn exception_jni_edge_cases() -> crate::Result<()> {
        let vm = VM::new(ConfigurationBuilder::default().build()?).await?;
        let runtime = vm.jni_runtime().clone();
        let thread = vm.primordial_thread().await?;
        let npe_cls = thread.class("java/lang/NullPointerException").await?;
        let str_cls = thread.class("java/lang/String").await?;
        let npe_cls_obj = npe_cls.to_object(&*thread).await?;
        let str_cls_obj = str_cls.to_object(&*thread).await?;

        // Null env paths.
        // SAFETY: Null `JNIEnv*` is safely rejected by `env_ref`.
        unsafe {
            assert_eq!(throw(null_mut(), null_mut()), JNI_ERR);
            assert_eq!(throw_new(null_mut(), null_mut(), null()), JNI_ERR);
            assert!(exception_occurred(null_mut()).is_null());
            exception_describe(null_mut());
            exception_clear(null_mut());
            assert_eq!(exception_check(null_mut()), JNI_FALSE);
        }

        let guard = runtime.enter_native_call(thread);
        let env_box = guard.env_box();
        let env = guard.env_ptr();
        let npe_cls_ref = env_box.new_local_ref(&npe_cls_obj);
        let str_cls_ref = env_box.new_local_ref(&str_cls_obj);

        // SAFETY: `env` and local refs are valid within this guard.
        unsafe {
            // Non-Throwable class passed to ThrowNew returns JNI_ERR and sets IAE.
            assert_eq!(throw_new(env, str_cls_ref, c"msg".as_ptr()), JNI_ERR);
            assert_eq!(exception_check(env), JNI_TRUE);
            exception_clear(env);
            assert_eq!(exception_check(env), JNI_FALSE);

            // ThrowNew with null message uses no-arg constructor.
            assert_eq!(throw_new(env, npe_cls_ref, null()), JNI_OK);
            assert_eq!(exception_check(env), JNI_TRUE);
            assert!(!exception_occurred(env).is_null());
            exception_clear(env);

            // ThrowNew with message uses String constructor.
            assert_eq!(throw_new(env, npe_cls_ref, c"boom".as_ptr()), JNI_OK);
            assert_eq!(exception_check(env), JNI_TRUE);
            exception_clear(env);

            // ThrowNew on interface / abstract class throws InstantiationException.
            let run_cls = env_box.thread.class("java/lang/Runnable").await?;
            let run_cls_obj = run_cls.to_object(&*env_box.thread).await?;
            let run_cls_ref = env_box.new_local_ref(&run_cls_obj);
            assert_eq!(throw_new(env, run_cls_ref, null()), JNI_ERR);
            assert_eq!(exception_check(env), JNI_TRUE);
            exception_clear(env);

            // Throw on non-Throwable object sets IAE.
            let str_obj = "not_a_throwable".to_object(&*env_box.thread).await?;
            let str_ref = env_box.new_local_ref(&str_obj);
            assert_eq!(throw(env, str_ref), JNI_ERR);
            assert_eq!(exception_check(env), JNI_TRUE);
            exception_clear(env);
        }

        drop(guard);
        Ok(())
    }
}
