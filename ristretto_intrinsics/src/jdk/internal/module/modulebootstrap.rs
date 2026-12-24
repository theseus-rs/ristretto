use ristretto_classfile::JAVA_17;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classfile::attributes::RequiresFlags;
use ristretto_classloader::module::{
    Exports, ModuleDescriptor, ModuleSource, Opens, Provides, Requires, ResolvedConfiguration,
    ResolvedModule,
};
use ristretto_classloader::{Class, Object, Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::module_access::ModuleAccess;
use ristretto_types::{DefinedModule, Thread, VM};
use ristretto_types::{Parameters, Result};
use std::collections::HashMap;
use std::sync::Arc;
use tracing::{debug, warn};

/// Boots the module system and returns the boot layer.
///
/// This method initializes the Java Platform Module System (JPMS) and creates the boot layer
/// containing the system modules (java.base, etc.) and any application modules specified
/// on the command line.
///
/// The boot layer is created by:
/// 1. Reading the resolved module configuration from the VM's module system
/// 2. Creating Java `ModuleDescriptor` objects directly (bypassing Builder API for speed)
/// 3. Creating java.lang.Module objects for each module
/// 4. Building a `ModuleLayer` with all modules, Configuration, and parent layers
/// 5. Registering all modules and their read/export/open edges with the VM
#[intrinsic_method(
    "jdk/internal/module/ModuleBootstrap.boot()Ljava/lang/ModuleLayer;",
    Any
)]
pub async fn boot<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let module_system = vm.module_system();
    let resolved_config = module_system.resolved_configuration_arc();

    if resolved_config.is_empty() {
        debug!("No resolved modules; creating empty boot layer");
        return create_empty_layer(&thread).await;
    }

    debug!("Creating boot layer with {} modules", resolved_config.len());

    let layer = create_populated_layer(&thread, &resolved_config).await?;
    Ok(Some(layer))
}

/// Creates a fully populated boot layer with all resolved modules.
///
/// Uses direct object construction (`Object::new` + `set_value_unchecked`) instead of the
/// Java Builder API to avoid bootstrap circularity and improve performance.
async fn create_populated_layer<T: Thread + 'static>(
    thread: &Arc<T>,
    resolved_config: &ResolvedConfiguration,
) -> Result<Value> {
    let vm = thread.vm()?;
    let gc = vm.garbage_collector();

    // Pre-load classes needed for direct construction
    let descriptor_class = thread.class("java/lang/module/ModuleDescriptor").await?;
    let requires_class = thread
        .class("java/lang/module/ModuleDescriptor$Requires")
        .await?;
    let exports_class = thread
        .class("java/lang/module/ModuleDescriptor$Exports")
        .await?;
    let opens_class = thread
        .class("java/lang/module/ModuleDescriptor$Opens")
        .await?;
    let provides_class = thread
        .class("java/lang/module/ModuleDescriptor$Provides")
        .await?;

    // Create shared immutable empty set via Collections.emptySet() for reuse.
    // Using an immutable set (instead of a mutable HashSet) ensures that if any Java
    // code attempts to mutate it, it will get an UnsupportedOperationException rather
    // than silently corrupting all ModuleDescriptor objects that share the reference.
    let empty_set = thread
        .invoke(
            "java.util.Collections",
            "emptySet()Ljava/util/Set;",
            &[] as &[Value],
        )
        .await?
        .unwrap_or_else(Value::null);

    // Create Java ModuleDescriptor objects via direct field construction
    let mut java_descriptors: HashMap<String, Value> = HashMap::new();
    let mut version_cache: HashMap<String, Value> = HashMap::new();
    for rm in resolved_config.modules() {
        let desc = rm.descriptor();
        let java_desc = create_module_descriptor_direct(
            thread,
            desc,
            rm.reference().is_automatic(),
            &descriptor_class,
            &requires_class,
            &exports_class,
            &opens_class,
            &provides_class,
            &empty_set,
            &mut version_cache,
        )
        .await?;
        java_descriptors.insert(desc.name.clone(), java_desc);
    }

    debug!("Created {} module descriptors", java_descriptors.len());

    // Create the ModuleLayer shell (fields set later to break circular ref)
    let layer_class = thread.class("java/lang/ModuleLayer").await?;
    let layer_object =
        Object::new_in_async(thread.vm()?.garbage_collector(), layer_class.clone()).await?;
    let layer_value = Value::try_from_object_async(gc, layer_object).await?;

    // Create Module objects and register with the VM
    let module_class = thread.class("java/lang/Module").await?;
    let (name_to_module, module_map) = create_module_objects(
        thread,
        resolved_config,
        &module_class,
        &java_descriptors,
        &layer_value,
    )
    .await?;
    debug!("Created {} module objects", module_map.len());

    // Immediately re-point early-bootstrap Class mirrors (primitives and boot classes loaded
    // before ModuleBootstrap.boot()) to the canonical boot Module instances before running
    // Java code in `populate_module_edges` or `create_configuration_object` (for example,
    // `Paths.get` / `ModuleFinder.of` for `--module-path` modules, which triggers enum
    // reflection checks via `AccessibleObject.checkCanSetAccessible`).
    update_primitive_class_modules(thread, &module_map).await;
    update_loaded_class_modules(thread, &module_map).await;

    // Populate reads, exportedPackages, and openPackages on Module objects
    populate_module_edges(thread, resolved_config, &module_class, &module_map).await?;
    debug!("Populated module edges");

    // Create Configuration and set ModuleLayer fields
    let config_value =
        create_configuration_object(thread, resolved_config, &java_descriptors).await?;
    debug!("Created module configuration");
    set_layer_fields(
        thread,
        &layer_value,
        &config_value,
        &name_to_module,
        &module_map,
    )
    .await?;

    // Register ServicesCatalog for ServiceLoader support
    register_services_catalog_on_layer(thread, resolved_config, &module_map, &layer_value).await;

    apply_enable_native_access(thread, resolved_config, &module_class, &module_map);
    apply_jdk11_illegal_access(thread, resolved_config, &layer_value).await;

    debug!("Boot layer created with {} modules", resolved_config.len());

    Ok(layer_value)
}

/// Applies JEP 261 `--illegal-access` (default `permit`) on Java 11 through 15 so unnamed-module
/// reflective access to JDK 8 system packages matches `OpenJDK` 11's `ModuleBootstrap.addIllegalAccess`.
async fn apply_jdk11_illegal_access<T: Thread + 'static>(
    thread: &Arc<T>,
    resolved_config: &ResolvedConfiguration,
    layer_value: &Value,
) {
    let Ok(vm) = thread.vm() else {
        return;
    };
    // JEP 396/403 switched the default to deny in JDK 16 and removed --illegal-access in JDK 17.
    if vm.java_major_version() >= JAVA_17.java() {
        return;
    }
    let Ok(Some(system_modules)) = thread
        .invoke(
            "jdk.internal.module.SystemModulesMap",
            "allSystemModules()Ljdk/internal/module/SystemModules;",
            &[] as &[Value],
        )
        .await
    else {
        return;
    };
    if system_modules.is_null() {
        return;
    }
    let extra_exports_or_opens =
        !resolved_config.add_exports().is_empty() || !resolved_config.add_opens().is_empty();
    let Ok(bootstrap_class) = thread.class("jdk/internal/module/ModuleBootstrap").await else {
        return;
    };
    let Some(add_illegal_access) = bootstrap_class.method(
        "addIllegalAccess",
        "(Ljava/lang/module/ModuleFinder;Ljdk/internal/module/SystemModules;Ljava/lang/ModuleLayer;Z)V",
    ) else {
        return;
    };
    if let Err(error) = thread
        .execute(
            &bootstrap_class,
            &add_illegal_access,
            &[
                Value::Object(None),
                system_modules,
                layer_value.clone(),
                Value::from(extra_exports_or_opens),
            ],
        )
        .await
    {
        debug!("ModuleBootstrap.addIllegalAccess skipped: {error}");
    }
}

/// `OpenJDK` 24/25 `jdk.internal.module.ModuleLoaderMap.nativeAccessModules()` allowlist.
fn is_default_native_access_system_module(name: &str, java_major: u16) -> bool {
    if java_major < 24 {
        // On JDK 17-23, `java.base` and the incubating FFM module `jdk.incubator.foreign`
        // perform restricted native operations during internal initialization.
        return matches!(name, "java.base" | "jdk.incubator.foreign");
    }
    matches!(
        name,
        "java.base"
            | "java.desktop"
            | "java.instrument"
            | "java.management"
            | "java.prefs"
            | "java.rmi"
            | "java.security.jgss"
            | "java.smartcardio"
            | "jdk.accessibility"
            | "jdk.attach"
            | "jdk.compiler"
            | "jdk.crypto.cryptoki"
            | "jdk.crypto.mscapi"
            | "jdk.hotspot.agent"
            | "jdk.internal.le"
            | "jdk.internal.vm.ci"
            | "jdk.jdi"
            | "jdk.jfr"
            | "jdk.jpackage"
            | "jdk.management"
            | "jdk.management.agent"
            | "jdk.net"
            | "jdk.sctp"
            | "jdk.security.auth"
    )
}

