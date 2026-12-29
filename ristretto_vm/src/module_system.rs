//! Runtime module system for tracking dynamic JPMS state.
//!
//! This module provides a complete module system implementation that combines:
//! - **Static configuration** (`ResolvedConfiguration`): Module graph resolved from
//!   module-info.class descriptors and command-line options at startup
//! - **Dynamic state**: Runtime modifications made via `Module.addExports0()`, etc.
//!
//! # Architecture
//!
//! The `ModuleSystem` struct encapsulates all JPMS state and provides:
//! - Module resolution from system modules (jimage), module path, and upgrade module path
//! - Command-line option processing (`--add-exports`, `--add-opens`, `--add-reads`)
//! - Access checking that combines static and dynamic state
//! - Runtime module modifications via JNI/intrinsic methods
//!
//! # Re-exports
//!
//! This module re-exports `AccessCheckResult` from `ristretto_classloader` for convenience,
//! ensuring a single canonical type is used throughout the codebase.

mod access;
mod resolution;
#[cfg(test)]
mod tests;

use crate::Result;
use ahash::{AHashMap, AHashSet};
use ristretto_classloader::module::ResolvedConfiguration;
use ristretto_classloader::{ClassHeapValue, GcObjectWeak, Value};
use ristretto_gc::ObjectHeader;
use ristretto_gc::sync::RwLock;
use ristretto_types::ModuleAccess;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

// Re-export AccessCheckResult from classloader; this is the canonical location
pub use ristretto_classloader::module::AccessCheckResult;

// Re-export DefinedModule from ristretto_types for shared access
pub use ristretto_types::DefinedModule;

/// Special constant for "all unnamed modules" target.
pub const ALL_UNNAMED: &str = "ALL-UNNAMED";

/// Special constant for exporting/opening to all modules.
pub const ALL_MODULES: &str = "ALL";

/// The `java.base` module name; implicitly readable by all modules.
pub const JAVA_BASE_MODULE: &str = "java.base";

#[derive(Debug)]
struct StoredModule {
    name: String,
    is_open: bool,
    version: Option<String>,
    location: Option<String>,
    packages: AHashSet<String>,
    loader: Option<GcObjectWeak>,
    module_object: Option<ClassHeapValue>,
}

impl StoredModule {
    fn from_defined(module: DefinedModule) -> Self {
        let loader_weak = if let Some(Value::Object(Some(mod_obj))) = &module.module_object
            && let Ok(view) = mod_obj.as_object_view()
            && let Ok(Value::Object(Some(loader_obj))) = view.value("loader")
            && let Ok(loader_view) = loader_obj.as_object_view()
            && !is_builtin_loader_class(loader_view.class().name())
        {
            Some(loader_obj.downgrade())
        } else {
            None
        };
        let is_custom_loader = loader_weak.is_some();
        let module_object = module
            .module_object
            .map(|val| ClassHeapValue::from_value(is_custom_loader, val));
        Self {
            name: module.name,
            is_open: module.is_open,
            version: module.version,
            location: module.location,
            packages: module.packages,
            loader: loader_weak,
            module_object,
        }
    }

    fn snapshot_without_upgrade(
        &self,
    ) -> (DefinedModule, Option<GcObjectWeak>, Option<ClassHeapValue>) {
        (
            DefinedModule {
                name: self.name.clone(),
                is_open: self.is_open,
                version: self.version.clone(),
                location: self.location.clone(),
                packages: self.packages.clone(),
                module_object: None,
            },
            self.loader.clone(),
            self.module_object.clone(),
        )
    }
}

fn is_builtin_loader_class(name: &str) -> bool {
    matches!(
        name,
        "jdk/internal/loader/ClassLoaders$AppClassLoader"
            | "jdk/internal/loader/ClassLoaders$PlatformClassLoader"
            | "jdk/internal/loader/ClassLoaders$BootClassLoader"
            | "sun/misc/Launcher$AppClassLoader"
            | "sun/misc/Launcher$ExtClassLoader"
    )
}

/// Standard `java.base` packages unconditionally exported to all modules across JDK 11–25.
///
/// Explicitly excludes concealed packages such as JDK 21's `java/lang/foreign/snippets` and all
/// internal/qualified packages (`jdk/internal/*`, `sun/*`, `com/sun/*`).
pub(crate) const JAVA_BASE_UNQUALIFIED_EXPORTS: &[&str] = &[
    "java/io",
    "java/lang",
    "java/lang/annotation",
    "java/lang/classfile",
    "java/lang/classfile/attribute",
    "java/lang/classfile/constantpool",
    "java/lang/classfile/instruction",
    "java/lang/constant",
    "java/lang/foreign",
    "java/lang/invoke",
    "java/lang/module",
    "java/lang/ref",
    "java/lang/reflect",
    "java/lang/runtime",
    "java/math",
    "java/net",
    "java/net/spi",
    "java/nio",
    "java/nio/channels",
    "java/nio/channels/spi",
    "java/nio/charset",
    "java/nio/charset/spi",
    "java/nio/file",
    "java/nio/file/attribute",
    "java/nio/file/spi",
    "java/security",
    "java/security/cert",
    "java/security/interfaces",
    "java/security/spec",
    "java/text",
    "java/text/spi",
    "java/time",
    "java/time/chrono",
    "java/time/format",
    "java/time/temporal",
    "java/time/zone",
    "java/util",
    "java/util/concurrent",
    "java/util/concurrent/atomic",
    "java/util/concurrent/locks",
    "java/util/function",
    "java/util/jar",
    "java/util/random",
    "java/util/regex",
    "java/util/spi",
    "java/util/stream",
    "java/util/zip",
    "javax/crypto",
    "javax/crypto/interfaces",
    "javax/crypto/spec",
    "javax/net",
    "javax/net/ssl",
    "javax/security/auth",
    "javax/security/auth/callback",
    "javax/security/auth/login",
    "javax/security/auth/spi",
    "javax/security/auth/x500",
    "javax/security/cert",
];

