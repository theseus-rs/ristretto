//! JNI exception handling functions (`Throw`, `ThrowNew`, `ExceptionOccurred`,
//! `ExceptionDescribe`, `ExceptionClear`, `FatalError`, `ExceptionCheck`).

#![expect(
    unsafe_code,
    reason = "C-ABI JNI exception functions dereference JNIEnv* and C message strings"
)]

use super::{cstr_to_string, env_ref, resolve_jclass, run_async, set_error_as_exception};
use crate::jni::types::{
    JNI_ERR, JNI_FALSE, JNI_OK, JNI_TRUE, JNIEnv, jboolean, jclass, jint, jthrowable,
};
use ristretto_classloader::Value;
use ristretto_types::{JavaObject, VM as _};
use std::ffi::c_char;
use std::io::Write;
use std::ptr::null_mut;
use std::sync::Arc;

/// `Throw(JNIEnv *env, jthrowable obj)`.
pub(crate) unsafe extern "system" fn throw(env: *mut JNIEnv, obj: jthrowable) -> jint {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return JNI_ERR;
    };
    let val = env.resolve_value(obj);
    if val.is_null() {
        return JNI_ERR;
    }
    env.set_pending_exception(val);
    JNI_OK
}

/// `ThrowNew(JNIEnv *env, jclass clazz, const char *message)`.
pub(crate) unsafe extern "system" fn throw_new(
    env: *mut JNIEnv,
    clazz: jclass,
    message: *const c_char,
) -> jint {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return JNI_ERR;
    };
    let Some(class) = resolve_jclass(env, clazz, true) else {
        return JNI_ERR;
    };
    // SAFETY: `message` is null or a NUL-terminated MUTF-8 C string.
    let msg = unsafe { cstr_to_string(message) };
    let thread = Arc::clone(&env.thread);
    let class_name = class.name().to_string();

    let result = run_async(env, async move {
        if let Some(msg) = msg {
            let msg_obj = msg.to_object(&*thread).await?;
            thread
                .object(&class_name, "Ljava/lang/String;", &[msg_obj])
                .await
        } else if class.object_initializer("()V").is_some() {
            thread.object(&class_name, "", &[] as &[Value]).await
        } else {
            thread
                .object(&class_name, "Ljava/lang/String;", &[Value::Object(None)])
                .await
        }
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
}

/// `ExceptionOccurred(JNIEnv *env)`.
pub(crate) unsafe extern "system" fn exception_occurred(env: *mut JNIEnv) -> jthrowable {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return null_mut();
    };
    let Some(throwable) = env.peek_pending_exception() else {
        return null_mut();
    };
    env.new_local_ref(&throwable)
}

/// `ExceptionDescribe(JNIEnv *env)`.
///
/// Per JNI spec, prints the pending exception and its stack trace to the system error stream and
/// clears the pending exception.
pub(crate) unsafe extern "system" fn exception_describe(env: *mut JNIEnv) {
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
}

/// `ExceptionClear(JNIEnv *env)`.
pub(crate) unsafe extern "system" fn exception_clear(env: *mut JNIEnv) {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return;
    };
    let _ = env.take_pending_exception();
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
    std::process::exit(1);
}

/// `ExceptionCheck(JNIEnv *env)`.
pub(crate) unsafe extern "system" fn exception_check(env: *mut JNIEnv) -> jboolean {
    // SAFETY: `env` is a JNIEnv* passed by native code.
    let Some(env) = (unsafe { env_ref(env) }) else {
        return JNI_FALSE;
    };
    if env.has_pending_exception() {
        JNI_TRUE
    } else {
        JNI_FALSE
    }
}
