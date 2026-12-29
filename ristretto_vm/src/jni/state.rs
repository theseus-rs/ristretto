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
use portable_atomic::AtomicU64;
use ristretto_classloader::{Class, GcObject, Method, Value};
use ristretto_intrinsics::native_library::{
    JniLibraryHook, JniVersion, NativeLibraries, libraries as native_libraries, library_stem,
};
use ristretto_types::Thread as _;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::c_void;
use std::fmt::{self, Debug, Formatter};
use std::ptr::{NonNull, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::thread::ThreadId;

thread_local! {
    /// Stack of active `Agent_OnLoad` JVMTI env recorders on the current OS thread so failed
    /// agent loads roll back only their own `jvmtiEnv*` allocations (safe under concurrency).
    static AGENT_LOAD_JVMTI_ENVS: RefCell<Vec<Vec<usize>>> = const { RefCell::new(Vec::new()) };
    /// Stack of active `JNI_OnLoad` `RegisterNatives` recorders so a failing `JNI_OnLoad` rolls
    /// back registered function pointers before `dlclose()`.
    static ONLOAD_REGISTERED_NATIVES: RefCell<Vec<Vec<RegisteredNativeUndo>>> =
        const { RefCell::new(Vec::new()) };
    /// Active `(runtime_ptr, logical_tid, env_ptr)` pinned by an enclosing [`FastJniPin`] on the
    /// current OS thread so nested `execute_fast` frames inherit `cached_jni_env` with zero locks.
    #[cfg(not(target_family = "wasm"))]
    static CURRENT_FAST_JNI_ENV: Cell<(usize, u64, *mut JniEnvBox)> =
        const { Cell::new((0, 0, null_mut())) };
}

struct RegisteredNativeUndo {
    class_ptr: usize,
    name: String,
    descriptor: String,
    new_fn_ptr: usize,
    prev: Option<(Weak<Class>, usize)>,
}

/// Scoped recorder for `jvmtiEnv*` allocations made during a single `Agent_OnLoad` call.
pub(crate) struct JvmtiAgentLoadScope {
    active: bool,
}

impl JvmtiAgentLoadScope {
    fn enter() -> Self {
        AGENT_LOAD_JVMTI_ENVS.with(|stack| stack.borrow_mut().push(Vec::new()));
        Self { active: true }
    }

    /// Commits the agent load, keeping recorded JVMTI environments registered for VM lifetime.
    pub(crate) fn commit(mut self) {
        if self.active {
            self.active = false;
            AGENT_LOAD_JVMTI_ENVS.with(|stack| {
                let _ = stack.borrow_mut().pop();
            });
        }
    }

    /// Rolls back and disposes every `jvmtiEnv*` created during this failed `Agent_OnLoad`.
    pub(crate) fn rollback(mut self, runtime: &JniRuntime) {
        if self.active {
            self.active = false;
            let recorded = AGENT_LOAD_JVMTI_ENVS
                .with(|stack| stack.borrow_mut().pop())
                .unwrap_or_default();
            runtime.dispose_recorded_jvmti_envs(&recorded);
        }
    }
}

impl Drop for JvmtiAgentLoadScope {
    fn drop(&mut self) {
        if self.active {
            self.active = false;
            AGENT_LOAD_JVMTI_ENVS.with(|stack| {
                let _ = stack.borrow_mut().pop();
            });
        }
    }
}

struct OnLoadRegisterNativesScope {
    active: bool,
}

impl OnLoadRegisterNativesScope {
    fn enter() -> Self {
        ONLOAD_REGISTERED_NATIVES.with(|stack| stack.borrow_mut().push(Vec::new()));
        Self { active: true }
    }

    fn commit(mut self) {
        if self.active {
            self.active = false;
            ONLOAD_REGISTERED_NATIVES.with(|stack| {
                let _ = stack.borrow_mut().pop();
            });
        }
    }

    fn rollback(mut self, runtime: &JniRuntime) {
        if self.active {
            self.active = false;
            let undos = ONLOAD_REGISTERED_NATIVES
                .with(|stack| stack.borrow_mut().pop())
                .unwrap_or_default();
            runtime.rollback_registered_natives(undos);
        }
    }
}

impl Drop for OnLoadRegisterNativesScope {
    fn drop(&mut self) {
        if self.active {
            self.active = false;
            ONLOAD_REGISTERED_NATIVES.with(|stack| {
                let _ = stack.borrow_mut().pop();
            });
        }
    }
}

/// Raw heap-allocated slice obtained from `Box::into_raw` so handing out raw pointers to C/JNI
/// code and reading/writing through them never violates Rust's `Box` `noalias` / Stacked Borrows
/// rules when stored in a `HashMap` or accessed during `JNI_COMMIT`.
pub(crate) struct RawOwnedSlice<T> {
    ptr: NonNull<T>,
    len: usize,
}

// SAFETY: `RawOwnedSlice<T>` exclusively owns its heap allocation and is synchronized by locks.
unsafe impl<T: Send> Send for RawOwnedSlice<T> {}
// SAFETY: `RawOwnedSlice<T>` exclusively owns its heap allocation and is synchronized by locks.
unsafe impl<T: Sync> Sync for RawOwnedSlice<T> {}

impl<T> RawOwnedSlice<T> {
    /// Transfers ownership of `boxed` into a raw pointer + length pair without invalidating
    /// pointers subsequently derived from [`Self::as_ptr`] / [`Self::as_mut_ptr`].
    pub(crate) fn from_boxed_slice(boxed: Box<[T]>) -> Self {
        let len = boxed.len();
        let raw = Box::into_raw(boxed).cast::<T>();
        // SAFETY: `Box::into_raw` always returns a non-null, properly aligned pointer.
        let ptr = unsafe { NonNull::new_unchecked(raw) };
        Self { ptr, len }
    }

    #[inline]
    pub(crate) fn as_ptr(&self) -> *const T {
        self.ptr.as_ptr()
    }

    #[inline]
    pub(crate) fn as_mut_ptr(&self) -> *mut T {
        self.ptr.as_ptr()
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.len
    }
}

impl<T> Drop for RawOwnedSlice<T> {
    fn drop(&mut self) {
        let slice_ptr = std::ptr::slice_from_raw_parts_mut(self.ptr.as_ptr(), self.len);
        // SAFETY: `slice_ptr` was produced by `Box::into_raw` on a `Box<[T]>` of length `self.len`.
        unsafe {
            drop(Box::from_raw(slice_ptr));
        }
    }
}

impl<T> Debug for RawOwnedSlice<T> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("RawOwnedSlice")
            .field("len", &self.len)
            .finish_non_exhaustive()
    }
}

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
    /// Heap-allocated copy (aligned to 8 bytes via `RawOwnedSlice<u64>`) returned by `Get*ArrayElements`.
    Copy {
        array: GcObject,
        kind: PrimitiveArrayKind,
        /// Raw 8-byte-aligned backing storage whose pointer is handed out to native code.
        storage: RawOwnedSlice<u64>,
        /// Byte length of valid elements.
        byte_len: usize,
    },
    /// Pinned direct pointer into flat Immix array storage returned by `GetPrimitiveArrayCritical`.
    Pinned {
        array: GcObject,
        kind: PrimitiveArrayKind,
        pin_count: usize,
    },
}

impl Debug for ActiveArrayBuffer {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Copy { kind, byte_len, .. } => f
                .debug_struct("ActiveArrayBuffer::Copy")
                .field("kind", kind)
                .field("byte_len", byte_len)
                .finish_non_exhaustive(),
            Self::Pinned {
                kind, pin_count, ..
            } => f
                .debug_struct("ActiveArrayBuffer::Pinned")
                .field("kind", kind)
                .field("pin_count", pin_count)
                .finish_non_exhaustive(),
        }
    }
}

/// Active native buffer handed out by `GetStringChars`, `GetStringUTFChars`, or `GetStringCritical`.
pub(crate) enum ActiveStringBuffer {
    /// Heap copy of UTF-16 `jchar` units (NUL-terminated) from `GetStringChars`.
    Utf16Copy {
        string: GcObject,
        storage: RawOwnedSlice<u16>,
    },
    /// Heap copy of Modified UTF-8 bytes (NUL-terminated) from `GetStringUTFChars`.
    Mutf8Copy {
        string: GcObject,
        storage: RawOwnedSlice<u8>,
    },
    /// Heap copy of UTF-16 `jchar` units from `GetStringCritical` (Latin-1 compact fallback).
    CriticalUtf16Copy {
        string: GcObject,
        storage: RawOwnedSlice<u16>,
    },
    /// Direct pinned pointer into a Java `char[]` or compact UTF-16 `byte[]` backing array.
    Pinned {
        #[expect(dead_code, reason = "keeps originating jstring GC-rooted while pinned")]
        string: GcObject,
        backing_array: GcObject,
        pin_count: usize,
    },
}

impl Debug for ActiveStringBuffer {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Utf16Copy { storage, .. } => f
                .debug_tuple("ActiveStringBuffer::Utf16Copy")
                .field(&storage.len())
                .finish(),
            Self::Mutf8Copy { storage, .. } => f
                .debug_tuple("ActiveStringBuffer::Mutf8Copy")
                .field(&storage.len())
                .finish(),
            Self::CriticalUtf16Copy { storage, .. } => f
                .debug_tuple("ActiveStringBuffer::CriticalUtf16Copy")
                .field(&storage.len())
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
    pub(crate) owner_os_thread: Mutex<ThreadId>,
    pub(crate) local_refs: Mutex<LocalRefTable>,
    /// Lock-free dirty bit set whenever any local reference or user local frame is created on
    /// this `JniEnvBox`, allowing zero-mutex cleanup when top-level primitive native calls exit.
    pub(crate) has_local_refs: AtomicBool,
    pub(crate) pending_exception: Mutex<Option<Value>>,
    /// Lock-free mirror of `pending_exception.is_some()`, avoiding mutex lock on every JNI return.
    pub(crate) has_pending_exception: AtomicBool,
    /// Raw `Arc<Class>` pointer of the currently executing direct-JNI native method (`0` if none),
    /// pinned by the stub's `FastIcTable::owners` so `FindClass` honors the native class's loader
    /// without eagerly mirroring `thread.stack`.
    pub(crate) active_native_class: AtomicUsize,
    /// Raw `Arc<Method>` pointer of the currently executing direct-JNI native method (`0` if none).
    pub(crate) active_native_method: AtomicUsize,
    pub(crate) critical_depth: AtomicU32,
    /// Number of active `NativeCallEnvGuard` scopes currently borrowing this `JniEnvBox`.
    pub(crate) native_call_depth: AtomicU32,
    /// Number of active [`FastJniPin`] scopes keeping this `JniEnvBox` pinned in `env_stacks`
    /// across a synchronous Fast-JIT invocation so direct JNI stubs skip `env_state.lock()`.
    pub(crate) fast_pin_count: AtomicU32,
    /// Number of active `run_async` / `block_on_upcall` frames on this `JniEnvBox` (only when
    /// `> 0` is cross-OS-thread logical reuse eligible on a `current_thread` Tokio helper).
    pub(crate) in_upcall_depth: AtomicU32,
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
        if value.is_null() {
            return null_mut();
        }
        self.has_local_refs.store(true, Ordering::Release);
        self.local_refs.lock().add(value)
    }

    /// Creates a new local reference for a rooted [`GcObject`].
    pub(crate) fn new_local_ref_gc(&self, gc_obj: GcObject) -> jobject {
        self.has_local_refs.store(true, Ordering::Release);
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
    #[inline]
    pub(crate) fn has_pending_exception(&self) -> bool {
        self.has_pending_exception.load(Ordering::Acquire)
    }

    /// Stores a pending Java `Throwable` exception on this `JNIEnv`.
    pub(crate) fn set_pending_exception(&self, throwable: Value) {
        *self.pending_exception.lock() = Some(throwable);
        self.has_pending_exception.store(true, Ordering::Release);
    }

    /// Takes and clears the pending Java exception, if any.
    #[inline]
    pub(crate) fn take_pending_exception(&self) -> Option<Value> {
        if !self.has_pending_exception.load(Ordering::Acquire) {
            return None;
        }
        let mut guard = self.pending_exception.lock();
        self.has_pending_exception.store(false, Ordering::Release);
        guard.take()
    }

    /// Clones the pending Java exception without clearing it.
    pub(crate) fn peek_pending_exception(&self) -> Option<Value> {
        if !self.has_pending_exception.load(Ordering::Acquire) {
            return None;
        }
        self.pending_exception.lock().clone()
    }

    /// Returns the defining [`Class`] of the active direct-JNI native method on this `JNIEnv`, if
    /// one is currently executing.
    #[inline]
    pub(crate) fn active_native_class_arc(&self) -> Option<Arc<Class>> {
        let ptr = self.active_native_class.load(Ordering::Acquire);
        if ptr == 0 {
            return None;
        }
        let raw = ptr as *const Class;
        // SAFETY: `active_native_class` is set from an `Arc<Class>` pinned in the active JNI
        // stub's `FastIcTable::owners` for the entire duration of the native call.
        unsafe {
            Arc::increment_strong_count(raw);
            Some(Arc::from_raw(raw))
        }
    }

    /// Upgrades the owning [`VM`] weak reference.
    pub(crate) fn vm(&self) -> Option<Arc<VM>> {
        self.vm.upgrade()
    }
}

