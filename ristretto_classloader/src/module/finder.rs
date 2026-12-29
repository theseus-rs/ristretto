//! Module finder implementations.

use crate::module::descriptor::ModuleDescriptor;
use crate::module::error::{ModuleError, Result};
use crate::module::reference::{ModuleReference, ModuleSource};
use crate::module::resolution::ResolvedConfiguration;
use ahash::AHashMap;
use parking_lot::RwLock;
use ristretto_classfile::ClassFile;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use zip::ZipArchive;

type DescriptorCache = AHashMap<PathBuf, AHashMap<String, ModuleDescriptor>>;
type ResolvedConfigCache = AHashMap<PathBuf, Arc<ResolvedConfiguration>>;

fn shared_descriptor_cache() -> &'static RwLock<DescriptorCache> {
    static CACHE: OnceLock<RwLock<DescriptorCache>> = OnceLock::new();
    CACHE.get_or_init(|| RwLock::new(AHashMap::new()))
}

fn shared_resolved_config_cache() -> &'static RwLock<ResolvedConfigCache> {
    static CACHE: OnceLock<RwLock<ResolvedConfigCache>> = OnceLock::new();
    CACHE.get_or_init(|| RwLock::new(AHashMap::new()))
}

/// Pre-seeds the system module descriptor cache from a Class Data Sharing archive.
///
/// Populates the process-wide descriptor cache for `jimage_path` so
/// `ClassLoader::read_module_descriptor` avoids re-parsing `module-info.class` from `lib/modules`.
pub fn seed_shared_descriptor_cache(
    jimage_path: &Path,
    descriptors: impl IntoIterator<Item = ModuleDescriptor>,
) {
    let mut cache = shared_descriptor_cache().write();
    let per_image = cache.entry(jimage_path.to_path_buf()).or_default();
    for descriptor in descriptors {
        per_image
            .entry(descriptor.name.clone())
            .or_insert(descriptor);
    }
}

/// Registers a pre-resolved boot [`ResolvedConfiguration`] for `jimage_path` in O(1).
///
/// Avoids cloning all system [`ModuleDescriptor`]s up front; individual descriptors are cloned
/// lazily only when `read_module_descriptor` actually requests them.
pub fn seed_shared_resolved_configuration(jimage_path: &Path, config: Arc<ResolvedConfiguration>) {
    shared_resolved_config_cache()
        .write()
        .entry(jimage_path.to_path_buf())
        .or_insert(config);
}

/// Cache for system module descriptors owned by a class loader.
#[derive(Debug, Default)]
pub(crate) struct ModuleDescriptorCache {
    descriptors: RwLock<DescriptorCache>,
}

