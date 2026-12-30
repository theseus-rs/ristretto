//! Per-VM dynamic native-library management.

#![allow(unsafe_code)]

#[cfg(not(target_family = "wasm"))]
pub use crate::jdk::internal::foreign::abi::native_call::block_on_upcall;
pub use crate::jdk::internal::foreign::abi::native_call::{DowncallFrame, invoke_raw_downcall};
#[cfg(not(target_family = "wasm"))]
use libloading::Library;
use parking_lot::{Condvar, Mutex, RwLock};
use portable_atomic::{AtomicI64, Ordering};
use ristretto_classloader::Value;
use ristretto_types::JavaError::UnsatisfiedLinkError;
use ristretto_types::{Error, Result, VM};
use std::collections::HashMap;
use std::collections::HashSet;
use std::fmt;
#[cfg(not(target_family = "wasm"))]
use std::path::Path;
use std::sync::Arc;
use std::thread::ThreadId;

/// JNI interface versions defined by the JNI specification.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
#[repr(i32)]
pub enum JniVersion {
    /// JNI 1.1.
    V1_1 = 0x0001_0001,
    /// JNI 1.2.
    V1_2 = 0x0001_0002,
    /// JNI 1.4.
    V1_4 = 0x0001_0004,
    /// JNI 1.6.
    V1_6 = 0x0001_0006,
    /// JNI 1.8.
    V1_8 = 0x0001_0008,
    /// JNI 9.
    V9 = 0x0009_0000,
    /// JNI 10.
    V10 = 0x000a_0000,
    /// JNI 19.
    V19 = 0x0013_0000,
    /// JNI 20.
    V20 = 0x0014_0000,
    /// JNI 21.
    V21 = 0x0015_0000,
    /// JNI 24.
    V24 = 0x0018_0000,
}

impl JniVersion {
    /// Converts a raw JNI version integer into a [`JniVersion`], if recognized.
    #[must_use]
    pub const fn from_i32(value: i32) -> Option<Self> {
        match value {
            0x0001_0001 => Some(Self::V1_1),
            0x0001_0002 => Some(Self::V1_2),
            0x0001_0004 => Some(Self::V1_4),
            0x0001_0006 => Some(Self::V1_6),
            0x0001_0008 => Some(Self::V1_8),
            0x0009_0000 => Some(Self::V9),
            0x000a_0000 => Some(Self::V10),
            0x0013_0000 => Some(Self::V19),
            0x0014_0000 => Some(Self::V20),
            0x0015_0000 => Some(Self::V21),
            0x0018_0000 => Some(Self::V24),
            _ => None,
        }
    }

    /// Returns the maximum JNI interface version supported for a given Java major release.
    #[must_use]
    pub const fn max_for_java(java_major: u16) -> Self {
        match java_major {
            0..=8 => Self::V1_8,
            9 => Self::V9,
            10..=18 => Self::V10,
            19 => Self::V19,
            20 => Self::V20,
            21..=23 => Self::V21,
            _ => Self::V24,
        }
    }

    /// Returns whether `raw` is a supported JNI version for `java_major` (optionally permitting
    /// `JNI_VERSION_1_1`).
    #[must_use]
    pub const fn is_supported(raw: i32, java_major: u16, allow_v1_1: bool) -> bool {
        let Some(version) = Self::from_i32(raw) else {
            return false;
        };
        if !allow_v1_1 && matches!(version, Self::V1_1) {
            return false;
        }
        (version as i32) <= (Self::max_for_java(java_major) as i32)
    }
}

impl From<JniVersion> for i32 {
    fn from(version: JniVersion) -> Self {
        version as Self
    }
}

/// Callback interface registered by the VM's JNI subsystem to run `JNI_OnLoad` and `JNI_OnUnload`
/// when dynamic or statically linked native libraries are loaded and unloaded.
pub trait JniLibraryHook: Send + Sync + fmt::Debug {
    /// Invokes `JNI_OnLoad` (or `JNI_OnLoad_<lib>` for static libraries) for a newly loaded
    /// library handle on the calling Java thread (`caller_thread_id`) and returns the negotiated
    /// [`JniVersion`].
    ///
    /// # Errors
    /// Returns an error if `JNI_OnLoad` throws a Java exception or returns an unsupported version.
    fn on_load(
        &self,
        handle: i64,
        library_name: &str,
        is_static: bool,
        caller_thread_id: Option<u64>,
    ) -> Result<JniVersion>;

    /// Invokes `JNI_OnUnload` (or `JNI_OnUnload_<lib>` for static libraries) before a library is
    /// unloaded, optionally identifying the calling Java thread (`caller_thread_id`).
    fn on_unload(
        &self,
        handle: i64,
        library_name: &str,
        is_static: bool,
        caller_thread_id: Option<u64>,
    );

    /// Notifies the VM immediately when any library transitions to `Unloading` (before `dlclose`),
    /// allowing cached native method pointers belonging to `handle` to be invalidated even when
    /// `JNI_OnUnload` is not invoked.
    fn on_library_unloaded(&self, _handle: i64) {}
}

/// Categorizes native library loading errors.
///
/// Distinguishes dynamic-linker open failures, cross-classloader load conflicts, and `JNI_OnLoad`
/// failures (conflicts and `JNI_OnLoad` failures must always be propagated to Java even when
/// `throwExceptionIfFail == false`).
#[derive(Debug)]
pub enum NativeLoadError {
    /// Host loader failed to open the library (e.g., missing file).
    Open(Error),
    /// Library is already loaded (or currently loading) in another `ClassLoader`.
    Conflict(Error),
    /// Library opened, but `JNI_OnLoad` failed (unsupported version or Java exception).
    OnLoad(Error),
}

impl NativeLoadError {
    /// Unwraps the inner [`Error`].
    #[must_use]
    pub fn into_error(self) -> Error {
        match self {
            Self::Open(err) | Self::Conflict(err) | Self::OnLoad(err) => err,
        }
    }
}

/// Extracts the canonical `ClassLoader` identity from a Java `NativeLibraryImpl` /
/// `ClassLoader$NativeLibrary` instance (`Some(0)` for bootstrap/null loader or `fromClass == null`,
/// `Some(id)` for a specific Java `ClassLoader`, `None` when the `fromClass` field is absent).
#[must_use]
pub(crate) fn extract_loader_id(native_library_value: &Value) -> Option<u64> {
    let lib_obj = native_library_value.as_object_ref().ok()?;
    let from_class = lib_obj.value("fromClass").ok()?;
    match from_class {
        Value::Object(Some(cls_gc)) => {
            let cls_view = cls_gc.as_object_view().ok()?;
            match cls_view.value("classLoader").ok()? {
                Value::Object(Some(loader_gc)) => {
                    Some(loader_gc.identity().to_i64().cast_unsigned())
                }
                Value::Object(None) => Some(0),
                _ => None,
            }
        }
        // OpenJDK: `(fromClass == null) ? null : fromClass.getClassLoader()` -> bootstrap loader.
        Value::Object(None) => Some(0),
        _ => None,
    }
}

struct InFlightLoad {
    owner_os_tid: ThreadId,
    owner_java_tid: Option<u64>,
    state: Mutex<bool>,
    cvar: Condvar,
}

