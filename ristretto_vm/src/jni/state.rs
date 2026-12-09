//! Per-VM JNI runtime state (`JniRuntime`), `JavaVM` box, per-thread `JNIEnv` box, active
//! array/string buffers, and `JniLibraryHook` lifecycle integration.

#![expect(
    unsafe_code,
    reason = "JNI runtime manages C-ABI JavaVM*/JNIEnv* boxes and pinned native array/string buffers"
)]

use super::env::{CHECKED_JNI_NATIVE_INTERFACE, JNI_NATIVE_INTERFACE};
use super::ids::IdRegistry;
use super::invocation::{JNI_INVOKE_INTERFACE, register_active_vm, unregister_active_vm};
use super::references::{GlobalRefTable, LocalRefTable, WeakGlobalRefTable};
use super::types::{JNIEnv, JavaVM, JniInvokeInterface, JniNativeInterface, jint, jobject};
use crate::{Error, JavaError, Result, Thread, VM};
use parking_lot::{Mutex, RwLock};
use ristretto_classloader::{GcObject, Value};
use ristretto_intrinsics::native_library::{
    JniLibraryHook, JniVersion, NativeLibraries, libraries as native_libraries, library_stem,
};
use std::collections::HashMap;
use std::ffi::c_void;
use std::fmt::{self, Debug, Formatter};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Weak};
use std::thread::ThreadId;

/// Type of primitive array element tracked by [`ActiveArrayBuffer`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PrimitiveArrayKind {
    Boolean,
    Byte,
    Char,
    Short,
    Int,
    Long,
    Float,
    Double,
}

impl PrimitiveArrayKind {
    /// Element byte size in JNI / JVM flat Immix storage.
    #[must_use]
    pub(crate) const fn element_size(self) -> usize {
        match self {
            Self::Boolean | Self::Byte => 1,
            Self::Char | Self::Short => 2,
            Self::Int | Self::Float => 4,
            Self::Long | Self::Double => 8,
        }
    }
}

/// Active native buffer handed out by `Get<Type>ArrayElements` or `GetPrimitiveArrayCritical`.
pub(crate) enum ActiveArrayBuffer {
    /// Heap-allocated copy (aligned to 8 bytes via `Box<[u64]>`) returned by `Get*ArrayElements`.
    Copy {
        array: GcObject,
        kind: PrimitiveArrayKind,
        /// Backing 8-byte-aligned storage; its pointer is handed out to native code.
        storage: Box<[u64]>,
        /// Byte length of valid elements.
        byte_len: usize,
    },
    /// Pinned direct pointer into flat Immix array storage returned by `GetPrimitiveArrayCritical`.
    Pinned { _array: GcObject, pin_count: usize },
}

impl Debug for ActiveArrayBuffer {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Copy { kind, byte_len, .. } => f
                .debug_struct("ActiveArrayBuffer::Copy")
                .field("kind", kind)
                .field("byte_len", byte_len)
                .finish_non_exhaustive(),
            Self::Pinned { pin_count, .. } => f
                .debug_struct("ActiveArrayBuffer::Pinned")
                .field("pin_count", pin_count)
                .finish_non_exhaustive(),
        }
    }
}

/// Active native buffer handed out by `GetStringChars`, `GetStringUTFChars`, or `GetStringCritical`.
pub(crate) enum ActiveStringBuffer {
    /// Heap copy of UTF-16 `jchar` units (NUL-terminated).
    Utf16Copy(Box<[u16]>),
    /// Heap copy of Modified UTF-8 bytes (NUL-terminated).
    Mutf8Copy(Box<[u8]>),
    /// Direct pinned pointer into a Java `char[]` or compact UTF-16 `byte[]` backing array.
    Pinned {
        _backing_array: GcObject,
        pin_count: usize,
    },
}

