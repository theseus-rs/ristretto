//! JNI native method registration, monitor operations, `GetJavaVM`, and direct NIO `ByteBuffer`
//! support across Java 8, 11, 17, 21, and 25.

#![expect(
    unsafe_code,
    reason = "C-ABI JNI functions dereference JNINativeMethod*, JavaVM**, and DirectByteBuffer addresses"
)]

use super::{
    cstr_to_string, env_ref, ffi_guard, resolve_jclass, run_async, set_error_as_exception,
    throw_java_error,
};
use crate::JavaError;
use crate::jni::types::{
    JNI_ERR, JNI_OK, JNIEnv, JavaVM, JniNativeMethod, jclass, jint, jlong, jobject,
};
use ristretto_classloader::Value;
use ristretto_types::VM as _;
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::Arc;

/// `RegisterNatives(JNIEnv *env, jclass clazz, const JNINativeMethod *methods, jint nMethods)`.
pub(crate) unsafe extern "system" fn register_natives(
    env: *mut JNIEnv,
    clazz: jclass,
    methods: *const JniNativeMethod,
    n_methods: jint,
) -> jint {
    ffi_guard(JNI_ERR, || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return JNI_ERR;
        };
        let Some(class) = resolve_jclass(env, clazz, false) else {
            return JNI_ERR;
        };
        if n_methods < 0 || (n_methods > 0 && methods.is_null()) {
            throw_java_error(
                env,
                JavaError::IllegalArgumentException("Invalid JNINativeMethod array".to_string()),
            );
            return JNI_ERR;
        }
        let count = usize::try_from(n_methods).unwrap_or(0);
        if count == 0 {
            return JNI_OK;
        }
        // SAFETY: Caller supplies `count` readable `JniNativeMethod` entries.
        let entries = unsafe { std::slice::from_raw_parts(methods, count) };
        let mut validated: Vec<(String, String, usize)> = Vec::with_capacity(count);
        for entry in entries {
            // SAFETY: `name` and `signature` are NUL-terminated MUTF-8 C strings.
            let (Some(name), Some(sig)) = (unsafe { cstr_to_string(entry.name) }, unsafe {
                cstr_to_string(entry.signature)
            }) else {
                throw_java_error(env, JavaError::NoSuchMethodError("null".to_string()));
                return JNI_ERR;
            };
            if entry.fn_ptr.is_null() {
                throw_java_error(
                    env,
                    JavaError::NullPointerException(Some(format!(
                        "Null function pointer for {}.{name}{sig}",
                        class.name()
                    ))),
                );
                return JNI_ERR;
            }
            let Some(method) = class.method(&name, &sig) else {
                throw_java_error(
                    env,
                    JavaError::NoSuchMethodError(format!("{}.{name}{sig}", class.name())),
                );
                return JNI_ERR;
            };
            if !method.is_native() {
                throw_java_error(
                    env,
                    JavaError::NoSuchMethodError(format!(
                        "Method {}.{name}{sig} is not native",
                        class.name()
                    )),
                );
                return JNI_ERR;
            }
            validated.push((name, sig, entry.fn_ptr.expose_provenance()));
        }

        for (name, sig, fn_ptr) in validated {
            env.runtime.register_native(&class, name, sig, fn_ptr);
        }
        JNI_OK
    })
}

/// `UnregisterNatives(JNIEnv *env, jclass clazz)`.
pub(crate) unsafe extern "system" fn unregister_natives(env: *mut JNIEnv, clazz: jclass) -> jint {
    ffi_guard(JNI_ERR, || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return JNI_ERR;
        };
        let Some(class) = resolve_jclass(env, clazz, false) else {
            return JNI_ERR;
        };
        let class_ptr = Arc::as_ptr(&class) as usize;
        env.runtime.unregister_natives(class_ptr);
        JNI_OK
    })
}

/// `MonitorEnter(JNIEnv *env, jobject obj)`.
pub(crate) unsafe extern "system" fn monitor_enter(env: *mut JNIEnv, obj: jobject) -> jint {
    ffi_guard(JNI_ERR, || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return JNI_ERR;
        };
        let Some(gc_obj) = env.resolve_object(obj) else {
            throw_java_error(env, JavaError::NullPointerException(None));
            return JNI_ERR;
        };
        let thread = Arc::clone(&env.thread);
        let result = run_async(
            env,
            async move { thread.enter_monitor_pinned(&gc_obj).await },
        );
        match result {
            Ok(()) => JNI_OK,
            Err(error) => {
                set_error_as_exception(env, error);
                JNI_ERR
            }
        }
    })
}