struct InFlightGuard<'a> {
    map: &'a Mutex<HashMap<String, Arc<InFlightLoad>>>,
    name: String,
    entry: Arc<InFlightLoad>,
}

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        // Remove the map entry BEFORE waking waiters so woken threads never observe a stale
        // `done == true` entry and spin contending on `self.map`.
        {
            let mut map = self.map.lock();
            if map
                .get(&self.name)
                .is_some_and(|cur| Arc::ptr_eq(cur, &self.entry))
            {
                map.remove(&self.name);
            }
        }
        let mut done = self.entry.state.lock();
        *done = true;
        self.entry.cvar.notify_all();
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LibraryLifecycle {
    Initializing,
    Ready,
    Unloading,
}

enum LibraryKind {
    Intrinsic,
    #[cfg(not(target_family = "wasm"))]
    Dynamic(Arc<Library>),
    #[cfg(not(target_family = "wasm"))]
    StaticSelf(Arc<Library>),
}

struct LoadedLibrary {
    name: String,
    kind: LibraryKind,
    jni_version: JniVersion,
    /// True for `RawNativeLibraries` (`SymbolLookup.libraryLookup`), isolated from JNI loads and
    /// JNI native method dispatch.
    is_raw: bool,
    /// Lifecycle state preventing premature `dlclose()` during `JNI_OnLoad` or `JNI_OnUnload`.
    lifecycle: LibraryLifecycle,
    /// Owning `ClassLoader` identity (`Some(0)` = bootstrap, `Some(id)` = loader object,
    /// `None` = loader-agnostic).
    loader_id: Option<u64>,
}

impl fmt::Debug for LoadedLibrary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoadedLibrary")
            .field("name", &self.name)
            .field("jni_version", &self.jni_version)
            .field("is_raw", &self.is_raw)
            .field("lifecycle", &self.lifecycle)
            .field("loader_id", &self.loader_id)
            .field(
                "kind",
                &match self.kind {
                    LibraryKind::Intrinsic => "intrinsic",
                    #[cfg(not(target_family = "wasm"))]
                    LibraryKind::Dynamic(_) => "dynamic",
                    #[cfg(not(target_family = "wasm"))]
                    LibraryKind::StaticSelf(_) => "static",
                },
            )
            .finish()
    }
}

/// Native libraries loaded by a single virtual machine.
pub struct NativeLibraries {
    next_handle: AtomicI64,
    libraries: RwLock<HashMap<i64, LoadedLibrary>>,
    load_order: RwLock<Vec<i64>>,
    initialized: RwLock<HashSet<i64>>,
    in_flight: Mutex<HashMap<String, Arc<InFlightLoad>>>,
    jni_hook: RwLock<Option<Arc<dyn JniLibraryHook>>>,
}

impl fmt::Debug for NativeLibraries {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NativeLibraries")
            .field("next_handle", &self.next_handle.load(Ordering::Relaxed))
            .field("library_count", &self.libraries.read().len())
            .field("initialized_count", &self.initialized.read().len())
            .finish_non_exhaustive()
    }
}

impl Default for NativeLibraries {
    fn default() -> Self {
        Self {
            next_handle: AtomicI64::new(1),
            libraries: RwLock::new(HashMap::new()),
            load_order: RwLock::new(Vec::new()),
            initialized: RwLock::new(HashSet::new()),
            in_flight: Mutex::new(HashMap::new()),
            jni_hook: RwLock::new(None),
        }
    }
}

#[cfg(not(target_family = "wasm"))]
#[cfg_attr(
    target_family = "unix",
    expect(
        clippy::unnecessary_wraps,
        reason = "Windows Library::this() returns a Result that may fail"
    )
)]
fn open_current_process_library() -> Option<Library> {
    #[cfg(target_family = "unix")]
    {
        Some(libloading::os::unix::Library::this().into())
    }
    #[cfg(target_family = "windows")]
    {
        libloading::os::windows::Library::this()
            .ok()
            .map(Into::into)
    }
    #[cfg(not(any(target_family = "unix", target_family = "windows")))]
    {
        None
    }
}

/// Returns `true` if the current host process exports `JNI_OnLoad_<stem>` for a statically linked
/// JNI library (JEP 178).
#[must_use]
pub fn has_static_jni_onload(path: &str) -> bool {
    #[cfg(not(target_family = "wasm"))]
    {
        let stem = library_stem(path);
        if stem.is_empty() {
            return false;
        }
        let Some(process_lib) = open_current_process_library() else {
            return false;
        };
        let symbol_name = format!("JNI_OnLoad_{stem}\0");
        // SAFETY: Symbol lookup does not invoke the function; we only check presence.
        unsafe {
            process_lib
                .get::<unsafe extern "C" fn()>(symbol_name.as_bytes())
                .is_ok()
        }
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = path;
        false
    }
}

impl NativeLibraries {
    /// Registers the VM's JNI library lifecycle hook (`JNI_OnLoad` / `JNI_OnUnload`).
    pub fn set_jni_hook(&self, hook: Arc<dyn JniLibraryHook>) {
        *self.jni_hook.write() = Some(hook);
    }

    /// Loads a native library and returns its opaque VM handle and JNI version.
    ///
    /// # Errors
    ///
    /// Returns an error when the host dynamic loader cannot open `name` or when `JNI_OnLoad`
    /// fails.
    pub fn load(&self, name: &str, intrinsic: bool) -> Result<(i64, JniVersion)> {
        self.load_with_options(name, intrinsic, false, true)
    }

    /// Loads a native library with explicit `is_builtin` (intrinsic or static JEP 178) and
    /// `is_jni` (whether to run `JNI_OnLoad`) flags.
    ///
    /// # Errors
    ///
    /// Returns an error when the library cannot be opened or when `JNI_OnLoad` fails.
    pub fn load_with_options(
        &self,
        name: &str,
        intrinsic: bool,
        is_static: bool,
        is_jni: bool,
    ) -> Result<(i64, JniVersion)> {
        self.load_for_loader(name, intrinsic, is_static, is_jni, None, None)
            .map_err(NativeLoadError::into_error)
    }

