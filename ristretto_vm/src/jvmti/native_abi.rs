//! C-ABI `JavaVM` / `jvmtiEnv` bridge for loading native `-agentpath` and `-agentlib` JVMTI
//! shared libraries on non-WASM platforms.

use super::capabilities::JvmtiCapabilities;
use super::env::{JVMTI_VERSION_1_2, JVMTI_VERSION_21, JvmtiEnv};
use super::error::JvmtiError;
use super::events::{JvmtiEvent, JvmtiEventCallbacks, JvmtiEventData};
use super::manager::JvmtiManager;
use crate::Error::ConfigurationError;
use crate::{Result, VM};
use libc::{c_char, c_int, c_uchar, c_void};
use libloading::Library;
use parking_lot::{Condvar, Mutex};
use ristretto_types::{JvmtiAgentKind, JvmtiAgentSpec};
use std::ffi::{CStr, CString};
use std::fmt::{self, Debug, Formatter};
use std::path::PathBuf;
use std::ptr::{self, null, null_mut};
use std::sync::{Arc, Weak};
use std::thread::ThreadId;

const JNI_OK: c_int = 0;
const JNI_ERR: c_int = -1;
const JNI_EVERSION: c_int = -3;

const JVMTI_VERSION_MASK_MAJOR: u32 = 0x3000_0000;
const JVMTI_ENABLE: c_int = 1;
const JVMTI_JLOCATION_JVMBCI: c_int = 1;

type AgentOnLoadFn = unsafe extern "system" fn(
    vm: *mut c_void,
    options: *mut c_char,
    reserved: *mut c_void,
) -> c_int;
type AgentOnUnloadFn = unsafe extern "system" fn(vm: *mut c_void);

/// C-ABI `JNIInvokeInterface_` function table.
#[repr(C)]
struct JniInvokeInterface {
    reserved0: *mut c_void,
    reserved1: *mut c_void,
    reserved2: *mut c_void,
    destroy_java_vm: unsafe extern "system" fn(*mut c_void) -> c_int,
    attach_current_thread:
        unsafe extern "system" fn(*mut c_void, *mut *mut c_void, *mut c_void) -> c_int,
    detach_current_thread: unsafe extern "system" fn(*mut c_void) -> c_int,
    get_env: unsafe extern "system" fn(*mut c_void, *mut *mut c_void, c_int) -> c_int,
    attach_current_thread_as_daemon:
        unsafe extern "system" fn(*mut c_void, *mut *mut c_void, *mut c_void) -> c_int,
}

/// C-ABI `jvmtiCapabilities` (16 bytes / four 32-bit words).
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RawJvmtiCapabilities {
    words: [u32; 4],
}

/// C-ABI `jvmtiEventCallbacks` subset matching offsets from `jvmti.h` (events 50..88).
#[repr(C)]
#[derive(Clone, Copy)]
struct RawJvmtiEventCallbacks {
    vm_init: Option<unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void)>,
    vm_death: Option<unsafe extern "system" fn(*mut c_void, *mut c_void)>,
    thread_start: Option<unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void)>,
    thread_end: Option<unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void)>,
    class_file_load_hook: *const c_void,
    class_load: *const c_void,
    class_prepare: *const c_void,
    vm_start: Option<unsafe extern "system" fn(*mut c_void, *mut c_void)>,
    rest: [*const c_void; 31],
}

impl Default for RawJvmtiEventCallbacks {
    fn default() -> Self {
        Self {
            vm_init: None,
            vm_death: None,
            thread_start: None,
            thread_end: None,
            class_file_load_hook: null(),
            class_load: null(),
            class_prepare: null(),
            vm_start: None,
            rest: [null(); 31],
        }
    }
}

/// Exact 156-slot C-ABI `jvmtiInterface_1_` function table matching standard `jvmti.h`.
#[repr(C)]
struct JvmtiInterfaceTable {
    slots: [*const c_void; 156],
}

#[expect(
    unsafe_code,
    reason = "Static table of immutable C-ABI function pointers is safe to send and share across threads"
)]
// SAFETY: `JvmtiInterfaceTable` only contains immutable static function pointers.
unsafe impl Send for JvmtiInterfaceTable {}

#[expect(
    unsafe_code,
    reason = "Static table of immutable C-ABI function pointers is safe to share across threads"
)]
// SAFETY: `JvmtiInterfaceTable` only contains immutable static function pointers.
unsafe impl Sync for JvmtiInterfaceTable {}

#[expect(
    unsafe_code,
    reason = "Static JNIInvokeInterface_ table contains only immutable function pointers"
)]
// SAFETY: `JniInvokeInterface` only contains immutable static function pointers.
unsafe impl Sync for JniInvokeInterface {}

/// Heap-allocated `JavaVM` struct whose first field is `*const JniInvokeInterface` so C agents can
/// invoke `(*vm)->GetEnv(vm, &penv, version)`.
#[repr(C)]
struct NativeJavaVmBox {
    functions: *const JniInvokeInterface,
    vm: Weak<VM>,
    manager: Arc<JvmtiManager>,
    envs: Mutex<Vec<usize>>,
}

/// Heap-allocated `jvmtiEnv` struct whose first field is `*const JvmtiInterfaceTable` so C agents
/// can invoke `(*jvmti)->GetVersionNumber(jvmti, &ver)` etc.
#[repr(C)]
struct NativeJvmtiEnvBox {
    functions: *const JvmtiInterfaceTable,
    env: JvmtiEnv,
    callbacks: Mutex<RawJvmtiEventCallbacks>,
}

/// Raw monitor backing `CreateRawMonitor` / `RawMonitorEnter` / `RawMonitorWait`.
#[derive(Default)]
struct RawMonitor {
    _name: String,
    ownership: Mutex<MonitorOwnership>,
    entrants: Condvar,
    waiters: Condvar,
}

#[derive(Default)]
struct MonitorOwnership {
    owner: Option<ThreadId>,
    depth: usize,
}

impl RawMonitor {
    fn enter(&self) {
        let thread = std::thread::current().id();
        let mut state = self.ownership.lock();
        self.entrants
            .wait_while(&mut state, |s| s.owner.is_some_and(|id| id != thread));
        state.owner = Some(thread);
        state.depth += 1;
    }

    fn exit(&self) -> JvmtiError {
        let mut state = self.ownership.lock();
        if state.owner != Some(std::thread::current().id()) {
            return JvmtiError::NotMonitorOwner;
        }
        state.depth -= 1;
        if state.depth == 0 {
            state.owner = None;
            self.entrants.notify_one();
        }
        JvmtiError::None
    }

