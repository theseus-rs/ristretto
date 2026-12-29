use ahash::{AHashMap, AHashSet};
use parking_lot::Mutex;
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::{ClassLoader, Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::ModuleAccess;
use ristretto_types::Parameters;
use ristretto_types::Thread;
use ristretto_types::VM;
use ristretto_types::{JavaObject, Result};
use std::sync::Arc;
use tokio::sync::Notify;

struct BootModuleReferenceState {
    loaded: Mutex<AHashSet<String>>,
    loading: Mutex<AHashMap<String, (u64, Arc<Notify>)>>,
}

/// Ensure that a system module's `ModuleReference` has been loaded into `ClassLoaders.bootLoader()`.
///
/// Ristretto's `ModuleBootstrap.boot()` constructs the boot `ModuleLayer` directly without calling
/// `BuiltinClassLoader.loadModule()` for every system module at startup. Loading module references
/// lazily on first resource lookup avoids startup overhead while keeping `Class.getResource()`,
/// `Module.getResourceAsStream()`, and `BootLoader.findResource()` working across all JDK modules.
pub(crate) async fn ensure_boot_module_reference<T: Thread + 'static>(
    thread: &Arc<T>,
    module_name: &str,
) -> Result<()> {
    let vm = thread.vm()?;
    let state = vm
        .resource_manager()
        .get_or_init(|| BootModuleReferenceState {
            loaded: Mutex::new(AHashSet::default()),
            loading: Mutex::new(AHashMap::default()),
        })?;
    let current_thread_id = thread.id();

    let notify = loop {
        if state.loaded.lock().contains(module_name) {
            return Ok(());
        }
        let existing_waiter = {
            let mut loading = state.loading.lock();
            if state.loaded.lock().contains(module_name) {
                return Ok(());
            }
            if let Some((owner_thread_id, notify)) = loading.get(module_name) {
                if *owner_thread_id == current_thread_id {
                    return Ok(());
                }
                Some(notify.clone())
            } else {
                let notify = Arc::new(Notify::new());
                loading.insert(module_name.to_string(), (current_thread_id, notify.clone()));
                break notify;
            }
        };
        if let Some(waiter) = existing_waiter {
            waiter.notified().await;
        }
    };

    let result = register_boot_module_reference(thread, module_name).await;
    if result.is_ok() {
        state.loaded.lock().insert(module_name.to_string());
    }
    state.loading.lock().remove(module_name);
    notify.notify_waiters();
    result
}

async fn register_boot_module_reference<T: Thread + 'static>(
    thread: &Arc<T>,
    module_name: &str,
) -> Result<()> {
    let boot_loader = thread
        .try_invoke(
            "jdk.internal.loader.ClassLoaders",
            "bootLoader()Ljdk/internal/loader/BuiltinClassLoader;",
            &[] as &[Value],
        )
        .await?;
    if boot_loader.is_null() {
        return Ok(());
    }

    let module_name_value = module_name.to_object(thread.as_ref()).await?;
    let name_to_module = boot_loader.as_object_ref()?.value("nameToModule")?;
    if !name_to_module.is_null() {
        let map_class = name_to_module
            .as_object_ref()?
            .class()
            .name()
            .replace('/', ".");
        let already_loaded = thread
            .try_invoke(
                &map_class,
                "containsKey(Ljava/lang/Object;)Z",
                &[name_to_module, module_name_value.clone()],
            )
            .await?
            .as_bool()?;
        if already_loaded {
            return Ok(());
        }
    }

    let system_finder = thread
        .try_invoke(
            "java.lang.module.ModuleFinder",
            "ofSystem()Ljava/lang/module/ModuleFinder;",
            &[] as &[Value],
        )
        .await?;
    if system_finder.is_null() {
        return Ok(());
    }

    let finder_class = system_finder
        .as_object_ref()?
        .class()
        .name()
        .replace('/', ".");
    let module_ref = thread
        .try_invoke(
            &finder_class,
            "find(Ljava/lang/String;)Ljava/util/Optional;",
            &[system_finder, module_name_value],
        )
        .await?;
    if module_ref.is_null() {
        return Ok(());
    }

    let module_ref = thread
        .try_invoke(
            "java.util.Optional",
            "orElse(Ljava/lang/Object;)Ljava/lang/Object;",
            &[module_ref, Value::Object(None)],
        )
        .await?;
    if module_ref.is_null() {
        return Ok(());
    }

    thread
        .invoke(
            "jdk.internal.loader.BuiltinClassLoader",
            "loadModule(Ljava/lang/module/ModuleReference;)V",
            &[boot_loader, module_ref],
        )
        .await?;
    Ok(())
}

