use super::ModuleSystem;
use crate::{Configuration, Result};
use ahash::{AHashMap, AHashSet};
use ristretto_classfile::JAVA_8;
use ristretto_classloader::module::{
    ModuleFinder, ModuleFinderChain, ModulePathFinder, ModuleSource, ResolvedConfiguration,
    Resolver, SystemModuleFinder,
};
use ristretto_gc::sync::RwLock;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use tracing::debug;

type ResolvedConfigurationCell = tokio::sync::OnceCell<Arc<ResolvedConfiguration>>;
type ResolvedConfigurationCache = RwLock<HashMap<PathBuf, Arc<ResolvedConfigurationCell>>>;

fn resolved_configuration_cache() -> &'static ResolvedConfigurationCache {
    static CACHE: OnceLock<ResolvedConfigurationCache> = OnceLock::new();
    CACHE.get_or_init(|| RwLock::new(HashMap::new()))
}

fn resolved_configuration_cell(jimage_path: &Path) -> Arc<ResolvedConfigurationCell> {
    if let Some(cell) = resolved_configuration_cache().read().get(jimage_path) {
        return Arc::clone(cell);
    }

    let mut cache = resolved_configuration_cache().write();
    Arc::clone(
        cache
            .entry(jimage_path.to_path_buf())
            .or_insert_with(|| Arc::new(ResolvedConfigurationCell::new())),
    )
}

impl ModuleSystem {
    /// Creates a new module system initialized with command-line options and resolved modules.
    ///
    /// This function performs full JPMS module resolution:
    /// 1. Loads system modules from the jimage file (for Java 9+)
    /// 2. Loads modules from the module path (if specified)
    /// 3. Resolves the module graph starting from root modules
    /// 4. Applies command-line overrides (--add-reads, --add-exports, --add-opens)
    /// # Errors
    ///
    /// Returns an error if module resolution fails.
    pub async fn new(
        configuration: &Configuration,
        java_home: &Path,
        java_major_version: u16,
    ) -> Result<Self> {
        let mut module_system = Self::empty();

        // Build the resolver with command line overrides
        let resolver = Self::build_resolver(configuration, &module_system);

        // For Java 8 and earlier, there's no module system; use configuration with overrides only
        if java_major_version <= JAVA_8.java() {
            debug!("Java 8 or earlier; module system disabled");
            module_system.resolved_configuration =
                Arc::new(Self::create_fallback_configuration(configuration));
            return Ok(module_system);
        }

        // A classpath VM has the same immutable boot module graph as every other classpath VM
        // using this runtime image. Resolve it once per process, while preserving the complete
        // JPMS reads/exports/opens information required by access checks.
        if Self::is_cacheable_classpath_app(configuration) {
            let jimage_path = java_home.join("lib").join("modules");
            let cell = resolved_configuration_cell(&jimage_path);
            module_system.resolved_configuration = Arc::clone(
                cell.get_or_init(|| async {
                    Arc::new(Self::resolve_configuration(configuration, java_home, &resolver).await)
                })
                .await,
            );
            return Ok(module_system);
        }

        module_system.resolved_configuration =
            Arc::new(Self::resolve_configuration(configuration, java_home, &resolver).await);

        Ok(module_system)
    }

    async fn resolve_configuration(
        configuration: &Configuration,
        java_home: &Path,
        resolver: &Resolver,
    ) -> ResolvedConfiguration {
        // Build the module finder chain (always load system modules for Java 9+)
        let finder_chain = Self::build_finder_chain(configuration, java_home).await;

        // Check if we have a valid finder chain (needs system modules)
        if finder_chain.find("java.base").is_none() {
            debug!("No system modules found, using fallback configuration");
            return Self::create_fallback_configuration(configuration);
        }

        // Determine root modules for resolution
        let root_modules = Self::determine_root_modules(configuration, &finder_chain);

        debug!("Resolving modules with roots: {root_modules:?}");

        // Resolve the module graph
        match resolver.resolve(&root_modules, &finder_chain) {
            Ok(config) => {
                debug!(
                    "Resolved {} modules with {} packages",
                    config.len(),
                    config
                        .modules()
                        .map(|m| m.descriptor().packages.len())
                        .sum::<usize>()
                );
                config
            }
            Err(error) => {
                debug!("Module resolution failed: {error}, using fallback configuration");
                Self::create_fallback_configuration(configuration)
            }
        }
    }

    /// Returns true when the boot module graph is determined entirely by the runtime image.
    fn is_cacheable_classpath_app(configuration: &Configuration) -> bool {
        configuration.module_path().is_empty()
            && configuration.main_module().is_none()
            && configuration.limit_modules().is_empty()
            && configuration.upgrade_module_path().is_empty()
            && configuration.add_modules().is_empty()
            && configuration.add_reads().is_empty()
            && configuration.add_exports().is_empty()
            && configuration.add_opens().is_empty()
            && configuration.patch_modules().is_empty()
    }