    fn wait(&self, millis: i64) -> JvmtiError {
        let thread = std::thread::current().id();
        let mut state = self.ownership.lock();
        if state.owner != Some(thread) {
            return JvmtiError::NotMonitorOwner;
        }
        let depth = std::mem::take(&mut state.depth);
        state.owner = None;
        self.entrants.notify_one();
        if millis > 0 {
            self.waiters.wait_for(
                &mut state,
                std::time::Duration::from_millis(millis.unsigned_abs()),
            );
        } else {
            self.waiters.wait(&mut state);
        }
        self.entrants.wait_while(&mut state, |s| s.owner.is_some());
        state.owner = Some(thread);
        state.depth = depth;
        JvmtiError::None
    }

    fn notify(&self, all: bool) -> JvmtiError {
        let state = self.ownership.lock();
        if state.owner != Some(std::thread::current().id()) {
            return JvmtiError::NotMonitorOwner;
        }
        if all {
            self.waiters.notify_all();
        } else {
            self.waiters.notify_one();
        }
        JvmtiError::None
    }
}

static JNI_INVOKE_INTERFACE: JniInvokeInterface = JniInvokeInterface {
    reserved0: null_mut(),
    reserved1: null_mut(),
    reserved2: null_mut(),
    destroy_java_vm: jni_destroy_java_vm,
    attach_current_thread: jni_attach_current_thread,
    detach_current_thread: jni_detach_current_thread,
    get_env: jni_get_env,
    attach_current_thread_as_daemon: jni_attach_current_thread,
};

fn build_jvmti_interface_table() -> JvmtiInterfaceTable {
    let stub = jvmti_not_available as *const c_void;
    let mut slots = [stub; 156];
    // Reserved slots per `jvmti.h` (1-indexed -> 0-indexed).
    slots[0] = null(); // 1: reserved1
    slots[104] = null(); // 105: reserved105
    slots[112] = null(); // 113: reserved113
    slots[116] = null(); // 117: reserved117
    slots[140] = null(); // 141: reserved141

    // Implemented C-ABI JVMTI functions (1-indexed slot N -> index N - 1).
    slots[1] = jvmti_set_event_notification_mode as *const c_void; // 2
    slots[3] = jvmti_get_all_threads as *const c_void; // 4
    slots[30] = jvmti_create_raw_monitor as *const c_void; // 31
    slots[31] = jvmti_destroy_raw_monitor as *const c_void; // 32
    slots[32] = jvmti_raw_monitor_enter as *const c_void; // 33
    slots[33] = jvmti_raw_monitor_exit as *const c_void; // 34
    slots[34] = jvmti_raw_monitor_wait as *const c_void; // 35
    slots[35] = jvmti_raw_monitor_notify as *const c_void; // 36
    slots[36] = jvmti_raw_monitor_notify_all as *const c_void; // 37
    slots[45] = jvmti_allocate as *const c_void; // 46
    slots[46] = jvmti_deallocate as *const c_void; // 47
    slots[47] = jvmti_get_class_signature as *const c_void; // 48
    slots[49] = jvmti_get_source_file_name as *const c_void; // 50
    slots[77] = jvmti_get_loaded_classes as *const c_void; // 78
    slots[87] = jvmti_get_version_number as *const c_void; // 88
    slots[88] = jvmti_get_capabilities as *const c_void; // 89
    slots[107] = jvmti_force_garbage_collection as *const c_void; // 108
    slots[121] = jvmti_set_event_callbacks as *const c_void; // 122
    slots[126] = jvmti_dispose_environment as *const c_void; // 127
    slots[127] = jvmti_get_error_name as *const c_void; // 128
    slots[128] = jvmti_get_jlocation_format as *const c_void; // 129
    slots[129] = jvmti_get_system_properties as *const c_void; // 130
    slots[130] = jvmti_get_system_property as *const c_void; // 131
    slots[131] = jvmti_set_system_property as *const c_void; // 132
    slots[132] = jvmti_get_phase as *const c_void; // 133
    slots[139] = jvmti_get_potential_capabilities as *const c_void; // 140
    slots[141] = jvmti_add_capabilities as *const c_void; // 142
    slots[142] = jvmti_relinquish_capabilities as *const c_void; // 143
    slots[143] = jvmti_get_available_processors as *const c_void; // 144
    slots[146] = jvmti_get_environment_local_storage as *const c_void; // 147
    slots[147] = jvmti_set_environment_local_storage as *const c_void; // 148

    JvmtiInterfaceTable { slots }
}

static JVMTI_INTERFACE_TABLE: std::sync::LazyLock<JvmtiInterfaceTable> =
    std::sync::LazyLock::new(build_jvmti_interface_table);

/// Loaded native JVMTI agent library owned by [`JvmtiManager`].
pub(crate) struct LoadedNativeAgent {
    path: PathBuf,
    library: Library,
    vm_box: usize,
}