/// `MonitorExit(JNIEnv *env, jobject obj)`.
pub(crate) unsafe extern "system" fn monitor_exit(env: *mut JNIEnv, obj: jobject) -> jint {
    ffi_guard(JNI_ERR, || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return JNI_ERR;
        };
        let Some(gc_obj) = env.resolve_object(obj) else {
            throw_java_error(env, JavaError::NullPointerException(None));
            return JNI_ERR;
        };
        match env.thread.exit_monitor(&gc_obj) {
            Ok(()) => JNI_OK,
            Err(error) => {
                set_error_as_exception(env, error);
                JNI_ERR
            }
        }
    })
}

/// `GetJavaVM(JNIEnv *env, JavaVM **vm)`.
pub(crate) unsafe extern "system" fn get_java_vm(
    env: *mut JNIEnv,
    vm_out: *mut *mut JavaVM,
) -> jint {
    ffi_guard(JNI_ERR, || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return JNI_ERR;
        };
        if vm_out.is_null() {
            return JNI_ERR;
        }
        // SAFETY: Caller provided a writable `JavaVM**` output pointer.
        unsafe {
            *vm_out = env.java_vm.cast::<JavaVM>();
        }
        JNI_OK
    })
}

/// `NewDirectByteBuffer(JNIEnv *env, void *address, jlong capacity)` (JNI 1.4+).
///
/// Works uniformly across Java 8/11/17 (`DirectByteBuffer(long, int)`) and Java 21/25
/// (`DirectByteBuffer(long, long)`), authorizing `[address, address + capacity)` on the VM's
/// [`NativeMemory`](ristretto_types::NativeMemory) once validation and buffer construction
/// succeed so Java `ByteBuffer.get`/`put` operations read and write the native buffer directly.
#[expect(
    clippy::cast_possible_wrap,
    reason = "host pointer address is stored in Java long address field"
)]
pub(crate) unsafe extern "system" fn new_direct_byte_buffer(
    env: *mut JNIEnv,
    address: *mut c_void,
    capacity: jlong,
) -> jobject {
    ffi_guard(null_mut(), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return null_mut();
        };
        if capacity < 0 {
            throw_java_error(
                env,
                JavaError::IllegalArgumentException(format!(
                    "Negative direct buffer capacity: {capacity}"
                )),
            );
            return null_mut();
        }
        let Some(vm) = env.vm() else {
            return null_mut();
        };
        let raw_addr = address.expose_provenance();
        let addr_i64 = raw_addr as i64;
        let thread = Arc::clone(&env.thread);
        let java_major = vm.java_major_version();

        // Validate capacity on JDK < 21 BEFORE registering the foreign range.
        let cap_i32 = if java_major < 21 {
            let Ok(cap) = i32::try_from(capacity) else {
                throw_java_error(
                    env,
                    JavaError::IllegalArgumentException(format!(
                        "DirectByteBuffer capacity exceeds i32::MAX: {capacity}"
                    )),
                );
                return null_mut();
            };
            Some(cap)
        } else {
            None
        };

        let result = run_async(env, async move {
            if let Some(cap) = cap_i32 {
                // JDK 8 / 11 / 17: `private DirectByteBuffer(long addr, int cap)`
                thread
                    .object(
                        "java/nio/DirectByteBuffer",
                        "JI",
                        &[Value::Long(addr_i64), Value::Int(cap)],
                    )
                    .await
            } else {
                // JDK 21+: `private DirectByteBuffer(long addr, long cap)`
                thread
                    .object(
                        "java/nio/DirectByteBuffer",
                        "JJ",
                        &[Value::Long(addr_i64), Value::Long(capacity)],
                    )
                    .await
            }
        });

        match result {
            Ok(buf) => {
                if let Ok(cap_usize) = usize::try_from(capacity)
                    && raw_addr != 0
                    && cap_usize > 0
                {
                    vm.native_memory()
                        .register_foreign_range(raw_addr, cap_usize);
                }
                env.new_local_ref(&buf)
            }
            Err(error) => {
                set_error_as_exception(env, error);
                null_mut()
            }
        }
    })
}

/// Checks whether `gc_obj` is a direct `java.nio.Buffer` (implements `sun.nio.ch.DirectBuffer` /
/// has non-zero `address` on a direct buffer subclass).
fn is_direct_buffer(gc_obj: &ristretto_classloader::GcObject) -> bool {
    let Ok(view) = gc_obj.as_object_view() else {
        return false;
    };
    let mut current = Some(Arc::clone(view.class()));
    while let Some(cls) = current {
        if cls
            .interfaces()
            .is_ok_and(|ifaces| ifaces.iter().any(|i| i.name() == "sun/nio/ch/DirectBuffer"))
        {
            return true;
        }
        current = cls.parent().ok().flatten();
    }
    false
}