/// Returns `true` when `package` (internal `/` or dotted `.`) is a standard unqualified export of
/// `java.base` across JDK 11–25.
#[inline]
pub(crate) fn is_java_base_unqualified_export(package: &str) -> bool {
    if package.contains('.') {
        let normalized = package.replace('.', "/");
        return JAVA_BASE_UNQUALIFIED_EXPORTS
            .binary_search(&normalized.as_str())
            .is_ok();
    }
    JAVA_BASE_UNQUALIFIED_EXPORTS
        .binary_search(&package)
        .is_ok()
}

/// Deferred source for materializing a standard classpath VM's static [`ResolvedConfiguration`]
/// on first access.
#[derive(Debug)]
pub(crate) enum LazyResolvedSource {
    /// Decode Section 2 from a validated CDS archive (falling back to `jimage` on error).
    Cds {
        jimage_path: PathBuf,
        pending: crate::cds::PendingResolvedConfig,
        include_instrument: bool,
    },
    /// Resolve system modules synchronously from `lib/modules` (`jimage`).
    JImage {
        jimage_path: PathBuf,
        include_instrument: bool,
    },
}

/// Static JPMS [`ResolvedConfiguration`] holder supporting lazy on-demand materialization for
/// standard system-only classpath startups.
#[derive(Debug)]
pub(crate) struct LazyResolvedConfig {
    cell: OnceLock<Arc<ResolvedConfiguration>>,
    source: Option<LazyResolvedSource>,
    standard_system_only: bool,
}

impl LazyResolvedConfig {
    pub(crate) fn eager(config: Arc<ResolvedConfiguration>, standard_system_only: bool) -> Self {
        let cell = OnceLock::new();
        let _ = cell.set(config);
        Self {
            cell,
            source: None,
            standard_system_only,
        }
    }

    pub(crate) fn lazy(source: LazyResolvedSource) -> Self {
        Self {
            cell: OnceLock::new(),
            source: Some(source),
            standard_system_only: true,
        }
    }

    #[inline]
    pub(crate) fn is_materialized(&self) -> bool {
        self.cell.get().is_some()
    }

    #[inline]
    pub(crate) fn is_standard_system_only(&self) -> bool {
        self.standard_system_only
    }

    #[inline]
    pub(crate) fn get(&self) -> &Arc<ResolvedConfiguration> {
        if let Some(config) = self.cell.get() {
            return config;
        }
        self.cell.get_or_init(|| {
            if let Some(source) = &self.source {
                resolution::materialize_lazy_configuration(source)
            } else {
                Arc::new(ResolvedConfiguration::empty())
            }
        })
    }
}

/// Complete module system combining static configuration and dynamic runtime state.
///
/// This structure provides:
/// - **Static configuration** (`ResolvedConfiguration`): Module graph resolved at startup (or
///   materialized lazily on first access for standard classpath launches)
/// - **Dynamic state**: Runtime modifications via `Module.addExports0()`, etc.
///
/// Access checking combines both sources; static configuration is checked first,
/// then dynamic modifications are checked if the static check fails.
#[derive(Debug)]
pub struct ModuleSystem {
    /// Static module configuration from resolution at startup (or deferred on-demand source).
    resolved_configuration: LazyResolvedConfig,

    /// Dynamic exports: `source_module` -> (package -> set of target modules).
    /// An entry means the package is exported from `source_module` to the targets.
    exports: RwLock<AHashMap<String, AHashMap<String, AHashSet<String>>>>,

    /// Dynamic opens: `source_module` -> (package -> set of target modules).
    /// An entry means the package is opened from `source_module` to the targets.
    opens: RwLock<AHashMap<String, AHashMap<String, AHashSet<String>>>>,

    /// Dynamic reads: `source_module` -> set of target modules.
    /// An entry means `source_module` can read the targets.
    reads: RwLock<AHashMap<String, AHashSet<String>>>,

    /// Defined modules: `module_name` -> module info.
    /// Tracks modules that have been defined via `Module.defineModule0`.
    modules: RwLock<AHashMap<String, StoredModule>>,

    /// The boot class loader's unnamed module.
    /// This is set by `BootLoader.setBootLoaderUnnamedModule0` during JVM initialization
    /// and used as the default module for classes that don't have an explicit module.
    boot_unnamed_module: RwLock<Option<Value>>,
}

// DefinedModule is re-exported from ristretto_types above