impl Debug for LoadedNativeAgent {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoadedNativeAgent")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl LoadedNativeAgent {
    /// Loads a native JVMTI agent library described by `spec`, constructs a `JavaVM` C-ABI
    /// interface, and invokes `Agent_OnLoad`.
    ///
    /// # Errors
    /// Returns [`ConfigurationError`] if the shared library cannot be loaded, lacks
    /// `Agent_OnLoad`, or `Agent_OnLoad` returns a non-zero status code.
    pub(crate) fn load(
        vm: &Arc<VM>,
        manager: &Arc<JvmtiManager>,
        spec: &JvmtiAgentSpec,
    ) -> Result<Self> {
        let path = resolve_agent_library_path(vm, spec);
        #[expect(
            unsafe_code,
            reason = "loading user-configured native JVMTI agent shared library via libloading"
        )]
        // SAFETY: `Library::new` opens a platform dynamic library specified by `-agentpath`/`-agentlib`.
        let library = unsafe { Library::new(&path) }.map_err(|error| {
            ConfigurationError(format!(
                "Failed to load native JVMTI agent '{}': {error}",
                path.display()
            ))
        })?;

        let vm_box = Box::into_raw(Box::new(NativeJavaVmBox {
            functions: &raw const JNI_INVOKE_INTERFACE,
            vm: Arc::downgrade(vm),
            manager: manager.clone(),
            envs: Mutex::new(Vec::new()),
        }));

        let options_cstr = spec
            .options()
            .map(|opts| {
                CString::new(opts).map_err(|_| {
                    ConfigurationError("Native agent options contain interior NUL byte".to_owned())
                })
            })
            .transpose()?;

        #[expect(
            unsafe_code,
            reason = "resolving and invoking standard JVMTI Agent_OnLoad C entry point"
        )]
        // SAFETY: `Agent_OnLoad` has standard C-ABI signature `jint(JavaVM*, char*, void*)`.
        // `vm_box` is a valid heap-allocated `NativeJavaVmBox` with `functions` as first field,
        // and `options_ptr` is either NULL or a valid NUL-terminated C string alive for the call.
        let status = unsafe {
            let on_load: libloading::Symbol<'_, AgentOnLoadFn> =
                library.get(b"Agent_OnLoad\0").map_err(|error| {
                    drop(Box::from_raw(vm_box));
                    ConfigurationError(format!(
                        "Native agent '{}' missing Agent_OnLoad symbol: {error}",
                        path.display()
                    ))
                })?;
            let options_ptr = options_cstr
                .as_ref()
                .map_or(null_mut(), |c| c.as_ptr().cast_mut());
            on_load(vm_box.cast(), options_ptr, null_mut())
        };

        if status != 0 {
            let agent = Self {
                path: path.clone(),
                library,
                vm_box: vm_box as usize,
            };
            agent.unload();
            return Err(ConfigurationError(format!(
                "Native agent '{}' Agent_OnLoad failed with status {status}",
                path.display()
            )));
        }

        Ok(Self {
            path,
            library,
            vm_box: vm_box as usize,
        })
    }

    /// Invokes optional `Agent_OnUnload` and frees all C-ABI `jvmtiEnv` and `JavaVM` allocations.
    pub(crate) fn unload(self) {
        let vm_box = self.vm_box as *mut NativeJavaVmBox;
        #[expect(
            unsafe_code,
            reason = "invoking optional JVMTI Agent_OnUnload and releasing C-ABI heap boxes"
        )]
        // SAFETY: `self` owns `vm_box` and `self.library`; `Agent_OnUnload` runs before freeing
        // `vm_box` and any allocated `NativeJvmtiEnvBox` environments.
        unsafe {
            if let Ok(on_unload) = self.library.get::<AgentOnUnloadFn>(b"Agent_OnUnload\0") {
                on_unload(vm_box.cast());
            }
            let boxed = Box::from_raw(vm_box);
            let envs: Vec<usize> = boxed.envs.lock().drain(..).collect();
            for env_addr in envs {
                let env_ptr = env_addr as *mut NativeJvmtiEnvBox;
                if !env_ptr.is_null() {
                    let env_box = Box::from_raw(env_ptr);
                    env_box.env.dispose();
                }
            }
            drop(boxed);
        }
        drop(self.library);
    }
}

fn resolve_agent_library_path(vm: &VM, spec: &JvmtiAgentSpec) -> PathBuf {
    match spec.kind() {
        JvmtiAgentKind::Path(path) => path.clone(),
        JvmtiAgentKind::Library(name) => {
            let lib_file = platform_shared_lib_name(name);
            let candidates = [
                vm.java_home().join("lib").join(&lib_file),
                vm.java_home().join("bin").join(&lib_file),
                PathBuf::from(&lib_file),
            ];
            for candidate in &candidates {
                if candidate.exists() {
                    return candidate.clone();
                }
            }
            PathBuf::from(lib_file)
        }
    }
}

fn platform_shared_lib_name(name: &str) -> String {
    #[cfg(target_os = "macos")]
    {
        format!("lib{name}.dylib")
    }
    #[cfg(target_os = "windows")]
    {
        format!("{name}.dll")
    }
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        format!("lib{name}.so")
    }
}

#[expect(unsafe_code, reason = "C-ABI JNIInvokeInterface_ trampoline")]
unsafe extern "system" fn jni_destroy_java_vm(_vm: *mut c_void) -> c_int {
    JNI_OK
}

#[expect(unsafe_code, reason = "C-ABI JNIInvokeInterface_ trampoline")]
unsafe extern "system" fn jni_attach_current_thread(
    _vm: *mut c_void,
    penv: *mut *mut c_void,
    _args: *mut c_void,
) -> c_int {
    if !penv.is_null() {
        // SAFETY: caller provided non-null output pointer.
        unsafe {
            *penv = null_mut();
        }
    }
    JNI_OK
}

#[expect(unsafe_code, reason = "C-ABI JNIInvokeInterface_ trampoline")]
unsafe extern "system" fn jni_detach_current_thread(_vm: *mut c_void) -> c_int {
    JNI_OK
}

#[expect(unsafe_code, reason = "C-ABI JavaVM::GetEnv returning a jvmtiEnv*")]
#[expect(
    clippy::cast_sign_loss,
    reason = "JVMTI version bitmask uses unsigned hex constants passed as jint"
)]
unsafe extern "system" fn jni_get_env(
    vm_ptr: *mut c_void,
    penv: *mut *mut c_void,
    version: c_int,
) -> c_int {
    if vm_ptr.is_null() || penv.is_null() {
        return JNI_ERR;
    }
    let version_u32 = version as u32;
    if (version_u32 & 0xF000_0000) != JVMTI_VERSION_MASK_MAJOR
        || !(0x3001_0000..=0x3019_FFFF).contains(&version_u32)
    {
        // SAFETY: `penv` was checked non-null above.
        unsafe {
            *penv = null_mut();
        }
        return JNI_EVERSION;
    }
    // SAFETY: `vm_ptr` was allocated as `NativeJavaVmBox` in `LoadedNativeAgent::load`.
    let vm_box = unsafe { &*vm_ptr.cast::<NativeJavaVmBox>() };
    let env = JvmtiEnv::new(vm_box.vm.clone(), vm_box.manager.clone());
    let table_ptr: *const JvmtiInterfaceTable = ptr::from_ref(&*JVMTI_INTERFACE_TABLE);
    let env_box = Box::into_raw(Box::new(NativeJvmtiEnvBox {
        functions: table_ptr,
        env,
        callbacks: Mutex::new(RawJvmtiEventCallbacks::default()),
    }));
    vm_box.envs.lock().push(env_box as usize);
    // SAFETY: `penv` was checked non-null above.
    unsafe {
        *penv = env_box.cast();
    }
    JNI_OK
}

#[expect(
    unsafe_code,
    reason = "C-ABI fallback stub for unimplemented JVMTI slots"
)]
unsafe extern "system" fn jvmti_not_available(_env: *mut c_void) -> c_int {
    JvmtiError::NotAvailable.code()
}