impl Debug for ActiveStringBuffer {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Utf16Copy(buf) => f
                .debug_tuple("ActiveStringBuffer::Utf16Copy")
                .field(&buf.len())
                .finish(),
            Self::Mutf8Copy(buf) => f
                .debug_tuple("ActiveStringBuffer::Mutf8Copy")
                .field(&buf.len())
                .finish(),
            Self::Pinned { pin_count, .. } => f
                .debug_struct("ActiveStringBuffer::Pinned")
                .field("pin_count", pin_count)
                .finish_non_exhaustive(),
        }
    }
}

/// C-ABI `JavaVM` backing struct whose first field is `*const JniInvokeInterface`.
///
/// Shared by JNI native libraries, Invocation API callers (`jni-rs`), and native JVMTI agents.
#[repr(C)]
pub(crate) struct JavaVmBox {
    pub(crate) functions: *const JniInvokeInterface,
    pub(crate) vm: Weak<VM>,
    pub(crate) runtime: Weak<JniRuntime>,
    /// Strong VM reference owned ONLY when created via `create_java_vm` / `JNI_CreateJavaVM`.
    pub(crate) owned_vm: Mutex<Option<Arc<VM>>>,
    /// Multi-thread Tokio runtime owned ONLY when created via `create_java_vm` without an ambient
    /// Tokio runtime.
    pub(crate) owned_tokio: Mutex<Option<tokio::runtime::Runtime>>,
}

impl Debug for JavaVmBox {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("JavaVmBox").finish_non_exhaustive()
    }
}

/// C-ABI `JNIEnv` backing struct whose first field is `*const JniNativeInterface`.
#[repr(C)]
pub(crate) struct JniEnvBox {
    pub(crate) functions: *const JniNativeInterface,
    pub(crate) java_vm: *mut JavaVmBox,
    pub(crate) vm: Weak<VM>,
    pub(crate) runtime: Arc<JniRuntime>,
    pub(crate) thread: Arc<Thread>,
    pub(crate) owner_os_thread: ThreadId,
    pub(crate) local_refs: Mutex<LocalRefTable>,
    pub(crate) pending_exception: Mutex<Option<Value>>,
    pub(crate) critical_depth: AtomicU32,
    pub(crate) is_attached_foreign: bool,
    pub(crate) is_daemon: bool,
    pub(crate) check_jni: bool,
}

impl Debug for JniEnvBox {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("JniEnvBox")
            .field("thread_id", &self.thread.id())
            .field("is_attached_foreign", &self.is_attached_foreign)
            .field("is_daemon", &self.is_daemon)
            .field("check_jni", &self.check_jni)
            .finish_non_exhaustive()
    }
}

impl JniEnvBox {
    /// Returns the raw `JNIEnv*` pointer for C/JNI callers.
    #[inline]
    pub(crate) fn as_raw_ptr(ptr: *mut Self) -> *mut JNIEnv {
        ptr.cast::<JNIEnv>()
    }

    /// Creates a new local reference in this thread's active local frame.
    pub(crate) fn new_local_ref(&self, value: &Value) -> jobject {
        self.local_refs.lock().add(value)
    }

    /// Creates a new local reference for a rooted [`GcObject`].
    pub(crate) fn new_local_ref_gc(&self, gc_obj: GcObject) -> jobject {
        self.local_refs.lock().add_gc(gc_obj)
    }

    /// Resolves any JNI object reference (local, global, or live weak global).
    pub(crate) fn resolve_object(&self, handle: jobject) -> Option<GcObject> {
        let local = self.local_refs.lock();
        super::references::resolve_ref(
            &local,
            &self.runtime.global_refs,
            &self.runtime.weak_global_refs,
            handle,
        )
    }

    /// Resolves a JNI object reference for identity comparison without resurrecting weak global
    /// referents during concurrent GC marking.
    pub(crate) fn resolve_identity(&self, handle: jobject) -> super::references::RefIdentity {
        let local = self.local_refs.lock();
        super::references::resolve_identity(
            &local,
            &self.runtime.global_refs,
            &self.runtime.weak_global_refs,
            handle,
        )
    }