impl ModuleSystem {
    /// Creates a new empty module system with no static configuration.
    ///
    /// This is primarily useful for testing or when creating a module system
    /// that will only use dynamic modifications.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            resolved_configuration: LazyResolvedConfig::eager(
                Arc::new(ResolvedConfiguration::empty()),
                false,
            ),
            exports: RwLock::new(AHashMap::default()),
            opens: RwLock::new(AHashMap::default()),
            reads: RwLock::new(AHashMap::default()),
            modules: RwLock::new(AHashMap::default()),
            boot_unnamed_module: RwLock::new(None),
        }
    }

    /// Returns `true` if this module system represents an unmodified standard system-only
    /// classpath configuration (no module path, limit/add/patch/override flags).
    #[inline]
    #[must_use]
    pub(crate) fn is_standard_system_only(&self) -> bool {
        self.resolved_configuration.is_standard_system_only()
    }

    /// Returns `true` if the static [`ResolvedConfiguration`] has already been materialized.
    #[inline]
    #[must_use]
    pub(crate) fn is_resolved_materialized(&self) -> bool {
        self.resolved_configuration.is_materialized()
    }

    /// Returns the resolved configuration.
    #[must_use]
    pub fn resolved_configuration(&self) -> &ResolvedConfiguration {
        self.resolved_configuration.get().as_ref()
    }

    /// Returns a shared reference to the resolved configuration.
    #[must_use]
    pub fn resolved_configuration_arc(&self) -> Arc<ResolvedConfiguration> {
        Arc::clone(self.resolved_configuration.get())
    }

    /// Adds an export from `source_module` of `package` to `target_module`.
    ///
    /// This is called by `Module.addExports0(Module, String, Module)`.
    /// If `target_module` is `None`, the package is exported to all unnamed modules.
    /// This matches the JVM behavior of `Module.addExports(String, Module)` where a null
    /// caller module implies the unnamed module. For unqualified exports declared in
    /// `module-info.class` (which export to all modules), use [`Self::add_export_to_all`] instead.
    pub fn add_export(&self, source_module: &str, package: &str, target_module: Option<&str>) {
        let target = target_module.unwrap_or(ALL_UNNAMED);
        let mut exports = self.exports.write();
        exports
            .entry(source_module.to_string())
            .or_default()
            .entry(package.to_string())
            .or_default()
            .insert(target.to_string());
    }

    /// Adds an unqualified export from `source_module` of `package` to all modules.
    ///
    /// This is called by `Module.addExportsToAll0(Module, String)`.
    pub fn add_export_to_all(&self, source_module: &str, package: &str) {
        // Use a special marker for "all modules"
        self.add_export(source_module, package, Some("ALL"));
    }

    /// Adds an export from `source_module` of `package` to all unnamed modules.
    ///
    /// This is called by `Module.addExportsToAllUnnamed0(Module, String)`.
    pub fn add_export_to_all_unnamed(&self, source_module: &str, package: &str) {
        self.add_export(source_module, package, Some(ALL_UNNAMED));
    }

    /// Checks if `package` in `source_module` is exported to `target_module`.
    ///
    /// This checks both the static resolved configuration and runtime dynamic state,
    /// per the JPMS specification. A package is exported if:
    /// - It is declared as `exports` in the module descriptor (static), or
    /// - `Module.addExports()` was called at runtime (dynamic).
    #[must_use]
    pub fn is_exported(&self, source_module: &str, package: &str, target_module: &str) -> bool {
        // Unnamed modules export all their packages to any module that reads them
        if source_module == ALL_UNNAMED {
            return true;
        }

        if self.is_standard_system_only()
            && source_module == JAVA_BASE_MODULE
            && is_java_base_unqualified_export(package)
        {
            return true;
        }

        // Check static configuration
        if self
            .resolved_configuration()
            .exports(source_module, package, target_module)
        {
            return true;
        }

        // Check dynamic runtime state (supporting both internal '/' and dotted '.' package names)
        let exports = self.exports.read();
        if let Some(module_exports) = exports.get(source_module)
            && let Some(targets) = lookup_package_targets(module_exports, package)
        {
            return targets.contains(target_module)
                || targets.contains(ALL_MODULES)
                || (target_module == ALL_UNNAMED && targets.contains(ALL_UNNAMED));
        }
        false
    }

    /// Adds an opens from `source_module` of `package` to `target_module`.
    ///
    /// This is called by `Module.addOpens0(Module, String, Module)`.
    /// If `target_module` is `None`, the package is opened to all unnamed modules.
    /// This matches the JVM behavior of `Module.addOpens(String, Module)` where a null
    /// caller module implies the unnamed module. For unqualified opens declared in
    /// `module-info.class` (which open to all modules), use [`Self::add_opens_to_all`] instead.
    pub fn add_opens(&self, source_module: &str, package: &str, target_module: Option<&str>) {
        let target = target_module.unwrap_or(ALL_UNNAMED);
        let mut opens = self.opens.write();
        opens
            .entry(source_module.to_string())
            .or_default()
            .entry(package.to_string())
            .or_default()
            .insert(target.to_string());
    }

    /// Adds an unqualified opens from `source_module` of `package` to all modules.
    pub fn add_opens_to_all(&self, source_module: &str, package: &str) {
        self.add_opens(source_module, package, Some("ALL"));
    }

    /// Adds an opens from `source_module` of `package` to all unnamed modules.
    pub fn add_opens_to_all_unnamed(&self, source_module: &str, package: &str) {
        self.add_opens(source_module, package, Some(ALL_UNNAMED));
    }

    /// Checks if `package` in `source_module` is opened to `target_module`.
    ///
    /// This checks both the static resolved configuration and runtime dynamic state,
    /// per the JPMS specification. A package is opened if:
    /// - The module is declared as `open` (all packages implicitly opened), or
    /// - It is declared as `opens` in the module descriptor (static), or
    /// - `Module.addOpens()` was called at runtime (dynamic).
    #[must_use]
    pub fn is_opened(&self, source_module: &str, package: &str, target_module: &str) -> bool {
        // Unnamed modules open all their packages
        if source_module == ALL_UNNAMED {
            return true;
        }

        // First check if the module is open (all packages implicitly opened)
        if self.is_module_open(source_module) {
            return true;
        }

        // Check static configuration
        if self
            .resolved_configuration()
            .opens(source_module, package, target_module)
        {
            return true;
        }

        // Check dynamic runtime state (supporting both internal '/' and dotted '.' package names)
        let opens = self.opens.read();
        if let Some(module_opens) = opens.get(source_module)
            && let Some(targets) = lookup_package_targets(module_opens, package)
        {
            return targets.contains(target_module)
                || targets.contains(ALL_MODULES)
                || (target_module == ALL_UNNAMED && targets.contains(ALL_UNNAMED));
        }
        false
    }

    /// Adds a read edge from `source_module` to `target_module`.
    ///
    /// This is called by `Module.addReads0(Module, Module)`.
    pub fn add_read(&self, source_module: &str, target_module: &str) {
        let mut reads = self.reads.write();
        reads
            .entry(source_module.to_string())
            .or_default()
            .insert(target_module.to_string());
    }

    /// Checks if `source_module` reads `target_module`.
    ///
    /// This checks both the static resolved configuration and runtime dynamic state,
    /// per the JPMS specification (JEP 261). A module reads another if:
    /// - It declares `requires` in its module descriptor (static), or
    /// - `Module.addReads()` was called at runtime (dynamic).
    #[must_use]
    pub fn can_read(&self, source_module: &str, target_module: &str) -> bool {
        // Same module can always read itself
        if source_module == target_module {
            return true;
        }

        // java.base is implicitly readable by all modules
        if target_module == "java.base" {
            return true;
        }

        // Check static configuration
        if self
            .resolved_configuration()
            .reads(source_module, target_module)
        {
            return true;
        }

        // Check dynamic runtime state
        let reads = self.reads.read();
        reads
            .get(source_module)
            .is_some_and(|targets| targets.contains(target_module))
    }

    /// Defines a new module.
    ///
    /// This is called by `Module.defineModule0`.
    pub fn define_module(&self, module: DefinedModule) {
        let name = module.name.clone();
        let stored = StoredModule::from_defined(module);
        let mut modules = self.modules.write();
        modules.insert(name, stored);
    }

    /// Gets a defined module by name.
    #[must_use]
    pub fn get_module(&self, name: &str) -> Option<DefinedModule> {
        let (mut defined, loader, slot) = {
            let modules = self.modules.read();
            let stored = modules.get(name)?;
            if stored
                .loader
                .as_ref()
                .is_some_and(|weak| weak.target_header_raw().is_null())
            {
                return None;
            }
            stored.snapshot_without_upgrade()
        };
        if loader.as_ref().is_some_and(GcObjectWeak::is_cleared) {
            return None;
        }
        defined.module_object = slot.and_then(|s| s.to_value());
        Some(defined)
    }

    /// Returns snapshots of all dynamically defined modules.
    #[must_use]
    pub fn all_modules(&self) -> Vec<DefinedModule> {
        let snapshots: Vec<(DefinedModule, Option<GcObjectWeak>, Option<ClassHeapValue>)> = {
            let modules = self.modules.read();
            modules
                .values()
                .filter(|stored| {
                    !stored
                        .loader
                        .as_ref()
                        .is_some_and(|weak| weak.target_header_raw().is_null())
                })
                .map(StoredModule::snapshot_without_upgrade)
                .collect()
        };
        snapshots
            .into_iter()
            .filter(|(_, loader, _)| !loader.as_ref().is_some_and(GcObjectWeak::is_cleared))
            .map(|(mut defined, _, slot)| {
                defined.module_object = slot.and_then(|s| s.to_value());
                defined
            })
            .collect()
    }

    /// Visits weak custom-loader module objects during Young GC.
    pub(crate) fn visit_young_roots(&self, visitor: &mut dyn FnMut(*mut ObjectHeader)) {
        let modules = self.modules.read();
        for stored in modules.values() {
            if let Some(loader) = &stored.loader {
                let hdr = loader.target_header_raw();
                if !hdr.is_null() {
                    visitor(hdr);
                }
            }
            if let Some(slot) = &stored.module_object {
                let hdr = slot.unrooted_header_raw();
                if !hdr.is_null() {
                    visitor(hdr);
                }
            }
        }
    }

    /// Conditionally marks custom-loader `java.lang.Module` objects while their loader is marked.
    pub(crate) fn trace_full_conditional(
        &self,
        is_marked: &dyn Fn(*mut ObjectHeader) -> bool,
        mark: &mut dyn FnMut(*mut ObjectHeader),
    ) -> bool {
        let mut marked_any = false;
        let modules = self.modules.read();
        for stored in modules.values() {
            let Some(loader) = &stored.loader else {
                continue;
            };
            let loader_hdr = loader.target_header_raw();
            if loader_hdr.is_null() || !is_marked(loader_hdr) {
                continue;
            }
            if let Some(slot) = &stored.module_object {
                let mod_hdr = slot.unrooted_header_raw();
                if !mod_hdr.is_null() && !is_marked(mod_hdr) {
                    mark(mod_hdr);
                    marked_any = true;
                }
            }
        }
        marked_any
    }

    /// Prunes dynamically defined modules whose custom class loader has been unloaded.
    pub(crate) fn prune_unloaded(&self, is_live: &dyn Fn(*mut ObjectHeader) -> bool) {
        self.modules.write().retain(|_, stored| {
            let Some(loader) = &stored.loader else {
                return true;
            };
            let hdr = loader.target_header_raw();
            !hdr.is_null() && is_live(hdr)
        });
    }

    /// Checks if a module is defined and is open.
    #[must_use]
    pub fn is_module_open(&self, name: &str) -> bool {
        let modules = self.modules.read();
        modules.get(name).is_some_and(|m| m.is_open)
    }

    /// Returns all packages from all defined modules.
    #[must_use]
    pub fn all_defined_packages(&self) -> Vec<String> {
        let modules = self.modules.read();
        let capacity: usize = modules.values().map(|m| m.packages.len()).sum();
        let mut packages = Vec::with_capacity(capacity);
        for module in modules.values() {
            packages.extend(module.packages.iter().cloned());
        }
        packages
    }

    /// Returns all dynamic exports for merging with static configuration.
    #[must_use]
    pub fn get_all_exports(&self) -> AHashMap<String, AHashMap<String, AHashSet<String>>> {
        self.exports.read().clone()
    }

    /// Returns all dynamic opens for merging with static configuration.
    #[must_use]
    pub fn get_all_opens(&self) -> AHashMap<String, AHashMap<String, AHashSet<String>>> {
        self.opens.read().clone()
    }

    /// Returns all dynamic reads for merging with static configuration.
    #[must_use]
    pub fn get_all_reads(&self) -> AHashMap<String, AHashSet<String>> {
        self.reads.read().clone()
    }

    /// Gets the boot class loader's unnamed module.
    ///
    /// Returns `None` if the unnamed module has not been set yet (i.e., before
    /// `BootLoader.setBootLoaderUnnamedModule0` is called during JVM initialization).
    #[must_use]
    pub fn boot_unnamed_module(&self) -> Option<Value> {
        let guard = self.boot_unnamed_module.read();
        guard.clone()
    }

    /// Gets the java.lang.Module object for a given package.
    ///
    /// This looks up which module contains the package and returns the corresponding
    /// `java.lang.Module` object that was stored during `defineModule0`.
    ///
    /// Returns `None` if:
    /// - The package is not in any defined module
    /// - The module was defined but no Module object was stored
    #[must_use]
    pub fn get_module_for_package(&self, package: &str) -> Option<Value> {
        if package.is_empty() {
            return None;
        }
        // Normalize to dotted format since DefinedModule.packages stores dotted names
        let dot_package = package.replace('/', ".");

        // First check the defined modules from defineModule0 calls without calling
        // `GcObjectWeak::is_cleared()` or `to_value()` while holding `self.modules`, preserving
        // lock ordering with `GarbageCollector::reference_lock`.
        let mut builtin_slot = None;
        let mut candidates: Vec<(Option<GcObjectWeak>, ClassHeapValue)> = Vec::new();
        {
            let modules = self.modules.read();
            for module in modules.values() {
                if !module.packages.contains(&dot_package) {
                    continue;
                }
                if module
                    .loader
                    .as_ref()
                    .is_some_and(|weak| weak.target_header_raw().is_null())
                {
                    continue;
                }
                let Some(slot) = &module.module_object else {
                    continue;
                };
                if module.loader.is_none() && candidates.is_empty() {
                    builtin_slot = Some(slot.clone());
                    break;
                }
                candidates.push((module.loader.clone(), slot.clone()));
            }
            if builtin_slot.is_none() && !modules.is_empty() {
                let target_module_name =
                    if self.is_resolved_materialized() || !self.is_standard_system_only() {
                        self.resolved_configuration()
                            .find_module_for_package(package)
                    } else if is_java_base_unqualified_export(package) {
                        Some(JAVA_BASE_MODULE)
                    } else {
                        None
                    };
                if let Some(module_name) = target_module_name
                    && let Some(module) = modules.get(module_name)
                    && !module
                        .loader
                        .as_ref()
                        .is_some_and(|weak| weak.target_header_raw().is_null())
                    && let Some(slot) = &module.module_object
                {
                    if module.loader.is_none() && candidates.is_empty() {
                        builtin_slot = Some(slot.clone());
                    } else {
                        candidates.push((module.loader.clone(), slot.clone()));
                    }
                }
            }
        }

        if let Some(slot) = builtin_slot {
            return slot.to_value();
        }
        for (loader, slot) in candidates {
            if loader.as_ref().is_some_and(GcObjectWeak::is_cleared) {
                continue;
            }
            if let Some(value) = slot.to_value() {
                return Some(value);
            }
        }
        None
    }

    /// Sets the boot class loader's unnamed module.
    ///
    /// This is called by `BootLoader.setBootLoaderUnnamedModule0` during JVM initialization.
    /// The unnamed module is used as the default module for classes that don't have
    /// an explicit module assignment.
    pub fn set_boot_unnamed_module(&self, module: Value) {
        let mut guard = self.boot_unnamed_module.write();
        *guard = Some(module);
    }
}

