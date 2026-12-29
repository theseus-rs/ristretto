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
use ristretto_types::{JvmtiAgentKind, JvmtiAgentSpec, Thread as _};
use std::ffi::{CStr, CString};
use std::fmt::{self, Debug, Formatter};
use std::path::PathBuf;
use std::ptr::{self, null, null_mut};
use std::sync::{Arc, Weak};
use std::thread::ThreadId;

const JVMTI_ENABLE: c_int = 1;
const JVMTI_JLOCATION_JVMBCI: c_int = 1;

type AgentOnLoadFn = unsafe extern "system" fn(
    vm: *mut c_void,
    options: *mut c_char,
    reserved: *mut c_void,
) -> c_int;
type AgentOnUnloadFn = unsafe extern "system" fn(vm: *mut c_void);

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

/// Heap-allocated `jvmtiEnv` struct whose first field is `*const JvmtiInterfaceTable` so C agents
/// can invoke `(*jvmti)->GetVersionNumber(jvmti, &ver)` etc.
#[repr(C)]
struct NativeJvmtiEnvBox {
    functions: *const JvmtiInterfaceTable,
    vm: Weak<VM>,
    env: JvmtiEnv,
    callbacks: Mutex<RawJvmtiEventCallbacks>,
}

/// Allocates a C-ABI `jvmtiEnv*` backed by [`JvmtiEnv`] for callers of the unified
/// `(*JavaVM)->GetEnv(vm, &penv, JVMTI_VERSION_*)`.
pub(crate) fn create_native_jvmti_env(vm: Weak<VM>, manager: Arc<JvmtiManager>) -> *mut c_void {
    let env = JvmtiEnv::new(vm.clone(), manager);
    let table_ptr: *const JvmtiInterfaceTable = ptr::from_ref(&*JVMTI_INTERFACE_TABLE);
    let env_box = Box::into_raw(Box::new(NativeJvmtiEnvBox {
        functions: table_ptr,
        vm,
        env,
        callbacks: Mutex::new(RawJvmtiEventCallbacks::default()),
    }));
    env_box.cast()
}

/// Disposes and frees a C-ABI `jvmtiEnv*` previously allocated by [`create_native_jvmti_env`].
pub(crate) fn dispose_native_jvmti_env(env_addr: usize) {
    let env_ptr = ptr::with_exposed_provenance_mut::<NativeJvmtiEnvBox>(env_addr);
    if env_ptr.is_null() {
        return;
    }
    #[expect(
        unsafe_code,
        reason = "reclaiming C-ABI NativeJvmtiEnvBox allocated by create_native_jvmti_env"
    )]
    // SAFETY: `env_addr` came from `Box::into_raw` in `create_native_jvmti_env` and is freed once
    // during VM shutdown or failed `Agent_OnLoad` rollback. Dispose the environment BEFORE
    // asserting unique ownership via `Box::from_raw`.
    unsafe {
        (&*env_ptr).env.dispose();
        drop(Box::from_raw(env_ptr));
    }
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

/// Serializes `dlopen`/`dlclose` of native JVMTI agent libraries so OS virtual-address reuse
/// across unloading one agent and loading another always establishes a happens-before edge for
/// `ThreadSanitizer` on recycled `.bss`/`.data` pages.
static NATIVE_AGENT_DL_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn close_agent_library(library: Library) {
    let _dl_guard = NATIVE_AGENT_DL_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    drop(library);
}

/// Loaded native JVMTI agent library owned by [`JvmtiManager`].
pub(crate) struct LoadedNativeAgent {
    path: PathBuf,
    library: Option<Library>,
    java_vm_ptr: usize,
}

impl Drop for LoadedNativeAgent {
    fn drop(&mut self) {
        if let Some(library) = self.library.take() {
            close_agent_library(library);
        }
    }
}