/// Entry for an explicitly registered native method (`RegisterNatives`).
struct RegisteredNativeEntry {
    class: Weak<Class>,
    name: String,
    descriptor: String,
    fn_ptr: usize,
}

/// Cached resolved JNI target pointer for a `(Class, Method)` pair.
struct ResolvedNativeEntry {
    class: Weak<Class>,
    method: Weak<Method>,
    fn_ptr: usize,
    /// Library handle owning `fn_ptr` (`0` for `RegisterNatives` entries).
    lib_handle: i64,
}

/// Unified mutex-protected state for all active per-thread `JniEnvBox` tables and shutdown flag
/// so lookup, depth updates, unlinking, and freeing are strictly atomic with zero TOCTOU UAF.
struct EnvState {
    /// Per-OS-thread stack of active `JniEnvBox` pointers belonging to this VM.
    env_stacks: HashMap<ThreadId, Vec<usize>>,
    /// Active `JniEnvBox` pointer indexed by logical Java thread ID (preserves `JNIEnv*` identity
    /// when a `current_thread` Tokio upcall resumes on a helper OS thread).
    env_by_logical_thread: HashMap<u64, usize>,
    /// Set once `DestroyJavaVM` has passed thread draining or `JniRuntime::shutdown` has begun,
    /// rejecting any new foreign env attachments before `VM::drop` reclaims envs.
    closing: bool,
    shut_down: bool,
}

/// Mutex-protected registry of native JVMTI environments allocated via unified `JavaVM::GetEnv`
/// synchronized with teardown closing and shutdown so post-teardown envs are never published.
struct JvmtiEnvState {
    envs: Vec<usize>,
    closing: bool,
    shut_down: bool,
}

/// Per-VM JNI runtime coordinator.
pub(crate) struct JniRuntime {
    vm: Weak<VM>,
    java_vm_box: usize,
    /// Per-VM writable `JNINativeInterface_` table (LWJGL 3 writes `reserved3` via
    /// `ThreadLocalUtil.setFunctionMissingAddresses`, which requires writable memory).
    native_interface: usize,
    pub(crate) java_major_version: u16,
    pub(crate) tokio_handle: Option<tokio::runtime::Handle>,
    pub(crate) check_jni: bool,
    pub(crate) global_refs: GlobalRefTable,
    pub(crate) weak_global_refs: WeakGlobalRefTable,
    pub(crate) ids: IdRegistry,
    registered_natives: RwLock<HashMap<usize, Vec<RegisteredNativeEntry>>>,
    resolved_natives: RwLock<HashMap<(usize, usize), ResolvedNativeEntry>>,
    native_cache_epoch: AtomicU64,
    pub(crate) active_arrays: Mutex<HashMap<usize, ActiveArrayBuffer>>,
    pub(crate) active_strings: Mutex<HashMap<usize, ActiveStringBuffer>>,
    /// Unified lock protecting `env_stacks`, `env_by_logical_thread`, and shutdown transition.
    env_state: Mutex<EnvState>,
    /// Weak handle to the primordial thread so `JNI_OnUnload` during `VM::drop` can still obtain
    /// a live `JNIEnv*` via `(*JavaVM)->GetEnv`.
    primordial_thread: Mutex<Option<Weak<Thread>>>,
    /// Native JVMTI environment boxes allocated via unified `JavaVM::GetEnv` (freed on shutdown).
    jvmti_envs: Mutex<JvmtiEnvState>,
    /// True while primordial thread `1` is actively attached as a foreign `JNI_CreateJavaVM` thread.
    pub(crate) primordial_foreign_attached: AtomicBool,
    /// Single-shot guard ensuring `DestroyJavaVM` runs teardown at most once.
    pub(crate) destroying: AtomicBool,
    /// Fast-path mirror of the teardown-closing gate set before `unregister_active_vm` and on
    /// `shutdown()`.
    closing: AtomicBool,
    shut_down: AtomicBool,
}

impl Debug for JniRuntime {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let reg_count: usize = self.registered_natives.read().values().map(Vec::len).sum();
        f.debug_struct("JniRuntime")
            .field("check_jni", &self.check_jni)
            .field("registered_natives", &reg_count)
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
    pub(crate) fn new(vm: Weak<VM>, java_major_version: u16, check_jni: bool) -> Arc<Self> {
        let tokio_handle = tokio::runtime::Handle::try_current().ok();
        let java_vm_box = Box::into_raw(Box::new(JavaVmBox {
            functions: &raw const JNI_INVOKE_INTERFACE,
            vm: vm.clone(),
            owned_vm: Mutex::new(None),
            owned_tokio: Mutex::new(None),
        }));
        let native_interface = Box::into_raw(Box::new(if check_jni {
            CHECKED_JNI_NATIVE_INTERFACE
        } else {
            JNI_NATIVE_INTERFACE
        }));
        let runtime = Arc::new(Self {
            vm,
            java_vm_box: java_vm_box.expose_provenance(),
            native_interface: native_interface.expose_provenance(),
            java_major_version,
            tokio_handle,
            check_jni,
            global_refs: GlobalRefTable::default(),
            weak_global_refs: WeakGlobalRefTable::default(),
            ids: IdRegistry::default(),
            registered_natives: RwLock::new(HashMap::new()),
            resolved_natives: RwLock::new(HashMap::new()),
            native_cache_epoch: AtomicU64::new(0),
            active_arrays: Mutex::new(HashMap::new()),
            active_strings: Mutex::new(HashMap::new()),
            env_state: Mutex::new(EnvState {
                env_stacks: HashMap::new(),
                env_by_logical_thread: HashMap::new(),
                closing: false,
                shut_down: false,
            }),
            primordial_thread: Mutex::new(None),
            jvmti_envs: Mutex::new(JvmtiEnvState {
                envs: Vec::new(),
                closing: false,
                shut_down: false,
            }),
            primordial_foreign_attached: AtomicBool::new(false),
            destroying: AtomicBool::new(false),
            closing: AtomicBool::new(false),
            shut_down: AtomicBool::new(false),
        });
        register_active_vm(runtime.java_vm_box, Arc::downgrade(&runtime));
        runtime
    }

    /// Records the primordial thread so teardown callbacks (`JNI_OnUnload`) can obtain a `JNIEnv*`
    /// even after `Arc<VM>`'s strong count has reached zero in `VM::drop`.
    pub(crate) fn set_primordial_thread(&self, thread: &Arc<Thread>) {
        *self.primordial_thread.lock() = Some(Arc::downgrade(thread));
    }

