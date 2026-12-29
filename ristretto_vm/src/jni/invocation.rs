//! JNI Invocation API (`JNIInvokeInterface_`, `create_java_vm`, `get_created_java_vms`,
//! `get_default_java_vm_init_args`), unified with JVMTI `GetEnv`.

#![expect(
    unsafe_code,
    reason = "JNI Invocation API implements C-ABI JavaVM function pointers and init args structs"
)]

use super::env::{cstr_to_string, ffi_guard};
use super::state::{JniEnvBox, JniRuntime};
use super::types::{
    JNI_EDETACHED, JNI_EINVAL, JNI_ERR, JNI_EVERSION, JNI_OK, JNI_TRUE, JNI_VERSION_1_2,
    JNI_VERSION_1_8, JavaVM, JavaVmAttachArgs, JavaVmInitArgs, JniInvokeInterface, jint, jsize,
};
use crate::{ClassPath, ConfigurationBuilder, VM};
use parking_lot::Mutex;
use ristretto_intrinsics::native_library::{JniVersion, block_on_upcall, libraries};
use std::ffi::c_void;
use std::path::PathBuf;
use std::ptr::null_mut;
use std::sync::{Arc, LazyLock, Weak};

const JVMTI_VERSION_MASK_MAJOR: u32 = 0x3000_0000;

type ActiveJavaVmEntry = (usize, Weak<JniRuntime>);

/// Process-wide registry of live `(JavaVmBox addr, Weak<JniRuntime>)` entries for
/// `JNI_GetCreatedJavaVMs` and UAF-safe Invocation API lookup across concurrent `DestroyJavaVM`.
static ACTIVE_JAVA_VMS: LazyLock<Mutex<Vec<ActiveJavaVmEntry>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));

pub(crate) fn register_active_vm(vm_box_addr: usize, runtime: Weak<JniRuntime>) {
    let mut vms = ACTIVE_JAVA_VMS.lock();
    if let Some((_, existing)) = vms.iter_mut().find(|(addr, _)| *addr == vm_box_addr) {
        *existing = runtime;
    } else {
        vms.push((vm_box_addr, runtime));
    }
}

pub(crate) fn unregister_active_vm(vm_box_addr: usize) {
    ACTIVE_JAVA_VMS
        .lock()
        .retain(|&(addr, _)| addr != vm_box_addr);
}

/// Static C-ABI `JNIInvokeInterface_` shared by all `JavaVM` instances (JNI and JVMTI).
pub(crate) static JNI_INVOKE_INTERFACE: JniInvokeInterface = JniInvokeInterface {
    reserved0: null_mut(),
    reserved1: null_mut(),
    reserved2: null_mut(),
    destroy_java_vm,
    attach_current_thread,
    detach_current_thread,
    get_env,
    attach_current_thread_as_daemon,
};

/// Upgrades the live [`JniRuntime`] owning `vm_ptr` without dereferencing `vm_ptr`.
///
/// Holding the returned `Arc<JniRuntime>` keeps `JavaVmBox` alive (preventing `JniRuntime::drop`
/// from freeing it) for the entire duration of the Invocation API call, eliminating races with
/// concurrent `DestroyJavaVM`.
fn lookup_active_runtime(vm_ptr: *mut JavaVM) -> Option<Arc<JniRuntime>> {
    if vm_ptr.is_null() {
        return None;
    }
    let target = vm_ptr.addr();
    let vms = ACTIVE_JAVA_VMS.lock();
    vms.iter()
        .find(|&&(addr, _)| addr == target)
        .and_then(|(_, weak)| weak.upgrade())
}