/// Looks up package targets accepting either internal (`/`) or dotted (`.`) package names.
fn lookup_package_targets<'a>(
    map: &'a AHashMap<String, AHashSet<String>>,
    package: &str,
) -> Option<&'a AHashSet<String>> {
    if let Some(targets) = map.get(package) {
        return Some(targets);
    }
    if package.contains('/') {
        map.get(&package.replace('/', "."))
    } else if package.contains('.') {
        map.get(&package.replace('.', "/"))
    } else {
        None
    }
}

impl ModuleAccess for ModuleSystem {
    fn add_export(&self, source_module: &str, package: &str, target_module: Option<&str>) {
        Self::add_export(self, source_module, package, target_module);
    }

    fn add_export_to_all(&self, source_module: &str, package: &str) {
        Self::add_export_to_all(self, source_module, package);
    }

    fn add_export_to_all_unnamed(&self, source_module: &str, package: &str) {
        Self::add_export_to_all_unnamed(self, source_module, package);
    }

    fn add_opens(&self, source_module: &str, package: &str, target_module: Option<&str>) {
        Self::add_opens(self, source_module, package, target_module);
    }

    fn add_opens_to_all(&self, source_module: &str, package: &str) {
        Self::add_opens_to_all(self, source_module, package);
    }

    fn add_opens_to_all_unnamed(&self, source_module: &str, package: &str) {
        Self::add_opens_to_all_unnamed(self, source_module, package);
    }

