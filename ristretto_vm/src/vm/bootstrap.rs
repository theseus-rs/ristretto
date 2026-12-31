use super::{CLASS_FILE_MAJOR_VERSION_OFFSET, VM};
use crate::Error::InternalError;
use crate::call_site_cache::CallSiteCache;
use crate::cds::ShareMode;
use crate::field_ref_cache::FieldRefCache;
use crate::flat_fast::AllocRefCache;
use crate::intrinsic_methods::MethodRegistry;
use crate::java_object::JavaObject;
use crate::jit::Compiler;
use crate::method_ref_cache::MethodRefCache;
use crate::module_system::ModuleSystem;
use crate::monitor::MonitorRegistry;
use crate::reference_cache::ReferenceCache;
use crate::string_pool::StringPool;
use crate::thread::Thread;
use crate::{Configuration, Result, startup_trace};
use portable_atomic::AtomicU64;
use ristretto_classfile::{
    JAVA_8, JAVA_9, JAVA_17, JAVA_21, JAVA_25, JAVA_PREVIEW_MINOR_VERSION, Version,
};
use ristretto_classloader::manifest::{
    ADD_EXPORTS, ADD_OPENS, BOOT_CLASS_PATH, CLASS_PATH, LAUNCHER_AGENT_CLASS, MAIN_CLASS,
};
use ristretto_classloader::{
    ClassLoader, ClassLoaderType, ClassPath, ClassPathEntry, Object, Value, runtime,
};
use ristretto_gc::GarbageCollector;
use ristretto_types::handles::{FileHandleManager, HandleManager, ThreadHandle};
use ristretto_types::{NativeMemory, ResourceManager, StringFactory};
use std::path::PathBuf;
use std::sync::atomic::AtomicI32;
use std::sync::{Arc, OnceLock};
use tokio::sync::RwLock;
use tracing::{debug, warn};

struct CdsPreload {
    pending_resolved: Option<(crate::cds::PendingResolvedConfig, PathBuf)>,
    prebuild_seed: Option<ristretto_classloader::CdsPrebuildSeed>,
    lambda_proxies:
        Vec<ristretto_intrinsics::java::lang::invoke::lambdaproxyclassarchive::ArchivedLambdaProxy>,
}