/// `(*vm)->DestroyJavaVM(vm)`.
///
/// Waits for all non-daemon Java threads (other than the calling thread) to finish, runs
/// `JNI_OnUnload` while the VM and `JNIEnv` are still live, detaches the calling thread if
/// foreign-attached, and releases the VM (and owned Tokio runtime, if created via
/// `create_java_vm`).
unsafe extern "system" fn destroy_java_vm(vm_ptr: *mut JavaVM) -> jint {
    ffi_guard(JNI_ERR, || {
        let Some(runtime) = lookup_active_runtime(vm_ptr) else {
            return JNI_ERR;
        };
        // Reject `DestroyJavaVM` from inside an active JNI native method frame (`native_call_depth > 0`)
        // so we never `dlclose()` a shared library currently executing on the C stack.
        let caller_info = runtime.current_env_thread_id_and_depth();
        if let Some((_, depth)) = caller_info
            && depth > 0
        {
            return JNI_ERR;
        }
        // Single-shot teardown guard: concurrent or duplicate `DestroyJavaVM` returns `JNI_ERR`.
        if runtime
            .destroying
            .swap(true, std::sync::atomic::Ordering::AcqRel)
        {
            return JNI_ERR;
        }

        // SAFETY: `runtime` owns `java_vm_box` and keeps it alive until `drop(runtime)` below.
        let vm_weak = unsafe { (*runtime.java_vm_box_ptr()).vm.clone() };
        if let Some(vm) = vm_weak.upgrade() {
            // Determine the calling thread's Java thread ID so `wait_for_non_daemon_threads`
            // excludes the caller itself (preventing permanent deadlock when called from a
            // non-daemon native thread attached via `AttachCurrentThread`).
            let caller_tid = caller_info.map_or(1, |(tid, _)| tid);
            let vm_wait = Arc::clone(&vm);
            block_on_upcall(runtime.tokio_handle.as_ref(), async move {
                let _ = vm_wait
                    .wait_for_non_daemon_threads_excluding(caller_tid)
                    .await;
            });

            // Reject new `AttachCurrentThread` and JVMTI `GetEnv` publications once all other
            // non-daemon threads have drained and VM teardown is finalizing.
            runtime.begin_teardown_close();

            // Unload native libraries (`JNI_OnUnload`) while `Arc<VM>` and the caller's `JNIEnv`
            // are still live so `(*vm)->GetEnv(...)` inside `JNI_OnUnload` succeeds cleanly.
            if let Ok(libs) = libraries(&*vm) {
                libs.unload_all();
            }

            // Detach the current thread ONLY if it was foreign-attached with no active native
            // call frames (never free an active `NativeCallEnvGuard`'s `JniEnvBox`).
            if let Ok(Some(thread)) = runtime.detach_foreign_env() {
                let vm_detach = Arc::clone(&vm);
                let tid = thread.id();
                if tid == 1 {
                    runtime
                        .primordial_foreign_attached
                        .store(false, std::sync::atomic::Ordering::Release);
                }
                block_on_upcall(runtime.tokio_handle.as_ref(), async move {
                    vm_detach.detach_native_thread(tid).await;
                });
            }
        }

        // Ensure teardown closing is latched before unregistering and dropping `owned_vm` even
        // when `vm_weak.upgrade()` returned `None`.
        runtime.begin_teardown_close();
        unregister_active_vm(vm_ptr.addr());
        // Extract owned resources WHILE `runtime: Arc<JniRuntime>` keeps `vm_box` alive so
        // concurrent drops cannot free `vm_box` before `owned_vm` / `owned_tokio` are extracted.
        let (owned_vm, owned_tokio) = {
            // SAFETY: `runtime` owns `java_vm_box` and keeps it alive here.
            let vm_box = unsafe { &*runtime.java_vm_box_ptr() };
            (
                vm_box.owned_vm.lock().take(),
                vm_box.owned_tokio.lock().take(),
            )
        };
        // End all borrows of `vm_box` before dropping `owned_vm` and `runtime` (the final
        // `Arc<JniRuntime>` drop frees `vm_box`).
        drop(owned_vm);
        drop(runtime);
        if let Some(rt) = owned_tokio {
            if tokio::runtime::Handle::try_current().is_ok() {
                rt.shutdown_background();
            } else {
                drop(rt);
            }
        }
        JNI_OK
    })
}

fn attach_current_thread_impl(
    vm_ptr: *mut JavaVM,
    penv: *mut *mut c_void,
    args: *mut c_void,
    daemon: bool,
) -> jint {
    if vm_ptr.is_null() || penv.is_null() {
        return JNI_EINVAL;
    }
    // SAFETY: `penv` was checked non-null above; zeroing eagerly ensures every error path leaves
    // `*penv == null_mut()` and only a validated `JNI_OK` return publishes a live pointer.
    unsafe {
        *penv = null_mut();
    }
    let Some(runtime) = lookup_active_runtime(vm_ptr) else {
        return JNI_ERR;
    };
    if runtime.is_closing_or_shut_down() {
        return JNI_ERR;
    }
    // SAFETY: `runtime` owns `java_vm_box` and keeps it alive for this borrow.
    let vm_box = unsafe { &*runtime.java_vm_box_ptr() };
    let Some(vm) = vm_box.vm.upgrade() else {
        return JNI_ERR;
    };

    let (requested_version, thread_name, group_handle) = if args.is_null() {
        (JNI_VERSION_1_2, None, null_mut())
    } else {
        // SAFETY: Caller passes a valid `JavaVMAttachArgs*` per JNI spec.
        let attach_args = unsafe { &*args.cast::<JavaVmAttachArgs>() };
        // SAFETY: `attach_args.name` is null or a NUL-terminated MUTF-8 C string.
        let name = unsafe { cstr_to_string(attach_args.name) };
        (attach_args.version, name, attach_args.group)
    };

    // Per JNI spec, `JavaVMAttachArgs.version` must be at least `JNI_VERSION_1_2`.
    if !JniVersion::is_supported(requested_version, vm.java_major_version(), false) {
        return JNI_EVERSION;
    }

    // Per JNI spec, attaching an already-attached thread is a no-op returning the existing env.
    match runtime.current_env_ptr_if_open() {
        Err(()) => return JNI_ERR,
        Ok(Some(existing)) => {
            // Release our local `Arc<VM>` before returning `JNI_OK` so a concurrent `DestroyJavaVM`
            // cannot trigger `VM::drop` -> `shutdown()` on scope exit and invalidate `existing`.
            drop(vm);
            if runtime.is_closing_or_shut_down() {
                return JNI_ERR;
            }
            // SAFETY: `penv` was checked non-null above.
            unsafe {
                *penv = existing.cast::<c_void>();
            }
            return JNI_OK;
        }
        Ok(None) => {}
    }

    let group_val = if group_handle.is_null() {
        None
    } else {
        let Some(gc_obj) = runtime
            .global_refs
            .get(group_handle)
            .or_else(|| runtime.weak_global_refs.upgrade(group_handle))
        else {
            return JNI_EINVAL;
        };
        // Validate that `JavaVMAttachArgs.group` is a `java.lang.ThreadGroup` instance.
        let is_thread_group = gc_obj.as_object_view().is_ok_and(|view| {
            let mut cur = Some(view.class().clone());
            while let Some(cls) = cur {
                if cls.name() == "java/lang/ThreadGroup" {
                    return true;
                }
                cur = cls.parent().ok().flatten();
            }
            false
        });
        if !is_thread_group {
            return JNI_EINVAL;
        }
        Some(ristretto_classloader::Value::Object(Some(gc_obj)))
    };

    let vm_clone = Arc::clone(&vm);
    let thread_res = block_on_upcall(runtime.tokio_handle.as_ref(), async move {
        vm_clone
            .attach_native_thread(thread_name, group_val, daemon)
            .await
    });
    let Ok(thread) = thread_res else {
        return JNI_ERR;
    };

    let tid = thread.id();
    let Some(env_ptr) = runtime.push_env(thread, true, daemon) else {
        let vm_detach = Arc::clone(&vm);
        block_on_upcall(runtime.tokio_handle.as_ref(), async move {
            vm_detach.detach_native_thread(tid).await;
        });
        return JNI_ERR;
    };

    // Drop our local `Arc<VM>` BEFORE exposing `*penv` and returning `JNI_OK` so a concurrent
    // `DestroyJavaVM` (or final external `Arc<VM>` drop) triggers `VM::drop` -> `shutdown()` here
    // rather than on scope exit after we have already decided to return `JNI_OK`.
    drop(vm);
    if runtime.is_closing_or_shut_down() {
        let _ = runtime.detach_foreign_env();
        return JNI_ERR;
    }
    // SAFETY: `penv` was checked non-null above.
    unsafe {
        *penv = env_ptr.cast::<c_void>();
    }
    JNI_OK
}