    /// Loads a native library associated with an optional `ClassLoader` identity (`loader_id`) and
    /// calling Java thread (`caller_thread_id`), serializing concurrent loads of the same path and
    /// keeping `RawNativeLibraries` (`load_raw`) isolated from JNI deduplication.
    ///
    /// # Errors
    ///
    /// Returns [`NativeLoadError::Open`] if the host loader fails, [`NativeLoadError::Conflict`]
    /// if the library is already loaded/loading in another classloader, or
    /// [`NativeLoadError::OnLoad`] if `JNI_OnLoad` fails.
    #[expect(
        clippy::too_many_lines,
        reason = "coordinates cache lookup, per-path concurrent load serialization, dlopen, and JNI_OnLoad rollback"
    )]
    pub fn load_for_loader(
        &self,
        name: &str,
        intrinsic: bool,
        is_static: bool,
        is_jni: bool,
        loader_id: Option<u64>,
        caller_thread_id: Option<u64>,
    ) -> std::result::Result<(i64, JniVersion), NativeLoadError> {
        // Java 17 non-JNI `NativeLibraries.rawNativeLibraries` loads (`is_jni == false`) must stay
        // completely isolated from JNI cache deduplication and `JNI_OnUnload` lifecycle.
        if !is_jni && !intrinsic && !is_static {
            let handle = self.load_raw(name).map_err(NativeLoadError::Open)?;
            return Ok((handle, JniVersion::V1_6));
        }

        let current_os_tid = std::thread::current().id();
        let check_cached = |libs: &HashMap<i64, LoadedLibrary>| -> Option<std::result::Result<(i64, JniVersion), NativeLoadError>> {
            let (&handle, lib) = libs.iter().find(|(_, lib)| {
                !lib.is_raw && lib.lifecycle == LibraryLifecycle::Ready && lib.name == name
            })?;
            if !intrinsic
                && let (Some(existing), Some(requested)) = (lib.loader_id, loader_id)
                && existing != requested
            {
                return Some(Err(NativeLoadError::Conflict(
                    UnsatisfiedLinkError(format!(
                        "Native Library {name} already loaded in another classloader"
                    ))
                    .into(),
                )));
            }
            Some(Ok((handle, lib.jni_version)))
        };

        let _in_flight_guard = loop {
            // Fast path: check completed non-raw JNI libraries first.
            let cached = check_cached(&self.libraries.read());
            if let Some(result) = cached {
                return result;
            }

            let waiter = {
                let mut map = self.in_flight.lock();
                if let Some(existing) = map.get(name) {
                    let is_reentrant = existing.owner_os_tid == current_os_tid
                        || (caller_thread_id.is_some()
                            && existing.owner_java_tid == caller_thread_id);
                    if is_reentrant {
                        // Re-entrant load of the same library from inside its own `JNI_OnLoad`.
                        let libs = self.libraries.read();
                        if let Some((&handle, lib)) = libs.iter().find(|(_, lib)| {
                            !lib.is_raw
                                && lib.lifecycle != LibraryLifecycle::Unloading
                                && lib.name == name
                        }) {
                            if !intrinsic
                                && let (Some(existing_loader), Some(requested)) =
                                    (lib.loader_id, loader_id)
                                && existing_loader != requested
                            {
                                return Err(NativeLoadError::Conflict(
                                    UnsatisfiedLinkError(format!(
                                        "Native Library {name} is already being loaded in another classloader"
                                    ))
                                    .into(),
                                ));
                            }
                            return Ok((handle, lib.jni_version));
                        }
                        break None;
                    }
                    Some(Arc::clone(existing))
                } else {
                    // Re-check `self.libraries` while holding `self.in_flight` (preserving
                    // `in_flight -> libraries` lock order) to close the TOCTOU window where an
                    // in-flight loader completed between the fast path and locking `in_flight`.
                    let cached = check_cached(&self.libraries.read());
                    if let Some(result) = cached {
                        return result;
                    }
                    let entry = Arc::new(InFlightLoad {
                        owner_os_tid: current_os_tid,
                        owner_java_tid: caller_thread_id,
                        state: Mutex::new(false),
                        cvar: Condvar::new(),
                    });
                    map.insert(name.to_string(), Arc::clone(&entry));
                    break Some(InFlightGuard {
                        map: &self.in_flight,
                        name: name.to_string(),
                        entry,
                    });
                }
            };

            if let Some(waiter) = waiter {
                let mut done = waiter.state.lock();
                while !*done {
                    waiter.cvar.wait(&mut done);
                }
            }
        };

        let kind = if intrinsic {
            #[cfg(target_family = "unix")]
            if library_stem(name) == "attach" {
                crate::sun::tools::attach::listener::ensure_sigquit_handler();
            }
            LibraryKind::Intrinsic
        } else if is_static {
            #[cfg(target_family = "wasm")]
            {
                return Err(NativeLoadError::Open(
                    UnsatisfiedLinkError(
                        "static native libraries are not supported on WebAssembly".to_string(),
                    )
                    .into(),
                ));
            }
            #[cfg(not(target_family = "wasm"))]
            {
                let library = open_current_process_library().ok_or_else(|| {
                    NativeLoadError::Open(
                        UnsatisfiedLinkError(format!(
                            "Cannot open process handle for static library {name}"
                        ))
                        .into(),
                    )
                })?;
                LibraryKind::StaticSelf(Arc::new(library))
            }
        } else {
            #[cfg(target_family = "wasm")]
            {
                return Err(NativeLoadError::Open(
                    UnsatisfiedLinkError(
                        "dynamic native libraries are not supported on WebAssembly".to_string(),
                    )
                    .into(),
                ));
            }
            #[cfg(not(target_family = "wasm"))]
            {
                // SAFETY: loading arbitrary native code is the operation requested by
                // System.load/System.loadLibrary. The Library value remains stored until unload.
                let library = unsafe { Library::new(Path::new(name)) }.map_err(|error| {
                    NativeLoadError::Open(UnsatisfiedLinkError(error.to_string()).into())
                })?;
                LibraryKind::Dynamic(Arc::new(library))
            }
        };

        let needs_onload = !intrinsic && is_jni;
        let handle = self.next_handle.fetch_add(1, Ordering::Relaxed);
        self.libraries.write().insert(
            handle,
            LoadedLibrary {
                name: name.to_string(),
                kind,
                jni_version: JniVersion::V1_6,
                is_raw: false,
                lifecycle: if needs_onload {
                    LibraryLifecycle::Initializing
                } else {
                    LibraryLifecycle::Ready
                },
                loader_id,
            },
        );
        self.load_order.write().push(handle);

        let jni_version = if needs_onload {
            let hook = self.jni_hook.read().clone();
            if let Some(hook) = hook {
                match hook.on_load(handle, name, is_static, caller_thread_id) {
                    Ok(version) => {
                        self.mark_initialized(handle);
                        if let Some(entry) = self.libraries.write().get_mut(&handle) {
                            entry.jni_version = version;
                            entry.lifecycle = LibraryLifecycle::Ready;
                        }
                        version
                    }
                    Err(error) => {
                        self.initialized.write().remove(&handle);
                        self.load_order.write().retain(|&h| h != handle);
                        // Drop removed `LoadedLibrary` OUTSIDE `libraries.write()` so `dlclose()`
                        // and C++ destructors never execute while holding the lock.
                        let removed = self.libraries.write().remove(&handle);
                        drop(removed);
                        return Err(NativeLoadError::OnLoad(error));
                    }
                }
            } else {
                if let Some(entry) = self.libraries.write().get_mut(&handle) {
                    entry.lifecycle = LibraryLifecycle::Ready;
                }
                JniVersion::V1_6
            }
        } else {
            JniVersion::V1_6
        };

        Ok((handle, jni_version))
    }

    /// Loads a dynamic native library without deduplicating by name, returning a fresh handle.
    ///
    /// Used by `jdk.internal.loader.RawNativeLibraries` (`SymbolLookup.libraryLookup`) so each
    /// independent `Arena` owns its own reference-counted host library handle and unloading one
    /// arena cannot invalidate another arena's lookup into the same library.
    ///
    /// # Errors
    ///
    /// Returns an error when the host dynamic loader cannot open `name`.
    pub fn load_raw(&self, name: &str) -> Result<i64> {
        #[cfg(target_family = "wasm")]
        {
            let _ = name;
            Err(UnsatisfiedLinkError(
                "dynamic native libraries are not supported on WebAssembly".to_string(),
            )
            .into())
        }
        #[cfg(not(target_family = "wasm"))]
        {
            // SAFETY: loading arbitrary native code is the operation requested by
            // RawNativeLibraries.load0 / SymbolLookup.libraryLookup. The OS dynamic loader
            // maintains an internal reference count per open handle until `Library` is dropped.
            let library = unsafe { Library::new(Path::new(name)) }
                .map_err(|error| UnsatisfiedLinkError(error.to_string()))?;
            let handle = self.next_handle.fetch_add(1, Ordering::Relaxed);
            self.libraries.write().insert(
                handle,
                LoadedLibrary {
                    name: name.to_string(),
                    kind: LibraryKind::Dynamic(Arc::new(library)),
                    jni_version: JniVersion::V1_6,
                    is_raw: true,
                    lifecycle: LibraryLifecycle::Ready,
                    loader_id: None,
                },
            );
            self.load_order.write().push(handle);
            Ok(handle)
        }
    }

    /// Looks up a native symbol in the library identified by `handle`.
    #[must_use]
    pub fn find(&self, handle: i64, name: &str) -> Option<i64> {
        #[cfg(not(target_family = "wasm"))]
        {
            let libraries = self.libraries.read();
            let library = libraries.get(&handle)?;
            let dynamic = match &library.kind {
                LibraryKind::Dynamic(library) | LibraryKind::StaticSelf(library) => library,
                LibraryKind::Intrinsic => return None,
            };
            // SAFETY: the symbol is not invoked here. Its address is valid while the Library is
            // retained in this manager.
            let symbol = unsafe { dynamic.get::<unsafe extern "C" fn()>(name.as_bytes()) }.ok()?;
            let address = (*symbol as *const ()).addr();
            i64::try_from(address).ok()
        }
        #[cfg(target_family = "wasm")]
        {
            let _ = (handle, name);
            None
        }
    }

    /// Looks up a native symbol in the loaded JNI dynamic and static libraries (all classloaders).
    #[must_use]
    pub fn find_any(&self, names: &[String]) -> Option<i64> {
        self.resolve_for_loader(None, names)
            .map(|(_, address)| address)
    }

    /// Looks up a JNI native method symbol restricted to libraries loaded by `loader_id`
    /// (excluding `RawNativeLibraries` and in-flight uninitialized libraries).
    #[must_use]
    pub fn find_any_for_loader(&self, loader_id: Option<u64>, names: &[String]) -> Option<i64> {
        self.resolve_for_loader(loader_id, names)
            .map(|(_, address)| address)
    }

    /// Resolves a symbol across all non-raw loaded JNI libraries and returns `(handle, address)`.
    #[must_use]
    pub fn resolve(&self, names: &[String]) -> Option<(i64, i64)> {
        self.resolve_for_loader(None, names)
    }

    /// Resolves a JNI symbol in non-raw, initialized libraries owned by `loader_id` (or all
    /// non-raw libraries when `loader_id` is `None`).
    ///
    /// Per JNI Spec §2, searches for each candidate name in order (short name across all matching
    /// libraries first, then overloaded long name).
    #[must_use]
    pub fn resolve_for_loader(
        &self,
        loader_id: Option<u64>,
        names: &[String],
    ) -> Option<(i64, i64)> {
        #[cfg(not(target_family = "wasm"))]
        {
            let order: Vec<i64> = self.load_order.read().clone();
            let libraries = self.libraries.read();
            let matches_loader = |lib: &LoadedLibrary| -> bool {
                if lib.is_raw || lib.lifecycle != LibraryLifecycle::Ready {
                    return false;
                }
                match (loader_id, lib.loader_id) {
                    (Some(req), Some(owner)) => req == owner,
                    _ => true,
                }
            };
            for name in names {
                for &handle in &order {
                    let Some(library) = libraries.get(&handle) else {
                        continue;
                    };
                    if !matches_loader(library) {
                        continue;
                    }
                    let dynamic = match &library.kind {
                        LibraryKind::Dynamic(dynamic) | LibraryKind::StaticSelf(dynamic) => dynamic,
                        LibraryKind::Intrinsic => continue,
                    };
                    // SAFETY: the symbol is not invoked here and the library remains loaded.
                    let symbol = unsafe { dynamic.get::<unsafe extern "C" fn()>(name.as_bytes()) };
                    if let Ok(symbol) = symbol {
                        let address = (*symbol as *const ()).addr();
                        if let Ok(address) = i64::try_from(address) {
                            return Some((handle, address));
                        }
                    }
                }
            }
            None
        }
        #[cfg(target_family = "wasm")]
        {
            let _ = (loader_id, names);
            None
        }
    }

    /// Returns whether `JNI_OnLoad` still needs to run for a library.
    #[must_use]
    pub fn needs_initialization(&self, handle: i64) -> bool {
        !self.initialized.read().contains(&handle)
    }

    /// Marks a library's `JNI_OnLoad` initialization as complete.
    pub fn mark_initialized(&self, handle: i64) {
        self.initialized.write().insert(handle);
    }

    /// Returns `true` if no dynamic JNI libraries have been loaded into this VM.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.load_order.read().is_empty()
    }

    /// Invokes `JNI_OnUnload` for all initialized libraries and drops them during VM shutdown.
    pub fn unload_all(&self) {
        let handles: Vec<i64> = self.load_order.read().iter().rev().copied().collect();
        for handle in handles {
            self.unload_for_thread(handle, None);
        }
    }

    /// Unloads a library. Invokes `JNI_OnUnload` if initialized, then drops the stored `Library`.
    pub fn unload(&self, handle: i64) {
        self.unload_for_thread(handle, None);
    }

    /// Unloads a library on behalf of an optional calling Java thread (`caller_thread_id`).
    ///
    /// Transitions the handle atomically from `Ready` -> `Unloading` so concurrent `unload` /
    /// `unload_all` callers cannot `dlclose()` the library while `JNI_OnLoad` or `JNI_OnUnload`
    /// is still executing, and drops the underlying `Library` strictly outside `libraries.write()`.
    pub fn unload_for_thread(&self, handle: i64, caller_thread_id: Option<u64>) {
        let claimed = {
            let mut libraries = self.libraries.write();
            let Some(lib) = libraries.get_mut(&handle) else {
                return;
            };
            if lib.lifecycle != LibraryLifecycle::Ready {
                // Either still inside `JNI_OnLoad` or already being unloaded by another thread.
                return;
            }
            lib.lifecycle = LibraryLifecycle::Unloading;
            #[cfg(not(target_family = "wasm"))]
            let is_static = matches!(lib.kind, LibraryKind::StaticSelf(_));
            #[cfg(target_family = "wasm")]
            let is_static = false;
            (lib.name.clone(), is_static)
        };

        let hook = self.jni_hook.read().clone();
        if let Some(hook) = &hook {
            hook.on_library_unloaded(handle);
        }

        let was_initialized = self.initialized.write().remove(&handle);
        if was_initialized && let Some(hook) = hook {
            hook.on_unload(handle, &claimed.0, claimed.1, caller_thread_id);
        }

        self.load_order.write().retain(|&h| h != handle);
        // Drop the removed `LoadedLibrary` OUTSIDE `libraries.write()` so `dlclose()` and any
        // native destructors cannot deadlock on `self.libraries`.
        let removed = self.libraries.write().remove(&handle);
        drop(removed);
    }
}