#[expect(unsafe_code, reason = "validating non-null jvmtiEnv* pointer")]
unsafe fn env_ref<'a>(env_ptr: *mut c_void) -> std::result::Result<&'a NativeJvmtiEnvBox, c_int> {
    if env_ptr.is_null() {
        return Err(JvmtiError::InvalidEnvironment.code());
    }
    // SAFETY: `env_ptr` was produced by `jni_get_env` as a boxed `NativeJvmtiEnvBox`.
    Ok(unsafe { &*env_ptr.cast::<NativeJvmtiEnvBox>() })
}

#[expect(
    unsafe_code,
    reason = "allocating JVMTI-managed buffer via libc::malloc"
)]
fn alloc_c_bytes(size: usize) -> Option<*mut c_uchar> {
    let alloc_size = size.max(1);
    // SAFETY: `libc::malloc` returns either null or a valid heap allocation of `alloc_size` bytes.
    let ptr = unsafe { libc::malloc(alloc_size) };
    if ptr.is_null() {
        return None;
    }
    // SAFETY: `ptr` is valid for `alloc_size` writable bytes.
    unsafe {
        ptr::write_bytes(ptr, 0, alloc_size);
    }
    Some(ptr.cast())
}

#[expect(
    unsafe_code,
    reason = "allocating JVMTI-managed NUL-terminated C string"
)]
fn alloc_c_string(text: &str) -> Option<*mut c_char> {
    let bytes = text.as_bytes();
    let ptr = alloc_c_bytes(bytes.len() + 1)?;
    // SAFETY: `ptr` has space for `bytes.len() + 1` bytes and is already zero-terminated.
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
    }
    Some(ptr.cast())
}

#[expect(unsafe_code, reason = "C-ABI jvmtiEnv::Allocate")]
unsafe extern "system" fn jvmti_allocate(
    env_ptr: *mut c_void,
    size: i64,
    mem_ptr: *mut *mut c_uchar,
) -> c_int {
    // SAFETY: `env_ptr` is the `jvmtiEnv*` handed to the native agent by `GetEnv`.
    if let Err(code) = unsafe { env_ref(env_ptr) } {
        return code;
    }
    if mem_ptr.is_null() {
        return JvmtiError::NullPointer.code();
    }
    let Ok(size) = usize::try_from(size) else {
        return JvmtiError::IllegalArgument.code();
    };
    if size == 0 {
        // SAFETY: `mem_ptr` was checked non-null above.
        unsafe {
            *mem_ptr = null_mut();
        }
        return JvmtiError::None.code();
    }
    match alloc_c_bytes(size) {
        Some(ptr) => {
            // SAFETY: `mem_ptr` was checked non-null above.
            unsafe {
                *mem_ptr = ptr;
            }
            JvmtiError::None.code()
        }
        None => JvmtiError::OutOfMemory.code(),
    }
}

#[expect(unsafe_code, reason = "C-ABI jvmtiEnv::Deallocate")]
unsafe extern "system" fn jvmti_deallocate(env_ptr: *mut c_void, mem: *mut c_uchar) -> c_int {
    // SAFETY: `env_ptr` is the `jvmtiEnv*` handed to the native agent by `GetEnv`.
    if let Err(code) = unsafe { env_ref(env_ptr) } {
        return code;
    }
    if !mem.is_null() {
        // SAFETY: `mem` was allocated by `jvmti_allocate` / `alloc_c_bytes` using `libc::malloc`.
        unsafe {
            libc::free(mem.cast());
        }
    }
    JvmtiError::None.code()
}

#[expect(unsafe_code, reason = "C-ABI jvmtiEnv::GetVersionNumber")]
#[expect(
    clippy::cast_possible_wrap,
    reason = "JVMTI version bitmask is passed as signed jint"
)]
unsafe extern "system" fn jvmti_get_version_number(
    env_ptr: *mut c_void,
    version_ptr: *mut c_int,
) -> c_int {
    // SAFETY: `env_ptr` is the `jvmtiEnv*` handed to the native agent by `GetEnv`.
    let Ok(env_box) = (unsafe { env_ref(env_ptr) }) else {
        return JvmtiError::InvalidEnvironment.code();
    };
    if version_ptr.is_null() {
        return JvmtiError::NullPointer.code();
    }
    let _ = JVMTI_VERSION_1_2;
    let version = env_box.env.version().max(JVMTI_VERSION_21);
    // SAFETY: `version_ptr` was checked non-null above.
    unsafe {
        *version_ptr = version as c_int;
    }
    JvmtiError::None.code()
}

#[expect(unsafe_code, reason = "C-ABI jvmtiEnv::GetPhase")]
unsafe extern "system" fn jvmti_get_phase(env_ptr: *mut c_void, phase_ptr: *mut c_int) -> c_int {
    // SAFETY: `env_ptr` is the `jvmtiEnv*` handed to the native agent by `GetEnv`.
    let Ok(env_box) = (unsafe { env_ref(env_ptr) }) else {
        return JvmtiError::InvalidEnvironment.code();
    };
    if phase_ptr.is_null() {
        return JvmtiError::NullPointer.code();
    }
    // SAFETY: `phase_ptr` was checked non-null above.
    unsafe {
        *phase_ptr = c_int::from(env_box.env.phase() as u8);
    }
    JvmtiError::None.code()
}

#[expect(unsafe_code, reason = "C-ABI jvmtiEnv::GetCapabilities")]
unsafe extern "system" fn jvmti_get_capabilities(
    env_ptr: *mut c_void,
    capabilities_ptr: *mut RawJvmtiCapabilities,
) -> c_int {
    // SAFETY: `env_ptr` is the `jvmtiEnv*` handed to the native agent by `GetEnv`.
    let Ok(env_box) = (unsafe { env_ref(env_ptr) }) else {
        return JvmtiError::InvalidEnvironment.code();
    };
    if capabilities_ptr.is_null() {
        return JvmtiError::NullPointer.code();
    }
    let words = env_box.env.capabilities().to_raw_words();
    // SAFETY: `capabilities_ptr` was checked non-null above.
    unsafe {
        *capabilities_ptr = RawJvmtiCapabilities { words };
    }
    JvmtiError::None.code()
}