/// Applies `--enable-native-access` / `jdk.module.enable.native.access.*` and boot-module
/// native access grants on `java.lang.Module` (JDK 17+).
fn apply_enable_native_access<T: Thread + 'static>(
    thread: &Arc<T>,
    resolved_config: &ResolvedConfiguration,
    module_class: &Arc<Class>,
    module_map: &HashMap<String, Value>,
) {
    let Ok(vm) = thread.vm() else {
        return;
    };
    let java_major = vm.java_major_version();
    // Grant default native access ONLY to OpenJDK's allowlisted `ModuleSource::System` modules
    // (never `ModuleSource::Upgrade`, which contains user-supplied `--upgrade-module-path` JARs,
    // and never non-native JDK modules such as `java.logging` / `java.sql` / `java.xml`).
    for rm in resolved_config.modules() {
        if matches!(rm.reference().source(), ModuleSource::System)
            && is_default_native_access_system_module(rm.name(), java_major)
            && let Some(module_value) = module_map.get(rm.name())
            && let Ok(mut module_obj) = module_value.as_object_mut()
        {
            let _ = module_obj.set_value("enableNativeAccess", Value::from(true));
        }
    }

    let mut targets: Vec<String> = Vec::new();
    for (key, value) in vm.system_properties() {
        if key.starts_with("jdk.module.enable.native.access.") {
            for name in value.split(',').filter(|s| !s.is_empty()) {
                targets.push(name.to_string());
            }
        }
    }
    let (_, enable_specs) =
        crate::properties::parse_native_access_runtime_args(vm.runtime_arguments());
    for spec in enable_specs {
        for name in spec.split(',').filter(|s| !s.is_empty()) {
            targets.push(name.to_string());
        }
    }

    if !targets.is_empty() {
        vm.native_memory().set_allow_foreign_host_access(true);
    }

    for target in targets {
        if target == "ALL-UNNAMED" {
            if let Ok(all_unnamed) = module_class.static_value("ALL_UNNAMED_MODULE")
                && let Ok(mut obj) = all_unnamed.as_object_mut()
            {
                let _ = obj.set_value("enableNativeAccess", Value::from(true));
            }
        } else if let Some(module_value) = module_map.get(&target)
            && let Ok(mut obj) = module_value.as_object_mut()
        {
            let _ = obj.set_value("enableNativeAccess", Value::from(true));
        }
    }
}

/// Creates `java.lang.Module` objects for each resolved module and registers them with the VM.
///
/// Returns the `nameToModule` `HashMap` (for the `ModuleLayer`) and a Rust-side map of
/// module name -> Module Value for use in subsequent phases.
async fn create_module_objects<T: Thread + 'static>(
    thread: &Arc<T>,
    resolved_config: &ResolvedConfiguration,
    module_class: &Arc<Class>,
    java_descriptors: &HashMap<String, Value>,
    layer_value: &Value,
) -> Result<(Value, HashMap<String, Value>)> {
    let vm = thread.vm()?;
    let gc = vm.garbage_collector();

    let mut module_map: HashMap<String, Value> = HashMap::new();
    let mut name_entries = Vec::with_capacity(resolved_config.len());

    for rm in resolved_config.modules() {
        let desc = rm.descriptor();
        let name_str = thread.intern_string(&desc.name).await?;

        // Reuse any early-bootstrap placeholder `java.lang.Module` (whose `layer` is still null)
        // in place so classes loaded during `initPhase1` (including hidden/lambda classes and
        // constant-pool cached mirrors such as `Object.class` in `AccessibleObject`) preserve
        // pointer identity (`callerModule == declaringModule`) with the canonical boot `Module`.
        let existing_placeholder = vm
            .module_system()
            .get_module(&desc.name)
            .and_then(|defined| defined.module_object)
            .filter(|module| {
                module.as_object_ref().is_ok_and(|obj| {
                    obj.class().name() == "java/lang/Module"
                        && obj.value("layer").is_ok_and(|layer| layer.is_null())
                })
            });

        let module_value = if let Some(existing) = existing_placeholder {
            {
                let mut module_obj = existing.as_object_mut()?;
                module_obj.set_value_unchecked("name", name_str.clone())?;
                module_obj.set_value_unchecked("layer", layer_value.clone())?;
                // Boot-loaded modules have a null class loader (bootstrap loader).
                module_obj.set_value_unchecked("loader", Value::Object(None))?;
                if let Some(java_desc) = java_descriptors.get(&desc.name) {
                    module_obj.set_value_unchecked("descriptor", java_desc.clone())?;
                }
            }
            existing
        } else {
            let mut module_object =
                Object::new_in_async(thread.vm()?.garbage_collector(), module_class.clone())
                    .await?;
            module_object.set_value_unchecked("name", name_str.clone())?;
            module_object.set_value_unchecked("layer", layer_value.clone())?;
            // Boot-loaded modules have a null class loader (bootstrap loader).
            module_object.set_value_unchecked("loader", Value::Object(None))?;
            if let Some(java_desc) = java_descriptors.get(&desc.name) {
                module_object.set_value_unchecked("descriptor", java_desc.clone())?;
            }
            Value::try_from_object_async(gc, module_object).await?
        };

        name_entries.push((string_hash_code(&desc.name), name_str, module_value.clone()));

        // Register with the VM module system
        let mut defined = DefinedModule::new(desc.name.clone(), desc.is_open());
        defined.version.clone_from(&desc.version);
        // Normalize packages to dotted format (java.lang) at storage time so all
        // lookups use a single canonical format and avoid redundant conversions.
        defined.packages = desc.packages.iter().map(|p| p.replace('/', ".")).collect();
        defined.module_object = Some(module_value.clone());
        vm.module_system().define_module(defined);

        module_map.insert(desc.name.clone(), module_value);
    }

    let name_to_module = create_hashed_map(thread, name_entries).await?;
    Ok((name_to_module, module_map))
}

/// Populates `reads`, `exportedPackages`, and `openPackages` fields on Module objects.
///
/// These fields are checked by `Module.isExported()` and `Module.isOpen()` in Java code.
async fn populate_module_edges<T: Thread + 'static>(
    thread: &Arc<T>,
    resolved_config: &ResolvedConfiguration,
    module_class: &Arc<Class>,
    module_map: &HashMap<String, Value>,
) -> Result<()> {
    // Populate reads sets
    let mut read_all_unnamed_modules = Vec::new();
    for rm in resolved_config.modules() {
        if let Some(module_value) = module_map.get(rm.name()) {
            let mut reads = Vec::new();
            let mut reads_all_unnamed = rm.reference().is_automatic();
            for read_name in rm.reads() {
                if read_name == "ALL-UNNAMED" {
                    reads_all_unnamed = true;
                } else if let Some(target) = module_map.get(read_name) {
                    reads.push(target);
                }
            }
            let reads_set = create_java_set_from_values(thread, reads.into_iter()).await?;
            let mut module_ref = module_value.as_object_mut()?;
            module_ref.set_value_unchecked("reads", reads_set)?;
            if reads_all_unnamed {
                read_all_unnamed_modules.push(module_value.clone());
            }
        }
    }
    debug!("Populated module reads");

    // Read Module.EVERYONE_MODULE sentinel. Filter out null object values so that
    // unqualified exports/opens are not silently broken if the field is uninitialised.
    let everyone_module = module_class
        .static_value("EVERYONE_MODULE")
        .ok()
        .filter(|v| !matches!(v, Value::Object(None)));
    if everyone_module.is_none() {
        warn!(
            "Module.EVERYONE_MODULE is null; unqualified exports/opens in Java-side Module API may return incorrect results"
        );
    }

    let all_unnamed_module = module_class
        .static_value("ALL_UNNAMED_MODULE")
        .ok()
        .filter(|v| !matches!(v, Value::Object(None)));

    // Populate exportedPackages and openPackages maps
    for rm in resolved_config.modules() {
        if let Some(module_value) = module_map.get(rm.name()) {
            let desc = rm.descriptor();
            let extra_exports = resolved_config.add_exports().get(rm.name());
            let extra_opens = resolved_config.add_opens().get(rm.name());
            populate_exported_packages(
                thread,
                module_value,
                desc,
                extra_exports,
                module_map,
                everyone_module.as_ref(),
                all_unnamed_module.as_ref(),
            )
            .await?;
            populate_open_packages(
                thread,
                module_value,
                desc,
                extra_opens,
                module_map,
                everyone_module.as_ref(),
                all_unnamed_module.as_ref(),
            )
            .await?;
        }
    }

    // `java.lang.Module.canRead(other)` only checks `Module$ReflectionData.reads` (not
    // `Module.reads`) when `other` is unnamed, so register `ALL-UNNAMED` read edges via
    // `Module.implAddReadsAllUnnamed()` just as OpenJDK's `ModuleBootstrap` does.
    for module_value in read_all_unnamed_modules {
        thread
            .invoke(
                "java.lang.Module",
                "implAddReadsAllUnnamed()V",
                std::slice::from_ref(&module_value),
            )
            .await?;
    }

    Ok(())
}

/// Populates the `exportedPackages` field on a single Module object.
///
/// Always creates and sets the map even when there are no exports so that
/// `Module.isExported()` never encounters a null field.
async fn populate_exported_packages<T: Thread + 'static>(
    thread: &Arc<T>,
    module_value: &Value,
    desc: &ModuleDescriptor,
    extra_exports: Option<&ahash::AHashMap<String, ahash::AHashSet<String>>>,
    module_map: &HashMap<String, Value>,
    everyone_module: Option<&Value>,
    all_unnamed_module: Option<&Value>,
) -> Result<()> {
    let mut pkg_targets: HashMap<String, Vec<Value>> = HashMap::new();
    for export in &desc.exports {
        let package_name = to_dotted(&export.package);
        let targets = pkg_targets.entry(package_name).or_default();
        match export.targets.as_ref() {
            None => {
                if let Some(everyone) = everyone_module {
                    targets.push(everyone.clone());
                }
            }
            Some(names) => {
                for target in names {
                    if let Some(m) = module_map.get(target) {
                        targets.push(m.clone());
                    }
                }
            }
        }
    }
    if let Some(extras) = extra_exports {
        for (pkg, target_names) in extras {
            let package_name = to_dotted(pkg);
            let targets = pkg_targets.entry(package_name).or_default();
            for target in target_names {
                if target == "ALL-UNNAMED" {
                    if let Some(unnamed) = all_unnamed_module {
                        targets.push(unnamed.clone());
                    }
                } else if let Some(m) = module_map.get(target) {
                    targets.push(m.clone());
                }
            }
        }
    }
    let mut entries = Vec::with_capacity(pkg_targets.len());
    for (package_name, target_values) in pkg_targets {
        let package = thread.intern_string(&package_name).await?;
        let target_set = create_java_set_from_values(thread, target_values.iter()).await?;
        entries.push((string_hash_code(&package_name), package, target_set));
    }
    let exports_map = create_hashed_map(thread, entries).await?;
    let mut module_ref = module_value.as_object_mut()?;
    module_ref.set_value_unchecked("exportedPackages", exports_map)?;
    Ok(())
}