    fn add_read(&self, source_module: &str, target_module: &str) {
        Self::add_read(self, source_module, target_module);
    }

    fn define_module(&self, module: DefinedModule) {
        Self::define_module(self, module);
    }

    fn get_module(&self, name: &str) -> Option<DefinedModule> {
        Self::get_module(self, name)
    }

    fn is_module_open(&self, name: &str) -> bool {
        Self::is_module_open(self, name)
    }

    fn check_access(
        &self,
        from_module: Option<&str>,
        to_module: Option<&str>,
        to_class_name: &str,
    ) -> AccessCheckResult {
        Self::check_access(self, from_module, to_module, to_class_name)
    }

    fn check_reflection_access(
        &self,
        from_module: Option<&str>,
        to_module: Option<&str>,
        to_class_name: &str,
    ) -> AccessCheckResult {
        Self::check_reflection_access(self, from_module, to_module, to_class_name)
    }

    fn require_reflection_access(
        &self,
        from_module: Option<&str>,
        to_module: Option<&str>,
        to_class_name: &str,
    ) -> Result<()> {
        Self::require_reflection_access(self, from_module, to_module, to_class_name)
    }

    fn set_boot_unnamed_module(&self, module: Value) {
        Self::set_boot_unnamed_module(self, module);
    }