    /// Resolves a JNI object reference into a `Value` (`Value::Object(None)` for `NULL` or cleared
    /// weak global).
    pub(crate) fn resolve_value(&self, handle: jobject) -> Value {
        Value::Object(self.resolve_object(handle))
    }

    /// Returns `true` if there is a pending Java exception on this `JNIEnv`.
    pub(crate) fn has_pending_exception(&self) -> bool {
        self.pending_exception.lock().is_some()
    }

    /// Stores a pending Java `Throwable` exception on this `JNIEnv`.
    pub(crate) fn set_pending_exception(&self, throwable: Value) {
        *self.pending_exception.lock() = Some(throwable);
    }

    /// Takes and clears the pending Java exception, if any.
    pub(crate) fn take_pending_exception(&self) -> Option<Value> {
        self.pending_exception.lock().take()
    }

    /// Clones the pending Java exception without clearing it.
    pub(crate) fn peek_pending_exception(&self) -> Option<Value> {
        self.pending_exception.lock().clone()
    }

    /// Upgrades the owning [`VM`] weak reference.
    pub(crate) fn vm(&self) -> Option<Arc<VM>> {
        self.vm.upgrade()
    }
}

/// Key for explicitly registered native methods (`RegisterNatives`).
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct RegisteredNativeKey {
    class_ptr: usize,
    name: String,
    descriptor: String,
}

/// Per-VM JNI runtime coordinator.
pub(crate) struct JniRuntime {
    vm: Weak<VM>,
    java_vm_box: usize,
    pub(crate) tokio_handle: Option<tokio::runtime::Handle>,
    pub(crate) check_jni: bool,
    pub(crate) global_refs: GlobalRefTable,
    pub(crate) weak_global_refs: WeakGlobalRefTable,
    pub(crate) ids: IdRegistry,
    registered_natives: RwLock<HashMap<RegisteredNativeKey, usize>>,
    pub(crate) active_arrays: Mutex<HashMap<usize, ActiveArrayBuffer>>,
    pub(crate) active_strings: Mutex<HashMap<usize, ActiveStringBuffer>>,
    /// Per-OS-thread stack of active `JniEnvBox` pointers belonging to this VM.
    env_stacks: Mutex<HashMap<ThreadId, Vec<usize>>>,
    /// Native JVMTI environment boxes allocated via unified `JavaVM::GetEnv` (freed on shutdown).
    jvmti_envs: Mutex<Vec<usize>>,
    shut_down: AtomicBool,
}

