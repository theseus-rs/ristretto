//! Integration tests for Ristretto's JNI Invocation API, unified JNI/JVMTI `JavaVM*`,
//! `-Xcheck:jni` diagnostics, `WeakGlobalRef` GC clearing, and optional `jni-c-api` exports.
#![cfg(not(target_family = "wasm"))]
#![expect(
    unsafe_code,
    reason = "JNI integration tests invoke C-ABI JavaVM and JNIEnv function pointers directly"
)]
#![expect(
    clippy::panic_in_result_fn,
    reason = "integration tests use assertions inside Result-returning tests"
)]

use parking_lot::Mutex as SyncMutex;
use ristretto_vm::jni::{
    JNI_ABORT, JNI_COMMIT, JNI_EDETACHED, JNI_EINVAL, JNI_ERR, JNI_EVERSION, JNI_FALSE, JNI_OK,
    JNI_TRUE, JNI_VERSION_1_2, JNI_VERSION_1_4, JNI_VERSION_1_6, JNI_VERSION_1_8, JNI_VERSION_9,
    JNI_VERSION_10, JNI_VERSION_19, JNI_VERSION_20, JNI_VERSION_21, JNI_VERSION_24, JNIEnv,
    JObjectRefType, JValue, JavaVM, JavaVmAttachArgs, JavaVmInitArgs, JavaVmOption,
    JniNativeInterface, JniNativeMethod, create_java_vm, get_created_java_vms,
    get_default_java_vm_init_args, jint, jsize,
};
use ristretto_vm::{ClassPath, ConfigurationBuilder, JvmtiAgentSpec, Result, VM};
use std::ffi::{CStr, CString, c_char, c_void};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::ptr::null_mut;
use std::sync::Arc;
use tokio::sync::Mutex as AsyncMutex;

/// In-memory `Write` sink capturing VM stderr output for `-Xcheck:jni` assertions.
#[derive(Clone, Default)]
struct SharedBuffer(Arc<SyncMutex<Vec<u8>>>);

impl SharedBuffer {
    fn contents(&self) -> String {
        let guard = self.0.lock();
        String::from_utf8_lossy(&guard).into_owned()
    }
}