/// Returns the per-VM native-library manager.
///
/// # Errors
///
/// Returns an error if the VM resource manager cannot create or retrieve the manager.
pub fn libraries<V: VM + ?Sized>(vm: &V) -> Result<Arc<NativeLibraries>> {
    vm.resource_manager().get_or_init(NativeLibraries::default)
}

/// Whether this host target supports the native Foreign Function & Memory (FFM) linker.
pub const FFM_SUPPORTED: bool = cfg!(all(
    not(target_family = "wasm"),
    any(target_arch = "aarch64", target_arch = "x86_64"),
    any(
        target_os = "macos",
        target_os = "linux",
        target_os = "windows"
    )
));

/// Extracts the logical library stem from a library path or filename (e.g. `libfoo.so` -> `foo`,
/// `libfoo.dll` -> `libfoo`).
#[must_use]
pub fn library_stem(path: &str) -> &str {
    let file_name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    if let Some((prefix, ext)) = file_name.rsplit_once('.')
        && !prefix.is_empty()
        && ext.eq_ignore_ascii_case("dll")
    {
        // Windows DLL names do not carry a platform `lib` prefix (`System.mapLibraryName("libfoo")`
        // -> `libfoo.dll`), and Windows extensions are case-insensitive.
        return prefix;
    }
    for suffix in [".dylib", ".jnilib", ".so", ".a"] {
        if let Some(stem) = file_name.strip_suffix(suffix) {
            return stem.strip_prefix("lib").unwrap_or(stem);
        }
    }
    file_name
}