impl Debug for LoadedNativeAgent {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoadedNativeAgent")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl LoadedNativeAgent {
    /// Loads a native JVMTI agent library described by `spec` and invokes `Agent_OnLoad` with the
    /// VM's unified `JavaVM*` interface.
    ///
    /// # Errors
    /// Returns [`ConfigurationError`] if the shared library cannot be loaded, lacks
    /// `Agent_OnLoad`, or `Agent_OnLoad` returns a non-zero status code.
    pub(crate) fn load(
        vm: &Arc<VM>,
        _manager: &Arc<JvmtiManager>,
        spec: &JvmtiAgentSpec,
    ) -> Result<Self> {
        let path = resolve_agent_library_path(vm, spec);
        let library = {
            let _dl_guard = NATIVE_AGENT_DL_LOCK
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            #[expect(
                unsafe_code,
                reason = "loading user-configured native JVMTI agent shared library via libloading"
            )]
            // SAFETY: `Library::new` opens a platform dynamic library specified by `-agentpath`/`-agentlib`.
            unsafe {
                Library::new(&path)
            }
        }
        .map_err(|error| {
            ConfigurationError(format!(
                "Failed to load native JVMTI agent '{}': {error}",
                path.display()
            ))
        })?;

        let java_vm_ptr = vm.java_vm_ptr().cast::<c_void>();
        let java_vm_addr = java_vm_ptr.expose_provenance();
        let agent = Self {
            path,
            library: Some(library),
            java_vm_ptr: java_vm_addr,
        };
        let env_scope = vm.jni_runtime().begin_jvmti_agent_load_scope();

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
        // `java_vm_ptr` is the VM's unified `JavaVM*` backed by `JniRuntime`, and `options_ptr`
        // is either NULL or a valid NUL-terminated C string alive for the call.
        let status = unsafe {
            let Some(lib) = agent.library.as_ref() else {
                return Err(ConfigurationError(
                    "Native agent library missing".to_owned(),
                ));
            };
            let on_load: libloading::Symbol<'_, AgentOnLoadFn> =
                lib.get(b"Agent_OnLoad\0").map_err(|error| {
                    ConfigurationError(format!(
                        "Native agent '{}' missing Agent_OnLoad symbol: {error}",
                        agent.path.display()
                    ))
                })?;
            let options_ptr = options_cstr
                .as_ref()
                .map_or(null_mut(), |c| c.as_ptr().cast_mut());
            on_load(java_vm_ptr, options_ptr, null_mut())
        };

        if status != 0 {
            // Per JVMTI spec, `Agent_OnUnload` MUST NOT be invoked when `Agent_OnLoad` fails.
            // Dispose only the `jvmtiEnv`s allocated by this failed `Agent_OnLoad` BEFORE dropping
            // `agent` (`dlclose`), avoiding both UAF in `Agent_OnUnload` and dangling callbacks.
            env_scope.rollback(vm.jni_runtime());
            let err_path = agent.path.display().to_string();
            drop(agent);
            return Err(ConfigurationError(format!(
                "Native agent '{err_path}' Agent_OnLoad failed with status {status}"
            )));
        }
        env_scope.commit();

        Ok(agent)
    }

    /// Invokes optional `Agent_OnUnload` and drops the agent dynamic library.
    pub(crate) fn unload(mut self) {
        let Some(library) = self.library.take() else {
            return;
        };
        let java_vm_ptr = ptr::with_exposed_provenance_mut::<c_void>(self.java_vm_ptr);
        #[expect(
            unsafe_code,
            reason = "invoking optional JVMTI Agent_OnUnload entry point"
        )]
        // SAFETY: `library` is alive and `java_vm_ptr` points to the VM's `JavaVmBox`,
        // which outlives `JvmtiManager::shutdown()` in `VM::drop`.
        unsafe {
            if let Ok(on_unload) = library.get::<AgentOnUnloadFn>(b"Agent_OnUnload\0") {
                on_unload(java_vm_ptr);
            }
        }
        close_agent_library(library);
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

    let raw_env_addr = env_ptr.expose_provenance();
    let vm_weak = env_box.vm.clone();
    let rust_callbacks = JvmtiEventCallbacks::with_handler(move |event| {
        let env_raw = ptr::with_exposed_provenance_mut::<c_void>(raw_env_addr);
        match event {
            JvmtiEventData::VmStart { thread_id } => {
                if let Some(cb) = parsed.vm_start {
                    with_callback_jni_env(&vm_weak, Some(*thread_id), None, |jni_env, _| {
                        // SAFETY: agent registered a valid C callback function pointer.
                        unsafe {
                            cb(env_raw, jni_env);
                        }
                    });
                }
            }
            JvmtiEventData::VmInit { thread_id } => {
                if let Some(cb) = parsed.vm_init {
                    with_callback_jni_env(&vm_weak, Some(*thread_id), None, |jni_env, jthread| {
                        // SAFETY: agent registered a valid C callback function pointer.
                        unsafe {
                            cb(env_raw, jni_env, jthread);
                        }
                    });
                }
            }
            JvmtiEventData::VmDeath => {
                if let Some(cb) = parsed.vm_death {
                    with_callback_jni_env(&vm_weak, None, None, |jni_env, _| {
                        // SAFETY: agent registered a valid C callback function pointer.
                        unsafe {
                            cb(env_raw, jni_env);
                        }
                    });
                }
            }
            JvmtiEventData::ThreadStart {
                thread_id,
                thread_object,
            } => {
                if let Some(cb) = parsed.thread_start {
                    with_callback_jni_env(
                        &vm_weak,
                        Some(*thread_id),
                        Some(thread_object),
                        |jni_env, jthread| {
                            // SAFETY: agent registered a valid C callback function pointer.
                            unsafe {
                                cb(env_raw, jni_env, jthread);
                            }
                        },
                    );
                }
            }
            JvmtiEventData::ThreadEnd {
                thread_id,
                thread_object,
            } => {
                if let Some(cb) = parsed.thread_end {
                    with_callback_jni_env(
                        &vm_weak,
                        Some(*thread_id),
                        Some(thread_object),
                        |jni_env, jthread| {
                            // SAFETY: agent registered a valid C callback function pointer.
                            unsafe {
                                cb(env_raw, jni_env, jthread);
                            }
                        },
                    );
                }
            }
            _ => {}
        }
    });
    env_box.env.set_event_callbacks(rust_callbacks);
    JvmtiError::None.code()
}