    pub(crate) fn primordial_thread_cached(&self) -> Option<Arc<Thread>> {
        self.primordial_thread
            .lock()
            .as_ref()
            .and_then(Weak::upgrade)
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

    /// Returns the per-VM writable `JNINativeInterface_` table pointer.
    #[inline]
    #[must_use]
    fn native_interface_ptr(&self) -> *const JniNativeInterface {
        std::ptr::with_exposed_provenance::<JniNativeInterface>(self.native_interface)
    }

    /// Returns `true` if [`Self::shutdown`] has begun.
    #[inline]
    #[must_use]
    pub(crate) fn is_shut_down(&self) -> bool {
        self.shut_down.load(Ordering::Acquire)
    }

    /// Returns `true` if teardown has entered the closing phase or [`Self::shutdown`] has begun.
    #[inline]
    #[must_use]
    pub(crate) fn is_closing_or_shut_down(&self) -> bool {
        self.closing.load(Ordering::Acquire) || self.shut_down.load(Ordering::Acquire)
    }

    /// Transitions the runtime into the teardown-closing phase so subsequent `AttachCurrentThread`
    /// and JVMTI `GetEnv` calls atomically reject new environment publication under lock before
    /// `unregister_active_vm` and `VM::drop` run.
    pub(crate) fn begin_teardown_close(&self) {
        self.closing.store(true, Ordering::Release);
        self.env_state.lock().closing = true;
        self.jvmti_envs.lock().closing = true;
    }

    /// Registers a native JVMTI environment pointer allocated through `JavaVM::GetEnv` so it is
    /// disposed on VM shutdown (or on failed `Agent_OnLoad` rollback).
    ///
    /// Returns `false` (without registering) if teardown is closing or shut down; the caller must
    /// immediately dispose `env_addr`.
    #[must_use]
    pub(crate) fn record_jvmti_env(&self, env_addr: usize) -> bool {
        {
            let mut state = self.jvmti_envs.lock();
            if state.closing || state.shut_down {
                return false;
            }
            state.envs.push(env_addr);
        }
        AGENT_LOAD_JVMTI_ENVS.with(|stack| {
            if let Some(current) = stack.borrow_mut().last_mut() {
                current.push(env_addr);
            }
        });
        true
    }

    /// Begins a concurrency-safe rollback scope for `jvmtiEnv*` allocations made during an
    /// `Agent_OnLoad` invocation on the current OS thread.
    #[must_use]
    pub(crate) fn begin_jvmti_agent_load_scope(&self) -> JvmtiAgentLoadScope {
        let _ = self;
        JvmtiAgentLoadScope::enter()
    }

    /// Disposes and frees only the specific native JVMTI environments listed in `recorded`.
    pub(crate) fn dispose_recorded_jvmti_envs(&self, recorded: &[usize]) {
        if recorded.is_empty() {
            return;
        }
        let recorded_set: std::collections::HashSet<usize> = recorded.iter().copied().collect();
        let to_dispose: Vec<usize> = {
            let mut state = self.jvmti_envs.lock();
            let mut removed = Vec::new();
            state.envs.retain(|addr| {
                if recorded_set.contains(addr) {
                    removed.push(*addr);
                    false
                } else {
                    true
                }
            });
            removed
        };
        for env_addr in to_dispose {
            crate::jvmti::native_abi::dispose_native_jvmti_env(env_addr);
        }
    }

    /// Registers an explicit native method binding (`RegisterNatives`).
    pub(crate) fn register_native(
        &self,
        class: &Arc<Class>,
        name: String,
        descriptor: String,
        fn_ptr: usize,
    ) {
        let class_ptr = Arc::as_ptr(class) as usize;
        let mut map = self.registered_natives.write();
        // Periodically sweep dead `Weak<Class>` entries across ALL buckets so unloaded classes'
        // `ArcInner<Class>` allocations are released instead of being pinned forever.
        if !map.contains_key(&class_ptr) && !map.is_empty() {
            map.retain(|_, entries| {
                entries.retain(|e| e.class.strong_count() > 0);
                !entries.is_empty()
            });
        }
        let entries = map.entry(class_ptr).or_default();
        entries.retain(|e| e.class.strong_count() > 0);
        let prev = if let Some(existing) = entries
            .iter_mut()
            .find(|e| e.name == name && e.descriptor == descriptor)
        {
            let prev_entry = (existing.class.clone(), existing.fn_ptr);
            existing.class = Arc::downgrade(class);
            existing.fn_ptr = fn_ptr;
            Some(prev_entry)
        } else {
            entries.push(RegisteredNativeEntry {
                class: Arc::downgrade(class),
                name: name.clone(),
                descriptor: descriptor.clone(),
                fn_ptr,
            });
            None
        };
        drop(map);
        self.invalidate_natives_for_class(class_ptr);
        ONLOAD_REGISTERED_NATIVES.with(|stack| {
            if let Some(current) = stack.borrow_mut().last_mut() {
                current.push(RegisteredNativeUndo {
                    class_ptr,
                    name,
                    descriptor,
                    new_fn_ptr: fn_ptr,
                    prev,
                });
            }
        });
    }

    /// Rolls back `RegisterNatives` bindings registered during a failed `JNI_OnLoad` before the
    /// library is unloaded (`dlclose`), avoiding dangling native function pointers.
    fn rollback_registered_natives(&self, undos: Vec<RegisteredNativeUndo>) {
        if undos.is_empty() {
            return;
        }
        let mut map = self.registered_natives.write();
        let mut invalidated_classes = Vec::with_capacity(undos.len());
        for undo in undos.into_iter().rev() {
            invalidated_classes.push(undo.class_ptr);
            let Some(entries) = map.get_mut(&undo.class_ptr) else {
                continue;
            };
            let expected_fn = undo.new_fn_ptr;
            if let Some(pos) = entries.iter().position(|e| {
                e.name == undo.name && e.descriptor == undo.descriptor && e.fn_ptr == expected_fn
            }) {
                if let Some((prev_class, prev_fn)) = undo.prev {
                    if let Some(entry) = entries.get_mut(pos) {
                        entry.class = prev_class;
                        entry.fn_ptr = prev_fn;
                    }
                } else {
                    entries.remove(pos);
                }
            }
            if entries.is_empty() {
                map.remove(&undo.class_ptr);
            }
        }
        drop(map);
        for class_ptr in invalidated_classes {
            self.invalidate_natives_for_class(class_ptr);
        }
    }

    /// Unregisters all explicitly registered native methods for `class_ptr` (`UnregisterNatives`).
    pub(crate) fn unregister_natives(&self, class_ptr: usize) {
        self.registered_natives.write().remove(&class_ptr);
        self.invalidate_natives_for_class(class_ptr);
    }

    /// Returns the current monotonic JNI symbol cache invalidation epoch.
    #[inline]
    #[must_use]
    pub(crate) fn native_cache_epoch(&self) -> u64 {
        self.native_cache_epoch.load(Ordering::Acquire)
    }

    /// Looks up a previously resolved JNI function pointer for `(class, method)` without
    /// repeating `ClassLoader` inspection, symbol mangling, or `dlsym` traversal.
    #[inline]
    #[must_use]
    pub(crate) fn find_cached_native(
        &self,
        class: &Arc<Class>,
        method: &Arc<Method>,
    ) -> Option<usize> {
        let key = (Arc::as_ptr(class) as usize, Arc::as_ptr(method) as usize);
        let cache = self.resolved_natives.read();
        let entry = cache.get(&key)?;
        (entry
            .class
            .upgrade()
            .is_some_and(|live| Arc::ptr_eq(&live, class))
            && entry
                .method
                .upgrade()
                .is_some_and(|live| Arc::ptr_eq(&live, method)))
        .then_some(entry.fn_ptr)
    }

    /// Caches a resolved JNI function pointer for `(class, method)` if no invalidation
    /// (`RegisterNatives`, `UnregisterNatives`, or library unload) occurred since `expected_epoch`.
    pub(crate) fn cache_resolved_native(
        &self,
        expected_epoch: u64,
        class: &Arc<Class>,
        method: &Arc<Method>,
        fn_ptr: usize,
        lib_handle: i64,
    ) {
        let key = (Arc::as_ptr(class) as usize, Arc::as_ptr(method) as usize);
        let mut cache = self.resolved_natives.write();
        if self.native_cache_epoch.load(Ordering::Acquire) != expected_epoch {
            return;
        }
        if !cache.contains_key(&key) && cache.len() >= 256 && cache.len().is_power_of_two() {
            cache.retain(|_, entry| {
                entry.class.strong_count() > 0 && entry.method.strong_count() > 0
            });
        }
        cache.insert(
            key,
            ResolvedNativeEntry {
                class: Arc::downgrade(class),
                method: Arc::downgrade(method),
                fn_ptr,
                lib_handle,
            },
        );
    }

    /// Invalidates all cached native method pointers belonging to `class_ptr`.
    pub(crate) fn invalidate_natives_for_class(&self, class_ptr: usize) {
        {
            let mut cache = self.resolved_natives.write();
            self.native_cache_epoch.fetch_add(1, Ordering::AcqRel);
            cache.retain(|&(c_ptr, _), entry| {
                c_ptr != class_ptr
                    && entry.class.strong_count() > 0
                    && entry.method.strong_count() > 0
            });
        }
        if let Some(vm) = self.vm.upgrade()
            && let Some(compiler) = vm.compiler()
        {
            compiler.invalidate_jni_trampolines_for_class(class_ptr);
        }
    }

    /// Invalidates all cached native method pointers owned by library `lib_handle` before unload.
    pub(crate) fn invalidate_natives_for_library(&self, lib_handle: i64) {
        {
            let mut cache = self.resolved_natives.write();
            self.native_cache_epoch.fetch_add(1, Ordering::AcqRel);
            cache.retain(|_, entry| {
                entry.lib_handle != lib_handle
                    && entry.class.strong_count() > 0
                    && entry.method.strong_count() > 0
            });
        }
        if let Some(vm) = self.vm.upgrade()
            && let Some(compiler) = vm.compiler()
        {
            compiler.invalidate_all_jni_trampolines();
        }
    }

    /// Looks up an explicitly registered native function pointer without allocating temporary
    /// strings, verifying the declaring class is still live.
    #[must_use]
    pub(crate) fn find_registered_native(
        &self,
        class: &Arc<Class>,
        name: &str,
        descriptor: &str,
    ) -> Option<usize> {
        let class_ptr = Arc::as_ptr(class) as usize;
        let map = self.registered_natives.read();
        let entries = map.get(&class_ptr)?;
        entries.iter().find_map(|entry| {
            (entry.name == name
                && entry.descriptor == descriptor
                && entry
                    .class
                    .upgrade()
                    .is_some_and(|live| Arc::ptr_eq(&live, class)))
            .then_some(entry.fn_ptr)
        })
    }

    /// Returns the active `JniEnvBox` pointer for the current OS thread, if any.
    #[must_use]
    pub(crate) fn current_env_ptr(&self) -> Option<*mut JniEnvBox> {
        let tid = std::thread::current().id();
        let state = self.env_state.lock();
        let addr = state
            .env_stacks
            .get(&tid)
            .and_then(|stack| stack.last().copied())?;
        Some(std::ptr::with_exposed_provenance_mut::<JniEnvBox>(addr))
    }

    /// Returns the active `JniEnvBox` pointer for the current OS thread if teardown has not entered
    /// closing/shutdown; returns `Err(())` once teardown is closing or shut down.
    pub(crate) fn current_env_ptr_if_open(
        &self,
    ) -> std::result::Result<Option<*mut JniEnvBox>, ()> {
        let tid = std::thread::current().id();
        let state = self.env_state.lock();
        if state.closing || state.shut_down {
            return Err(());
        }
        let ptr = state
            .env_stacks
            .get(&tid)
            .and_then(|stack| stack.last().copied())
            .map(std::ptr::with_exposed_provenance_mut::<JniEnvBox>);
        Ok(ptr)
    }

    /// Safely clones the `Arc<Thread>` for the current OS thread's active `JniEnvBox` while
    /// holding `env_state.lock()` (avoiding unlocked dereference races).
    #[must_use]
    pub(crate) fn current_env_thread(&self) -> Option<Arc<Thread>> {
        let tid = std::thread::current().id();
        let state = self.env_state.lock();
        let addr = state
            .env_stacks
            .get(&tid)
            .and_then(|stack| stack.last().copied())?;
        let ptr = std::ptr::with_exposed_provenance_mut::<JniEnvBox>(addr);
        // SAFETY: `ptr` is registered in `state.env_stacks` and cannot be freed while we hold `state`.
        Some(unsafe { (&*ptr).thread.clone() })
    }

    /// Safely reads `(thread_id, native_call_depth)` for the current OS thread's active `JniEnvBox`
    /// while holding `env_state.lock()`.
    #[must_use]
    pub(crate) fn current_env_thread_id_and_depth(&self) -> Option<(u64, u32)> {
        let tid = std::thread::current().id();
        let state = self.env_state.lock();
        let addr = state
            .env_stacks
            .get(&tid)
            .and_then(|stack| stack.last().copied())?;
        let ptr = std::ptr::with_exposed_provenance_mut::<JniEnvBox>(addr);
        // SAFETY: `ptr` is registered in `state.env_stacks` and cannot be freed while we hold `state`.
        let env_ref = unsafe { &*ptr };
        Some((
            env_ref.thread.id(),
            env_ref.native_call_depth.load(Ordering::Acquire),
        ))
    }

    /// Removes all occurrences of `addr` from both `env_stacks` and `env_by_logical_thread`.
    fn unlink_env_addr(state: &mut EnvState, addr: usize) {
        state.env_stacks.retain(|_, stack| {
            stack.retain(|&entry| entry != addr);
            !stack.is_empty()
        });
        state.env_by_logical_thread.retain(|_, &mut a| a != addr);
    }

    /// Allocates a fresh `JniEnvBox` bound to `thread` and pushes it on the current OS thread's
    /// env stack (used by `AttachCurrentThread` / `JNI_CreateJavaVM`).
    ///
    /// Returns `None` without publishing or leaking if teardown is closing or has shut down.
    #[must_use]
    pub(crate) fn push_env(
        self: &Arc<Self>,
        thread: Arc<Thread>,
        is_attached_foreign: bool,
        is_daemon: bool,
    ) -> Option<*mut JniEnvBox> {
        self.push_env_with_depth(thread, is_attached_foreign, is_daemon, 0)
            .map(|(ptr, _)| ptr)
    }

    fn allocate_env_box(
        self: &Arc<Self>,
        thread: Arc<Thread>,
        os_tid: ThreadId,
        is_attached_foreign: bool,
        is_daemon: bool,
        initial_depth: u32,
    ) -> *mut JniEnvBox {
        let functions = self.native_interface_ptr();
        Box::into_raw(Box::new(JniEnvBox {
            functions,
            java_vm: self.java_vm_box_ptr(),
            vm: self.vm.clone(),
            runtime: Arc::clone(self),
            thread,
            owner_os_thread: Mutex::new(os_tid),
            local_refs: Mutex::new(LocalRefTable::new()),
            has_local_refs: AtomicBool::new(false),
            pending_exception: Mutex::new(None),
            has_pending_exception: AtomicBool::new(false),
            active_native_class: AtomicUsize::new(0),
            active_native_method: AtomicUsize::new(0),
            critical_depth: AtomicU32::new(0),
            native_call_depth: AtomicU32::new(initial_depth),
            fast_pin_count: AtomicU32::new(0),
            in_upcall_depth: AtomicU32::new(0),
            is_attached_foreign,
            is_daemon,
            check_jni: self.check_jni,
        }))
    }

    fn publish_env_box(
        state: &mut EnvState,
        os_tid: ThreadId,
        logical_tid: u64,
        addr: usize,
    ) -> bool {
        state.env_stacks.entry(os_tid).or_default().push(addr);
        // Preserve any pre-existing logical-thread entry if another OS thread already holds one;
        // if an entry already existed, this newly allocated box is transient and must be freed
        // when its guard drops rather than kept persistently.
        match state.env_by_logical_thread.entry(logical_tid) {
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert(addr);
                false
            }
            std::collections::hash_map::Entry::Occupied(_) => true,
        }
    }