impl ModuleDescriptorCache {
    /// Reads one module descriptor directly from a jimage without scanning every resource.
    #[cfg_attr(
        target_family = "wasm",
        expect(clippy::unused_async, clippy::unused_async_trait_impl)
    )]
    pub(crate) async fn read_descriptor(
        self: Arc<Self>,
        jimage_path: &Path,
        module_name: &str,
    ) -> Result<ModuleDescriptor> {
        if let Some(descriptor) = self.lookup_cached(jimage_path, module_name) {
            return Ok(descriptor);
        }

        #[cfg(not(target_family = "wasm"))]
        {
            let path = jimage_path.to_path_buf();
            let module_name = module_name.to_string();
            tokio::task::spawn_blocking(move || {
                self.read_descriptor_from_jimage(&path, &module_name)
            })
            .await
            .map_err(|error| ModuleError::IoError(error.to_string()))?
        }

        #[cfg(target_family = "wasm")]
        self.read_descriptor_from_jimage(jimage_path, module_name)
    }

    fn lookup_cached(&self, jimage_path: &Path, module_name: &str) -> Option<ModuleDescriptor> {
        if let Some(descriptor) = self
            .descriptors
            .read()
            .get(jimage_path)
            .and_then(|map| map.get(module_name))
        {
            return Some(descriptor.clone());
        }
        let shared = shared_descriptor_cache()
            .read()
            .get(jimage_path)
            .and_then(|map| map.get(module_name))
            .cloned()
            .or_else(|| {
                shared_resolved_config_cache()
                    .read()
                    .get(jimage_path)
                    .and_then(|cfg| cfg.get(module_name))
                    .map(|m| m.descriptor().clone())
            });
        if let Some(descriptor) = shared {
            self.descriptors
                .write()
                .entry(jimage_path.to_path_buf())
                .or_default()
                .insert(module_name.to_string(), descriptor.clone());
            return Some(descriptor);
        }
        None
    }

    fn read_descriptor_from_jimage(
        &self,
        jimage_path: &Path,
        module_name: &str,
    ) -> Result<ModuleDescriptor> {
        if let Some(descriptor) = self.lookup_cached(jimage_path, module_name) {
            return Ok(descriptor);
        }

        let image = crate::class_path_entry::Image::shared_jimage(jimage_path)
            .map_err(|error| ModuleError::IoError(error.to_string()))?;
        let resource_name = ["/", module_name, "/module-info.class"].concat();
        let resource = image
            .get_resource(&resource_name)
            .map_err(|error| ModuleError::IoError(error.to_string()))?;
        let class_file = ClassFile::from_slice(resource.data())
            .map_err(|error| ModuleError::DescriptorParseError(error.to_string()))?;
        let descriptor = ModuleDescriptor::from_class_file(&class_file)?;
        self.descriptors
            .write()
            .entry(jimage_path.to_path_buf())
            .or_default()
            .insert(module_name.to_string(), descriptor.clone());
        shared_descriptor_cache()
            .write()
            .entry(jimage_path.to_path_buf())
            .or_default()
            .insert(module_name.to_string(), descriptor.clone());
        Ok(descriptor)
    }

    /// Returns `true` if `module_name` belongs to JEP 261's default `ALL-DEFAULT` boot layer for
    /// `jimage_path`, matching full JPMS resolution identically across JDK 11–25 while avoiding
    /// eager graph resolution for `java.base` and standard API modules.
    pub(crate) fn is_default_system_module(&self, jimage_path: &Path, module_name: &str) -> bool {
        if module_name == "java.base" {
            return true;
        }
        if module_name.starts_with("jdk.incubator.") {
            return false;
        }
        let cached_config = shared_resolved_config_cache()
            .read()
            .get(jimage_path)
            .cloned();
        if let Some(config) = cached_config {
            return config.get(module_name).is_some();
        }
        if let Ok(descriptor) = self.read_descriptor_from_jimage(jimage_path, module_name)
            && descriptor.exports.iter().any(|e| e.targets.is_none())
        {
            return true;
        }
        let resolved = resolve_default_system_configuration_sync(jimage_path);
        let included = resolved.get(module_name).is_some();
        seed_shared_resolved_configuration(jimage_path, resolved);
        included
    }
}

/// Resolves the standard JEP 261 `ALL-DEFAULT` boot configuration for `jimage_path`.
fn resolve_default_system_configuration_sync(jimage_path: &Path) -> Arc<ResolvedConfiguration> {
    let Ok(system_finder) = SystemModuleFinder::new_sync(jimage_path) else {
        return Arc::new(ResolvedConfiguration::empty());
    };
    let mut finder_chain = ModuleFinderChain::new();
    finder_chain.add(Box::new(system_finder));
    if finder_chain.find("java.base").is_none() {
        return Arc::new(ResolvedConfiguration::empty());
    }
    let mut root_modules = vec!["java.base".to_string()];
    for reference in finder_chain.find_all() {
        if matches!(
            reference.source(),
            ModuleSource::System | ModuleSource::Upgrade
        ) && !reference.name().starts_with("jdk.incubator.")
            && reference
                .descriptor()
                .exports
                .iter()
                .any(|e| e.targets.is_none())
        {
            let name = reference.name().to_string();
            if !root_modules.contains(&name) {
                root_modules.push(name);
            }
        }
    }
    let config = crate::module::Resolver::new()
        .resolve(&root_modules, &finder_chain)
        .unwrap_or_else(|_| ResolvedConfiguration::empty());
    Arc::new(config)
}

/// A finder for modules in a specific location or set of locations.
pub trait ModuleFinder: Send + Sync {
    /// Finds a module by name.
    fn find(&self, name: &str) -> Option<ModuleReference>;