    /// Builds the resolver with command-line overrides and populates initial dynamic state.
    fn build_resolver(configuration: &Configuration, module_system: &Self) -> Resolver {
        let mut resolver = Resolver::new();

        // Apply --add-reads
        for read in configuration.add_reads() {
            resolver.add_read(read.source.clone(), read.target.clone());
            module_system.add_read(&read.source, &read.target);
        }

        // Apply --add-exports
        for export in configuration.add_exports() {
            resolver.add_export(
                export.source.clone(),
                export.package.clone(),
                export.target.clone(),
            );
            module_system.add_export(&export.source, &export.package, Some(&export.target));
        }

        // Apply --add-opens
        for opens in configuration.add_opens() {
            resolver.add_opens(
                opens.source.clone(),
                opens.package.clone(),
                opens.target.clone(),
            );
            module_system.add_opens(&opens.source, &opens.package, Some(&opens.target));
        }

        // Apply --limit-modules
        if !configuration.limit_modules().is_empty() {
            resolver.set_limit_modules(configuration.limit_modules().clone());
        }

        resolver
    }

    /// Builds the module finder chain with precedence:
    /// 1. Upgrade module path (highest precedence)
    /// 2. System modules (from jimage)
    /// 3. Module path (lowest precedence for named modules)
    async fn build_finder_chain(
        configuration: &Configuration,
        java_home: &Path,
    ) -> ModuleFinderChain {
        let mut finder_chain = ModuleFinderChain::new();

        // Add upgrade module path finder if specified
        Self::add_upgrade_module_path(&mut finder_chain, configuration).await;

        // Add system module finder from jimage
        Self::add_system_modules(&mut finder_chain, java_home).await;

        // Add module path finder if specified
        Self::add_module_path(&mut finder_chain, configuration).await;

        finder_chain
    }

    /// Adds the upgrade module path finder to the chain if specified.
    async fn add_upgrade_module_path(
        finder_chain: &mut ModuleFinderChain,
        configuration: &Configuration,
    ) {
        if configuration.upgrade_module_path().is_empty() {
            return;
        }

        let upgrade_paths: Vec<PathBuf> = configuration
            .upgrade_module_path()
            .iter()
            .map(PathBuf::from)
            .collect();

        match ModulePathFinder::new(&upgrade_paths).await {
            Ok(upgrade_finder) => {
                debug!(
                    "Loaded {} modules from upgrade module path",
                    upgrade_finder.find_all().len()
                );
                finder_chain.add(Box::new(upgrade_finder));
            }
            Err(error) => {
                debug!("Failed to load upgrade module path: {error}");
            }
        }
    }

    /// Adds the system module finder from jimage to the chain.
    async fn add_system_modules(finder_chain: &mut ModuleFinderChain, java_home: &Path) {
        let jimage_path = java_home.join("lib").join("modules");

        if !jimage_path.exists() {
            debug!("No jimage found at {}", jimage_path.display());
            return;
        }

        match SystemModuleFinder::new(&jimage_path).await {
            Ok(system_finder) => {
                debug!(
                    "Loaded {} system modules from jimage",
                    system_finder.find_all().len()
                );
                finder_chain.add(Box::new(system_finder));
            }
            Err(error) => {
                debug!("Failed to load system modules from jimage: {error}");
            }
        }
    }

    /// Adds the module path finder to the chain if specified.
    async fn add_module_path(finder_chain: &mut ModuleFinderChain, configuration: &Configuration) {
        if configuration.module_path().is_empty() {
            return;
        }

        let module_paths: Vec<PathBuf> = configuration
            .module_path()
            .iter()
            .map(PathBuf::from)
            .collect();

        match ModulePathFinder::new(&module_paths).await {
            Ok(module_path_finder) => {
                debug!(
                    "Loaded {} modules from module path",
                    module_path_finder.find_all().len()
                );
                finder_chain.add(Box::new(module_path_finder));
            }
            Err(error) => {
                debug!("Failed to load module path: {error}");
            }
        }
    }

    /// Determines the root modules for resolution.
    pub(super) fn determine_root_modules(
        configuration: &Configuration,
        finder_chain: &ModuleFinderChain,
    ) -> Vec<String> {
        let mut root_modules: Vec<String> = Vec::new();

        // Always include java.base as it's required
        root_modules.push("java.base".to_string());

        // Add the main module if running in module mode (-m/--module)
        if let Some(main_module) = configuration.main_module()
            && !root_modules.contains(&main_module.name)
        {
            root_modules.push(main_module.name.clone());
        }

        // Include java.instrument whenever -javaagent or an executable JAR is configured
        // (even in -m modular mode, matching HotSpot's agent startup behavior).
        if (!configuration.java_agents().is_empty() || configuration.jar().is_some())
            && !root_modules.iter().any(|m| m == "java.instrument")
            && finder_chain.find("java.instrument").is_some()
        {
            root_modules.push("java.instrument".to_string());
        }

        // Add modules from --add-modules
        Self::add_modules_from_config(&mut root_modules, configuration, finder_chain);

        // For classpath applications (no -m/--module), always include JEP 261 default root
        // modules in addition to any --add-modules entries.
        Self::add_default_modules(&mut root_modules, configuration, finder_chain);

        root_modules
    }

