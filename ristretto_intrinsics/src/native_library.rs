//! Per-VM dynamic native-library management.

#![allow(unsafe_code)]

#[cfg(not(target_family = "wasm"))]
pub use crate::jdk::internal::foreign::abi::native_call::block_on_upcall;
pub use crate::jdk::internal::foreign::abi::native_call::{DowncallFrame, invoke_raw_downcall};
#[cfg(not(target_family = "wasm"))]
use libloading::Library;
use parking_lot::RwLock;
use portable_atomic::{AtomicI64, Ordering};
use ristretto_types::JavaError::UnsatisfiedLinkError;
use ristretto_types::{Result, VM};
use std::collections::HashMap;
use std::collections::HashSet;
use std::fmt;
#[cfg(not(target_family = "wasm"))]
use std::path::Path;
use std::sync::Arc;

/// A library search can skip paths that the host loader cannot open. Once the
/// library has been opened, errors from `JNI_OnLoad` must reach the Java caller.
pub(crate) enum LibraryLoadError {
    Open(String),
    Initialization(ristretto_types::Error),
}

impl From<LibraryLoadError> for ristretto_types::Error {
    fn from(error: LibraryLoadError) -> Self {
        match error {
            LibraryLoadError::Open(message) => UnsatisfiedLinkError(message).into(),
            LibraryLoadError::Initialization(error) => error,
        }
    }
}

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
    /// library handle and returns the negotiated [`JniVersion`].
    ///
    /// # Errors
    /// Returns an error if `JNI_OnLoad` throws a Java exception or returns an unsupported version.
    fn on_load(&self, handle: i64, library_name: &str, is_static: bool) -> Result<JniVersion>;

    /// Invokes `JNI_OnUnload` (or `JNI_OnUnload_<lib>` for static libraries) before a library is
    /// unloaded.
    fn on_unload(&self, handle: i64, library_name: &str, is_static: bool);
}

enum LibraryKind {
    Intrinsic,
    #[cfg(not(target_family = "wasm"))]
    Dynamic(Library),
    #[cfg(not(target_family = "wasm"))]
    StaticSelf(Library),
}

struct LoadedLibrary {
    name: String,
    kind: LibraryKind,
    jni_version: JniVersion,
}