/// Populates the `openPackages` field on a single Module object.
///
/// Always creates and sets the map even when there are no opens so that
/// `Module.isOpen()` never encounters a null field.
async fn populate_open_packages<T: Thread + 'static>(
    thread: &Arc<T>,
    module_value: &Value,
    desc: &ModuleDescriptor,
    extra_opens: Option<&ahash::AHashMap<String, ahash::AHashSet<String>>>,
    module_map: &HashMap<String, Value>,
    everyone_module: Option<&Value>,
    all_unnamed_module: Option<&Value>,
) -> Result<()> {
    let mut pkg_targets: HashMap<String, Vec<Value>> = HashMap::new();
    for open in &desc.opens {
        let package_name = to_dotted(&open.package);
        let targets = pkg_targets.entry(package_name).or_default();
        match open.targets.as_ref() {
            None => {
                if let Some(everyone) = everyone_module {
                    targets.push(everyone.clone());
                }
            }
            Some(names) => {
                for target in names {
                    if let Some(m) = module_map.get(target) {
                        targets.push(m.clone());
                    }
                }
            }
        }
    }
    if let Some(extras) = extra_opens {
        for (pkg, target_names) in extras {
            let package_name = to_dotted(pkg);
            let targets = pkg_targets.entry(package_name).or_default();
            for target in target_names {
                if target == "ALL-UNNAMED" {
                    if let Some(unnamed) = all_unnamed_module {
                        targets.push(unnamed.clone());
                    }
                } else if let Some(m) = module_map.get(target) {
                    targets.push(m.clone());
                }
            }
        }
    }
    let mut entries = Vec::with_capacity(pkg_targets.len());
    for (package_name, target_values) in pkg_targets {
        let package = thread.intern_string(&package_name).await?;
        let target_set = create_java_set_from_values(thread, target_values.iter()).await?;
        entries.push((string_hash_code(&package_name), package, target_set));
    }
    let opens_map = create_hashed_map(thread, entries).await?;
    let mut module_ref = module_value.as_object_mut()?;
    module_ref.set_value_unchecked("openPackages", opens_map)?;
    Ok(())
}

/// Creates the `java.lang.module.Configuration` Java object with `ResolvedModule` entries.
async fn create_configuration_object<T: Thread + 'static>(
    thread: &Arc<T>,
    resolved_config: &ResolvedConfiguration,
    java_descriptors: &HashMap<String, Value>,
) -> Result<Value> {
    let vm = thread.vm()?;
    let gc = vm.garbage_collector();

    let config_class = thread.class("java/lang/module/Configuration").await?;
    let config_object =
        Object::new_in_async(thread.vm()?.garbage_collector(), config_class).await?;
    let config_value = Value::try_from_object_async(gc, config_object).await?;

    // Build ResolvedModule objects and the nameToModule map
    let (config_name_to_module, resolved_module_map) =
        create_resolved_modules(thread, resolved_config, java_descriptors, &config_value).await?;

    // Boot layer configuration's parent is Configuration.empty().
    let empty_config = thread
        .invoke(
            "java.lang.module.Configuration",
            "empty()Ljava/lang/module/Configuration;",
            &[] as &[Value],
        )
        .await?;
    let config_parents = create_array_list(thread, empty_config.into_iter().collect()).await?;

    // Create modules set and graph for Configuration
    let config_modules_set =
        create_java_set_from_values(thread, resolved_module_map.values()).await?;
    let config_graph =
        create_configuration_graph(thread, resolved_config, &resolved_module_map).await?;

    {
        let mut config_ref = config_value.as_object_mut()?;
        config_ref.set_value_unchecked("parents", config_parents)?;
        config_ref.set_value_unchecked("nameToModule", config_name_to_module)?;
        config_ref.set_value_unchecked("modules", config_modules_set)?;
        config_ref.set_value_unchecked("graph", config_graph)?;
    }

    Ok(config_value)
}

/// Creates `ResolvedModule` Java objects and the `nameToModule` map for `Configuration`.
async fn create_resolved_modules<T: Thread + 'static>(
    thread: &Arc<T>,
    resolved_config: &ResolvedConfiguration,
    java_descriptors: &HashMap<String, Value>,
    config_value: &Value,
) -> Result<(Value, HashMap<String, Value>)> {
    let vm = thread.vm()?;
    let gc = vm.garbage_collector();

    // Ensure ModuleBootstrap.<clinit> has initialized ModuleBootstrap.patcher before invoking
    // SystemModuleFinders.toModuleReference (relevant when boot() is called directly in tests).
    let _ = thread.class("jdk/internal/module/ModuleBootstrap").await;

    let mref_class = match thread
        .class("jdk/internal/module/ModuleReferenceImpl")
        .await
    {
        Ok(class) => Some(class),
        Err(_) => thread.class("java/lang/module/ModuleReference").await.ok(),
    };
    let resolved_module_class = thread.class("java/lang/module/ResolvedModule").await.ok();

    let mut resolved_module_map: HashMap<String, Value> = HashMap::new();
    let mut name_entries = Vec::with_capacity(resolved_config.len());

    if let (Some(mref_cls), Some(rm_cls)) = (mref_class.as_ref(), resolved_module_class.as_ref()) {
        for rm in resolved_config.modules() {
            let desc = rm.descriptor();
            let java_desc = java_descriptors.get(&desc.name);

            let mref_value = create_boot_module_reference(thread, rm, java_desc, mref_cls).await?;

            let mut rm_object =
                Object::new_in_async(thread.vm()?.garbage_collector(), rm_cls.clone()).await?;
            rm_object.set_value_unchecked("cf", config_value.clone())?;
            rm_object.set_value_unchecked("mref", mref_value)?;
            let rm_value = Value::try_from_object_async(gc, rm_object).await?;

            resolved_module_map.insert(desc.name.clone(), rm_value.clone());

            let name_str = thread.intern_string(&desc.name).await?;
            name_entries.push((string_hash_code(&desc.name), name_str, rm_value));
        }
    }

    let config_name_to_module = create_hashed_map(thread, name_entries).await?;
    Ok((config_name_to_module, resolved_module_map))
}

/// Creates a `java.lang.module.ModuleReference` for a resolved boot-layer module.
///
/// For system modules, delegates to `jdk.internal.module.SystemModuleFinders.toModuleReference`,
/// which constructs a `ModuleReferenceImpl` with `location = jrt:/<module>` and a working
/// `Supplier<ModuleReader>` backed by `SystemModuleFinders$SystemModuleReader` / `ImageReader`
/// across Java 11, 17, 21, and 25.
///
/// For non-system boot modules (`--module-path`, `--upgrade-module-path`, automatic modules),
/// resolves via `ModuleFinder.of(Path...)` when possible so both `location()` and `open()` work,
/// falling back to a `ModuleReferenceImpl` carrying the module's `file:` `URI`.
async fn create_boot_module_reference<T: Thread + 'static>(
    thread: &Arc<T>,
    rm: &ResolvedModule,
    java_desc: Option<&Value>,
    mref_cls: &Arc<Class>,
) -> Result<Value> {
    let desc = rm.descriptor();

    if rm.reference().is_system()
        && let Some(java_desc) = java_desc
    {
        match thread
            .invoke(
                "jdk.internal.module.SystemModuleFinders",
                "toModuleReference(Ljava/lang/module/ModuleDescriptor;Ljdk/internal/module/ModuleTarget;Ljdk/internal/module/ModuleHashes;Ljdk/internal/module/ModuleHashes$HashSupplier;Ljdk/internal/module/ModuleResolution;)Ljava/lang/module/ModuleReference;",
                &[
                    java_desc.clone(),
                    Value::Object(None),
                    Value::Object(None),
                    Value::Object(None),
                    Value::Object(None),
                ],
            )
            .await
        {
            Ok(Some(mref)) if !mref.is_null() => return Ok(mref),
            Ok(_) => {}
            Err(error) => {
                debug!(
                    "SystemModuleFinders.toModuleReference failed for {}: {error}",
                    desc.name
                );
            }
        }
    } else if let Some(location_path) = rm.reference().location() {
        let path_str = location_path.to_string_lossy();
        if let Ok(Some(mref)) = find_path_module_reference(thread, &path_str, &desc.name).await {
            return Ok(mref);
        }
        if let Some(java_desc) = java_desc
            && let Ok(uri) = create_file_uri(thread, &path_str).await
            && !uri.is_null()
            && let Ok(mref) = thread
                .object(
                    "jdk.internal.module.ModuleReferenceImpl",
                    "Ljava/lang/module/ModuleDescriptor;Ljava/net/URI;Ljava/util/function/Supplier;Ljdk/internal/module/ModulePatcher;Ljdk/internal/module/ModuleTarget;Ljdk/internal/module/ModuleHashes;Ljdk/internal/module/ModuleHashes$HashSupplier;Ljdk/internal/module/ModuleResolution;",
                    &[
                        java_desc.clone(),
                        uri,
                        Value::Object(None),
                        Value::Object(None),
                        Value::Object(None),
                        Value::Object(None),
                        Value::Object(None),
                        Value::Object(None),
                    ],
                )
                .await
        {
            return Ok(mref);
        }
    }

    // Fallback when SystemModuleFinders or path lookup is unavailable.
    let vm = thread.vm()?;
    let gc = vm.garbage_collector();
    let mut mref_object = Object::new_in_async(gc, mref_cls.clone()).await?;
    if let Some(java_desc) = java_desc {
        mref_object.set_value_unchecked("descriptor", java_desc.clone())?;
    }
    if vm.java_major_version() >= JAVA_17.java()
        && mref_cls.name() == "jdk/internal/module/ModuleReferenceImpl"
    {
        let hash = module_descriptor_hash_code(desc)
            .wrapping_mul(43)
            .wrapping_mul(43);
        let hash = match hash {
            0 => -1,
            hash => hash,
        };
        mref_object.set_value_unchecked("hash", Value::Int(hash))?;
    }
    Ok(Value::try_from_object_async(gc, mref_object).await?)
}

