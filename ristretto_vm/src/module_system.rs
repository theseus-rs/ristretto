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
use std::sync::Arc;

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

    fn snapshot_without_upgrade(&self) -> (DefinedModule, Option<ClassHeapValue>) {
        (
            DefinedModule {
                name: self.name.clone(),
                is_open: self.is_open,
                version: self.version.clone(),
                location: self.location.clone(),
                packages: self.packages.clone(),
                module_object: None,
            },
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

/// Complete module system combining static configuration and dynamic runtime state.
///
/// This structure provides:
/// - **Static configuration** (`ResolvedConfiguration`): Module graph resolved at startup
/// - **Dynamic state**: Runtime modifications via `Module.addExports0()`, etc.
///
/// Access checking combines both sources; static configuration is checked first,
/// then dynamic modifications are checked if the static check fails.
#[derive(Debug)]
pub struct ModuleSystem {
    /// Static module configuration from resolution at startup.
    resolved_configuration: Arc<ResolvedConfiguration>,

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
            resolved_configuration: Arc::new(ResolvedConfiguration::empty()),
            exports: RwLock::new(AHashMap::default()),
            opens: RwLock::new(AHashMap::default()),
            reads: RwLock::new(AHashMap::default()),
            modules: RwLock::new(AHashMap::default()),
            boot_unnamed_module: RwLock::new(None),
        }
    }

    /// Returns the resolved configuration.
    #[must_use]
    pub fn resolved_configuration(&self) -> &ResolvedConfiguration {
        self.resolved_configuration.as_ref()
    }

    /// Returns a shared reference to the resolved configuration.
    #[must_use]
    pub fn resolved_configuration_arc(&self) -> Arc<ResolvedConfiguration> {
        Arc::clone(&self.resolved_configuration)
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

        // Check static configuration
        if self
            .resolved_configuration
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
            .resolved_configuration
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
            .resolved_configuration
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
        let (mut defined, slot) = {
            let modules = self.modules.read();
            let stored = modules.get(name)?;
            if stored.loader.as_ref().is_some_and(GcObjectWeak::is_cleared) {
                return None;
            }
            stored.snapshot_without_upgrade()
        };
        defined.module_object = slot.and_then(|s| s.to_value());
        Some(defined)
    }

    /// Returns snapshots of all dynamically defined modules.
    #[must_use]
    pub fn all_modules(&self) -> Vec<DefinedModule> {
        let snapshots: Vec<(DefinedModule, Option<ClassHeapValue>)> = {
            let modules = self.modules.read();
            modules
                .values()
                .filter(|stored| !stored.loader.as_ref().is_some_and(GcObjectWeak::is_cleared))
                .map(StoredModule::snapshot_without_upgrade)
                .collect()
        };
        snapshots
            .into_iter()
            .map(|(mut defined, slot)| {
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
        // Normalize to dotted format since DefinedModule.packages stores dotted names
        let dot_package = package.replace('/', ".");

        // First check the defined modules from defineModule0 calls
        let slot = {
            let modules = self.modules.read();
            let mut found = None;
            for module in modules.values() {
                if module.packages.contains(&dot_package)
                    && !module.loader.as_ref().is_some_and(GcObjectWeak::is_cleared)
                {
                    found.clone_from(&module.module_object);
                    break;
                }
            }
            if found.is_none()
                && let Some(module_name) =
                    self.resolved_configuration.find_module_for_package(package)
                && let Some(module) = modules.get(module_name)
                && !module.loader.as_ref().is_some_and(GcObjectWeak::is_cleared)
            {
                found.clone_from(&module.module_object);
            }
            found
        };

        let slot = slot?;
        slot.to_value()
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
}