/// `GetDirectBufferAddress(JNIEnv *env, jobject buf)` (JNI 1.4+).
pub(crate) unsafe extern "system" fn get_direct_buffer_address(
    env: *mut JNIEnv,
    buf: jobject,
) -> *mut c_void {
    ffi_guard(null_mut(), || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return null_mut();
        };
        let Some(gc_obj) = env.resolve_object(buf) else {
            return null_mut();
        };
        if !is_direct_buffer(&gc_obj) {
            return null_mut();
        }
        let Ok(view) = gc_obj.as_object_view() else {
            return null_mut();
        };
        let Ok(addr) = view.value("address").and_then(|v| v.as_i64()) else {
            return null_mut();
        };
        // Preserve bit 63 (e.g., high-half virtual addresses / ARM64 TBI/MTE tagged pointers).
        let Ok(addr_usize) = usize::try_from(addr.cast_unsigned()) else {
            return null_mut();
        };
        if addr_usize == 0 {
            return null_mut();
        }
        std::ptr::with_exposed_provenance_mut::<c_void>(addr_usize)
    })
}

/// `GetDirectBufferCapacity(JNIEnv *env, jobject buf)` (JNI 1.4+).
pub(crate) unsafe extern "system" fn get_direct_buffer_capacity(
    env: *mut JNIEnv,
    buf: jobject,
) -> jlong {
    ffi_guard(-1, || {
        // SAFETY: `env` is a JNIEnv* passed by native code.
        let Some(env) = (unsafe { env_ref(env) }) else {
            return -1;
        };
        let Some(gc_obj) = env.resolve_object(buf) else {
            return -1;
        };
        if !is_direct_buffer(&gc_obj) {
            return -1;
        }
        let Ok(view) = gc_obj.as_object_view() else {
            return -1;
        };
        view.value("capacity")
            .and_then(|v| v.as_i32())
            .map_or(-1, i64::from)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ConfigurationBuilder, VM};
    use ristretto_classloader::{Reference, Value};

    #[tokio::test]
    async fn native_misc_null_env_and_direct_buffer_edge_cases() -> crate::Result<()> {
        let vm = VM::new(ConfigurationBuilder::default().build()?).await?;
        let runtime = vm.jni_runtime().clone();
        let thread = vm.primordial_thread().await?;
        let arr_val = Value::new_object(vm.garbage_collector(), Reference::from(vec![1i32]));

        // SAFETY: Null `JNIEnv*` is safely rejected by `env_ref`.
        unsafe {
            assert_eq!(monitor_enter(null_mut(), null_mut()), JNI_ERR);
            assert_eq!(monitor_exit(null_mut(), null_mut()), JNI_ERR);
            assert_eq!(get_java_vm(null_mut(), null_mut()), JNI_ERR);
            assert!(new_direct_byte_buffer(null_mut(), null_mut(), 0).is_null());
            assert!(get_direct_buffer_address(null_mut(), null_mut()).is_null());
            assert_eq!(get_direct_buffer_capacity(null_mut(), null_mut()), -1);
        }

        let guard = runtime.enter_native_call(thread);
        let env_box = guard.env_box();
        let env = guard.env_ptr();
        let arr_ref = env_box.new_local_ref(&arr_val);

        // SAFETY: `env` and local refs are valid within this guard.
        unsafe {
            assert_eq!(get_java_vm(env, null_mut()), JNI_ERR);
            assert!(new_direct_byte_buffer(env, null_mut(), -1).is_null());
            assert!(env_box.take_pending_exception().is_some());
            assert!(get_direct_buffer_address(env, null_mut()).is_null());
            assert!(get_direct_buffer_address(env, arr_ref).is_null());
            assert_eq!(get_direct_buffer_capacity(env, null_mut()), -1);
            assert_eq!(get_direct_buffer_capacity(env, arr_ref), -1);

            // MonitorEnter / MonitorExit on null throws NPE.
            assert_eq!(monitor_enter(env, null_mut()), JNI_ERR);
            assert!(env_box.take_pending_exception().is_some());
            assert_eq!(monitor_exit(env, null_mut()), JNI_ERR);
            assert!(env_box.take_pending_exception().is_some());
        }

        drop(guard);
        Ok(())
    }
}