/// Resolves a `ModuleReference` for a module located on disk (JAR or exploded directory) via
/// `ModuleFinder.of(Path...)`.
async fn find_path_module_reference<T: Thread + 'static>(
    thread: &Arc<T>,
    path_str: &str,
    module_name: &str,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let gc = vm.garbage_collector();
    let path_arg = thread.intern_string(path_str).await?;
    let empty_strings_class = thread.class("[Ljava/lang/String;").await?;
    let empty_strings = Value::try_new_object_async(
        gc,
        Reference::try_from((empty_strings_class, Vec::<Value>::new()))?,
    )
    .await?;
    let Some(path_obj) = thread
        .invoke(
            "java.nio.file.Paths",
            "get(Ljava/lang/String;[Ljava/lang/String;)Ljava/nio/file/Path;",
            &[path_arg, empty_strings],
        )
        .await?
    else {
        return Ok(None);
    };
    let path_array_class = thread.class("[Ljava/nio/file/Path;").await?;
    let path_array =
        Value::try_new_object_async(gc, Reference::try_from((path_array_class, vec![path_obj]))?)
            .await?;
    let Some(finder) = thread
        .invoke(
            "java.lang.module.ModuleFinder",
            "of([Ljava/nio/file/Path;)Ljava/lang/module/ModuleFinder;",
            &[path_array],
        )
        .await?
    else {
        return Ok(None);
    };
    if finder.is_null() {
        return Ok(None);
    }
    let finder_class = finder.as_object_ref()?.class().name().replace('/', ".");
    let name_arg = thread.intern_string(module_name).await?;
    let Some(opt) = thread
        .invoke(
            &finder_class,
            "find(Ljava/lang/String;)Ljava/util/Optional;",
            &[finder, name_arg],
        )
        .await?
    else {
        return Ok(None);
    };
    if opt.is_null() {
        return Ok(None);
    }
    let Some(mref) = thread
        .invoke(
            "java.util.Optional",
            "orElse(Ljava/lang/Object;)Ljava/lang/Object;",
            &[opt, Value::Object(None)],
        )
        .await?
    else {
        return Ok(None);
    };
    if mref.is_null() {
        return Ok(None);
    }
    Ok(Some(mref))
}

/// Converts a filesystem path string to a `java.net.URI` via `new File(path).toURI()`.
async fn create_file_uri<T: Thread + 'static>(thread: &Arc<T>, path_str: &str) -> Result<Value> {
    let path_arg = thread.intern_string(path_str).await?;
    let file_obj = thread
        .object("java.io.File", "Ljava/lang/String;", &[path_arg])
        .await?;
    let uri = thread
        .invoke("java.io.File", "toURI()Ljava/net/URI;", &[file_obj])
        .await?
        .unwrap_or_else(Value::null);
    Ok(uri)
}

/// Creates a `HashSet` Java object from an iterator of Values.
async fn create_java_set_from_values<'a, T: Thread + 'static>(
    thread: &Arc<T>,
    values: impl Iterator<Item = &'a Value>,
) -> Result<Value> {
    let mut hashed_values = Vec::with_capacity(values.size_hint().0);
    for value in values {
        hashed_values.push((value_hash_code(thread, value).await?, value.clone()));
    }
    create_hashed_set(thread, hashed_values).await
}

/// Creates the graph map for `Configuration` (`Map<ResolvedModule, Set<ResolvedModule>>`).
async fn create_configuration_graph<T: Thread + 'static>(
    thread: &Arc<T>,
    resolved_config: &ResolvedConfiguration,
    resolved_module_map: &HashMap<String, Value>,
) -> Result<Value> {
    let mut entries = Vec::with_capacity(resolved_module_map.len());
    for rm in resolved_config.modules() {
        if let Some(rm_value) = resolved_module_map.get(rm.name()) {
            let reads_set = create_java_set_from_values(
                thread,
                rm.reads()
                    .iter()
                    .filter_map(|read_name| resolved_module_map.get(read_name)),
            )
            .await?;
            entries.push((
                value_hash_code(thread, rm_value).await?,
                rm_value.clone(),
                reads_set,
            ));
        }
    }
    create_hashed_map(thread, entries).await
}

/// Sets fields on the `ModuleLayer` Java object.
async fn set_layer_fields<T: Thread + 'static>(
    thread: &Arc<T>,
    layer_value: &Value,
    config_value: &Value,
    name_to_module: &Value,
    module_map: &HashMap<String, Value>,
) -> Result<()> {
    // Create modules set for ModuleLayer (Set<Module>)
    let layer_modules_set = create_java_set_from_values(thread, module_map.values()).await?;

    // Boot layer's parent is ModuleLayer.empty().
    // Invoke the public ModuleLayer.empty() method which both triggers <clinit>
    // and returns the singleton, rather than reading the private static field directly.
    let empty_layer = thread
        .invoke(
            "java.lang.ModuleLayer",
            "empty()Ljava/lang/ModuleLayer;",
            &[] as &[Value],
        )
        .await?;
    let parents_list = create_array_list(thread, empty_layer.into_iter().collect()).await?;
    {
        let mut layer_ref = layer_value.as_object_mut()?;
        layer_ref.set_value_unchecked("cf", config_value.clone())?;
        layer_ref.set_value_unchecked("parents", parents_list)?;
        layer_ref.set_value_unchecked("nameToModule", name_to_module.clone())?;
        layer_ref.set_value_unchecked("modules", layer_modules_set)?;
    }

    Ok(())
}

/// Registers modules in `ServicesCatalog` for `ServiceLoader` support.
///
/// Builds the `ServicesCatalog` entirely from Rust to avoid triggering
/// `ClassLoaderValue`/`AbstractClassLoaderValue` static initialization (which causes
/// `IncompatibleClassChangeError` during phase 2).
async fn register_services_catalog_on_layer<T: Thread + 'static>(
    thread: &Arc<T>,
    resolved_config: &ResolvedConfiguration,
    module_map: &HashMap<String, Value>,
    layer_value: &Value,
) {
    let result: Result<()> = async {
        let vm = thread.vm()?;
        let gc = vm.garbage_collector();

        // Create ServicesCatalog object directly (bypassing constructor and clinit)
        let catalog_class = thread.class("jdk/internal/module/ServicesCatalog").await?;
        let mut catalog_object =
            Object::new_in_async(thread.vm()?.garbage_collector(), catalog_class).await?;

        // Create ConcurrentHashMap(32) for the map field
        let chm_value = thread
            .object(
                "java/util/concurrent/ConcurrentHashMap",
                "I",
                &[Value::Int(32)],
            )
            .await?;
        catalog_object.set_value_unchecked("map", chm_value.clone())?;

        let catalog_value = Value::try_from_object_async(gc, catalog_object).await?;

        // Build service entries: Map<String, List<ServiceProvider>>
        let sp_class = thread
            .class("jdk/internal/module/ServicesCatalog$ServiceProvider")
            .await?;

        let mut providers_by_service: HashMap<String, Vec<Value>> = HashMap::new();
        for (name, module_value) in module_map {
            if let Some(rm) = resolved_config.get(name) {
                for provides in &rm.descriptor().provides {
                    let service = to_dotted(&provides.service);
                    let service_providers = providers_by_service.entry(service).or_default();
                    for provider_name in &provides.implementations {
                        let mut sp_obj = Object::new_in_async(
                            thread.vm()?.garbage_collector(),
                            sp_class.clone(),
                        )
                        .await?;
                        sp_obj.set_value_unchecked("module", module_value.clone())?;
                        let pn_str = thread.intern_string(&to_dotted(provider_name)).await?;
                        sp_obj.set_value_unchecked("providerName", pn_str)?;
                        let sp_val = Value::try_from_object_async(gc, sp_obj).await?;
                        service_providers.push(sp_val);
                    }
                }
            }
        }

        for (service, providers) in providers_by_service {
            let service_key = thread.intern_string(&service).await?;
            let provider_list = create_copy_on_write_array_list(thread, providers).await?;
            thread
                .invoke(
                    "java.util.concurrent.ConcurrentHashMap",
                    "put(Ljava/lang/Object;Ljava/lang/Object;)Ljava/lang/Object;",
                    &[chm_value.clone(), service_key, provider_list],
                )
                .await?;
        }

        // Set the catalog on the boot ModuleLayer
        let mut layer_ref = layer_value.as_object_mut()?;
        layer_ref.set_value_unchecked("servicesCatalog", catalog_value)?;
        Ok(())
    }
    .await;

    if let Err(e) = result {
        debug!("ServicesCatalog registration failed (non-fatal): {e}");
    }
}

/// Updates the module field on every loaded boot-loader Class object whose package
/// belongs to a now-defined named module. Classes loaded during early bootstrap
/// (before `ModuleBootstrap.boot()` ran) had their module field assigned to the
/// boot loader's unnamed module. After `defineModule0` populates the canonical
/// `Module` instances, those Class objects must be re-pointed at the canonical
/// `Module` so that JDK identity comparisons such as
/// `callerModule == declaringModule` in
/// `java.lang.reflect.AccessibleObject.checkCanSetAccessible` succeed for
/// system-to-system reflection (e.g. `Class.getEnumConstantsShared` calling
/// `Method.setAccessible(true)` on an enum's `values()` method).
async fn update_loaded_class_modules<T: Thread + 'static>(
    thread: &Arc<T>,
    module_map: &HashMap<String, Value>,
) {
    let Ok(vm) = thread.vm() else { return };
    let mut class_loader = vm.class_loader().read().await.clone();
    while let Some(parent) = class_loader.parent().await {
        class_loader = parent;
    }
    let classes = class_loader.loaded_classes().await;
    for class in classes {
        if class.is_primitive() {
            continue;
        }
        let Ok(Some(class_obj)) = class.object() else {
            continue;
        };
        let Ok(obj_ref) = class_obj.as_object_ref() else {
            continue;
        };
        let Ok(current_module) = obj_ref.value("module") else {
            continue;
        };
        drop(obj_ref);
        let raw_name = class.name();
        let element_name = raw_name.trim_start_matches('[');
        let package = if class.is_array() {
            if let Some(inner) = element_name
                .strip_prefix('L')
                .and_then(|s| s.strip_suffix(';'))
            {
                ristretto_classloader::ClassLoader::package_from_class_name(inner)
            } else {
                // Primitive arrays (e.g. `[I`, `[B`) belong to `java.base`.
                "java/lang"
            }
        } else {
            ristretto_classloader::ClassLoader::package_from_class_name(raw_name)
        };
        let Some(name) = vm
            .module_system()
            .resolved_configuration()
            .find_module_for_package(package)
        else {
            continue;
        };
        let Some(canonical) = module_map.get(name) else {
            continue;
        };
        let same = !current_module.is_null()
            && match (&current_module, canonical) {
                (Value::Object(Some(a)), Value::Object(Some(b))) => a.ptr_eq(b),
                _ => false,
            };
        if same {
            continue;
        }
        if let Ok(mut obj_mut) = class_obj.as_object_mut() {
            let _ = obj_mut.set_value_unchecked("module", canonical.clone());
        }
    }
}