/// `(*vm)->AttachCurrentThread(vm, &penv, args)`.
unsafe extern "system" fn attach_current_thread(
    vm_ptr: *mut JavaVM,
    penv: *mut *mut c_void,
    args: *mut c_void,
) -> jint {
    ffi_guard(JNI_ERR, || {
        attach_current_thread_impl(vm_ptr, penv, args, false)
    })
}

/// `(*vm)->AttachCurrentThreadAsDaemon(vm, &penv, args)`.
unsafe extern "system" fn attach_current_thread_as_daemon(
    vm_ptr: *mut JavaVM,
    penv: *mut *mut c_void,
    args: *mut c_void,
) -> jint {
    ffi_guard(JNI_ERR, || {
        attach_current_thread_impl(vm_ptr, penv, args, true)
    })
}

/// `(*vm)->DetachCurrentThread(vm)`.
unsafe extern "system" fn detach_current_thread(vm_ptr: *mut JavaVM) -> jint {
    ffi_guard(JNI_ERR, || {
        let Some(runtime) = lookup_active_runtime(vm_ptr) else {
            return JNI_ERR;
        };
        // SAFETY: `runtime` owns `java_vm_box` and keeps it alive for this borrow.
        let vm_box = unsafe { &*runtime.java_vm_box_ptr() };
        match runtime.detach_foreign_env() {
            Ok(None) => {
                // Per JNI spec, detaching a thread that is not attached is a no-op returning `JNI_OK`.
                JNI_OK
            }
            Ok(Some(thread)) => {
                if let Some(vm) = vm_box.vm.upgrade() {
                    let tid = thread.id();
                    if tid == 1 {
                        runtime
                            .primordial_foreign_attached
                            .store(false, std::sync::atomic::Ordering::Release);
                    }
                    block_on_upcall(runtime.tokio_handle.as_ref(), async move {
                        vm.detach_native_thread(tid).await;
                    });
                }
                JNI_OK
            }
            Err(()) => {
                // Per JNI spec, a thread with active Java/native frames cannot detach itself.
                JNI_ERR
            }
        }
    })
}