#[expect(unsafe_code, reason = "C-ABI jvmtiEnv::GetPotentialCapabilities")]
unsafe extern "system" fn jvmti_get_potential_capabilities(
    env_ptr: *mut c_void,
    capabilities_ptr: *mut RawJvmtiCapabilities,
) -> c_int {
    // SAFETY: `env_ptr` is the `jvmtiEnv*` handed to the native agent by `GetEnv`.
    let Ok(env_box) = (unsafe { env_ref(env_ptr) }) else {
        return JvmtiError::InvalidEnvironment.code();
    };
    if capabilities_ptr.is_null() {
        return JvmtiError::NullPointer.code();
    }
    let words = env_box.env.potential_capabilities().to_raw_words();
    // SAFETY: `capabilities_ptr` was checked non-null above.
    unsafe {
        *capabilities_ptr = RawJvmtiCapabilities { words };
    }
    JvmtiError::None.code()
}

#[expect(unsafe_code, reason = "C-ABI jvmtiEnv::AddCapabilities")]
unsafe extern "system" fn jvmti_add_capabilities(
    env_ptr: *mut c_void,
    capabilities_ptr: *const RawJvmtiCapabilities,
) -> c_int {
    // SAFETY: `env_ptr` is the `jvmtiEnv*` handed to the native agent by `GetEnv`.
    let Ok(env_box) = (unsafe { env_ref(env_ptr) }) else {
        return JvmtiError::InvalidEnvironment.code();
    };
    if capabilities_ptr.is_null() {
        return JvmtiError::NullPointer.code();
    }
    // SAFETY: `capabilities_ptr` was checked non-null above.
    let raw = unsafe { *capabilities_ptr };
    let caps = JvmtiCapabilities::from_raw_words(raw.words);
    match env_box.env.add_capabilities(caps) {
        Ok(()) => JvmtiError::None.code(),
        Err(error) => error.code(),
    }
}

#[expect(unsafe_code, reason = "C-ABI jvmtiEnv::RelinquishCapabilities")]
unsafe extern "system" fn jvmti_relinquish_capabilities(
    env_ptr: *mut c_void,
    capabilities_ptr: *const RawJvmtiCapabilities,
) -> c_int {
    // SAFETY: `env_ptr` is the `jvmtiEnv*` handed to the native agent by `GetEnv`.
    let Ok(env_box) = (unsafe { env_ref(env_ptr) }) else {
        return JvmtiError::InvalidEnvironment.code();
    };
    if capabilities_ptr.is_null() {
        return JvmtiError::NullPointer.code();
    }
    // SAFETY: `capabilities_ptr` was checked non-null above.
    let raw = unsafe { *capabilities_ptr };
    let caps = JvmtiCapabilities::from_raw_words(raw.words);
    env_box.env.relinquish_capabilities(caps);
    JvmtiError::None.code()
}

#[expect(unsafe_code, reason = "C-ABI jvmtiEnv::SetEventCallbacks")]
unsafe extern "system" fn jvmti_set_event_callbacks(
    env_ptr: *mut c_void,
    callbacks_ptr: *const c_void,
    size_of_callbacks: c_int,
) -> c_int {
    // SAFETY: `env_ptr` is the `jvmtiEnv*` handed to the native agent by `GetEnv`.
    let Ok(env_box) = (unsafe { env_ref(env_ptr) }) else {
        return JvmtiError::InvalidEnvironment.code();
    };
    if size_of_callbacks < 0 {
        return JvmtiError::IllegalArgument.code();
    }
    let mut parsed = RawJvmtiEventCallbacks::default();
    if !callbacks_ptr.is_null() && size_of_callbacks > 0 {
        let copy_len = usize::try_from(size_of_callbacks)
            .unwrap_or(0)
            .min(size_of::<RawJvmtiEventCallbacks>());
        // SAFETY: `callbacks_ptr` points to `size_of_callbacks` readable bytes provided by agent.
        unsafe {
            ptr::copy_nonoverlapping(
                callbacks_ptr.cast::<u8>(),
                (&raw mut parsed).cast::<u8>(),
                copy_len,
            );
        }
    }
    *env_box.callbacks.lock() = parsed;

    let raw_env_addr = env_ptr as usize;
    let rust_callbacks = JvmtiEventCallbacks::with_handler(move |event| {
        let env_raw = raw_env_addr as *mut c_void;
        match event {
            JvmtiEventData::VmStart { .. } => {
                if let Some(cb) = parsed.vm_start {
                    // SAFETY: agent registered a valid C callback function pointer.
                    unsafe {
                        cb(env_raw, null_mut());
                    }
                }
            }
            JvmtiEventData::VmInit { .. } => {
                if let Some(cb) = parsed.vm_init {
                    // SAFETY: agent registered a valid C callback function pointer.
                    unsafe {
                        cb(env_raw, null_mut(), null_mut());
                    }
                }
            }
            JvmtiEventData::VmDeath => {
                if let Some(cb) = parsed.vm_death {
                    // SAFETY: agent registered a valid C callback function pointer.
                    unsafe {
                        cb(env_raw, null_mut());
                    }
                }
            }
            JvmtiEventData::ThreadStart { .. } => {
                if let Some(cb) = parsed.thread_start {
                    // SAFETY: agent registered a valid C callback function pointer.
                    unsafe {
                        cb(env_raw, null_mut(), null_mut());
                    }
                }
            }
            JvmtiEventData::ThreadEnd { .. } => {
                if let Some(cb) = parsed.thread_end {
                    // SAFETY: agent registered a valid C callback function pointer.
                    unsafe {
                        cb(env_raw, null_mut(), null_mut());
                    }
                }
            }
            _ => {}
        }
    });
    env_box.env.set_event_callbacks(rust_callbacks);
    JvmtiError::None.code()
}

#[expect(unsafe_code, reason = "C-ABI jvmtiEnv::SetEventNotificationMode")]
unsafe extern "system" fn jvmti_set_event_notification_mode(
    env_ptr: *mut c_void,
    mode: c_int,
    event_type: c_int,
    _event_thread: *mut c_void,
) -> c_int {
    // SAFETY: `env_ptr` is the `jvmtiEnv*` handed to the native agent by `GetEnv`.
    let Ok(env_box) = (unsafe { env_ref(env_ptr) }) else {
        return JvmtiError::InvalidEnvironment.code();
    };
    let Some(event) = JvmtiEvent::from_code(event_type) else {
        return JvmtiError::InvalidEventType.code();
    };
    let enabled = mode == JVMTI_ENABLE;
    match env_box
        .env
        .set_event_notification_mode(enabled, event, None)
    {
        Ok(()) => JvmtiError::None.code(),
        Err(error) => error.code(),
    }
}