    fn push_env_with_depth(
        self: &Arc<Self>,
        thread: Arc<Thread>,
        is_attached_foreign: bool,
        is_daemon: bool,
        initial_depth: u32,
    ) -> Option<(*mut JniEnvBox, bool)> {
        if initial_depth == 0 && self.is_closing_or_shut_down() {
            return None;
        }
        let logical_tid = thread.id();
        let primordial = (logical_tid == 1).then(|| Arc::clone(&thread));
        let os_tid = std::thread::current().id();
        let env_box = self.allocate_env_box(
            thread,
            os_tid,
            is_attached_foreign,
            is_daemon,
            initial_depth,
        );
        let addr = env_box.expose_provenance();
        let is_transient = {
            let mut state = self.env_state.lock();
            if initial_depth == 0 && (state.closing || state.shut_down) {
                drop(state);
                // SAFETY: `env_box` was allocated above and never published into `env_state`.
                unsafe {
                    drop(Box::from_raw(env_box));
                }
                return None;
            }
            Self::publish_env_box(&mut state, os_tid, logical_tid, addr)
        };
        if let Some(primordial_thread) = primordial {
            self.set_primordial_thread(&primordial_thread);
        }
        Some((env_box, is_transient))
    }

    fn push_native_call_env(self: &Arc<Self>, thread: Arc<Thread>) -> (*mut JniEnvBox, bool) {
        let logical_tid = thread.id();
        let primordial = (logical_tid == 1).then(|| Arc::clone(&thread));
        let os_tid = std::thread::current().id();
        let env_box = self.allocate_env_box(thread, os_tid, false, false, 1);
        let addr = env_box.expose_provenance();
        let is_transient = {
            let mut state = self.env_state.lock();
            Self::publish_env_box(&mut state, os_tid, logical_tid, addr)
        };
        if let Some(primordial_thread) = primordial {
            self.set_primordial_thread(&primordial_thread);
        }
        (env_box, is_transient)
    }

    /// Releases a retained non-foreign `JniEnvBox` when its owning Java thread terminates,
    /// freeing its `Arc<Thread>`, `ExecutionContext`, and `java.lang.Thread` GC roots immediately
    /// instead of holding them until `JniRuntime::shutdown()`.
    pub(crate) fn release_thread_env(&self, logical_tid: u64) {
        let to_free: Option<usize> = {
            let mut state = self.env_state.lock();
            let Some(&addr) = state.env_by_logical_thread.get(&logical_tid) else {
                return;
            };
            let ptr = std::ptr::with_exposed_provenance_mut::<JniEnvBox>(addr);
            // SAFETY: `addr` is owned by `state.env_by_logical_thread` while we hold `state`.
            let env_ref = unsafe { &*ptr };
            if env_ref.is_attached_foreign {
                return;
            }
            state.env_by_logical_thread.remove(&logical_tid);
            // Active native call guard or FastJniPin will observe `unlinked` and free on drop.
            (env_ref.native_call_depth.load(Ordering::Acquire) == 0
                && env_ref.fast_pin_count.load(Ordering::Acquire) == 0)
                .then(|| {
                    Self::unlink_env_addr(&mut state, addr);
                    addr
                })
        };
        if let Some(addr) = to_free {
            let ptr = std::ptr::with_exposed_provenance_mut::<JniEnvBox>(addr);
            // SAFETY: `addr` had `native_call_depth == 0` and was completely unlinked under lock.
            let boxed = unsafe { Box::from_raw(ptr) };
            boxed.local_refs.lock().clear();
            let _ = boxed.take_pending_exception();
            drop(boxed);
        }
    }

    /// Detaches and frees the current OS thread's top foreign-attached `JniEnvBox`.
    ///
    /// - Returns `Ok(None)` if the current OS thread is not attached (JNI spec: no-op `JNI_OK`).
    /// - Returns `Err(())` if the current thread is not foreign-attached OR still has an active
    ///   native call frame on the stack (JNI spec: `JNI_ERR`, preventing UAF on active guards).
    /// - Returns `Ok(Some(thread))` after detaching and freeing the foreign `JniEnvBox`.
    pub(crate) fn detach_foreign_env(&self) -> std::result::Result<Option<Arc<Thread>>, ()> {
        let tid = std::thread::current().id();
        let popped_addr = {
            let mut state = self.env_state.lock();
            let Some(&top_addr) = state.env_stacks.get(&tid).and_then(|stack| stack.last()) else {
                return Ok(None);
            };
            let top_ptr = std::ptr::with_exposed_provenance_mut::<JniEnvBox>(top_addr);
            // SAFETY: `top_ptr` is owned by `state.env_stacks` while we hold `state`.
            let top_ref = unsafe { &*top_ptr };
            if !top_ref.is_attached_foreign
                || top_ref.native_call_depth.load(Ordering::Acquire) > 0
                || top_ref.fast_pin_count.load(Ordering::Acquire) > 0
            {
                return Err(());
            }
            // Unlink ALL occurrences across `env_stacks` and `env_by_logical_thread` BEFORE
            // releasing the lock and reconstructing `Box::from_raw`.
            Self::unlink_env_addr(&mut state, top_addr);
            top_addr
        };
        let ptr = std::ptr::with_exposed_provenance_mut::<JniEnvBox>(popped_addr);
        // SAFETY: `ptr` had `native_call_depth == 0` and was completely unlinked under `env_state`.
        let boxed = unsafe { Box::from_raw(ptr) };
        boxed.local_refs.lock().clear();
        let _ = boxed.take_pending_exception();
        let thread = boxed.thread.clone();
        drop(boxed);
        Ok(Some(thread))
    }

    /// Returns the already-pinned `*mut JniEnvBox` (as `*mut u8`) if an enclosing `FastJniPin`
    /// on the current OS thread already owns the persistent `JniEnvBox` for `(self, thread)`,
    /// enabling nested `execute_fast` frames to enter the inline direct-JNI stub with zero locks.
    #[cfg(not(target_family = "wasm"))]
    #[inline]
    pub(crate) fn current_os_thread_fast_jni_env(
        self: &Arc<Self>,
        thread: &Arc<Thread>,
    ) -> *mut u8 {
        if self.is_shut_down() {
            return null_mut();
        }
        let rt_ptr = Arc::as_ptr(self) as usize;
        let logical_tid = thread.id();
        let (cached_rt, cached_tid, env_ptr) = CURRENT_FAST_JNI_ENV.get();
        if cached_rt == rt_ptr && cached_tid == logical_tid && !env_ptr.is_null() {
            env_ptr.cast::<u8>()
        } else {
            null_mut()
        }
    }