/// Updates primitive class modules to point to `java.base`.
///
/// Primitive classes (`int`, `boolean`, etc.) are created during early bootstrap before
/// `ModuleBootstrap.boot()`. Their Class objects get assigned to the unnamed module.
/// Since `int.class` compiles to `getstatic Integer.TYPE`, the module field is never
/// updated by the normal class-loading path. This fixes them up after boot.
async fn update_primitive_class_modules<T: Thread + 'static>(
    thread: &Arc<T>,
    module_map: &HashMap<String, Value>,
) {
    if let Some(java_base_value) = module_map.get("java.base") {
        let primitives = [
            "boolean", "byte", "char", "double", "float", "int", "long", "short", "void",
        ];
        for prim_name in &primitives {
            if let Ok(prim_class) = thread.class(prim_name).await
                && let Ok(Some(class_obj)) = prim_class.object()
                && let Ok(mut obj_mut) = class_obj.as_object_mut()
            {
                let _ = obj_mut.set_value_unchecked("module", java_base_value.clone());
            }
        }
    }
}

/// Creates an empty boot layer (fallback when no modules are resolved).
async fn create_empty_layer<T: Thread + 'static>(thread: &Arc<T>) -> Result<Option<Value>> {
    let configuration = thread
        .object("java/lang/module/Configuration", "", &[] as &[Value])
        .await?;
    let empty_list = thread
        .object("java/util/ArrayList", "", &[] as &[Value])
        .await?;
    let module_layer = thread
        .object(
            "java/lang/ModuleLayer",
            "Ljava/lang/module/Configuration;Ljava/util/List;Ljava/util/function/Function;",
            &[configuration, empty_list, Value::Object(None)],
        )
        .await?;
    Ok(Some(module_layer))
}

/// Creates a Java `ModuleDescriptor` object by directly constructing the object and
/// setting its fields, bypassing the Builder API to avoid bootstrap circularity
/// and thousands of Java method invocations.
#[expect(clippy::too_many_arguments)]
#[expect(clippy::too_many_lines)]
async fn create_module_descriptor_direct<T: Thread + 'static>(
    thread: &Arc<T>,
    desc: &ModuleDescriptor,
    is_automatic: bool,
    descriptor_class: &Arc<Class>,
    requires_class: &Arc<Class>,
    exports_class: &Arc<Class>,
    opens_class: &Arc<Class>,
    provides_class: &Arc<Class>,
    empty_set: &Value,
    version_cache: &mut HashMap<String, Value>,
) -> Result<Value> {
    let vm = thread.vm()?;
    let gc = vm.garbage_collector();

    let mut md_object =
        Object::new_in_async(thread.vm()?.garbage_collector(), descriptor_class.clone()).await?;

    // Set name
    let name_val = thread.intern_string(&desc.name).await?;
    md_object.set_value_unchecked("name", name_val)?;

    // Set open and automatic flags
    if let Err(e) = md_object.set_value_unchecked("open", Value::Int(i32::from(desc.is_open()))) {
        debug!("Failed to set ModuleDescriptor.open: {e}");
    }
    if let Err(e) = md_object.set_value_unchecked("automatic", Value::Int(i32::from(is_automatic)))
    {
        debug!("Failed to set ModuleDescriptor.automatic: {e}");
    }

    // Set modifiers (empty set for normal modules)
    if let Err(e) = md_object.set_value_unchecked("modifiers", empty_set.clone()) {
        debug!("Failed to set ModuleDescriptor.modifiers: {e}");
    }

    // Set packages (convert '/' to '.')
    if desc.packages.is_empty() {
        md_object.set_value_unchecked("packages", empty_set.clone())?;
    } else {
        let pkg_set = create_string_set_dotted(thread, &desc.packages).await?;
        md_object.set_value_unchecked("packages", pkg_set)?;
    }

    // Set requires
    if desc.requires.is_empty() {
        md_object.set_value_unchecked("requires", empty_set.clone())?;
    } else {
        let mut values = Vec::with_capacity(desc.requires.len());
        for req in &desc.requires {
            let req_obj =
                create_requires_direct(thread, req, requires_class, empty_set, version_cache)
                    .await?;
            values.push((requires_hash_code(req), req_obj));
        }
        let req_set = if vm.java_major_version() >= JAVA_17.java() {
            create_hashed_set(thread, values).await?
        } else {
            let values = values
                .into_iter()
                .map(|(_, value)| value)
                .collect::<Vec<_>>();
            create_java_set_from_values(thread, values.iter()).await?
        };
        md_object.set_value_unchecked("requires", req_set)?;
    }

    // Set exports (convert package names '/' to '.')
    if desc.exports.is_empty() {
        md_object.set_value_unchecked("exports", empty_set.clone())?;
    } else {
        let mut values = Vec::with_capacity(desc.exports.len());
        for export in &desc.exports {
            let exp_obj = create_exports_direct(thread, export, exports_class, empty_set).await?;
            values.push((exports_hash_code(export), exp_obj));
        }
        let exp_set = if vm.java_major_version() >= JAVA_17.java() {
            create_hashed_set(thread, values).await?
        } else {
            let values = values
                .into_iter()
                .map(|(_, value)| value)
                .collect::<Vec<_>>();
            create_java_set_from_values(thread, values.iter()).await?
        };
        md_object.set_value_unchecked("exports", exp_set)?;
    }

    // Set opens (convert package names '/' to '.')
    if desc.opens.is_empty() {
        md_object.set_value_unchecked("opens", empty_set.clone())?;
    } else {
        let mut values = Vec::with_capacity(desc.opens.len());
        for open in &desc.opens {
            let open_obj = create_opens_direct(thread, open, opens_class, empty_set).await?;
            values.push((opens_hash_code(open), open_obj));
        }
        let opens_set = if vm.java_major_version() >= JAVA_17.java() {
            create_hashed_set(thread, values).await?
        } else {
            let values = values
                .into_iter()
                .map(|(_, value)| value)
                .collect::<Vec<_>>();
            create_java_set_from_values(thread, values.iter()).await?
        };
        md_object.set_value_unchecked("opens", opens_set)?;
    }

    // Set uses (convert class names '/' to '.')
    if desc.uses.is_empty() {
        md_object.set_value_unchecked("uses", empty_set.clone())?;
    } else {
        let uses_set = {
            let dotted: std::collections::BTreeSet<String> =
                desc.uses.iter().map(|s| to_dotted(s)).collect();
            create_string_set_dotted(thread, &dotted).await?
        };
        md_object.set_value_unchecked("uses", uses_set)?;
    }

    // Set provides (Set<Provides>)
    if desc.provides.is_empty() {
        md_object.set_value_unchecked("provides", empty_set.clone())?;
    } else {
        let mut values = Vec::with_capacity(desc.provides.len());
        for prov in &desc.provides {
            let prov_obj = create_provides_direct(thread, prov, provides_class).await?;
            values.push((provides_hash_code(prov), prov_obj));
        }
        let provides_set = if vm.java_major_version() >= JAVA_17.java() {
            create_hashed_set(thread, values).await?
        } else {
            let values = values
                .into_iter()
                .map(|(_, value)| value)
                .collect::<Vec<_>>();
            create_java_set_from_values(thread, values.iter()).await?
        };
        md_object.set_value_unchecked("provides", provides_set)?;
    }

    // Set version
    if let Some(ver) = &desc.version {
        let ver_string = ver.clone();
        let ver_str = thread.intern_string(&ver_string).await?;
        if let Err(e) = md_object.set_value_unchecked("rawVersionString", ver_str) {
            debug!("Failed to set ModuleDescriptor.rawVersionString: {e}");
        }
        // Use cached Version object or create one via Version.parse()
        let version_obj = if let Some(cached) = version_cache.get(&ver_string) {
            cached.clone()
        } else {
            let ver_str_for_parse = thread.intern_string(&ver_string).await?;
            let parsed = thread
                .invoke(
                    "java.lang.module.ModuleDescriptor$Version",
                    "parse(Ljava/lang/String;)Ljava/lang/module/ModuleDescriptor$Version;",
                    &[ver_str_for_parse],
                )
                .await?;
            if let Some(v) = &parsed {
                version_cache.insert(ver_string, v.clone());
            }
            parsed.unwrap_or_else(Value::null)
        };
        if !version_obj.is_null()
            && let Err(e) = md_object.set_value_unchecked("version", version_obj)
        {
            debug!("Failed to set ModuleDescriptor.version: {e}");
        }
    }

    // Set main class (convert '/' to '.')
    if let Some(mc) = &desc.main_class {
        let mc_str = thread.intern_string(&to_dotted(mc)).await?;
        if let Err(e) = md_object.set_value_unchecked("mainClass", mc_str) {
            debug!("Failed to set ModuleDescriptor.mainClass: {e}");
        }
    }

    // ModuleDescriptor uses this exact cached hash scheme on JDK 17 and later.
    // JDK 11 hashes enum modifier sets by identity, so it must compute the value in Java.
    if vm.java_major_version() >= JAVA_17.java() {
        md_object.set_value_unchecked("hash", Value::Int(module_descriptor_hash_code(desc)))?;
    }

    Ok(Value::try_from_object_async(gc, md_object).await?)
}