#[expect(unsafe_code, reason = "C-ABI jvmtiEnv::DisposeEnvironment")]
unsafe extern "system" fn jvmti_dispose_environment(env_ptr: *mut c_void) -> c_int {
    // SAFETY: `env_ptr` is the `jvmtiEnv*` handed to the native agent by `GetEnv`.
    let Ok(env_box) = (unsafe { env_ref(env_ptr) }) else {
        return JvmtiError::InvalidEnvironment.code();
    };
    env_box.env.dispose();
    JvmtiError::None.code()
}

#[expect(unsafe_code, reason = "C-ABI jvmtiEnv::GetErrorName")]
unsafe extern "system" fn jvmti_get_error_name(
    env_ptr: *mut c_void,
    error: c_int,
    name_ptr: *mut *mut c_char,
) -> c_int {
    // SAFETY: `env_ptr` is the `jvmtiEnv*` handed to the native agent by `GetEnv`.
    if let Err(code) = unsafe { env_ref(env_ptr) } {
        return code;
    }
    if name_ptr.is_null() {
        return JvmtiError::NullPointer.code();
    }
    let Some(err) = JvmtiError::from_code(error) else {
        return JvmtiError::IllegalArgument.code();
    };
    match alloc_c_string(err.name()) {
        Some(cstr) => {
            // SAFETY: `name_ptr` was checked non-null above.
            unsafe {
                *name_ptr = cstr;
            }
            JvmtiError::None.code()
        }
        None => JvmtiError::OutOfMemory.code(),
    }
}

#[expect(unsafe_code, reason = "C-ABI jvmtiEnv::GetJLocationFormat")]
unsafe extern "system" fn jvmti_get_jlocation_format(
    env_ptr: *mut c_void,
    format_ptr: *mut c_int,
) -> c_int {
    // SAFETY: `env_ptr` is the `jvmtiEnv*` handed to the native agent by `GetEnv`.
    if let Err(code) = unsafe { env_ref(env_ptr) } {
        return code;
    }
    if format_ptr.is_null() {
        return JvmtiError::NullPointer.code();
    }
    // SAFETY: `format_ptr` was checked non-null above.
    unsafe {
        *format_ptr = JVMTI_JLOCATION_JVMBCI;
    }
    JvmtiError::None.code()
}

#[expect(unsafe_code, reason = "C-ABI jvmtiEnv::GetSystemProperties")]
#[expect(
    clippy::cast_ptr_alignment,
    reason = "libc::malloc returns max-aligned heap memory suitable for pointer arrays"
)]
unsafe extern "system" fn jvmti_get_system_properties(
    env_ptr: *mut c_void,
    count_ptr: *mut c_int,
    property_ptr: *mut *mut *mut c_char,
) -> c_int {
    // SAFETY: `env_ptr` is the `jvmtiEnv*` handed to the native agent by `GetEnv`.
    let Ok(env_box) = (unsafe { env_ref(env_ptr) }) else {
        return JvmtiError::InvalidEnvironment.code();
    };
    if count_ptr.is_null() || property_ptr.is_null() {
        return JvmtiError::NullPointer.code();
    }
    let keys = match env_box.env.get_system_properties() {
        Ok(keys) => keys,
        Err(error) => return error.code(),
    };
    let count = c_int::try_from(keys.len()).unwrap_or(c_int::MAX);
    let array_bytes = keys.len().saturating_mul(size_of::<*mut c_char>());
    let Some(raw_arr) = alloc_c_bytes(array_bytes) else {
        return JvmtiError::OutOfMemory.code();
    };
    let arr = raw_arr.cast::<*mut c_char>();
    for (idx, key) in keys.iter().enumerate() {
        let Some(cstr) = alloc_c_string(key) else {
            return JvmtiError::OutOfMemory.code();
        };
        // SAFETY: `arr` has capacity for `keys.len()` pointers.
        unsafe {
            *arr.add(idx) = cstr;
        }
    }
    // SAFETY: `count_ptr` and `property_ptr` were checked non-null above.
    unsafe {
        *count_ptr = count;
        *property_ptr = arr;
    }
    JvmtiError::None.code()
}

#[expect(unsafe_code, reason = "C-ABI jvmtiEnv::GetSystemProperty")]
unsafe extern "system" fn jvmti_get_system_property(
    env_ptr: *mut c_void,
    property: *const c_char,
    value_ptr: *mut *mut c_char,
) -> c_int {
    // SAFETY: `env_ptr` is the `jvmtiEnv*` handed to the native agent by `GetEnv`.
    let Ok(env_box) = (unsafe { env_ref(env_ptr) }) else {
        return JvmtiError::InvalidEnvironment.code();
    };
    if property.is_null() || value_ptr.is_null() {
        return JvmtiError::NullPointer.code();
    }
    // SAFETY: `property` is a non-null NUL-terminated C string from the native agent.
    let key = unsafe { CStr::from_ptr(property) }.to_string_lossy();
    match env_box.env.get_system_property(&key) {
        Ok(value) => match alloc_c_string(&value) {
            Some(cstr) => {
                // SAFETY: `value_ptr` was checked non-null above.
                unsafe {
                    *value_ptr = cstr;
                }
                JvmtiError::None.code()
            }
            None => JvmtiError::OutOfMemory.code(),
        },
        Err(error) => error.code(),
    }
}

#[expect(unsafe_code, reason = "C-ABI jvmtiEnv::SetSystemProperty")]
unsafe extern "system" fn jvmti_set_system_property(
    env_ptr: *mut c_void,
    property: *const c_char,
    value_ptr: *const c_char,
) -> c_int {
    // SAFETY: `env_ptr` is the `jvmtiEnv*` handed to the native agent by `GetEnv`.
    let Ok(env_box) = (unsafe { env_ref(env_ptr) }) else {
        return JvmtiError::InvalidEnvironment.code();
    };
    if property.is_null() {
        return JvmtiError::NullPointer.code();
    }
    // SAFETY: `property` is a non-null NUL-terminated C string.
    let key = unsafe { CStr::from_ptr(property) }.to_string_lossy();
    let value = if value_ptr.is_null() {
        None
    } else {
        // SAFETY: `value_ptr` is non-null and NUL-terminated.
        Some(unsafe { CStr::from_ptr(value_ptr) }.to_string_lossy())
    };
    match env_box.env.set_system_property(&key, value.as_deref()) {
        Ok(()) => JvmtiError::None.code(),
        Err(error) => error.code(),
    }
}