    /// Pins the persistent per-Java-thread [`JniEnvBox`] onto the current OS thread's `env_stacks`
    /// for the duration of a synchronous Fast-JIT invocation (`execute_fast` / `execute_fast_osr`)
    /// so subsequent direct C-ABI JNI calls run completely lock-free without touching `env_state`
    /// or `owner_os_thread`.
    ///
    /// Supports re-entrant pinning on the same `(os_tid, thread)` when `native_call_depth == 0`.
    /// Returns `None` if the runtime is shutting down, an unrelated `JNIEnv` is active on this OS
    /// thread's stack, or the thread's env is foreign-attached / currently inside a native call.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn try_acquire_fast_jni_pin(
        self: &Arc<Self>,
        thread: &Arc<Thread>,
    ) -> Option<FastJniPin> {
        if self.is_shut_down() {
            return None;
        }
        if thread.id() == 1 {
            self.set_primordial_thread(thread);
        }
        let os_tid = std::thread::current().id();
        let logical_tid = thread.id();
        let rt_ptr = Arc::as_ptr(self) as usize;

        let mut state = self.env_state.lock();
        if state.shut_down {
            return None;
        }
        let top_addr = state
            .env_stacks
            .get(&os_tid)
            .and_then(|s| s.last().copied());

        if let Some(&addr) = state.env_by_logical_thread.get(&logical_tid) {
            if top_addr.is_some_and(|top| top != addr) {
                return None;
            }
            let ptr = std::ptr::with_exposed_provenance_mut::<JniEnvBox>(addr);
            // SAFETY: `ptr` is registered in `state.env_by_logical_thread` while we hold `state`.
            let env_ref = unsafe { &*ptr };
            if !Arc::ptr_eq(&env_ref.thread, thread)
                || env_ref.is_attached_foreign
                || env_ref.native_call_depth.load(Ordering::Acquire) != 0
            {
                return None;
            }
            let prev_os_thread = {
                let mut owner = env_ref.owner_os_thread.lock();
                let prev = *owner;
                if env_ref.fast_pin_count.load(Ordering::Acquire) > 0 && prev != os_tid {
                    return None;
                }
                *owner = os_tid;
                (prev != os_tid).then_some(prev)
            };
            env_ref.fast_pin_count.fetch_add(1, Ordering::AcqRel);
            let pushed_os_stack = top_addr != Some(addr);
            if pushed_os_stack {
                state.env_stacks.entry(os_tid).or_default().push(addr);
            }
            let prev_tls = CURRENT_FAST_JNI_ENV.replace((rt_ptr, logical_tid, ptr));
            return Some(FastJniPin {
                runtime: Arc::clone(self),
                env_ptr: ptr,
                prev_os_thread,
                pushed_os_stack,
                prev_tls,
            });
        }

        if top_addr.is_some() {
            return None;
        }

        // Allocate a fresh persistent per-Java-thread `JniEnvBox` with `fast_pin_count == 1`.
        let functions = self.native_interface_ptr();
        let env_box = Box::into_raw(Box::new(JniEnvBox {
            functions,
            java_vm: self.java_vm_box_ptr(),
            vm: self.vm.clone(),
            runtime: Arc::clone(self),
            thread: Arc::clone(thread),
            owner_os_thread: Mutex::new(os_tid),
            local_refs: Mutex::new(LocalRefTable::new()),
            has_local_refs: AtomicBool::new(false),
            pending_exception: Mutex::new(None),
            has_pending_exception: AtomicBool::new(false),
            active_native_class: AtomicUsize::new(0),
            active_native_method: AtomicUsize::new(0),
            critical_depth: AtomicU32::new(0),
            native_call_depth: AtomicU32::new(0),
            fast_pin_count: AtomicU32::new(1),
            in_upcall_depth: AtomicU32::new(0),
            is_attached_foreign: false,
            is_daemon: false,
            check_jni: self.check_jni,
        }));
        let addr = env_box.expose_provenance();
        state.env_stacks.entry(os_tid).or_default().push(addr);
        state.env_by_logical_thread.insert(logical_tid, addr);
        let prev_tls = CURRENT_FAST_JNI_ENV.replace((rt_ptr, logical_tid, env_box));
        Some(FastJniPin {
            runtime: Arc::clone(self),
            env_ptr: env_box,
            prev_os_thread: None,
            pushed_os_stack: true,
            prev_tls,
        })
    }

    /// Enters a native call scope for `thread` on the current OS thread.
    ///
    /// If the current OS thread (or a logical Java thread currently suspended in `block_on_upcall`
    /// on a `current_thread` Tokio helper) already has an active `JNIEnv` for the same Java
    /// `thread`, reuses that `JNIEnv*` and pushes a native-call boundary local reference frame.
    /// Otherwise allocates a scoped `JniEnvBox` initialized with `native_call_depth == 1` before
    /// publishing so concurrent `shutdown()` cannot free it.
    pub(crate) fn enter_native_call(self: &Arc<Self>, thread: Arc<Thread>) -> NativeCallEnvGuard {
        if thread.id() == 1 {
            self.set_primordial_thread(&thread);
        }
        let os_tid = std::thread::current().id();
        let logical_tid = thread.id();

        let reused: Option<(*mut JniEnvBox, bool, bool, Option<ThreadId>)> = {
            let mut state = self.env_state.lock();
            let same_os = state
                .env_stacks
                .get(&os_tid)
                .and_then(|stack| stack.last().copied())
                .and_then(|addr| {
                    let ptr = std::ptr::with_exposed_provenance_mut::<JniEnvBox>(addr);
                    // SAFETY: `ptr` is alive while we hold `state`.
                    let env_ref = unsafe { &*ptr };
                    Arc::ptr_eq(&env_ref.thread, &thread).then_some(ptr)
                });
            let (existing_ptr, from_same_os) = if let Some(ptr) = same_os {
                (Some(ptr), true)
            } else {
                let logical = state
                    .env_by_logical_thread
                    .get(&logical_tid)
                    .copied()
                    .and_then(|addr| {
                        let ptr = std::ptr::with_exposed_provenance_mut::<JniEnvBox>(addr);
                        // SAFETY: `ptr` is alive while we hold `state`.
                        let env_ref = unsafe { &*ptr };
                        // Reuse the persistent per-Java-thread `JniEnvBox` when it is idle
                        // (`native_call_depth == 0`, preserving `JNIEnv*` identity and any
                        // LWJGL-mutated `functions` table across JNI calls) OR when its owner
                        // OS thread is suspended inside `run_async` / `block_on_upcall`.
                        let idle = env_ref.native_call_depth.load(Ordering::Acquire) == 0;
                        let in_upcall = env_ref.in_upcall_depth.load(Ordering::Acquire) > 0;
                        (Arc::ptr_eq(&env_ref.thread, &thread) && (idle || in_upcall))
                            .then_some(ptr)
                    });
                (logical, false)
            };

            if let Some(existing) = existing_ptr {
                // SAFETY: `existing` is alive while we hold `state`, and incrementing
                // `native_call_depth` under `state` pins it across lock release.
                let env_ref = unsafe { &*existing };
                let prev_depth = env_ref.native_call_depth.fetch_add(1, Ordering::AcqRel);
                let prev_os_thread = {
                    let mut owner = env_ref.owner_os_thread.lock();
                    let prev = *owner;
                    *owner = os_tid;
                    prev
                };
                let pushed_os_stack = !from_same_os;
                if pushed_os_stack {
                    state
                        .env_stacks
                        .entry(os_tid)
                        .or_default()
                        .push(existing.expose_provenance());
                }
                let is_nested = prev_depth > 0 || env_ref.is_attached_foreign;
                let restore_owner = (prev_os_thread != os_tid).then_some(prev_os_thread);
                Some((existing, is_nested, pushed_os_stack, restore_owner))
            } else {
                None
            }
        };

        if let Some((existing, is_nested, pushed_os_stack, prev_os_thread)) = reused {
            // SAFETY: `native_call_depth` was incremented under `env_state`, pinning `existing`.
            let env_ref = unsafe { &*existing };
            let (saved_exception, pushed_frame) = if is_nested {
                let saved = env_ref.take_pending_exception();
                let pushed = env_ref
                    .local_refs
                    .lock()
                    .push_native_boundary_frame(LocalRefTable::DEFAULT_FRAME_CAPACITY);
                (saved, pushed)
            } else {
                (None, false)
            };
            return NativeCallEnvGuard {
                runtime: Arc::clone(self),
                env_ptr: existing,
                reused_frame: is_nested,
                pushed_frame,
                pushed_os_stack,
                is_transient: false,
                saved_exception,
                prev_os_thread,
            };
        }

        // Publish with `native_call_depth == 1` BEFORE inserting into `env_stacks` so concurrent
        // `shutdown()` cannot observe `depth == 0` and free the box.
        let (env_ptr, is_transient) = self.push_native_call_env(thread);
        NativeCallEnvGuard {
            runtime: Arc::clone(self),
            env_ptr,
            reused_frame: false,
            pushed_frame: false,
            pushed_os_stack: true,
            is_transient,
            saved_exception: None,
            prev_os_thread: None,
        }
    }

    /// Tears down JNI state and releases all GC roots before GC stop.
    ///
    /// Active `JniEnvBox`es still borrowed by an in-flight `NativeCallEnvGuard` (`native_call_depth > 0`)
    /// have their GC roots cleared in place without freeing the box prematurely; when their last
    /// guard drops, it observes `state.shut_down` and reclaims the box cleanly (no UAF, no leak).
    pub(crate) fn shutdown(&self) {
        let to_free: Vec<usize> = {
            let mut state = self.env_state.lock();
            if state.shut_down {
                return;
            }
            state.closing = true;
            state.shut_down = true;
            self.closing.store(true, Ordering::Release);
            self.shut_down.store(true, Ordering::Release);

            // Inspect every registered `JniEnvBox` (both active OS-thread stacks and idle persistent
            // per-Java-thread envs) atomically under `env_state.lock()`.
            let mut free_set: std::collections::HashSet<usize> = std::collections::HashSet::new();
            let mut free_list: Vec<usize> = Vec::new();
            let mut cleared: std::collections::HashSet<usize> = std::collections::HashSet::new();
            let all_addrs: Vec<usize> = state
                .env_stacks
                .values()
                .flat_map(|stack| stack.iter().copied())
                .chain(state.env_by_logical_thread.values().copied())
                .collect();
            for env_addr in all_addrs {
                if !cleared.insert(env_addr) {
                    continue;
                }
                let ptr = std::ptr::with_exposed_provenance_mut::<JniEnvBox>(env_addr);
                // SAFETY: Every pointer came from `Box::into_raw` and cannot be freed
                // concurrently while we hold `state`.
                let env_ref = unsafe { &*ptr };
                env_ref.has_local_refs.store(false, Ordering::Release);
                env_ref.local_refs.lock().clear();
                let _ = env_ref.take_pending_exception();
                if env_ref.native_call_depth.load(Ordering::Acquire) == 0
                    && env_ref.fast_pin_count.load(Ordering::Acquire) == 0
                    && free_set.insert(env_addr)
                {
                    free_list.push(env_addr);
                }
            }
            // Remove ALL occurrences of every address in `free_set` before unlocking.
            if !free_set.is_empty() {
                state.env_stacks.retain(|_, stack| {
                    stack.retain(|addr| !free_set.contains(addr));
                    !stack.is_empty()
                });
                state
                    .env_by_logical_thread
                    .retain(|_, addr| !free_set.contains(addr));
            }
            free_list
        };

        unregister_active_vm(self.java_vm_box);

        // Dispose any JVMTI environments allocated via unified `JavaVM::GetEnv` and mark JVMTI
        // state shut down atomically under lock so no post-shutdown env can ever be published.
        let jvmti_envs: Vec<usize> = {
            let mut state = self.jvmti_envs.lock();
            state.closing = true;
            state.shut_down = true;
            std::mem::take(&mut state.envs)
        };
        for env_addr in jvmti_envs {
            crate::jvmti::native_abi::dispose_native_jvmti_env(env_addr);
        }

        for env_addr in to_free {
            let ptr = std::ptr::with_exposed_provenance_mut::<JniEnvBox>(env_addr);
            // SAFETY: `ptr` had `native_call_depth == 0` under `env_state`, was completely unlinked
            // from both maps, and is deduplicated via `free_set`.
            unsafe {
                drop(Box::from_raw(ptr));
            }
        }

        // Release all GC roots held by active buffers and reference tables.
        self.active_arrays.lock().clear();
        self.active_strings.lock().clear();
        self.global_refs.clear();
        self.weak_global_refs.clear();
        self.registered_natives.write().clear();
        self.resolved_natives.write().clear();
        self.native_cache_epoch.fetch_add(1, Ordering::AcqRel);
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
        let iface_ptr =
            std::ptr::with_exposed_provenance_mut::<JniNativeInterface>(self.native_interface);
        // SAFETY: `self` exclusively owns `java_vm_box` and `native_interface`, allocated via
        // `Box::into_raw` in `new`.
        unsafe {
            drop(Box::from_raw(ptr));
            drop(Box::from_raw(iface_ptr));
        }
    }
}

/// RAII guard for a JNI native call frame on the current OS thread.
#[expect(
    clippy::struct_excessive_bools,
    reason = "tracks independent JNI frame/stack/lifetime flags for RAII teardown"
)]
pub(crate) struct NativeCallEnvGuard {
    runtime: Arc<JniRuntime>,
    env_ptr: *mut JniEnvBox,
    reused_frame: bool,
    pushed_frame: bool,
    pushed_os_stack: bool,
    is_transient: bool,
    saved_exception: Option<Value>,
    prev_os_thread: Option<ThreadId>,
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
        // SAFETY: `self.env_ptr` remains alive until `self` is dropped (`native_call_depth > 0`).
        unsafe { &*self.env_ptr }
    }
}

impl Drop for NativeCallEnvGuard {
    fn drop(&mut self) {
        let saved = self.saved_exception.take();
        let prev_tid = self.prev_os_thread.take();
        let env_addr = self.env_ptr.addr();

        if self.reused_frame {
            let env = self.env_box();
            if self.pushed_frame {
                env.local_refs.lock().pop_native_boundary_frame();
            }
            // Do not resurrect GC roots into `pending_exception` after `shutdown()` has cleared roots.
            if let Some(saved) = saved
                && !self.runtime.is_shut_down()
                && !env.has_pending_exception()
            {
                env.set_pending_exception(saved);
            }
        }

        let should_free = {
            let mut state = self.runtime.env_state.lock();
            // SAFETY: `self.env_ptr` is pinned by our `native_call_depth` count until decremented below.
            let env = unsafe { &*self.env_ptr };
            if self.pushed_os_stack {
                let cur_tid = std::thread::current().id();
                if let Some(stack) = state.env_stacks.get_mut(&cur_tid)
                    && let Some(pos) = stack.iter().rposition(|&a| a == env_addr)
                {
                    stack.remove(pos);
                    if stack.is_empty() {
                        state.env_stacks.remove(&cur_tid);
                    }
                }
            }
            if let Some(prev_tid) = prev_tid {
                *env.owner_os_thread.lock() = prev_tid;
            }
            let prev_depth = env.native_call_depth.fetch_sub(1, Ordering::AcqRel);
            if prev_depth == 1 {
                if !env.is_attached_foreign {
                    if env.has_local_refs.swap(false, Ordering::AcqRel) {
                        env.local_refs.lock().clear();
                    }
                    let _ = env.take_pending_exception();
                }
                let unlinked = !env.is_attached_foreign
                    && state.env_by_logical_thread.get(&env.thread.id()).copied() != Some(env_addr);
                if env.fast_pin_count.load(Ordering::Acquire) == 0
                    && (state.shut_down
                        || (state.closing && !env.is_attached_foreign)
                        || self.is_transient
                        || unlinked)
                {
                    JniRuntime::unlink_env_addr(&mut state, env_addr);
                    true
                } else {
                    false
                }
            } else {
                false
            }
        };

        if should_free {
            // SAFETY: `self.env_ptr` reached `native_call_depth == 0 && fast_pin_count == 0` and
            // was completely unlinked from `env_stacks` and `env_by_logical_thread` while holding
            // `env_state.lock()`.
            let boxed = unsafe { Box::from_raw(self.env_ptr) };
            boxed.local_refs.lock().clear();
            let _ = boxed.take_pending_exception();
            drop(boxed);
        }
    }
}

/// Scoped pin keeping a Java thread's persistent [`JniEnvBox`] registered on the current OS
/// thread's `env_stacks` across a synchronous Fast-JIT invocation so direct C-ABI JNI stubs can
/// run completely lock-free.
#[cfg(not(target_family = "wasm"))]
pub(crate) struct FastJniPin {
    runtime: Arc<JniRuntime>,
    env_ptr: *mut JniEnvBox,
    prev_os_thread: Option<ThreadId>,
    pushed_os_stack: bool,
    prev_tls: (usize, u64, *mut JniEnvBox),
}

#[cfg(not(target_family = "wasm"))]
impl FastJniPin {
    /// Returns the raw pinned `*mut JniEnvBox` pointer.
    #[inline]
    pub(crate) const fn env_ptr(&self) -> *mut JniEnvBox {
        self.env_ptr
    }
}