/// Creates a `ModuleDescriptor$Requires` object directly.
async fn create_requires_direct<T: Thread + 'static>(
    thread: &Arc<T>,
    req: &Requires,
    requires_class: &Arc<Class>,
    empty_set: &Value,
    version_cache: &mut HashMap<String, Value>,
) -> Result<Value> {
    let vm = thread.vm()?;
    let gc = vm.garbage_collector();

    let mut obj =
        Object::new_in_async(thread.vm()?.garbage_collector(), requires_class.clone()).await?;

    let name_val = thread.intern_string(&req.name).await?;
    obj.set_value_unchecked("name", name_val)?;

    // Set modifier set
    if req.flags.is_empty() {
        obj.set_value_unchecked("mods", empty_set.clone())?;
    } else {
        let mods = create_requires_modifier_set(thread, req.flags).await?;
        obj.set_value_unchecked("mods", mods)?;
    }

    // Set compiled version
    if let Some(ver) = &req.version {
        let ver_string = ver.clone();
        let ver_str = thread.intern_string(&ver_string).await?;
        if let Err(e) = obj.set_value_unchecked("rawCompiledVersion", ver_str) {
            debug!("Failed to set Requires.rawCompiledVersion: {e}");
        }
        // Use cached Version object or create one via Version.parse()
        let version_obj = if let Some(cached) = version_cache.get(&ver_string) {
            cached.clone()
        } else {
            let ver_str_for_parse = thread.intern_string(&ver_string).await?;
            let parsed = thread
                .invoke(
                    "java.lang.module.ModuleDescriptor$Version",
                    "parse(Ljava/lang/String;)Ljava/lang/module/ModuleDescriptor$Version;",
                    &[ver_str_for_parse],
                )
                .await?;
            if let Some(v) = &parsed {
                version_cache.insert(ver_string, v.clone());
            }
            parsed.unwrap_or_else(Value::null)
        };
        if !version_obj.is_null()
            && let Err(e) = obj.set_value_unchecked("compiledVersion", version_obj)
        {
            debug!("Failed to set Requires.compiledVersion: {e}");
        }
    }

    Ok(Value::try_from_object_async(gc, obj).await?)
}

/// Creates a `ModuleDescriptor$Exports` object directly.
async fn create_exports_direct<T: Thread + 'static>(
    thread: &Arc<T>,
    export: &Exports,
    exports_class: &Arc<Class>,
    empty_set: &Value,
) -> Result<Value> {
    let vm = thread.vm()?;
    let gc = vm.garbage_collector();

    let mut obj =
        Object::new_in_async(thread.vm()?.garbage_collector(), exports_class.clone()).await?;

    let source_val = thread.intern_string(&to_dotted(&export.package)).await?;
    obj.set_value_unchecked("source", source_val)?;

    // Set modifiers (empty for now)
    obj.set_value_unchecked("mods", empty_set.clone())?;

    // Set targets
    match &export.targets {
        None => {
            obj.set_value_unchecked("targets", empty_set.clone())?;
        }
        Some(targets) => {
            let target_set = create_string_set_from_vec(thread, targets).await?;
            obj.set_value_unchecked("targets", target_set)?;
        }
    }

    Ok(Value::try_from_object_async(gc, obj).await?)
}

/// Creates a `ModuleDescriptor$Opens` object directly.
async fn create_opens_direct<T: Thread + 'static>(
    thread: &Arc<T>,
    open: &Opens,
    opens_class: &Arc<Class>,
    empty_set: &Value,
) -> Result<Value> {
    let vm = thread.vm()?;
    let gc = vm.garbage_collector();

    let mut obj =
        Object::new_in_async(thread.vm()?.garbage_collector(), opens_class.clone()).await?;

    let source_val = thread.intern_string(&to_dotted(&open.package)).await?;
    obj.set_value_unchecked("source", source_val)?;

    // Set modifiers (empty for now)
    obj.set_value_unchecked("mods", empty_set.clone())?;

    // Set targets
    match &open.targets {
        None => {
            obj.set_value_unchecked("targets", empty_set.clone())?;
        }
        Some(targets) => {
            let target_set = create_string_set_from_vec(thread, targets).await?;
            obj.set_value_unchecked("targets", target_set)?;
        }
    }

    Ok(Value::try_from_object_async(gc, obj).await?)
}

/// Creates a `ModuleDescriptor$Provides` object directly.
async fn create_provides_direct<T: Thread + 'static>(
    thread: &Arc<T>,
    prov: &Provides,
    provides_class: &Arc<Class>,
) -> Result<Value> {
    let vm = thread.vm()?;
    let gc = vm.garbage_collector();

    let mut obj =
        Object::new_in_async(thread.vm()?.garbage_collector(), provides_class.clone()).await?;

    let svc_val = thread.intern_string(&to_dotted(&prov.service)).await?;
    obj.set_value_unchecked("service", svc_val)?;

    // Create providers list
    let mut providers = Vec::with_capacity(prov.implementations.len());
    for impl_class in &prov.implementations {
        let impl_str = thread.intern_string(&to_dotted(impl_class)).await?;
        providers.push(impl_str);
    }
    let providers_list = create_array_list(thread, providers).await?;
    obj.set_value_unchecked("providers", providers_list)?;

    Ok(Value::try_from_object_async(gc, obj).await?)
}

/// Creates a `HashSet` containing Requires.Modifier enum values from flags.
async fn create_requires_modifier_set<T: Thread + 'static>(
    thread: &Arc<T>,
    flags: RequiresFlags,
) -> Result<Value> {
    let mod_class = thread
        .class("java/lang/module/ModuleDescriptor$Requires$Modifier")
        .await?;
    let mut modifiers = Vec::with_capacity(4);

    if flags.contains(RequiresFlags::TRANSITIVE) {
        let val = mod_class.static_value("TRANSITIVE")?;
        modifiers.push((identity_hash_code(&val)?, val));
    }
    if flags.contains(RequiresFlags::STATIC_PHASE) {
        let val = mod_class.static_value("STATIC")?;
        modifiers.push((identity_hash_code(&val)?, val));
    }
    if flags.contains(RequiresFlags::SYNTHETIC) {
        let val = mod_class.static_value("SYNTHETIC")?;
        modifiers.push((identity_hash_code(&val)?, val));
    }
    if flags.contains(RequiresFlags::MANDATED) {
        let val = mod_class.static_value("MANDATED")?;
        modifiers.push((identity_hash_code(&val)?, val));
    }

    create_hashed_set(thread, modifiers).await
}

/// Creates a `HashSet<String>` from a `BTreeSet<String>` (strings already in dotted format).
async fn create_string_set_dotted<T: Thread + 'static>(
    thread: &Arc<T>,
    items: &std::collections::BTreeSet<String>,
) -> Result<Value> {
    let mut values = Vec::with_capacity(items.len());
    for item in items {
        let item = to_dotted(item);
        let value = thread.intern_string(&item).await?;
        values.push((string_hash_code(&item), value));
    }
    create_hashed_set(thread, values).await
}

/// Creates a `HashSet<String>` from a `Vec<String>`.
async fn create_string_set_from_vec<T: Thread + 'static>(
    thread: &Arc<T>,
    items: &[String],
) -> Result<Value> {
    let mut values = Vec::with_capacity(items.len());
    for item in items {
        let value = thread.intern_string(item).await?;
        values.push((string_hash_code(item), value));
    }
    create_hashed_set(thread, values).await
}

async fn create_array_list<T: Thread + 'static>(
    thread: &Arc<T>,
    values: Vec<Value>,
) -> Result<Value> {
    let size = i32::try_from(values.len())?;
    let array_class = thread.class("[Ljava/lang/Object;").await?;
    let list_class = thread.class("java/util/ArrayList").await?;
    let vm = thread.vm()?;
    let gc = vm.garbage_collector();
    let elements =
        Value::try_new_object_async(gc, Reference::try_from((array_class, values))?).await?;
    let mut list = Object::new_in_async(thread.vm()?.garbage_collector(), list_class).await?;
    list.set_value_unchecked("elementData", elements)?;
    list.set_value_unchecked("size", Value::Int(size))?;
    Ok(Value::try_from_object_async(gc, list).await?)
}

async fn create_copy_on_write_array_list<T: Thread + 'static>(
    thread: &Arc<T>,
    values: Vec<Value>,
) -> Result<Value> {
    let array_class = thread.class("[Ljava/lang/Object;").await?;
    let list_class = thread
        .class("java/util/concurrent/CopyOnWriteArrayList")
        .await?;
    let lock_class = thread.class("java/lang/Object").await?;
    let vm = thread.vm()?;
    let gc = vm.garbage_collector();
    let elements =
        Value::try_new_object_async(gc, Reference::try_from((array_class, values))?).await?;
    let lock = Value::try_from_object_async(
        gc,
        Object::new_in_async(thread.vm()?.garbage_collector(), lock_class).await?,
    )
    .await?;
    let mut list = Object::new_in_async(thread.vm()?.garbage_collector(), list_class).await?;
    list.set_value_unchecked("lock", lock)?;
    list.set_value_unchecked("array", elements)?;
    Ok(Value::try_from_object_async(gc, list).await?)
}

async fn create_hashed_set<T: Thread + 'static>(
    thread: &Arc<T>,
    values: Vec<(i32, Value)>,
) -> Result<Value> {
    let hash_set_class = thread.class("java/util/HashSet").await?;
    let present = hash_set_class.static_value("PRESENT")?;
    let entries = values
        .into_iter()
        .map(|(hash, key)| (hash, key, present.clone()))
        .collect();
    let map = create_hashed_map(thread, entries).await?;

    let vm = thread.vm()?;
    let mut set = Object::new_in_async(thread.vm()?.garbage_collector(), hash_set_class).await?;
    set.set_value_unchecked("map", map)?;
    Ok(Value::try_from_object_async(vm.garbage_collector(), set).await?)
}

async fn create_hashed_map<T: Thread + 'static>(
    thread: &Arc<T>,
    entries: Vec<(i32, Value, Value)>,
) -> Result<Value> {
    let map_class = thread.class("java/util/HashMap").await?;
    let vm = thread.vm()?;
    let mut map = Object::new_in_async(thread.vm()?.garbage_collector(), map_class).await?;
    map.set_value_unchecked("loadFactor", Value::Float(0.75))?;
    let map = Value::try_from_object_async(vm.garbage_collector(), map).await?;
    populate_hashed_map(thread, &map, entries).await?;
    Ok(map)
}