    fn boot_unnamed_module(&self) -> Option<Value> {
        Self::boot_unnamed_module(self)
    }

    fn get_module_for_package(&self, package: &str) -> Option<Value> {
        Self::get_module_for_package(self, package)
    }

    fn resolved_configuration(&self) -> &ResolvedConfiguration {
        Self::resolved_configuration(self)
    }

    fn resolved_configuration_arc(&self) -> Arc<ResolvedConfiguration> {
        Self::resolved_configuration_arc(self)
    }

    fn is_resolved_configuration_materialized(&self) -> bool {
        Self::is_resolved_materialized(self)
    }

    fn all_defined_packages(&self) -> Vec<String> {
        Self::all_defined_packages(self)
    }
}

impl Default for ModuleSystem {
    fn default() -> Self {
        Self::empty()
    }
}

#[cfg(test)]
mod unloading_tests {
    use super::*;
    use ristretto_classfile::BaseType;
    use ristretto_classloader::GcObject;
    use ristretto_gc::GarbageCollector;

    #[test]
    fn test_module_system_weak_loader_tracing_and_pruning() -> Result<()> {
        let gc = GarbageCollector::new();
        let loader_obj = GcObject::try_new_primitive_array(&gc, &BaseType::Byte, 4)?;
        let mod_obj = GcObject::try_new_primitive_array(&gc, &BaseType::Byte, 4)?;
        let loader_hdr = loader_obj.header_ptr();
        let mod_hdr = mod_obj.header_ptr();

        let ms = ModuleSystem::empty();
        let mut packages = AHashSet::default();
        packages.insert("com.example.dyn".to_string());
        ms.modules.write().insert(
            "dyn.mod".to_string(),
            StoredModule {
                name: "dyn.mod".to_string(),
                is_open: true,
                version: None,
                location: None,
                packages,
                loader: Some(loader_obj.downgrade()),
                module_object: Some(ClassHeapValue::from_value(
                    true,
                    Value::Object(Some(mod_obj.clone())),
                )),
            },
        );

        assert!(ms.get_module("dyn.mod").is_some());
        assert_eq!(ms.all_modules().len(), 1);
        assert!(ms.get_module_for_package("com/example/dyn").is_some());

        let mut young_visited = Vec::new();
        ms.visit_young_roots(&mut |hdr| young_visited.push(hdr));
        assert!(young_visited.contains(&loader_hdr));
        assert!(young_visited.contains(&mod_hdr));

        // Conditional full mark: when loader is marked and module is unmarked, marks module.
        let mut marked = Vec::new();
        assert!(ms.trace_full_conditional(&|h| h == loader_hdr, &mut |h| marked.push(h)));
        assert_eq!(marked, vec![mod_hdr]);
        // When both are marked, returns false.
        assert!(!ms.trace_full_conditional(&|h| h == loader_hdr || h == mod_hdr, &mut |_| {}));

        // Pruning keeps live loader and removes dead loader.
        ms.prune_unloaded(&|h| h == loader_hdr);
        assert!(ms.get_module("dyn.mod").is_some());
        ms.prune_unloaded(&|_| false);
        assert!(ms.get_module("dyn.mod").is_none());
        drop((loader_obj, mod_obj));
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    struct ModuleHook {
        ms: Arc<ModuleSystem>,
        young_calls: std::sync::atomic::AtomicUsize,
    }

    #[cfg(not(target_family = "wasm"))]
    impl ristretto_gc::ClassUnloadingHook for ModuleHook {
        fn trace_all_for_young(&self, visit: &mut dyn FnMut(*mut ObjectHeader)) {
            self.young_calls
                .fetch_add(1, std::sync::atomic::Ordering::Release);
            self.ms.visit_young_roots(visit);
        }

        fn trace_marked_full(
            &self,
            _cycle_id: u64,
            is_live: &dyn Fn(*mut ObjectHeader) -> bool,
            visit: &mut dyn FnMut(*mut ObjectHeader),
        ) -> bool {
            self.ms.trace_full_conditional(is_live, visit)
        }

        fn on_full_mark_complete(
            &self,
            _cycle_id: u64,
            is_live: &dyn Fn(*mut ObjectHeader) -> bool,
        ) {
            self.ms.prune_unloaded(is_live);
        }

        fn on_full_sweep_complete(&self, _collector: &GarbageCollector) {}
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn test_module_system_full_gc_hook_does_not_deadlock() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::mpsc;
        use std::time::Duration;

        let (tx, rx) = mpsc::channel();
        let handle = std::thread::spawn(move || {
            let gc = GarbageCollector::new();
            let loader_obj =
                GcObject::try_new_primitive_array(&gc, &BaseType::Byte, 4).expect("loader");
            let mod_obj =
                GcObject::try_new_primitive_array(&gc, &BaseType::Byte, 4).expect("module");
            let mod_weak = mod_obj.downgrade();

            let ms = Arc::new(ModuleSystem::empty());
            let mut packages = AHashSet::default();
            packages.insert("com.example.dyn".to_string());
            ms.modules.write().insert(
                "dyn.mod".to_string(),
                StoredModule {
                    name: "dyn.mod".to_string(),
                    is_open: true,
                    version: None,
                    location: None,
                    packages,
                    loader: Some(loader_obj.downgrade()),
                    module_object: Some(ClassHeapValue::from_value(
                        true,
                        Value::Object(Some(mod_obj)),
                    )),
                },
            );
            let hook = Arc::new(ModuleHook {
                ms: Arc::clone(&ms),
                young_calls: AtomicUsize::new(0),
            });
            gc.register_class_unloading_hook(hook.clone());

            // Drop the direct strong handle to `mod_obj`; `loader_obj` keeps it alive through
            // `ModuleSystem::trace_full_conditional` during Full GC under `reference_lock`.
            gc.collect_young();
            while hook.young_calls.load(Ordering::Acquire) == 0 {
                if !gc.step() {
                    std::thread::yield_now();
                }
            }
            gc.collect_full().expect("full gc with live loader");
            assert!(!mod_weak.is_cleared());
            assert!(ms.get_module("dyn.mod").is_some());
            assert!(ms.get_module_for_package("com/example/dyn").is_some());

            // Dropping `loader_obj` allows both objects and the module entry to be reclaimed.
            drop(loader_obj);
            gc.collect_full().expect("full gc with dead loader");
            assert!(mod_weak.is_cleared());
            assert!(ms.get_module("dyn.mod").is_none());
            assert!(ms.get_module_for_package("com/example/dyn").is_none());

            gc.stop().expect("stop gc");
            let _ = tx.send(());
        });

        match rx.recv_timeout(Duration::from_secs(10)) {
            Ok(()) => handle.join().expect("worker join"),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                handle.join().expect("worker thread panicked");
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                panic!("deadlocked in ModuleSystem Full GC class-unloading hook");
            }
        }
    }