#[cfg(not(target_family = "wasm"))]
impl Drop for FastJniPin {
    fn drop(&mut self) {
        CURRENT_FAST_JNI_ENV.set(self.prev_tls);
        let env_addr = self.env_ptr.addr();
        let prev_tid = self.prev_os_thread.take();
        let should_free = {
            let mut state = self.runtime.env_state.lock();
            // SAFETY: `self.env_ptr` is pinned by `fast_pin_count > 0` until decremented below.
            let env = unsafe { &*self.env_ptr };
            if self.pushed_os_stack {
                let cur_tid = std::thread::current().id();
                if let Some(stack) = state.env_stacks.get_mut(&cur_tid)
                    && let Some(pos) = stack.iter().rposition(|&a| a == env_addr)
                {
                    stack.remove(pos);
                    if stack.is_empty() {
                        state.env_stacks.remove(&cur_tid);
                    }
                }
            }
            if let Some(prev_tid) = prev_tid {
                *env.owner_os_thread.lock() = prev_tid;
            }
            let prev_pin = env.fast_pin_count.fetch_sub(1, Ordering::AcqRel);
            if prev_pin == 1 && env.native_call_depth.load(Ordering::Acquire) == 0 {
                if env.has_local_refs.swap(false, Ordering::AcqRel) {
                    env.local_refs.lock().clear();
                }
                let _ = env.take_pending_exception();
                let unlinked =
                    state.env_by_logical_thread.get(&env.thread.id()).copied() != Some(env_addr);
                if state.shut_down || unlinked {
                    JniRuntime::unlink_env_addr(&mut state, env_addr);
                    true
                } else {
                    false
                }
            } else {
                false
            }
        };
        if should_free {
            // SAFETY: `self.env_ptr` reached `fast_pin_count == 0 && native_call_depth == 0` and
            // was completely unlinked from both maps while holding `env_state.lock()`.
            let boxed = unsafe { Box::from_raw(self.env_ptr) };
            boxed.local_refs.lock().clear();
            let _ = boxed.take_pending_exception();
            drop(boxed);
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
    fn on_load(
        &self,
        handle: i64,
        library_name: &str,
        is_static: bool,
        caller_thread_id: Option<u64>,
    ) -> Result<JniVersion> {
        let Some(runtime) = self.runtime.upgrade() else {
            return Ok(JniVersion::V1_6);
        };
        if runtime.is_shut_down() {
            return Err(JavaError::UnsatisfiedLinkError(format!(
                "Cannot run JNI_OnLoad for {library_name} after VM shutdown"
            ))
            .into());
        }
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

        // Resolve the exact calling Java thread so `FindClass`, `Thread.currentThread()`, and
        // stack/classloader context inside `JNI_OnLoad` match the caller of `System.load`.
        let thread = if let Some(tid) = caller_thread_id {
            if let Some(found) = vm.try_thread_sync(tid) {
                found
            } else {
                let vm_clone = Arc::clone(&vm);
                let looked_up = ristretto_intrinsics::native_library::block_on_upcall(
                    runtime.tokio_handle.as_ref(),
                    async move { vm_clone.thread(tid).await },
                );
                if let Some(found) = looked_up {
                    found
                } else {
                    let vm_clone = Arc::clone(&vm);
                    ristretto_intrinsics::native_library::block_on_upcall(
                        runtime.tokio_handle.as_ref(),
                        async move { vm_clone.primordial_thread().await },
                    )?
                }
            }
        } else if let Some(existing_thread) = runtime.current_env_thread() {
            existing_thread
        } else {
            let vm_clone = Arc::clone(&vm);
            ristretto_intrinsics::native_library::block_on_upcall(
                runtime.tokio_handle.as_ref(),
                async move { vm_clone.primordial_thread().await },
            )?
        };
        let env_guard = runtime.enter_native_call(Arc::clone(&thread));
        let java_vm_ptr = runtime.java_vm_ptr();

        let on_load: JniOnLoadFn = {
            let fn_ptr = std::ptr::with_exposed_provenance::<c_void>(addr_usize);
            // SAFETY: `JNI_OnLoad` has standard C-ABI signature `jint(JavaVM*, void*)`.
            unsafe { std::mem::transmute(fn_ptr) }
        };

        let register_scope = OnLoadRegisterNativesScope::enter();
        let mut requested_version: jint = 0;
        thread.detach_gc_scope(&mut || {
            // SAFETY: `java_vm_ptr` is a valid `JavaVM*` owned by `runtime` for the duration of the call.
            requested_version = unsafe { on_load(java_vm_ptr, null_mut()) };
        });

        if let Some(pending) = env_guard.env_box().take_pending_exception() {
            register_scope.rollback(&runtime);
            return Err(Error::Throwable(pending));
        }

        let java_major = vm.java_major_version();
        // Per HotSpot (OpenJDK 8-25), `JNI_OnLoad` may return `JNI_VERSION_1_1` through the VM's
        // maximum supported JNI version; unsupported/out-of-range versions fail with ULE.
        if !JniVersion::is_supported(requested_version, java_major, true) {
            register_scope.rollback(&runtime);
            return Err(JavaError::UnsatisfiedLinkError(format!(
                "Unsupported JNI version {requested_version:#x} returned by {symbol_name} in {library_name}"
            ))
            .into());
        }
        register_scope.commit();
        let version = JniVersion::from_i32(requested_version).unwrap_or(JniVersion::V1_6);
        Ok(version)
    }

    fn on_unload(
        &self,
        handle: i64,
        library_name: &str,
        is_static: bool,
        caller_thread_id: Option<u64>,
    ) {
        let Some(runtime) = self.runtime.upgrade() else {
            return;
        };
        if runtime.is_shut_down() {
            return;
        }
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

        let thread = caller_thread_id
            .and_then(|tid| vm.as_ref()?.try_thread_sync(tid))
            .or_else(|| runtime.current_env_thread())
            .or_else(|| {
                vm.as_ref()
                    .and_then(|v| v.try_primordial_thread_sync())
                    .or_else(|| runtime.primordial_thread_cached())
            });
        let env_guard = thread
            .as_ref()
            .map(|t| runtime.enter_native_call(Arc::clone(t)));

        let java_vm_ptr = runtime.java_vm_ptr();
        let on_unload: JniOnUnloadFn = {
            let fn_ptr = std::ptr::with_exposed_provenance::<c_void>(addr_usize);
            // SAFETY: `JNI_OnUnload` has standard C-ABI signature `void(JavaVM*, void*)`.
            unsafe { std::mem::transmute(fn_ptr) }
        };

        if let Some(t) = &thread {
            t.detach_gc_scope(&mut || {
                // SAFETY: `java_vm_ptr` is valid and `library` remains loaded until `on_unload` returns.
                unsafe {
                    on_unload(java_vm_ptr, null_mut());
                }
            });
        } else {
            // SAFETY: `java_vm_ptr` is valid and `library` remains loaded until `on_unload` returns.
            unsafe {
                on_unload(java_vm_ptr, null_mut());
            }
        }
        // Clear any pending exception left by `JNI_OnUnload` so dropping a reused frame restores
        // any outer caller's saved exception cleanly instead of leaking it.
        if let Some(guard) = &env_guard {
            let _ = guard.env_box().take_pending_exception();
        }
        drop(env_guard);
    }

    fn on_library_unloaded(&self, handle: i64) {
        if let Some(runtime) = self.runtime.upgrade() {
            runtime.invalidate_natives_for_library(handle);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ConfigurationBuilder, VM};
    use ristretto_classloader::{Reference, Value};

    #[tokio::test]
    #[expect(
        clippy::too_many_lines,
        reason = "unit test exercises Debug formatting across JNI state structs"
    )]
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
            storage: RawOwnedSlice::from_boxed_slice(vec![0u64; 1].into_boxed_slice()),
            byte_len: 8,
        };
        let pinned_buf = ActiveArrayBuffer::Pinned {
            array: gc_obj.clone(),
            kind: PrimitiveArrayKind::Int,
            pin_count: 1,
        };
        assert!(format!("{copy_buf:?}").contains("Copy"));
        assert!(format!("{pinned_buf:?}").contains("Pinned"));

        let s_u16 = ActiveStringBuffer::Utf16Copy {
            string: gc_obj.clone(),
            storage: RawOwnedSlice::from_boxed_slice(vec![65u16, 0].into_boxed_slice()),
        };
        let s_utf8 = ActiveStringBuffer::Mutf8Copy {
            string: gc_obj.clone(),
            storage: RawOwnedSlice::from_boxed_slice(vec![b'A', 0].into_boxed_slice()),
        };
        let s_crit = ActiveStringBuffer::CriticalUtf16Copy {
            string: gc_obj.clone(),
            storage: RawOwnedSlice::from_boxed_slice(vec![65u16, 0].into_boxed_slice()),
        };
        let s_pin = ActiveStringBuffer::Pinned {
            string: gc_obj.clone(),
            backing_array: gc_obj.clone(),
            pin_count: 1,
        };
        assert!(format!("{s_u16:?}").contains("Utf16Copy"));
        assert!(format!("{s_utf8:?}").contains("Mutf8Copy"));
        assert!(format!("{s_crit:?}").contains("CriticalUtf16Copy"));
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
        assert_eq!(
            hook.on_load(999_999, "missing", false, None)?,
            JniVersion::V1_1
        );
        assert_eq!(
            hook.on_load(999_999, "libmissing.so", true, None)?,
            JniVersion::V1_1
        );
        hook.on_unload(999_999, "missing", false, None);
        hook.on_unload(999_999, "libmissing.so", true, None);

        let dead_hook = VmJniLibraryHook {
            runtime: Weak::new(),
            libraries: Weak::new(),
        };
        assert_eq!(
            dead_hook.on_load(999_999, "missing", false, None)?,
            JniVersion::V1_6
        );
        dead_hook.on_unload(999_999, "missing", false, None);