/// `(*vm)->GetEnv(vm, &penv, version)`.
///
/// Unified entry point serving both `JNI_VERSION_*` and `JVMTI_VERSION_*` requests.
#[expect(
    clippy::cast_sign_loss,
    reason = "JVMTI version bitmask uses unsigned hex constants passed as jint"
)]
unsafe extern "system" fn get_env(
    vm_ptr: *mut JavaVM,
    penv: *mut *mut c_void,
    version: jint,
) -> jint {
    ffi_guard(JNI_ERR, || {
        if vm_ptr.is_null() || penv.is_null() {
            return JNI_ERR;
        }
        // SAFETY: `penv` was checked non-null above; zeroing eagerly ensures every error path
        // leaves `*penv == null_mut()` and only a validated `JNI_OK` return publishes a pointer.
        unsafe {
            *penv = null_mut();
        }
        let Some(runtime) = lookup_active_runtime(vm_ptr) else {
            return JNI_ERR;
        };
        // SAFETY: `runtime` owns `java_vm_box` and keeps it alive for this borrow.
        let vm_box = unsafe { &*runtime.java_vm_box_ptr() };

        // Check for JVMTI interface request (`0x3001_0000..=0x3019_FFFF`).
        let version_u32 = version as u32;
        if (version_u32 & 0xF000_0000) == JVMTI_VERSION_MASK_MAJOR {
            if runtime.is_closing_or_shut_down() {
                return JNI_ERR;
            }
            let Some(vm) = vm_box.vm.upgrade() else {
                return JNI_ERR;
            };
            if !(0x3001_0000..=0x3019_FFFF).contains(&version_u32) {
                return JNI_EVERSION;
            }
            let jvmti_ptr = crate::jvmti::native_abi::create_native_jvmti_env(
                Arc::downgrade(&vm),
                vm.jvmti_manager().clone(),
            );
            let jvmti_addr = jvmti_ptr.expose_provenance();
            if !runtime.record_jvmti_env(jvmti_addr) {
                crate::jvmti::native_abi::dispose_native_jvmti_env(jvmti_addr);
                return JNI_ERR;
            }
            // Drop our local `Arc<VM>` BEFORE exposing `*penv` and returning `JNI_OK` so a
            // concurrent `DestroyJavaVM` (or final external `Arc<VM>` drop) triggers
            // `VM::drop` -> `shutdown()` here instead of freeing `jvmti_ptr` on scope exit.
            drop(vm);
            if runtime.is_closing_or_shut_down() {
                runtime.dispose_recorded_jvmti_envs(&[jvmti_addr]);
                return JNI_ERR;
            }
            // SAFETY: `penv` checked non-null above.
            unsafe {
                *penv = jvmti_ptr;
            }
            return JNI_OK;
        }

        // Per JNI spec & HotSpot `jni_GetEnv`: check thread attachment (`JNI_EDETACHED`) before
        // version validation (`JNI_EVERSION`). Using `runtime.java_major_version` also allows
        // `(*vm)->GetEnv` inside `JNI_OnUnload` during `VM::drop`.
        let Some(env_ptr) = runtime.current_env_ptr() else {
            return JNI_EDETACHED;
        };

        if !JniVersion::is_supported(version, runtime.java_major_version, true) {
            return JNI_EVERSION;
        }

        // SAFETY: `penv` checked non-null above.
        unsafe {
            *penv = env_ptr.cast::<c_void>();
        }
        JNI_OK
    })
}

/// Populates a `JavaVmInitArgs` struct with default JNI initialization arguments
/// (`JNI_GetDefaultJavaVMInitArgs`).
///
/// # Safety
/// `args` must be a valid pointer to a writable [`JavaVmInitArgs`] struct whose `version` field
/// is initialized.
pub unsafe extern "system" fn get_default_java_vm_init_args(args: *mut c_void) -> jint {
    ffi_guard(JNI_ERR, || {
        if args.is_null() {
            return JNI_EINVAL;
        }
        // SAFETY: Caller guarantees `args` points to a valid `JavaVmInitArgs`.
        let init_args = unsafe { &mut *args.cast::<JavaVmInitArgs>() };
        if init_args.version == 0 {
            init_args.version = JNI_VERSION_1_8;
            init_args.n_options = 0;
            init_args.options = null_mut();
            init_args.ignore_unrecognized = JNI_TRUE;
            return JNI_OK;
        }
        // Per JNI spec, `JNI_VERSION_1_1` uses the incompatible `JDK1_1InitArgs` struct layout
        // and must be rejected with `JNI_EVERSION`.
        if !JniVersion::is_supported(init_args.version, 25, false) {
            return JNI_EVERSION;
        }
        init_args.n_options = 0;
        init_args.options = null_mut();
        init_args.ignore_unrecognized = JNI_TRUE;
        JNI_OK
    })
}

/// Creates and initializes a Ristretto JVM via the standard JNI Invocation API
/// (`JNI_CreateJavaVM`), returning `JavaVM*` and attaching the calling thread to `JNIEnv*`.
///
/// Supported `JavaVMOption` strings include `-D<key>=<value>`, `-Djava.class.path=<cp>`,
/// `-Xint`, `-Xcheck:jni`, `-Xmx<size>`, `-Xms<size>`, `-Xss<size>`, `--enable-preview`,
/// `--enable-native-access=...`, `--illegal-native-access=...`, `--finalization=...`, and
/// `-Dristretto.java.version=<ver>` / `-Dristretto.java.home=<path>`.
///
/// # Safety
/// `p_vm`, `p_env`, and `vm_args` must be valid pointers conforming to the JNI Invocation API.
pub unsafe extern "system" fn create_java_vm(
    p_vm: *mut *mut JavaVM,
    p_env: *mut *mut c_void,
    vm_args: *mut c_void,
) -> jint {
    ffi_guard(JNI_ERR, || {
        // SAFETY: Forwarded from `create_java_vm` contract.
        unsafe { create_java_vm_inner(p_vm, p_env, vm_args) }
    })
}

