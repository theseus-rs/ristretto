use super::{LazyResolvedConfig, LazyResolvedSource, ModuleSystem};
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

type ResolvedConfigurationCell = OnceLock<Arc<ResolvedConfiguration>>;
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

/// Synchronously materializes a standard system-only classpath [`ResolvedConfiguration`] on first
/// access, reusing the process-wide `jimage` cache when another VM already resolved it.
pub(super) fn materialize_lazy_configuration(
    source: &LazyResolvedSource,
) -> Arc<ResolvedConfiguration> {
    let jimage_path = match source {
        LazyResolvedSource::Cds { jimage_path, .. }
        | LazyResolvedSource::JImage { jimage_path, .. } => jimage_path.as_path(),
    };
    let cell = resolved_configuration_cell(jimage_path);
    Arc::clone(cell.get_or_init(|| {
        let include_instrument = match source {
            LazyResolvedSource::Cds {
                pending,
                include_instrument,
                ..
            } => {
                match pending.resolve() {
                    Ok(resolved) => {
                        ristretto_classloader::module::seed_shared_resolved_configuration(
                            jimage_path,
                            Arc::clone(&resolved),
                        );
                        return resolved;
                    }
                    Err(error) => {
                        debug!(
                            "Falling back to standard module resolution after lazy CDS decode error: {error}"
                        );
                        *include_instrument
                    }
                }
            }
            LazyResolvedSource::JImage {
                include_instrument, ..
            } => *include_instrument,
        };
        let resolved =
            Arc::new(resolve_standard_system_sync(jimage_path, include_instrument));
        ristretto_classloader::module::seed_shared_resolved_configuration(
            jimage_path,
            Arc::clone(&resolved),
        );
        resolved
    }))
}

/// Synchronously resolves the default system module graph from `jimage_path`.
fn resolve_standard_system_sync(
    jimage_path: &Path,
    include_instrument: bool,
) -> ResolvedConfiguration {
    let Ok(system_finder) = SystemModuleFinder::new_sync(jimage_path) else {
        debug!(
            "Failed to load system modules from {}",
            jimage_path.display()
        );
        return ResolvedConfiguration::empty();
    };
    let mut finder_chain = ModuleFinderChain::new();
    finder_chain.add(Box::new(system_finder));
    if finder_chain.find("java.base").is_none() {
        return ResolvedConfiguration::empty();
    }
    let mut root_modules = Vec::new();
    root_modules.push("java.base".to_string());
    if include_instrument && finder_chain.find("java.instrument").is_some() {
        root_modules.push("java.instrument".to_string());
    }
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
    match Resolver::new().resolve(&root_modules, &finder_chain) {
        Ok(config) => config,
        Err(error) => {
            debug!("Lazy system module resolution failed: {error}");
            ResolvedConfiguration::empty()
        }
    }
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
        Self::new_with_cds(configuration, java_home, java_major_version, None).await
    }

    /// Creates a new module system, reusing a pre-resolved boot [`ResolvedConfiguration`] loaded
    /// from a validated Class Data Sharing archive when applicable.
    ///
    /// # Errors
    ///
    /// Returns an error if module resolution fails.
    pub(crate) async fn new_with_cds(
        configuration: &Configuration,
        java_home: &Path,
        java_major_version: u16,
        cds_pending: Option<(crate::cds::PendingResolvedConfig, PathBuf)>,
    ) -> Result<Self> {
        let mut module_system = Self::empty();

        // Build the resolver with command line overrides
        let resolver = Self::build_resolver(configuration, &module_system);

        // For Java 8 and earlier, there's no module system; use configuration with overrides only
        if java_major_version <= JAVA_8.java() {
            debug!("Java 8 or earlier; module system disabled");
            module_system.resolved_configuration = LazyResolvedConfig::eager(
                Arc::new(Self::create_fallback_configuration(configuration)),
                false,
            );
            return Ok(module_system);
        }

        // A classpath VM has the same immutable boot module graph as every other classpath VM
        // using this runtime image. Defer full module graph resolution / CDS Section-2 decoding
        // until first JPMS query (or reuse the process-wide cache if already materialized).
        if Self::is_cacheable_classpath_app(configuration) {
            let jimage_path = java_home.join("lib").join("modules");
            if jimage_path.exists() {
                let cell = resolved_configuration_cell(&jimage_path);
                if let Some(existing) = cell.get() {
                    module_system.resolved_configuration =
                        LazyResolvedConfig::eager(Arc::clone(existing), true);
                    return Ok(module_system);
                }
                let include_instrument =
                    !configuration.java_agents().is_empty() || configuration.jar().is_some();
                let source = match cds_pending {
                    Some((pending, cds_jimage_path)) => LazyResolvedSource::Cds {
                        jimage_path: cds_jimage_path,
                        pending,
                        include_instrument,
                    },
                    None => LazyResolvedSource::JImage {
                        jimage_path,
                        include_instrument,
                    },
                };
                module_system.resolved_configuration = LazyResolvedConfig::lazy(source);
                return Ok(module_system);
            }
            let cell = resolved_configuration_cell(&jimage_path);
            let fallback = Arc::clone(
                cell.get_or_init(|| Arc::new(Self::create_fallback_configuration(configuration))),
            );
            module_system.resolved_configuration = LazyResolvedConfig::eager(fallback, false);
            return Ok(module_system);
        }

        module_system.resolved_configuration = LazyResolvedConfig::eager(
            Arc::new(Self::resolve_configuration(configuration, java_home, &resolver).await),
            false,
        );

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
    pub(crate) fn is_cacheable_classpath_app(configuration: &Configuration) -> bool {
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

        match ModulePathFinder::from_upgrade_path(&upgrade_paths).await {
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

        // JEP 261 distinguishes roots in the runtime image and its upgrade path from
        // application modules that become roots only when requested.
        let mut all_default = configuration.main_module().is_none();
        let mut all_system = false;
        let mut all_module_path = false;
        for module in configuration.add_modules() {
            match module.as_str() {
                "ALL-DEFAULT" => all_default = true,
                "ALL-SYSTEM" => all_system = true,
                "ALL-MODULE-PATH" => all_module_path = true,
                _ if !root_modules.contains(module) => root_modules.push(module.clone()),
                _ => {}
            }
        }
        for reference in finder_chain.find_all() {
            let include = match reference.source() {
                ModuleSource::System | ModuleSource::Upgrade => {
                    all_system
                        || (all_default
                            && !reference.name().starts_with("jdk.incubator.")
                            && reference
                                .descriptor()
                                .exports
                                .iter()
                                .any(|e| e.targets.is_none()))
                }
                ModuleSource::ModulePath | ModuleSource::Automatic => all_module_path,
                ModuleSource::Synthetic => false,
            };
            if include {
                let name = reference.name().to_string();
                if !root_modules.contains(&name) {
                    root_modules.push(name);
                }
            }
        }
        root_modules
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