impl fmt::Debug for LoadedLibrary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoadedLibrary")
            .field("name", &self.name)
            .field("jni_version", &self.jni_version)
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
        self.try_load_with_options(name, intrinsic, is_static, is_jni)
            .map_err(Into::into)
    }

    pub(crate) fn try_load_with_options(
        &self,
        name: &str,
        intrinsic: bool,
        is_static: bool,
        is_jni: bool,
    ) -> std::result::Result<(i64, JniVersion), LibraryLoadError> {
        if let Some((&handle, library)) = self
            .libraries
            .read()
            .iter()
            .find(|(_, library)| library.name == name)
        {
            return Ok((handle, library.jni_version));
        }

        let kind = if intrinsic {
            #[cfg(target_family = "unix")]
            if library_stem(name) == "attach" {
                crate::sun::tools::attach::listener::ensure_sigquit_handler();
            }
            LibraryKind::Intrinsic
        } else if is_static {
            #[cfg(target_family = "wasm")]
            {
                return Err(LibraryLoadError::Open(
                    "static native libraries are not supported on WebAssembly".to_string(),
                ));
            }
            #[cfg(not(target_family = "wasm"))]
            {
                let library = open_current_process_library().ok_or_else(|| {
                    LibraryLoadError::Open(format!(
                        "Cannot open process handle for static library {name}"
                    ))
                })?;
                LibraryKind::StaticSelf(library)
            }
        } else {
            #[cfg(target_family = "wasm")]
            {
                return Err(LibraryLoadError::Open(
                    "dynamic native libraries are not supported on WebAssembly".to_string(),
                ));
            }
            #[cfg(not(target_family = "wasm"))]
            {
                // SAFETY: loading arbitrary native code is the operation requested by
                // System.load/System.loadLibrary. The Library value remains stored until unload.
                let library = unsafe { Library::new(Path::new(name)) }
                    .map_err(|error| LibraryLoadError::Open(error.to_string()))?;
                LibraryKind::Dynamic(library)
            }
        };
        let handle = self.next_handle.fetch_add(1, Ordering::Relaxed);
        self.libraries.write().insert(
            handle,
            LoadedLibrary {
                name: name.to_string(),
                kind,
                jni_version: JniVersion::V1_6,
            },
        );
        self.load_order.write().push(handle);

        let jni_version = if !intrinsic && is_jni {
            let hook = self.jni_hook.read().clone();
            if let Some(hook) = hook {
                match hook.on_load(handle, name, is_static) {
                    Ok(version) => {
                        self.mark_initialized(handle);
                        if let Some(entry) = self.libraries.write().get_mut(&handle) {
                            entry.jni_version = version;
                        }
                        version
                    }
                    Err(error) => {
                        self.initialized.write().remove(&handle);
                        self.load_order.write().retain(|&h| h != handle);
                        self.libraries.write().remove(&handle);
                        return Err(LibraryLoadError::Initialization(error));
                    }
                }
            } else {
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
                    kind: LibraryKind::Dynamic(library),
                    jni_version: JniVersion::V1_6,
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

    /// Looks up a native symbol in the loaded dynamic and static libraries.
    #[must_use]
    pub fn find_any(&self, names: &[String]) -> Option<i64> {
        self.resolve(names).map(|(_, address)| address)
    }

    /// Resolves a symbol and returns both its owning library and address.
    #[must_use]
    pub fn resolve(&self, names: &[String]) -> Option<(i64, i64)> {
        #[cfg(not(target_family = "wasm"))]
        {
            let order: Vec<i64> = self.load_order.read().clone();
            let libraries = self.libraries.read();
            for handle in order {
                let Some(library) = libraries.get(&handle) else {
                    continue;
                };
                let dynamic = match &library.kind {
                    LibraryKind::Dynamic(dynamic) | LibraryKind::StaticSelf(dynamic) => dynamic,
                    LibraryKind::Intrinsic => continue,
                };
                for name in names {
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
            // Fallback for handles inserted directly in tests without updating `load_order`.
            for (&handle, library) in libraries.iter() {
                let dynamic = match &library.kind {
                    LibraryKind::Dynamic(dynamic) | LibraryKind::StaticSelf(dynamic) => dynamic,
                    LibraryKind::Intrinsic => continue,
                };
                for name in names {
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
            let _ = names;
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

    /// Invokes `JNI_OnUnload` for all initialized libraries and drops them during VM shutdown.
    pub fn unload_all(&self) {
        let handles: Vec<i64> = self.load_order.read().iter().rev().copied().collect();
        for handle in handles {
            self.unload(handle);
        }
    }

    /// Unloads a library. Invokes `JNI_OnUnload` if initialized, then drops the stored `Library`.
    pub fn unload(&self, handle: i64) {
        let was_initialized = self.initialized.write().remove(&handle);
        if was_initialized {
            let meta = self.libraries.read().get(&handle).map(|lib| {
                #[cfg(not(target_family = "wasm"))]
                let is_static = matches!(lib.kind, LibraryKind::StaticSelf(_));
                #[cfg(target_family = "wasm")]
                let is_static = false;
                (lib.name.clone(), is_static)
            });
            if let Some((name, is_static)) = meta
                && let Some(hook) = self.jni_hook.read().clone()
            {
                hook.on_unload(handle, &name, is_static);
            }
        }
        self.load_order.write().retain(|&h| h != handle);
        self.libraries.write().remove(&handle);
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

/// Extracts the logical library stem from a library path or filename (e.g. `libfoo.so` -> `foo`).
#[must_use]
pub fn library_stem(path: &str) -> &str {
    let file_name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let without_prefix = file_name.strip_prefix("lib").unwrap_or(file_name);
    [".dylib", ".jnilib", ".dll", ".so", ".a"]
        .iter()
        .find_map(|suffix| without_prefix.strip_suffix(suffix))
        .unwrap_or(without_prefix)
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
            | "osxkrb5"
            | "osxsecurity"
            | "prefs"
            | "rmi"
            | "sctp"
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
    use ristretto_classloader::Value;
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
                kind: LibraryKind::Dynamic(library),
                jni_version: JniVersion::V1_6,
            },
        );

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
            "osxkrb5",
            "libosxkrb5.dylib",
            "osxsecurity",
            "libosxsecurity.dylib",
            "libprefs.so",
            "rmi",
            "librmi.so",
            "librmi.dylib",
            "rmi.dll",
            "libsctp.so",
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
}