#[expect(
    clippy::too_many_lines,
    reason = "JNI_CreateJavaVM option parsing, Tokio runtime setup, and VM bootstrap"
)]
unsafe fn create_java_vm_inner(
    p_vm: *mut *mut JavaVM,
    p_env: *mut *mut c_void,
    vm_args: *mut c_void,
) -> jint {
    if p_vm.is_null() || p_env.is_null() || vm_args.is_null() {
        return JNI_EINVAL;
    }
    // SAFETY: Caller guarantees `vm_args` points to a valid `JavaVmInitArgs`.
    let init_args = unsafe { &*vm_args.cast::<JavaVmInitArgs>() };
    if !JniVersion::is_supported(init_args.version, 25, false) {
        return JNI_EVERSION;
    }

    let mut builder = ConfigurationBuilder::new();
    let mut class_path_entries: Vec<PathBuf> = Vec::new();
    let ignore_unrecognized = init_args.ignore_unrecognized != 0;

    if init_args.n_options < 0 || (init_args.n_options > 0 && init_args.options.is_null()) {
        return JNI_EINVAL;
    }
    let n_opts = usize::try_from(init_args.n_options).unwrap_or(0);
    if n_opts > 0 {
        // SAFETY: Caller provides `n_opts` readable `JavaVmOption` structs.
        let options = unsafe { std::slice::from_raw_parts(init_args.options, n_opts) };
        for opt in options {
            // SAFETY: `option_string` is null or a NUL-terminated MUTF-8 C string.
            let Some(text) = (unsafe { cstr_to_string(opt.option_string) }) else {
                continue;
            };
            if let Some(prop) = text.strip_prefix("-D") {
                let (key, val) = match prop.split_once('=') {
                    Some((k, v)) => (k, v),
                    None => (prop, ""),
                };
                if key == "java.class.path" {
                    class_path_entries.extend(std::env::split_paths(val));
                } else if key == "ristretto.java.version" {
                    builder = builder.java_version(val);
                } else if key == "ristretto.java.home" {
                    builder = builder.java_home(PathBuf::from(val));
                } else {
                    builder = builder.add_system_property(key, val);
                }
            } else if text == "-Xint" {
                builder = builder.interpreted(true);
            } else if text == "-Xcheck:jni" {
                builder = builder.check_jni(true);
            } else if let Some(spec) = text.strip_prefix("-Xmx") {
                let Ok(bytes) = crate::parse_memory_size(spec) else {
                    return JNI_EINVAL;
                };
                builder = builder.max_heap_size(bytes);
            } else if let Some(spec) = text.strip_prefix("-Xms") {
                let Ok(bytes) = crate::parse_memory_size(spec) else {
                    return JNI_EINVAL;
                };
                builder = builder.initial_heap_size(bytes);
            } else if let Some(spec) = text.strip_prefix("-Xss") {
                let Ok(bytes) = crate::parse_memory_size(spec) else {
                    return JNI_EINVAL;
                };
                builder = builder.max_java_stack_size(bytes);
            } else if text == "--enable-preview" {
                builder = builder.preview_features();
            } else if text == "--finalization=disabled" {
                builder = builder.finalization_enabled(false);
            } else if text == "--finalization=enabled" {
                builder = builder.finalization_enabled(true);
            } else if matches!(
                text.as_str(),
                "-Xbatch" | "-Xcomp" | "-Xmixed" | "-Xrs" | "-Xlog"
            ) || text.starts_with("--enable-native-access=")
                || text.starts_with("--illegal-native-access=")
                || text.starts_with("--add-opens=")
                || text.starts_with("--add-exports=")
                || text.starts_with("--add-reads=")
                || text.starts_with("-Xverify:")
                || text.starts_with("-Xlog:")
                || text.starts_with("-Xbootclasspath:")
                || text.starts_with("-Xbootclasspath/")
                || text.starts_with("-Xshare:")
                || text.starts_with("-XX:")
            {
                builder = builder.add_runtime_argument(text);
            } else if matches!(text.as_str(), "vfprintf" | "exit" | "abort") {
                // Standard Invocation API hook option names; accepted cleanly.
            } else if !ignore_unrecognized {
                return JNI_EINVAL;
            }
        }
    }

    if !class_path_entries.is_empty() {
        builder = builder.class_path(ClassPath::from(&class_path_entries));
    }

    let Ok(configuration) = builder.build() else {
        return JNI_ERR;
    };

    // If no Tokio runtime is active on this OS thread, create an owned multi-thread runtime so
    // `VM::new`, JIT, and subsequent JNI calls work seamlessly from pure C / sync Rust threads.
    let (owned_tokio, handle) = if let Ok(handle) = tokio::runtime::Handle::try_current() {
        (None, handle)
    } else {
        let Ok(rt) = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
        else {
            return JNI_ERR;
        };
        let h = rt.handle().clone();
        (Some(rt), h)
    };

    let vm_res = block_on_upcall(Some(&handle), async move { VM::new(configuration).await });
    let Ok(vm) = vm_res else {
        drop(owned_tokio);
        return JNI_ERR;
    };

    if !JniVersion::is_supported(init_args.version, vm.java_major_version(), false) {
        drop(vm);
        drop(owned_tokio);
        return JNI_EVERSION;
    }

    let runtime = vm.jni_runtime().clone();
    let primordial_res = block_on_upcall(Some(&handle), {
        let vm_clone = Arc::clone(&vm);
        async move { vm_clone.primordial_thread().await }
    });
    let Ok(primordial) = primordial_res else {
        drop(vm);
        drop(owned_tokio);
        return JNI_ERR;
    };

    // Per JNI 1.2+ Invocation API spec, the thread that calls `JNI_CreateJavaVM` can detach
    // itself via `DetachCurrentThread` (when no native method call is active on it).
    runtime
        .primordial_foreign_attached
        .store(true, std::sync::atomic::Ordering::Release);
    let Some(env_ptr): Option<*mut JniEnvBox> = runtime.push_env(primordial, true, false) else {
        drop(vm);
        drop(owned_tokio);
        return JNI_ERR;
    };
    let vm_box_ptr = runtime.java_vm_box_ptr();
    // SAFETY: `vm_box_ptr` is owned by `runtime` which is kept alive by `vm`.
    unsafe {
        *(*vm_box_ptr).owned_tokio.lock() = owned_tokio;
        *(*vm_box_ptr).owned_vm.lock() = Some(vm);
        *p_vm = vm_box_ptr.cast::<JavaVM>();
        *p_env = env_ptr.cast::<c_void>();
    }
    JNI_OK
}