#[expect(unsafe_code, reason = "C-ABI jvmtiEnv::GetEnvironmentLocalStorage")]
unsafe extern "system" fn jvmti_get_environment_local_storage(
    env_ptr: *mut c_void,
    data_ptr: *mut *mut c_void,
) -> c_int {
    // SAFETY: `env_ptr` is the `jvmtiEnv*` handed to the native agent by `GetEnv`.
    let Ok(env_box) = (unsafe { env_ref(env_ptr) }) else {
        return JvmtiError::InvalidEnvironment.code();
    };
    if data_ptr.is_null() {
        return JvmtiError::NullPointer.code();
    }
    let data = usize::try_from(env_box.env.get_environment_local_storage()).unwrap_or(0);
    // SAFETY: `data_ptr` was checked non-null above.
    unsafe {
        *data_ptr = data as *mut c_void;
    }
    JvmtiError::None.code()
}

#[expect(unsafe_code, reason = "C-ABI jvmtiEnv::SetEnvironmentLocalStorage")]
unsafe extern "system" fn jvmti_set_environment_local_storage(
    env_ptr: *mut c_void,
    data: *const c_void,
) -> c_int {
    // SAFETY: `env_ptr` is the `jvmtiEnv*` handed to the native agent by `GetEnv`.
    let Ok(env_box) = (unsafe { env_ref(env_ptr) }) else {
        return JvmtiError::InvalidEnvironment.code();
    };
    env_box
        .env
        .set_environment_local_storage(data as usize as u64);
    JvmtiError::None.code()
}

#[expect(unsafe_code, reason = "C-ABI jvmtiEnv::ForceGarbageCollection")]
unsafe extern "system" fn jvmti_force_garbage_collection(env_ptr: *mut c_void) -> c_int {
    // SAFETY: `env_ptr` is the `jvmtiEnv*` handed to the native agent by `GetEnv`.
    let Ok(env_box) = (unsafe { env_ref(env_ptr) }) else {
        return JvmtiError::InvalidEnvironment.code();
    };
    match env_box.env.force_garbage_collection() {
        Ok(()) => JvmtiError::None.code(),
        Err(error) => error.code(),
    }
}

#[expect(unsafe_code, reason = "C-ABI jvmtiEnv::GetAvailableProcessors")]
unsafe extern "system" fn jvmti_get_available_processors(
    env_ptr: *mut c_void,
    processor_count_ptr: *mut c_int,
) -> c_int {
    // SAFETY: `env_ptr` is the `jvmtiEnv*` handed to the native agent by `GetEnv`.
    if let Err(code) = unsafe { env_ref(env_ptr) } {
        return code;
    }
    if processor_count_ptr.is_null() {
        return JvmtiError::NullPointer.code();
    }
    let count = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
    // SAFETY: `processor_count_ptr` was checked non-null above.
    unsafe {
        *processor_count_ptr = c_int::try_from(count).unwrap_or(1);
    }
    JvmtiError::None.code()
}

#[expect(unsafe_code, reason = "C-ABI jvmtiEnv::GetLoadedClasses")]
unsafe extern "system" fn jvmti_get_loaded_classes(
    env_ptr: *mut c_void,
    class_count_ptr: *mut c_int,
    classes_ptr: *mut *mut *mut c_void,
) -> c_int {
    // SAFETY: `env_ptr` is the `jvmtiEnv*` handed to the native agent by `GetEnv`.
    if let Err(code) = unsafe { env_ref(env_ptr) } {
        return code;
    }
    if class_count_ptr.is_null() || classes_ptr.is_null() {
        return JvmtiError::NullPointer.code();
    }
    // SAFETY: `class_count_ptr` and `classes_ptr` were checked non-null above.
    unsafe {
        *class_count_ptr = 0;
        *classes_ptr = null_mut();
    }
    JvmtiError::None.code()
}

#[expect(unsafe_code, reason = "C-ABI jvmtiEnv::GetAllThreads")]
unsafe extern "system" fn jvmti_get_all_threads(
    env_ptr: *mut c_void,
    threads_count_ptr: *mut c_int,
    threads_ptr: *mut *mut *mut c_void,
) -> c_int {
    // SAFETY: `env_ptr` is the `jvmtiEnv*` handed to the native agent by `GetEnv`.
    if let Err(code) = unsafe { env_ref(env_ptr) } {
        return code;
    }
    if threads_count_ptr.is_null() || threads_ptr.is_null() {
        return JvmtiError::NullPointer.code();
    }
    // SAFETY: `threads_count_ptr` and `threads_ptr` were checked non-null above.
    unsafe {
        *threads_count_ptr = 0;
        *threads_ptr = null_mut();
    }
    JvmtiError::None.code()
}

#[expect(unsafe_code, reason = "C-ABI jvmtiEnv::GetClassSignature")]
unsafe extern "system" fn jvmti_get_class_signature(
    env_ptr: *mut c_void,
    klass: *mut c_void,
    signature_ptr: *mut *mut c_char,
    generic_ptr: *mut *mut c_char,
) -> c_int {
    // SAFETY: `env_ptr` is the `jvmtiEnv*` handed to the native agent by `GetEnv`.
    if let Err(code) = unsafe { env_ref(env_ptr) } {
        return code;
    }
    if klass.is_null() {
        return JvmtiError::InvalidClass.code();
    }
    if !signature_ptr.is_null() {
        // SAFETY: `signature_ptr` was checked non-null above.
        unsafe {
            *signature_ptr = null_mut();
        }
    }
    if !generic_ptr.is_null() {
        // SAFETY: `generic_ptr` was checked non-null above.
        unsafe {
            *generic_ptr = null_mut();
        }
    }
    JvmtiError::InvalidClass.code()
}

#[expect(unsafe_code, reason = "C-ABI jvmtiEnv::GetSourceFileName")]
unsafe extern "system" fn jvmti_get_source_file_name(
    env_ptr: *mut c_void,
    klass: *mut c_void,
    source_name_ptr: *mut *mut c_char,
) -> c_int {
    // SAFETY: `env_ptr` is the `jvmtiEnv*` handed to the native agent by `GetEnv`.
    if let Err(code) = unsafe { env_ref(env_ptr) } {
        return code;
    }
    if klass.is_null() {
        return JvmtiError::InvalidClass.code();
    }
    if source_name_ptr.is_null() {
        return JvmtiError::NullPointer.code();
    }
    JvmtiError::AbsentInformation.code()
}