impl Write for SharedBuffer {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end Invocation API lifecycle test exercises create/attach/get/destroy in one VM"
)]
fn invocation_api_default_args_create_get_created_attach_and_destroy() {
    // 1. Null and unsupported version handling for `get_default_java_vm_init_args`.
    let null_rc = {
        // SAFETY: Testing null argument handling directly per JNI Invocation API spec.
        unsafe { get_default_java_vm_init_args(null_mut()) }
    };
    assert_eq!(null_rc, JNI_EINVAL);

    let mut bad_args = JavaVmInitArgs {
        version: 0x0099_0000,
        n_options: 0,
        options: null_mut(),
        ignore_unrecognized: JNI_FALSE,
    };
    let bad_rc = {
        // SAFETY: `bad_args` is a valid stack-allocated `JavaVmInitArgs`.
        unsafe { get_default_java_vm_init_args((&raw mut bad_args).cast::<c_void>()) }
    };
    assert_eq!(bad_rc, JNI_EVERSION);

    let mut init_args = JavaVmInitArgs {
        version: JNI_VERSION_1_8,
        n_options: 0,
        options: null_mut(),
        ignore_unrecognized: JNI_FALSE,
    };
    let init_rc = {
        // SAFETY: `init_args` is a valid stack-allocated `JavaVmInitArgs`.
        unsafe { get_default_java_vm_init_args((&raw mut init_args).cast::<c_void>()) }
    };
    assert_eq!(init_rc, JNI_OK);
    assert_eq!(init_args.version, JNI_VERSION_1_8);

    // 2. Create a standalone VM via `create_java_vm` with a custom `-D` option.
    let prop_opt = CString::new("-Dristretto.jni.invocation=works").expect("cstring");
    let mut option = JavaVmOption {
        option_string: prop_opt.as_ptr().cast_mut(),
        extra_info: null_mut(),
    };
    init_args.n_options = 1;
    init_args.options = &raw mut option;

    let mut vm_ptr: *mut JavaVM = null_mut();
    let mut env_raw: *mut c_void = null_mut();
    // SAFETY: Pointers are valid stack slots and `init_args` points to live options.
    let rc = unsafe {
        create_java_vm(
            &raw mut vm_ptr,
            &raw mut env_raw,
            (&raw mut init_args).cast::<c_void>(),
        )
    };
    assert_eq!(rc, JNI_OK, "create_java_vm should succeed");
    assert!(!vm_ptr.is_null());
    assert!(!env_raw.is_null());

    // 3. `get_created_java_vms` should report this live VM.
    let mut vm_buf: [*mut JavaVM; 8] = [null_mut(); 8];
    let mut num_vms: jsize = 0;
    // SAFETY: `vm_buf` has capacity 8 and `num_vms` is writable.
    let get_rc = unsafe { get_created_java_vms(vm_buf.as_mut_ptr(), 8, &raw mut num_vms) };
    assert_eq!(get_rc, JNI_OK);
    assert!(num_vms >= 1);
    let count = usize::try_from(num_vms).unwrap_or(0);
    let found = vm_buf
        .get(..count)
        .is_some_and(|slice| slice.contains(&vm_ptr));
    assert!(found, "created JavaVM* must appear in get_created_java_vms");

    // 4. Use the returned `JNIEnv*` to query `System.getProperty("ristretto.jni.invocation")`.
    let env: *mut JNIEnv = env_raw.cast::<JNIEnv>();
    // SAFETY: `env` is a valid `JNIEnv*` for this attached thread.
    unsafe {
        let fns = &*(*env);
        let ver = (fns.get_version)(env);
        assert!(ver >= JNI_VERSION_1_8, "unexpected JNI version {ver:#x}");

        let sys_name = CString::new("java/lang/System").expect("cstring");
        let sys_cls = (fns.find_class)(env, sys_name.as_ptr());
        assert!(!sys_cls.is_null());

        let m_name = CString::new("getProperty").expect("cstring");
        let m_sig = CString::new("(Ljava/lang/String;)Ljava/lang/String;").expect("cstring");
        let mid = (fns.get_static_method_id)(env, sys_cls, m_name.as_ptr(), m_sig.as_ptr());
        assert!(!mid.is_null());

        let key = CString::new("ristretto.jni.invocation").expect("cstring");
        let jkey = (fns.new_string_utf)(env, key.as_ptr());
        let jval = (fns.call_static_object_method)(env, sys_cls, mid, jkey);
        assert!(!jval.is_null());

        let chars = (fns.get_string_utf_chars)(env, jval, null_mut());
        assert!(!chars.is_null());
        let text = CStr::from_ptr(chars).to_string_lossy().into_owned();
        (fns.release_string_utf_chars)(env, jval, chars);
        assert_eq!(text, "works");
    }

    // 5. Attach a fresh OS thread as daemon, verify `GetEnv`, and detach cleanly.
    let vm_addr = vm_ptr.expose_provenance();
    let handle = std::thread::spawn(move || {
        let vm_p = std::ptr::with_exposed_provenance_mut::<JavaVM>(vm_addr);
        // SAFETY: `vm_p` stays alive until this thread joins before `DestroyJavaVM`.
        unsafe {
            let invoke = &*(*vm_p);
            let mut probe_env: *mut c_void = null_mut();
            assert_eq!(
                (invoke.get_env)(vm_p, &raw mut probe_env, JNI_VERSION_1_8),
                JNI_EDETACHED
            );

            let tname = CString::new("rust-attached-daemon").expect("cstring");
            let mut attach_args = JavaVmAttachArgs {
                version: JNI_VERSION_1_8,
                name: tname.as_ptr().cast_mut(),
                group: null_mut(),
            };
            let mut thread_env_raw: *mut c_void = null_mut();
            assert_eq!(
                (invoke.attach_current_thread_as_daemon)(
                    vm_p,
                    &raw mut thread_env_raw,
                    (&raw mut attach_args).cast::<c_void>()
                ),
                JNI_OK
            );
            assert!(!thread_env_raw.is_null());

            let mut again_env: *mut c_void = null_mut();
            assert_eq!(
                (invoke.get_env)(vm_p, &raw mut again_env, JNI_VERSION_1_8),
                JNI_OK
            );
            assert_eq!(again_env, thread_env_raw);

            assert_eq!((invoke.detach_current_thread)(vm_p), JNI_OK);
            assert_eq!(
                (invoke.get_env)(vm_p, &raw mut probe_env, JNI_VERSION_1_8),
                JNI_EDETACHED
            );
        }
    });
    handle.join().expect("native thread join");

    // 6. Destroy the VM cleanly.
    // SAFETY: `vm_ptr` is owned by this test via `create_java_vm`.
    let destroy_rc = unsafe {
        let invoke = &*(*vm_ptr);
        (invoke.destroy_java_vm)(vm_ptr)
    };
    assert_eq!(destroy_rc, JNI_OK);
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "verifies unified JNI/JVMTI GetEnv and compiles+loads a native JVMTI agent verifying VMInit JNIEnv*"
)]
async fn unified_java_vm_serves_jni_and_jvmti_and_callbacks_receive_jni_env() -> Result<()> {
    let config = ConfigurationBuilder::default().build()?;
    let vm = VM::new(config).await?;
    let vm_ptr = vm.java_vm_ptr();
    assert!(!vm_ptr.is_null());

    // Verify unified `(*JavaVM)->GetEnv` serves BOTH `JVMTI_VERSION_1_2` and `JNI_VERSION_1_8`.
    // SAFETY: `vm_ptr` is valid for the lifetime of `vm`.
    unsafe {
        let invoke = &*(*vm_ptr);

        // Request JVMTI 1.2 env on the exact same `JavaVM*`.
        let mut jvmti_ptr: *mut c_void = null_mut();
        let jvmti_v1_2: jint = 0x3001_0200;
        assert_eq!(
            (invoke.get_env)(vm_ptr, &raw mut jvmti_ptr, jvmti_v1_2),
            JNI_OK
        );
        assert!(!jvmti_ptr.is_null());

        // Attach current thread and request JNI env on the exact same `JavaVM*`.
        let mut env_raw: *mut c_void = null_mut();
        assert_eq!(
            (invoke.attach_current_thread)(vm_ptr, &raw mut env_raw, null_mut()),
            JNI_OK
        );
        assert!(!env_raw.is_null());

        let mut env_check: *mut c_void = null_mut();
        assert_eq!(
            (invoke.get_env)(vm_ptr, &raw mut env_check, JNI_VERSION_21),
            JNI_OK
        );
        assert_eq!(env_check, env_raw);

        let env = env_raw.cast::<JNIEnv>();
        let fns = &*(*env);
        let ver = (fns.get_version)(env);
        assert!(
            ver >= JNI_VERSION_21,
            "default JDK 25 should report >= JNI 21, got {ver:#x}"
        );

        assert_eq!((invoke.detach_current_thread)(vm_ptr), JNI_OK);
    }

    // Verify a native C JVMTI agent's `VMInit` callback receives non-null `JNIEnv*` and `jthread`
    // and can invoke JNI functions directly from `VMInit` (when `cc` and JDK headers exist).
    let cc_ok = Command::new("cc")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    let include_dir = vm.java_home().join("include");
    let platform_include = if cfg!(target_os = "macos") {
        include_dir.join("darwin")
    } else if cfg!(target_os = "windows") {
        include_dir.join("win32")
    } else {
        include_dir.join("linux")
    };
    if cc_ok && include_dir.join("jvmti.h").is_file() && !cfg!(target_os = "windows") {
        let temp = tempfile::tempdir()?;
        let c_path = temp.path().join("jni_jvmti_agent.c");
        let so_ext = if cfg!(target_os = "macos") {
            "dylib"
        } else {
            "so"
        };
        let so_path = temp.path().join(format!("libjni_jvmti_agent.{so_ext}"));
        let report_path = temp.path().join("report.txt");

        let agent_src = r#"
#include <jvmti.h>
#include <stdio.h>
#include <string.h>

static char g_report[512];

static void JNICALL on_vm_init(jvmtiEnv *jvmti, JNIEnv *jni, jthread thread) {
    (void)jvmti;
    FILE *f = fopen(g_report, "w");
    if (!f) return;
    if (jni == NULL || thread == NULL) {
        fprintf(f, "NULL_ARGS jni=%p thread=%p\n", (void*)jni, (void*)thread);
    } else {
        jint ver = (*jni)->GetVersion(jni);
        jclass cls = (*jni)->GetObjectClass(jni, thread);
        jmethodID getName = (*jni)->GetMethodID(jni, cls, "getName", "()Ljava/lang/String;");
        jstring name = (jstring)(*jni)->CallObjectMethod(jni, thread, getName);
        const char *utf = name ? (*jni)->GetStringUTFChars(jni, name, NULL) : "null";
        fprintf(f, "OK ver=%x thread=%s\n", (unsigned int)ver, utf);
        if (name && utf) (*jni)->ReleaseStringUTFChars(jni, name, utf);
    }
    fclose(f);
}

JNIEXPORT jint JNICALL Agent_OnLoad(JavaVM *vm, char *options, void *reserved) {
    jvmtiEnv *jvmti = NULL;
    jvmtiEventCallbacks cbs;
    (void)reserved;
    if (options) {
        strncpy(g_report, options, sizeof(g_report) - 1);
        g_report[sizeof(g_report) - 1] = '\0';
    }
    if ((*vm)->GetEnv(vm, (void **)&jvmti, JVMTI_VERSION_1_2) != JNI_OK || !jvmti) {
        return JNI_ERR;
    }
    memset(&cbs, 0, sizeof(cbs));
    cbs.VMInit = &on_vm_init;
    (*jvmti)->SetEventCallbacks(jvmti, &cbs, (jint)sizeof(cbs));
    (*jvmti)->SetEventNotificationMode(jvmti, JVMTI_ENABLE, JVMTI_EVENT_VM_INIT, NULL);
    return JNI_OK;
}
"#;
        std::fs::write(&c_path, agent_src)?;
        let mut cmd = Command::new("cc");
        if cfg!(target_os = "macos") {
            cmd.arg("-dynamiclib");
        } else {
            cmd.arg("-shared");
        }
        let out = cmd
            .args(["-fPIC", "-O2"])
            .arg("-I")
            .arg(&include_dir)
            .arg("-I")
            .arg(&platform_include)
            .arg(&c_path)
            .arg("-o")
            .arg(&so_path)
            .output()?;
        assert!(
            out.status.success(),
            "cc failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );

        let agent_spec = JvmtiAgentSpec::from_agentpath(
            PathBuf::from(&so_path),
            Some(report_path.to_string_lossy().into_owned()),
        );
        let agent_cfg = ConfigurationBuilder::default()
            .add_native_agent(agent_spec)
            .build()?;
        let _agent_vm = VM::new(agent_cfg).await?;
        let report = std::fs::read_to_string(&report_path)?;
        assert!(
            report.starts_with("OK ver="),
            "expected VMInit to receive valid JNIEnv* and jthread, got: {report}"
        );
    }

    Ok(())
}

#[tokio::test]
async fn check_jni_emits_warnings_for_misuse() -> Result<()> {
    let stderr_buf = SharedBuffer::default();
    let config = ConfigurationBuilder::default()
        .check_jni(true)
        .stderr(Arc::new(AsyncMutex::new(stderr_buf.clone())))
        .build()?;
    let vm = VM::new(config).await?;
    let vm_ptr = vm.java_vm_ptr();

    // SAFETY: `vm_ptr` is alive for this test; exercising `-Xcheck:jni` misuse detection.
    unsafe {
        let invoke = &*(*vm_ptr);
        let mut env_raw: *mut c_void = null_mut();
        assert_eq!(
            (invoke.attach_current_thread)(vm_ptr, &raw mut env_raw, null_mut()),
            JNI_OK
        );
        let env = env_raw.cast::<JNIEnv>();
        let fns = &*(*env);

        // 1. Pending-exception misuse: throw, then call FindClass without clearing.
        let ex_cls_name = CString::new("java/lang/RuntimeException").expect("cstring");
        let ex_cls = (fns.find_class)(env, ex_cls_name.as_ptr());
        let msg = CString::new("pending").expect("cstring");
        assert_eq!((fns.throw_new)(env, ex_cls, msg.as_ptr()), JNI_OK);
        let obj_name = CString::new("java/lang/Object").expect("cstring");
        let _ = (fns.find_class)(env, obj_name.as_ptr());
        (fns.exception_clear)(env);

        // 2. Deleted/invalid local reference misuse.
        let s = (fns.new_string_utf)(env, msg.as_ptr());
        (fns.delete_local_ref)(env, s);
        let _ = (fns.get_object_class)(env, s);

        // 3. Critical-section violation: call FindClass inside GetPrimitiveArrayCritical.
        let arr = (fns.new_int_array)(env, 4);
        let ptr = (fns.get_primitive_array_critical)(env, arr, null_mut());
        assert!(!ptr.is_null());
        let _ = (fns.find_class)(env, obj_name.as_ptr());
        (fns.release_primitive_array_critical)(env, arr, ptr, 0);

        // 4. Wrong-thread JNIEnv* misuse.
        let env_addr = env.expose_provenance();
        let h = std::thread::spawn(move || {
            let foreign_env = std::ptr::with_exposed_provenance_mut::<JNIEnv>(env_addr);
            let f = &*(*foreign_env);
            let _ = (f.get_version)(foreign_env);
        });
        h.join().expect("thread join");

        assert_eq!((invoke.detach_current_thread)(vm_ptr), JNI_OK);
    }

    let diagnostics = stderr_buf.contents();
    assert!(
        diagnostics.contains("JNI call to FindClass made without checking exceptions"),
        "expected pending-exception warning in stderr:\n{diagnostics}"
    );
    assert!(
        diagnostics.contains("Invalid or deleted jobject passed to GetObjectClass"),
        "expected invalid local ref warning in stderr:\n{diagnostics}"
    );
    assert!(
        diagnostics.contains("JNI call to FindClass made inside critical section"),
        "expected critical-section warning in stderr:\n{diagnostics}"
    );
    assert!(
        diagnostics.contains("JNI call to GetVersion made with JNIEnv* from wrong thread"),
        "expected wrong-thread warning in stderr:\n{diagnostics}"
    );

    Ok(())
}

#[tokio::test]
async fn weak_global_ref_is_cleared_after_gc() -> Result<()> {
    let config = ConfigurationBuilder::default().build()?;
    let vm = VM::new(config).await?;
    let vm_ptr = vm.java_vm_ptr();

    // SAFETY: `vm_ptr` is alive for the entire test.
    let weak_addr = unsafe {
        let invoke = &*(*vm_ptr);
        let mut env_raw: *mut c_void = null_mut();
        assert_eq!(
            (invoke.attach_current_thread)(vm_ptr, &raw mut env_raw, null_mut()),
            JNI_OK
        );
        let env = env_raw.cast::<JNIEnv>();
        let fns = &*(*env);

        let obj_name = CString::new("java/lang/Object").expect("cstring");
        let obj_cls = (fns.find_class)(env, obj_name.as_ptr());
        let local_obj = (fns.alloc_object)(env, obj_cls);
        assert!(!local_obj.is_null());

        let weak = (fns.new_weak_global_ref)(env, local_obj);
        assert!(!weak.is_null());
        assert_eq!((fns.is_same_object)(env, weak, null_mut()), JNI_FALSE);

        // Drop the only strong reference (`local_obj`).
        (fns.delete_local_ref)(env, local_obj);
        (fns.delete_local_ref)(env, obj_cls);

        assert_eq!((invoke.detach_current_thread)(vm_ptr), JNI_OK);
        weak.expose_provenance()
    };

    // Trigger synchronous full GC cycles to reclaim the unreachable object.
    vm.garbage_collector().collect_full()?;
    vm.garbage_collector().collect_full()?;

    // SAFETY: `vm_ptr` and `weak` remain valid until `DeleteWeakGlobalRef`.
    unsafe {
        let invoke = &*(*vm_ptr);
        let mut env_raw: *mut c_void = null_mut();
        assert_eq!(
            (invoke.attach_current_thread)(vm_ptr, &raw mut env_raw, null_mut()),
            JNI_OK
        );
        let env = env_raw.cast::<JNIEnv>();
        let fns = &*(*env);
        let weak = std::ptr::with_exposed_provenance_mut::<c_void>(weak_addr);

        // Cleared weak ref compares equal to NULL and `NewLocalRef` returns NULL.
        assert_eq!((fns.is_same_object)(env, weak, null_mut()), JNI_TRUE);
        assert!((fns.new_local_ref)(env, weak).is_null());

        (fns.delete_weak_global_ref)(env, weak);
        assert_eq!((invoke.detach_current_thread)(vm_ptr), JNI_OK);
    }

    Ok(())
}

#[cfg(feature = "jni-c-api")]
#[test]
fn jni_c_api_feature_exports_standard_c_symbols() {
    use ristretto_vm::jni::{
        JNI_CreateJavaVM, JNI_GetCreatedJavaVMs, JNI_GetDefaultJavaVMInitArgs,
    };
    use std::ffi::c_char;

    let mut args = JavaVmInitArgs {
        version: JNI_VERSION_1_8,
        n_options: 0,
        options: null_mut(),
        ignore_unrecognized: JNI_FALSE,
    };
    let rc = {
        // SAFETY: `args` is a valid stack-allocated `JavaVmInitArgs`.
        unsafe { JNI_GetDefaultJavaVMInitArgs((&raw mut args).cast::<c_void>()) }
    };
    assert_eq!(rc, JNI_OK);

    let mut count: jsize = 0;
    // SAFETY: Calling `JNI_GetCreatedJavaVMs` with null buffer and zero length queries count.
    let rc = unsafe { JNI_GetCreatedJavaVMs(null_mut(), 0, &raw mut count) };
    assert_eq!(rc, JNI_OK);

    // Ensure `JNI_CreateJavaVM` symbol has the expected C-ABI function pointer type.
    let create_fn: unsafe extern "system" fn(
        *mut *mut JavaVM,
        *mut *mut c_void,
        *mut c_void,
    ) -> jint = JNI_CreateJavaVM;
    let _ = create_fn as *const c_char;
}

unsafe extern "system" fn registered_native_add(
    _env: *mut JNIEnv,
    _this: *mut c_void,
    a: jint,
    b: jint,
) -> jint {
    a.wrapping_add(b)
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "exercises all Invocation API option parsing and error return paths"
)]
fn invocation_api_options_and_error_paths() {
    // 1. `get_default_java_vm_init_args` across supported versions + version == 0 default.
    let mut zero_args = JavaVmInitArgs {
        version: 0,
        n_options: 0,
        options: null_mut(),
        ignore_unrecognized: JNI_FALSE,
    };
    // SAFETY: `zero_args` is a valid stack-allocated `JavaVmInitArgs`.
    let zero_rc = unsafe { get_default_java_vm_init_args((&raw mut zero_args).cast::<c_void>()) };
    assert_eq!(zero_rc, JNI_OK);
    assert_eq!(zero_args.version, JNI_VERSION_1_8);

    for ver in [
        JNI_VERSION_1_2,
        JNI_VERSION_1_4,
        JNI_VERSION_1_6,
        JNI_VERSION_1_8,
        JNI_VERSION_9,
        JNI_VERSION_10,
        JNI_VERSION_19,
        JNI_VERSION_20,
        JNI_VERSION_21,
        JNI_VERSION_24,
    ] {
        let mut args = JavaVmInitArgs {
            version: ver,
            n_options: 0,
            options: null_mut(),
            ignore_unrecognized: JNI_FALSE,
        };
        // SAFETY: `args` is a valid stack-allocated `JavaVmInitArgs`.
        let rc = unsafe { get_default_java_vm_init_args((&raw mut args).cast::<c_void>()) };
        assert_eq!(rc, JNI_OK);
    }

    // 2. `get_created_java_vms` error cases.
    let mut vm_buf: [*mut JavaVM; 2] = [null_mut(); 2];
    let mut num_vms: jsize = 0;
    // SAFETY: Testing null/negative argument validation.
    unsafe {
        assert_eq!(
            get_created_java_vms(vm_buf.as_mut_ptr(), 2, null_mut()),
            JNI_OK
        );
        assert_eq!(
            get_created_java_vms(vm_buf.as_mut_ptr(), -1, &raw mut num_vms),
            JNI_OK
        );
        assert_eq!(
            get_created_java_vms(null_mut(), 0, &raw mut num_vms),
            JNI_OK
        );
    }

    // 3. `create_java_vm` validation error branches.
    let mut vm_ptr: *mut JavaVM = null_mut();
    let mut env_raw: *mut c_void = null_mut();
    // SAFETY: Testing null/invalid `create_java_vm` parameters.
    unsafe {
        assert_eq!(
            create_java_vm(null_mut(), &raw mut env_raw, null_mut()),
            JNI_EINVAL
        );
        let mut bad_ver = JavaVmInitArgs {
            version: 0x0099_0000,
            n_options: 0,
            options: null_mut(),
            ignore_unrecognized: JNI_FALSE,
        };
        assert_eq!(
            create_java_vm(
                &raw mut vm_ptr,
                &raw mut env_raw,
                (&raw mut bad_ver).cast::<c_void>()
            ),
            JNI_EVERSION
        );
        let mut neg_opts = JavaVmInitArgs {
            version: JNI_VERSION_1_8,
            n_options: -1,
            options: null_mut(),
            ignore_unrecognized: JNI_FALSE,
        };
        assert_eq!(
            create_java_vm(
                &raw mut vm_ptr,
                &raw mut env_raw,
                (&raw mut neg_opts).cast::<c_void>()
            ),
            JNI_EINVAL
        );
        let mut null_opts = JavaVmInitArgs {
            version: JNI_VERSION_1_8,
            n_options: 1,
            options: null_mut(),
            ignore_unrecognized: JNI_FALSE,
        };
        assert_eq!(
            create_java_vm(
                &raw mut vm_ptr,
                &raw mut env_raw,
                (&raw mut null_opts).cast::<c_void>()
            ),
            JNI_EINVAL
        );
        for bad_opt_str in [
            "-Xmxnotanumber",
            "-Xmsnotanumber",
            "-Xssnotanumber",
            "--unknown-flag",
        ] {
            let cs = CString::new(bad_opt_str).expect("cstring");
            let mut opt = JavaVmOption {
                option_string: cs.as_ptr().cast_mut(),
                extra_info: null_mut(),
            };
            let mut args = JavaVmInitArgs {
                version: JNI_VERSION_1_8,
                n_options: 1,
                options: &raw mut opt,
                ignore_unrecognized: JNI_FALSE,
            };
            assert_eq!(
                create_java_vm(
                    &raw mut vm_ptr,
                    &raw mut env_raw,
                    (&raw mut args).cast::<c_void>()
                ),
                JNI_EINVAL,
                "expected JNI_EINVAL for option {bad_opt_str}"
            );
        }
    }

    // 4. `create_java_vm` with comprehensive recognized + ignored options, then test `JavaVM`
    //    invoke interface error branches (`GetEnv`, `AttachCurrentThread`, `DetachCurrentThread`,
    //    `DestroyJavaVM`).
    let opt_strings: Vec<CString> = [
        "-Djava.class.path=.",
        "-Dbare.flag",
        "-Xint",
        "-Xcheck:jni",
        "-Xmx256m",
        "-Xms16m",
        "-Xss2m",
        "--enable-preview",
        "--finalization=disabled",
        "--finalization=enabled",
        "--enable-native-access=ALL-UNNAMED",
        "vfprintf",
        "exit",
        "abort",
        "--ignored-custom-flag",
    ]
    .iter()
    .map(|s| CString::new(*s).expect("cstring"))
    .collect();
    let mut opts: Vec<JavaVmOption> = opt_strings
        .iter()
        .map(|s| JavaVmOption {
            option_string: s.as_ptr().cast_mut(),
            extra_info: null_mut(),
        })
        .collect();
    // Also exercise a null `option_string` entry (skipped cleanly).
    opts.push(JavaVmOption {
        option_string: null_mut(),
        extra_info: null_mut(),
    });
    let mut init_args = JavaVmInitArgs {
        version: JNI_VERSION_21,
        n_options: jint::try_from(opts.len()).expect("opt count"),
        options: opts.as_mut_ptr(),
        ignore_unrecognized: JNI_TRUE,
    };
    // SAFETY: All option strings live across `create_java_vm`.
    unsafe {
        let rc = create_java_vm(
            &raw mut vm_ptr,
            &raw mut env_raw,
            (&raw mut init_args).cast::<c_void>(),
        );
        assert_eq!(rc, JNI_OK);
        let invoke = &*(*vm_ptr);

        // Null/bad `GetEnv` and `AttachCurrentThread` error paths.
        assert_eq!(
            (invoke.get_env)(null_mut(), &raw mut env_raw, JNI_VERSION_1_8),
            JNI_ERR
        );
        assert_eq!(
            (invoke.get_env)(vm_ptr, null_mut(), JNI_VERSION_1_8),
            JNI_ERR
        );
        let mut out_env: *mut c_void = null_mut();
        assert_eq!(
            (invoke.get_env)(vm_ptr, &raw mut out_env, 0x0099_0000),
            JNI_EVERSION
        );
        assert_eq!(
            (invoke.get_env)(vm_ptr, &raw mut out_env, 0x3099_0000),
            JNI_EVERSION
        );
        let jvmti_v1_0: jint = 0x3001_0000;
        assert_eq!(
            (invoke.get_env)(vm_ptr, &raw mut out_env, jvmti_v1_0),
            JNI_OK
        );
        assert!(!out_env.is_null());

        assert_eq!(
            (invoke.attach_current_thread)(null_mut(), &raw mut out_env, null_mut()),
            JNI_EINVAL
        );
        assert_eq!(
            (invoke.attach_current_thread)(vm_ptr, null_mut(), null_mut()),
            JNI_EINVAL
        );
        let mut bad_attach = JavaVmAttachArgs {
            version: 0x0099_0000,
            name: null_mut(),
            group: null_mut(),
        };
        assert_eq!(
            (invoke.attach_current_thread)(
                vm_ptr,
                &raw mut out_env,
                (&raw mut bad_attach).cast::<c_void>()
            ),
            JNI_EVERSION
        );
        assert_eq!((invoke.detach_current_thread)(null_mut()), JNI_ERR);
        assert_eq!((invoke.destroy_java_vm)(null_mut()), JNI_ERR);

        // Bad `ristretto.java.home` fails VM initialization cleanly with JNI_ERR.
        let bad_home =
            CString::new("-Dristretto.java.home=/nonexistent/ristretto/jdk/path").expect("cstring");
        let mut bad_home_opt = JavaVmOption {
            option_string: bad_home.as_ptr().cast_mut(),
            extra_info: null_mut(),
        };
        let mut bad_home_args = JavaVmInitArgs {
            version: JNI_VERSION_1_8,
            n_options: 1,
            options: &raw mut bad_home_opt,
            ignore_unrecognized: JNI_TRUE,
        };
        assert_eq!(
            create_java_vm(
                &raw mut vm_ptr,
                &raw mut env_raw,
                (&raw mut bad_home_args).cast::<c_void>()
            ),
            JNI_ERR
        );

        // Detach from fresh unattached thread returns JNI_OK (no-op per HotSpot/JNI spec);
        // also test attaching with a non-null `ThreadGroup` global ref and re-attaching an
        // already-attached thread.
        let mut reattach_env: *mut c_void = null_mut();
        assert_eq!(
            (invoke.attach_current_thread)(vm_ptr, &raw mut reattach_env, null_mut()),
            JNI_OK
        );
        assert_eq!(reattach_env, env_raw);

        let main_env = env_raw.cast::<JNIEnv>();
        let main_fns = &*(*main_env);
        let thread_cls = (main_fns.find_class)(main_env, c"java/lang/Thread".as_ptr());
        let cur_mid = (main_fns.get_static_method_id)(
            main_env,
            thread_cls,
            c"currentThread".as_ptr(),
            c"()Ljava/lang/Thread;".as_ptr(),
        );
        let cur_thread = (main_fns.call_static_object_method)(main_env, thread_cls, cur_mid);
        let grp_mid = (main_fns.get_method_id)(
            main_env,
            thread_cls,
            c"getThreadGroup".as_ptr(),
            c"()Ljava/lang/ThreadGroup;".as_ptr(),
        );
        let grp_local = (main_fns.call_object_method)(main_env, cur_thread, grp_mid);
        let grp_global = (main_fns.new_global_ref)(main_env, grp_local);
        let grp_addr = grp_global.expose_provenance();

        let vm_addr = vm_ptr.expose_provenance();
        std::thread::spawn(move || {
            let vp = std::ptr::with_exposed_provenance_mut::<JavaVM>(vm_addr);
            let inv = &*(*vp);
            let _ = (inv.detach_current_thread)(vp);
            let mut e: *mut c_void = null_mut();
            // Unsupported version on detached thread still reports JNI_EVERSION or JNI_EDETACHED.
            let r = (inv.get_env)(vp, &raw mut e, 0x0099_0000);
            assert!(r == JNI_EVERSION || r == JNI_EDETACHED);
            let tname = CString::new("grouped-native").expect("cstring");
            let mut aargs = JavaVmAttachArgs {
                version: JNI_VERSION_1_8,
                name: tname.as_ptr().cast_mut(),
                group: std::ptr::with_exposed_provenance_mut::<c_void>(grp_addr),
            };
            assert_eq!(
                (inv.attach_current_thread)(vp, &raw mut e, (&raw mut aargs).cast::<c_void>()),
                JNI_OK
            );
            assert_eq!((inv.detach_current_thread)(vp), JNI_OK);
        })
        .join()
        .expect("join");
        (main_fns.delete_global_ref)(main_env, grp_global);

        // Detach primordial thread and re-attach as a daemon foreign thread so `destroy_java_vm`
        // does not wait on it as a non-daemon thread and still exercises its foreign-thread detach path.
        assert_eq!((invoke.detach_current_thread)(vm_ptr), JNI_OK);
        let mut foreign_env: *mut c_void = null_mut();
        assert_eq!(
            (invoke.attach_current_thread_as_daemon)(vm_ptr, &raw mut foreign_env, null_mut()),
            JNI_OK
        );

        assert_eq!((invoke.destroy_java_vm)(vm_ptr), JNI_OK);
    }
}