/// Returns all currently active Ristretto `JavaVM*` instances (`JNI_GetCreatedJavaVMs`).
///
/// # Safety
/// If `buf_len > 0`, `vm_buf` must point to at least `buf_len` writable `*mut JavaVM` slots.
/// `n_vms` may be null or a valid writable `*mut jsize`.
pub unsafe extern "system" fn get_created_java_vms(
    vm_buf: *mut *mut JavaVM,
    buf_len: jsize,
    n_vms: *mut jsize,
) -> jint {
    ffi_guard(JNI_ERR, || {
        let active: Vec<usize> = ACTIVE_JAVA_VMS
            .lock()
            .iter()
            .filter(|(_, weak)| weak.strong_count() > 0)
            .map(|&(addr, _)| addr)
            .collect();
        let cap = usize::try_from(buf_len).unwrap_or(0);
        let count = active.len().min(cap);
        if !vm_buf.is_null() {
            for (idx, &addr) in active.iter().take(count).enumerate() {
                let ptr = std::ptr::with_exposed_provenance_mut::<JavaVM>(addr);
                // SAFETY: Caller provided `buf_len >= count` writable slots in `vm_buf`.
                unsafe {
                    *vm_buf.add(idx) = ptr;
                }
            }
        }
        if !n_vms.is_null() {
            let reported = jsize::try_from(active.len()).unwrap_or(jsize::MAX);
            // SAFETY: `n_vms` was checked non-null.
            unsafe {
                *n_vms = reported;
            }
        }
        JNI_OK
    })
}

/// Standard C-ABI symbol exports gated behind the opt-in `jni-c-api` feature so embedders can
/// expose `JNI_CreateJavaVM` / `JNI_GetCreatedJavaVMs` / `JNI_GetDefaultJavaVMInitArgs` without
/// risking link collisions with system `libjvm` in default builds.
#[cfg(feature = "jni-c-api")]
pub use c_exports::{JNI_CreateJavaVM, JNI_GetCreatedJavaVMs, JNI_GetDefaultJavaVMInitArgs};

#[cfg(feature = "jni-c-api")]
mod c_exports {
    use super::{
        JavaVM, create_java_vm, get_created_java_vms, get_default_java_vm_init_args, jint, jsize,
    };
    use std::ffi::c_void;

    /// C-ABI `JNI_GetDefaultJavaVMInitArgs`.
    ///
    /// # Safety
    /// Same safety contract as [`get_default_java_vm_init_args`].
    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn JNI_GetDefaultJavaVMInitArgs(args: *mut c_void) -> jint {
        // SAFETY: Forwarding C Invocation API call.
        unsafe { get_default_java_vm_init_args(args) }
    }

    /// C-ABI `JNI_CreateJavaVM`.
    ///
    /// # Safety
    /// Same safety contract as [`create_java_vm`].
    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn JNI_CreateJavaVM(
        p_vm: *mut *mut JavaVM,
        p_env: *mut *mut c_void,
        vm_args: *mut c_void,
    ) -> jint {
        // SAFETY: Forwarding C Invocation API call.
        unsafe { create_java_vm(p_vm, p_env, vm_args) }
    }