    /// Returns all modules found by this finder.
    fn find_all(&self) -> Vec<ModuleReference>;
}

/// A finder that chains multiple finders together.
pub struct ModuleFinderChain {
    finders: Vec<Box<dyn ModuleFinder>>,
}

impl std::fmt::Debug for ModuleFinderChain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModuleFinderChain")
            .field("finders_count", &self.finders.len())
            .finish()
    }
}

impl ModuleFinderChain {
    /// Creates a new empty chain.
    #[must_use]
    pub fn new() -> Self {
        Self {
            finders: Vec::new(),
        }
    }

    /// Adds a finder to the chain.
    pub fn add(&mut self, finder: Box<dyn ModuleFinder>) {
        self.finders.push(finder);
    }

    /// Creates a chain with the given finders.
    #[must_use]
    pub fn with_finders(finders: Vec<Box<dyn ModuleFinder>>) -> Self {
        Self { finders }
    }
}

impl Default for ModuleFinderChain {
    fn default() -> Self {
        Self::new()
    }
}

impl ModuleFinder for ModuleFinderChain {
    fn find(&self, name: &str) -> Option<ModuleReference> {
        for finder in &self.finders {
            if let Some(reference) = finder.find(name) {
                return Some(reference);
            }
        }
        None
    }

    fn find_all(&self) -> Vec<ModuleReference> {
        let mut seen = std::collections::HashSet::new();
        let mut result = Vec::new();
        for finder in &self.finders {
            for reference in finder.find_all() {
                if seen.insert(reference.name().to_string()) {
                    result.push(reference);
                }
            }
        }
        result
    }
}

/// A finder for system modules from a jimage file.
#[derive(Debug)]
pub struct SystemModuleFinder {
    modules: HashMap<String, ModuleReference>,
}

impl SystemModuleFinder {
    /// Creates a new system module finder from a jimage file.
    ///
    /// # Errors
    ///
    /// Returns an error if the jimage cannot be read.
    #[cfg_attr(
        target_family = "wasm",
        expect(clippy::unused_async, clippy::unused_async_trait_impl)
    )]
    pub async fn new(jimage_path: &Path) -> Result<Self> {
        #[cfg(not(target_family = "wasm"))]
        let modules = {
            let path = jimage_path.to_path_buf();
            tokio::task::spawn_blocking(move || Self::load_from_jimage(&path))
                .await
                .map_err(|e| ModuleError::IoError(e.to_string()))??
        };

        #[cfg(target_family = "wasm")]
        let modules = Self::load_from_jimage(jimage_path)?;

        Ok(Self { modules })
    }

    /// Synchronously creates a new system module finder from a jimage file.
    ///
    /// # Errors
    ///
    /// Returns an error if the jimage cannot be read.
    pub fn new_sync(jimage_path: &Path) -> Result<Self> {
        let modules = Self::load_from_jimage(jimage_path)?;
        Ok(Self { modules })
    }

    /// Loads modules from a jimage file (sync implementation, single pass).
    fn load_from_jimage(jimage_path: &Path) -> Result<HashMap<String, ModuleReference>> {
        let (image, cached_root_modules) =
            crate::class_path_entry::Image::shared_jimage_and_root_modules(jimage_path)
                .map_err(|e| ModuleError::IoError(e.to_string()))?;
        let module_names: Vec<String> = match cached_root_modules {
            Some(names) => names.to_vec(),
            None => image
                .module_names()
                .map_err(|e| ModuleError::IoError(e.to_string()))?
                .into_iter()
                .collect(),
        };
        let mut modules = HashMap::with_capacity(module_names.len());
        let mut newly_parsed = Vec::new();
        let mut resource_name = String::with_capacity(64);

        for module_name in module_names {
            let cached = shared_descriptor_cache()
                .read()
                .get(jimage_path)
                .and_then(|map| map.get(&module_name))
                .cloned();
            let descriptor = if let Some(descriptor) = cached {
                descriptor
            } else {
                resource_name.clear();
                resource_name.push('/');
                resource_name.push_str(&module_name);
                resource_name.push_str("/module-info.class");
                let resource = image
                    .get_resource(&resource_name)
                    .map_err(|e| ModuleError::IoError(format!("{resource_name}: {e}")))?;
                let class_file = ClassFile::from_slice(resource.data())
                    .map_err(|e| ModuleError::DescriptorParseError(e.to_string()))?;
                let descriptor = ModuleDescriptor::from_class_file(&class_file)?;
                newly_parsed.push(descriptor.clone());
                descriptor
            };
            let reference = ModuleReference::new(descriptor, ModuleSource::System, None);
            modules.insert(module_name, reference);
        }

        if !newly_parsed.is_empty() {
            seed_shared_descriptor_cache(jimage_path, newly_parsed);
        }

        Ok(modules)
    }

    /// Creates a finder with pre-built module references.
    #[must_use]
    pub fn with_modules(modules: HashMap<String, ModuleReference>) -> Self {
        Self { modules }
    }
}