/// Get the boot class loader for the current thread.
async fn boot_class_loader<T: Thread + 'static>(thread: &Arc<T>) -> Result<Arc<ClassLoader>> {
    let vm = thread.vm()?;
    let class_loader = vm.class_loader().read().await.clone();
    let mut current_class_loader = class_loader;
    while let Some(parent) = current_class_loader.parent().await {
        current_class_loader = parent;
    }
    Ok(current_class_loader)
}

#[intrinsic_method(
    "jdk/internal/loader/BootLoader.getSystemPackageLocation(Ljava/lang/String;)Ljava/lang/String;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_system_package_location<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let package_name = parameters.pop()?.as_string()?;
    let vm = thread.vm()?;

    // Use resolved module configuration to find which module contains this package
    let resolved_config = vm.module_system().resolved_configuration();
    let pkg_internal = package_name.replace('.', "/");
    if let Some(module_name) = resolved_config.find_module_for_package(&pkg_internal) {
        let location = ["jrt:/", module_name].concat().to_object(&thread).await?;
        return Ok(Some(location));
    }

    // Package not found
    Ok(Some(Value::Object(None)))
}

#[intrinsic_method(
    "jdk/internal/loader/BootLoader.getSystemPackageNames()[Ljava/lang/String;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_system_package_names<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;

    // Return packages from classes that have actually been loaded by the boot class loader.
    // This matches JDK behavior where BootLoader tracks packages from defineClass calls;
    // packages are only included once a class from that package has been loaded.
    let boot_class_loader = boot_class_loader(&thread).await?;
    let loaded_classes = boot_class_loader.loaded_classes().await;
    let mut package_set = AHashSet::default();

    for class in &loaded_classes {
        let name = class.name();
        // Skip array classes; their names start with '[' and should not be treated as packages
        if name.starts_with('[') {
            continue;
        }
        if let Some((package, _)) = name.rsplit_once('/') {
            package_set.insert(package.replace('/', "."));
        }
    }

    let mut package_names: Vec<String> = package_set.into_iter().collect();
    package_names.sort();

    let mut string_objects = Vec::with_capacity(package_names.len());
    for package_name in package_names {
        let string_object = package_name.to_object(&thread).await?;
        string_objects.push(string_object);
    }

    let string_class = thread.class("[Ljava/lang/String;").await?;
    let reference = Reference::try_from((string_class, string_objects))?;
    let package_names = Value::try_new_object_async(vm.garbage_collector(), reference).await?;
    Ok(Some(package_names))
}

#[intrinsic_method(
    "jdk/internal/loader/BootLoader.findResource(Ljava/lang/String;Ljava/lang/String;)Ljava/net/URL;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn find_resource<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let resource_name_value = parameters.pop()?;
    let module_name_value = parameters.pop()?;
    if !module_name_value.is_null() {
        let module_name = module_name_value.as_string()?;
        ensure_boot_module_reference(&thread, &module_name).await?;
    }
    let boot_loader = thread
        .try_invoke(
            "jdk.internal.loader.ClassLoaders",
            "bootLoader()Ljdk/internal/loader/BuiltinClassLoader;",
            &[] as &[Value],
        )
        .await?;
    if boot_loader.is_null() {
        return Ok(Some(Value::Object(None)));
    }
    let url = thread
        .try_invoke(
            "jdk.internal.loader.BuiltinClassLoader",
            "findResource(Ljava/lang/String;Ljava/lang/String;)Ljava/net/URL;",
            &[boot_loader, module_name_value, resource_name_value],
        )
        .await?;
    Ok(Some(url))
}

#[intrinsic_method(
    "jdk/internal/loader/BootLoader.findResourceAsStream(Ljava/lang/String;Ljava/lang/String;)Ljava/io/InputStream;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn find_resource_as_stream<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let resource_name = parameters.pop()?.as_string()?;
    let module_name = parameters.pop()?.as_string()?;
    let class_loader = boot_class_loader(&thread).await?;
    let Some(bytes) = class_loader
        .class_path()
        .read_resource(Some(&module_name), &resource_name)
        .await?
    else {
        return Ok(Some(Value::Object(None)));
    };

    let vm = thread.vm()?;
    let bytes = bytes.into_iter().map(u8::cast_signed).collect::<Vec<_>>();
    let bytes = Value::try_new_object_async(vm.garbage_collector(), Reference::from(bytes)).await?;
    let stream = thread
        .object("java/io/ByteArrayInputStream", "[B", &[bytes])
        .await?;
    Ok(Some(stream))
}