#[expect(unsafe_code, reason = "C-ABI jvmtiEnv::CreateRawMonitor")]
unsafe extern "system" fn jvmti_create_raw_monitor(
    env_ptr: *mut c_void,
    name: *const c_char,
    monitor_ptr: *mut *mut c_void,
) -> c_int {
    // SAFETY: `env_ptr` is the `jvmtiEnv*` handed to the native agent by `GetEnv`.
    if let Err(code) = unsafe { env_ref(env_ptr) } {
        return code;
    }
    if name.is_null() || monitor_ptr.is_null() {
        return JvmtiError::NullPointer.code();
    }
    // SAFETY: `name` is a non-null NUL-terminated C string.
    let name_str = unsafe { CStr::from_ptr(name) }
        .to_string_lossy()
        .into_owned();
    let monitor = Box::into_raw(Box::new(RawMonitor {
        _name: name_str,
        ..RawMonitor::default()
    }));
    // SAFETY: `monitor_ptr` was checked non-null above.
    unsafe {
        *monitor_ptr = monitor.cast();
    }
    JvmtiError::None.code()
}

#[expect(unsafe_code, reason = "C-ABI jvmtiEnv::DestroyRawMonitor")]
unsafe extern "system" fn jvmti_destroy_raw_monitor(
    env_ptr: *mut c_void,
    monitor: *mut c_void,
) -> c_int {
    // SAFETY: `env_ptr` is the `jvmtiEnv*` handed to the native agent by `GetEnv`.
    if let Err(code) = unsafe { env_ref(env_ptr) } {
        return code;
    }
    if monitor.is_null() {
        return JvmtiError::InvalidMonitor.code();
    }
    // SAFETY: `monitor` was allocated by `jvmti_create_raw_monitor`.
    unsafe {
        drop(Box::from_raw(monitor.cast::<RawMonitor>()));
    }
    JvmtiError::None.code()
}

#[expect(unsafe_code, reason = "C-ABI jvmtiEnv::RawMonitorEnter")]
unsafe extern "system" fn jvmti_raw_monitor_enter(
    env_ptr: *mut c_void,
    monitor: *mut c_void,
) -> c_int {
    // SAFETY: `env_ptr` is the `jvmtiEnv*` handed to the native agent by `GetEnv`.
    if let Err(code) = unsafe { env_ref(env_ptr) } {
        return code;
    }
    if monitor.is_null() {
        return JvmtiError::InvalidMonitor.code();
    }
    // SAFETY: `monitor` is a valid `RawMonitor` pointer.
    let mon = unsafe { &*monitor.cast::<RawMonitor>() };
    mon.enter();
    JvmtiError::None.code()
}

#[expect(unsafe_code, reason = "C-ABI jvmtiEnv::RawMonitorExit")]
unsafe extern "system" fn jvmti_raw_monitor_exit(
    env_ptr: *mut c_void,
    monitor: *mut c_void,
) -> c_int {
    // SAFETY: `env_ptr` is the `jvmtiEnv*` handed to the native agent by `GetEnv`.
    if let Err(code) = unsafe { env_ref(env_ptr) } {
        return code;
    }
    if monitor.is_null() {
        return JvmtiError::InvalidMonitor.code();
    }
    // SAFETY: `monitor` is a valid `RawMonitor` pointer.
    let mon = unsafe { &*monitor.cast::<RawMonitor>() };
    mon.exit().code()
}

#[expect(unsafe_code, reason = "C-ABI jvmtiEnv::RawMonitorWait")]
unsafe extern "system" fn jvmti_raw_monitor_wait(
    env_ptr: *mut c_void,
    monitor: *mut c_void,
    millis: i64,
) -> c_int {
    // SAFETY: `env_ptr` is the `jvmtiEnv*` handed to the native agent by `GetEnv`.
    if let Err(code) = unsafe { env_ref(env_ptr) } {
        return code;
    }
    if monitor.is_null() {
        return JvmtiError::InvalidMonitor.code();
    }
    // SAFETY: `monitor` is a valid `RawMonitor` pointer.
    let mon = unsafe { &*monitor.cast::<RawMonitor>() };
    mon.wait(millis).code()
}

#[expect(unsafe_code, reason = "C-ABI jvmtiEnv::RawMonitorNotify")]
unsafe extern "system" fn jvmti_raw_monitor_notify(
    env_ptr: *mut c_void,
    monitor: *mut c_void,
) -> c_int {
    // SAFETY: `env_ptr` is the `jvmtiEnv*` handed to the native agent by `GetEnv`.
    if let Err(code) = unsafe { env_ref(env_ptr) } {
        return code;
    }
    if monitor.is_null() {
        return JvmtiError::InvalidMonitor.code();
    }
    // SAFETY: `monitor` is a valid `RawMonitor` pointer.
    let mon = unsafe { &*monitor.cast::<RawMonitor>() };
    mon.notify(false).code()
}

#[expect(unsafe_code, reason = "C-ABI jvmtiEnv::RawMonitorNotifyAll")]
unsafe extern "system" fn jvmti_raw_monitor_notify_all(
    env_ptr: *mut c_void,
    monitor: *mut c_void,
) -> c_int {
    // SAFETY: `env_ptr` is the `jvmtiEnv*` handed to the native agent by `GetEnv`.
    if let Err(code) = unsafe { env_ref(env_ptr) } {
        return code;
    }
    if monitor.is_null() {
        return JvmtiError::InvalidMonitor.code();
    }
    // SAFETY: `monitor` is a valid `RawMonitor` pointer.
    let mon = unsafe { &*monitor.cast::<RawMonitor>() };
    mon.notify(true).code()
}

#[cfg(test)]
mod tests {
    use super::{JvmtiError, RawMonitor};

    #[test]
    fn raw_monitor_wait_releases_and_restores_recursive_ownership() {
        let monitor = RawMonitor::default();
        let (sent, received) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            monitor.enter();
            monitor.enter();
            scope.spawn(|| {
                assert_eq!(monitor.notify(false), JvmtiError::NotMonitorOwner);
                assert_eq!(monitor.exit(), JvmtiError::NotMonitorOwner);
                monitor.enter();
                sent.send(()).unwrap();
                assert_eq!(monitor.notify(false), JvmtiError::None);
                assert_eq!(monitor.exit(), JvmtiError::None);
            });
            assert_eq!(monitor.wait(5000), JvmtiError::None);
            let notified = received.try_recv().is_ok();
            assert_eq!(monitor.exit(), JvmtiError::None);
            assert_eq!(monitor.notify(true), JvmtiError::None);
            assert_eq!(monitor.exit(), JvmtiError::None);
            assert_eq!(monitor.exit(), JvmtiError::NotMonitorOwner);
            assert!(notified, "notifying thread entered during the wait");
        });
    }
}