/// Runs a native JVMTI event callback inside a scoped `JNIEnv*` frame, also creating a local
/// `jthread` handle when a `java.lang.Thread` object is available.
fn with_callback_jni_env(
    vm_weak: &Weak<VM>,
    thread_id: Option<u64>,
    thread_object: Option<&ristretto_classloader::Value>,
    callback: impl FnOnce(*mut c_void, *mut c_void),
) {
    let Some(vm) = vm_weak.upgrade() else {
        callback(null_mut(), null_mut());
        return;
    };
    let runtime = vm.jni_runtime().clone();
    let thread = thread_id
        .and_then(|id| vm.try_thread_sync(id))
        .or_else(|| {
            let id = thread_id?;
            let vm_clone = Arc::clone(&vm);
            ristretto_intrinsics::native_library::block_on_upcall(
                runtime.tokio_handle.as_ref(),
                async move { vm_clone.thread(id).await },
            )
        })
        .or_else(|| vm.try_primordial_thread_sync())
        .or_else(|| {
            let vm_clone = Arc::clone(&vm);
            ristretto_intrinsics::native_library::block_on_upcall(
                runtime.tokio_handle.as_ref(),
                async move { vm_clone.primordial_thread().await.ok() },
            )
        });
    let Some(thread) = thread else {
        callback(null_mut(), null_mut());
        return;
    };
    let guard = runtime.enter_native_call(thread.clone());
    let jni_env_ptr = guard.env_ptr().cast::<c_void>();
    let jthread_ptr = if let Some(obj) = thread_object {
        guard.env_box().new_local_ref(obj).cast::<c_void>()
    } else if let Some(obj) = thread.try_java_object_sync() {
        guard.env_box().new_local_ref(&obj).cast::<c_void>()
    } else {
        let mut obj = None;
        thread.detach_gc_scope(&mut || {
            let thread_clone = Arc::clone(&thread);
            obj = Some(ristretto_intrinsics::native_library::block_on_upcall(
                runtime.tokio_handle.as_ref(),
                async move { thread_clone.java_object().await },
            ));
        });
        obj.as_ref().map_or(null_mut(), |v| {
            guard.env_box().new_local_ref(v).cast::<c_void>()
        })
    };
    let mut callback = Some(callback);
    thread.detach_gc_scope(&mut || {
        if let Some(cb) = callback.take() {
            cb(jni_env_ptr, jthread_ptr);
        }
    });
    // Clear any pending exception left by the JVMTI callback so dropping a reused frame restores
    // any outer JNI call's saved exception cleanly instead of leaking the callback's exception.
    let _ = guard.env_box().take_pending_exception();
    drop(guard);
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

    #[tokio::test]
    async fn callback_jni_env_resolves_fallback_thread_and_dead_vm() -> crate::Result<()> {
        use super::with_callback_jni_env;
        use crate::{ConfigurationBuilder, VM};
        use std::sync::{Arc, Weak};

        // Dead VM passes null JNIEnv* and null jthread.
        let mut called_dead = false;
        with_callback_jni_env(&Weak::new(), None, None, |env, jthread| {
            assert!(env.is_null());
            assert!(jthread.is_null());
            called_dead = true;
        });
        assert!(called_dead);

        // Live VM with unknown thread ID falls back through `vm.thread(id).await` to primordial thread.
        let vm = VM::new(ConfigurationBuilder::default().build()?).await?;
        let _primordial = vm.primordial_thread().await?;
        let mut called_live = false;
        with_callback_jni_env(&Arc::downgrade(&vm), Some(999_999), None, |env, jthread| {
            assert!(!env.is_null());
            assert!(!jthread.is_null());
            called_live = true;
        });
        assert!(called_live);
        Ok(())
    }

    #[expect(
        unsafe_code,
        clippy::too_many_lines,
        clippy::cast_possible_truncation,
        clippy::cast_possible_wrap,
        reason = "exercises all C-ABI jvmtiEnv function table entries and error paths"
    )]
    #[tokio::test]
    async fn native_abi_all_jvmti_functions_and_callbacks() -> crate::Result<()> {
        use super::*;
        use crate::{ConfigurationBuilder, VM};
        use std::sync::atomic::{AtomicUsize, Ordering};

        static CB_HITS: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "system" fn cb_vm_start(_env: *mut c_void, _jni: *mut c_void) {
            CB_HITS.fetch_add(1, Ordering::Relaxed);
        }
        unsafe extern "system" fn cb_vm_init(
            _env: *mut c_void,
            _jni: *mut c_void,
            _thr: *mut c_void,
        ) {
            CB_HITS.fetch_add(1, Ordering::Relaxed);
        }
        unsafe extern "system" fn cb_vm_death(_env: *mut c_void, _jni: *mut c_void) {
            CB_HITS.fetch_add(1, Ordering::Relaxed);
        }
        unsafe extern "system" fn cb_thread_event(
            _env: *mut c_void,
            _jni: *mut c_void,
            _thr: *mut c_void,
        ) {
            CB_HITS.fetch_add(1, Ordering::Relaxed);
        }

        let vm = VM::new(ConfigurationBuilder::default().interpreted(true).build()?).await?;
        let _prim = vm.primordial_thread().await?;
        let mgr = vm.jvmti_manager().clone();

        // Agent library path resolution & load error branches.
        let path_spec = JvmtiAgentSpec::from_agentpath(
            PathBuf::from("/nonexistent_dir_xyz/libfake_agent.so"),
            Some("opt".to_owned()),
        );
        let lib_spec = JvmtiAgentSpec::from_agentlib("nonexistent_agent_xyz".to_owned(), None);
        assert!(resolve_agent_library_path(&vm, &path_spec).ends_with("libfake_agent.so"));
        assert!(
            !resolve_agent_library_path(&vm, &lib_spec)
                .as_os_str()
                .is_empty()
        );
        assert!(LoadedNativeAgent::load(&vm, &mgr, &path_spec).is_err());

        let env_ptr = create_native_jvmti_env(Arc::downgrade(&vm), Arc::clone(&mgr));
        let env_addr = env_ptr.expose_provenance();
        let dummy_obj = ptr::without_provenance_mut::<c_void>(0x1234);

        // SAFETY: `env_ptr` is a valid boxed `NativeJvmtiEnvBox` until disposed below.
        unsafe {
            assert_eq!(
                jvmti_not_available(env_ptr),
                JvmtiError::NotAvailable.code()
            );

            // Allocate / Deallocate.
            let mut mem: *mut c_uchar = null_mut();
            assert_eq!(
                jvmti_allocate(null_mut(), 8, &raw mut mem),
                JvmtiError::InvalidEnvironment.code()
            );
            assert_eq!(
                jvmti_allocate(env_ptr, 8, null_mut()),
                JvmtiError::NullPointer.code()
            );
            assert_eq!(
                jvmti_allocate(env_ptr, -1, &raw mut mem),
                JvmtiError::IllegalArgument.code()
            );
            assert_eq!(
                jvmti_allocate(env_ptr, 0, &raw mut mem),
                JvmtiError::None.code()
            );
            assert!(mem.is_null());
            assert_eq!(
                jvmti_allocate(env_ptr, 16, &raw mut mem),
                JvmtiError::None.code()
            );
            assert!(!mem.is_null());
            assert_eq!(
                jvmti_deallocate(null_mut(), mem),
                JvmtiError::InvalidEnvironment.code()
            );
            assert_eq!(
                jvmti_deallocate(env_ptr, null_mut()),
                JvmtiError::None.code()
            );
            assert_eq!(jvmti_deallocate(env_ptr, mem), JvmtiError::None.code());

            // Version / Phase / Capabilities.
            let mut ver: c_int = 0;
            assert_eq!(
                jvmti_get_version_number(null_mut(), &raw mut ver),
                JvmtiError::InvalidEnvironment.code()
            );
            assert_eq!(
                jvmti_get_version_number(env_ptr, null_mut()),
                JvmtiError::NullPointer.code()
            );
            assert_eq!(
                jvmti_get_version_number(env_ptr, &raw mut ver),
                JvmtiError::None.code()
            );

            let mut phase: c_int = 0;
            assert_eq!(
                jvmti_get_phase(null_mut(), &raw mut phase),
                JvmtiError::InvalidEnvironment.code()
            );
            assert_eq!(
                jvmti_get_phase(env_ptr, null_mut()),
                JvmtiError::NullPointer.code()
            );
            assert_eq!(
                jvmti_get_phase(env_ptr, &raw mut phase),
                JvmtiError::None.code()
            );

            let mut caps = RawJvmtiCapabilities::default();
            assert_eq!(
                jvmti_get_capabilities(null_mut(), &raw mut caps),
                JvmtiError::InvalidEnvironment.code()
            );
            assert_eq!(
                jvmti_get_capabilities(env_ptr, null_mut()),
                JvmtiError::NullPointer.code()
            );
            assert_eq!(
                jvmti_get_capabilities(env_ptr, &raw mut caps),
                JvmtiError::None.code()
            );
            assert_eq!(
                jvmti_get_potential_capabilities(null_mut(), &raw mut caps),
                JvmtiError::InvalidEnvironment.code()
            );
            assert_eq!(
                jvmti_get_potential_capabilities(env_ptr, null_mut()),
                JvmtiError::NullPointer.code()
            );
            assert_eq!(
                jvmti_get_potential_capabilities(env_ptr, &raw mut caps),
                JvmtiError::None.code()
            );
            assert_eq!(
                jvmti_add_capabilities(null_mut(), &raw const caps),
                JvmtiError::InvalidEnvironment.code()
            );
            assert_eq!(
                jvmti_add_capabilities(env_ptr, null()),
                JvmtiError::NullPointer.code()
            );
            assert_eq!(
                jvmti_add_capabilities(env_ptr, &raw const caps),
                JvmtiError::None.code()
            );
            let bad_caps = RawJvmtiCapabilities {
                words: [u32::MAX; 4],
            };
            let _ = jvmti_add_capabilities(env_ptr, &raw const bad_caps);
            assert_eq!(
                jvmti_relinquish_capabilities(null_mut(), &raw const caps),
                JvmtiError::InvalidEnvironment.code()
            );
            assert_eq!(
                jvmti_relinquish_capabilities(env_ptr, null()),
                JvmtiError::NullPointer.code()
            );
            assert_eq!(
                jvmti_relinquish_capabilities(env_ptr, &raw const caps),
                JvmtiError::None.code()
            );

            // Event callbacks + notification modes + firing VmStart/VmInit/VmDeath/ThreadStart/ThreadEnd.
            let cbs = RawJvmtiEventCallbacks {
                vm_start: Some(cb_vm_start),
                vm_init: Some(cb_vm_init),
                vm_death: Some(cb_vm_death),
                thread_start: Some(cb_thread_event),
                thread_end: Some(cb_thread_event),
                ..RawJvmtiEventCallbacks::default()
            };
            assert_eq!(
                jvmti_set_event_callbacks(
                    null_mut(),
                    (&raw const cbs).cast(),
                    size_of::<RawJvmtiEventCallbacks>() as c_int
                ),
                JvmtiError::InvalidEnvironment.code()
            );
            assert_eq!(
                jvmti_set_event_callbacks(env_ptr, (&raw const cbs).cast(), -1),
                JvmtiError::IllegalArgument.code()
            );
            assert_eq!(
                jvmti_set_event_callbacks(
                    env_ptr,
                    (&raw const cbs).cast(),
                    size_of::<RawJvmtiEventCallbacks>() as c_int
                ),
                JvmtiError::None.code()
            );
            assert_eq!(
                jvmti_set_event_notification_mode(null_mut(), JVMTI_ENABLE, 50, null_mut()),
                JvmtiError::InvalidEnvironment.code()
            );
            assert_eq!(
                jvmti_set_event_notification_mode(env_ptr, JVMTI_ENABLE, 999, null_mut()),
                JvmtiError::InvalidEventType.code()
            );
            for ev in [
                JvmtiEvent::VmStart,
                JvmtiEvent::VmInit,
                JvmtiEvent::VmDeath,
                JvmtiEvent::ThreadStart,
                JvmtiEvent::ThreadEnd,
            ] {
                assert_eq!(
                    jvmti_set_event_notification_mode(
                        env_ptr,
                        JVMTI_ENABLE,
                        ev as c_int,
                        null_mut()
                    ),
                    JvmtiError::None.code()
                );
            }
            let before = CB_HITS.load(Ordering::Relaxed);
            mgr.fire_event(&JvmtiEventData::VmStart { thread_id: 1 });
            mgr.fire_event(&JvmtiEventData::VmInit { thread_id: 1 });
            mgr.fire_event(&JvmtiEventData::ThreadStart {
                thread_id: 1,
                thread_object: ristretto_classloader::Value::Object(None),
            });
            mgr.fire_event(&JvmtiEventData::ThreadEnd {
                thread_id: 1,
                thread_object: ristretto_classloader::Value::Object(None),
            });
            mgr.fire_event(&JvmtiEventData::VmDeath);
            assert!(CB_HITS.load(Ordering::Relaxed) >= before + 5);

            // Error name, JLocationFormat, SystemProperties, LocalStorage, GC, Processors.
            let mut err_name: *mut c_char = null_mut();
            assert_eq!(
                jvmti_get_error_name(null_mut(), 0, &raw mut err_name),
                JvmtiError::InvalidEnvironment.code()
            );
            assert_eq!(
                jvmti_get_error_name(env_ptr, 0, null_mut()),
                JvmtiError::NullPointer.code()
            );
            assert_eq!(
                jvmti_get_error_name(env_ptr, 999, &raw mut err_name),
                JvmtiError::IllegalArgument.code()
            );
            assert_eq!(
                jvmti_get_error_name(env_ptr, 0, &raw mut err_name),
                JvmtiError::None.code()
            );
            assert_eq!(
                jvmti_deallocate(env_ptr, err_name.cast()),
                JvmtiError::None.code()
            );

            let mut fmt_out: c_int = 0;
            assert_eq!(
                jvmti_get_jlocation_format(null_mut(), &raw mut fmt_out),
                JvmtiError::InvalidEnvironment.code()
            );
            assert_eq!(
                jvmti_get_jlocation_format(env_ptr, null_mut()),
                JvmtiError::NullPointer.code()
            );
            assert_eq!(
                jvmti_get_jlocation_format(env_ptr, &raw mut fmt_out),
                JvmtiError::None.code()
            );
            assert_eq!(fmt_out, JVMTI_JLOCATION_JVMBCI);

            assert_eq!(
                jvmti_set_system_property(null_mut(), c"k".as_ptr(), c"v".as_ptr()),
                JvmtiError::InvalidEnvironment.code()
            );
            assert_eq!(
                jvmti_set_system_property(env_ptr, null(), c"v".as_ptr()),
                JvmtiError::NullPointer.code()
            );
            assert_eq!(
                jvmti_set_system_property(env_ptr, c"jvmti.test.k".as_ptr(), c"hello".as_ptr()),
                JvmtiError::None.code()
            );

            let mut prop_val: *mut c_char = null_mut();
            assert_eq!(
                jvmti_get_system_property(null_mut(), c"jvmti.test.k".as_ptr(), &raw mut prop_val),
                JvmtiError::InvalidEnvironment.code()
            );
            assert_eq!(
                jvmti_get_system_property(env_ptr, null(), &raw mut prop_val),
                JvmtiError::NullPointer.code()
            );
            assert_eq!(
                jvmti_get_system_property(env_ptr, c"jvmti.test.k".as_ptr(), &raw mut prop_val),
                JvmtiError::None.code()
            );
            assert_eq!(
                jvmti_deallocate(env_ptr, prop_val.cast()),
                JvmtiError::None.code()
            );
            assert_eq!(
                jvmti_set_system_property(env_ptr, c"jvmti.test.k".as_ptr(), null()),
                JvmtiError::None.code()
            );
            assert_eq!(
                jvmti_get_system_property(env_ptr, c"jvmti.test.k".as_ptr(), &raw mut prop_val),
                JvmtiError::NotAvailable.code()
            );

            let mut prop_cnt: c_int = 0;
            let mut props: *mut *mut c_char = null_mut();
            assert_eq!(
                jvmti_get_system_properties(null_mut(), &raw mut prop_cnt, &raw mut props),
                JvmtiError::InvalidEnvironment.code()
            );
            assert_eq!(
                jvmti_get_system_properties(env_ptr, null_mut(), &raw mut props),
                JvmtiError::NullPointer.code()
            );
            assert_eq!(
                jvmti_get_system_properties(env_ptr, &raw mut prop_cnt, &raw mut props),
                JvmtiError::None.code()
            );
            for i in 0..usize::try_from(prop_cnt).unwrap_or(0) {
                let _ = jvmti_deallocate(env_ptr, (*props.add(i)).cast());
            }
            let _ = jvmti_deallocate(env_ptr, props.cast());

            let mut ls: *mut c_void = null_mut();
            assert_eq!(
                jvmti_set_environment_local_storage(null_mut(), dummy_obj),
                JvmtiError::InvalidEnvironment.code()
            );
            assert_eq!(
                jvmti_set_environment_local_storage(env_ptr, dummy_obj),
                JvmtiError::None.code()
            );
            assert_eq!(
                jvmti_get_environment_local_storage(null_mut(), &raw mut ls),
                JvmtiError::InvalidEnvironment.code()
            );
            assert_eq!(
                jvmti_get_environment_local_storage(env_ptr, null_mut()),
                JvmtiError::NullPointer.code()
            );
            assert_eq!(
                jvmti_get_environment_local_storage(env_ptr, &raw mut ls),
                JvmtiError::None.code()
            );
            assert_eq!(ls, dummy_obj);

            assert_eq!(
                jvmti_force_garbage_collection(null_mut()),
                JvmtiError::InvalidEnvironment.code()
            );
            assert_eq!(
                jvmti_force_garbage_collection(env_ptr),
                JvmtiError::None.code()
            );

            let mut cpu_count: c_int = 0;
            assert_eq!(
                jvmti_get_available_processors(null_mut(), &raw mut cpu_count),
                JvmtiError::InvalidEnvironment.code()
            );
            assert_eq!(
                jvmti_get_available_processors(env_ptr, null_mut()),
                JvmtiError::NullPointer.code()
            );
            assert_eq!(
                jvmti_get_available_processors(env_ptr, &raw mut cpu_count),
                JvmtiError::None.code()
            );
            assert!(cpu_count >= 1);

            // LoadedClasses, AllThreads, ClassSignature, SourceFileName.
            let mut cnt: c_int = 0;
            let mut ptrs: *mut *mut c_void = null_mut();
            assert_eq!(
                jvmti_get_loaded_classes(null_mut(), &raw mut cnt, &raw mut ptrs),
                JvmtiError::InvalidEnvironment.code()
            );
            assert_eq!(
                jvmti_get_loaded_classes(env_ptr, null_mut(), &raw mut ptrs),
                JvmtiError::NullPointer.code()
            );
            assert_eq!(
                jvmti_get_loaded_classes(env_ptr, &raw mut cnt, &raw mut ptrs),
                JvmtiError::None.code()
            );
            assert_eq!(
                jvmti_get_all_threads(null_mut(), &raw mut cnt, &raw mut ptrs),
                JvmtiError::InvalidEnvironment.code()
            );
            assert_eq!(
                jvmti_get_all_threads(env_ptr, null_mut(), &raw mut ptrs),
                JvmtiError::NullPointer.code()
            );
            assert_eq!(
                jvmti_get_all_threads(env_ptr, &raw mut cnt, &raw mut ptrs),
                JvmtiError::None.code()
            );

            let mut sig: *mut c_char = null_mut();
            let mut generic_out: *mut c_char = null_mut();
            assert_eq!(
                jvmti_get_class_signature(
                    null_mut(),
                    dummy_obj,
                    &raw mut sig,
                    &raw mut generic_out
                ),
                JvmtiError::InvalidEnvironment.code()
            );
            assert_eq!(
                jvmti_get_class_signature(env_ptr, null_mut(), &raw mut sig, &raw mut generic_out),
                JvmtiError::InvalidClass.code()
            );
            assert_eq!(
                jvmti_get_class_signature(env_ptr, dummy_obj, &raw mut sig, &raw mut generic_out),
                JvmtiError::InvalidClass.code()
            );

            let mut src: *mut c_char = null_mut();
            assert_eq!(
                jvmti_get_source_file_name(null_mut(), dummy_obj, &raw mut src),
                JvmtiError::InvalidEnvironment.code()
            );
            assert_eq!(
                jvmti_get_source_file_name(env_ptr, null_mut(), &raw mut src),
                JvmtiError::InvalidClass.code()
            );
            assert_eq!(
                jvmti_get_source_file_name(env_ptr, dummy_obj, null_mut()),
                JvmtiError::NullPointer.code()
            );
            assert_eq!(
                jvmti_get_source_file_name(env_ptr, dummy_obj, &raw mut src),
                JvmtiError::AbsentInformation.code()
            );

            // RawMonitor C-ABI lifecycle + error paths.
            let mut mon: *mut c_void = null_mut();
            assert_eq!(
                jvmti_create_raw_monitor(null_mut(), c"m".as_ptr(), &raw mut mon),
                JvmtiError::InvalidEnvironment.code()
            );
            assert_eq!(
                jvmti_create_raw_monitor(env_ptr, null(), &raw mut mon),
                JvmtiError::NullPointer.code()
            );
            assert_eq!(
                jvmti_create_raw_monitor(env_ptr, c"m".as_ptr(), &raw mut mon),
                JvmtiError::None.code()
            );
            assert_eq!(
                jvmti_raw_monitor_enter(null_mut(), mon),
                JvmtiError::InvalidEnvironment.code()
            );
            assert_eq!(
                jvmti_raw_monitor_enter(env_ptr, null_mut()),
                JvmtiError::InvalidMonitor.code()
            );
            assert_eq!(
                jvmti_raw_monitor_enter(env_ptr, mon),
                JvmtiError::None.code()
            );
            assert_eq!(
                jvmti_raw_monitor_wait(null_mut(), mon, 1),
                JvmtiError::InvalidEnvironment.code()
            );
            assert_eq!(
                jvmti_raw_monitor_wait(env_ptr, null_mut(), 1),
                JvmtiError::InvalidMonitor.code()
            );
            assert_eq!(
                jvmti_raw_monitor_wait(env_ptr, mon, 1),
                JvmtiError::None.code()
            );
            assert_eq!(
                jvmti_raw_monitor_notify(null_mut(), mon),
                JvmtiError::InvalidEnvironment.code()
            );
            assert_eq!(
                jvmti_raw_monitor_notify(env_ptr, null_mut()),
                JvmtiError::InvalidMonitor.code()
            );
            assert_eq!(
                jvmti_raw_monitor_notify(env_ptr, mon),
                JvmtiError::None.code()
            );
            assert_eq!(
                jvmti_raw_monitor_notify_all(null_mut(), mon),
                JvmtiError::InvalidEnvironment.code()
            );
            assert_eq!(
                jvmti_raw_monitor_notify_all(env_ptr, null_mut()),
                JvmtiError::InvalidMonitor.code()
            );
            assert_eq!(
                jvmti_raw_monitor_notify_all(env_ptr, mon),
                JvmtiError::None.code()
            );
            assert_eq!(
                jvmti_raw_monitor_exit(null_mut(), mon),
                JvmtiError::InvalidEnvironment.code()
            );
            assert_eq!(
                jvmti_raw_monitor_exit(env_ptr, null_mut()),
                JvmtiError::InvalidMonitor.code()
            );
            assert_eq!(
                jvmti_raw_monitor_exit(env_ptr, mon),
                JvmtiError::None.code()
            );
            assert_eq!(
                jvmti_destroy_raw_monitor(null_mut(), mon),
                JvmtiError::InvalidEnvironment.code()
            );
            assert_eq!(
                jvmti_destroy_raw_monitor(env_ptr, null_mut()),
                JvmtiError::InvalidMonitor.code()
            );
            assert_eq!(
                jvmti_destroy_raw_monitor(env_ptr, mon),
                JvmtiError::None.code()
            );

            // Dispose environment.
            assert_eq!(
                jvmti_dispose_environment(null_mut()),
                JvmtiError::InvalidEnvironment.code()
            );
            // Null-argument guards on `jvmti_get_system_properties` and `jvmti_get_class_signature`.
            let mut prop_cnt: c_int = 0;
            let mut props_ptr: *mut *mut c_char = null_mut();
            assert_eq!(
                jvmti_get_system_properties(null_mut(), &raw mut prop_cnt, &raw mut props_ptr),
                JvmtiError::InvalidEnvironment.code()
            );
            assert_eq!(
                jvmti_get_system_properties(env_ptr, null_mut(), &raw mut props_ptr),
                JvmtiError::NullPointer.code()
            );
            assert_eq!(
                jvmti_get_system_properties(env_ptr, &raw mut prop_cnt, null_mut()),
                JvmtiError::NullPointer.code()
            );
            let mut sig_ptr: *mut c_char = null_mut();
            assert_eq!(
                jvmti_get_class_signature(null_mut(), null_mut(), &raw mut sig_ptr, null_mut()),
                JvmtiError::InvalidEnvironment.code()
            );
            assert_eq!(
                jvmti_get_class_signature(env_ptr, null_mut(), &raw mut sig_ptr, null_mut()),
                JvmtiError::InvalidClass.code()
            );

            assert_eq!(jvmti_dispose_environment(env_ptr), JvmtiError::None.code());
            assert_eq!(
                jvmti_force_garbage_collection(env_ptr),
                JvmtiError::InvalidEnvironment.code()
            );
        }
        dispose_native_jvmti_env(env_addr);
        dispose_native_jvmti_env(0);

        // `LoadedNativeAgent` Debug + load error paths (missing library, NUL byte in options) + unload(None).
        let dummy_agent = LoadedNativeAgent {
            path: PathBuf::from("/tmp/dummy_agent.so"),
            library: None,
            java_vm_ptr: 0,
        };
        assert!(format!("{dummy_agent:?}").contains("LoadedNativeAgent"));
        dummy_agent.unload();
        let missing_spec = JvmtiAgentSpec::from_agentpath(
            PathBuf::from("/nonexistent/path/libfake_agent_xyz.so"),
            Some("opts".to_owned()),
        );
        assert!(LoadedNativeAgent::load(&vm, &mgr, &missing_spec).is_err());
        Ok(())
    }
}