async fn populate_hashed_map<T: Thread + 'static>(
    thread: &Arc<T>,
    map: &Value,
    entries: Vec<(i32, Value, Value)>,
) -> Result<()> {
    let size = entries.len();
    if entries.is_empty() {
        return Ok(());
    }

    let node_class = thread.class("java/util/HashMap$Node").await?;
    let node_array_class = thread.class("[Ljava/util/HashMap$Node;").await?;
    let vm = thread.vm()?;
    let gc = vm.garbage_collector();

    let minimum_capacity = size.saturating_mul(4).div_ceil(3).max(1);
    let capacity = minimum_capacity
        .checked_next_power_of_two()
        .unwrap_or(1 << 30)
        .min(1 << 30);
    let table_obj = ristretto_classloader::GcObject::try_new_reference_array_async(
        gc,
        &node_array_class,
        capacity,
    )
    .await?;

    for (hash, key, value) in entries {
        let hash = spread_hash(hash);
        let bucket_index = usize::try_from(hash.cast_unsigned())? & (capacity - 1);
        let next = match table_obj.as_reference()? {
            ristretto_classloader::FlatReference::Array(arr) => {
                arr.get(bucket_index).ok_or_else(|| {
                    ristretto_types::Error::InternalError("invalid hash bucket".to_string())
                })?
            }
            _ => {
                return Err(ristretto_types::Error::InternalError(
                    "invalid hash bucket".to_string(),
                ));
            }
        };
        let mut node = Object::new_in_async(gc, node_class.clone()).await?;
        node.set_value_unchecked("hash", Value::Int(hash))?;
        node.set_value_unchecked("key", key)?;
        node.set_value_unchecked("value", value)?;
        node.set_value_unchecked("next", next)?;
        let node_val = Value::try_from_object_async(gc, node).await?;
        match table_obj.as_reference()? {
            ristretto_classloader::FlatReference::Array(arr) => {
                arr.set(bucket_index, node_val)?;
            }
            _ => {
                return Err(ristretto_types::Error::InternalError(
                    "invalid hash bucket".to_string(),
                ));
            }
        }
    }

    let table = Value::Object(Some(table_obj));
    let mut map_object = map.as_object_mut()?;
    map_object.set_value_unchecked("table", table)?;
    map_object.set_value_unchecked("size", Value::Int(i32::try_from(size)?))?;
    map_object.set_value_unchecked("modCount", Value::Int(0))?;
    map_object.set_value_unchecked(
        "threshold",
        Value::Int(i32::try_from(capacity.saturating_mul(3) / 4)?),
    )?;
    drop(map_object);
    Ok(())
}

fn string_hash_code(value: &str) -> i32 {
    value.encode_utf16().fold(0i32, |hash, character| {
        hash.wrapping_mul(31).wrapping_add(i32::from(character))
    })
}

fn combine_hash_code(hash: i32, value: i32) -> i32 {
    hash.wrapping_mul(43).wrapping_add(value)
}

fn string_set_hash_code<'a>(values: impl IntoIterator<Item = &'a String>) -> i32 {
    values.into_iter().fold(0i32, |hash, value| {
        hash.wrapping_add(string_hash_code(value))
    })
}

fn dotted_string_set_hash_code<'a>(values: impl IntoIterator<Item = &'a String>) -> i32 {
    values.into_iter().fold(0i32, |hash, value| {
        hash.wrapping_add(string_hash_code(&to_dotted(value)))
    })
}

fn requires_modifiers_hash_code(flags: RequiresFlags) -> i32 {
    let mut hash = 0i32;
    if flags.contains(RequiresFlags::TRANSITIVE) {
        hash = hash.wrapping_add(string_hash_code("TRANSITIVE"));
    }
    if flags.contains(RequiresFlags::STATIC_PHASE) {
        hash = hash.wrapping_add(string_hash_code("STATIC"));
    }
    if flags.contains(RequiresFlags::SYNTHETIC) {
        hash = hash.wrapping_add(string_hash_code("SYNTHETIC"));
    }
    if flags.contains(RequiresFlags::MANDATED) {
        hash = hash.wrapping_add(string_hash_code("MANDATED"));
    }
    hash
}

fn requires_hash_code(requires: &Requires) -> i32 {
    let mut hash = combine_hash_code(
        string_hash_code(&requires.name),
        requires_modifiers_hash_code(requires.flags),
    );
    if let Some(version) = &requires.version {
        let version_hash = string_hash_code(version);
        hash = combine_hash_code(hash, version_hash);
        hash = combine_hash_code(hash, version_hash);
    }
    hash
}

fn exports_hash_code(exports: &Exports) -> i32 {
    let source_hash = string_hash_code(&to_dotted(&exports.package));
    let targets_hash = exports.targets.as_ref().map_or(0, string_set_hash_code);
    combine_hash_code(source_hash, targets_hash)
}

fn opens_hash_code(opens: &Opens) -> i32 {
    let source_hash = string_hash_code(&to_dotted(&opens.package));
    let targets_hash = opens.targets.as_ref().map_or(0, string_set_hash_code);
    combine_hash_code(source_hash, targets_hash)
}

fn provides_hash_code(provides: &Provides) -> i32 {
    let providers_hash = provides
        .implementations
        .iter()
        .fold(1i32, |hash, provider| {
            hash.wrapping_mul(31)
                .wrapping_add(string_hash_code(&to_dotted(provider)))
        });
    combine_hash_code(
        string_hash_code(&to_dotted(&provides.service)),
        providers_hash,
    )
}

fn module_descriptor_hash_code(descriptor: &ModuleDescriptor) -> i32 {
    let requires_hash = descriptor.requires.iter().fold(0i32, |hash, requires| {
        hash.wrapping_add(requires_hash_code(requires))
    });
    let exports_hash = descriptor.exports.iter().fold(0i32, |hash, exports| {
        hash.wrapping_add(exports_hash_code(exports))
    });
    let opens_hash = descriptor.opens.iter().fold(0i32, |hash, opens| {
        hash.wrapping_add(opens_hash_code(opens))
    });
    let provides_hash = descriptor.provides.iter().fold(0i32, |hash, provides| {
        hash.wrapping_add(provides_hash_code(provides))
    });
    let version_hash = descriptor.version.as_deref().map_or(0, string_hash_code);
    let main_class_hash = descriptor
        .main_class
        .as_deref()
        .map_or(0, |main_class| string_hash_code(&to_dotted(main_class)));

    let mut hash = string_hash_code(&descriptor.name);
    hash = combine_hash_code(hash, 0); // modifiers
    hash = combine_hash_code(hash, requires_hash);
    hash = combine_hash_code(hash, dotted_string_set_hash_code(&descriptor.packages));
    hash = combine_hash_code(hash, exports_hash);
    hash = combine_hash_code(hash, opens_hash);
    hash = combine_hash_code(hash, dotted_string_set_hash_code(&descriptor.uses));
    hash = combine_hash_code(hash, provides_hash);
    hash = combine_hash_code(hash, version_hash);
    hash = combine_hash_code(hash, version_hash); // rawVersionString
    hash = combine_hash_code(hash, main_class_hash);
    if hash == 0 { -1 } else { hash }
}

async fn value_hash_code<T: Thread + 'static>(thread: &Arc<T>, value: &Value) -> Result<i32> {
    let receiver_class = value.as_object_ref()?.class().clone();
    let object_class = thread.class("java/lang/Object").await?;
    let method = object_class.resolve_method("hashCode", "()I")?;
    let target = receiver_class.select_concrete_method(&method)?;
    let class_name = target.declaring_class.name();

    if class_name == "java/lang/Object" {
        return identity_hash_code(value);
    }

    let result = match thread
        .invoke(class_name, "hashCode()I", std::slice::from_ref(value))
        .await
    {
        Ok(result) => result,
        Err(error) => {
            debug!("Failed to compute hashCode for {class_name}: {error:?}");
            return Err(error);
        }
    }
    .ok_or_else(|| {
        ristretto_types::Error::InternalError("hashCode returned no value".to_string())
    })?;
    Ok(result.as_i32()?)
}

fn identity_hash_code(value: &Value) -> Result<i32> {
    let Value::Object(Some(reference)) = value else {
        return Err(ristretto_types::Error::InternalError(
            "identity hash requires an object".into(),
        ));
    };
    let hash_code = u64::from_ne_bytes(reference.as_handle_i64().to_ne_bytes());
    #[expect(clippy::cast_possible_truncation)]
    let hash_code = (hash_code ^ (hash_code >> 32)) as u32;
    Ok(zerocopy::transmute!(hash_code))
}

fn spread_hash(hash: i32) -> i32 {
    let hash = u32::from_ne_bytes(hash.to_ne_bytes());
    let hash = hash ^ (hash >> 16);
    i32::from_ne_bytes(hash.to_ne_bytes())
}