impl ModuleFinder for SystemModuleFinder {
    fn find(&self, name: &str) -> Option<ModuleReference> {
        self.modules.get(name).cloned()
    }

    fn find_all(&self) -> Vec<ModuleReference> {
        self.modules.values().cloned().collect()
    }
}

/// A finder for modules on the module path (modular JARs and exploded modules).
#[derive(Debug)]
pub struct ModulePathFinder {
    modules: HashMap<String, ModuleReference>,
}

impl ModulePathFinder {
    /// Creates a new module path finder.
    ///
    /// # Errors
    ///
    /// Returns an error if any module cannot be read.
    #[cfg_attr(
        target_family = "wasm",
        expect(clippy::unused_async, clippy::unused_async_trait_impl)
    )]
    pub async fn new(paths: &[PathBuf]) -> Result<Self> {
        #[cfg(not(target_family = "wasm"))]
        let modules = {
            let paths = paths.to_vec();
            tokio::task::spawn_blocking(move || Self::load_from_paths(&paths))
                .await
                .map_err(|e| ModuleError::IoError(e.to_string()))??
        };

        #[cfg(target_family = "wasm")]
        let modules = Self::load_from_paths(paths)?;

        Ok(Self { modules })
    }

    /// Loads module replacements from the launcher's upgrade module path.
    ///
    /// # Errors
    ///
    /// Returns an error if a module on the upgrade path cannot be read.
    pub async fn from_upgrade_path(paths: &[PathBuf]) -> Result<Self> {
        let mut finder = Self::new(paths).await?;
        for reference in finder.modules.values_mut() {
            reference.source = ModuleSource::Upgrade;
        }
        Ok(finder)
    }

    /// Loads modules from paths (sync implementation).
    fn load_from_paths(paths: &[PathBuf]) -> Result<HashMap<String, ModuleReference>> {
        let mut modules = HashMap::new();

        for path in paths {
            if let Some(reference) = Self::read_module(path)? {
                modules
                    .entry(reference.name().to_string())
                    .or_insert(reference);
            } else if path.is_dir() && !path.join("module-info.class").exists() {
                Self::load_from_directory(path, &mut modules)?;
            }
        }

        Ok(modules)
    }

    /// Loads immediate children of a directory containing modules.
    fn load_from_directory(
        path: &Path,
        modules: &mut HashMap<String, ModuleReference>,
    ) -> Result<()> {
        let Ok(entries) = std::fs::read_dir(path) else {
            return Ok(());
        };
        let mut names = BTreeSet::new();
        for entry in entries.flatten() {
            if let Some(reference) = Self::read_module(&entry.path())? {
                let name = reference.name();
                if !names.insert(name.to_string()) {
                    return Err(ModuleError::ResolutionFailed(format!(
                        "Two versions of module {name} found in {}",
                        path.display()
                    )));
                }
                modules.entry(name.to_string()).or_insert(reference);
            }
        }
        Ok(())
    }

    /// Reads a JAR or an exploded module without descending into module directories.
    fn read_module(path: &Path) -> Result<Option<ModuleReference>> {
        if path.is_file()
            && path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("jar"))
        {
            return Self::read_modular_jar(path);
        }
        if path.is_dir() {
            return Self::read_exploded_module(path);
        }
        Ok(None)
    }

    fn read_modular_jar(path: &Path) -> Result<Option<ModuleReference>> {
        let file = std::fs::File::open(path).map_err(|e| {
            ModuleError::IoError(format!("Failed to open {}: {}", path.display(), e))
        })?;

        let mut archive = ZipArchive::new(file).map_err(|e| {
            ModuleError::IoError(format!("Failed to read {}: {}", path.display(), e))
        })?;

        // Check for Automatic-Module-Name in manifest
        let manifest_module_name = Self::read_manifest_module_name(&mut archive);

        // Collect all packages
        let mut packages = BTreeSet::new();
        for entry_index in 0..archive.len() {
            let file = archive
                .by_index(entry_index)
                .map_err(|error| ModuleError::IoError(error.to_string()))?;
            let name = file
                .name()
                .map_err(|error| ModuleError::IoError(error.to_string()))?;
            if name.to_ascii_lowercase().ends_with(".class")
                && !name.starts_with("META-INF/")
                && let Some((package, _)) = name.rsplit_once('/')
                && !package.is_empty()
            {
                packages.insert(package.to_string());
            }
        }

        // Try to read module-info.class
        let descriptor = if let Ok(mut module_info) = archive.by_name("module-info.class") {
            let mut data = Vec::new();
            std::io::Read::read_to_end(&mut module_info, &mut data)
                .map_err(|e| ModuleError::IoError(e.to_string()))?;
            let class_file = ClassFile::from_slice(&data)
                .map_err(|e| ModuleError::DescriptorParseError(e.to_string()))?;
            let mut descriptor = ModuleDescriptor::from_class_file(&class_file)?;
            // Add discovered packages
            for pkg in packages {
                descriptor.packages.insert(pkg);
            }
            Some((descriptor, false))
        } else {
            // Create automatic module
            let jar_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            let descriptor = ModuleDescriptor::automatic_from_jar_name(
                jar_name,
                manifest_module_name.as_deref(),
                packages,
            )?;
            Some((descriptor, true))
        };

        if let Some((desc, is_automatic)) = descriptor {
            let source = if is_automatic {
                ModuleSource::Automatic
            } else {
                ModuleSource::ModulePath
            };
            Ok(Some(ModuleReference::new(
                desc,
                source,
                Some(path.to_path_buf()),
            )))
        } else {
            Ok(None)
        }
    }

    fn read_manifest_module_name<R: std::io::Read + std::io::Seek>(
        archive: &mut ZipArchive<R>,
    ) -> Option<String> {
        let mut manifest = archive.by_name("META-INF/MANIFEST.MF").ok()?;
        let mut content = String::new();
        std::io::Read::read_to_string(&mut manifest, &mut content).ok()?;

        content
            .parse::<crate::Manifest>()
            .ok()?
            .attribute("Automatic-Module-Name")
            .map(str::to_owned)
    }

    fn read_exploded_module(path: &Path) -> Result<Option<ModuleReference>> {
        let module_info_path = path.join("module-info.class");
        if !module_info_path.exists() {
            return Ok(None);
        }

        let data =
            std::fs::read(&module_info_path).map_err(|e| ModuleError::IoError(e.to_string()))?;
        let class_file = ClassFile::from_slice(&data)
            .map_err(|e| ModuleError::DescriptorParseError(e.to_string()))?;
        let mut descriptor = ModuleDescriptor::from_class_file(&class_file)?;

        // Discover packages from directory structure
        Self::discover_packages_in_dir(path, "", &mut descriptor.packages)?;

        Ok(Some(ModuleReference::new(
            descriptor,
            ModuleSource::ModulePath,
            Some(path.to_path_buf()),
        )))
    }

    fn discover_packages_in_dir(
        base: &Path,
        prefix: &str,
        packages: &mut BTreeSet<String>,
    ) -> Result<()> {
        let current = if prefix.is_empty() {
            base.to_path_buf()
        } else {
            base.join(prefix.replace('/', std::path::MAIN_SEPARATOR_STR))
        };

        if !current.is_dir() {
            return Ok(());
        }

        let entries =
            std::fs::read_dir(&current).map_err(|e| ModuleError::IoError(e.to_string()))?;

        let mut has_classes = false;
        for entry in entries.flatten() {
            let entry_path = entry.path();
            let name = entry.file_name();
            let name_str = name.to_string_lossy();

            if entry_path.is_file()
                && name_str.ends_with(".class")
                && name_str != "module-info.class"
            {
                has_classes = true;
            } else if entry_path.is_dir() && !name_str.starts_with('.') {
                let new_prefix = if prefix.is_empty() {
                    name_str.to_string()
                } else {
                    [prefix, "/", &name_str].concat()
                };
                Self::discover_packages_in_dir(base, &new_prefix, packages)?;
            }
        }

        if has_classes && !prefix.is_empty() {
            packages.insert(prefix.to_string());
        }

        Ok(())
    }
}