#[intrinsic_method(
    "jdk/internal/loader/BootLoader.setBootLoaderUnnamedModule0(Ljava/lang/Module;)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn set_boot_loader_unnamed_module_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let module = parameters.pop()?;
    let vm = thread.vm()?;
    vm.module_system().set_boot_unnamed_module(module);
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_get_system_package_location() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let package_name = "java.lang".to_object(&thread).await?;
        let parameters = Parameters::new(vec![package_name]);
        let result = get_system_package_location(thread, parameters).await?;
        let location = result.expect("location").as_string()?;
        assert!(location.starts_with("jrt:/"));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_system_package_names() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_system_package_names(thread, Parameters::default()).await?;
        let package_name_objects: Vec<Value> = result.expect("package names").try_into()?;
        let mut package_names = Vec::new();

        for package_name_object in package_name_objects {
            let package_name = package_name_object.as_string()?;
            package_names.push(package_name);
        }

        assert!(package_names.contains(&"java.lang".to_string()));
        // The count depends on how many classes the boot loader has loaded in this test context
        assert_ne!(package_names, [] as [String; 0]);
        Ok(())
    }

    #[tokio::test]
    async fn test_find_resource() -> Result<()> {
        let (vm, _thread) = crate::test::thread().await?;
        let url = vm
            .try_invoke(
                "jdk.internal.loader.BootLoader",
                "findResource(Ljava/lang/String;Ljava/lang/String;)Ljava/net/URL;",
                &["java.base", "java/lang/String.class"],
            )
            .await?;
        assert!(!url.is_null());
        let javadoc_url = vm
            .try_invoke(
                "jdk.internal.loader.BootLoader",
                "findResource(Ljava/lang/String;Ljava/lang/String;)Ljava/net/URL;",
                &[
                    "jdk.javadoc",
                    "jdk/javadoc/internal/doclets/formats/html/resources/fonts/dejavu.css",
                ],
            )
            .await?;
        assert!(!javadoc_url.is_null());
        Ok(())
    }

    #[tokio::test]
    async fn test_find_resource_as_stream() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let module_name = "java.base".to_object(&thread).await?;
        let resource_name = "java/lang/String.class".to_object(&thread).await?;
        let parameters = Parameters::new(vec![module_name, resource_name]);
        let result = find_resource_as_stream(thread, parameters).await?;
        assert!(!result.expect("stream").is_null());
        Ok(())
    }

    #[tokio::test]
    async fn test_set_boot_loader_unnamed_module_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let parameters = Parameters::new(vec![Value::Object(None)]);
        let result = set_boot_loader_unnamed_module_0(thread, parameters)?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_bootloader_missing_package_resource_and_module_cache() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;

        // Missing package location => null
        let missing_pkg = "com.nonexistent.ristretto.pkg".to_object(&thread).await?;
        let loc =
            get_system_package_location(thread.clone(), Parameters::new(vec![missing_pkg])).await?;
        assert_eq!(loc, Some(Value::Object(None)));

        // Missing resource as stream => null
        let mod_name = "java.base".to_object(&thread).await?;
        let missing_res = "does/not/exist.txt".to_object(&thread).await?;
        let stream =
            find_resource_as_stream(thread.clone(), Parameters::new(vec![mod_name, missing_res]))
                .await?;
        assert_eq!(stream, Some(Value::Object(None)));

        // find_resource with null module name + missing resource
        let res_name = "no/such/resource".to_object(&thread).await?;
        let url = find_resource(
            thread.clone(),
            Parameters::new(vec![Value::Object(None), res_name]),
        )
        .await?;
        assert_eq!(url, Some(Value::Object(None)));

        // ensure_boot_module_reference: twice for same module (hits cache) and unknown module
        ensure_boot_module_reference(&thread, "java.logging").await?;
        ensure_boot_module_reference(&thread, "java.logging").await?;
        ensure_boot_module_reference(&thread, "nonexistent.module.xyz").await?;
        Ok(())
    }
}