/// Converts JVM internal name format ('/' separated) to Java dotted format ('.' separated).
fn to_dotted(name: &str) -> String {
    name.replace('/', ".")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_boot() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = boot(Arc::clone(&thread), Parameters::default())
            .await?
            .expect("module layer");
        let object = result.as_object_ref()?;
        let class = object.class();
        assert_eq!("java/lang/ModuleLayer", class.name());
        drop(object);

        let direct_hash = value_hash_code(&thread, &result).await?;
        let invoked_hash = thread
            .invoke(
                "java.lang.Object",
                "hashCode()I",
                std::slice::from_ref(&result),
            )
            .await?
            .expect("hash code")
            .as_i32()?;
        assert_eq!(invoked_hash, direct_hash);

        let vm = thread.vm()?;
        let resolved_configuration = vm.module_system().resolved_configuration_arc();
        for resolved_module in resolved_configuration.modules() {
            let descriptor = vm
                .module_system()
                .get_module(resolved_module.name())
                .and_then(|module| module.module_object)
                .expect("module")
                .as_object_ref()?
                .value("descriptor")?
                .clone();
            descriptor
                .as_object_mut()?
                .set_value_unchecked("hash", Value::Int(0))?;
            let java_hash = thread
                .invoke(
                    "java.lang.module.ModuleDescriptor",
                    "hashCode()I",
                    std::slice::from_ref(&descriptor),
                )
                .await?
                .expect("descriptor hash")
                .as_i32()?;
            assert_eq!(
                module_descriptor_hash_code(resolved_module.descriptor()),
                java_hash,
                "{} descriptor hash",
                resolved_module.name()
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_boot_module_reference_location_and_reader() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let layer = boot(Arc::clone(&thread), Parameters::default())
            .await?
            .expect("module layer");

        let config = vm
            .invoke(
                "java.lang.ModuleLayer",
                "configuration()Ljava/lang/module/Configuration;",
                std::slice::from_ref(&layer),
            )
            .await?
            .expect("configuration");
        let base_name = thread.intern_string("java.base").await?;
        let resolved_opt = vm
            .invoke(
                "java.lang.module.Configuration",
                "findModule(Ljava/lang/String;)Ljava/util/Optional;",
                &[config, base_name],
            )
            .await?
            .expect("optional resolved module");
        let resolved = vm
            .invoke(
                "java.util.Optional",
                "orElseThrow()Ljava/lang/Object;",
                &[resolved_opt],
            )
            .await?
            .expect("resolved module");
        let mref = vm
            .invoke(
                "java.lang.module.ResolvedModule",
                "reference()Ljava/lang/module/ModuleReference;",
                &[resolved],
            )
            .await?
            .expect("module reference");
        let loc_opt = vm
            .invoke(
                "java.lang.module.ModuleReference",
                "location()Ljava/util/Optional;",
                std::slice::from_ref(&mref),
            )
            .await?
            .expect("location optional");
        let loc_uri = vm
            .invoke(
                "java.util.Optional",
                "orElseThrow()Ljava/lang/Object;",
                &[loc_opt],
            )
            .await?
            .expect("location uri");
        let loc_str = vm
            .invoke("java.net.URI", "toString()Ljava/lang/String;", &[loc_uri])
            .await?
            .expect("uri string")
            .as_string()?;
        assert_eq!(loc_str, "jrt:/java.base");

        let reader = vm
            .invoke(
                "java.lang.module.ModuleReference",
                "open()Ljava/lang/module/ModuleReader;",
                &[mref],
            )
            .await?
            .expect("module reader");
        assert!(!reader.is_null());
        let obj_class_name = thread.intern_string("java/lang/Object.class").await?;
        let reader_class = reader.as_object_ref()?.class().name().replace('/', ".");
        let found_opt = vm
            .invoke(
                &reader_class,
                "find(Ljava/lang/String;)Ljava/util/Optional;",
                &[reader.clone(), obj_class_name],
            )
            .await?
            .expect("find optional");
        let found_uri = vm
            .invoke(
                "java.util.Optional",
                "orElseThrow()Ljava/lang/Object;",
                &[found_opt],
            )
            .await?
            .expect("found uri");
        let found_str = vm
            .invoke("java.net.URI", "toString()Ljava/lang/String;", &[found_uri])
            .await?
            .expect("found uri string")
            .as_string()?;
        assert_eq!(found_str, "jrt:/java.base/java/lang/Object.class");
        let _ = vm.invoke(&reader_class, "close()V", &[reader]).await?;
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn test_create_boot_module_reference_non_system_and_fallback() -> Result<()> {
        use ristretto_classloader::module::{ModuleReference, ModuleSource};
        let (_vm, thread) = crate::test::thread().await?;
        let _ = thread.class("jdk/internal/module/ModuleBootstrap").await?;
        let mref_cls = thread
            .class("jdk/internal/module/ModuleReferenceImpl")
            .await?;

        let layer = boot(Arc::clone(&thread), Parameters::default())
            .await?
            .expect("module layer");
        let base_name = thread.intern_string("java.base").await?;
        let base_mod_opt = thread
            .invoke(
                "java.lang.ModuleLayer",
                "findModule(Ljava/lang/String;)Ljava/util/Optional;",
                &[layer, base_name],
            )
            .await?
            .expect("findModule");
        let base_mod = thread
            .invoke(
                "java.util.Optional",
                "orElseThrow()Ljava/lang/Object;",
                &[base_mod_opt],
            )
            .await?
            .expect("base module");
        let java_desc = thread
            .invoke(
                "java.lang.Module",
                "getDescriptor()Ljava/lang/module/ModuleDescriptor;",
                &[base_mod],
            )
            .await?
            .expect("descriptor");

        // 1. Automatic JAR on disk resolved via ModuleFinder.of(Path...)
        let tmp_dir =
            std::env::temp_dir().join(format!("ristretto-modref-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp_dir);
        let jar_path = tmp_dir.join("demoauto.jar");
        let empty_zip: [u8; 22] = [
            0x50, 0x4b, 0x05, 0x06, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        std::fs::write(&jar_path, empty_zip)?;
        let rm_jar = ResolvedModule::new(ModuleReference::automatic(
            ModuleDescriptor::new("demoauto".to_string()),
            jar_path.clone(),
        ));
        let jar_mref =
            create_boot_module_reference(&thread, &rm_jar, Some(&java_desc), &mref_cls).await?;
        assert!(!jar_mref.is_null());

        // 2. Non-existent disk path falls back to ModuleReferenceImpl with file: URI
        let missing_path = tmp_dir.join("missing.jar");
        let rm_missing = ResolvedModule::new(ModuleReference::new(
            ModuleDescriptor::new("missing.mod".to_string()),
            ModuleSource::ModulePath,
            Some(missing_path),
        ));
        let file_mref =
            create_boot_module_reference(&thread, &rm_missing, Some(&java_desc), &mref_cls).await?;
        assert!(!file_mref.is_null());

        // 3. Non-system module with no location falls back to direct ModuleReferenceImpl allocation
        let rm_noloc = ResolvedModule::new(ModuleReference::new(
            ModuleDescriptor::new("synthetic.mod".to_string()),
            ModuleSource::Synthetic,
            None,
        ));
        let fallback_mref =
            create_boot_module_reference(&thread, &rm_noloc, Some(&java_desc), &mref_cls).await?;
        assert!(!fallback_mref.is_null());

        let _ = std::fs::remove_dir_all(&tmp_dir);
        Ok(())
    }

    #[test]
    fn test_default_native_access_system_module_allowlist() {
        assert!(is_default_native_access_system_module("java.base", 25));
        assert!(is_default_native_access_system_module("java.desktop", 25));
        assert!(is_default_native_access_system_module("jdk.net", 25));
        assert!(!is_default_native_access_system_module("java.logging", 25));
        assert!(!is_default_native_access_system_module("java.sql", 25));
        assert!(!is_default_native_access_system_module("java.xml", 25));
        assert!(!is_default_native_access_system_module("java.net.http", 25));
        assert!(!is_default_native_access_system_module(
            "jdk.httpserver",
            25
        ));

        assert!(is_default_native_access_system_module("java.base", 21));
        assert!(is_default_native_access_system_module(
            "jdk.incubator.foreign",
            17
        ));
        assert!(!is_default_native_access_system_module(
            "jdk.incubator.foreign",
            25
        ));
        assert!(!is_default_native_access_system_module("java.desktop", 21));
        assert!(!is_default_native_access_system_module("jdk.net", 21));
    }

    #[tokio::test]
    async fn test_create_module_objects_reuses_placeholder_and_preserves_identity() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let module_class = thread.class("java/lang/Module").await?;
        let layer_class = thread.class("java/lang/ModuleLayer").await?;
        let layer_value =
            Value::try_from_object_async(gc, Object::new_in_async(gc, layer_class).await?).await?;

        // Simulate an early-bootstrap placeholder Module (`layer == null`) for a synthetic module.
        let mut placeholder_obj = Object::new_in_async(gc, module_class.clone()).await?;
        let mod_name = "test.bootstrap.placeholder";
        let name_str = thread.intern_string(mod_name).await?;
        placeholder_obj.set_value_unchecked("name", name_str)?;
        placeholder_obj.set_value_unchecked("loader", Value::Object(None))?;
        let placeholder_val = Value::try_from_object_async(gc, placeholder_obj).await?;

        let mut defined = DefinedModule::new(mod_name.to_string(), false);
        defined.module_object = Some(placeholder_val.clone());
        vm.module_system().define_module(defined);

        let mut modules = std::collections::BTreeMap::new();
        modules.insert(
            mod_name.to_string(),
            ResolvedModule::new(ristretto_classloader::module::ModuleReference::new(
                ModuleDescriptor::new(mod_name.to_string()),
                ModuleSource::System,
                None,
            )),
        );
        let config = ResolvedConfiguration::new(
            modules,
            ahash::AHashMap::new(),
            ahash::AHashMap::new(),
            ahash::AHashMap::new(),
        );

        let java_descriptors = HashMap::new();
        let (_, module_map) = create_module_objects(
            &thread,
            &config,
            &module_class,
            &java_descriptors,
            &layer_value,
        )
        .await?;

        let canonical = module_map.get(mod_name).expect("canonical module");
        let same_ptr = match (&placeholder_val, canonical) {
            (Value::Object(Some(a)), Value::Object(Some(b))) => a.ptr_eq(b),
            _ => false,
        };
        assert!(
            same_ptr,
            "create_module_objects should reuse early-bootstrap placeholder Module in place"
        );
        let assigned_layer = canonical.as_object_ref()?.value("layer")?;
        assert!(
            !assigned_layer.is_null(),
            "reused placeholder Module should now carry the boot layer"
        );

        // Once the Module already has a non-null layer, a subsequent call allocates a fresh Module.
        let (_, second_map) = create_module_objects(
            &thread,
            &config,
            &module_class,
            &java_descriptors,
            &layer_value,
        )
        .await?;
        let second = second_map.get(mod_name).expect("second module");
        let reused_populated = match (canonical, second) {
            (Value::Object(Some(a)), Value::Object(Some(b))) => a.ptr_eq(b),
            _ => false,
        };
        assert!(
            !reused_populated,
            "create_module_objects should not mutate a Module that already has a layer"
        );
        Ok(())
    }
}