impl VM {
    /// Create a new VM
    ///
    /// # Errors
    ///
    /// if the configured class loader already belongs to another hierarchy or the VM cannot be
    /// created
    #[expect(
        clippy::too_many_lines,
        reason = "VM::new wires bootstrap loaders, module graph, GC, JIT, and subsystem state"
    )]
    pub async fn new(mut configuration: Configuration) -> Result<Arc<Self>> {
        let local_scheduler = crate::local_scheduler::LocalScheduler::new();
        let result = local_scheduler
            // Keep the bootstrap state off callers' future stacks on every target.
            .run(Box::pin(async move {
                let mut cds_preload = Self::try_preload_cds_before_bootstrap(&configuration)?;
                let (java_home, java_version, bootstrap_class_loader) =
                    Self::create_bootstrap_loader(&configuration).await?;
                startup_trace!("[vm] bootstrap class loader");
                if cds_preload.is_none() {
                    cds_preload =
                        Self::try_preload_cds_for_home(&configuration, &java_home, &java_version)?;
                }
                let (cds_pending_resolved, cds_lambda_proxies, cds_archive_active) =
                    if let Some(CdsPreload {
                        pending_resolved,
                        prebuild_seed,
                        lambda_proxies,
                    }) = cds_preload
                    {
                        let standard_boot_modules =
                            ModuleSystem::is_cacheable_classpath_app(&configuration)
                                && configuration.bootstrap_class_path().iter().next().is_none()
                                && configuration.java_agents().is_empty();
                        if let Some(seed) = prebuild_seed {
                            if standard_boot_modules {
                                bootstrap_class_loader.start_cds_prebuild(seed);
                            } else {
                                seed.spawn_classfile_workers();
                            }
                        }
                        let active = standard_boot_modules
                            && configuration.native_agents().is_empty()
                            && configuration.jdwp().is_none();
                        (
                            if standard_boot_modules {
                                pending_resolved
                            } else {
                                None
                            },
                            if active { lambda_proxies } else { Vec::new() },
                            active,
                        )
                    } else {
                        (None, Vec::new(), false)
                    };

                debug!(
                    "Java home: {java_home}; version: {java_version}",
                    java_home = java_home.to_string_lossy()
                );
                let java_major_version: u16 =
                    java_version.split('.').next().unwrap_or("0").parse()?;
                let java_class_file_version = Self::compute_class_file_version(
                    java_major_version,
                    configuration.preview_features(),
                )?;
                debug!("Class file version {java_class_file_version}");

                let (class_loader, main_class) =
                    Self::create_class_loader(&mut configuration, &bootstrap_class_loader).await?;
                startup_trace!("[vm] system class loader");

                let method_registry = Arc::new(MethodRegistry::with_custom_intrinsics(
                    &java_class_file_version,
                    configuration.custom_intrinsics(),
                )?);
                startup_trace!("[vm] method registry");

                let metrics = Arc::new(ristretto_types::VmMetrics::new());
                let compiler = Self::create_compiler(&configuration, metrics.clone()).map(Arc::new);
                #[cfg(feature = "execution-profile")]
                let execution_recorder = compiler.as_ref().map_or_else(
                    || Arc::new(crate::execution_profile::Recorder::default()),
                    |compiler| compiler.execution_recorder.clone(),
                );
                startup_trace!("[vm] jit compiler");

                let garbage_collector =
                    configuration
                        .garbage_collector()
                        .cloned()
                        .unwrap_or_else(|| {
                            let gc_config = ristretto_gc::ConfigurationBuilder::new()
                                .max_heap_bytes(configuration.max_heap_size())
                                .initial_heap_bytes(configuration.initial_heap_size())
                                .build();
                            GarbageCollector::with_config(gc_config)
                        });

                let module_system = ModuleSystem::new_with_cds(
                    &configuration,
                    &java_home,
                    java_major_version,
                    cds_pending_resolved,
                )
                .await?;
                startup_trace!("[vm] module system");

                let eager_module_config = if module_system.is_standard_system_only()
                    && !module_system.is_resolved_materialized()
                {
                    None
                } else {
                    Some(module_system.resolved_configuration_arc())
                };
                let mut current_class_loader = Some(class_loader.clone());
                while let Some(current) = current_class_loader {
                    if let Some(module_config) = &eager_module_config {
                        current.set_module_configuration(Some(module_config.clone()));
                    }
                    current.set_java_class_file_major(java_class_file_version.major());
                    current_class_loader = current.parent().await;
                }
                startup_trace!("[vm] class loader module config");

                let monitor_registry = Arc::new(MonitorRegistry::new());
                let weak_monitors = Arc::downgrade(&monitor_registry);
                garbage_collector.register_handle_reclaim_hook(Arc::new(move |object_id| {
                    if let Some(registry) = weak_monitors.upgrade() {
                        registry.remove(object_id);
                    }
                }));

                let resource_manager = ResourceManager::new();
                #[cfg(not(target_family = "wasm"))]
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    let _ = resource_manager.insert(handle);
                }
                #[cfg(target_os = "wasi")]
                {
                    let spawner_scheduler = local_scheduler;
                    let _ = resource_manager.insert(ristretto_types::WasiLocalSpawner::new(
                        move |future| spawner_scheduler.spawn_local(future),
                    ));
                }
                for entry in configuration.take_resources() {
                    resource_manager.insert_entry(entry);
                }
                let allow_foreign_host_access = configuration.allows_foreign_host_memory();
                let explicit_headless = configuration
                    .system_properties()
                    .get("java.awt.headless")
                    .is_some_and(|v| v.eq_ignore_ascii_case("true"));
                let display_backend = OnceLock::new();
                let auto_headful_display = if let Some(backend) = configuration.display_backend() {
                    let _ = display_backend.set(Some(backend));
                    false
                } else {
                    #[cfg(feature = "gui-core")]
                    {
                        !explicit_headless && ristretto_gui::has_default_headful_backend()
                    }
                    #[cfg(not(feature = "gui-core"))]
                    {
                        let _ = explicit_headless;
                        false
                    }
                };
                let sandbox_policy = configuration.sandbox_policy().clone();
                if sandbox_policy.is_sandboxed() {
                    sandbox_policy.allow_read_path(&java_home);
                    for entry in configuration.class_path().iter() {
                        let path = PathBuf::from(entry.name());
                        if path.exists() {
                            sandbox_policy.allow_read_path(path);
                        }
                    }
                    for entry in configuration.bootstrap_class_path().iter() {
                        let path = PathBuf::from(entry.name());
                        if path.exists() {
                            sandbox_policy.allow_read_path(path);
                        }
                    }
                }
                #[cfg(not(target_family = "wasm"))]
                let check_jni = configuration.check_jni();
                let vm = Arc::new_cyclic(|vm| Self {
                    vm: vm.clone(),
                    local_scheduler,
                    configuration,
                    root_class_loader: class_loader.clone(),
                    class_loader: Arc::new(RwLock::new(class_loader)),
                    garbage_collector,
                    main_class,
                    java_home,
                    java_version,
                    java_major_version,
                    string_factory: StringFactory::new(&java_class_file_version),
                    java_class_file_version,
                    method_registry,
                    compiler,
                    #[cfg(feature = "execution-profile")]
                    execution_recorder,
                    emergency_oom: OnceLock::new(),
                    hidden_class_counter: AtomicU64::new(1),
                    next_thread_id: AtomicU64::new(1),
                    next_nio_fd: AtomicI32::new(ristretto_types::FIRST_NIO_FD),
                    native_memory: NativeMemory::with_foreign_host_access(
                        allow_foreign_host_access,
                    ),
                    resource_manager,
                    display_backend,
                    auto_headful_display,
                    sandbox_policy,
                    metrics,
                    thread_handles: HandleManager::new(),
                    file_handles: FileHandleManager::default(),
                    #[cfg(not(target_family = "wasm"))]
                    socket_handles: HandleManager::new(),
                    member_handles: HandleManager::new(),
                    string_pool: Arc::new(StringPool::new()),
                    call_site_cache: CallSiteCache::new(),
                    resolved_constants: ReferenceCache::new(),
                    method_ref_cache: MethodRefCache::new(),
                    field_ref_cache: FieldRefCache::new(),
                    alloc_ref_cache: AllocRefCache::new(),
                    reg_vm_cache: Arc::new(crate::reg_vm::RegVmCache::new()),
                    object_array_type_id: std::sync::atomic::AtomicU32::new(0),
                    primitive_array_mirrors: std::array::from_fn(|_| OnceLock::new()),
                    fast_throw_exceptions: std::array::from_fn(|_| OnceLock::new()),
                    fast_throw_counts: std::array::from_fn(|_| {
                        std::sync::atomic::AtomicU32::new(0)
                    }),
                    #[cfg(any(
                        target_family = "wasm",
                        all(
                            any(target_endian = "little", target_arch = "powerpc64"),
                            target_pointer_width = "64",
                            not(any(
                                target_arch = "mips",
                                target_arch = "mips64",
                                target_os = "dragonfly",
                                target_os = "solaris"
                            ))
                        )
                    ))]
                    vector_type_ids: Box::default(),
                    vector_type_ids_gen: AtomicU64::new(0),
                    vector_type_ids_synced_gen: AtomicU64::new(0),
                    exit_state: OnceLock::new(),
                    class_registry: OnceLock::new(),
                    system_class: OnceLock::new(),
                    string_class: OnceLock::new(),
                    class_module_slot: OnceLock::new(),
                    array_supertypes: OnceLock::new(),
                    initializing: std::sync::atomic::AtomicBool::new(false),
                    monitor_registry,
                    jvmti: Arc::new(crate::jvmti::JvmtiManager::new()),
                    #[cfg(not(target_family = "wasm"))]
                    jni: crate::jni::JniRuntime::new(vm.clone(), java_major_version, check_jni),
                    module_system,
                    #[cfg(target_family = "wasm")]
                    _wasm_rt_guard: crate::fast_jit::wasm_rt::VmLifetimeGuard::enter(),
                });
                startup_trace!("[vm] vm allocation");
                vm.register_class_unloading_hook();

                #[cfg(not(target_family = "wasm"))]
                {
                    let weak_gc = Arc::downgrade(&vm.garbage_collector);
                    vm.native_memory
                        .set_unmap_barrier(Some(Arc::new(move || {
                            if let Some(gc) = weak_gc.upgrade() {
                                gc.execute_fence_handshake();
                            }
                        })));
                    let libs = ristretto_intrinsics::native_library::libraries(&*vm)?;
                    libs.set_jni_hook(vm.jni_runtime().library_hook(&libs));
                }

                let cds_state = ristretto_intrinsics::jdk::internal::misc::cds::CdsState::for_vm(&*vm)?;
                if vm.configuration.share_mode() == ShareMode::Dump && vm.is_standard_cds_dumpable() {
                    cds_state.set_dumping_archive(true);
                } else if cds_archive_active {
                    if !cds_lambda_proxies.is_empty() {
                        ristretto_intrinsics::java::lang::invoke::lambdaproxyclassarchive::LambdaProxyArchive::for_vm(&*vm)?
                            .seed_archived_proxies(cds_lambda_proxies);
                    }
                    cds_state.set_using_archive(true);
                }

                vm.initialize().await?;
                if vm.configuration.share_mode() == ShareMode::Dump
                    && vm.main_class.is_none()
                    && vm.configuration.jar().is_none()
                    && vm.configuration.main_module().is_none()
                {
                    if let Some(archive_path) = vm.configuration.class_data_archive() {
                        let _ = vm.dump_class_data_archive(archive_path).await?;
                    } else {
                        let _ = vm.dump_default_class_data_archive().await?;
                    }
                }
                Ok(vm)
            }))
            .await;
        if result.is_err() {
            local_scheduler.close();
        }
        result
    }

    /// Preloads a validated CDS archive before `Image::new` runs when `java_home` is known up front,
    /// avoiding `jimage::Image::package_modules()` scanning and launching parallel Section-2 module
    /// graph decoding immediately.
    fn try_preload_cds_before_bootstrap(
        configuration: &Configuration,
    ) -> Result<Option<CdsPreload>> {
        if !matches!(configuration.share_mode(), ShareMode::Auto | ShareMode::On) {
            return Ok(None);
        }
        let (java_home, java_version) = if let Some(home) = configuration.java_home() {
            let Some(version) = runtime::read_java_home_version(home) else {
                return Ok(None);
            };
            (home.clone(), version)
        } else if let Some(version) = configuration.java_version()
            && let Some(resolved) = runtime::resolve_cached_java_home(version)
        {
            resolved
        } else {
            return Ok(None);
        };
        Self::try_preload_cds_for_home(configuration, &java_home, &java_version)
    }

    fn try_preload_cds_for_home(
        configuration: &Configuration,
        java_home: &std::path::Path,
        java_version: &str,
    ) -> Result<Option<CdsPreload>> {
        let mode = configuration.share_mode();
        if !matches!(mode, ShareMode::Auto | ShareMode::On) {
            return Ok(None);
        }
        let jimage_path = java_home.join("lib").join("modules");
        if !jimage_path.is_file() {
            return if mode == ShareMode::On {
                Err(InternalError(format!(
                    "CDS requires modular jimage at {}",
                    jimage_path.display()
                )))
            } else {
                Ok(None)
            };
        }
        let archive_path: PathBuf = if let Some(explicit) = configuration.class_data_archive() {
            explicit.clone()
        } else {
            let default_path = crate::cds::JdkFingerprint::for_jimage(&jimage_path, java_version)
                .ok()
                .and_then(|fp| crate::cds::default_archive_path(java_home, &fp));
            match default_path {
                Some(path) if mode == ShareMode::On || path.is_file() => path,
                _ => {
                    return if mode == ShareMode::On {
                        Err(InternalError(
                            "CDS share mode is On but no archive path was configured".to_owned(),
                        ))
                    } else {
                        Ok(None)
                    };
                }
            }
        };
        // In `Auto` mode, avoid re-reading and re-checksumming the CDS file from disk when this
        // process has already seeded `IMAGE_CACHE` and the boot module graph from a CDS archive.
        if mode == ShareMode::Auto && ristretto_classloader::Image::has_cds_loaded(&jimage_path) {
            return Ok(
                crate::cds::cached_lambda_proxies(&archive_path).map(|lambda_proxies| CdsPreload {
                    pending_resolved: None,
                    prebuild_seed: None,
                    lambda_proxies,
                }),
            );
        }
        match crate::cds::load_archive_file(&archive_path, &jimage_path, java_version) {
            Ok(mut loaded) => {
                // Under `-Xshare:on`, eagerly validate Section 2 (`ResolvedConfiguration`) before
                // seeding `IMAGE_CACHE` so a corrupt Section 2 fails VM startup immediately rather
                // than silently falling back on later lazy JPMS materialization.
                if mode == ShareMode::On {
                    let resolved = loaded.resolved_config.resolve()?;
                    loaded.resolved_config = crate::cds::PendingResolvedConfig::Ready(resolved);
                }
                match ristretto_classloader::Image::seed_cds_archive_v5(
                    &jimage_path,
                    loaded.modules,
                    loaded.class_blob,
                    loaded.class_entries,
                ) {
                    Ok(seed) => {
                        debug!(
                            "Loaded Class Data Sharing archive from {}",
                            archive_path.display()
                        );
                        Ok(Some(CdsPreload {
                            pending_resolved: Some((loaded.resolved_config, jimage_path)),
                            prebuild_seed: Some(seed),
                            lambda_proxies: loaded.lambda_proxies,
                        }))
                    }
                    Err(error) => {
                        if mode == ShareMode::On {
                            return Err(error.into());
                        }
                        debug!("Failed to seed jimage cache from CDS archive: {error}");
                        Ok(None)
                    }
                }
            }
            Err(error) => {
                if mode == ShareMode::On {
                    return Err(error);
                }
                debug!(
                    "Falling back to standard cold startup (CDS archive {} unavailable: {error})",
                    archive_path.display()
                );
                Ok(None)
            }
        }
    }

    /// Creates the bootstrap class loader.
    async fn create_bootstrap_loader(
        configuration: &Configuration,
    ) -> Result<(PathBuf, String, Arc<ClassLoader>)> {
        let (java_home, java_version, bootstrap_class_loader) =
            if let Some(java_version) = configuration.java_version() {
                let (java_home, java_version, bootstrap_class_loader) =
                    runtime::version_class_loader(java_version).await?;
                (java_home, java_version, bootstrap_class_loader)
            } else if let Some(java_home) = configuration.java_home() {
                let (java_home, java_version, bootstrap_class_loader) =
                    runtime::home_class_loader(java_home).await?;
                (java_home, java_version, bootstrap_class_loader)
            } else {
                return Err(InternalError(
                    "Java version or Java home must be specified".to_string(),
                ));
            };
        let bootstrap_class_loader = runtime::prepend_bootstrap_class_path(
            &bootstrap_class_loader,
            configuration.bootstrap_class_path(),
        )
        .await?;
        Ok((java_home, java_version, bootstrap_class_loader))
    }

    /// Computes the class file version.
    fn compute_class_file_version(
        java_major_version: u16,
        preview_features: bool,
    ) -> Result<Version> {
        let class_file_minor_version = if preview_features {
            JAVA_PREVIEW_MINOR_VERSION
        } else {
            0
        };
        let version = Version::from(
            java_major_version + CLASS_FILE_MAJOR_VERSION_OFFSET,
            class_file_minor_version,
        )?;
        Ok(version)
    }

    /// Creates the class loader hierarchy.
    async fn create_class_loader(
        configuration: &mut Configuration,
        bootstrap_class_loader: &Arc<ClassLoader>,
    ) -> Result<(Arc<ClassLoader>, Option<String>)> {
        let mut class_path_entries: Vec<ClassPathEntry> =
            configuration.class_path().iter().cloned().collect();
        let mut module_cp_paths: Vec<PathBuf> = Vec::new();
        for module_dir in configuration.module_path() {
            if module_dir.is_file() || module_dir.join("module-info.class").is_file() {
                module_cp_paths.push(module_dir.clone());
            } else if module_dir.is_dir()
                && let Ok(read_dir) = std::fs::read_dir(module_dir)
            {
                let mut child_paths: Vec<PathBuf> = read_dir
                    .filter_map(|entry| entry.ok().map(|e| e.path()))
                    .filter(|p| {
                        p.is_dir()
                            || p.extension()
                                .is_some_and(|ext| ext.eq_ignore_ascii_case("jar"))
                    })
                    .collect();
                child_paths.sort();
                module_cp_paths.extend(child_paths);
            }
        }
        if !module_cp_paths.is_empty() {
            let module_cp = ClassPath::from(&module_cp_paths);
            class_path_entries.extend(module_cp.iter().cloned());
        }
        // Process -javaagent JARs early so their JARs (+ Class-Path) appear on java.class.path
        // and system_class_loader, and Boot-Class-Path entries appear on bootstrap_class_loader.
        let agents: Vec<_> = configuration.java_agents().to_vec();
        for agent in &agents {
            let jar_path = agent.jar_path();
            let entry = ClassPathEntry::new(jar_path);
            configuration.append_class_path_entry(entry.clone());
            class_path_entries.push(entry.clone());
            if let ClassPathEntry::Jar(jar) = &entry
                && let Ok(manifest) = jar.manifest().await
            {
                if let Some(boot_cp) = manifest.attribute(BOOT_CLASS_PATH) {
                    for rel in boot_cp.split_whitespace() {
                        let resolved = Self::resolve_jar_relative_path(jar_path, rel);
                        bootstrap_class_loader
                            .append_class_path_entry(ClassPathEntry::new(&resolved));
                    }
                }
                if let Some(cp_attr) = manifest.attribute(CLASS_PATH) {
                    for rel in cp_attr.split_whitespace() {
                        let resolved = Self::resolve_jar_relative_path(jar_path, rel);
                        let rel_entry = ClassPathEntry::new(&resolved);
                        configuration.append_class_path_entry(rel_entry.clone());
                        class_path_entries.push(rel_entry);
                    }
                }
            }
        }

        let class_path = ClassPath::new(class_path_entries);
        let system_class_loader = ClassLoader::new_builtin(ClassLoaderType::System, class_path);
        system_class_loader
            .set_parent(Some(bootstrap_class_loader.clone()))
            .await;
        let mut main_class_name = configuration
            .main_class()
            .cloned()
            .or_else(|| configuration.main_module_class().map(str::to_string));

        let class_loader = if let Some(jar) = configuration.jar() {
            let jar_path = jar.clone();
            configuration.append_class_path_entry(ClassPathEntry::new(&jar_path));
            let jar_class_path = ClassPath::from(&[&jar_path]);
            let jar_class_loader = ClassLoader::new("jar", jar_class_path);
            jar_class_loader
                .set_parent(Some(system_class_loader.clone()))
                .await;

            // Extract Main-Class, Add-Exports, and Add-Opens from the executable JAR manifest
            // per the JAR File Specification and JEP 261.
            let jar_main_class =
                Self::apply_jar_manifest_attributes(&jar_class_loader, configuration).await?;
            if main_class_name.is_none() {
                main_class_name = jar_main_class;
            }

            jar_class_loader
        } else {
            system_class_loader.clone()
        };

        debug!("classloader: {class_loader}");

        let main_class = main_class_name.map(|name| {
            debug!("main class: {name}");
            name
        });

        Ok((class_loader, main_class))
    }

    /// Resolves a manifest-relative path (from `Boot-Class-Path` or `Class-Path`) against `jar_path`.
    fn resolve_jar_relative_path(jar_path: &std::path::Path, relative: &str) -> PathBuf {
        let rel_path = std::path::Path::new(relative);
        if rel_path.is_absolute() {
            rel_path.to_path_buf()
        } else if let Some(parent) = jar_path.parent()
            && !parent.as_os_str().is_empty()
        {
            parent.join(rel_path)
        } else {
            rel_path.to_path_buf()
        }
    }

    /// Extracts `Main-Class`, `Add-Exports`, and `Add-Opens` from an executable JAR manifest.
    async fn apply_jar_manifest_attributes(
        class_loader: &Arc<ClassLoader>,
        configuration: &mut Configuration,
    ) -> Result<Option<String>> {
        let mut main_class = None;
        for class_path_entry in class_loader.class_path().iter() {
            if let ClassPathEntry::Jar(jar) = class_path_entry {
                let manifest = jar.manifest().await?;
                if main_class.is_none()
                    && let Some(jar_main_class) = manifest.attribute(MAIN_CLASS)
                {
                    main_class = Some(jar_main_class.to_string());
                }
                if let Some(exports) = manifest.attribute(ADD_EXPORTS) {
                    for entry in exports.split_whitespace() {
                        if let Some((module, package)) = entry.split_once('/')
                            && !module.is_empty()
                            && !package.is_empty()
                        {
                            configuration.push_add_export(crate::ModuleExport::new(
                                module,
                                package,
                                crate::ALL_UNNAMED,
                            ));
                        }
                    }
                }
                if let Some(opens) = manifest.attribute(ADD_OPENS) {
                    for entry in opens.split_whitespace() {
                        if let Some((module, package)) = entry.split_once('/')
                            && !module.is_empty()
                            && !package.is_empty()
                        {
                            configuration.push_add_opens(crate::ModuleOpens::new(
                                module,
                                package,
                                crate::ALL_UNNAMED,
                            ));
                        }
                    }
                }
            }
        }
        Ok(main_class)
    }

    /// Creates the JIT compiler.
    fn create_compiler(
        configuration: &Configuration,
        metrics: Arc<ristretto_types::VmMetrics>,
    ) -> Option<Compiler> {
        if configuration.interpreted() {
            return None;
        }
        #[cfg(target_family = "wasm")]
        {
            Compiler::with_metrics_and_wasm_host(
                configuration.batch_compilation(),
                configuration.interpreted(),
                metrics,
                configuration.wasm_jit_host(),
            )
        }
        #[cfg(not(target_family = "wasm"))]
        {
            let compiler = Compiler::with_metrics(
                configuration.batch_compilation(),
                configuration.interpreted(),
                metrics,
            );
            if compiler.is_some()
                && let Ok(handle) = tokio::runtime::Handle::try_current()
            {
                // The JIT relies on `tokio::task::block_in_place` to bridge native helper
                // callbacks back into async class loading; that requires a multi-thread runtime.
                // See `ristretto_vm::fast_jit::run_async_gc_safe`.
                if !matches!(
                    handle.runtime_flavor(),
                    tokio::runtime::RuntimeFlavor::MultiThread
                ) {
                    warn!("JIT requires a multi-thread tokio runtime; falling back to interpreter");
                    return None;
                }
            }
            compiler
        }
    }

    /// Initialize the VM
    ///
    /// # Errors
    ///
    /// if the VM cannot be initialized
    async fn initialize(&self) -> Result<()> {
        struct BootstrapJitGuard<'a>(&'a VM, Option<&'a Compiler>);
        impl Drop for BootstrapJitGuard<'_> {
            fn drop(&mut self) {
                self.0.set_initializing(false);
                if let Some(compiler) = self.1 {
                    compiler.set_bootstrapping(false);
                }
            }
        }
        self.set_initializing(true);
        if let Some(compiler) = &self.compiler {
            compiler.set_bootstrapping(true);
        }
        let bootstrap_jit_guard = BootstrapJitGuard(self, self.compiler.as_deref());

        self.garbage_collector.start_lazy();
        startup_trace!("[vm] garbage collector started");

        self.initialize_primordial_thread().await?;
        startup_trace!("[vm] primordial thread");

        let _ = self.class("java.lang.ref.Reference").await?;

        let _ = self.class("java.lang.reflect.AccessibleObject").await?;
        startup_trace!("[vm] accessible object initialized");

        if self.java_class_file_version <= JAVA_8 {
            self.invoke(
                "java.lang.System",
                "initializeSystemClass()V",
                &[] as &[Value],
            )
            .await?;
            startup_trace!("[vm] initialize system class");

            // Initialize the system class loader (`sun.misc.Launcher`) during Java 8 startup,
            // matching HotSpot's launcher sequence: sets the main thread's context ClassLoader
            // and processes `-Djava.security.manager` before user code runs.
            self.invoke(
                "java.lang.ClassLoader",
                "getSystemClassLoader()Ljava/lang/ClassLoader;",
                &[] as &[Value],
            )
            .await?;
            startup_trace!("[vm] init system class loader");
        } else {
            self.invoke("java.lang.System", "initPhase1()V", &[] as &[Value])
                .await?;
            startup_trace!("[vm] init phase 1");

            let phase2_result = self
                .invoke(
                    "java.lang.System",
                    "initPhase2(ZZ)I",
                    &[Value::Int(1), Value::Int(1)],
                )
                .await?;
            let Some(Value::Int(result)) = phase2_result else {
                return Err(InternalError(format!(
                    "System::initPhase2() call failed: {phase2_result:?}"
                )));
            };
            if result != 0 {
                return Err(InternalError(format!(
                    "System::initPhase2() call failed: {result}"
                )));
            }
            startup_trace!("[vm] init phase 2");

            self.invoke("java.lang.System", "initPhase3()V", &[] as &[Value])
                .await?;
            startup_trace!("[vm] init phase 3");

            if !self.configuration.module_path().is_empty() {
                self.bind_module_path_modules().await?;
                startup_trace!("[vm] bind module path modules");
            }

            if self.module_system.is_standard_system_only()
                || !self.module_system.resolved_configuration().is_empty()
            {
                self.register_boot_layer_with_loaders().await;
                startup_trace!("[vm] boot layer registered with loaders");
            }
        }

        // Only pre-allocate the emergency OutOfMemoryError when a finite heap or metaspace
        // ceiling is configured (via `-Xmx`, `-XX:MaxMetaspaceSize`, or a custom
        // `GarbageCollector` with `max_heap_bytes`). On unbounded heaps/metaspace, deferring OOM
        // instantiation avoids eagerly loading Throwable, Error, OutOfMemoryError, and
        // java.util.Collections (~62 KiB) on every cold startup; `exception.rs` allocates
        // OutOfMemoryError on demand if an OOM ever occurs.
        if self.configuration.max_heap_size() != usize::MAX
            || self.garbage_collector.max_heap_bytes() != usize::MAX
            || self.configuration.max_metaspace_size() != usize::MAX
        {
            self.initialize_finite_heap_oom_reserve().await?;
        }
        drop(bootstrap_jit_guard);

        self.initialize_java_agents().await?;
        self.initialize_jvmti_and_jdwp().await?;

        Ok(())
    }

    /// Pre-initializes reflection, stack-trace, security, and emergency `OutOfMemoryError` state
    /// on VMs with a finite heap or metaspace ceiling so OOM handlers cannot poison `<clinit>`
    /// mid-exhaustion.
    async fn initialize_finite_heap_oom_reserve(&self) -> Result<()> {
        for class_name in [
            "java.lang.ref.ReferenceQueue",
            "java.lang.ref.SoftReference",
            "java.lang.reflect.AccessibleObject",
            "java.lang.reflect.Method",
            "java.lang.Class$ReflectionData",
            "java.lang.Class$Atomic",
            "java.lang.StackTraceElement",
            "java.lang.StringBuilder",
            "java.lang.Runtime",
            "java.util.Collections$UnmodifiableSet",
            "java.security.CodeSource",
            "java.security.Permissions",
            "java.security.ProtectionDomain",
            "sun.net.util.URLUtil",
            "java.util.concurrent.ConcurrentHashMap$ReservationNode",
        ] {
            let _ = self.class(class_name).await?;
        }
        if self.java_class_file_version >= JAVA_9 {
            for class_name in [
                "java.lang.StackTraceElement$HashedModules",
                "java.security.SecureClassLoader$CodeSourceKey",
                "java.security.SecureClassLoader$1",
                "jdk.internal.reflect.Reflection",
                "jdk.internal.reflect.ReflectionFactory",
                "java.lang.StringLatin1",
                "jdk.internal.util.ArraysSupport",
            ] {
                let _ = self.class(class_name).await?;
            }
        }
        if self.java_class_file_version >= JAVA_25 {
            let _ = self.class("jdk.internal.util.DecimalDigits").await?;
        }
        let emergency = self
            .object(
                "java.lang.OutOfMemoryError",
                "Ljava/lang/String;",
                &["Java heap space"],
            )
            .await?;
        let _ = self.emergency_oom.set(emergency);
        Ok(())
    }

    /// Initializes configured native JVMTI agents (`-agentpath`/`-agentlib`) and the in-process
    /// JDWP debugger agent (`-agentlib:jdwp=...` / `-Xrunjdwp:...`) before user code runs.
    #[cfg_attr(
        target_family = "wasm",
        expect(
            clippy::unused_async,
            clippy::unused_async_trait_impl,
            reason = "JDWP agent startup awaits on non-wasm targets"
        )
    )]
    async fn initialize_jvmti_and_jdwp(&self) -> Result<()> {
        let has_native = !self.configuration.native_agents().is_empty();
        let has_jdwp = self.configuration.jdwp().is_some();

        if has_native || has_jdwp {
            let hooks = ristretto_types::JvmtiHookRegistry::for_vm(self)?;
            self.jvmti.attach_intrinsic_hooks(&hooks);
        }

        #[cfg(not(target_family = "wasm"))]
        if has_native {
            let Some(vm_arc) = self.vm.upgrade() else {
                return Err(InternalError("VM reference unavailable".to_owned()));
            };
            self.jvmti.set_phase(crate::jvmti::JvmtiPhase::OnLoad);
            for spec in self.configuration.native_agents() {
                let agent =
                    crate::jvmti::native_abi::LoadedNativeAgent::load(&vm_arc, &self.jvmti, spec)?;
                self.jvmti.register_native_agent(agent);
            }
            startup_trace!("[vm] native JVMTI agents initialized");
        }

        self.jvmti.set_phase(crate::jvmti::JvmtiPhase::Start);
        self.jvmti
            .fire_event(&crate::jvmti::JvmtiEventData::VmStart { thread_id: 1 });
        self.jvmti.set_phase(crate::jvmti::JvmtiPhase::Live);
        self.jvmti
            .fire_event(&crate::jvmti::JvmtiEventData::VmInit { thread_id: 1 });

        #[cfg(not(target_family = "wasm"))]
        if let Some(jdwp_options) = self.configuration.jdwp() {
            let Some(vm_arc) = self.vm.upgrade() else {
                return Err(InternalError("VM reference unavailable".to_owned()));
            };
            crate::jdwp::start_agent(vm_arc, jdwp_options.clone()).await?;
            startup_trace!("[vm] JDWP agent initialized");
        }

        Ok(())
    }

    /// Start all configured `-javaagent` agents (`premain`) and any executable JAR
    /// `Launcher-Agent-Class` (`agentmain`, Java 9+) before `main` runs.
    async fn initialize_java_agents(&self) -> Result<()> {
        let agents = self.configuration.java_agents();
        if !agents.is_empty() {
            let thread = self.primordial_thread().await?;
            for agent in agents {
                let jar_path = agent.jar_path().to_string_lossy();
                thread.load_agent(&jar_path, agent.options(), false).await?;
            }
            startup_trace!("[vm] java agents initialized");
        }

        if self.java_class_file_version >= JAVA_9
            && let Some(jar_path) = self.configuration.jar()
        {
            let entry = ClassPathEntry::new(jar_path);
            if let ClassPathEntry::Jar(jar) = &entry
                && let Ok(manifest) = jar.manifest().await
                && manifest
                    .attribute(LAUNCHER_AGENT_CLASS)
                    .is_some_and(|v| !v.trim().is_empty())
            {
                let thread = self.primordial_thread().await?;
                let jar_str = jar_path.to_string_lossy();
                thread.load_agent(&jar_str, None, true).await?;
                startup_trace!("[vm] launcher agent initialized");
            }
        }

        Ok(())
    }

    /// Register the boot layer with class loaders so `ServiceLoader` can discover providers.
    /// Must be called after `System.initPhase3()` when `ClassLoaders` is fully initialized.
    async fn register_boot_layer_with_loaders(&self) {
        let result: Result<()> = async {
            // Get the boot layer
            let boot_layer = self
                .invoke(
                    "java.lang.ModuleLayer",
                    "boot()Ljava/lang/ModuleLayer;",
                    &[] as &[Value],
                )
                .await?
                .unwrap_or_else(Value::null);
            if boot_layer.is_null() {
                warn!("Boot layer is null, skipping registration");
                return Ok(());
            }

            // Get boot, platform, and app class loaders
            let boot_loader = self
                .invoke(
                    "jdk.internal.loader.ClassLoaders",
                    "bootLoader()Ljdk/internal/loader/BuiltinClassLoader;",
                    &[] as &[Value],
                )
                .await?
                .unwrap_or_else(Value::null);
            let platform_loader = self
                .invoke(
                    "jdk.internal.loader.ClassLoaders",
                    "platformClassLoader()Ljava/lang/ClassLoader;",
                    &[] as &[Value],
                )
                .await?
                .unwrap_or_else(Value::null);
            let app_loader = self
                .invoke(
                    "jdk.internal.loader.ClassLoaders",
                    "appClassLoader()Ljava/lang/ClassLoader;",
                    &[] as &[Value],
                )
                .await?
                .unwrap_or_else(Value::null);

            debug!(
                "Registering boot layer with loaders: boot={}, platform={}, app={}",
                !boot_loader.is_null(),
                !platform_loader.is_null(),
                !app_loader.is_null()
            );

            // Run each sub-operation independently so one failure doesn't prevent the others
            self.bind_layer_to_loaders(&boot_layer, &boot_loader, &platform_loader, &app_loader)
                .await;
            startup_trace!("[vm] boot layer bound to loaders");

            if let Err(e) = self
                .register_services_catalog(&boot_layer, &boot_loader)
                .await
            {
                warn!("Failed to register services catalog: {e}");
            }
            startup_trace!("[vm] boot services catalog registered");

            Ok(())
        }
        .await;

        if let Err(e) = result {
            warn!("Failed to register boot layer with loaders: {e}");
        }
    }

    /// Bind the boot layer to each class loader so `ModuleLayer.layers(cl)` includes it.
    async fn bind_layer_to_loaders(
        &self,
        boot_layer: &Value,
        boot_loader: &Value,
        platform_loader: &Value,
        app_loader: &Value,
    ) {
        let Ok(thread) = self.primordial_thread().await else {
            return;
        };
        let Ok(layer_class) = thread.class("java.lang.ModuleLayer").await else {
            return;
        };
        let Ok(bind_method) =
            layer_class.try_get_method("bindToLoader", "(Ljava/lang/ClassLoader;)V")
        else {
            return;
        };
        // Note: bindToLoader is package-private in java.lang.ModuleLayer, but
        // direct execute bypasses Java access checks (intentional for bootstrap).
        for loader in [boot_loader, platform_loader, app_loader] {
            if !loader.is_null()
                && let Err(e) = thread
                    .execute(
                        &layer_class,
                        &bind_method,
                        &[boot_layer.clone(), loader.clone()],
                    )
                    .await
            {
                warn!("Failed to bind boot layer to loader: {e}");
            }
        }
    }

    /// Fast path: when no `--module-path` / automatic modules are in the boot layer,
    /// `ModuleBootstrap.boot()` already built the exact boot `ServicesCatalog` on
    /// `boot_layer.servicesCatalog`. Publishes it directly into `BootLoader`'s catalog slot
    /// instead of executing ~45 Java `ServicesCatalog.register(Module)` invocations.
    async fn try_publish_boot_layer_services_catalog(
        thread: &Arc<Thread>,
        boot_layer: &Value,
        boot_loader: &Value,
    ) -> Result<bool> {
        let Ok(layer_catalog) = boot_layer
            .as_object_ref()
            .and_then(|obj| obj.value("servicesCatalog"))
        else {
            return Ok(false);
        };
        if layer_catalog.is_null() {
            return Ok(false);
        }
        let Ok(catalog_class) = thread.class("jdk.internal.module.ServicesCatalog").await else {
            return Ok(false);
        };
        let Ok(get_or_null) = catalog_class.try_get_method(
            "getServicesCatalogOrNull",
            "(Ljava/lang/ClassLoader;)Ljdk/internal/module/ServicesCatalog;",
        ) else {
            return Ok(false);
        };
        let existing = thread
            .execute(
                &catalog_class,
                &get_or_null,
                std::slice::from_ref(boot_loader),
            )
            .await?
            .unwrap_or_else(Value::null);
        if existing.is_null() {
            if let Ok(put_catalog) = catalog_class.try_get_method(
                "putServicesCatalog",
                "(Ljava/lang/ClassLoader;Ljdk/internal/module/ServicesCatalog;)V",
            ) {
                thread
                    .execute(
                        &catalog_class,
                        &put_catalog,
                        &[boot_loader.clone(), layer_catalog],
                    )
                    .await?;
                return Ok(true);
            }
            return Ok(false);
        }
        if let Ok(layer_map) = layer_catalog
            .as_object_ref()
            .and_then(|obj| obj.value("map"))
            && !layer_map.is_null()
            && let Ok(mut existing_obj) = existing.as_object_mut()
            && existing_obj.set_value_unchecked("map", layer_map).is_ok()
        {
            return Ok(true);
        }
        Ok(false)
    }

    /// Register modules with the boot loader's `ServicesCatalog` so
    /// `BootLoader.getServicesCatalog()` returns providers.
    async fn register_services_catalog(
        &self,
        boot_layer: &Value,
        boot_loader: &Value,
    ) -> Result<()> {
        if boot_loader.is_null() {
            return Ok(());
        }

        let thread = self.primordial_thread().await?;
        let resolved_config = self.module_system.resolved_configuration();
        let has_module_path = resolved_config.modules().any(|rm| {
            matches!(
                rm.reference().source(),
                ristretto_classloader::module::ModuleSource::ModulePath
                    | ristretto_classloader::module::ModuleSource::Automatic
            )
        });
        if !has_module_path
            && Self::try_publish_boot_layer_services_catalog(&thread, boot_layer, boot_loader)
                .await?
        {
            return Ok(());
        }

        let boot_loader_class = thread.class("jdk.internal.loader.BootLoader").await?;
        let get_catalog = boot_loader_class.try_get_method(
            "getServicesCatalog",
            "()Ljdk/internal/module/ServicesCatalog;",
        )?;
        let boot_catalog = thread
            .execute(&boot_loader_class, &get_catalog, &[] as &[Value])
            .await?
            .unwrap_or_else(Value::null);

        if boot_catalog.is_null() {
            return Ok(());
        }

        let catalog_class = thread.class("jdk.internal.module.ServicesCatalog").await?;
        let register_method = catalog_class.try_get_method("register", "(Ljava/lang/Module;)V")?;

        let modules_with_provides: Vec<String> = resolved_config
            .modules()
            .filter(|rm| {
                !rm.descriptor().provides.is_empty()
                    && !matches!(
                        rm.reference().source(),
                        ristretto_classloader::module::ModuleSource::ModulePath
                            | ristretto_classloader::module::ModuleSource::Automatic
                    )
            })
            .map(|rm| rm.name().to_string())
            .collect();

        for module_name in &modules_with_provides {
            let module_val = if let Some(defined) = self.module_system.get_module(module_name)
                && let Some(obj) = defined.module_object
            {
                obj
            } else {
                let name_str: Value = module_name.as_str().to_object(&thread).await?;
                let module_opt = thread
                    .invoke(
                        "java.lang.ModuleLayer",
                        "findModule(Ljava/lang/String;)Ljava/util/Optional;",
                        &[boot_layer.clone(), name_str],
                    )
                    .await?
                    .unwrap_or_else(Value::null);
                if module_opt.is_null() {
                    Value::null()
                } else {
                    thread
                        .invoke(
                            "java.util.Optional",
                            "orElse(Ljava/lang/Object;)Ljava/lang/Object;",
                            &[module_opt, Value::Object(None)],
                        )
                        .await?
                        .unwrap_or_else(Value::null)
                }
            };

            if !module_val.is_null()
                && let Err(error) = thread
                    .execute(
                        &catalog_class,
                        &register_method,
                        &[boot_catalog.clone(), module_val],
                    )
                    .await
            {
                warn!("Failed to register services for module {module_name}: {error}");
            }
        }

        Ok(())
    }

    /// Associates resolved `--module-path` modules with the application class loader and registers
    /// them with `BuiltinClassLoader.loadModule()` so `Class.forName(Module, String)` and
    /// `ServiceLoader` can load classes from `--module-path` modules.
    #[expect(clippy::too_many_lines)]
    async fn bind_module_path_modules(&self) -> Result<()> {
        let Some(app_loader) = self
            .invoke(
                "java.lang.ClassLoader",
                "getSystemClassLoader()Ljava/lang/ClassLoader;",
                &[] as &[Value],
            )
            .await?
        else {
            return Ok(());
        };
        if app_loader.is_null() {
            return Ok(());
        }

        let resolved = self.module_system.resolved_configuration_arc();
        let mut module_path_names: Vec<String> = Vec::new();
        for rm in resolved.modules() {
            if !matches!(
                rm.reference().source(),
                ristretto_classloader::module::ModuleSource::ModulePath
                    | ristretto_classloader::module::ModuleSource::Automatic
            ) {
                continue;
            }
            let Some(defined) = self.module_system.get_module(rm.name()) else {
                continue;
            };
            let Some(module_value) = defined.module_object else {
                continue;
            };
            {
                let mut module_obj = module_value.as_object_mut()?;
                module_obj.set_value_unchecked("loader", app_loader.clone())?;
            }
            module_path_names.push(rm.name().to_string());
        }

        // Register module references with BuiltinClassLoader so Class.forName(Module, String)
        // and ServiceLoader can load classes from --module-path modules.
        if !module_path_names.is_empty() {
            let thread = self.primordial_thread().await?;
            let string_array_class = self.class("[Ljava/lang/String;").await?;
            let empty_strings = Value::try_new_object_async(
                &self.garbage_collector,
                ristretto_classloader::Reference::try_from((
                    string_array_class,
                    Vec::<Value>::new(),
                ))?,
            )
            .await?;
            let mut java_paths: Vec<Value> =
                Vec::with_capacity(self.configuration.module_path().len());
            for path in self.configuration.module_path() {
                let path_str = path.to_string_lossy().into_owned();
                let path_str_val =
                    ristretto_types::JavaObject::to_object(&path_str, &*thread).await?;
                if let Some(java_path) = self
                    .invoke(
                        "java.nio.file.Paths",
                        "get(Ljava/lang/String;[Ljava/lang/String;)Ljava/nio/file/Path;",
                        &[path_str_val, empty_strings.clone()],
                    )
                    .await?
                {
                    java_paths.push(java_path);
                }
            }
            let path_array_class = self.class("[Ljava/nio/file/Path;").await?;
            let paths_array = Value::try_new_object_async(
                &self.garbage_collector,
                ristretto_classloader::Reference::try_from((path_array_class, java_paths))?,
            )
            .await?;
            if let Some(finder) = self
                .invoke(
                    "java.lang.module.ModuleFinder",
                    "of([Ljava/nio/file/Path;)Ljava/lang/module/ModuleFinder;",
                    &[paths_array],
                )
                .await?
                && !finder.is_null()
            {
                let finder_class_name = finder.as_object_ref()?.class().name().to_string();
                for name in &module_path_names {
                    let name_val = ristretto_types::JavaObject::to_object(name, &*thread).await?;
                    if let Some(opt_ref) = self
                        .invoke(
                            &finder_class_name,
                            "find(Ljava/lang/String;)Ljava/util/Optional;",
                            &[finder.clone(), name_val],
                        )
                        .await?
                        && let Some(mref) = self
                            .invoke(
                                "java.util.Optional",
                                "orElse(Ljava/lang/Object;)Ljava/lang/Object;",
                                &[opt_ref, Value::Object(None)],
                            )
                            .await?
                        && !mref.is_null()
                    {
                        self.invoke(
                            "jdk.internal.loader.BuiltinClassLoader",
                            "loadModule(Ljava/lang/module/ModuleReference;)V",
                            &[app_loader.clone(), mref],
                        )
                        .await?;
                    }
                }
            }
        }

        Ok(())
    }

    /// Creates the primordial `system` and `main` `ThreadGroup` hierarchy.
    async fn create_primordial_thread_group(
        &self,
        thread: &Arc<Thread>,
        main_name: &Value,
    ) -> Result<Value> {
        if self.java_class_file_version() >= &JAVA_21 {
            // Directly populate JDK 21+ `system` and `main` ThreadGroup instances without
            // running 5 Java constructor / synchronizedAddStrong bytecode methods on every start.
            let tg_class = thread.class("java.lang.ThreadGroup").await?;
            let tg_arr_class = thread.class("[Ljava/lang/ThreadGroup;").await?;
            let sys_name: Value = "system".to_object(thread).await?;

            let mut sys_obj =
                Object::new_in_async(&self.garbage_collector, Arc::clone(&tg_class)).await?;
            sys_obj.set_value_unchecked("parent", Value::Object(None))?;
            sys_obj.set_value_unchecked("name", sys_name)?;
            sys_obj.set_value_unchecked("maxPriority", Value::Int(10))?;
            let system_group =
                Value::try_from_object_async(&self.garbage_collector, sys_obj).await?;

            let mut main_obj = Object::new_in_async(&self.garbage_collector, tg_class).await?;
            main_obj.set_value_unchecked("parent", system_group.clone())?;
            main_obj.set_value_unchecked("name", main_name.clone())?;
            main_obj.set_value_unchecked("maxPriority", Value::Int(10))?;
            let main_group =
                Value::try_from_object_async(&self.garbage_collector, main_obj).await?;

            let groups_arr = Value::try_new_object_async(
                &self.garbage_collector,
                ristretto_classloader::Reference::try_from((
                    tg_arr_class,
                    vec![
                        main_group.clone(),
                        Value::Object(None),
                        Value::Object(None),
                        Value::Object(None),
                    ],
                ))?,
            )
            .await?;
            {
                let mut sys_mut = system_group.as_object_mut()?;
                sys_mut.set_value_unchecked("groups", groups_arr)?;
                sys_mut.set_value_unchecked("ngroups", Value::Int(1))?;
            }
            return Ok(main_group);
        }

        // Create the system thread group (no-arg constructor creates system group)
        let system_group = thread
            .object("java.lang.ThreadGroup", "", &[] as &[Value])
            .await?;
        // Create the main thread group with system as parent, matching JVM behavior
        thread
            .object(
                "java.lang.ThreadGroup",
                "Ljava/lang/ThreadGroup;Ljava/lang/String;",
                &[system_group, main_name.clone()],
            )
            .await
    }

    /// Initialize the primordial thread.
    ///
    /// # Errors
    ///
    /// if the primordial thread cannot be initialized
    async fn initialize_primordial_thread(&self) -> Result<()> {
        let thread_id = self.next_thread_id()?;
        let thread = Thread::new(&self.vm, thread_id);
        let thread_id = i64::try_from(thread.id())?;
        let java_version = self.java_class_file_version();
        let main_name: Value = "main".to_object(&thread).await?;
        let thread_group = self
            .create_primordial_thread_group(&thread, &main_name)
            .await?;

        let thread_class = thread.class("java.lang.Thread").await?;
        if java_version <= &JAVA_17 {
            let _ = thread_class.set_static_value("threadSeqNumber", Value::Long(thread_id));
        }
        let mut new_thread = Object::new_in_async(&self.garbage_collector, thread_class).await?;
        new_thread.set_value("eetop", Value::Long(thread_id))?;
        new_thread.set_value("tid", Value::Long(thread_id))?;
        thread.set_name("main").await;
        new_thread.set_value("name", main_name)?;

        // The internal structure of Thread changed in Java 19
        if java_version <= &JAVA_17 {
            new_thread.set_value("daemon", Value::Int(0))?;
            new_thread.set_value("group", thread_group)?;
            new_thread.set_value("priority", Value::Int(5))?;
            new_thread.set_value("stackSize", Value::Long(0))?;
            new_thread.set_value("threadStatus", Value::Int(4))?; // Runnable
        } else {
            let field_holder_class = thread.class("java.lang.Thread$FieldHolder").await?;
            let mut field_holder =
                Object::new_in_async(&self.garbage_collector, field_holder_class).await?;
            field_holder.set_value("daemon", Value::Int(0))?;
            field_holder.set_value("group", thread_group)?;
            field_holder.set_value("priority", Value::Int(5))?;
            field_holder.set_value("stackSize", Value::Long(0))?;
            field_holder.set_value("threadStatus", Value::Int(4))?; // Runnable
            let field_holder =
                Value::try_from_object_async(&self.garbage_collector, field_holder).await?;

            new_thread.set_value("holder", field_holder)?;
            new_thread.set_value("interrupted", Value::Int(0))?;
        }
        // Thread's constructor normally creates the monitor used by NIO's blockedOn().
        let lock_field = if java_version <= &JAVA_17 {
            "blockerLock"
        } else {
            "interruptLock"
        };
        let monitor = Object::new_in_async(
            &self.garbage_collector,
            thread.class("java.lang.Object").await?,
        )
        .await?;
        new_thread.set_value(
            lock_field,
            Value::try_from_object_async(&self.garbage_collector, monitor).await?,
        )?;

        thread
            .set_java_object(
                Value::try_from_object_async(&self.garbage_collector, new_thread).await?,
            )
            .await;
        #[cfg(not(target_family = "wasm"))]
        self.jni_runtime().set_primordial_thread(&thread);
        self.thread_handles
            .insert(thread.id(), ThreadHandle::from(thread))
            .await?;

        Ok(())
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod cds_bootstrap_tests {
    use super::*;
    use crate::ConfigurationBuilder;

    #[test]
    fn read_java_home_version_from_version_txt_and_release() -> Result<()> {
        let dir = tempfile::tempdir()?;
        assert_eq!(runtime::read_java_home_version(dir.path()), None);

        let release = dir.path().join("release");
        std::fs::write(&release, "IMPLEMENTOR=\"Test\"\nJAVA_VERSION=\"25.0.5\"\n")?;
        assert_eq!(
            runtime::read_java_home_version(dir.path()).as_deref(),
            Some("25.0.5")
        );

        let version_txt = dir.path().join("version.txt");
        std::fs::write(&version_txt, "25.0.5.1.2\n")?;
        assert_eq!(
            runtime::read_java_home_version(dir.path()).as_deref(),
            Some("25.0.5.1.2")
        );
        Ok(())
    }

    #[test]
    fn try_preload_cds_handles_off_missing_path_and_missing_jimage() -> Result<()> {
        let dir = tempfile::tempdir()?;

        let off_cfg = ConfigurationBuilder::new().build()?;
        assert!(VM::try_preload_cds_before_bootstrap(&off_cfg)?.is_none());
        assert!(VM::try_preload_cds_for_home(&off_cfg, dir.path(), "25")?.is_none());

        let on_no_path = ConfigurationBuilder::new()
            .share_mode(ShareMode::On)
            .build()?;
        assert!(VM::try_preload_cds_for_home(&on_no_path, dir.path(), "25").is_err());

        let auto_no_path = ConfigurationBuilder::new()
            .share_mode(ShareMode::Auto)
            .build()?;
        assert!(VM::try_preload_cds_for_home(&auto_no_path, dir.path(), "25")?.is_none());

        let archive = dir.path().join("app.rcds");
        let on_no_jimage = ConfigurationBuilder::new()
            .java_home(dir.path().to_path_buf())
            .class_data_archive(archive.clone())
            .share_mode(ShareMode::On)
            .build()?;
        assert!(VM::try_preload_cds_for_home(&on_no_jimage, dir.path(), "25").is_err());

        let auto_no_jimage = ConfigurationBuilder::new()
            .java_home(dir.path().to_path_buf())
            .class_data_archive(archive)
            .share_mode(ShareMode::Auto)
            .build()?;
        assert!(VM::try_preload_cds_for_home(&auto_no_jimage, dir.path(), "25")?.is_none());
        Ok(())
    }

    #[test]
    fn resolve_jar_relative_path_and_class_file_version_helpers() -> Result<()> {
        let abs = std::env::temp_dir().join("abs_dep.jar");
        let abs_str = abs.to_string_lossy().into_owned();
        assert_eq!(
            VM::resolve_jar_relative_path(std::path::Path::new("/opt/app/main.jar"), &abs_str),
            abs
        );
        assert_eq!(
            VM::resolve_jar_relative_path(std::path::Path::new("/opt/app/main.jar"), "lib/dep.jar"),
            PathBuf::from("/opt/app/lib/dep.jar")
        );
        assert_eq!(
            VM::resolve_jar_relative_path(std::path::Path::new("main.jar"), "dep.jar"),
            PathBuf::from("dep.jar")
        );

        let v25 = VM::compute_class_file_version(25, false)?;
        assert_eq!(v25.major(), 69);
        assert_eq!(v25.minor(), 0);
        let v25_preview = VM::compute_class_file_version(25, true)?;
        assert_eq!(v25_preview.major(), 69);
        assert_eq!(v25_preview.minor(), JAVA_PREVIEW_MINOR_VERSION);
        Ok(())
    }
}