    /// C-ABI `JNI_GetCreatedJavaVMs`.
    ///
    /// # Safety
    /// Same safety contract as [`get_created_java_vms`].
    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn JNI_GetCreatedJavaVMs(
        vm_buf: *mut *mut JavaVM,
        buf_len: jsize,
        n_vms: *mut jsize,
    ) -> jint {
        // SAFETY: Forwarding C Invocation API call.
        unsafe { get_created_java_vms(vm_buf, buf_len, n_vms) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jni::types::{
        JNI_FALSE, JNI_VERSION_1_1, JNI_VERSION_1_4, JNI_VERSION_24, JNIEnv, JavaVmOption,
    };

    #[test]
    fn default_init_args_and_create_vm_validation_errors() {
        // SAFETY: Exercising Invocation API argument validation with controlled stack structs.
        unsafe {
            assert_eq!(get_default_java_vm_init_args(null_mut()), JNI_EINVAL);

            let mut args = JavaVmInitArgs {
                version: 0,
                n_options: 0,
                options: null_mut(),
                ignore_unrecognized: JNI_FALSE,
            };
            assert_eq!(
                get_default_java_vm_init_args((&raw mut args).cast::<c_void>()),
                JNI_OK
            );
            assert_eq!(args.version, JNI_VERSION_1_8);

            args.version = JNI_VERSION_1_1;
            assert_eq!(
                get_default_java_vm_init_args((&raw mut args).cast::<c_void>()),
                JNI_EVERSION
            );

            args.version = JNI_VERSION_1_4;
            assert_eq!(
                get_default_java_vm_init_args((&raw mut args).cast::<c_void>()),
                JNI_OK
            );

            // `create_java_vm` error branches.
            let mut jvm: *mut JavaVM = null_mut();
            let mut env: *mut c_void = null_mut();
            assert_eq!(
                create_java_vm(null_mut(), &raw mut env, null_mut()),
                JNI_EINVAL
            );

            args.version = JNI_VERSION_1_1;
            assert_eq!(
                create_java_vm(&raw mut jvm, &raw mut env, (&raw mut args).cast::<c_void>()),
                JNI_EVERSION
            );

            args.version = JNI_VERSION_1_8;
            args.n_options = -1;
            assert_eq!(
                create_java_vm(&raw mut jvm, &raw mut env, (&raw mut args).cast::<c_void>()),
                JNI_EINVAL
            );
            args.n_options = 1;
            args.options = null_mut();
            assert_eq!(
                create_java_vm(&raw mut jvm, &raw mut env, (&raw mut args).cast::<c_void>()),
                JNI_EINVAL
            );

            // Invalid memory size / unrecognized options.
            for bad_opt in [c"-Xmxnotanumber", c"-Xmsbad", c"-Xssbad", c"-Xunknownopt"] {
                let mut opt = JavaVmOption {
                    option_string: bad_opt.as_ptr().cast_mut(),
                    extra_info: null_mut(),
                };
                args.n_options = 1;
                args.options = &raw mut opt;
                args.ignore_unrecognized = JNI_FALSE;
                assert_eq!(
                    create_java_vm(&raw mut jvm, &raw mut env, (&raw mut args).cast::<c_void>()),
                    JNI_EINVAL
                );
            }

            // Null JavaVM* rejected by invoke functions.
            assert_eq!(destroy_java_vm(null_mut()), JNI_ERR);
            assert_eq!(
                attach_current_thread(null_mut(), &raw mut env, null_mut()),
                JNI_EINVAL
            );
            assert_eq!(detach_current_thread(null_mut()), JNI_ERR);
            assert_eq!(get_env(null_mut(), &raw mut env, JNI_VERSION_1_8), JNI_ERR);
        }
    }

    #[expect(
        clippy::too_many_lines,
        clippy::cast_possible_truncation,
        clippy::cast_possible_wrap,
        reason = "exercises full JNI Invocation API lifecycle including options, attach/detach, GetEnv, JVMTI, and DestroyJavaVM"
    )]
    #[test]
    fn invocation_api_full_lifecycle_attach_detach_get_env_and_destroy() {
        let mut opts = [
            JavaVmOption {
                option_string: null_mut(),
                extra_info: null_mut(),
            },
            JavaVmOption {
                option_string: c"-Dtest.key=val".as_ptr().cast_mut(),
                extra_info: null_mut(),
            },
            JavaVmOption {
                option_string: c"-Dtest.flag".as_ptr().cast_mut(),
                extra_info: null_mut(),
            },
            JavaVmOption {
                option_string: c"-Djava.class.path=.".as_ptr().cast_mut(),
                extra_info: null_mut(),
            },
            JavaVmOption {
                option_string: c"-Xint".as_ptr().cast_mut(),
                extra_info: null_mut(),
            },
            JavaVmOption {
                option_string: c"-Xcheck:jni".as_ptr().cast_mut(),
                extra_info: null_mut(),
            },
            JavaVmOption {
                option_string: c"-Xmx256m".as_ptr().cast_mut(),
                extra_info: null_mut(),
            },
            JavaVmOption {
                option_string: c"-Xms16m".as_ptr().cast_mut(),
                extra_info: null_mut(),
            },
            JavaVmOption {
                option_string: c"-Xss1m".as_ptr().cast_mut(),
                extra_info: null_mut(),
            },
            JavaVmOption {
                option_string: c"--enable-preview".as_ptr().cast_mut(),
                extra_info: null_mut(),
            },
            JavaVmOption {
                option_string: c"--finalization=disabled".as_ptr().cast_mut(),
                extra_info: null_mut(),
            },
            JavaVmOption {
                option_string: c"--finalization=enabled".as_ptr().cast_mut(),
                extra_info: null_mut(),
            },
            JavaVmOption {
                option_string: c"-Xbatch".as_ptr().cast_mut(),
                extra_info: null_mut(),
            },
            JavaVmOption {
                option_string: c"vfprintf".as_ptr().cast_mut(),
                extra_info: null_mut(),
            },
            JavaVmOption {
                option_string: c"-Xignored_custom".as_ptr().cast_mut(),
                extra_info: null_mut(),
            },
        ];
        let mut init_args = JavaVmInitArgs {
            version: JNI_VERSION_24,
            n_options: opts.len() as jint,
            options: opts.as_mut_ptr(),
            ignore_unrecognized: JNI_TRUE,
        };
        let mut jvm: *mut JavaVM = null_mut();
        let mut env_void: *mut c_void = null_mut();

        // SAFETY: `init_args`, `jvm`, and `env_void` are valid Invocation API pointers.
        unsafe {
            assert_eq!(
                create_java_vm(
                    &raw mut jvm,
                    &raw mut env_void,
                    (&raw mut init_args).cast::<c_void>()
                ),
                JNI_OK
            );
            assert!(!jvm.is_null());
            assert!(!env_void.is_null());

            // `get_created_java_vms` with valid buffer, null buffer, and null count.
            let mut found = [null_mut::<JavaVM>(); 4];
            let mut count: jsize = 0;
            assert_eq!(
                get_created_java_vms(found.as_mut_ptr(), 4, &raw mut count),
                JNI_OK
            );
            assert!(count >= 1);
            assert_eq!(get_created_java_vms(null_mut(), 0, null_mut()), JNI_OK);

            let invoke = &*(*jvm);
            // `GetEnv` for JNI (valid + unsupported version) and JVMTI (valid + invalid version).
            let mut got_env: *mut c_void = null_mut();
            assert_eq!(
                (invoke.get_env)(jvm, &raw mut got_env, JNI_VERSION_1_8),
                JNI_OK
            );
            assert_eq!(got_env, env_void);
            assert_eq!(
                (invoke.get_env)(jvm, &raw mut got_env, 0x00FF_0000),
                JNI_EVERSION
            );
            assert_eq!(
                (invoke.get_env)(jvm, &raw mut got_env, 0x30FF_0000),
                JNI_EVERSION
            );

            let mut jvmti_ptr: *mut c_void = null_mut();
            assert_eq!(
                (invoke.get_env)(jvm, &raw mut jvmti_ptr, 0x3001_0000),
                JNI_OK
            );
            assert!(!jvmti_ptr.is_null());

            // Re-attaching the already-attached calling thread is an idempotent no-op.
            let mut re_env: *mut c_void = null_mut();
            assert_eq!(
                (invoke.attach_current_thread)(jvm, &raw mut re_env, null_mut()),
                JNI_OK
            );
            assert_eq!(re_env, env_void);

            // Create a global String ref (non-ThreadGroup) and a ThreadGroup global ref to test AttachArgs.
            let env = env_void.cast::<JNIEnv>();
            let fns = &*(*env);
            let s = (fns.new_string_utf)(env, c"not_a_group".as_ptr());
            let bad_group_gref = (fns.new_global_ref)(env, s);
            let tg_cls = (fns.find_class)(env, c"java/lang/ThreadGroup".as_ptr());
            let tg_ctor = (fns.get_method_id)(
                env,
                tg_cls,
                c"<init>".as_ptr(),
                c"(Ljava/lang/String;)V".as_ptr(),
            );
            let tg_obj = (fns.new_object)(env, tg_cls, tg_ctor, s);
            let good_group_gref = (fns.new_global_ref)(env, tg_obj);

            // Attach & detach on a fresh foreign OS thread.
            let jvm_addr = jvm.expose_provenance();
            let bad_grp_addr = bad_group_gref.expose_provenance();
            let good_grp_addr = good_group_gref.expose_provenance();
            let handle = std::thread::spawn(move || {
                let vm_p = std::ptr::with_exposed_provenance_mut::<JavaVM>(jvm_addr);
                let bad_grp = std::ptr::with_exposed_provenance_mut::<c_void>(bad_grp_addr);
                let good_grp = std::ptr::with_exposed_provenance_mut::<c_void>(good_grp_addr);
                let inv = &*(*vm_p);
                let mut t_env: *mut c_void = null_mut();

                // Detached GetEnv -> JNI_EDETACHED; detached DetachCurrentThread -> JNI_OK.
                assert_eq!(
                    (inv.get_env)(vm_p, &raw mut t_env, JNI_VERSION_1_8),
                    JNI_EDETACHED
                );
                assert_eq!((inv.detach_current_thread)(vm_p), JNI_OK);

                // Bad attach args: invalid version, invalid handle, non-ThreadGroup handle.
                let mut bad_ver = JavaVmAttachArgs {
                    version: JNI_VERSION_1_1,
                    name: null_mut(),
                    group: null_mut(),
                };
                assert_eq!(
                    (inv.attach_current_thread)(vm_p, &raw mut t_env, (&raw mut bad_ver).cast()),
                    JNI_EVERSION
                );
                let mut bogus_grp = JavaVmAttachArgs {
                    version: JNI_VERSION_1_8,
                    name: c"worker".as_ptr().cast_mut(),
                    group: std::ptr::with_exposed_provenance_mut::<c_void>(0x1234),
                };
                assert_eq!(
                    (inv.attach_current_thread)(vm_p, &raw mut t_env, (&raw mut bogus_grp).cast()),
                    JNI_EINVAL
                );
                let mut wrong_grp = JavaVmAttachArgs {
                    version: JNI_VERSION_1_8,
                    name: c"worker".as_ptr().cast_mut(),
                    group: bad_grp,
                };
                assert_eq!(
                    (inv.attach_current_thread)(vm_p, &raw mut t_env, (&raw mut wrong_grp).cast()),
                    JNI_EINVAL
                );

                // Valid daemon attach with ThreadGroup and name, then detach.
                let mut good_args = JavaVmAttachArgs {
                    version: JNI_VERSION_1_8,
                    name: c"jni-daemon".as_ptr().cast_mut(),
                    group: good_grp,
                };
                assert_eq!(
                    (inv.attach_current_thread_as_daemon)(
                        vm_p,
                        &raw mut t_env,
                        (&raw mut good_args).cast()
                    ),
                    JNI_OK
                );
                assert!(!t_env.is_null());
                assert_eq!((inv.detach_current_thread)(vm_p), JNI_OK);
            });
            assert!(handle.join().is_ok());

            (fns.delete_global_ref)(env, bad_group_gref);
            (fns.delete_global_ref)(env, good_group_gref);

            // DestroyJavaVM succeeds once and rejects duplicate calls.
            assert_eq!((invoke.destroy_java_vm)(jvm), JNI_OK);
            assert_eq!((invoke.destroy_java_vm)(jvm), JNI_ERR);
        }
    }
}