    /// Adds modules from --add-modules configuration.
    fn add_modules_from_config(
        root_modules: &mut Vec<String>,
        configuration: &Configuration,
        finder_chain: &ModuleFinderChain,
    ) {
        for module in configuration.add_modules() {
            if module == "ALL-SYSTEM" {
                // JEP 261: ALL-SYSTEM resolves all system modules (from the runtime image).
                // Upgrade modules replace system modules, so include both.
                for reference in finder_chain.find_all() {
                    if !matches!(
                        reference.source(),
                        ModuleSource::System | ModuleSource::Upgrade
                    ) {
                        continue;
                    }
                    let name = reference.name().to_string();
                    if !root_modules.contains(&name) {
                        root_modules.push(name);
                    }
                }
            } else if module == "ALL-MODULE-PATH" {
                // JEP 261: ALL-MODULE-PATH resolves all observable modules on the module path,
                // including automatic modules.
                for reference in finder_chain.find_all() {
                    if !matches!(
                        reference.source(),
                        ModuleSource::ModulePath | ModuleSource::Automatic
                    ) {
                        continue;
                    }
                    let name = reference.name().to_string();
                    if !root_modules.contains(&name) {
                        root_modules.push(name);
                    }
                }
            } else if module == "ALL-DEFAULT" {
                // ALL-DEFAULT: add modules that export at least one unqualified package,
                // excluding incubator modules (consistent with add_default_modules)
                for reference in finder_chain.find_all() {
                    let name = reference.name().to_string();
                    if name.starts_with("jdk.incubator.") {
                        continue;
                    }
                    let has_unqualified_export = reference
                        .descriptor()
                        .exports
                        .iter()
                        .any(|e| e.targets.is_none());
                    if has_unqualified_export && !root_modules.contains(&name) {
                        root_modules.push(name);
                    }
                }
            } else if !root_modules.contains(module) {
                root_modules.push(module.clone());
            }
        }
    }

    /// Adds default system root modules for classpath applications (no `-m`/`--module`).
    ///
    /// Per JEP 261, classpath applications always resolve default root modules alongside any
    /// `--add-modules` entries, while modular (`-m`) applications only resolve their main module
    /// plus explicit `--add-modules` roots.
    fn add_default_modules(
        root_modules: &mut Vec<String>,
        configuration: &Configuration,
        finder_chain: &ModuleFinderChain,
    ) {
        if configuration.main_module().is_some() {
            return;
        }

        // JEP 261 default root modules for classpath applications:
        // All observable modules that export at least one package without qualification,
        // excluding incubator modules.
        for reference in finder_chain.find_all() {
            let name = reference.name().to_string();
            if root_modules.contains(&name) {
                continue;
            }
            // Incubator modules are not default root modules
            if name.starts_with("jdk.incubator.") {
                continue;
            }
            let desc = reference.descriptor();
            let has_unqualified_exports = desc.exports.iter().any(|e| e.targets.is_none());
            if has_unqualified_exports {
                root_modules.push(name);
            }
        }
    }

    /// Creates a fallback configuration with only command-line overrides.
    ///
    /// This is used when:
    /// - Java 8 or earlier (no module system)
    /// - No jimage file found
    /// - Module resolution fails
    fn create_fallback_configuration(configuration: &Configuration) -> ResolvedConfiguration {
        let add_exports: AHashMap<String, AHashMap<String, AHashSet<String>>> = configuration
            .add_exports()
            .iter()
            .fold(AHashMap::default(), |mut acc, export| {
                acc.entry(export.source.clone())
                    .or_default()
                    .entry(export.package.clone())
                    .or_default()
                    .insert(export.target.clone());
                acc
            });

        let add_opens: AHashMap<String, AHashMap<String, AHashSet<String>>> = configuration
            .add_opens()
            .iter()
            .fold(AHashMap::default(), |mut acc, opens| {
                acc.entry(opens.source.clone())
                    .or_default()
                    .entry(opens.package.clone())
                    .or_default()
                    .insert(opens.target.clone());
                acc
            });

        ResolvedConfiguration::new(
            std::collections::BTreeMap::new(),
            AHashMap::default(),
            add_exports,
            add_opens,
        )
    }
}