impl Debug for JniRuntime {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("JniRuntime")
            .field("check_jni", &self.check_jni)
            .field("registered_natives", &self.registered_natives.read().len())
            .field("shut_down", &self.shut_down.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

// SAFETY: All interior pointers in `JniRuntime` are synchronized by locks and valid for the
// lifetime of `JniRuntime`.
unsafe impl Send for JniRuntime {}
// SAFETY: All interior pointers in `JniRuntime` are synchronized by locks and valid for the
// lifetime of `JniRuntime`.
unsafe impl Sync for JniRuntime {}

impl JniRuntime {
    /// Creates a new per-VM [`JniRuntime`], allocates its stable `JavaVmBox`, and registers it
    /// in the process-wide `JNI_GetCreatedJavaVMs` table.
    #[must_use]
    pub(crate) fn new(vm: Weak<VM>, check_jni: bool) -> Arc<Self> {
        let tokio_handle = tokio::runtime::Handle::try_current().ok();
        let runtime = Arc::new_cyclic(|weak_self| {
            let java_vm_box = Box::into_raw(Box::new(JavaVmBox {
                functions: &raw const JNI_INVOKE_INTERFACE,
                vm: vm.clone(),
                runtime: weak_self.clone(),
                owned_vm: Mutex::new(None),
                owned_tokio: Mutex::new(None),
            }));
            Self {
                vm,
                java_vm_box: java_vm_box.expose_provenance(),
                tokio_handle,
                check_jni,
                global_refs: GlobalRefTable::default(),
                weak_global_refs: WeakGlobalRefTable::default(),
                ids: IdRegistry::default(),
                registered_natives: RwLock::new(HashMap::new()),
                active_arrays: Mutex::new(HashMap::new()),
                active_strings: Mutex::new(HashMap::new()),
                env_stacks: Mutex::new(HashMap::new()),
                jvmti_envs: Mutex::new(Vec::new()),
                shut_down: AtomicBool::new(false),
            }
        });
        register_active_vm(runtime.java_vm_box);
        runtime
    }

    /// Returns the raw `*mut JavaVmBox` pointer for this VM.
    #[inline]
    #[must_use]
    pub(crate) fn java_vm_box_ptr(&self) -> *mut JavaVmBox {
        std::ptr::with_exposed_provenance_mut::<JavaVmBox>(self.java_vm_box)
    }

    /// Returns the raw `*mut JavaVM` pointer suitable for C JNI / `jni::JavaVM::from_raw`.
    #[inline]
    #[must_use]
    pub(crate) fn java_vm_ptr(&self) -> *mut JavaVM {
        self.java_vm_box_ptr().cast::<JavaVM>()
    }

    /// Registers a native JVMTI environment pointer allocated through `JavaVM::GetEnv` so it is
    /// disposed on VM shutdown.
    pub(crate) fn record_jvmti_env(&self, env_addr: usize) {
        self.jvmti_envs.lock().push(env_addr);
    }

    /// Registers an explicit native method binding (`RegisterNatives`).
    pub(crate) fn register_native(
        &self,
        class_ptr: usize,
        name: String,
        descriptor: String,
        fn_ptr: usize,
    ) {
        self.registered_natives.write().insert(
            RegisteredNativeKey {
                class_ptr,
                name,
                descriptor,
            },
            fn_ptr,
        );
    }

    /// Unregisters all explicitly registered native methods for `class_ptr` (`UnregisterNatives`).
    pub(crate) fn unregister_natives(&self, class_ptr: usize) {
        self.registered_natives
            .write()
            .retain(|key, _| key.class_ptr != class_ptr);
    }

    /// Looks up an explicitly registered native function pointer.
    #[must_use]
    pub(crate) fn find_registered_native(
        &self,
        class_ptr: usize,
        name: &str,
        descriptor: &str,
    ) -> Option<usize> {
        let map = self.registered_natives.read();
        // Avoid allocating temporary Strings by checking with a key lookup.
        let key = RegisteredNativeKey {
            class_ptr,
            name: name.to_string(),
            descriptor: descriptor.to_string(),
        };
        map.get(&key).copied()
    }

    /// Returns the active `JniEnvBox` pointer for the current OS thread, if any.
    #[must_use]
    pub(crate) fn current_env_ptr(&self) -> Option<*mut JniEnvBox> {
        let tid = std::thread::current().id();
        let stacks = self.env_stacks.lock();
        let addr = stacks.get(&tid).and_then(|stack| stack.last().copied())?;
        Some(std::ptr::with_exposed_provenance_mut::<JniEnvBox>(addr))
    }

    /// Allocates a fresh `JniEnvBox` bound to `thread` and pushes it on the current OS thread's
    /// env stack.
    pub(crate) fn push_env(
        self: &Arc<Self>,
        thread: Arc<Thread>,
        is_attached_foreign: bool,
        is_daemon: bool,
    ) -> *mut JniEnvBox {
        let functions: *const JniNativeInterface = if self.check_jni {
            &raw const CHECKED_JNI_NATIVE_INTERFACE
        } else {
            &raw const JNI_NATIVE_INTERFACE
        };
        let env_box = Box::into_raw(Box::new(JniEnvBox {
            functions,
            java_vm: self.java_vm_box_ptr(),
            vm: self.vm.clone(),
            runtime: Arc::clone(self),
            thread,
            owner_os_thread: std::thread::current().id(),
            local_refs: Mutex::new(LocalRefTable::new()),
            pending_exception: Mutex::new(None),
            critical_depth: AtomicU32::new(0),
            is_attached_foreign,
            is_daemon,
            check_jni: self.check_jni,
        }));
        let tid = std::thread::current().id();
        self.env_stacks
            .lock()
            .entry(tid)
            .or_default()
            .push(env_box.expose_provenance());
        env_box
    }

    /// Pops and frees the top `JniEnvBox` for the current OS thread if it matches `expected_ptr`
    /// (or any top foreign-attached env when `expected_ptr` is `None`).
    ///
    /// Returns the detached `Arc<Thread>` if `is_attached_foreign` was true.
    pub(crate) fn pop_env(
        &self,
        expected_ptr: Option<*mut JniEnvBox>,
    ) -> Option<(Arc<Thread>, bool)> {
        let tid = std::thread::current().id();
        let popped_addr = {
            let mut stacks = self.env_stacks.lock();
            let stack = stacks.get_mut(&tid)?;
            if let Some(expected) = expected_ptr {
                let expected_addr = expected.addr();
                let pos = stack.iter().rposition(|&addr| addr == expected_addr)?;
                let addr = stack.remove(pos);
                if stack.is_empty() {
                    stacks.remove(&tid);
                }
                addr
            } else {
                let addr = stack.pop()?;
                if stack.is_empty() {
                    stacks.remove(&tid);
                }
                addr
            }
        };
        let ptr = std::ptr::with_exposed_provenance_mut::<JniEnvBox>(popped_addr);
        // SAFETY: `ptr` was created by `Box::into_raw` in `push_env` and just removed from `env_stacks`.
        let boxed = unsafe { Box::from_raw(ptr) };
        boxed.local_refs.lock().clear();
        let thread = boxed.thread.clone();
        let is_foreign = boxed.is_attached_foreign;
        drop(boxed);
        Some((thread, is_foreign))
    }

    /// Enters a native call scope for `thread` on the current OS thread.
    ///
    /// If the current OS thread already has an active `JNIEnv` for the same Java `thread`
    /// (re-entrant Java -> JNI -> Java -> JNI or `AttachCurrentThread` -> Java -> JNI), reuses the
    /// exact same `JNIEnv*` and pushes a fresh local reference frame. Otherwise allocates a scoped
    /// `JniEnvBox` for the duration of the native call.
    pub(crate) fn enter_native_call(self: &Arc<Self>, thread: Arc<Thread>) -> NativeCallEnvGuard {
        if let Some(existing) = self.current_env_ptr() {
            // SAFETY: `existing` is owned by the current OS thread's env stack and stays alive for
            // this synchronous call scope.
            let env_ref = unsafe { &*existing };
            if Arc::ptr_eq(&env_ref.thread, &thread) {
                let saved_exception = env_ref.take_pending_exception();
                let _ = env_ref
                    .local_refs
                    .lock()
                    .push_frame(LocalRefTable::DEFAULT_FRAME_CAPACITY);
                return NativeCallEnvGuard {
                    runtime: Arc::clone(self),
                    env_ptr: existing,
                    reused_frame: true,
                    saved_exception,
                };
            }
        }
        let env_ptr = self.push_env(thread, false, false);
        NativeCallEnvGuard {
            runtime: Arc::clone(self),
            env_ptr,
            reused_frame: false,
            saved_exception: None,
        }
    }

    /// Runs `JNI_OnUnload` on all loaded native libraries and tears down JNI state before GC stop.
    pub(crate) fn shutdown(&self) {
        if self.shut_down.swap(true, Ordering::AcqRel) {
            return;
        }
        unregister_active_vm(self.java_vm_box);

        // Dispose any JVMTI environments allocated via unified `JavaVM::GetEnv`.
        let jvmti_envs: Vec<usize> = self.jvmti_envs.lock().drain(..).collect();
        for env_addr in jvmti_envs {
            crate::jvmti::native_abi::dispose_native_jvmti_env(env_addr);
        }

        // Release all remaining thread JNIEnv boxes (drops their local GC roots before GC stop).
        let remaining_envs: Vec<usize> = {
            let mut stacks = self.env_stacks.lock();
            stacks.drain().flat_map(|(_, v)| v).collect()
        };
        for env_addr in remaining_envs {
            let ptr = std::ptr::with_exposed_provenance_mut::<JniEnvBox>(env_addr);
            // SAFETY: Every pointer in `env_stacks` came from `Box::into_raw` in `push_env`.
            unsafe {
                let boxed = Box::from_raw(ptr);
                boxed.local_refs.lock().clear();
                let _ = boxed.pending_exception.lock().take();
                drop(boxed);
            }
        }

        // Release all GC roots held by active buffers and reference tables.
        self.active_arrays.lock().clear();
        self.active_strings.lock().clear();
        self.global_refs.clear();
        self.weak_global_refs.clear();
        self.registered_natives.write().clear();
    }

    /// Creates the [`JniLibraryHook`] to install on `NativeLibraries`.
    pub(crate) fn library_hook(
        self: &Arc<Self>,
        libraries: &Arc<NativeLibraries>,
    ) -> Arc<dyn JniLibraryHook> {
        Arc::new(VmJniLibraryHook {
            runtime: Arc::downgrade(self),
            libraries: Arc::downgrade(libraries),
        })
    }
}

impl Drop for JniRuntime {
    fn drop(&mut self) {
        self.shutdown();
        let ptr = std::ptr::with_exposed_provenance_mut::<JavaVmBox>(self.java_vm_box);
        // SAFETY: `self` exclusively owns `java_vm_box`, allocated via `Box::into_raw` in `new`.
        unsafe {
            drop(Box::from_raw(ptr));
        }
    }
}

/// RAII guard for a JNI native call frame on the current OS thread.
pub(crate) struct NativeCallEnvGuard {
    runtime: Arc<JniRuntime>,
    env_ptr: *mut JniEnvBox,
    reused_frame: bool,
    saved_exception: Option<Value>,
}

impl NativeCallEnvGuard {
    /// Returns the raw `JNIEnv*` for this native call.
    #[inline]
    pub(crate) fn env_ptr(&self) -> *mut JNIEnv {
        JniEnvBox::as_raw_ptr(self.env_ptr)
    }

    /// Returns a reference to the underlying [`JniEnvBox`].
    #[inline]
    pub(crate) fn env_box(&self) -> &JniEnvBox {
        // SAFETY: `self.env_ptr` remains alive until `self` is dropped.
        unsafe { &*self.env_ptr }
    }
}

impl Drop for NativeCallEnvGuard {
    fn drop(&mut self) {
        if self.reused_frame {
            let saved = self.saved_exception.take();
            let env = self.env_box();
            let _ = env.local_refs.lock().pop_frame(None);
            if let Some(saved) = saved
                && !env.has_pending_exception()
            {
                env.set_pending_exception(saved);
            }
        } else {
            let _ = self.runtime.pop_env(Some(self.env_ptr));
        }
    }
}

/// Bridges `ristretto_intrinsics::native_library::NativeLibraries` load/unload events to the VM's
/// JNI runtime for `JNI_OnLoad` and `JNI_OnUnload`.
#[derive(Debug)]
struct VmJniLibraryHook {
    runtime: Weak<JniRuntime>,
    libraries: Weak<NativeLibraries>,
}

type JniOnLoadFn = unsafe extern "system" fn(vm: *mut JavaVM, reserved: *mut c_void) -> jint;
type JniOnUnloadFn = unsafe extern "system" fn(vm: *mut JavaVM, reserved: *mut c_void);

impl JniLibraryHook for VmJniLibraryHook {
    fn on_load(&self, handle: i64, library_name: &str, is_static: bool) -> Result<JniVersion> {
        let Some(runtime) = self.runtime.upgrade() else {
            return Ok(JniVersion::V1_6);
        };
        let Some(vm) = runtime.vm.upgrade() else {
            return Ok(JniVersion::V1_6);
        };
        let libs = native_libraries(&*vm)?;
        let symbol_name = if is_static {
            format!("JNI_OnLoad_{}", library_stem(library_name))
        } else {
            "JNI_OnLoad".to_string()
        };
        let Some(addr) = libs.find(handle, &symbol_name) else {
            // Library does not define `JNI_OnLoad`; default to JNI 1.1 per JNI spec.
            return Ok(JniVersion::V1_1);
        };
        let Ok(addr_usize) = usize::try_from(addr) else {
            return Err(JavaError::UnsatisfiedLinkError(format!(
                "Invalid {symbol_name} symbol address for {library_name}"
            ))
            .into());
        };

        // Ensure the current thread has an active JNIEnv during `JNI_OnLoad` so `(*vm)->GetEnv`
        // succeeds when invoked from `JNI_OnLoad`.
        let thread = if let Some(existing) = runtime.current_env_ptr() {
            // SAFETY: Active `JniEnvBox` on current OS thread.
            unsafe { (&*existing).thread.clone() }
        } else {
            let vm_clone = Arc::clone(&vm);
            ristretto_intrinsics::native_library::block_on_upcall(
                runtime.tokio_handle.as_ref(),
                async move { vm_clone.primordial_thread().await },
            )?
        };
        let env_guard = runtime.enter_native_call(thread);
        let java_vm_ptr = runtime.java_vm_ptr();

        let on_load: JniOnLoadFn = {
            let fn_ptr = std::ptr::with_exposed_provenance::<c_void>(addr_usize);
            // SAFETY: `JNI_OnLoad` has standard C-ABI signature `jint(JavaVM*, void*)`.
            unsafe { std::mem::transmute(fn_ptr) }
        };

        // SAFETY: `java_vm_ptr` is a valid `JavaVM*` owned by `runtime` for the duration of the call.
        let requested_version = unsafe { on_load(java_vm_ptr, null_mut()) };

        if let Some(pending) = env_guard.env_box().take_pending_exception() {
            return Err(Error::Throwable(pending));
        }

        let java_major = vm.java_major_version();
        if !JniVersion::is_supported(requested_version, java_major, false) {
            return Err(JavaError::UnsatisfiedLinkError(format!(
                "Unsupported JNI version {requested_version:#x} returned by {symbol_name} in {library_name}"
            ))
            .into());
        }
        let version = JniVersion::from_i32(requested_version).unwrap_or(JniVersion::V1_6);
        Ok(version)
    }

    fn on_unload(&self, handle: i64, library_name: &str, is_static: bool) {
        let Some(runtime) = self.runtime.upgrade() else {
            return;
        };
        let vm = runtime.vm.upgrade();
        let Some(libs) = self.libraries.upgrade().or_else(|| {
            let vm_ref = vm.as_deref()?;
            native_libraries(vm_ref).ok()
        }) else {
            return;
        };
        let symbol_name = if is_static {
            format!("JNI_OnUnload_{}", library_stem(library_name))
        } else {
            "JNI_OnUnload".to_string()
        };
        let Some(addr) = libs.find(handle, &symbol_name) else {
            return;
        };
        let Ok(addr_usize) = usize::try_from(addr) else {
            return;
        };

        let env_guard = if let Some(existing) = runtime.current_env_ptr() {
            // SAFETY: Active `JniEnvBox` on current OS thread.
            let thread = unsafe { (&*existing).thread.clone() };
            Some(runtime.enter_native_call(thread))
        } else {
            vm.as_ref()
                .and_then(|v| v.try_primordial_thread_sync())
                .map(|thread| runtime.enter_native_call(thread))
        };

        let java_vm_ptr = runtime.java_vm_ptr();
        let on_unload: JniOnUnloadFn = {
            let fn_ptr = std::ptr::with_exposed_provenance::<c_void>(addr_usize);
            // SAFETY: `JNI_OnUnload` has standard C-ABI signature `void(JavaVM*, void*)`.
            unsafe { std::mem::transmute(fn_ptr) }
        };

        // SAFETY: `java_vm_ptr` is valid and `library` remains loaded until `on_unload` returns.
        unsafe {
            on_unload(java_vm_ptr, null_mut());
        }
        drop(env_guard);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ConfigurationBuilder, VM};
    use ristretto_classloader::{Reference, Value};

    #[tokio::test]
    async fn debug_formats_jni_runtime_state_and_hooks() -> Result<()> {
        let vm = VM::new(ConfigurationBuilder::default().build()?).await?;
        let runtime = vm.jni_runtime().clone();
        let thread = vm.primordial_thread().await?;

        let arr_val = Value::new_object(vm.garbage_collector(), Reference::from(vec![1i32, 2i32]));
        let Value::Object(Some(gc_obj)) = arr_val else {
            panic!("expected gc object");
        };
        let copy_buf = ActiveArrayBuffer::Copy {
            array: gc_obj.clone(),
            kind: PrimitiveArrayKind::Int,
            storage: vec![0u64; 1].into_boxed_slice(),
            byte_len: 8,
        };
        let pinned_buf = ActiveArrayBuffer::Pinned {
            _array: gc_obj.clone(),
            pin_count: 1,
        };
        assert!(format!("{copy_buf:?}").contains("Copy"));
        assert!(format!("{pinned_buf:?}").contains("Pinned"));

        let s_u16 = ActiveStringBuffer::Utf16Copy(vec![65u16, 0].into_boxed_slice());
        let s_utf8 = ActiveStringBuffer::Mutf8Copy(vec![b'A', 0].into_boxed_slice());
        let s_pin = ActiveStringBuffer::Pinned {
            _backing_array: gc_obj.clone(),
            pin_count: 1,
        };
        assert!(format!("{s_u16:?}").contains("Utf16Copy"));
        assert!(format!("{s_utf8:?}").contains("Mutf8Copy"));
        assert!(format!("{s_pin:?}").contains("Pinned"));
        assert!(format!("{runtime:?}").contains("JniRuntime"));

        let guard = runtime.enter_native_call(thread.clone());
        assert!(format!("{:?}", guard.env_box()).contains("JniEnvBox"));
        guard
            .env_box()
            .set_pending_exception(Value::Object(Some(gc_obj)));
        {
            let nested = runtime.enter_native_call(thread);
            assert!(!nested.env_box().has_pending_exception());
        }
        assert!(guard.env_box().has_pending_exception());
        let _ = guard.env_box().take_pending_exception();

        let vm_box_ptr = runtime.java_vm_box_ptr();
        // SAFETY: `vm_box_ptr` is owned by `runtime` while `vm` is alive.
        let vm_box_dbg = unsafe { format!("{:?}", *vm_box_ptr) };
        assert!(vm_box_dbg.contains("JavaVmBox"));

        let hook = VmJniLibraryHook {
            runtime: Arc::downgrade(&runtime),
            libraries: Weak::new(),
        };
        assert!(format!("{hook:?}").contains("VmJniLibraryHook"));
        assert_eq!(hook.on_load(999_999, "missing", false)?, JniVersion::V1_1);
        assert_eq!(
            hook.on_load(999_999, "libmissing.so", true)?,
            JniVersion::V1_1
        );
        hook.on_unload(999_999, "missing", false);
        hook.on_unload(999_999, "libmissing.so", true);

        let dead_hook = VmJniLibraryHook {
            runtime: Weak::new(),
            libraries: Weak::new(),
        };
        assert_eq!(
            dead_hook.on_load(999_999, "missing", false)?,
            JniVersion::V1_6
        );
        dead_hook.on_unload(999_999, "missing", false);

        // Shutting down with an active env cleans up `remaining_envs`.
        runtime.shutdown();
        drop(guard);
        Ok(())
    }
}