/// Returns true for standard-library native libraries implemented by Ristretto intrinsics.
#[must_use]
pub fn is_intrinsic_native_library(path: &str) -> bool {
    let stem = library_stem(path);
    matches!(
        stem,
        "AppleScriptEngine"
            | "attach"
            | "awt"
            | "awt_headless"
            | "awt_lwawt"
            | "awt_xawt"
            | "dt_shmem"
            | "extnet"
            | "fontmanager"
            | "freetype"
            | "harfbuzz"
            | "instrument"
            | "j2gss"
            | "j2pcsc"
            | "j2pkcs11"
            | "jaas"
            | "jaas_nt"
            | "jaas_unix"
            | "javajpeg"
            | "jpeg"
            | "jimage"
            | "jpackage"
            | "jsdt"
            | "lcms"
            | "le"
            | "management"
            | "management_ext"
            | "mlib_image"
            | "net"
            | "nio"
            | "osx"
            | "osxapp"
            | "osxkrb5"
            | "osxsecurity"
            | "osxui"
            | "prefs"
            | "rmi"
            | "sctp"
            | "splashscreen"
            | "sunec"
            | "sunmscapi"
            | "unpack"
            | "w2k_lsa_auth"
            | "zip"
    ) || (cfg!(feature = "audio") && stem == "jsound")
        || (FFM_SUPPORTED && stem == "fallbackLinker")
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_types::{JavaObject, Parameters};

    #[test]
    fn test_jni_versions() {
        let versions = [
            (JniVersion::V1_1, 0x0001_0001),
            (JniVersion::V1_2, 0x0001_0002),
            (JniVersion::V1_4, 0x0001_0004),
            (JniVersion::V1_6, 0x0001_0006),
            (JniVersion::V1_8, 0x0001_0008),
            (JniVersion::V9, 0x0009_0000),
            (JniVersion::V10, 0x000a_0000),
            (JniVersion::V19, 0x0013_0000),
            (JniVersion::V20, 0x0014_0000),
            (JniVersion::V21, 0x0015_0000),
            (JniVersion::V24, 0x0018_0000),
        ];

        for (version, value) in versions {
            assert_eq!(i32::from(version), value);
        }
        assert_eq!("V1_6", format!("{:?}", JniVersion::V1_6));
    }

    #[test]
    fn test_default_and_debug() {
        let libraries = NativeLibraries::default();
        assert_eq!(
            "NativeLibraries { next_handle: 1, library_count: 0, initialized_count: 0, .. }",
            format!("{libraries:?}")
        );
    }

    #[test]
    fn test_load_intrinsic_and_unload() -> Result<()> {
        let libraries = NativeLibraries::default();

        let (handle, version) = libraries.load("zip", true)?;
        assert_eq!(handle, 1);
        assert_eq!(version, JniVersion::V1_6);
        assert_eq!(libraries.load("zip", true)?, (handle, version));
        assert_eq!(libraries.find(handle, "missing"), None);

        assert!(libraries.needs_initialization(handle));
        libraries.mark_initialized(handle);
        assert!(!libraries.needs_initialization(handle));

        libraries.unload(handle);
        assert!(libraries.needs_initialization(handle));
        assert_eq!(libraries.find(handle, "missing"), None);
        assert_eq!(libraries.load("zip", true)?.0, 2);
        Ok(())
    }

    #[test]
    fn test_load_missing_dynamic_library() {
        let libraries = NativeLibraries::default();
        let result = libraries.load(
            "/path/that/does/not/exist/libristretto_missing_native_library.so",
            false,
        );
        assert!(result.is_err());
    }

    #[cfg(all(target_family = "unix", not(target_family = "wasm")))]
    fn test_dynamic_library() -> (Library, &'static str) {
        (libloading::os::unix::Library::this().into(), "malloc")
    }

    #[cfg(target_family = "windows")]
    fn test_dynamic_library() -> (Library, &'static str) {
        // SAFETY: kernel32.dll is a Windows system library and remains owned by this test.
        let library = unsafe { Library::new("kernel32.dll") }.expect("load kernel32.dll");
        (library, "GetCurrentProcessId")
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn test_find_and_resolve_dynamic_symbol() {
        let libraries = NativeLibraries::default();
        let (library, symbol_name) = test_dynamic_library();
        libraries.libraries.write().insert(
            7,
            LoadedLibrary {
                name: "test".to_string(),
                kind: LibraryKind::Dynamic(Arc::new(library)),
                jni_version: JniVersion::V1_6,
                is_raw: false,
                lifecycle: LibraryLifecycle::Ready,
                loader_id: None,
            },
        );
        libraries.load_order.write().push(7);

        let address = libraries.find(7, symbol_name).expect("system symbol");
        assert_ne!(address, 0);
        assert_eq!(libraries.find(7, "ristretto_missing_symbol"), None);
        assert_eq!(libraries.find(8, symbol_name), None);

        let names = vec![
            "ristretto_missing_symbol".to_string(),
            symbol_name.to_string(),
        ];
        assert_eq!(libraries.find_any(&names), Some(address));
        assert_eq!(libraries.resolve(&names), Some((7, address)));
        assert!(format!("{:?}", libraries.libraries.read().get(&7)).contains("dynamic"));
    }

    #[test]
    fn test_resolve_without_dynamic_libraries() -> Result<()> {
        let libraries = NativeLibraries::default();
        libraries.load("net", true)?;
        let names = vec!["malloc".to_string()];
        assert_eq!(libraries.find_any(&names), None);
        assert_eq!(libraries.resolve(&names), None);
        Ok(())
    }

    #[tokio::test]
    async fn test_libraries_are_scoped_to_vm() -> Result<()> {
        let (vm, _thread) = crate::test::thread().await?;
        let first = libraries(vm.as_ref())?;
        let second = libraries(vm.as_ref())?;
        assert!(Arc::ptr_eq(&first, &second));
        Ok(())
    }

    #[tokio::test]
    async fn test_extnet_bootstrap_initialization() -> Result<()> {
        let (_vm, thread) = crate::test::java17_thread().await?;
        // Legacy sockets initialize this class through Class.forName, which loads extnet.
        let name = "jdk.net.ExtendedSocketOptions".to_object(&thread).await?;
        let result = crate::java::lang::class::for_name_0(
            thread,
            Parameters::new(vec![
                name,
                Value::from(true),
                Value::Object(None),
                Value::Object(None),
            ]),
        )
        .await?;
        let class_object = result.expect("extended socket options class");
        let class_object = class_object.as_object_ref()?;
        let class_name = class_object.value("name")?.as_string()?;
        assert_eq!(class_name.as_str(), "jdk.net.ExtendedSocketOptions");
        Ok(())
    }

    #[test]
    fn test_is_intrinsic_native_library() {
        for path in [
            "AppleScriptEngine",
            "libAppleScriptEngine.dylib",
            "awt",
            "awt_headless",
            "libawt_headless.so",
            "awt_lwawt",
            "libawt_lwawt.dylib",
            "awt_xawt",
            "extnet",
            "/java/lib/libextnet.dylib",
            "libextnet.so",
            r"C:\Java\bin\extnet.dll",
            "libextnet.jnilib",
            "libextnet.a",
            "fontmanager",
            "libfontmanager.so",
            "fontmanager.dll",
            "freetype",
            "freetype.dll",
            "harfbuzz",
            "libharfbuzz.dylib",
            "j2gss",
            "libj2gss.dylib",
            "j2pcsc",
            "libj2pcsc.so",
            "j2pkcs11",
            "j2pkcs11.dll",
            "jaas",
            "libjaas.dylib",
            "jaas_nt",
            "jaas_unix",
            "javajpeg",
            "jpeg",
            "libjavajpeg.so",
            "javajpeg.dll",
            "jimage",
            "jpackage",
            "jpackage.dll",
            "jsdt",
            "libjsdt.dylib",
            "lcms",
            "liblcms.dylib",
            "lcms.dll",
            "le",
            "lible.so",
            "le.dll",
            "management",
            "libmanagement.so",
            "management_ext",
            "libmanagement_ext.dylib",
            "management_ext.dll",
            "mlib_image",
            "libmlib_image.so",
            "mlib_image.dll",
            "net",
            "nio.dll",
            "osx",
            "libosx.dylib",
            "osxapp",
            "libosxapp.dylib",
            "osxkrb5",
            "libosxkrb5.dylib",
            "osxsecurity",
            "libosxsecurity.dylib",
            "osxui",
            "libosxui.dylib",
            "libprefs.so",
            "rmi",
            "librmi.so",
            "librmi.dylib",
            "rmi.dll",
            "libsctp.so",
            "splashscreen",
            "libsplashscreen.dylib",
            "sunmscapi",
            "sunmscapi.dll",
            "unpack",
            "w2k_lsa_auth",
            "w2k_lsa_auth.dll",
            "/usr/lib/libzip.dylib",
            r"C:\Java\bin\net.dll",
            "libnio.jnilib",
            "libsctp.a",
        ] {
            assert!(is_intrinsic_native_library(path), "{path}");
        }

        for path in [
            "",
            "libjava.so",
            "network.dll",
            "libzip.so.1",
            "libextnet_extra.so",
            "jvm",
            "libmanagement_ext.so.1",
        ] {
            assert!(!is_intrinsic_native_library(path), "{path}");
        }
    }

    #[test]
    fn test_jsound_library_requires_audio_feature() {
        for path in [
            "jsound",
            "libjsound.so",
            "libjsound.dylib",
            r"C:\Java\bin\jsound.dll",
        ] {
            assert_eq!(
                is_intrinsic_native_library(path),
                cfg!(feature = "audio"),
                "{path}"
            );
        }
    }

    #[test]
    fn test_jni_version_and_library_lifecycle() -> Result<()> {
        assert_eq!(JniVersion::from_i32(0x0001_0001), Some(JniVersion::V1_1));
        assert_eq!(JniVersion::from_i32(0x0009_0000), Some(JniVersion::V9));
        assert_eq!(JniVersion::from_i32(0x0018_0000), Some(JniVersion::V24));
        assert_eq!(JniVersion::from_i32(0x0099_0000), None);

        assert_eq!(JniVersion::max_for_java(8), JniVersion::V1_8);
        assert_eq!(JniVersion::max_for_java(9), JniVersion::V9);
        assert_eq!(JniVersion::max_for_java(17), JniVersion::V10);
        assert_eq!(JniVersion::max_for_java(19), JniVersion::V19);
        assert_eq!(JniVersion::max_for_java(20), JniVersion::V20);
        assert_eq!(JniVersion::max_for_java(21), JniVersion::V21);
        assert_eq!(JniVersion::max_for_java(25), JniVersion::V24);

        assert!(!JniVersion::is_supported(0x0001_0001, 25, false));
        assert!(JniVersion::is_supported(0x0001_0001, 25, true));
        assert!(!JniVersion::is_supported(0x0018_0000, 8, true));

        let libs = NativeLibraries::default();
        let (h1, v1) = libs.load("net", true)?;
        assert_eq!(v1, JniVersion::V1_6);
        // Re-loading the same library returns the cached handle & version.
        let (h2, v2) = libs.load("net", true)?;
        assert_eq!((h1, v1), (h2, v2));
        assert!(libs.find(h1, "nonexistent").is_none());
        assert!(libs.find_any(&["nonexistent".to_string()]).is_none());
        assert!(libs.resolve(&["nonexistent".to_string()]).is_none());
        assert!(format!("{libs:?}").contains("NativeLibraries"));

        #[cfg(not(target_family = "wasm"))]
        {
            let (sh, sv) = libs.load_with_options("libselfstatic.a", false, true, false)?;
            assert_eq!(sv, JniVersion::V1_6);
            assert!(format!("{:?}", libs.libraries.read().get(&sh)).contains("static"));
            let _ = libs.resolve(&["strlen".to_string()]);
            libs.unload(sh);
        }

        libs.unload_all();
        Ok(())
    }

    #[test]
    fn test_library_stem_preserves_windows_lib_prefix() {
        assert_eq!(library_stem("libfoo.dll"), "libfoo");
        assert_eq!(
            library_stem(r"C:\Windows\System32\libcrypto.dll"),
            "libcrypto"
        );
        assert_eq!(library_stem("foo.dll"), "foo");
        assert_eq!(library_stem("libfoo.so"), "foo");
        assert_eq!(library_stem("libfoo.dylib"), "foo");
        assert_eq!(library_stem("libfoo.jnilib"), "foo");
        assert_eq!(library_stem("libfoo.a"), "foo");
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn test_load_raw_does_not_poison_jni_load_cache_or_lookup() -> Result<()> {
        use std::sync::atomic::{AtomicUsize, Ordering};

        #[derive(Debug)]
        struct CountingHook(AtomicUsize);

        impl JniLibraryHook for CountingHook {
            fn on_load(
                &self,
                _handle: i64,
                _library_name: &str,
                _is_static: bool,
                _caller_thread_id: Option<u64>,
            ) -> Result<JniVersion> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(JniVersion::V1_8)
            }

            fn on_unload(
                &self,
                _handle: i64,
                _library_name: &str,
                _is_static: bool,
                _caller_thread_id: Option<u64>,
            ) {
            }
        }

        let host_lib = if cfg!(target_os = "macos") {
            "/usr/lib/libSystem.B.dylib"
        } else if cfg!(target_os = "windows") {
            "kernel32.dll"
        } else {
            "libc.so.6"
        };

        let libs = NativeLibraries::default();
        let hook = Arc::new(CountingHook(AtomicUsize::new(0)));
        libs.set_jni_hook(hook.clone());

        // Raw load (e.g. RawNativeLibraries / FFM) must not invoke JNI_OnLoad and must not
        // poison JNI cache or be searched by JNI symbol lookup.
        let Ok(raw_handle) = libs.load_raw(host_lib) else {
            // Skip gracefully on exotic platforms where the probe system library name differs.
            return Ok(());
        };
        assert_eq!(hook.0.load(Ordering::SeqCst), 0);
        assert!(
            libs.find_any_for_loader(Some(0), &["strlen".to_string()])
                .is_none()
        );

        // Subsequent JNI load of the same path must run JNI_OnLoad and return a distinct handle.
        let (jni_handle, ver) = libs
            .load_for_loader(host_lib, false, false, true, Some(0), None)
            .map_err(NativeLoadError::into_error)?;
        assert_eq!(ver, JniVersion::V1_8);
        assert_ne!(raw_handle, jni_handle);
        assert_eq!(hook.0.load(Ordering::SeqCst), 1);

        // A different class loader cannot load the same JNI library (returns `Conflict`, never `Open`).
        let other_loader = libs.load_for_loader(host_lib, false, false, true, Some(99), None);
        assert!(matches!(other_loader, Err(NativeLoadError::Conflict(_))));

        // Java 17 non-JNI load (`is_jni = false`) must stay isolated from the JNI cache.
        let (non_jni_handle, _) = libs
            .load_for_loader(host_lib, false, false, false, Some(99), None)
            .map_err(NativeLoadError::into_error)?;
        assert_ne!(non_jni_handle, jni_handle);
        libs.unload(non_jni_handle);
        assert_eq!(hook.0.load(Ordering::SeqCst), 1);

        libs.unload_all();
        Ok(())
    }

    #[test]
    fn test_library_stem_handles_uppercase_dll_and_extensionless_lib_prefix() {
        assert_eq!(library_stem("libfoo.DLL"), "libfoo");
        assert_eq!(library_stem("EXTNET.DLL"), "EXTNET");
        assert_eq!(library_stem("libzip"), "libzip");
        assert!(!is_intrinsic_native_library("libzip"));
    }

    #[tokio::test]
    async fn test_extract_loader_id_null_from_class_returns_bootstrap_zero() -> Result<()> {
        let (vm, thread) = crate::test::java17_thread().await?;
        let class = thread
            .class("jdk.internal.loader.NativeLibraries$NativeLibraryImpl")
            .await?;
        let native_library = ristretto_classloader::Object::new(class)?;
        let value = Value::new_object(
            vm.garbage_collector(),
            ristretto_classloader::Reference::Object(native_library),
        );
        // `fromClass` defaults to `null` -> OpenJDK bootstrap loader (`Some(0)`), NOT wildcard `None`.
        assert_eq!(extract_loader_id(&value), Some(0));
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn test_concurrent_unload_and_reentrant_cross_os_thread_load() {
        use std::sync::Barrier;
        use std::sync::atomic::{AtomicUsize, Ordering};

        #[derive(Debug)]
        struct ReentrantAndUnloadHook {
            libs: Arc<NativeLibraries>,
            host_lib: String,
            unload_calls: AtomicUsize,
            on_unload_entered: Barrier,
            on_unload_release: Barrier,
        }

        impl JniLibraryHook for ReentrantAndUnloadHook {
            fn on_load(
                &self,
                _handle: i64,
                _library_name: &str,
                _is_static: bool,
                caller_thread_id: Option<u64>,
            ) -> Result<JniVersion> {
                // Simulate a `current_thread` Tokio `block_on_upcall` helper running on a DIFFERENT
                // OS thread with the SAME Java `caller_thread_id`: must succeed for same loader and
                // reject a different loader with `Conflict` (no self-deadlock!).
                let libs = Arc::clone(&self.libs);
                let host = self.host_lib.clone();
                std::thread::spawn(move || {
                    let same =
                        libs.load_for_loader(&host, false, false, true, Some(7), caller_thread_id);
                    assert!(same.is_ok(), "same-loader reentrant load failed: {same:?}");
                    let diff =
                        libs.load_for_loader(&host, false, false, true, Some(8), caller_thread_id);
                    assert!(
                        matches!(diff, Err(NativeLoadError::Conflict(_))),
                        "cross-loader reentrant load must return Conflict, got: {diff:?}"
                    );
                })
                .join()
                .map_err(|_| {
                    Error::InternalError("reentrant helper thread panicked".to_string())
                })?;
                Ok(JniVersion::V1_8)
            }

            fn on_unload(
                &self,
                handle: i64,
                _library_name: &str,
                _is_static: bool,
                _caller_thread_id: Option<u64>,
            ) {
                self.unload_calls.fetch_add(1, Ordering::SeqCst);
                // Signal second thread to attempt concurrent `unload(handle)` while we are mid-`on_unload`.
                self.on_unload_entered.wait();
                self.on_unload_release.wait();
                // Library handle must still be present (not prematurely dropped / dlclose'd).
                assert!(self.libs.libraries.read().contains_key(&handle));
            }
        }

        let host_lib = if cfg!(target_os = "macos") {
            "/usr/lib/libSystem.B.dylib"
        } else if cfg!(target_os = "windows") {
            "kernel32.dll"
        } else {
            "libc.so.6"
        };

        let libs = Arc::new(NativeLibraries::default());
        let hook = Arc::new(ReentrantAndUnloadHook {
            libs: Arc::clone(&libs),
            host_lib: host_lib.to_string(),
            unload_calls: AtomicUsize::new(0),
            on_unload_entered: Barrier::new(2),
            on_unload_release: Barrier::new(2),
        });
        libs.set_jni_hook(hook.clone());

        let Ok((handle, ver)) =
            libs.load_for_loader(host_lib, false, false, true, Some(7), Some(42))
        else {
            return;
        };
        assert_eq!(ver, JniVersion::V1_8);

        let libs_bg = Arc::clone(&libs);
        let hook_bg = Arc::clone(&hook);
        let racer = std::thread::spawn(move || {
            hook_bg.on_unload_entered.wait();
            // Concurrent `unload` and `unload_all` must be no-ops while `Unloading` is owned.
            libs_bg.unload(handle);
            libs_bg.unload_all();
            hook_bg.on_unload_release.wait();
        });
        libs.unload_for_thread(handle, Some(42));
        racer.join().expect("racer join");

        assert_eq!(hook.unload_calls.load(Ordering::SeqCst), 1);
        assert!(!libs.libraries.read().contains_key(&handle));
    }

    #[test]
    fn test_jni_version_all_variants_and_static_onload_empty() {
        for (raw, expected) in [
            (0x0001_0002, JniVersion::V1_2),
            (0x0001_0004, JniVersion::V1_4),
            (0x0001_0006, JniVersion::V1_6),
            (0x0001_0008, JniVersion::V1_8),
            (0x000a_0000, JniVersion::V10),
            (0x0013_0000, JniVersion::V19),
            (0x0014_0000, JniVersion::V20),
            (0x0015_0000, JniVersion::V21),
        ] {
            assert_eq!(JniVersion::from_i32(raw), Some(expected));
        }
        assert!(!JniVersion::is_supported(0x0099_0000, 25, true));
        assert!(!has_static_jni_onload(""));
        assert!(!has_static_jni_onload("ristretto_nonexistent_static_lib"));
    }

    #[tokio::test]
    async fn test_extract_loader_id_with_class_and_custom_loader() -> Result<()> {
        let (vm, thread) = crate::test::java17_thread().await?;
        let nl_class = thread
            .class("jdk.internal.loader.NativeLibraries$NativeLibraryImpl")
            .await?;

        // fromClass = java.lang.Object.class (bootstrap loader -> classLoader == null -> Some(0))
        let object_mirror = thread
            .class("java.lang.Object")
            .await?
            .to_object(&thread)
            .await?;
        let mut nl_boot = ristretto_classloader::Object::new(nl_class.clone())?;
        nl_boot.set_value("fromClass", object_mirror)?;
        let val_boot = Value::new_object(
            vm.garbage_collector(),
            ristretto_classloader::Reference::Object(nl_boot),
        );
        assert_eq!(extract_loader_id(&val_boot), Some(0));

        // fromClass with a non-null classLoader returns its non-zero identity.
        let sys_loader = thread
            .try_invoke(
                "java.lang.ClassLoader",
                "getSystemClassLoader()Ljava/lang/ClassLoader;",
                &[] as &[Value],
            )
            .await?;
        let cls_class = thread.class("java.lang.Class").await?;
        let mut fake_class_obj = ristretto_classloader::Object::new(cls_class)?;
        fake_class_obj.set_value("classLoader", sys_loader)?;
        let fake_class_val = Value::new_object(
            vm.garbage_collector(),
            ristretto_classloader::Reference::Object(fake_class_obj),
        );
        let mut nl_custom = ristretto_classloader::Object::new(nl_class)?;
        nl_custom.set_value("fromClass", fake_class_val)?;
        let val_custom = Value::new_object(
            vm.garbage_collector(),
            ristretto_classloader::Reference::Object(nl_custom),
        );
        assert!(matches!(extract_loader_id(&val_custom), Some(id) if id != 0));

        // Non-object value returns None
        assert_eq!(extract_loader_id(&Value::Int(0)), None);
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn test_onload_failure_rollback_and_no_hook() -> Result<()> {
        #[derive(Debug)]
        struct FailingHook;

        impl JniLibraryHook for FailingHook {
            fn on_load(
                &self,
                _handle: i64,
                _library_name: &str,
                _is_static: bool,
                _caller_thread_id: Option<u64>,
            ) -> Result<JniVersion> {
                Err(UnsatisfiedLinkError("onload rejected".to_string()).into())
            }

            fn on_unload(
                &self,
                _handle: i64,
                _library_name: &str,
                _is_static: bool,
                _caller_thread_id: Option<u64>,
            ) {
            }
        }

        // 1. Failing JNI_OnLoad rolls back libraries, load_order, and initialized.
        let libs = NativeLibraries::default();
        assert!(libs.is_empty());
        let (ih, _) = libs.load("attach", true)?;
        assert!(format!("{:?}", libs.libraries.read().get(&ih)).contains("intrinsic"));

        libs.set_jni_hook(Arc::new(FailingHook));
        let err = libs.load_for_loader("libfail_onload.a", false, true, true, Some(1), None);
        assert!(matches!(err, Err(NativeLoadError::OnLoad(_))));

        // 2. Loading with needs_onload=true and NO jni_hook transitions to Ready with V1_6.
        let libs_no_hook = NativeLibraries::default();
        // Windows only resolves exports of the selected module, not its dependencies.
        let (library, is_static, symbol) = if cfg!(windows) {
            ("kernel32.dll", false, "GetCurrentProcessId")
        } else {
            ("libnohook.a", true, "malloc")
        };
        let (h_nohook, v_nohook) = libs_no_hook
            .load_for_loader(library, false, is_static, true, Some(11), None)
            .map_err(NativeLoadError::into_error)?;
        assert_eq!(v_nohook, JniVersion::V1_6);
        assert!(
            libs_no_hook
                .resolve_for_loader(Some(11), &[symbol.to_string()])
                .is_some()
        );
        assert!(
            libs_no_hook
                .resolve_for_loader(Some(22), &[symbol.to_string()])
                .is_none()
        );
        libs_no_hook.unload(h_nohook);
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn test_concurrent_non_reentrant_waiter() -> Result<()> {
        use std::sync::Barrier;

        #[derive(Debug)]
        struct BarrierHook {
            entered: Barrier,
            release: Barrier,
        }
        impl JniLibraryHook for BarrierHook {
            fn on_load(
                &self,
                _handle: i64,
                _library_name: &str,
                _is_static: bool,
                _caller_thread_id: Option<u64>,
            ) -> Result<JniVersion> {
                self.entered.wait();
                self.release.wait();
                Ok(JniVersion::V1_8)
            }

            fn on_unload(
                &self,
                _handle: i64,
                _library_name: &str,
                _is_static: bool,
                _caller_thread_id: Option<u64>,
            ) {
            }
        }

        let shared = Arc::new(NativeLibraries::default());
        let bhook = Arc::new(BarrierHook {
            entered: Barrier::new(2),
            release: Barrier::new(2),
        });
        shared.set_jni_hook(bhook.clone());

        let shared_t1 = Arc::clone(&shared);
        let t1 = std::thread::spawn(move || {
            shared_t1.load_for_loader("libconcurrent.a", false, true, true, Some(5), Some(100))
        });
        bhook.entered.wait();
        let shared_t2 = Arc::clone(&shared);
        let t2 = std::thread::spawn(move || {
            shared_t2.load_for_loader("libconcurrent.a", false, true, true, Some(5), Some(200))
        });
        std::thread::sleep(std::time::Duration::from_millis(15));
        bhook.release.wait();

        let (h1, v1) = t1
            .join()
            .map_err(|_| Error::InternalError("t1 join".to_string()))?
            .map_err(NativeLoadError::into_error)?;
        let (h2, v2) = t2
            .join()
            .map_err(|_| Error::InternalError("t2 join".to_string()))?
            .map_err(NativeLoadError::into_error)?;
        assert_eq!((h1, v1), (h2, v2));
        shared.unload_all();
        Ok(())
    }
}