impl ModuleFinder for ModulePathFinder {
    fn find(&self, name: &str) -> Option<ModuleReference> {
        self.modules.get(name).cloned()
    }

    fn find_all(&self) -> Vec<ModuleReference> {
        self.modules.values().cloned().collect()
    }
}

/// An empty module finder.
pub struct EmptyModuleFinder;

impl ModuleFinder for EmptyModuleFinder {
    fn find(&self, _name: &str) -> Option<ModuleReference> {
        None
    }

    fn find_all(&self) -> Vec<ModuleReference> {
        Vec::new()
    }
}

fn is_package_path(path: &str) -> bool {
    !path.is_empty() && path.split('/').all(is_package_segment)
}

fn is_package_segment(segment: &str) -> bool {
    let mut chars = segment.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first == '_' || first == '$' || first.is_alphabetic())
        && chars.all(|character| {
            character == '_'
                || character == '$'
                || character.is_alphabetic()
                || character.is_ascii_digit()
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn test_read_system_module_descriptor() -> Result<()> {
        let (java_home, _java_version, _class_loader) = crate::runtime::default_class_loader()
            .await
            .expect("default loader");
        let jimage_path = java_home.join("lib").join("modules");
        let descriptor_cache = Arc::new(ModuleDescriptorCache::default());
        let descriptor = Arc::clone(&descriptor_cache)
            .read_descriptor(&jimage_path, "java.base")
            .await?;
        assert_eq!("java.base", descriptor.name);
        assert!(descriptor.packages.contains("java/lang"));
        assert_eq!(
            Some(&descriptor),
            descriptor_cache
                .descriptors
                .read()
                .get(&jimage_path)
                .and_then(|map| map.get("java.base"))
        );
        let cached_descriptor = Arc::clone(&descriptor_cache)
            .read_descriptor(&jimage_path, "java.base")
            .await?;
        assert_eq!(descriptor, cached_descriptor);
        // Exercise `is_default_system_module` across java.base, jdk.incubator, exported, and non-exported modules.
        assert!(descriptor_cache.is_default_system_module(&jimage_path, "java.base"));
        assert!(!descriptor_cache.is_default_system_module(&jimage_path, "jdk.incubator.vector"));
        assert!(descriptor_cache.is_default_system_module(&jimage_path, "java.logging"));
        let _ = descriptor_cache.is_default_system_module(&jimage_path, "nonexistent.mod");
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn test_system_module_finder() -> Result<()> {
        let (java_home, _java_version, _class_loader) = crate::runtime::default_class_loader()
            .await
            .expect("default loader");
        let finder = SystemModuleFinder::new(&java_home.join("lib").join("modules")).await?;
        let java_base = finder.find("java.base").expect("java.base module");
        assert!(java_base.descriptor().packages.contains("java/lang"));
        assert!(finder.find_all().len() > 1);
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    fn write_test_module(path: &Path, name: &str) {
        use ristretto_classfile::attributes::{Attribute, ModuleAccessFlags};
        use ristretto_classfile::{ClassAccessFlags, Version};

        let mut class_file = ClassFile {
            version: Version::Java9 { minor: 0 },
            access_flags: ClassAccessFlags::MODULE,
            ..ClassFile::default()
        };
        class_file.this_class = class_file.constant_pool.add_class("module-info").unwrap();
        let name_index = class_file.constant_pool.add_utf8("Module").unwrap();
        let module_name_index = class_file.constant_pool.add_module(name).unwrap();
        class_file.attributes.push(Attribute::Module {
            name_index,
            module: Box::new(ristretto_classfile::attributes::ModuleAttribute {
                module_name_index,
                flags: ModuleAccessFlags::empty(),
                version_index: 0,
                requires: Vec::new(),
                exports: Vec::new(),
                opens: Vec::new(),
                uses: Vec::new(),
                provides: Vec::new(),
            }),
        });
        let mut bytes = Vec::new();
        class_file.to_bytes(&mut bytes).unwrap();
        std::fs::create_dir_all(path).unwrap();
        std::fs::write(path.join("module-info.class"), bytes).unwrap();
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn test_module_path_files_and_directories() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path();
        let direct_jar = root.join("direct.jar");
        zip::ZipWriter::new(std::fs::File::create(&direct_jar)?)
            .finish()
            .unwrap();
        let direct_module = root.join("exploded");
        write_test_module(&direct_module, "direct.module");
        std::fs::create_dir_all(direct_module.join("com/example/sub"))?;
        std::fs::write(direct_module.join("com/example/sub/Helper.class"), b"")?;
        std::fs::create_dir_all(direct_module.join(".hidden"))?;
        // Valid modular JAR with `module-info.class` and packaged `.class` entry.
        let modular_jar = root.join("modular.jar");
        {
            use std::io::Write;
            let mod_bytes = std::fs::read(direct_module.join("module-info.class"))?;
            let mut zip = zip::ZipWriter::new(std::fs::File::create(&modular_jar)?);
            let opts = zip::write::SimpleFileOptions::default();
            zip.start_file("module-info.class", opts).expect("start");
            zip.write_all(&mod_bytes)?;
            zip.start_file("org/demo/App.class", opts).expect("start");
            zip.write_all(b"")?;
            zip.finish().expect("finish");
        }
        let mod_jar_ref =
            ModulePathFinder::read_module(&modular_jar)?.expect("modular jar reference");
        assert_eq!(mod_jar_ref.name(), "direct.module");
        assert!(mod_jar_ref.descriptor().packages.contains("org/demo"));
        let modules_directory = root.join("modules");
        let child_module = modules_directory.join("child");
        write_test_module(&child_module, "child.module");
        let child_jar = modules_directory.join("automatic.JAR");
        zip::ZipWriter::new(std::fs::File::create(&child_jar)?)
            .finish()
            .unwrap();
        write_test_module(&modules_directory.join("nested/deeper"), "ignored.module");
        std::fs::write(modules_directory.join("ignored.txt"), b"not a module")?;

        let finder = ModulePathFinder::new(&[
            direct_jar,
            direct_module,
            modules_directory,
            root.join("missing"),
        ])
        .await?;
        let names: BTreeSet<_> = finder
            .find_all()
            .iter()
            .map(|reference| reference.name().to_string())
            .collect();
        assert_eq!(
            names,
            ["automatic.JAR", "child.module", "direct", "direct.module"]
                .map(str::to_string)
                .into()
        );
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn automatic_module_search_respects_manifest_scope_and_path_order() -> Result<()> {
        use std::io::Write;
        use zip::write::SimpleFileOptions;

        let temp = tempfile::tempdir()?;
        let first = temp.path().join("one.jar");
        let second = temp.path().join("two.jar");
        let fallback = temp.path().join("file-name-2.0.jar");
        for (path, manifest, pkg) in [
            (
                &first,
                "automatic-module-name: selected.\r\n module\r\n",
                "first",
            ),
            (
                &second,
                "Automatic-Module-Name: selected.module\r\n",
                "second",
            ),
            (
                &fallback,
                "\r\nName: fixture\r\nAutomatic-Module-Name: entry.only\r\n",
                "third",
            ),
        ] {
            let mut jar = zip::ZipWriter::new(std::fs::File::create(path)?);
            let options = SimpleFileOptions::default();
            jar.start_file("META-INF/MANIFEST.MF", options).unwrap();
            write!(jar, "Manifest-Version: 1.0\r\n{manifest}\r\n")?;
            jar.start_file(format!("{pkg}/Fixture.class"), options)
                .unwrap();
            jar.finish().unwrap();
        }
        for (winner, shadowed, pkg) in [(&first, &second, "first"), (&second, &first, "second")] {
            let finder =
                ModulePathFinder::new(&[winner.clone(), shadowed.clone(), fallback.clone()])
                    .await?;
            let selected = finder.find("selected.module").expect("manifest module");
            assert_eq!(selected.location(), Some(winner));
            assert!(selected.is_automatic());
            assert_eq!(selected.descriptor().packages, [pkg.to_string()].into());
            assert_eq!(
                finder
                    .find("file.name")
                    .expect("filename module")
                    .location(),
                Some(&fallback)
            );
            assert!(finder.find("entry.only").is_none());
            assert_eq!(finder.find_all().len(), 2);
        }
        assert!(
            matches!(ModulePathFinder::new(&[temp.path().to_path_buf()]).await,
            Err(ModuleError::ResolutionFailed(message)) if message.contains("selected.module"))
        );
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn test_module_path_propagates_invalid_descriptors() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let module_path = directory.path().join("broken");
        std::fs::create_dir_all(&module_path)?;
        std::fs::write(module_path.join("module-info.class"), b"invalid")?;
        for path in [module_path, directory.path().to_path_buf()] {
            assert!(matches!(
                ModulePathFinder::new(&[path]).await,
                Err(ModuleError::DescriptorParseError(_))
            ));
        }
        Ok(())
    }

    #[test]
    fn test_empty_finder() {
        let finder = EmptyModuleFinder;
        assert!(finder.find("java.base").is_none());
        assert_eq!(finder.find_all(), [] as [ModuleReference; 0]);
    }

    #[test]
    fn test_finder_chain() {
        let chain = ModuleFinderChain::new();
        assert!(chain.find("java.base").is_none());
        assert_eq!(chain.find_all(), [] as [ModuleReference; 0]);

        let default_chain = ModuleFinderChain::default();
        assert!(format!("{default_chain:?}").contains("ModuleFinderChain"));

        let mut map = HashMap::new();
        map.insert(
            "m.one".to_string(),
            ModuleReference::system(ModuleDescriptor::new("m.one".to_string())),
        );
        let sys_finder = SystemModuleFinder::with_modules(map);
        let populated = ModuleFinderChain::with_finders(vec![Box::new(sys_finder)]);
        assert!(populated.find("m.one").is_some());
        assert_eq!(populated.find_all().len(), 1);

        // is_package_path & is_package_segment edge cases.
        assert!(is_package_path("com/example/$pkg_1"));
        assert!(!is_package_path(""));
        assert!(!is_package_path("com//example"));
        assert!(!is_package_path("1bad/pkg"));
        assert!(!is_package_path("com/bad-pkg"));

        // Nonexistent jimage error paths.
        let missing = Path::new("/nonexistent/path/to/modules");
        assert!(SystemModuleFinder::new_sync(missing).is_err());
        let empty_cfg = resolve_default_system_configuration_sync(missing);
        assert!(empty_cfg.is_empty());

        // ModuleDescriptorCache error paths on missing jimage.
        let cache = ModuleDescriptorCache::default();
        assert!(
            cache
                .read_descriptor_from_jimage(missing, "java.base")
                .is_err()
        );

        // ModulePathFinder corrupt JAR and invalid module-info.class inside a JAR.
        let tmp = tempfile::tempdir().expect("tempdir");
        let corrupt_jar = tmp.path().join("corrupt.jar");
        std::fs::write(&corrupt_jar, b"not-a-zip").expect("write corrupt jar");
        assert!(ModulePathFinder::read_module(&corrupt_jar).is_err());
        assert!(
            ModulePathFinder::read_module(&tmp.path().join("absent.jar"))
                .is_ok_and(|m| m.is_none())
        );

        let bad_mod_jar = tmp.path().join("badmod.jar");
        {
            use std::io::Write;
            let file = std::fs::File::create(&bad_mod_jar).expect("create jar");
            let mut zip = zip::ZipWriter::new(file);
            zip.start_file(
                "module-info.class",
                zip::write::SimpleFileOptions::default(),
            )
            .expect("start entry");
            zip.write_all(b"invalid class bytes").expect("write entry");
            zip.finish().expect("finish zip");
        }
        assert!(ModulePathFinder::read_module(&bad_mod_jar).is_err());
    }
}