/// Calls every non-`FatalError`, non-`va_list` function slot on `fns` with `null_mut()` as `env`
/// to verify null-`JNIEnv*` guards across both `check.rs` and every unchecked JNI env module.
#[expect(
    clippy::too_many_lines,
    reason = "invokes all ~204 non-va_list JNINativeInterface slots with null JNIEnv*"
)]
unsafe fn exercise_null_env_checked_table(fns: &JniNativeInterface) {
    let n: *mut JNIEnv = null_mut();
    // SAFETY: Every JNI entry point validates `env_ref(env)` and returns a safe sentinel for null.
    unsafe {
        assert_eq!((fns.get_version)(n), 0);
        assert!((fns.define_class)(n, null_mut(), null_mut(), null_mut(), 0).is_null());
        assert!((fns.find_class)(n, null_mut()).is_null());
        assert!((fns.from_reflected_method)(n, null_mut()).is_null());
        assert!((fns.from_reflected_field)(n, null_mut()).is_null());
        assert!((fns.to_reflected_method)(n, null_mut(), null_mut(), JNI_FALSE).is_null());
        assert!((fns.get_superclass)(n, null_mut()).is_null());
        assert_eq!(
            (fns.is_assignable_from)(n, null_mut(), null_mut()),
            JNI_FALSE
        );
        assert!((fns.to_reflected_field)(n, null_mut(), null_mut(), JNI_FALSE).is_null());
        assert_eq!((fns.throw)(n, null_mut()), JNI_ERR);
        assert_eq!((fns.throw_new)(n, null_mut(), null_mut()), JNI_ERR);
        assert!((fns.exception_occurred)(n).is_null());
        (fns.exception_describe)(n);
        (fns.exception_clear)(n);
        assert_eq!((fns.push_local_frame)(n, 4), JNI_ERR);
        assert!((fns.pop_local_frame)(n, null_mut()).is_null());
        assert!((fns.new_global_ref)(n, null_mut()).is_null());
        (fns.delete_global_ref)(n, null_mut());
        (fns.delete_local_ref)(n, null_mut());
        assert_eq!((fns.is_same_object)(n, null_mut(), null_mut()), JNI_FALSE);
        assert!((fns.new_local_ref)(n, null_mut()).is_null());
        assert_eq!((fns.ensure_local_capacity)(n, 4), JNI_ERR);
        assert!((fns.alloc_object)(n, null_mut()).is_null());
        assert!((fns.new_object)(n, null_mut(), null_mut()).is_null());
        assert!((fns.new_object_a)(n, null_mut(), null_mut(), null_mut()).is_null());
        assert!((fns.get_object_class)(n, null_mut()).is_null());
        assert_eq!((fns.is_instance_of)(n, null_mut(), null_mut()), JNI_FALSE);
        assert!((fns.get_method_id)(n, null_mut(), null_mut(), null_mut()).is_null());
        assert!((fns.call_object_method)(n, null_mut(), null_mut()).is_null());
        assert!((fns.call_object_method_a)(n, null_mut(), null_mut(), null_mut()).is_null());
        assert_eq!((fns.call_boolean_method)(n, null_mut(), null_mut()), 0);
        assert_eq!(
            (fns.call_boolean_method_a)(n, null_mut(), null_mut(), null_mut()),
            0
        );
        assert_eq!((fns.call_byte_method)(n, null_mut(), null_mut()), 0);
        assert_eq!(
            (fns.call_byte_method_a)(n, null_mut(), null_mut(), null_mut()),
            0
        );
        assert_eq!((fns.call_char_method)(n, null_mut(), null_mut()), 0);
        assert_eq!(
            (fns.call_char_method_a)(n, null_mut(), null_mut(), null_mut()),
            0
        );
        assert_eq!((fns.call_short_method)(n, null_mut(), null_mut()), 0);
        assert_eq!(
            (fns.call_short_method_a)(n, null_mut(), null_mut(), null_mut()),
            0
        );
        assert_eq!((fns.call_int_method)(n, null_mut(), null_mut()), 0);
        assert_eq!(
            (fns.call_int_method_a)(n, null_mut(), null_mut(), null_mut()),
            0
        );
        assert_eq!((fns.call_long_method)(n, null_mut(), null_mut()), 0);
        assert_eq!(
            (fns.call_long_method_a)(n, null_mut(), null_mut(), null_mut()),
            0
        );
        assert_eq!(
            (fns.call_float_method)(n, null_mut(), null_mut()).to_bits(),
            0
        );
        assert_eq!(
            (fns.call_float_method_a)(n, null_mut(), null_mut(), null_mut()).to_bits(),
            0
        );
        assert_eq!(
            (fns.call_double_method)(n, null_mut(), null_mut()).to_bits(),
            0
        );
        assert_eq!(
            (fns.call_double_method_a)(n, null_mut(), null_mut(), null_mut()).to_bits(),
            0
        );
        (fns.call_void_method)(n, null_mut(), null_mut());
        (fns.call_void_method_a)(n, null_mut(), null_mut(), null_mut());
        assert!(
            (fns.call_nonvirtual_object_method)(n, null_mut(), null_mut(), null_mut()).is_null()
        );
        assert!(
            (fns.call_nonvirtual_object_method_a)(
                n,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut()
            )
            .is_null()
        );
        assert_eq!(
            (fns.call_nonvirtual_boolean_method)(n, null_mut(), null_mut(), null_mut()),
            0
        );
        assert_eq!(
            (fns.call_nonvirtual_boolean_method_a)(
                n,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut()
            ),
            0
        );
        assert_eq!(
            (fns.call_nonvirtual_byte_method)(n, null_mut(), null_mut(), null_mut()),
            0
        );
        assert_eq!(
            (fns.call_nonvirtual_byte_method_a)(n, null_mut(), null_mut(), null_mut(), null_mut()),
            0
        );
        assert_eq!(
            (fns.call_nonvirtual_char_method)(n, null_mut(), null_mut(), null_mut()),
            0
        );
        assert_eq!(
            (fns.call_nonvirtual_char_method_a)(n, null_mut(), null_mut(), null_mut(), null_mut()),
            0
        );
        assert_eq!(
            (fns.call_nonvirtual_short_method)(n, null_mut(), null_mut(), null_mut()),
            0
        );
        assert_eq!(
            (fns.call_nonvirtual_short_method_a)(n, null_mut(), null_mut(), null_mut(), null_mut()),
            0
        );
        assert_eq!(
            (fns.call_nonvirtual_int_method)(n, null_mut(), null_mut(), null_mut()),
            0
        );
        assert_eq!(
            (fns.call_nonvirtual_int_method_a)(n, null_mut(), null_mut(), null_mut(), null_mut()),
            0
        );
        assert_eq!(
            (fns.call_nonvirtual_long_method)(n, null_mut(), null_mut(), null_mut()),
            0
        );
        assert_eq!(
            (fns.call_nonvirtual_long_method_a)(n, null_mut(), null_mut(), null_mut(), null_mut()),
            0
        );
        assert_eq!(
            (fns.call_nonvirtual_float_method)(n, null_mut(), null_mut(), null_mut()).to_bits(),
            0
        );
        assert_eq!(
            (fns.call_nonvirtual_float_method_a)(n, null_mut(), null_mut(), null_mut(), null_mut())
                .to_bits(),
            0
        );
        assert_eq!(
            (fns.call_nonvirtual_double_method)(n, null_mut(), null_mut(), null_mut()).to_bits(),
            0
        );
        assert_eq!(
            (fns.call_nonvirtual_double_method_a)(
                n,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut()
            )
            .to_bits(),
            0
        );
        (fns.call_nonvirtual_void_method)(n, null_mut(), null_mut(), null_mut());
        (fns.call_nonvirtual_void_method_a)(n, null_mut(), null_mut(), null_mut(), null_mut());
        assert!((fns.get_field_id)(n, null_mut(), null_mut(), null_mut()).is_null());
        assert!((fns.get_object_field)(n, null_mut(), null_mut()).is_null());
        assert_eq!((fns.get_boolean_field)(n, null_mut(), null_mut()), 0);
        assert_eq!((fns.get_byte_field)(n, null_mut(), null_mut()), 0);
        assert_eq!((fns.get_char_field)(n, null_mut(), null_mut()), 0);
        assert_eq!((fns.get_short_field)(n, null_mut(), null_mut()), 0);
        assert_eq!((fns.get_int_field)(n, null_mut(), null_mut()), 0);
        assert_eq!((fns.get_long_field)(n, null_mut(), null_mut()), 0);
        assert_eq!(
            (fns.get_float_field)(n, null_mut(), null_mut()).to_bits(),
            0
        );
        assert_eq!(
            (fns.get_double_field)(n, null_mut(), null_mut()).to_bits(),
            0
        );
        (fns.set_object_field)(n, null_mut(), null_mut(), null_mut());
        (fns.set_boolean_field)(n, null_mut(), null_mut(), 0);
        (fns.set_byte_field)(n, null_mut(), null_mut(), 0);
        (fns.set_char_field)(n, null_mut(), null_mut(), 0);
        (fns.set_short_field)(n, null_mut(), null_mut(), 0);
        (fns.set_int_field)(n, null_mut(), null_mut(), 0);
        (fns.set_long_field)(n, null_mut(), null_mut(), 0);
        (fns.set_float_field)(n, null_mut(), null_mut(), 0.0);
        (fns.set_double_field)(n, null_mut(), null_mut(), 0.0);
        assert!((fns.get_static_method_id)(n, null_mut(), null_mut(), null_mut()).is_null());
        assert!((fns.call_static_object_method)(n, null_mut(), null_mut()).is_null());
        assert!((fns.call_static_object_method_a)(n, null_mut(), null_mut(), null_mut()).is_null());
        assert_eq!(
            (fns.call_static_boolean_method)(n, null_mut(), null_mut()),
            0
        );
        assert_eq!(
            (fns.call_static_boolean_method_a)(n, null_mut(), null_mut(), null_mut()),
            0
        );
        assert_eq!((fns.call_static_byte_method)(n, null_mut(), null_mut()), 0);
        assert_eq!(
            (fns.call_static_byte_method_a)(n, null_mut(), null_mut(), null_mut()),
            0
        );
        assert_eq!((fns.call_static_char_method)(n, null_mut(), null_mut()), 0);
        assert_eq!(
            (fns.call_static_char_method_a)(n, null_mut(), null_mut(), null_mut()),
            0
        );
        assert_eq!((fns.call_static_short_method)(n, null_mut(), null_mut()), 0);
        assert_eq!(
            (fns.call_static_short_method_a)(n, null_mut(), null_mut(), null_mut()),
            0
        );
        assert_eq!((fns.call_static_int_method)(n, null_mut(), null_mut()), 0);
        assert_eq!(
            (fns.call_static_int_method_a)(n, null_mut(), null_mut(), null_mut()),
            0
        );
        assert_eq!((fns.call_static_long_method)(n, null_mut(), null_mut()), 0);
        assert_eq!(
            (fns.call_static_long_method_a)(n, null_mut(), null_mut(), null_mut()),
            0
        );
        assert_eq!(
            (fns.call_static_float_method)(n, null_mut(), null_mut()).to_bits(),
            0
        );
        assert_eq!(
            (fns.call_static_float_method_a)(n, null_mut(), null_mut(), null_mut()).to_bits(),
            0
        );
        assert_eq!(
            (fns.call_static_double_method)(n, null_mut(), null_mut()).to_bits(),
            0
        );
        assert_eq!(
            (fns.call_static_double_method_a)(n, null_mut(), null_mut(), null_mut()).to_bits(),
            0
        );
        (fns.call_static_void_method)(n, null_mut(), null_mut());
        (fns.call_static_void_method_a)(n, null_mut(), null_mut(), null_mut());
        assert!((fns.get_static_field_id)(n, null_mut(), null_mut(), null_mut()).is_null());
        assert!((fns.get_static_object_field)(n, null_mut(), null_mut()).is_null());
        assert_eq!((fns.get_static_boolean_field)(n, null_mut(), null_mut()), 0);
        assert_eq!((fns.get_static_byte_field)(n, null_mut(), null_mut()), 0);
        assert_eq!((fns.get_static_char_field)(n, null_mut(), null_mut()), 0);
        assert_eq!((fns.get_static_short_field)(n, null_mut(), null_mut()), 0);
        assert_eq!((fns.get_static_int_field)(n, null_mut(), null_mut()), 0);
        assert_eq!((fns.get_static_long_field)(n, null_mut(), null_mut()), 0);
        assert_eq!(
            (fns.get_static_float_field)(n, null_mut(), null_mut()).to_bits(),
            0
        );
        assert_eq!(
            (fns.get_static_double_field)(n, null_mut(), null_mut()).to_bits(),
            0
        );
        (fns.set_static_object_field)(n, null_mut(), null_mut(), null_mut());
        (fns.set_static_boolean_field)(n, null_mut(), null_mut(), 0);
        (fns.set_static_byte_field)(n, null_mut(), null_mut(), 0);
        (fns.set_static_char_field)(n, null_mut(), null_mut(), 0);
        (fns.set_static_short_field)(n, null_mut(), null_mut(), 0);
        (fns.set_static_int_field)(n, null_mut(), null_mut(), 0);
        (fns.set_static_long_field)(n, null_mut(), null_mut(), 0);
        (fns.set_static_float_field)(n, null_mut(), null_mut(), 0.0);
        (fns.set_static_double_field)(n, null_mut(), null_mut(), 0.0);
        assert!((fns.new_string)(n, null_mut(), 0).is_null());
        assert_eq!((fns.get_string_length)(n, null_mut()), 0);
        assert!((fns.get_string_chars)(n, null_mut(), null_mut()).is_null());
        (fns.release_string_chars)(n, null_mut(), null_mut());
        assert!((fns.new_string_utf)(n, null_mut()).is_null());
        assert_eq!((fns.get_string_utf_length)(n, null_mut()), 0);
        assert!((fns.get_string_utf_chars)(n, null_mut(), null_mut()).is_null());
        (fns.release_string_utf_chars)(n, null_mut(), null_mut());
        assert_eq!((fns.get_array_length)(n, null_mut()), 0);
        assert!((fns.new_object_array)(n, 0, null_mut(), null_mut()).is_null());
        assert!((fns.get_object_array_element)(n, null_mut(), 0).is_null());
        (fns.set_object_array_element)(n, null_mut(), 0, null_mut());
        assert!((fns.new_boolean_array)(n, 0).is_null());
        assert!((fns.new_byte_array)(n, 0).is_null());
        assert!((fns.new_char_array)(n, 0).is_null());
        assert!((fns.new_short_array)(n, 0).is_null());
        assert!((fns.new_int_array)(n, 0).is_null());
        assert!((fns.new_long_array)(n, 0).is_null());
        assert!((fns.new_float_array)(n, 0).is_null());
        assert!((fns.new_double_array)(n, 0).is_null());
        assert!((fns.get_boolean_array_elements)(n, null_mut(), null_mut()).is_null());
        assert!((fns.get_byte_array_elements)(n, null_mut(), null_mut()).is_null());
        assert!((fns.get_char_array_elements)(n, null_mut(), null_mut()).is_null());
        assert!((fns.get_short_array_elements)(n, null_mut(), null_mut()).is_null());
        assert!((fns.get_int_array_elements)(n, null_mut(), null_mut()).is_null());
        assert!((fns.get_long_array_elements)(n, null_mut(), null_mut()).is_null());
        assert!((fns.get_float_array_elements)(n, null_mut(), null_mut()).is_null());
        assert!((fns.get_double_array_elements)(n, null_mut(), null_mut()).is_null());
        (fns.release_boolean_array_elements)(n, null_mut(), null_mut(), 0);
        (fns.release_byte_array_elements)(n, null_mut(), null_mut(), 0);
        (fns.release_char_array_elements)(n, null_mut(), null_mut(), 0);
        (fns.release_short_array_elements)(n, null_mut(), null_mut(), 0);
        (fns.release_int_array_elements)(n, null_mut(), null_mut(), 0);
        (fns.release_long_array_elements)(n, null_mut(), null_mut(), 0);
        (fns.release_float_array_elements)(n, null_mut(), null_mut(), 0);
        (fns.release_double_array_elements)(n, null_mut(), null_mut(), 0);
        (fns.get_boolean_array_region)(n, null_mut(), 0, 0, null_mut());
        (fns.get_byte_array_region)(n, null_mut(), 0, 0, null_mut());
        (fns.get_char_array_region)(n, null_mut(), 0, 0, null_mut());
        (fns.get_short_array_region)(n, null_mut(), 0, 0, null_mut());
        (fns.get_int_array_region)(n, null_mut(), 0, 0, null_mut());
        (fns.get_long_array_region)(n, null_mut(), 0, 0, null_mut());
        (fns.get_float_array_region)(n, null_mut(), 0, 0, null_mut());
        (fns.get_double_array_region)(n, null_mut(), 0, 0, null_mut());
        (fns.set_boolean_array_region)(n, null_mut(), 0, 0, null_mut());
        (fns.set_byte_array_region)(n, null_mut(), 0, 0, null_mut());
        (fns.set_char_array_region)(n, null_mut(), 0, 0, null_mut());
        (fns.set_short_array_region)(n, null_mut(), 0, 0, null_mut());
        (fns.set_int_array_region)(n, null_mut(), 0, 0, null_mut());
        (fns.set_long_array_region)(n, null_mut(), 0, 0, null_mut());
        (fns.set_float_array_region)(n, null_mut(), 0, 0, null_mut());
        (fns.set_double_array_region)(n, null_mut(), 0, 0, null_mut());
        assert_eq!(
            (fns.register_natives)(n, null_mut(), null_mut(), 0),
            JNI_ERR
        );
        assert_eq!((fns.unregister_natives)(n, null_mut()), JNI_ERR);
        assert_eq!((fns.monitor_enter)(n, null_mut()), JNI_ERR);
        assert_eq!((fns.monitor_exit)(n, null_mut()), JNI_ERR);
        assert_eq!((fns.get_java_vm)(n, null_mut()), JNI_ERR);
        (fns.get_string_region)(n, null_mut(), 0, 0, null_mut());
        (fns.get_string_utf_region)(n, null_mut(), 0, 0, null_mut());
        assert!((fns.get_primitive_array_critical)(n, null_mut(), null_mut()).is_null());
        (fns.release_primitive_array_critical)(n, null_mut(), null_mut(), 0);
        assert!((fns.get_string_critical)(n, null_mut(), null_mut()).is_null());
        (fns.release_string_critical)(n, null_mut(), null_mut());
        assert!((fns.new_weak_global_ref)(n, null_mut()).is_null());
        (fns.delete_weak_global_ref)(n, null_mut());
        assert_eq!((fns.exception_check)(n), JNI_FALSE);
        assert!((fns.new_direct_byte_buffer)(n, null_mut(), 0).is_null());
        assert!((fns.get_direct_buffer_address)(n, null_mut()).is_null());
        assert_eq!((fns.get_direct_buffer_capacity)(n, null_mut()), -1);
        assert_eq!(
            (fns.get_object_ref_type)(n, null_mut()),
            JObjectRefType::Invalid
        );
        assert!((fns.get_module)(n, null_mut()).is_null());
        assert_eq!((fns.is_virtual_thread)(n, null_mut()), JNI_FALSE);
        assert_eq!((fns.get_string_utf_length_as_long)(n, null_mut()), 0);
        // Also cover non-null `is_same_object` null-env path.
        let dummy = std::ptr::without_provenance_mut::<c_void>(0x10);
        assert_eq!((fns.is_same_object)(n, dummy, null_mut()), JNI_FALSE);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[expect(
    clippy::too_many_lines,
    clippy::similar_names,
    reason = "exercises all 235 checked JNIEnv wrappers and error branches in one VM"
)]
async fn check_jni_exercises_full_checked_dispatch_table_and_error_paths() -> Result<()> {
    // 1. Discover `javac` from a bootstrap VM home, then compile fixture classes.
    let probe_vm = VM::new(ConfigurationBuilder::default().build()?).await?;
    let java_home = probe_vm.java_home().clone();
    let java_version = probe_vm.java_version().to_string();
    drop(probe_vm);

    // Exercise `create_java_vm` option parsing (`ristretto.java.home` + `ristretto.java.version`)
    // and creation inside an active multi-thread Tokio runtime.
    {
        let home_opt_s = CString::new(format!("-Dristretto.java.home={}", java_home.display()))
            .expect("cstring");
        let ver_opt_s =
            CString::new(format!("-Dristretto.java.version={java_version}")).expect("cstring");
        let mut both_opts = [
            JavaVmOption {
                option_string: home_opt_s.as_ptr().cast_mut(),
                extra_info: null_mut(),
            },
            JavaVmOption {
                option_string: ver_opt_s.as_ptr().cast_mut(),
                extra_info: null_mut(),
            },
        ];
        let mut both_args = JavaVmInitArgs {
            version: JNI_VERSION_21,
            n_options: 2,
            options: both_opts.as_mut_ptr(),
            ignore_unrecognized: JNI_TRUE,
        };
        let mut tmp_vm: *mut JavaVM = null_mut();
        let mut tmp_env: *mut c_void = null_mut();
        // SAFETY: Valid `JavaVmInitArgs` backed by live `CString` options.
        unsafe {
            assert_eq!(
                create_java_vm(
                    &raw mut tmp_vm,
                    &raw mut tmp_env,
                    (&raw mut both_args).cast::<c_void>()
                ),
                JNI_ERR
            );
            let mut home_only = JavaVmInitArgs {
                version: JNI_VERSION_21,
                n_options: 1,
                options: both_opts.as_mut_ptr(),
                ignore_unrecognized: JNI_TRUE,
            };
            assert_eq!(
                create_java_vm(
                    &raw mut tmp_vm,
                    &raw mut tmp_env,
                    (&raw mut home_only).cast::<c_void>()
                ),
                JNI_OK
            );
            let inv = &*(*tmp_vm);
            assert_eq!((inv.destroy_java_vm)(tmp_vm), JNI_OK);
        }
    }

    let temp = tempfile::tempdir()?;
    let fixture_src = r#"
public class JniFixtureBase {
    public String objField = "base";
    public boolean zField = true;
    public byte bField = 1;
    public char cField = 'A';
    public short sField = 2;
    public int iField = 3;
    public long jField = 4L;
    public float fField = 1.5f;
    public double dField = 2.5;

    public static String sObjField = "sbase";
    public static boolean sZField = false;
    public static byte sBField = 10;
    public static char sCField = 'Z';
    public static short sSField = 20;
    public static int sIField = 30;
    public static long sJField = 40L;
    public static float sFField = 3.5f;
    public static double sDField = 4.5;

    public JniFixtureBase() {}
    public JniFixtureBase(int seed) { this.iField = seed; }
    public JniFixtureBase(String fail) { throw new IllegalArgumentException(fail); }
    private int mPriv(int x) { return x + 77; }
    public int mNoArg() { return 5; }

    public Object mObj(int x) { return "base:" + x; }
    public boolean mZ(int x) { return x > 0; }
    public byte mB(int x) { return (byte) x; }
    public char mC(int x) { return (char) ('A' + x); }
    public short mS(int x) { return (short) (x + 1); }
    public int mI(int x) { return x + 10; }
    public long mJ(int x) { return x + 100L; }
    public float mF(int x) { return x + 0.5f; }
    public double mD(int x) { return x + 0.25; }
    public void mV(int x) { this.iField = x; }

    public static Object smObj(int x) { return "s:" + x; }
    public static boolean smZ(int x) { return x > 0; }
    public static byte smB(int x) { return (byte) x; }
    public static char smC(int x) { return (char) ('A' + x); }
    public static short smS(int x) { return (short) (x + 2); }
    public static int smI(int x) { return x + 20; }
    public static long smJ(int x) { return x + 200L; }
    public static float smF(int x) { return x + 1.5f; }
    public static double smD(int x) { return x + 1.25; }
    public static void smV(int x) { sIField = x; }

    public int mThrow() { throw new IllegalStateException("boom"); }
}
"#;
    let sub_src = "
public class JniFixtureSub extends JniFixtureBase {
    public JniFixtureSub() { super(); }
    public JniFixtureSub(int seed) { super(seed); }
    @Override public int mI(int x) { return x + 1000; }
    public native int nativeAdd(int a, int b);
    public static void loadLib(String path) { System.load(path); }
    public static native int runVaListChecked(
        Class<?> baseCls,
        Class<?> subCls,
        Object inst,
        String dummy
    );
}
";
    let extra_src = "
public class JniFixtureExtra implements java.io.Serializable {
    public int value = 77;
}
";
    std::fs::write(temp.path().join("JniFixtureBase.java"), fixture_src)?;
    std::fs::write(temp.path().join("JniFixtureSub.java"), sub_src)?;
    std::fs::write(temp.path().join("JniFixtureExtra.java"), extra_src)?;

    let javac_name = if cfg!(target_os = "windows") {
        "javac.exe"
    } else {
        "javac"
    };
    let javac_path = java_home.join("bin").join(javac_name);
    let javac_out = Command::new(&javac_path)
        .arg("-d")
        .arg(temp.path())
        .arg(temp.path().join("JniFixtureBase.java"))
        .arg(temp.path().join("JniFixtureSub.java"))
        .arg(temp.path().join("JniFixtureExtra.java"))
        .output()?;
    assert!(
        javac_out.status.success(),
        "javac failed: {}",
        String::from_utf8_lossy(&javac_out.stderr)
    );
    let extra_bytes = std::fs::read(temp.path().join("JniFixtureExtra.class"))?;
    // Remove JniFixtureExtra.class from disk so DefineClass defines it cleanly.
    std::fs::remove_file(temp.path().join("JniFixtureExtra.class"))?;

    // Optional C helper for `*V` (`va_list`) checked wrappers + `JNI_OnLoad` / `JNI_OnUnload`.
    let cc_ok = !cfg!(target_os = "windows")
        && Command::new("cc")
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
    let include_dir = java_home.join("include");
    let platform_include = if cfg!(target_os = "macos") {
        include_dir.join("darwin")
    } else {
        include_dir.join("linux")
    };
    let unload_marker = temp.path().join("on_unload.txt");
    let helper_so = if cc_ok && include_dir.join("jni.h").is_file() {
        let so_ext = if cfg!(target_os = "macos") {
            "dylib"
        } else {
            "so"
        };
        let c_path = temp.path().join("jni_va_helper.c");
        let so_path = temp.path().join(format!("libjni_va_helper.{so_ext}"));
        let c_src = format!(
            r#"
#include <jni.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

static int call_new_obj_v(JNIEnv *env, jclass cls, jmethodID ctor, ...) {{
    va_list ap;
    va_start(ap, ctor);
    jobject o = (*env)->NewObjectV(env, cls, ctor, ap);
    va_end(ap);
    return o != NULL ? 1 : 0;
}}

static int call_inst_v(JNIEnv *env, jobject obj, jclass base, jmethodID m[10], ...) {{
    int sum = 0;
    va_list ap;
    va_start(ap, m);
    va_list a1; va_copy(a1, ap); jobject r0 = (*env)->CallObjectMethodV(env, obj, m[0], a1); va_end(a1); sum += (r0 != NULL);
    va_list a2; va_copy(a2, ap); sum += (*env)->CallBooleanMethodV(env, obj, m[1], a2); va_end(a2);
    va_list a3; va_copy(a3, ap); sum += (*env)->CallByteMethodV(env, obj, m[2], a3); va_end(a3);
    va_list a4; va_copy(a4, ap); sum += (*env)->CallCharMethodV(env, obj, m[3], a4) > 0; va_end(a4);
    va_list a5; va_copy(a5, ap); sum += (*env)->CallShortMethodV(env, obj, m[4], a5); va_end(a5);
    va_list a6; va_copy(a6, ap); sum += (*env)->CallIntMethodV(env, obj, m[5], a6); va_end(a6);
    va_list a7; va_copy(a7, ap); sum += (int)(*env)->CallLongMethodV(env, obj, m[6], a7); va_end(a7);
    va_list a8; va_copy(a8, ap); sum += (int)(*env)->CallFloatMethodV(env, obj, m[7], a8); va_end(a8);
    va_list a9; va_copy(a9, ap); sum += (int)(*env)->CallDoubleMethodV(env, obj, m[8], a9); va_end(a9);
    va_list a10; va_copy(a10, ap); (*env)->CallVoidMethodV(env, obj, m[9], a10); va_end(a10);

    va_list n1; va_copy(n1, ap); jobject nr0 = (*env)->CallNonvirtualObjectMethodV(env, obj, base, m[0], n1); va_end(n1); sum += (nr0 != NULL);
    va_list n2; va_copy(n2, ap); sum += (*env)->CallNonvirtualBooleanMethodV(env, obj, base, m[1], n2); va_end(n2);
    va_list n3; va_copy(n3, ap); sum += (*env)->CallNonvirtualByteMethodV(env, obj, base, m[2], n3); va_end(n3);
    va_list n4; va_copy(n4, ap); sum += (*env)->CallNonvirtualCharMethodV(env, obj, base, m[3], n4) > 0; va_end(n4);
    va_list n5; va_copy(n5, ap); sum += (*env)->CallNonvirtualShortMethodV(env, obj, base, m[4], n5); va_end(n5);
    va_list n6; va_copy(n6, ap); sum += (*env)->CallNonvirtualIntMethodV(env, obj, base, m[5], n6); va_end(n6);
    va_list n7; va_copy(n7, ap); sum += (int)(*env)->CallNonvirtualLongMethodV(env, obj, base, m[6], n7); va_end(n7);
    va_list n8; va_copy(n8, ap); sum += (int)(*env)->CallNonvirtualFloatMethodV(env, obj, base, m[7], n8); va_end(n8);
    va_list n9; va_copy(n9, ap); sum += (int)(*env)->CallNonvirtualDoubleMethodV(env, obj, base, m[8], n9); va_end(n9);
    va_list n10; va_copy(n10, ap); (*env)->CallNonvirtualVoidMethodV(env, obj, base, m[9], n10); va_end(n10);
    va_end(ap);
    return sum;
}}

static int call_static_v(JNIEnv *env, jclass base, jmethodID sm[10], ...) {{
    int sum = 0;
    va_list ap;
    va_start(ap, sm);
    va_list s1; va_copy(s1, ap); jobject r0 = (*env)->CallStaticObjectMethodV(env, base, sm[0], s1); va_end(s1); sum += (r0 != NULL);
    va_list s2; va_copy(s2, ap); sum += (*env)->CallStaticBooleanMethodV(env, base, sm[1], s2); va_end(s2);
    va_list s3; va_copy(s3, ap); sum += (*env)->CallStaticByteMethodV(env, base, sm[2], s3); va_end(s3);
    va_list s4; va_copy(s4, ap); sum += (*env)->CallStaticCharMethodV(env, base, sm[3], s4) > 0; va_end(s4);
    va_list s5; va_copy(s5, ap); sum += (*env)->CallStaticShortMethodV(env, base, sm[4], s5); va_end(s5);
    va_list s6; va_copy(s6, ap); sum += (*env)->CallStaticIntMethodV(env, base, sm[5], s6); va_end(s6);
    va_list s7; va_copy(s7, ap); sum += (int)(*env)->CallStaticLongMethodV(env, base, sm[6], s7); va_end(s7);
    va_list s8; va_copy(s8, ap); sum += (int)(*env)->CallStaticFloatMethodV(env, base, sm[7], s8); va_end(s8);
    va_list s9; va_copy(s9, ap); sum += (int)(*env)->CallStaticDoubleMethodV(env, base, sm[8], s9); va_end(s9);
    va_list s10; va_copy(s10, ap); (*env)->CallStaticVoidMethodV(env, base, sm[9], s10); va_end(s10);
    va_end(ap);
    return sum;
}}

JNIEXPORT jint JNICALL JNI_OnLoad(JavaVM *vm, void *reserved) {{
    (void)vm; (void)reserved;
    return JNI_VERSION_1_8;
}}

JNIEXPORT void JNICALL JNI_OnUnload(JavaVM *vm, void *reserved) {{
    (void)vm; (void)reserved;
    FILE *f = fopen("{marker}", "w");
    if (f) {{ fputs("unloaded", f); fclose(f); }}
}}

JNIEXPORT jint JNICALL Java_JniFixtureSub_runVaListChecked(
    JNIEnv *env, jclass this_cls, jclass base, jclass sub, jobject inst, jstring dummy
) {{
    (void)this_cls; (void)dummy;
    jmethodID ctor = (*env)->GetMethodID(env, sub, "<init>", "(I)V");
    jmethodID m[10] = {{
        (*env)->GetMethodID(env, base, "mObj", "(I)Ljava/lang/Object;"),
        (*env)->GetMethodID(env, base, "mZ", "(I)Z"),
        (*env)->GetMethodID(env, base, "mB", "(I)B"),
        (*env)->GetMethodID(env, base, "mC", "(I)C"),
        (*env)->GetMethodID(env, base, "mS", "(I)S"),
        (*env)->GetMethodID(env, base, "mI", "(I)I"),
        (*env)->GetMethodID(env, base, "mJ", "(I)J"),
        (*env)->GetMethodID(env, base, "mF", "(I)F"),
        (*env)->GetMethodID(env, base, "mD", "(I)D"),
        (*env)->GetMethodID(env, base, "mV", "(I)V"),
    }};
    jmethodID sm[10] = {{
        (*env)->GetStaticMethodID(env, base, "smObj", "(I)Ljava/lang/Object;"),
        (*env)->GetStaticMethodID(env, base, "smZ", "(I)Z"),
        (*env)->GetStaticMethodID(env, base, "smB", "(I)B"),
        (*env)->GetStaticMethodID(env, base, "smC", "(I)C"),
        (*env)->GetStaticMethodID(env, base, "smS", "(I)S"),
        (*env)->GetStaticMethodID(env, base, "smI", "(I)I"),
        (*env)->GetStaticMethodID(env, base, "smJ", "(I)J"),
        (*env)->GetStaticMethodID(env, base, "smF", "(I)F"),
        (*env)->GetStaticMethodID(env, base, "smD", "(I)D"),
        (*env)->GetStaticMethodID(env, base, "smV", "(I)V"),
    }};
    int total = 0;
    total += call_new_obj_v(env, sub, ctor, (jint)9);
    total += call_inst_v(env, inst, base, m, (jint)2);
    total += call_static_v(env, base, sm, (jint)3);
    // Also exercise null NewObjectV path + null-env paths for all 31 `*V` slots.
    total += call_new_obj_v(env, sub, NULL, (jint)1);
    (*env)->ExceptionClear(env);
    {{
        const struct JNINativeInterface_ *tbl = *env;
        va_list empty;
        memset(&empty, 0, sizeof(empty));
        (void)tbl->NewObjectV(NULL, sub, ctor, empty);
        (void)tbl->CallObjectMethodV(NULL, inst, m[0], empty);
        (void)tbl->CallBooleanMethodV(NULL, inst, m[1], empty);
        (void)tbl->CallByteMethodV(NULL, inst, m[2], empty);
        (void)tbl->CallCharMethodV(NULL, inst, m[3], empty);
        (void)tbl->CallShortMethodV(NULL, inst, m[4], empty);
        (void)tbl->CallIntMethodV(NULL, inst, m[5], empty);
        (void)tbl->CallLongMethodV(NULL, inst, m[6], empty);
        (void)tbl->CallFloatMethodV(NULL, inst, m[7], empty);
        (void)tbl->CallDoubleMethodV(NULL, inst, m[8], empty);
        tbl->CallVoidMethodV(NULL, inst, m[9], empty);
        (void)tbl->CallNonvirtualObjectMethodV(NULL, inst, base, m[0], empty);
        (void)tbl->CallNonvirtualBooleanMethodV(NULL, inst, base, m[1], empty);
        (void)tbl->CallNonvirtualByteMethodV(NULL, inst, base, m[2], empty);
        (void)tbl->CallNonvirtualCharMethodV(NULL, inst, base, m[3], empty);
        (void)tbl->CallNonvirtualShortMethodV(NULL, inst, base, m[4], empty);
        (void)tbl->CallNonvirtualIntMethodV(NULL, inst, base, m[5], empty);
        (void)tbl->CallNonvirtualLongMethodV(NULL, inst, base, m[6], empty);
        (void)tbl->CallNonvirtualFloatMethodV(NULL, inst, base, m[7], empty);
        (void)tbl->CallNonvirtualDoubleMethodV(NULL, inst, base, m[8], empty);
        tbl->CallNonvirtualVoidMethodV(NULL, inst, base, m[9], empty);
        (void)tbl->CallStaticObjectMethodV(NULL, base, sm[0], empty);
        (void)tbl->CallStaticBooleanMethodV(NULL, base, sm[1], empty);
        (void)tbl->CallStaticByteMethodV(NULL, base, sm[2], empty);
        (void)tbl->CallStaticCharMethodV(NULL, base, sm[3], empty);
        (void)tbl->CallStaticShortMethodV(NULL, base, sm[4], empty);
        (void)tbl->CallStaticIntMethodV(NULL, base, sm[5], empty);
        (void)tbl->CallStaticLongMethodV(NULL, base, sm[6], empty);
        (void)tbl->CallStaticFloatMethodV(NULL, base, sm[7], empty);
        (void)tbl->CallStaticDoubleMethodV(NULL, base, sm[8], empty);
        tbl->CallStaticVoidMethodV(NULL, base, sm[9], empty);
    }}
    return (jint)total;
}}
"#,
            marker = unload_marker.display()
        );
        std::fs::write(&c_path, c_src)?;
        let mut cmd = Command::new("cc");
        if cfg!(target_os = "macos") {
            cmd.arg("-dynamiclib");
        } else {
            cmd.arg("-shared");
        }
        let out = cmd
            .args(["-fPIC", "-O2"])
            .arg("-I")
            .arg(&include_dir)
            .arg("-I")
            .arg(&platform_include)
            .arg(&c_path)
            .arg("-o")
            .arg(&so_path)
            .output()?;
        assert!(
            out.status.success(),
            "cc failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        Some(so_path)
    } else {
        None
    };

    // 2. Start a `-Xcheck:jni` VM with the compiled fixture classes on the classpath.
    let stderr_buf = SharedBuffer::default();
    let config = ConfigurationBuilder::default()
        .class_path(ClassPath::from(&[temp.path()]))
        .check_jni(true)
        .add_runtime_argument("--enable-native-access=ALL-UNNAMED")
        .stderr(Arc::new(AsyncMutex::new(stderr_buf.clone())))
        .build()?;
    let vm = VM::new(config).await?;
    let vm_ptr = vm.java_vm_ptr();

    // Helper closure for CString construction.
    let cs = |s: &str| CString::new(s).expect("cstring");

    // SAFETY: `vm_ptr` is alive across the entire checked-table exercise.
    unsafe {
        let invoke = &*(*vm_ptr);
        let mut env_raw: *mut c_void = null_mut();
        assert_eq!(
            (invoke.attach_current_thread)(vm_ptr, &raw mut env_raw, null_mut()),
            JNI_OK
        );
        let env = env_raw.cast::<JNIEnv>();
        let fns = &*(*env);

        // --- Version, DefineClass, FindClass, Hierarchy, Module, IsVirtualThread ---
        assert!((fns.get_version)(env) >= JNI_VERSION_21);
        assert!((fns.find_class)(env, null_mut()).is_null());
        (fns.exception_clear)(env);
        let missing = cs("does/not/ExistClass");
        assert!((fns.find_class)(env, missing.as_ptr()).is_null());
        assert_eq!((fns.exception_check)(env), JNI_TRUE);
        (fns.exception_clear)(env);

        // DefineClass error paths + valid define.
        assert!((fns.define_class)(env, null_mut(), null_mut(), null_mut(), 0).is_null());
        (fns.exception_clear)(env);
        let bad_bytes: [i8; 4] = [1, 2, 3, 4];
        assert!((fns.define_class)(env, null_mut(), null_mut(), bad_bytes.as_ptr(), -1).is_null());
        (fns.exception_clear)(env);
        assert!((fns.define_class)(env, null_mut(), null_mut(), bad_bytes.as_ptr(), 4).is_null());
        (fns.exception_clear)(env);
        let wrong_name = cs("WrongClassName");
        let extra_len = jsize::try_from(extra_bytes.len()).expect("class len");
        assert!(
            (fns.define_class)(
                env,
                wrong_name.as_ptr(),
                null_mut(),
                extra_bytes.as_ptr().cast::<i8>(),
                extra_len,
            )
            .is_null()
        );
        (fns.exception_clear)(env);
        let extra_name = cs("JniFixtureExtra");
        let extra_cls = (fns.define_class)(
            env,
            extra_name.as_ptr(),
            null_mut(),
            extra_bytes.as_ptr().cast::<i8>(),
            extra_len,
        );
        assert!(!extra_cls.is_null());

        let base_cls = (fns.find_class)(env, cs("JniFixtureBase").as_ptr());
        let sub_cls = (fns.find_class)(env, cs("JniFixtureSub").as_ptr());
        let obj_cls = (fns.find_class)(env, cs("java/lang/Object").as_ptr());
        let str_cls = (fns.find_class)(env, cs("java/lang/String").as_ptr());
        let ser_cls = (fns.find_class)(env, cs("java/io/Serializable").as_ptr());
        assert!(!base_cls.is_null() && !sub_cls.is_null() && !obj_cls.is_null());

        assert!((fns.get_superclass)(env, null_mut()).is_null());
        assert!((fns.get_superclass)(env, obj_cls).is_null());
        assert!((fns.get_superclass)(env, ser_cls).is_null());
        let sup = (fns.get_superclass)(env, sub_cls);
        assert_eq!((fns.is_same_object)(env, sup, base_cls), JNI_TRUE);

        assert_eq!(
            (fns.is_assignable_from)(env, null_mut(), base_cls),
            JNI_FALSE
        );
        assert_eq!((fns.is_assignable_from)(env, sub_cls, base_cls), JNI_TRUE);
        assert_eq!((fns.is_assignable_from)(env, base_cls, sub_cls), JNI_FALSE);

        assert!((fns.get_module)(env, null_mut()).is_null());
        assert!(!(fns.get_module)(env, obj_cls).is_null());
        assert!(!(fns.get_module)(env, sub_cls).is_null());

        // --- Objects: AllocObject, NewObject, NewObjectA, GetObjectClass, IsInstanceOf ---
        assert!((fns.alloc_object)(env, null_mut()).is_null());
        assert!((fns.alloc_object)(env, ser_cls).is_null());
        (fns.exception_clear)(env);
        let alloc_obj = (fns.alloc_object)(env, sub_cls);
        assert!(!alloc_obj.is_null());

        let ctor_mid =
            (fns.get_method_id)(env, sub_cls, cs("<init>").as_ptr(), cs("(I)V").as_ptr());
        assert!(!ctor_mid.is_null());
        let obj1 = (fns.new_object)(env, sub_cls, ctor_mid, 7 as jint);
        assert!(!obj1.is_null());
        let ctor_arg = [JValue { i: 11 }];
        let obj2 = (fns.new_object_a)(env, sub_cls, ctor_mid, ctor_arg.as_ptr());
        assert!(!obj2.is_null());
        let bad_mid = null_mut();
        assert!((fns.new_object_a)(env, sub_cls, bad_mid, ctor_arg.as_ptr()).is_null());
        (fns.exception_clear)(env);

        assert!((fns.get_object_class)(env, null_mut()).is_null());
        assert_eq!(
            (fns.is_same_object)(env, (fns.get_object_class)(env, obj1), sub_cls),
            JNI_TRUE
        );
        assert_eq!((fns.is_instance_of)(env, null_mut(), base_cls), JNI_TRUE);
        assert_eq!((fns.is_instance_of)(env, obj1, null_mut()), JNI_FALSE);
        assert_eq!((fns.is_instance_of)(env, obj1, base_cls), JNI_TRUE);
        assert_eq!((fns.is_instance_of)(env, obj1, str_cls), JNI_FALSE);

        // IsVirtualThread: null, non-thread, platform thread, and virtual thread.
        assert_eq!((fns.is_virtual_thread)(env, null_mut()), JNI_FALSE);
        assert_eq!((fns.is_virtual_thread)(env, obj1), JNI_FALSE);
        let thread_cls = (fns.find_class)(env, cs("java/lang/Thread").as_ptr());
        let cur_t_mid = (fns.get_static_method_id)(
            env,
            thread_cls,
            cs("currentThread").as_ptr(),
            cs("()Ljava/lang/Thread;").as_ptr(),
        );
        let cur_t = (fns.call_static_object_method)(env, thread_cls, cur_t_mid);
        assert_eq!((fns.is_virtual_thread)(env, cur_t), JNI_FALSE);
        let of_virt_mid = (fns.get_static_method_id)(
            env,
            thread_cls,
            cs("ofVirtual").as_ptr(),
            cs("()Ljava/lang/Thread$Builder$OfVirtual;").as_ptr(),
        );
        if !of_virt_mid.is_null() {
            let builder = (fns.call_static_object_method)(env, thread_cls, of_virt_mid);
            let builder_cls = (fns.get_object_class)(env, builder);
            let unstarted_mid = (fns.get_method_id)(
                env,
                builder_cls,
                cs("unstarted").as_ptr(),
                cs("(Ljava/lang/Runnable;)Ljava/lang/Thread;").as_ptr(),
            );
            let vthread =
                (fns.call_object_method)(env, builder, unstarted_mid, null_mut::<c_void>());
            if !vthread.is_null() {
                assert_eq!((fns.is_virtual_thread)(env, vthread), JNI_TRUE);
            }
        }
        (fns.exception_clear)(env);

        // --- Instance, Nonvirtual, and Static Method calls (all 10 return types, variadic + A) ---
        assert!(
            (fns.get_method_id)(env, base_cls, cs("noSuch").as_ptr(), cs("()V").as_ptr()).is_null()
        );
        (fns.exception_clear)(env);
        assert!(
            (fns.get_static_method_id)(env, base_cls, cs("noSuch").as_ptr(), cs("()V").as_ptr())
                .is_null()
        );
        (fns.exception_clear)(env);

        let m_obj = (fns.get_method_id)(
            env,
            base_cls,
            cs("mObj").as_ptr(),
            cs("(I)Ljava/lang/Object;").as_ptr(),
        );
        let m_z = (fns.get_method_id)(env, base_cls, cs("mZ").as_ptr(), cs("(I)Z").as_ptr());
        let m_b = (fns.get_method_id)(env, base_cls, cs("mB").as_ptr(), cs("(I)B").as_ptr());
        let m_c = (fns.get_method_id)(env, base_cls, cs("mC").as_ptr(), cs("(I)C").as_ptr());
        let m_s = (fns.get_method_id)(env, base_cls, cs("mS").as_ptr(), cs("(I)S").as_ptr());
        let m_i = (fns.get_method_id)(env, base_cls, cs("mI").as_ptr(), cs("(I)I").as_ptr());
        let m_j = (fns.get_method_id)(env, base_cls, cs("mJ").as_ptr(), cs("(I)J").as_ptr());
        let m_f = (fns.get_method_id)(env, base_cls, cs("mF").as_ptr(), cs("(I)F").as_ptr());
        let m_d = (fns.get_method_id)(env, base_cls, cs("mD").as_ptr(), cs("(I)D").as_ptr());
        let m_v = (fns.get_method_id)(env, base_cls, cs("mV").as_ptr(), cs("(I)V").as_ptr());
        let m_throw = (fns.get_method_id)(env, base_cls, cs("mThrow").as_ptr(), cs("()I").as_ptr());

        let sm_obj = (fns.get_static_method_id)(
            env,
            base_cls,
            cs("smObj").as_ptr(),
            cs("(I)Ljava/lang/Object;").as_ptr(),
        );
        let sm_z =
            (fns.get_static_method_id)(env, base_cls, cs("smZ").as_ptr(), cs("(I)Z").as_ptr());
        let sm_b =
            (fns.get_static_method_id)(env, base_cls, cs("smB").as_ptr(), cs("(I)B").as_ptr());
        let sm_c =
            (fns.get_static_method_id)(env, base_cls, cs("smC").as_ptr(), cs("(I)C").as_ptr());
        let sm_s =
            (fns.get_static_method_id)(env, base_cls, cs("smS").as_ptr(), cs("(I)S").as_ptr());
        let sm_i =
            (fns.get_static_method_id)(env, base_cls, cs("smI").as_ptr(), cs("(I)I").as_ptr());
        let sm_j =
            (fns.get_static_method_id)(env, base_cls, cs("smJ").as_ptr(), cs("(I)J").as_ptr());
        let sm_f =
            (fns.get_static_method_id)(env, base_cls, cs("smF").as_ptr(), cs("(I)F").as_ptr());
        let sm_d =
            (fns.get_static_method_id)(env, base_cls, cs("smD").as_ptr(), cs("(I)D").as_ptr());
        let sm_v =
            (fns.get_static_method_id)(env, base_cls, cs("smV").as_ptr(), cs("(I)V").as_ptr());

        let arg3 = [JValue { i: 3 }];
        // Instance variadic + A
        assert!(!(fns.call_object_method)(env, obj1, m_obj, 3 as jint).is_null());
        assert!(!(fns.call_object_method_a)(env, obj1, m_obj, arg3.as_ptr()).is_null());
        assert_eq!(
            (fns.call_boolean_method)(env, obj1, m_z, 3 as jint),
            JNI_TRUE
        );
        assert_eq!(
            (fns.call_boolean_method_a)(env, obj1, m_z, arg3.as_ptr()),
            JNI_TRUE
        );
        assert_eq!((fns.call_byte_method)(env, obj1, m_b, 3 as jint), 3);
        assert_eq!((fns.call_byte_method_a)(env, obj1, m_b, arg3.as_ptr()), 3);
        assert_eq!(
            (fns.call_char_method)(env, obj1, m_c, 3 as jint),
            u16::from(b'D')
        );
        assert_eq!(
            (fns.call_char_method_a)(env, obj1, m_c, arg3.as_ptr()),
            u16::from(b'D')
        );
        assert_eq!((fns.call_short_method)(env, obj1, m_s, 3 as jint), 4);
        assert_eq!((fns.call_short_method_a)(env, obj1, m_s, arg3.as_ptr()), 4);
        assert_eq!((fns.call_int_method)(env, obj1, m_i, 3 as jint), 1003);
        assert_eq!((fns.call_int_method_a)(env, obj1, m_i, arg3.as_ptr()), 1003);
        assert_eq!((fns.call_long_method)(env, obj1, m_j, 3 as jint), 103);
        assert_eq!((fns.call_long_method_a)(env, obj1, m_j, arg3.as_ptr()), 103);
        assert!(((fns.call_float_method)(env, obj1, m_f, 3 as jint) - 3.5).abs() < 0.01);
        assert!(((fns.call_float_method_a)(env, obj1, m_f, arg3.as_ptr()) - 3.5).abs() < 0.01);
        assert!(((fns.call_double_method)(env, obj1, m_d, 3 as jint) - 3.25).abs() < 0.01);
        assert!(((fns.call_double_method_a)(env, obj1, m_d, arg3.as_ptr()) - 3.25).abs() < 0.01);
        (fns.call_void_method)(env, obj1, m_v, 99 as jint);
        (fns.call_void_method_a)(env, obj1, m_v, arg3.as_ptr());

        // Nonvirtual variadic + A
        assert!(
            !(fns.call_nonvirtual_object_method)(env, obj1, base_cls, m_obj, 3 as jint).is_null()
        );
        assert!(
            !(fns.call_nonvirtual_object_method_a)(env, obj1, base_cls, m_obj, arg3.as_ptr())
                .is_null()
        );
        assert_eq!(
            (fns.call_nonvirtual_boolean_method)(env, obj1, base_cls, m_z, 3 as jint),
            JNI_TRUE
        );
        assert_eq!(
            (fns.call_nonvirtual_boolean_method_a)(env, obj1, base_cls, m_z, arg3.as_ptr()),
            JNI_TRUE
        );
        assert_eq!(
            (fns.call_nonvirtual_byte_method)(env, obj1, base_cls, m_b, 3 as jint),
            3
        );
        assert_eq!(
            (fns.call_nonvirtual_byte_method_a)(env, obj1, base_cls, m_b, arg3.as_ptr()),
            3
        );
        assert_eq!(
            (fns.call_nonvirtual_char_method)(env, obj1, base_cls, m_c, 3 as jint),
            u16::from(b'D')
        );
        assert_eq!(
            (fns.call_nonvirtual_char_method_a)(env, obj1, base_cls, m_c, arg3.as_ptr()),
            u16::from(b'D')
        );
        assert_eq!(
            (fns.call_nonvirtual_short_method)(env, obj1, base_cls, m_s, 3 as jint),
            4
        );
        assert_eq!(
            (fns.call_nonvirtual_short_method_a)(env, obj1, base_cls, m_s, arg3.as_ptr()),
            4
        );
        assert_eq!(
            (fns.call_nonvirtual_int_method)(env, obj1, base_cls, m_i, 3 as jint),
            13
        );
        assert_eq!(
            (fns.call_nonvirtual_int_method_a)(env, obj1, base_cls, m_i, arg3.as_ptr()),
            13
        );
        assert_eq!(
            (fns.call_nonvirtual_long_method)(env, obj1, base_cls, m_j, 3 as jint),
            103
        );
        assert_eq!(
            (fns.call_nonvirtual_long_method_a)(env, obj1, base_cls, m_j, arg3.as_ptr()),
            103
        );
        assert!(
            ((fns.call_nonvirtual_float_method)(env, obj1, base_cls, m_f, 3 as jint) - 3.5).abs()
                < 0.01
        );
        assert!(
            ((fns.call_nonvirtual_float_method_a)(env, obj1, base_cls, m_f, arg3.as_ptr()) - 3.5)
                .abs()
                < 0.01
        );
        assert!(
            ((fns.call_nonvirtual_double_method)(env, obj1, base_cls, m_d, 3 as jint) - 3.25).abs()
                < 0.01
        );
        assert!(
            ((fns.call_nonvirtual_double_method_a)(env, obj1, base_cls, m_d, arg3.as_ptr()) - 3.25)
                .abs()
                < 0.01
        );
        (fns.call_nonvirtual_void_method)(env, obj1, base_cls, m_v, 44 as jint);
        (fns.call_nonvirtual_void_method_a)(env, obj1, base_cls, m_v, arg3.as_ptr());

        // Static variadic + A
        assert!(!(fns.call_static_object_method)(env, base_cls, sm_obj, 3 as jint).is_null());
        assert!(!(fns.call_static_object_method_a)(env, base_cls, sm_obj, arg3.as_ptr()).is_null());
        assert_eq!(
            (fns.call_static_boolean_method)(env, base_cls, sm_z, 3 as jint),
            JNI_TRUE
        );
        assert_eq!(
            (fns.call_static_boolean_method_a)(env, base_cls, sm_z, arg3.as_ptr()),
            JNI_TRUE
        );
        assert_eq!(
            (fns.call_static_byte_method)(env, base_cls, sm_b, 3 as jint),
            3
        );
        assert_eq!(
            (fns.call_static_byte_method_a)(env, base_cls, sm_b, arg3.as_ptr()),
            3
        );
        assert_eq!(
            (fns.call_static_char_method)(env, base_cls, sm_c, 3 as jint),
            u16::from(b'D')
        );
        assert_eq!(
            (fns.call_static_char_method_a)(env, base_cls, sm_c, arg3.as_ptr()),
            u16::from(b'D')
        );
        assert_eq!(
            (fns.call_static_short_method)(env, base_cls, sm_s, 3 as jint),
            5
        );
        assert_eq!(
            (fns.call_static_short_method_a)(env, base_cls, sm_s, arg3.as_ptr()),
            5
        );
        assert_eq!(
            (fns.call_static_int_method)(env, base_cls, sm_i, 3 as jint),
            23
        );
        assert_eq!(
            (fns.call_static_int_method_a)(env, base_cls, sm_i, arg3.as_ptr()),
            23
        );
        assert_eq!(
            (fns.call_static_long_method)(env, base_cls, sm_j, 3 as jint),
            203
        );
        assert_eq!(
            (fns.call_static_long_method_a)(env, base_cls, sm_j, arg3.as_ptr()),
            203
        );
        assert!(
            ((fns.call_static_float_method)(env, base_cls, sm_f, 3 as jint) - 4.5).abs() < 0.01
        );
        assert!(
            ((fns.call_static_float_method_a)(env, base_cls, sm_f, arg3.as_ptr()) - 4.5).abs()
                < 0.01
        );
        assert!(
            ((fns.call_static_double_method)(env, base_cls, sm_d, 3 as jint) - 4.25).abs() < 0.01
        );
        assert!(
            ((fns.call_static_double_method_a)(env, base_cls, sm_d, arg3.as_ptr()) - 4.25).abs()
                < 0.01
        );
        (fns.call_static_void_method)(env, base_cls, sm_v, 88 as jint);
        (fns.call_static_void_method_a)(env, base_cls, sm_v, arg3.as_ptr());

        // Exception & error return paths on methods (null obj, invalid mid, thrown exception).
        assert_eq!((fns.call_int_method)(env, obj1, m_throw), 0);
        assert_eq!((fns.exception_check)(env), JNI_TRUE);
        let exc = (fns.exception_occurred)(env);
        assert!(!exc.is_null());
        (fns.exception_describe)(env);
        (fns.exception_clear)(env);
        (fns.exception_describe)(env); // no-op when no exception pending
        assert_eq!((fns.throw)(env, exc), JNI_OK);
        (fns.exception_clear)(env);
        assert_eq!((fns.throw)(env, null_mut()), JNI_ERR);
        assert_eq!((fns.throw_new)(env, null_mut(), null_mut()), JNI_ERR);
        let rtex = (fns.find_class)(env, cs("java/lang/RuntimeException").as_ptr());
        assert_eq!((fns.throw_new)(env, rtex, null_mut()), JNI_OK);
        (fns.exception_clear)(env);
        assert_eq!(
            (fns.call_int_method_a)(env, null_mut(), m_i, arg3.as_ptr()),
            0
        );
        (fns.exception_clear)(env);
        assert_eq!(
            (fns.call_int_method_a)(env, obj1, bad_mid, arg3.as_ptr()),
            0
        );
        (fns.exception_clear)(env);
        assert_eq!(
            (fns.call_static_int_method_a)(env, base_cls, bad_mid, arg3.as_ptr()),
            0
        );
        (fns.exception_clear)(env);
        assert_eq!(
            (fns.call_nonvirtual_int_method_a)(env, obj1, base_cls, bad_mid, arg3.as_ptr()),
            0
        );
        (fns.exception_clear)(env);

        // --- Instance & Static Fields (all 9 types: Get + Set + error paths) ---
        assert!(
            (fns.get_field_id)(env, base_cls, cs("noField").as_ptr(), cs("I").as_ptr()).is_null()
        );
        (fns.exception_clear)(env);
        assert!(
            (fns.get_static_field_id)(env, base_cls, cs("noField").as_ptr(), cs("I").as_ptr())
                .is_null()
        );
        (fns.exception_clear)(env);

        let f_obj = (fns.get_field_id)(
            env,
            base_cls,
            cs("objField").as_ptr(),
            cs("Ljava/lang/String;").as_ptr(),
        );
        let f_z = (fns.get_field_id)(env, base_cls, cs("zField").as_ptr(), cs("Z").as_ptr());
        let f_b = (fns.get_field_id)(env, base_cls, cs("bField").as_ptr(), cs("B").as_ptr());
        let f_c = (fns.get_field_id)(env, base_cls, cs("cField").as_ptr(), cs("C").as_ptr());
        let f_s = (fns.get_field_id)(env, base_cls, cs("sField").as_ptr(), cs("S").as_ptr());
        let f_i = (fns.get_field_id)(env, base_cls, cs("iField").as_ptr(), cs("I").as_ptr());
        let f_j = (fns.get_field_id)(env, base_cls, cs("jField").as_ptr(), cs("J").as_ptr());
        let f_f = (fns.get_field_id)(env, base_cls, cs("fField").as_ptr(), cs("F").as_ptr());
        let f_d = (fns.get_field_id)(env, base_cls, cs("dField").as_ptr(), cs("D").as_ptr());

        let hello_s = (fns.new_string_utf)(env, cs("hello").as_ptr());
        (fns.set_object_field)(env, obj1, f_obj, hello_s);
        assert!(!(fns.get_object_field)(env, obj1, f_obj).is_null());
        (fns.set_boolean_field)(env, obj1, f_z, JNI_FALSE);
        assert_eq!((fns.get_boolean_field)(env, obj1, f_z), JNI_FALSE);
        (fns.set_byte_field)(env, obj1, f_b, 9);
        assert_eq!((fns.get_byte_field)(env, obj1, f_b), 9);
        (fns.set_char_field)(env, obj1, f_c, u16::from(b'Q'));
        assert_eq!((fns.get_char_field)(env, obj1, f_c), u16::from(b'Q'));
        (fns.set_short_field)(env, obj1, f_s, 12);
        assert_eq!((fns.get_short_field)(env, obj1, f_s), 12);
        (fns.set_int_field)(env, obj1, f_i, 34);
        assert_eq!((fns.get_int_field)(env, obj1, f_i), 34);
        (fns.set_long_field)(env, obj1, f_j, 56);
        assert_eq!((fns.get_long_field)(env, obj1, f_j), 56);
        (fns.set_float_field)(env, obj1, f_f, 7.5);
        assert!(((fns.get_float_field)(env, obj1, f_f) - 7.5).abs() < 0.01);
        (fns.set_double_field)(env, obj1, f_d, 8.25);
        assert!(((fns.get_double_field)(env, obj1, f_d) - 8.25).abs() < 0.01);

        let sf_obj = (fns.get_static_field_id)(
            env,
            base_cls,
            cs("sObjField").as_ptr(),
            cs("Ljava/lang/String;").as_ptr(),
        );
        let sf_z =
            (fns.get_static_field_id)(env, base_cls, cs("sZField").as_ptr(), cs("Z").as_ptr());
        let sf_b =
            (fns.get_static_field_id)(env, base_cls, cs("sBField").as_ptr(), cs("B").as_ptr());
        let sf_c =
            (fns.get_static_field_id)(env, base_cls, cs("sCField").as_ptr(), cs("C").as_ptr());
        let sf_s =
            (fns.get_static_field_id)(env, base_cls, cs("sSField").as_ptr(), cs("S").as_ptr());
        let sf_i =
            (fns.get_static_field_id)(env, base_cls, cs("sIField").as_ptr(), cs("I").as_ptr());
        let sf_j =
            (fns.get_static_field_id)(env, base_cls, cs("sJField").as_ptr(), cs("J").as_ptr());
        let sf_f =
            (fns.get_static_field_id)(env, base_cls, cs("sFField").as_ptr(), cs("F").as_ptr());
        let sf_d =
            (fns.get_static_field_id)(env, base_cls, cs("sDField").as_ptr(), cs("D").as_ptr());

        (fns.set_static_object_field)(env, base_cls, sf_obj, hello_s);
        assert!(!(fns.get_static_object_field)(env, base_cls, sf_obj).is_null());
        (fns.set_static_boolean_field)(env, base_cls, sf_z, JNI_TRUE);
        assert_eq!(
            (fns.get_static_boolean_field)(env, base_cls, sf_z),
            JNI_TRUE
        );
        (fns.set_static_byte_field)(env, base_cls, sf_b, 19);
        assert_eq!((fns.get_static_byte_field)(env, base_cls, sf_b), 19);
        (fns.set_static_char_field)(env, base_cls, sf_c, u16::from(b'W'));
        assert_eq!(
            (fns.get_static_char_field)(env, base_cls, sf_c),
            u16::from(b'W')
        );
        (fns.set_static_short_field)(env, base_cls, sf_s, 22);
        assert_eq!((fns.get_static_short_field)(env, base_cls, sf_s), 22);
        (fns.set_static_int_field)(env, base_cls, sf_i, 44);
        assert_eq!((fns.get_static_int_field)(env, base_cls, sf_i), 44);
        (fns.set_static_long_field)(env, base_cls, sf_j, 66);
        assert_eq!((fns.get_static_long_field)(env, base_cls, sf_j), 66);
        (fns.set_static_float_field)(env, base_cls, sf_f, 9.5);
        assert!(((fns.get_static_float_field)(env, base_cls, sf_f) - 9.5).abs() < 0.01);
        (fns.set_static_double_field)(env, base_cls, sf_d, 10.25);
        assert!(((fns.get_static_double_field)(env, base_cls, sf_d) - 10.25).abs() < 0.01);

        // Null / invalid field ID branches.
        let bad_fid = null_mut();
        assert_eq!((fns.get_int_field)(env, null_mut(), f_i), 0);
        (fns.exception_clear)(env);
        assert_eq!((fns.get_int_field)(env, obj1, bad_fid), 0);
        (fns.exception_clear)(env);
        (fns.set_int_field)(env, null_mut(), f_i, 1);
        (fns.exception_clear)(env);
        (fns.set_int_field)(env, obj1, bad_fid, 1);
        (fns.exception_clear)(env);
        assert_eq!((fns.get_static_int_field)(env, base_cls, bad_fid), 0);
        (fns.exception_clear)(env);
        (fns.set_static_int_field)(env, base_cls, bad_fid, 1);
        (fns.exception_clear)(env);

        // --- Reflection interop (methods, constructors, static/instance fields + errors) ---
        let r_m = (fns.to_reflected_method)(env, base_cls, m_i, JNI_FALSE);
        assert!(!r_m.is_null());
        assert_eq!((fns.from_reflected_method)(env, r_m), m_i);
        let r_sm = (fns.to_reflected_method)(env, base_cls, sm_i, JNI_TRUE);
        assert!(!r_sm.is_null());
        assert_eq!((fns.from_reflected_method)(env, r_sm), sm_i);
        let r_ctor = (fns.to_reflected_method)(env, sub_cls, ctor_mid, JNI_FALSE);
        assert!(!r_ctor.is_null());
        assert_eq!((fns.from_reflected_method)(env, r_ctor), ctor_mid);
        assert!((fns.to_reflected_method)(env, base_cls, bad_mid, JNI_FALSE).is_null());
        (fns.exception_clear)(env);
        assert!((fns.from_reflected_method)(env, null_mut()).is_null());
        assert!((fns.from_reflected_method)(env, obj1).is_null());

        let r_f = (fns.to_reflected_field)(env, base_cls, f_i, JNI_FALSE);
        assert!(!r_f.is_null());
        assert_eq!((fns.from_reflected_field)(env, r_f), f_i);
        let r_sf = (fns.to_reflected_field)(env, base_cls, sf_i, JNI_TRUE);
        assert!(!r_sf.is_null());
        assert_eq!((fns.from_reflected_field)(env, r_sf), sf_i);
        assert!((fns.to_reflected_field)(env, base_cls, bad_fid, JNI_FALSE).is_null());
        (fns.exception_clear)(env);
        assert!((fns.from_reflected_field)(env, null_mut()).is_null());
        assert!((fns.from_reflected_field)(env, obj1).is_null());

        // --- References & Local Frames (including capacity warnings and double-delete warnings) ---
        assert_eq!((fns.push_local_frame)(env, -1), JNI_ERR);
        assert_eq!((fns.push_local_frame)(env, 8), JNI_OK);
        assert_eq!((fns.ensure_local_capacity)(env, -1), JNI_ERR);
        assert_eq!((fns.ensure_local_capacity)(env, 16), JNI_OK);
        let inner_ref = (fns.new_local_ref)(env, obj1);
        assert_eq!(
            (fns.get_object_ref_type)(env, inner_ref),
            JObjectRefType::Local
        );
        let promoted = (fns.pop_local_frame)(env, inner_ref);
        assert!(!promoted.is_null());
        let gref = (fns.new_global_ref)(env, promoted);
        assert_eq!((fns.get_object_ref_type)(env, gref), JObjectRefType::Global);
        (fns.delete_global_ref)(env, gref);
        (fns.delete_global_ref)(env, gref); // triggers check.rs warning
        let wref = (fns.new_weak_global_ref)(env, promoted);
        assert_eq!(
            (fns.get_object_ref_type)(env, wref),
            JObjectRefType::WeakGlobal
        );
        (fns.delete_weak_global_ref)(env, wref);
        (fns.delete_weak_global_ref)(env, wref); // triggers check.rs warning
        (fns.delete_local_ref)(env, promoted);
        (fns.delete_local_ref)(env, promoted); // triggers check.rs warning
        assert_eq!(
            (fns.get_object_ref_type)(env, null_mut()),
            JObjectRefType::Invalid
        );

        // Overflow a local frame past its default capacity (16) to trigger `check_local_capacity`.
        assert_eq!((fns.push_local_frame)(env, 1), JNI_OK);
        for _ in 0..17 {
            let _ = (fns.new_local_ref)(env, obj1);
        }
        let _ = (fns.pop_local_frame)(env, null_mut());

        // --- Strings (all 13 functions + OOB/null/MUTF-8 edge cases) ---
        let u16_chars: [u16; 4] = [u16::from(b'H'), u16::from(b'i'), 0x00E9, 0x20AC];
        let s16 = (fns.new_string)(env, u16_chars.as_ptr(), 4);
        assert_eq!((fns.get_string_length)(env, s16), 4);
        assert_eq!((fns.get_string_utf_length)(env, s16), 7);
        assert_eq!((fns.get_string_utf_length_as_long)(env, s16), 7);
        let mut is_copy: u8 = 0;
        let p16 = (fns.get_string_chars)(env, s16, &raw mut is_copy);
        assert!(!p16.is_null());
        (fns.release_string_chars)(env, s16, p16);
        let putf = (fns.get_string_utf_chars)(env, s16, &raw mut is_copy);
        assert!(!putf.is_null());
        (fns.release_string_utf_chars)(env, s16, putf);
        let pcrit = (fns.get_string_critical)(env, s16, &raw mut is_copy);
        assert!(!pcrit.is_null());
        (fns.release_string_critical)(env, s16, pcrit);

        let mut reg16: [u16; 4] = [0; 4];
        (fns.get_string_region)(env, s16, 0, 4, reg16.as_mut_ptr());
        assert_eq!(reg16, u16_chars);
        let mut reg_utf: [c_char; 16] = [0; 16];
        (fns.get_string_utf_region)(env, s16, 0, 4, reg_utf.as_mut_ptr());

        // String error/OOB branches.
        assert!((fns.new_string)(env, null_mut(), -1).is_null());
        (fns.exception_clear)(env);
        assert_eq!((fns.get_string_length)(env, null_mut()), 0);
        assert_eq!((fns.get_string_utf_length)(env, null_mut()), 0);
        assert!((fns.get_string_chars)(env, null_mut(), null_mut()).is_null());
        assert!((fns.get_string_utf_chars)(env, null_mut(), null_mut()).is_null());
        assert!((fns.get_string_critical)(env, null_mut(), null_mut()).is_null());
        (fns.release_string_critical)(env, s16, null_mut());
        (fns.get_string_region)(env, s16, -1, 2, reg16.as_mut_ptr());
        (fns.exception_clear)(env);
        (fns.get_string_region)(env, s16, 2, 10, reg16.as_mut_ptr());
        (fns.exception_clear)(env);
        (fns.get_string_region)(env, null_mut(), 0, 1, reg16.as_mut_ptr());
        (fns.exception_clear)(env);
        (fns.get_string_utf_region)(env, s16, -1, 2, reg_utf.as_mut_ptr());
        (fns.exception_clear)(env);
        (fns.get_string_utf_region)(env, s16, 2, 10, reg_utf.as_mut_ptr());
        (fns.exception_clear)(env);
        (fns.get_string_utf_region)(env, null_mut(), 0, 1, reg_utf.as_mut_ptr());
        (fns.exception_clear)(env);

        // --- Object Arrays + ALL 8 Primitive Arrays (New, Elements, Release, Region, Critical) ---
        assert_eq!((fns.get_array_length)(env, null_mut()), 0);
        assert!((fns.new_object_array)(env, -1, str_cls, null_mut()).is_null());
        (fns.exception_clear)(env);
        assert!((fns.new_object_array)(env, 2, null_mut(), null_mut()).is_null());
        (fns.exception_clear)(env);
        let obj_arr = (fns.new_object_array)(env, 2, str_cls, hello_s);
        assert_eq!((fns.get_array_length)(env, obj_arr), 2);
        assert!(!(fns.get_object_array_element)(env, obj_arr, 0).is_null());
        (fns.set_object_array_element)(env, obj_arr, 1, hello_s);
        // OOB + ArrayStoreException + null array branches.
        assert!((fns.get_object_array_element)(env, obj_arr, 5).is_null());
        (fns.exception_clear)(env);
        assert!((fns.get_object_array_element)(env, null_mut(), 0).is_null());
        (fns.exception_clear)(env);
        (fns.set_object_array_element)(env, obj_arr, 5, hello_s);
        (fns.exception_clear)(env);
        (fns.set_object_array_element)(env, obj_arr, 0, obj1); // ArrayStoreException
        (fns.exception_clear)(env);
        (fns.set_object_array_element)(env, null_mut(), 0, hello_s);
        (fns.exception_clear)(env);

        // Boolean array
        let za = (fns.new_boolean_array)(env, 3);
        let mut zb: [u8; 3] = [JNI_TRUE, JNI_FALSE, JNI_TRUE];
        (fns.set_boolean_array_region)(env, za, 0, 3, zb.as_ptr());
        let mut zo: [u8; 3] = [0; 3];
        (fns.get_boolean_array_region)(env, za, 0, 3, zo.as_mut_ptr());
        assert_eq!(zo, zb);
        let zp = (fns.get_boolean_array_elements)(env, za, &raw mut is_copy);
        (fns.release_boolean_array_elements)(env, za, zp, JNI_COMMIT);
        (fns.release_boolean_array_elements)(env, za, zp, 0);

        // Byte array + OOB region + negative len
        assert!((fns.new_byte_array)(env, -1).is_null());
        (fns.exception_clear)(env);
        let ba = (fns.new_byte_array)(env, 3);
        let bb: [i8; 3] = [1, 2, 3];
        let mut bo: [i8; 3] = [0; 3];
        (fns.set_byte_array_region)(env, ba, 0, 3, bb.as_ptr());
        (fns.get_byte_array_region)(env, ba, 0, 3, bo.as_mut_ptr());
        assert_eq!(bo, bb);
        (fns.get_byte_array_region)(env, ba, -1, 1, bo.as_mut_ptr());
        (fns.exception_clear)(env);
        (fns.get_byte_array_region)(env, ba, 0, 99, bo.as_mut_ptr());
        (fns.exception_clear)(env);
        (fns.set_byte_array_region)(env, ba, -1, 1, bb.as_ptr());
        (fns.exception_clear)(env);
        (fns.set_byte_array_region)(env, ba, 0, 99, bb.as_ptr());
        (fns.exception_clear)(env);
        (fns.set_byte_array_region)(env, null_mut(), 0, 1, bb.as_ptr());
        (fns.exception_clear)(env);
        let bp = (fns.get_byte_array_elements)(env, ba, null_mut());
        (fns.release_byte_array_elements)(env, ba, bp, JNI_ABORT);

        // Char array
        let ca = (fns.new_char_array)(env, 2);
        let cb: [u16; 2] = [65, 66];
        let mut co: [u16; 2] = [0; 2];
        (fns.set_char_array_region)(env, ca, 0, 2, cb.as_ptr());
        (fns.get_char_array_region)(env, ca, 0, 2, co.as_mut_ptr());
        assert_eq!(co, cb);
        let cp = (fns.get_char_array_elements)(env, ca, null_mut());
        (fns.release_char_array_elements)(env, ca, cp, 0);

        // Short array
        let sa = (fns.new_short_array)(env, 2);
        let sb: [i16; 2] = [10, 20];
        let mut so: [i16; 2] = [0; 2];
        (fns.set_short_array_region)(env, sa, 0, 2, sb.as_ptr());
        (fns.get_short_array_region)(env, sa, 0, 2, so.as_mut_ptr());
        assert_eq!(so, sb);
        let sp = (fns.get_short_array_elements)(env, sa, null_mut());
        (fns.release_short_array_elements)(env, sa, sp, 0);

        // Int array
        let ia = (fns.new_int_array)(env, 2);
        let ib: [i32; 2] = [100, 200];
        let mut io_buf: [i32; 2] = [0; 2];
        (fns.set_int_array_region)(env, ia, 0, 2, ib.as_ptr());
        (fns.get_int_array_region)(env, ia, 0, 2, io_buf.as_mut_ptr());
        assert_eq!(io_buf, ib);
        let ip = (fns.get_int_array_elements)(env, ia, null_mut());
        (fns.release_int_array_elements)(env, ia, ip, 0);

        // Long array
        let ja = (fns.new_long_array)(env, 2);
        let jb: [i64; 2] = [1000, 2000];
        let mut jo: [i64; 2] = [0; 2];
        (fns.set_long_array_region)(env, ja, 0, 2, jb.as_ptr());
        (fns.get_long_array_region)(env, ja, 0, 2, jo.as_mut_ptr());
        assert_eq!(jo, jb);
        let jp = (fns.get_long_array_elements)(env, ja, null_mut());
        (fns.release_long_array_elements)(env, ja, jp, 0);

        // Float array
        let fa = (fns.new_float_array)(env, 2);
        let fb: [f32; 2] = [1.25, 2.5];
        let mut fo: [f32; 2] = [0.0; 2];
        (fns.set_float_array_region)(env, fa, 0, 2, fb.as_ptr());
        (fns.get_float_array_region)(env, fa, 0, 2, fo.as_mut_ptr());
        assert!((fo[0] - 1.25).abs() < 0.01);
        let fp = (fns.get_float_array_elements)(env, fa, null_mut());
        (fns.release_float_array_elements)(env, fa, fp, 0);

        // Double array
        let da = (fns.new_double_array)(env, 2);
        let db: [f64; 2] = [3.25, 4.5];
        let mut do_buf: [f64; 2] = [0.0; 2];
        (fns.set_double_array_region)(env, da, 0, 2, db.as_ptr());
        (fns.get_double_array_region)(env, da, 0, 2, do_buf.as_mut_ptr());
        assert!((do_buf[0] - 3.25).abs() < 0.01);
        let dp = (fns.get_double_array_elements)(env, da, null_mut());
        (fns.release_double_array_elements)(env, da, dp, 0);

        // Critical array on all primitive types + null/abort paths.
        assert!((fns.get_primitive_array_critical)(env, null_mut(), null_mut()).is_null());
        for arr in [za, ba, ca, sa, ia, ja, fa, da] {
            let p = (fns.get_primitive_array_critical)(env, arr, &raw mut is_copy);
            assert!(!p.is_null());
            (fns.release_primitive_array_critical)(env, arr, p, JNI_ABORT);
        }
        (fns.release_primitive_array_critical)(env, ia, null_mut(), 0);
        zb[0] = JNI_FALSE;
        let _ = zb;

        // --- RegisterNatives, UnregisterNatives, Monitors, GetJavaVM, DirectByteBuffer ---
        assert_eq!(
            (fns.register_natives)(env, null_mut(), null_mut(), 0),
            JNI_ERR
        );
        (fns.exception_clear)(env);
        let add_name = cs("nativeAdd");
        let add_sig = cs("(II)I");
        let bad_m_name = cs("missingNative");
        let bad_method = JniNativeMethod {
            name: bad_m_name.as_ptr().cast_mut(),
            signature: add_sig.as_ptr().cast_mut(),
            fn_ptr: (registered_native_add as *const c_void).cast_mut(),
        };
        assert_eq!(
            (fns.register_natives)(env, sub_cls, &raw const bad_method, -1),
            JNI_ERR
        );
        (fns.exception_clear)(env);
        assert_eq!(
            (fns.register_natives)(env, sub_cls, &raw const bad_method, 1),
            JNI_ERR
        );
        (fns.exception_clear)(env);
        let good_method = JniNativeMethod {
            name: add_name.as_ptr().cast_mut(),
            signature: add_sig.as_ptr().cast_mut(),
            fn_ptr: (registered_native_add as *const c_void).cast_mut(),
        };
        assert_eq!(
            (fns.register_natives)(env, sub_cls, &raw const good_method, 1),
            JNI_OK
        );
        let native_add_mid = (fns.get_method_id)(env, sub_cls, add_name.as_ptr(), add_sig.as_ptr());
        assert_eq!(
            (fns.call_int_method)(env, obj1, native_add_mid, 17 as jint, 25 as jint),
            42
        );
        assert_eq!((fns.unregister_natives)(env, null_mut()), JNI_ERR);
        assert_eq!((fns.unregister_natives)(env, sub_cls), JNI_OK);

        assert_eq!((fns.monitor_enter)(env, null_mut()), JNI_ERR);
        (fns.exception_clear)(env);
        assert_eq!((fns.monitor_exit)(env, null_mut()), JNI_ERR);
        (fns.exception_clear)(env);
        assert_eq!((fns.monitor_exit)(env, obj1), JNI_ERR); // not owned -> IllegalMonitorStateException
        (fns.exception_clear)(env);
        assert_eq!((fns.monitor_enter)(env, obj1), JNI_OK);
        assert_eq!((fns.monitor_exit)(env, obj1), JNI_OK);

        let mut out_vm: *mut JavaVM = null_mut();
        assert_eq!((fns.get_java_vm)(env, null_mut()), JNI_ERR);
        assert_eq!((fns.get_java_vm)(env, &raw mut out_vm), JNI_OK);
        assert_eq!(out_vm, vm_ptr);

        let zero_dbb = (fns.new_direct_byte_buffer)(env, null_mut(), 16);
        assert!(!zero_dbb.is_null());
        assert!((fns.get_direct_buffer_address)(env, zero_dbb).is_null());
        let mut backing = [0u8; 16];
        assert!(
            (fns.new_direct_byte_buffer)(env, backing.as_mut_ptr().cast::<c_void>(), -1).is_null()
        );
        (fns.exception_clear)(env);
        let dbb = (fns.new_direct_byte_buffer)(env, backing.as_mut_ptr().cast::<c_void>(), 16);
        assert!(!dbb.is_null());
        assert_eq!(
            (fns.get_direct_buffer_address)(env, dbb),
            backing.as_mut_ptr().cast::<c_void>()
        );
        assert_eq!((fns.get_direct_buffer_capacity)(env, dbb), 16);
        assert!((fns.get_direct_buffer_address)(env, null_mut()).is_null());
        assert!((fns.get_direct_buffer_address)(env, obj1).is_null());
        assert_eq!((fns.get_direct_buffer_capacity)(env, null_mut()), -1);
        assert_eq!((fns.get_direct_buffer_capacity)(env, obj1), -1);

        // --- Exercise all 31 `*V` (`va_list`) checked wrappers + `JNI_OnLoad` / `JNI_OnUnload` ---
        if let Some(so_path) = &helper_so {
            let load_mid = (fns.get_static_method_id)(
                env,
                sub_cls,
                cs("loadLib").as_ptr(),
                cs("(Ljava/lang/String;)V").as_ptr(),
            );
            let path_jstr = (fns.new_string_utf)(env, cs(&so_path.to_string_lossy()).as_ptr());
            (fns.call_static_void_method)(env, sub_cls, load_mid, path_jstr);
            assert_eq!((fns.exception_check)(env), JNI_FALSE);

            let va_mid = (fns.get_static_method_id)(
                env,
                sub_cls,
                cs("runVaListChecked").as_ptr(),
                cs("(Ljava/lang/Class;Ljava/lang/Class;Ljava/lang/Object;Ljava/lang/String;)I")
                    .as_ptr(),
            );
            assert!(!va_mid.is_null(), "runVaListChecked mid was null");
            let va_sum = (fns.call_static_int_method)(
                env, sub_cls, va_mid, base_cls, sub_cls, obj1, hello_s,
            );
            let exc = (fns.exception_occurred)(env);
            if !exc.is_null() {
                (fns.exception_describe)(env);
                (fns.exception_clear)(env);
            }
            assert!(
                va_sum > 0,
                "expected positive va_list sum, got {va_sum}, exc_was_null={}, stderr:\n{}",
                exc.is_null(),
                stderr_buf.contents()
            );
        }

        // --- Additional targeted error/edge-case coverage across JNI env modules ---
        exercise_null_env_checked_table(fns);

        // `check.rs`: unknown/already-released string & array buffer warnings + null method_id `*A`.
        let unknown_u16 = [0u16; 2];
        let unknown_cchar: [c_char; 2] = [0; 2];
        let mut unknown_i32 = [0i32; 2];
        (fns.release_string_chars)(env, s16, unknown_u16.as_ptr());
        (fns.release_string_utf_chars)(env, s16, unknown_cchar.as_ptr());
        (fns.release_int_array_elements)(env, ia, unknown_i32.as_mut_ptr(), 0);
        assert_eq!(
            (fns.call_int_method_a)(env, obj1, null_mut(), null_mut()),
            0
        );
        (fns.exception_clear)(env);
        assert_eq!(
            (fns.call_nonvirtual_int_method_a)(env, obj1, base_cls, null_mut(), null_mut()),
            0
        );
        (fns.exception_clear)(env);
        assert_eq!(
            (fns.call_static_int_method_a)(env, base_cls, null_mut(), null_mut()),
            0
        );
        (fns.exception_clear)(env);

        // `arrays.rs`: non-array objects, nested object arrays, negative indices/lengths, nested pin.
        assert_eq!((fns.get_array_length)(env, obj1), 0);
        assert!((fns.get_primitive_array_critical)(env, obj_arr, null_mut()).is_null());
        let p_pin1 = (fns.get_primitive_array_critical)(env, ia, null_mut());
        let p_pin2 = (fns.get_primitive_array_critical)(env, ia, null_mut());
        assert!(!p_pin1.is_null() && p_pin1 == p_pin2);
        (fns.release_primitive_array_critical)(env, ia, p_pin2, 0);
        (fns.release_primitive_array_critical)(env, ia, p_pin1, 0);
        let oa_cls = (fns.get_object_class)(env, obj_arr);
        let oa2 = (fns.new_object_array)(env, 2, oa_cls, null_mut());
        assert!(!oa2.is_null());
        assert!((fns.get_object_array_element)(env, obj1, 0).is_null());
        assert!((fns.get_object_array_element)(env, obj_arr, -1).is_null());
        (fns.exception_clear)(env);
        (fns.set_object_array_element)(env, obj1, 0, obj1);
        (fns.set_object_array_element)(env, obj_arr, -1, obj1);
        (fns.exception_clear)(env);
        assert!((fns.get_int_array_elements)(env, null_mut(), null_mut()).is_null());
        assert!((fns.get_int_array_elements)(env, obj1, null_mut()).is_null());
        (fns.release_int_array_elements)(env, ia, null_mut(), 0);
        let mut tmp_i = [0i32; 2];
        (fns.get_int_array_region)(env, null_mut(), 0, 1, tmp_i.as_mut_ptr());
        (fns.exception_clear)(env);
        (fns.get_int_array_region)(env, obj1, 0, 1, tmp_i.as_mut_ptr());
        (fns.get_int_array_region)(env, ia, 0, -1, tmp_i.as_mut_ptr());
        (fns.exception_clear)(env);
        (fns.get_int_array_region)(env, ia, 0, 0, null_mut());
        (fns.set_int_array_region)(env, obj1, 0, 1, tmp_i.as_ptr());
        (fns.set_int_array_region)(env, ia, 0, -1, tmp_i.as_ptr());
        (fns.exception_clear)(env);
        (fns.set_int_array_region)(env, ia, 0, 0, null_mut());

        // `strings.rs`: null/non-string targets, negative region lengths, nested critical pin + Latin-1 copy.
        assert!((fns.new_string_utf)(env, null_mut()).is_null());
        assert_eq!((fns.get_string_utf_length_as_long)(env, null_mut()), 0);
        assert!((fns.get_string_chars)(env, obj1, null_mut()).is_null());
        assert_eq!((fns.get_string_utf_length)(env, obj1), 0);
        assert_eq!((fns.get_string_utf_length_as_long)(env, obj1), 0);
        assert!((fns.get_string_utf_chars)(env, obj1, null_mut()).is_null());
        (fns.get_string_region)(env, obj1, 0, 1, reg16.as_mut_ptr());
        (fns.get_string_utf_region)(env, obj1, 0, 1, reg_utf.as_mut_ptr());
        assert!((fns.get_string_critical)(env, obj1, null_mut()).is_null());
        (fns.release_string_chars)(env, s16, null_mut());
        (fns.release_string_utf_chars)(env, s16, null_mut());
        (fns.get_string_region)(env, s16, 0, -1, reg16.as_mut_ptr());
        (fns.exception_clear)(env);
        (fns.get_string_utf_region)(env, s16, 0, -1, reg_utf.as_mut_ptr());
        (fns.exception_clear)(env);
        (fns.get_string_utf_region)(env, s16, 0, 1, null_mut());
        let sp1 = (fns.get_string_critical)(env, s16, null_mut());
        let sp2 = (fns.get_string_critical)(env, s16, null_mut());
        assert!(!sp1.is_null());
        (fns.release_string_critical)(env, s16, sp2);
        (fns.release_string_critical)(env, s16, sp1);
        let mut sc_copy: u8 = 0;
        let sp_latin1 = (fns.get_string_critical)(env, hello_s, &raw mut sc_copy);
        assert!(!sp_latin1.is_null());
        (fns.release_string_critical)(env, hello_s, sp_latin1);

        // `methods.rs`, `objects.rs`, `fields.rs`, `reflection.rs`, `exceptions.rs`,
        // `version_class.rs`, `native_misc.rs`, `references.rs` edge cases.
        let runnable_cls = (fns.find_class)(env, cs("java/lang/Runnable").as_ptr());
        assert!(
            (fns.get_method_id)(env, null_mut(), cs("mI").as_ptr(), cs("(I)I").as_ptr()).is_null()
        );
        assert!((fns.get_method_id)(env, base_cls, null_mut(), null_mut()).is_null());
        (fns.exception_clear)(env);
        assert!(
            (fns.get_static_method_id)(env, base_cls, cs("<init>").as_ptr(), cs("()V").as_ptr())
                .is_null()
        );
        (fns.exception_clear)(env);
        assert!(
            (fns.get_method_id)(
                env,
                base_cls,
                cs("<init>").as_ptr(),
                cs("(Ljava/lang/String;I)V").as_ptr()
            )
            .is_null()
        );
        (fns.exception_clear)(env);
        let run_mid =
            (fns.get_method_id)(env, runnable_cls, cs("run").as_ptr(), cs("()V").as_ptr());
        assert!(!run_mid.is_null());
        assert_eq!((fns.call_int_method)(env, null_mut(), m_i, 1 as jint), 0);
        (fns.exception_clear)(env);
        let no_arg_mid =
            (fns.get_method_id)(env, base_cls, cs("mNoArg").as_ptr(), cs("()I").as_ptr());
        assert_eq!(
            (fns.call_int_method_a)(env, obj1, no_arg_mid, null_mut()),
            5
        );
        let priv_mid =
            (fns.get_method_id)(env, base_cls, cs("mPriv").as_ptr(), cs("(I)I").as_ptr());
        assert_eq!((fns.call_int_method)(env, obj1, priv_mid, 3 as jint), 80);
        assert_eq!(
            (fns.call_nonvirtual_int_method)(env, obj1, base_cls, priv_mid, 4 as jint),
            81
        );
        assert_eq!(
            (fns.call_nonvirtual_int_method)(env, obj1, null_mut(), m_i, 5 as jint),
            15
        );

        assert!((fns.new_object_a)(env, null_mut(), ctor_mid, null_mut()).is_null());
        assert!((fns.new_object_a)(env, runnable_cls, ctor_mid, null_mut()).is_null());
        (fns.exception_clear)(env);
        assert!((fns.new_object)(env, sub_cls, null_mut()).is_null());
        (fns.exception_clear)(env);
        let throw_ctor_mid = (fns.get_method_id)(
            env,
            base_cls,
            cs("<init>").as_ptr(),
            cs("(Ljava/lang/String;)V").as_ptr(),
        );
        assert!((fns.new_object)(env, base_cls, throw_ctor_mid, hello_s).is_null());
        (fns.exception_clear)(env);

        assert!(
            (fns.get_field_id)(env, null_mut(), cs("iField").as_ptr(), cs("I").as_ptr()).is_null()
        );
        assert!((fns.get_field_id)(env, base_cls, null_mut(), null_mut()).is_null());
        (fns.exception_clear)(env);
        assert!(
            (fns.get_field_id)(env, base_cls, cs("iField").as_ptr(), cs("INVALID").as_ptr())
                .is_null()
        );
        (fns.exception_clear)(env);
        assert_eq!((fns.get_int_field)(env, ia, f_i), 0);
        (fns.set_int_field)(env, ia, f_i, 1);

        let r_void = (fns.to_reflected_method)(env, base_cls, m_v, JNI_FALSE);
        assert!(!r_void.is_null());
        assert!((fns.from_reflected_method)(env, ia).is_null());
        assert!((fns.from_reflected_field)(env, ia).is_null());

        let exc_cls = (fns.find_class)(env, cs("java/lang/RuntimeException").as_ptr());
        assert_eq!((fns.throw_new)(env, exc_cls, null_mut()), JNI_OK);
        (fns.exception_clear)(env);
        assert_eq!((fns.throw_new)(env, base_cls, cs("bad").as_ptr()), JNI_ERR);
        (fns.exception_clear)(env);

        assert!((fns.define_class)(env, null_mut(), null_mut(), null_mut(), -1).is_null());
        (fns.exception_clear)(env);
        assert_eq!(
            (fns.is_assignable_from)(env, base_cls, null_mut()),
            JNI_FALSE
        );

        assert_eq!(
            (fns.register_natives)(env, sub_cls, &raw const good_method, 0),
            JNI_OK
        );
        let null_name_method = JniNativeMethod {
            name: null_mut(),
            signature: add_sig.as_ptr().cast_mut(),
            fn_ptr: (registered_native_add as *const c_void).cast_mut(),
        };
        assert_eq!(
            (fns.register_natives)(env, sub_cls, &raw const null_name_method, 1),
            JNI_ERR
        );
        (fns.exception_clear)(env);
        let null_fn_method = JniNativeMethod {
            name: add_name.as_ptr().cast_mut(),
            signature: add_sig.as_ptr().cast_mut(),
            fn_ptr: null_mut(),
        };
        assert_eq!(
            (fns.register_natives)(env, sub_cls, &raw const null_fn_method, 1),
            JNI_ERR
        );
        (fns.exception_clear)(env);
        let non_native_name = cs("mI");
        let non_native_sig = cs("(I)I");
        let non_native_method = JniNativeMethod {
            name: non_native_name.as_ptr().cast_mut(),
            signature: non_native_sig.as_ptr().cast_mut(),
            fn_ptr: (registered_native_add as *const c_void).cast_mut(),
        };
        assert_eq!(
            (fns.register_natives)(env, base_cls, &raw const non_native_method, 1),
            JNI_ERR
        );
        (fns.exception_clear)(env);
        assert!((fns.get_direct_buffer_address)(env, ia).is_null());
        assert_eq!((fns.get_direct_buffer_capacity)(env, ia), -1);

        assert!((fns.new_global_ref)(env, null_mut()).is_null());
        (fns.delete_global_ref)(env, null_mut());
        (fns.delete_local_ref)(env, null_mut());
        assert!((fns.new_weak_global_ref)(env, null_mut()).is_null());
        (fns.delete_weak_global_ref)(env, null_mut());

        assert_eq!((invoke.detach_current_thread)(vm_ptr), JNI_OK);
    }

    let diagnostics = stderr_buf.contents();
    assert!(
        diagnostics.contains("DeleteGlobalRef called with non-global or already deleted reference"),
        "expected DeleteGlobalRef warning:\n{diagnostics}"
    );
    assert!(
        diagnostics
            .contains("DeleteWeakGlobalRef called with non-weak or already deleted reference"),
        "expected DeleteWeakGlobalRef warning:\n{diagnostics}"
    );
    assert!(
        diagnostics.contains("exceeds capacity"),
        "expected local ref capacity warning:\n{diagnostics}"
    );

    // Dropping the VM triggers `JniRuntime::shutdown()` -> `JNI_OnUnload`.
    drop(vm);
    if helper_so.is_some() {
        assert_eq!(
            std::fs::read_to_string(&unload_marker).unwrap_or_default(),
            "unloaded"
        );
    }

    Ok(())
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "verifies jweak phantom-strength clearing after finalization and non-resurrecting IsSameObject under concurrent GC"
)]
async fn weak_global_ref_phantom_strength_and_non_resurrecting_is_same_object() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let src = dir.path().join("FinalizableWeakProbe.java");
    std::fs::write(
        &src,
        "
import java.lang.ref.WeakReference;
public class FinalizableWeakProbe {
    public static volatile int finalized = 0;
    public static volatile Object resurrected = null;
    public static WeakReference<Object> javaWeak = null;
    public static Object createAndTrack() {
        FinalizableWeakProbe obj = new FinalizableWeakProbe();
        javaWeak = new WeakReference<Object>(obj);
        return obj;
    }
    @Override
    protected void finalize() {
        finalized++;
        resurrected = this;
    }
    public static void releaseResurrected() {
        resurrected = null;
    }
    public static boolean isJavaWeakCleared() {
        return javaWeak != null && javaWeak.get() == null;
    }
}
",
    )?;
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_default())
        .join(".ristretto")
        .join(if cfg!(target_os = "macos") {
            if cfg!(target_arch = "aarch64") {
                "macos-aarch64"
            } else {
                "macos-x64"
            }
        } else if cfg!(target_os = "windows") {
            "windows-x64"
        } else if cfg!(target_arch = "aarch64") {
            "linux-aarch64"
        } else {
            "linux-x64"
        })
        .join("25");
    let javac = home.join("bin").join("javac");
    if javac.is_file() {
        let status = Command::new(&javac)
            .arg("-d")
            .arg(dir.path())
            .arg(&src)
            .status()?;
        assert!(
            status.success(),
            "javac failed compiling FinalizableWeakProbe"
        );

        let config = ConfigurationBuilder::new()
            .class_path(ClassPath::from(&[dir.path().to_path_buf()]))
            .build()?;
        let vm = VM::new(config).await?;
        let vm_ptr = vm.java_vm_ptr();

        // 1. Create a finalizable object, track it with both Java WeakReference and JNI jweak,
        //    then drop the local ref and run GC.
        // SAFETY: `vm_ptr` is a valid live `JavaVM*` owned by `vm`.
        let jweak_addr = unsafe {
            let invoke = &*(*vm_ptr);
            let mut env_raw: *mut c_void = null_mut();
            assert_eq!(
                (invoke.attach_current_thread)(vm_ptr, &raw mut env_raw, null_mut()),
                JNI_OK
            );
            let env = env_raw.cast::<JNIEnv>();
            let fns = &*(*env);
            let cls_name = CString::new("FinalizableWeakProbe").expect("cstring");
            let cls = (fns.find_class)(env, cls_name.as_ptr());
            assert!(!cls.is_null());
            let m_name = CString::new("createAndTrack").expect("cstring");
            let m_sig = CString::new("()Ljava/lang/Object;").expect("cstring");
            let mid = (fns.get_static_method_id)(env, cls, m_name.as_ptr(), m_sig.as_ptr());
            assert!(!mid.is_null());
            let obj = (fns.call_static_object_method)(env, cls, mid);
            assert!(!obj.is_null());
            let jweak = (fns.new_weak_global_ref)(env, obj);
            assert!(!jweak.is_null());
            assert_eq!((fns.is_same_object)(env, jweak, obj), JNI_TRUE);
            assert_eq!((fns.is_same_object)(env, jweak, null_mut()), JNI_FALSE);
            (fns.delete_local_ref)(env, obj);
            (fns.delete_local_ref)(env, cls);
            assert_eq!((invoke.detach_current_thread)(vm_ptr), JNI_OK);
            jweak.expose_provenance()
        };

        // Run GC until finalizer executes (and resurrects the object).
        let probe_cls = vm.class("FinalizableWeakProbe").await?;
        vm.garbage_collector().collect_full()?;
        vm.garbage_collector().collect_full()?;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while probe_cls.static_value("finalized")?.as_i32()? == 0 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "FinalizableWeakProbe.finalize() did not run"
            );
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }

        // Java WeakReference MUST have been cleared BEFORE finalization, whereas JNI jweak
        // (phantom-strength per JNI spec) MUST have survived finalization!
        assert_eq!(
            vm.invoke(
                "FinalizableWeakProbe",
                "isJavaWeakCleared()Z",
                &[] as &[ristretto_classloader::Value]
            )
            .await?,
            Some(ristretto_classloader::Value::from(true)),
            "Java WeakReference must clear before finalization"
        );
        // SAFETY: `vm_ptr` and `jweak_addr` remain valid until `DeleteWeakGlobalRef`.
        unsafe {
            let invoke = &*(*vm_ptr);
            let mut env_raw: *mut c_void = null_mut();
            assert_eq!(
                (invoke.attach_current_thread)(vm_ptr, &raw mut env_raw, null_mut()),
                JNI_OK
            );
            let env = env_raw.cast::<JNIEnv>();
            let fns = &*(*env);
            let jweak = std::ptr::with_exposed_provenance_mut::<c_void>(jweak_addr);
            assert_eq!(
                (fns.is_same_object)(env, jweak, null_mut()),
                JNI_FALSE,
                "JNI jweak must NOT be cleared before/during finalization"
            );
            let upgraded = (fns.new_local_ref)(env, jweak);
            assert!(
                !upgraded.is_null(),
                "JNI jweak must still upgrade to the finalized/resurrected object"
            );
            (fns.delete_local_ref)(env, upgraded);
            assert_eq!((invoke.detach_current_thread)(vm_ptr), JNI_OK);
        }

        // Now release the resurrected reference and collect again: finalize() will not run a
        // second time, so jweak MUST now be cleared!
        vm.invoke(
            "FinalizableWeakProbe",
            "releaseResurrected()V",
            &[] as &[ristretto_classloader::Value],
        )
        .await?;
        vm.garbage_collector().collect_full()?;
        vm.garbage_collector().collect_full()?;

        // SAFETY: `vm_ptr` and `jweak_addr` remain valid until `DeleteWeakGlobalRef`.
        unsafe {
            let invoke = &*(*vm_ptr);
            let mut env_raw: *mut c_void = null_mut();
            assert_eq!(
                (invoke.attach_current_thread)(vm_ptr, &raw mut env_raw, null_mut()),
                JNI_OK
            );
            let env = env_raw.cast::<JNIEnv>();
            let fns = &*(*env);
            let jweak = std::ptr::with_exposed_provenance_mut::<c_void>(jweak_addr);
            assert_eq!(
                (fns.is_same_object)(env, jweak, null_mut()),
                JNI_TRUE,
                "JNI jweak must clear after finalization completes and referent is unreachable"
            );
            assert!((fns.new_local_ref)(env, jweak).is_null());
            (fns.delete_weak_global_ref)(env, jweak);
            assert_eq!((invoke.detach_current_thread)(vm_ptr), JNI_OK);
        }
    }

    // 2. Non-resurrecting `IsSameObject`: hammering `IsSameObject(jweak, NULL)` and
    //    `IsSameObject(jweak1, jweak2)` concurrently with full GCs must never prevent GC from
    //    clearing the weak global references.
    let vm = VM::new(ConfigurationBuilder::default().build()?).await?;
    let vm_ptr = vm.java_vm_ptr();
    // SAFETY: `vm_ptr` is a valid live `JavaVM*` owned by `vm`.
    let (w1_addr, w2_addr) = unsafe {
        let invoke = &*(*vm_ptr);
        let mut env_raw: *mut c_void = null_mut();
        assert_eq!(
            (invoke.attach_current_thread)(vm_ptr, &raw mut env_raw, null_mut()),
            JNI_OK
        );
        let env = env_raw.cast::<JNIEnv>();
        let fns = &*(*env);
        let cls_name = CString::new("java/lang/Object").expect("cstring");
        let cls = (fns.find_class)(env, cls_name.as_ptr());
        let obj = (fns.alloc_object)(env, cls);
        let w1 = (fns.new_weak_global_ref)(env, obj);
        let w2 = (fns.new_weak_global_ref)(env, obj);
        assert_eq!((fns.is_same_object)(env, w1, w2), JNI_TRUE);
        assert_eq!((fns.is_same_object)(env, w1, null_mut()), JNI_FALSE);
        (fns.delete_local_ref)(env, obj);
        (fns.delete_local_ref)(env, cls);
        assert_eq!((invoke.detach_current_thread)(vm_ptr), JNI_OK);
        (w1.expose_provenance(), w2.expose_provenance())
    };

    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop_probe = Arc::clone(&stop);
    let vm_addr = vm_ptr.expose_provenance();
    let probe_thread = std::thread::spawn(move || {
        let vm_p = std::ptr::with_exposed_provenance_mut::<JavaVM>(vm_addr);
        let w1 = std::ptr::with_exposed_provenance_mut::<c_void>(w1_addr);
        let w2 = std::ptr::with_exposed_provenance_mut::<c_void>(w2_addr);
        // SAFETY: `vm_p`, `w1`, `w2` remain alive until this thread joins below.
        unsafe {
            let invoke = &*(*vm_p);
            let mut env_raw: *mut c_void = null_mut();
            assert_eq!(
                (invoke.attach_current_thread)(vm_p, &raw mut env_raw, null_mut()),
                JNI_OK
            );
            let env = env_raw.cast::<JNIEnv>();
            let fns = &*(*env);
            while !stop_probe.load(std::sync::atomic::Ordering::Acquire) {
                assert_eq!((fns.is_same_object)(env, w1, w2), JNI_TRUE);
                if (fns.is_same_object)(env, w1, null_mut()) == JNI_TRUE {
                    break;
                }
                std::thread::yield_now();
            }
            assert_eq!((invoke.detach_current_thread)(vm_p), JNI_OK);
        }
    });

    for _ in 0..8 {
        vm.garbage_collector().collect_full()?;
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    }
    stop.store(true, std::sync::atomic::Ordering::Release);
    probe_thread.join().expect("probe thread join");

    // SAFETY: `vm_ptr`, `w1_addr`, and `w2_addr` remain valid until `DeleteWeakGlobalRef`.
    unsafe {
        let invoke = &*(*vm_ptr);
        let mut env_raw: *mut c_void = null_mut();
        assert_eq!(
            (invoke.attach_current_thread)(vm_ptr, &raw mut env_raw, null_mut()),
            JNI_OK
        );
        let env = env_raw.cast::<JNIEnv>();
        let fns = &*(*env);
        let w1 = std::ptr::with_exposed_provenance_mut::<c_void>(w1_addr);
        let w2 = std::ptr::with_exposed_provenance_mut::<c_void>(w2_addr);
        assert_eq!(
            (fns.is_same_object)(env, w1, null_mut()),
            JNI_TRUE,
            "continuous IsSameObject(jweak, NULL) must not resurrect referent"
        );
        assert_eq!((fns.is_same_object)(env, w2, null_mut()), JNI_TRUE);
        assert_eq!((fns.is_same_object)(env, w1, w2), JNI_TRUE);
        (fns.delete_weak_global_ref)(env, w1);
        (fns.delete_weak_global_ref)(env, w2);
        assert_eq!((invoke.detach_current_thread)(vm_ptr), JNI_OK);
    }

    Ok(())
}