    #[cfg(not(target_family = "wasm"))]
    struct LockOrderHook {
        ms: Arc<ModuleSystem>,
        calls: std::sync::atomic::AtomicUsize,
        mode: std::sync::atomic::AtomicUsize,
        workers: std::sync::Mutex<Vec<std::thread::JoinHandle<()>>>,
    }

    #[cfg(not(target_family = "wasm"))]
    impl ristretto_gc::ClassUnloadingHook for LockOrderHook {
        fn trace_all_for_young(&self, visit: &mut dyn FnMut(*mut ObjectHeader)) {
            self.ms.visit_young_roots(visit);
        }

        fn trace_marked_full(
            &self,
            _cycle_id: u64,
            is_live: &dyn Fn(*mut ObjectHeader) -> bool,
            visit: &mut dyn FnMut(*mut ObjectHeader),
        ) -> bool {
            use std::sync::atomic::{AtomicBool, Ordering};
            use std::time::Duration;

            // Call 3 runs inside `acquire_ref_lock_with_drained_marks()` while holding
            // `reference_lock` with `satb_active == 1`.
            let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            if call == 3 {
                let mode = self.mode.load(Ordering::SeqCst);
                let reader_started = Arc::new(AtomicBool::new(false));
                let reader_flag = Arc::clone(&reader_started);
                let ms_reader = Arc::clone(&self.ms);
                let reader = std::thread::spawn(move || {
                    reader_flag.store(true, Ordering::Release);
                    match mode {
                        0 => assert!(ms_reader.get_module("dyn.mod").is_some()),
                        1 => assert!(!ms_reader.all_modules().is_empty()),
                        _ => assert!(
                            ms_reader
                                .get_module_for_package("com/example/dyn")
                                .is_some()
                        ),
                    }
                });
                while !reader_started.load(Ordering::Acquire) {
                    std::thread::yield_now();
                }
                std::thread::sleep(Duration::from_millis(50));

                let writer_started = Arc::new(AtomicBool::new(false));
                let writer_flag = Arc::clone(&writer_started);
                let ms_writer = Arc::clone(&self.ms);
                let writer = std::thread::spawn(move || {
                    writer_flag.store(true, Ordering::Release);
                    ms_writer.define_module(DefinedModule {
                        name: format!("other.mod.{mode}"),
                        is_open: false,
                        version: None,
                        location: None,
                        packages: AHashSet::default(),
                        module_object: None,
                    });
                });
                while !writer_started.load(Ordering::Acquire) {
                    std::thread::yield_now();
                }
                std::thread::sleep(Duration::from_millis(50));

                let mut workers = self.workers.lock().expect("workers lock");
                workers.push(reader);
                workers.push(writer);
            }
            self.ms.trace_full_conditional(is_live, visit)
        }