        // Shutting down with an active env (including nested reused_frame guard) safely clears
        // GC roots without UAF, does NOT resurrect `saved_exception`, and frees the env box cleanly.
        let exc_obj = {
            let val = Value::new_object(vm.garbage_collector(), Reference::from(vec![9i32]));
            let Value::Object(Some(g)) = val else {
                panic!("expected object");
            };
            g
        };
        guard
            .env_box()
            .set_pending_exception(Value::Object(Some(exc_obj)));
        let nested_for_shutdown = runtime.enter_native_call(guard.env_box().thread.clone());
        runtime.shutdown();
        assert!(!guard.env_box().has_pending_exception());
        drop(nested_for_shutdown);
        assert!(
            !guard.env_box().has_pending_exception(),
            "dropping reused_frame after shutdown must not resurrect saved_exception GC roots"
        );
        drop(guard);
        assert!(runtime.env_state.lock().env_stacks.is_empty());
        assert!(runtime.env_state.lock().env_by_logical_thread.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn cross_os_thread_does_not_hijack_env_outside_upcall() -> Result<()> {
        let vm = VM::new(ConfigurationBuilder::default().build()?).await?;
        let runtime = vm.jni_runtime().clone();
        let thread = vm.primordial_thread().await?;

        // Active native call on main OS thread (NOT in `run_async` / `in_upcall_depth == 0`).
        let outer = runtime.enter_native_call(Arc::clone(&thread));
        let outer_addr = outer.env_ptr().addr();

        // Another OS thread entering a native call for the same logical thread while
        // `in_upcall_depth == 0` MUST allocate its own scoped `JniEnvBox` instead of hijacking `outer`.
        let rt_clone = Arc::clone(&runtime);
        let th_clone = Arc::clone(&thread);
        let other_addr = std::thread::spawn(move || {
            let other = rt_clone.enter_native_call(th_clone);
            other.env_ptr().addr()
        })
        .join()
        .expect("join");
        assert_ne!(
            outer_addr, other_addr,
            "concurrent OS thread must not hijack live JniEnvBox when in_upcall_depth == 0"
        );

        // When `in_upcall_depth > 0`, cross-OS-thread logical reuse IS permitted.
        outer
            .env_box()
            .in_upcall_depth
            .fetch_add(1, Ordering::AcqRel);
        let rt_clone2 = Arc::clone(&runtime);
        let th_clone2 = Arc::clone(&thread);
        let reused_addr = std::thread::spawn(move || {
            let reused = rt_clone2.enter_native_call(th_clone2);
            reused.env_ptr().addr()
        })
        .join()
        .expect("join");
        outer
            .env_box()
            .in_upcall_depth
            .fetch_sub(1, Ordering::AcqRel);
        assert_eq!(outer_addr, reused_addr);

        drop(outer);
        Ok(())
    }

    #[tokio::test]
    async fn agent_and_onload_scopes_rollback_and_shutdown_free_foreign_env() -> Result<()> {
        let vm = VM::new(ConfigurationBuilder::default().build()?).await?;
        let runtime = vm.jni_runtime().clone();
        let thread = vm.primordial_thread().await?;
        let str_cls = thread.class("java/lang/String").await?;
        let obj_cls = thread.class("java/lang/Object").await?;

        // `RawOwnedSlice` Debug formatting.
        let slice = RawOwnedSlice::from_boxed_slice(vec![1u8, 2, 3].into_boxed_slice());
        assert!(format!("{slice:?}").contains("RawOwnedSlice"));

        // `JvmtiAgentLoadScope`: commit, empty rollback, rollback disposing a recorded env, and drop.
        runtime.begin_jvmti_agent_load_scope().commit();
        runtime.begin_jvmti_agent_load_scope().rollback(&runtime);
        drop(runtime.begin_jvmti_agent_load_scope());
        {
            let scope = runtime.begin_jvmti_agent_load_scope();
            let env_ptr = crate::jvmti::native_abi::create_native_jvmti_env(
                Arc::downgrade(&vm),
                Arc::clone(vm.jvmti_manager()),
            );
            assert!(runtime.record_jvmti_env(env_ptr.expose_provenance()));
            scope.rollback(&runtime);
            assert_eq!(runtime.jvmti_envs.lock().envs, Vec::<usize>::new());
        }

        // `OnLoadRegisterNativesScope`: empty rollback, commit, drop, insert + overwrite rollback,
        // and rollback that empties and removes a class bucket.
        OnLoadRegisterNativesScope::enter().rollback(&runtime);
        OnLoadRegisterNativesScope::enter().commit();
        drop(OnLoadRegisterNativesScope::enter());
        let int_cls = thread.class("java/lang/Integer").await?;
        {
            let scope = OnLoadRegisterNativesScope::enter();
            runtime.register_native(
                &int_cls,
                "onlyNative".to_string(),
                "()V".to_string(),
                0x5555,
            );
            scope.rollback(&runtime);
            assert_eq!(
                runtime.find_registered_native(&int_cls, "onlyNative", "()V"),
                None
            );
        }

        // Pre-register a baseline binding, then overwrite + add a new binding inside a scope that rolls back.
        runtime.register_native(&str_cls, "nativeA".to_string(), "()V".to_string(), 0x1111);
        runtime.register_native(&obj_cls, "other".to_string(), "()V".to_string(), 0x2222);
        {
            let scope = OnLoadRegisterNativesScope::enter();
            runtime.register_native(&str_cls, "nativeA".to_string(), "()V".to_string(), 0x3333);
            runtime.register_native(&str_cls, "nativeB".to_string(), "()V".to_string(), 0x4444);
            assert_eq!(
                runtime.find_registered_native(&str_cls, "nativeA", "()V"),
                Some(0x3333)
            );
            assert_eq!(
                runtime.find_registered_native(&str_cls, "nativeB", "()V"),
                Some(0x4444)
            );
            scope.rollback(&runtime);
        }
        assert_eq!(
            runtime.find_registered_native(&str_cls, "nativeA", "()V"),
            Some(0x1111)
        );
        assert_eq!(
            runtime.find_registered_native(&str_cls, "nativeB", "()V"),
            None
        );

        // `current_env_thread` inside an active native call.
        {
            let guard = runtime.enter_native_call(Arc::clone(&thread));
            let active = runtime.current_env_thread();
            assert!(active.is_some());
            drop(guard);
        }

        // Foreign-attached env (`native_call_depth == 0`) is freed cleanly by `shutdown()`,
        // post-shutdown env/JVMTI publications are rejected without leaking, and
        // `VmJniLibraryHook::on_load` rejects loads after shutdown.
        let _foreign_env = runtime
            .push_env(Arc::clone(&thread), true, false)
            .expect("push_env must succeed before shutdown");
        runtime.shutdown();
        assert!(runtime.env_state.lock().env_stacks.is_empty());
        assert!(runtime.env_state.lock().env_by_logical_thread.is_empty());
        assert!(
            runtime.push_env(Arc::clone(&thread), true, false).is_none(),
            "push_env after shutdown must be rejected without publishing or leaking"
        );
        assert!(runtime.env_state.lock().env_stacks.is_empty());
        assert!(runtime.env_state.lock().env_by_logical_thread.is_empty());
        {
            let post_jvmti = crate::jvmti::native_abi::create_native_jvmti_env(
                Arc::downgrade(&vm),
                Arc::clone(vm.jvmti_manager()),
            );
            let post_addr = post_jvmti.expose_provenance();
            assert!(
                !runtime.record_jvmti_env(post_addr),
                "record_jvmti_env after shutdown must be rejected"
            );
            crate::jvmti::native_abi::dispose_native_jvmti_env(post_addr);
            assert_eq!(runtime.jvmti_envs.lock().envs, Vec::<usize>::new());
        }

        let hook = VmJniLibraryHook {
            runtime: Arc::downgrade(&runtime),
            libraries: Weak::new(),
        };
        assert!(hook.on_load(1, "after_shutdown", false, None).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn persistent_per_thread_env_and_writable_per_vm_native_interface() -> Result<()> {
        let vm_a = VM::new(ConfigurationBuilder::default().build()?).await?;
        let vm_b = VM::new(ConfigurationBuilder::default().build()?).await?;
        let runtime_a = vm_a.jni_runtime().clone();
        let runtime_b = vm_b.jni_runtime().clone();
        let thread_a = vm_a.primordial_thread().await?;
        let thread_b = vm_b.primordial_thread().await?;

        // Two VMs must have distinct writable `JNINativeInterface_` tables so LWJGL 3 writing
        // `reserved3` (via `ThreadLocalUtil.setFunctionMissingAddresses`) neither faults on
        // read-only `.rodata` nor leaks across independent VMs.
        let sentinel = std::ptr::without_provenance_mut::<c_void>(0x1234_5678);
        let (first_env_addr, custom_table_addr, stale_local_ref) = {
            let guard = runtime_a.enter_native_call(Arc::clone(&thread_a));
            let env_ptr = guard.env_ptr().cast::<JniEnvBox>();
            let local_obj =
                Value::new_object(vm_a.garbage_collector(), Reference::from(vec![1i32]));
            let local_ref = guard.env_box().new_local_ref(&local_obj);
            assert!(guard.env_box().resolve_object(local_ref).is_some());
            // SAFETY: `env_ptr` is alive for the lifetime of `guard`, and `functions` points to
            // `runtime_a`'s heap-allocated writable `JniNativeInterface`.
            unsafe {
                let iface = (*env_ptr).functions.cast_mut();
                assert!((*iface).reserved3.is_null());
                (*iface).reserved3 = sentinel;
            }
            // Simulate LWJGL `ThreadLocalUtil.setCapabilities()` updating `(*env)->functions`.
            let custom_table = runtime_a.native_interface_ptr();
            (env_ptr.addr(), custom_table.addr(), local_ref)
        };

        // After the top-level native call returns, the OS stack is empty and local refs are
        // cleared, while `env_by_logical_thread` keeps the `JniEnvBox` alive.
        assert!(runtime_a.current_env_ptr().is_none());

        // A second sequential top-level native call on the same logical thread must receive the
        // exact same `JNIEnv*` pointer and observe the mutated `reserved3` value.
        {
            let guard2 = runtime_a.enter_native_call(Arc::clone(&thread_a));
            let env_ptr2 = guard2.env_ptr().cast::<JniEnvBox>();
            assert_eq!(env_ptr2.addr(), first_env_addr);
            // SAFETY: `env_ptr2` is pinned by `guard2`.
            unsafe {
                assert_eq!((*env_ptr2).functions.addr(), custom_table_addr);
                assert_eq!((*(*env_ptr2).functions).reserved3, sentinel);
            }
            // Local refs from the previous top-level call were cleared on guard drop.
            assert!(guard2.env_box().resolve_object(stale_local_ref).is_none());
        }

        // VM B's `JNINativeInterface_` must remain completely unaffected.
        {
            let guard_b = runtime_b.enter_native_call(Arc::clone(&thread_b));
            let env_ptr_b = guard_b.env_ptr().cast::<JniEnvBox>();
            // SAFETY: `env_ptr_b` is pinned by `guard_b`.
            unsafe {
                assert_ne!((*env_ptr_b).functions.addr(), custom_table_addr);
                assert!((*(*env_ptr_b).functions).reserved3.is_null());
            }
        }

        // Shutdown must reclaim all idle persistent per-Java-thread `JniEnvBox`es cleanly.
        runtime_a.shutdown();
        runtime_b.shutdown();
        assert!(runtime_a.env_state.lock().env_by_logical_thread.is_empty());
        assert!(runtime_b.env_state.lock().env_by_logical_thread.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn release_thread_env_frees_retained_env_and_clears_stale_pending_exception() -> Result<()>
    {
        let vm = VM::new(ConfigurationBuilder::default().build()?).await?;
        let runtime = vm.jni_runtime().clone();
        let thread = vm.primordial_thread().await?;
        let tid = thread.id();

        let exc = Value::new_object(vm.garbage_collector(), Reference::from(vec![7i32]));
        // Leaving a pending exception on a top-level native call must be cleared on drop.
        {
            let guard = runtime.enter_native_call(Arc::clone(&thread));
            guard.env_box().set_pending_exception(exc);
            assert!(guard.env_box().has_pending_exception());
        }
        // Subsequent call on the same logical thread must NOT observe a stale exception.
        {
            let guard2 = runtime.enter_native_call(Arc::clone(&thread));
            assert!(
                !guard2.env_box().has_pending_exception(),
                "stale pending_exception must be cleared when top-level NativeCallEnvGuard drops"
            );
        }
        assert!(
            runtime
                .env_state
                .lock()
                .env_by_logical_thread
                .contains_key(&tid)
        );

        // Releasing an idle thread immediately removes and frees its retained `JniEnvBox`.
        runtime.release_thread_env(tid);
        assert!(
            !runtime
                .env_state
                .lock()
                .env_by_logical_thread
                .contains_key(&tid)
        );

        // Releasing while a native call is active defers freeing until the guard drops.
        {
            let active = runtime.enter_native_call(Arc::clone(&thread));
            assert!(
                runtime
                    .env_state
                    .lock()
                    .env_by_logical_thread
                    .contains_key(&tid)
            );
            runtime.release_thread_env(tid);
            assert!(
                !runtime
                    .env_state
                    .lock()
                    .env_by_logical_thread
                    .contains_key(&tid)
            );
            // Active guard's `JniEnvBox` remains valid until dropped.
            assert_eq!(active.env_box().thread.id(), tid);
        }
        assert!(runtime.env_state.lock().env_stacks.is_empty());
        assert!(runtime.env_state.lock().env_by_logical_thread.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn jni_resolved_native_cache_hit_and_invalidation() -> Result<()> {
        let vm = VM::new(ConfigurationBuilder::default().build()?).await?;
        let runtime = vm.jni_runtime().clone();
        let thread = vm.primordial_thread().await?;
        let obj_cls = thread.class("java/lang/Object").await?;
        let str_cls = thread.class("java/lang/String").await?;
        let hash_code = obj_cls.try_get_method("hashCode", "()I")?;
        let intern = str_cls.try_get_method("intern", "()Ljava/lang/String;")?;

        // 1. Cache population and lookup hit.
        let epoch0 = runtime.native_cache_epoch();
        runtime.cache_resolved_native(epoch0, &obj_cls, &hash_code, 0x1000, 11);
        runtime.cache_resolved_native(epoch0, &str_cls, &intern, 0x2000, 22);
        assert_eq!(
            runtime.find_cached_native(&obj_cls, &hash_code),
            Some(0x1000)
        );
        assert_eq!(runtime.find_cached_native(&str_cls, &intern), Some(0x2000));

        // 2. Unloading library handle 11 invalidates ONLY entries owned by library 11 and bumps
        //    `native_cache_epoch`, rejecting stale inserts with pre-unload epochs.
        let hook = VmJniLibraryHook {
            runtime: Arc::downgrade(&runtime),
            libraries: Weak::new(),
        };
        hook.on_library_unloaded(11);
        assert_eq!(runtime.find_cached_native(&obj_cls, &hash_code), None);
        assert_eq!(runtime.find_cached_native(&str_cls, &intern), Some(0x2000));
        assert!(runtime.native_cache_epoch() > epoch0);

        // Stale epoch insert must be ignored.
        runtime.cache_resolved_native(epoch0, &obj_cls, &hash_code, 0xDEAD, 11);
        assert_eq!(runtime.find_cached_native(&obj_cls, &hash_code), None);

        // 3. `register_native` and `unregister_natives` invalidate cached entries for that class.
        let epoch1 = runtime.native_cache_epoch();
        runtime.cache_resolved_native(epoch1, &obj_cls, &hash_code, 0x3000, 0);
        assert_eq!(
            runtime.find_cached_native(&obj_cls, &hash_code),
            Some(0x3000)
        );
        runtime.register_native(&obj_cls, "hashCode".to_string(), "()I".to_string(), 0x4000);
        assert_eq!(runtime.find_cached_native(&obj_cls, &hash_code), None);
        assert_eq!(runtime.find_cached_native(&str_cls, &intern), Some(0x2000));

        let epoch2 = runtime.native_cache_epoch();
        runtime.cache_resolved_native(epoch2, &obj_cls, &hash_code, 0x4000, 0);
        runtime.unregister_natives(Arc::as_ptr(&obj_cls) as usize);
        assert_eq!(runtime.find_cached_native(&obj_cls, &hash_code), None);

        // 4. Failed `JNI_OnLoad` rollback also invalidates the class's cached entries.
        let epoch3 = runtime.native_cache_epoch();
        runtime.cache_resolved_native(epoch3, &str_cls, &intern, 0x5000, 0);
        {
            let scope = OnLoadRegisterNativesScope::enter();
            runtime.register_native(
                &str_cls,
                "intern".to_string(),
                "()Ljava/lang/String;".to_string(),
                0x6000,
            );
            let epoch4 = runtime.native_cache_epoch();
            runtime.cache_resolved_native(epoch4, &str_cls, &intern, 0x6000, 0);
            scope.rollback(&runtime);
        }
        assert_eq!(runtime.find_cached_native(&str_cls, &intern), None);
        Ok(())
    }

    #[tokio::test]
    async fn reentrant_fast_jni_pin_inherits_tls_and_restores_cleanly() -> Result<()> {
        let vm = VM::new(ConfigurationBuilder::default().build()?).await?;
        let runtime = vm.jni_runtime().clone();
        let thread = vm.primordial_thread().await?;

        assert!(
            runtime.current_os_thread_fast_jni_env(&thread).is_null(),
            "no TLS env before first pin"
        );
        {
            let outer_pin = runtime
                .try_acquire_fast_jni_pin(&thread)
                .expect("outer fast JNI pin should succeed");
            let env_ptr = outer_pin.env_ptr().cast::<u8>();
            assert_eq!(
                runtime.current_os_thread_fast_jni_env(&thread),
                env_ptr,
                "nested execute_fast on same OS thread should inherit cached_jni_env via TLS"
            );
            {
                let inner_pin = runtime
                    .try_acquire_fast_jni_pin(&thread)
                    .expect("re-entrant same-thread fast JNI pin should succeed");
                assert_eq!(inner_pin.env_ptr(), outer_pin.env_ptr());
                assert_eq!(runtime.current_os_thread_fast_jni_env(&thread), env_ptr);
            }
            assert_eq!(
                runtime.current_os_thread_fast_jni_env(&thread),
                env_ptr,
                "outer TLS pin must remain active after inner pin drops"
            );
        }
        assert!(
            runtime.current_os_thread_fast_jni_env(&thread).is_null(),
            "TLS env must clear after outer pin drops"
        );
        Ok(())
    }

    #[tokio::test]
    async fn teardown_closing_gate_rejects_attach_and_jvmti_get_env() -> Result<()> {
        let vm = VM::new(ConfigurationBuilder::default().build()?).await?;
        let runtime = vm.jni_runtime().clone();
        let thread = vm.primordial_thread().await?;
        let vm_ptr = runtime.java_vm_ptr();

        // Enter teardown-closing phase while `Arc<VM>` is still alive (exact window between
        // `DestroyJavaVM`'s closing gate and `VM::drop` -> `JniRuntime::shutdown()`).
        runtime.begin_teardown_close();
        assert!(runtime.is_closing_or_shut_down());
        assert!(!runtime.is_shut_down());
        assert!(runtime.current_env_ptr_if_open().is_err());

        // Low-level `push_env` and `record_jvmti_env` must reject atomically under lock.
        assert!(runtime.push_env(Arc::clone(&thread), true, false).is_none());
        assert!(runtime.env_state.lock().env_stacks.is_empty());
        assert!(runtime.env_state.lock().env_by_logical_thread.is_empty());

        let jvmti_raw = crate::jvmti::native_abi::create_native_jvmti_env(
            Arc::downgrade(&vm),
            Arc::clone(vm.jvmti_manager()),
        );
        let jvmti_addr = jvmti_raw.expose_provenance();
        assert!(!runtime.record_jvmti_env(jvmti_addr));
        crate::jvmti::native_abi::dispose_native_jvmti_env(jvmti_addr);
        assert_eq!(runtime.jvmti_envs.lock().envs, Vec::<usize>::new());

        // Invocation API `AttachCurrentThread`, `AttachCurrentThreadAsDaemon`, and JVMTI `GetEnv`
        // must all return `JNI_ERR` AND zero `*penv = null_mut()`.
        // SAFETY: `vm_ptr` is alive for the duration of `runtime`.
        unsafe {
            let invoke = &*(*vm_ptr);
            let mut out: *mut c_void = std::ptr::dangling_mut();
            assert_eq!(
                (invoke.attach_current_thread)(vm_ptr, &raw mut out, null_mut()),
                crate::jni::types::JNI_ERR
            );
            assert!(out.is_null());

            out = std::ptr::dangling_mut();
            assert_eq!(
                (invoke.attach_current_thread_as_daemon)(vm_ptr, &raw mut out, null_mut()),
                crate::jni::types::JNI_ERR
            );
            assert!(out.is_null());

            out = std::ptr::dangling_mut();
            #[expect(clippy::cast_possible_wrap)]
            let jvmti_ver = crate::jvmti::JVMTI_VERSION_1_2 as jint;
            assert_eq!(
                (invoke.get_env)(vm_ptr, &raw mut out, jvmti_ver),
                crate::jni::types::JNI_ERR
            );
            assert!(out.is_null());
        }
        assert!(runtime.env_state.lock().env_stacks.is_empty());
        assert_eq!(runtime.jvmti_envs.lock().envs, Vec::<usize>::new());
        Ok(())
    }

    #[tokio::test]
    async fn jni_state_debug_impls_scopes_and_native_cache_eviction() -> Result<()> {
        let vm = VM::new(ConfigurationBuilder::default().build()?).await?;
        let runtime = vm.jni_runtime().clone();
        let thread = vm.primordial_thread().await?;
        let gc = vm.garbage_collector();
        let obj_cls = thread.class("java/lang/Object").await?;
        let gc_obj = GcObject::try_new_instance_async(gc, &obj_cls).await?;

        // 1. Debug formatting for ActiveArrayBuffer (Copy & Pinned), ActiveStringBuffer (all 4),
        //    JavaVmBox, JniEnvBox, and JniRuntime.
        let arr_copy = ActiveArrayBuffer::Copy {
            array: gc_obj.clone(),
            kind: PrimitiveArrayKind::Int,
            storage: RawOwnedSlice::from_boxed_slice(vec![0u64; 2].into_boxed_slice()),
            byte_len: 8,
        };
        let arr_pin = ActiveArrayBuffer::Pinned {
            array: gc_obj.clone(),
            kind: PrimitiveArrayKind::Byte,
            pin_count: 1,
        };
        assert!(format!("{arr_copy:?}").contains("ActiveArrayBuffer::Copy"));
        assert!(format!("{arr_pin:?}").contains("ActiveArrayBuffer::Pinned"));

        let s_u16 = ActiveStringBuffer::Utf16Copy {
            string: gc_obj.clone(),
            storage: RawOwnedSlice::from_boxed_slice(vec![65u16, 0].into_boxed_slice()),
        };
        let s_m8 = ActiveStringBuffer::Mutf8Copy {
            string: gc_obj.clone(),
            storage: RawOwnedSlice::from_boxed_slice(vec![65u8, 0].into_boxed_slice()),
        };
        let s_crit = ActiveStringBuffer::CriticalUtf16Copy {
            string: gc_obj.clone(),
            storage: RawOwnedSlice::from_boxed_slice(vec![65u16, 0].into_boxed_slice()),
        };
        let s_pin = ActiveStringBuffer::Pinned {
            string: gc_obj.clone(),
            backing_array: gc_obj,
            pin_count: 2,
        };
        assert!(format!("{s_u16:?}").contains("Utf16Copy"));
        assert!(format!("{s_m8:?}").contains("Mutf8Copy"));
        assert!(format!("{s_crit:?}").contains("CriticalUtf16Copy"));
        assert!(format!("{s_pin:?}").contains("Pinned"));
        assert!(format!("{runtime:?}").contains("JniRuntime"));

        let guard = runtime.enter_native_call(Arc::clone(&thread));
        assert!(format!("{:?}", guard.env_box()).contains("JniEnvBox"));
        // SAFETY: `java_vm_ptr` is a `JavaVmBox` owned by `runtime` for VM lifetime.
        let vm_box_dbg = unsafe { format!("{:?}", *runtime.java_vm_ptr().cast::<JavaVmBox>()) };
        assert!(vm_box_dbg.contains("JavaVmBox"));
        drop(guard);

        // 2. `OnLoadRegisterNativesScope` rollback + drop & `JvmtiAgentLoadScope` drop.
        {
            let _drop_scope = OnLoadRegisterNativesScope::enter();
        }
        {
            let scope = OnLoadRegisterNativesScope::enter();
            runtime.register_native(&obj_cls, "tmpNat".to_owned(), "()V".to_owned(), 0x1000);
            runtime.register_native(&obj_cls, "tmpNat".to_owned(), "()V".to_owned(), 0x2000);
            scope.rollback(&runtime);
            assert!(
                runtime
                    .find_registered_native(&obj_cls, "tmpNat", "()V")
                    .is_none()
            );
        }
        {
            let _agent_drop = JvmtiAgentLoadScope::enter();
        }

        // 3. `cache_resolved_native` exceeding 256 entries triggers eviction retain path.
        let mut cf = ristretto_classfile::ClassFile {
            version: ristretto_classfile::JAVA_21,
            access_flags: ristretto_classfile::ClassAccessFlags::PUBLIC
                | ristretto_classfile::ClassAccessFlags::SUPER,
            ..Default::default()
        };
        let this_idx = cf.constant_pool.add_class("JniStateManyNatives")?;
        let super_idx = cf.constant_pool.add_class("java/lang/Object")?;
        let desc_idx = cf.constant_pool.add_utf8("()V")?;
        cf.this_class = this_idx;
        cf.super_class = super_idx;
        for i in 0..265usize {
            let name_idx = cf.constant_pool.add_utf8(format!("m{i}"))?;
            cf.methods.push(ristretto_classfile::Method {
                access_flags: ristretto_classfile::MethodAccessFlags::PUBLIC
                    | ristretto_classfile::MethodAccessFlags::NATIVE,
                name_index: name_idx,
                descriptor_index: desc_idx,
                attributes: Vec::new(),
            });
        }
        let many_cls = Class::from(None, cf)?;
        let epoch = runtime.native_cache_epoch();
        for (i, m) in many_cls.methods().iter().enumerate() {
            runtime.cache_resolved_native(epoch, &many_cls, m, 0x1000 + i, 1);
        }
        let last_m = many_cls.try_get_method("m264", "()V")?;
        assert!(runtime.find_cached_native(&many_cls, &last_m).is_some());
        Ok(())
    }
}