        fn on_full_sweep_complete(&self, _collector: &GarbageCollector) {}
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn test_module_system_concurrent_lookup_and_define_during_full_gc_no_lock_inversion() {
        use std::sync::Mutex;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::mpsc;
        use std::time::Duration;

        let (tx, rx) = mpsc::channel();
        let handle = std::thread::spawn(move || {
            let gc = GarbageCollector::new();
            let loader_obj =
                GcObject::try_new_primitive_array(&gc, &BaseType::Byte, 4).expect("loader");
            let mod_obj =
                GcObject::try_new_primitive_array(&gc, &BaseType::Byte, 4).expect("module");

            let ms = Arc::new(ModuleSystem::empty());
            let mut packages = AHashSet::default();
            packages.insert("com.example.dyn".to_string());
            ms.modules.write().insert(
                "dyn.mod".to_string(),
                StoredModule {
                    name: "dyn.mod".to_string(),
                    is_open: true,
                    version: None,
                    location: None,
                    packages,
                    loader: Some(loader_obj.downgrade()),
                    module_object: Some(ClassHeapValue::from_value(
                        true,
                        Value::Object(Some(mod_obj.clone())),
                    )),
                },
            );

            let hook = Arc::new(LockOrderHook {
                ms: Arc::clone(&ms),
                calls: AtomicUsize::new(0),
                mode: AtomicUsize::new(0),
                workers: Mutex::new(Vec::new()),
            });
            gc.register_class_unloading_hook(hook.clone());

            for mode in 0..3 {
                hook.calls.store(0, Ordering::SeqCst);
                hook.mode.store(mode, Ordering::SeqCst);
                gc.collect_full().expect("full gc");
                let handles: Vec<_> = hook
                    .workers
                    .lock()
                    .expect("workers lock")
                    .drain(..)
                    .collect();
                assert_eq!(
                    handles.len(),
                    2,
                    "mode {mode} did not exercise under-lock pass"
                );
                for worker in handles {
                    worker.join().expect("worker join");
                }
                assert!(ms.get_module(&format!("other.mod.{mode}")).is_some());
            }

            drop((loader_obj, mod_obj));
            gc.stop().expect("stop gc");
            let _ = tx.send(());
        });

        match rx.recv_timeout(Duration::from_secs(10)) {
            Ok(()) => handle.join().expect("worker join"),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                handle.join().expect("worker thread panicked");
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                panic!(
                    "deadlocked via ModuleSystem.modules <-> reference_lock lock-order inversion"
                );
            }
        }
    }

    #[tokio::test]
    async fn test_module_system_trait_methods_packages_and_builtin_loader_helpers() -> Result<()> {
        use ristretto_types::ModuleAccess as _;

        let (vm, thread) = crate::test::thread().await?;
        let ms = ModuleSystem::default();
        assert!(ms.is_resolved_configuration_materialized());
        assert!(!is_builtin_loader_class("com/example/CustomLoader"));
        assert!(is_builtin_loader_class(
            "jdk/internal/loader/ClassLoaders$AppClassLoader"
        ));

        let mod_obj = thread
            .object("java/lang/Object", "", &[] as &[Value])
            .await?;
        let mut defined = DefinedModule::new("com.cov.mod".to_owned(), true);
        defined.packages.insert("com.cov.pkg".to_owned());
        defined.module_object = Some(mod_obj);
        ms.define_module(defined);

        // Exercise ModuleAccess trait delegations & package lookup
        let access: &dyn ModuleAccess = &ms;
        access.add_opens("com.cov.mod", "com/cov/pkg", Some("other.mod"));
        access.add_opens_to_all("com.cov.mod", "com/cov/pkg");
        access.add_opens_to_all_unnamed("com.cov.mod", "com/cov/pkg");
        assert!(access.is_module_open("com.cov.mod"));
        let _ = access.check_access(Some("com.cov.mod"), Some("com.cov.mod"), "com/cov/pkg/A");
        let _ = access.check_reflection_access(
            Some("com.cov.mod"),
            Some("com.cov.mod"),
            "com/cov/pkg/A",
        );
        access.require_reflection_access(
            Some("com.cov.mod"),
            Some("com.cov.mod"),
            "com/cov/pkg/A",
        )?;
        assert!(access.is_resolved_configuration_materialized());
        let pkgs = access.all_defined_packages();
        assert!(pkgs.iter().any(|p| p == "com.cov.pkg"));

        // Package lookup for defined module and java.base unqualified export fallback
        assert!(ms.get_module_for_package("com/cov/pkg").is_some());
        let _ = ms.get_module_for_package("java/lang");
        let _ = ms.get_module_for_package("no/such/pkg");
        let _ = ms.get_module("no.such.mod");
        let _ = vm;
        Ok(())
    }
}
