use ahash::AHashSet;
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::{Equal, GreaterThan, GreaterThanOrEqual};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::ModuleAccess;
use ristretto_types::Thread;
use ristretto_types::VM;
use ristretto_types::{ALL_UNNAMED, DefinedModule};
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

/// Helper function to get the module name from a Module object.
/// Returns None if the module is null (representing the unnamed module).
fn get_module_name(module_value: &Value) -> Result<Option<String>> {
    if module_value.is_null() {
        return Ok(None);
    }
    let module_ref = module_value.as_object_ref()?;
    let name_value = module_ref.value("name")?;
    if name_value.is_null() {
        Ok(None)
    } else {
        Ok(Some(name_value.as_string()?))
    }
}

/// Adds an export from the source module to the target module.
///
/// This is the native implementation of `Module.addExports0(Module, String, Module)`.
/// It updates the module's exports to allow the target module to access the specified package.
#[intrinsic_method(
    "java/lang/Module.addExports0(Ljava/lang/Module;Ljava/lang/String;Ljava/lang/Module;)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn add_exports_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    // Parameters: Module from, String pn, Module to
    // These are static method parameters in reverse order
    let to_module = parameters.pop()?;
    let package_name = parameters.pop()?;
    let from_module = parameters.pop()?;

    // Get the module names
    let from_name = get_module_name(&from_module)?;
    let to_name = get_module_name(&to_module)?;
    let package = if package_name.is_null() {
        None
    } else {
        Some(package_name.as_string()?)
    };

    // Update the module system if we have valid module and package names
    if let (Some(from), Some(pkg)) = (from_name, package) {
        let vm = thread.vm()?;
        let target = to_name.as_deref();
        vm.module_system().add_export(&from, &pkg, target);
    }

    Ok(None)
}

/// Adds an unqualified export from the source module.
///
/// This is the native implementation of `Module.addExportsToAll0(Module, String)`.
/// It updates the module's exports to allow all modules to access the specified package.
#[intrinsic_method(
    "java/lang/Module.addExportsToAll0(Ljava/lang/Module;Ljava/lang/String;)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn add_exports_to_all_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    // Parameters: Module from, String pn
    let package_name = parameters.pop()?;
    let from_module = parameters.pop()?;

    let from_name = get_module_name(&from_module)?;
    let package = if package_name.is_null() {
        None
    } else {
        Some(package_name.as_string()?)
    };

    // Update the module system to add an unqualified export
    if let (Some(from), Some(pkg)) = (from_name, package) {
        let vm = thread.vm()?;
        vm.module_system().add_export_to_all(&from, &pkg);
    }

    Ok(None)
}

/// Adds an export from the source module to all unnamed modules.
///
/// This is the native implementation of `Module.addExportsToAllUnnamed0(Module, String)`.
/// It updates the module's exports to allow the unnamed module (classpath code) to access
/// the specified package.
#[intrinsic_method(
    "java/lang/Module.addExportsToAllUnnamed0(Ljava/lang/Module;Ljava/lang/String;)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn add_exports_to_all_unnamed_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    // Parameters: Module from, String pn
    let package_name = parameters.pop()?;
    let from_module = parameters.pop()?;

    let from_name = get_module_name(&from_module)?;
    let package = if package_name.is_null() {
        None
    } else {
        Some(package_name.as_string()?)
    };

    // Update the module system to add an export to ALL-UNNAMED
    if let (Some(from), Some(pkg)) = (from_name, package) {
        let vm = thread.vm()?;
        vm.module_system().add_export_to_all_unnamed(&from, &pkg);
    }

    Ok(None)
}

/// Adds a read edge from the source module to the target module.
///
/// This is the native implementation of `Module.addReads0(Module, Module)`.
/// After this call, `from_module` can read `to_module`.
#[intrinsic_method(
    "java/lang/Module.addReads0(Ljava/lang/Module;Ljava/lang/Module;)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn add_reads_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    // Parameters: Module from, Module to
    let to_module = parameters.pop()?;
    let from_module = parameters.pop()?;

    let from_name = get_module_name(&from_module)?;
    let to_name = get_module_name(&to_module)?;

    // Update the module system to add a read edge
    if let Some(from) = from_name {
        let vm = thread.vm()?;
        // Use ALL-UNNAMED if target is the unnamed module
        let target = to_name.as_deref().unwrap_or(ALL_UNNAMED);
        vm.module_system().add_read(&from, target);
    }

    Ok(None)
}

/// Helper to extract packages from a String[] or Object[] array.
fn extract_packages(packages_value: &Value) -> Result<AHashSet<String>> {
    let mut packages = AHashSet::default();
    if packages_value.is_null() {
        return Ok(packages);
    }

    let (_class, elements) = packages_value.as_class_vec_ref()?;

    for element in &elements {
        if !element.is_null() {
            let pkg_name = element.as_string()?;
            packages.insert(pkg_name);
        }
    }

    Ok(packages)
}

/// Defines a module (Java 11 version with String[] packages).
///
/// This is the native implementation of `Module.defineModule0` for Java 11.
/// It registers the module with the VM and sets up its initial state.
#[intrinsic_method(
    "java/lang/Module.defineModule0(Ljava/lang/Module;ZLjava/lang/String;Ljava/lang/String;[Ljava/lang/String;)V",
    Equal(JAVA_11)
)]
pub fn define_module_0_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    // Parameters: Module module, boolean isOpen, String version, String location, String[] packages
    let packages_value = parameters.pop()?; // String[]
    let location_value = parameters.pop()?; // String
    let version_value = parameters.pop()?; // String
    let is_open = parameters.pop_bool()?; // boolean
    let module = parameters.pop()?; // Module

    let module_name = get_module_name(&module)?;

    if let Some(name) = module_name {
        let version = if version_value.is_null() {
            None
        } else {
            Some(version_value.as_string()?)
        };

        let location = if location_value.is_null() {
            None
        } else {
            Some(location_value.as_string()?)
        };

        let packages = extract_packages(&packages_value)?;

        let mut defined_module = DefinedModule::new(name, is_open);
        defined_module.version = version;
        defined_module.location = location;
        defined_module.packages = packages;
        let vm = thread.vm()?;
        ristretto_types::ClassRegistry::for_vm(&*vm)?.register_module_packages(
            vm.garbage_collector(),
            &module,
            defined_module.packages.iter(),
        )?;
        defined_module.module_object = Some(module);
        vm.module_system().define_module(defined_module);
    }

    Ok(None)
}

/// Defines a module (Java 12+ version with Object[] packages).
///
/// This is the native implementation of `Module.defineModule0` for Java 12+.
/// The packages array contains String objects (changed from String[] for consistency).
#[intrinsic_method(
    "java/lang/Module.defineModule0(Ljava/lang/Module;ZLjava/lang/String;Ljava/lang/String;[Ljava/lang/Object;)V",
    GreaterThan(JAVA_11)
)]
pub fn define_module_0_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    // Parameters: Module module, boolean isOpen, String version, String location, Object[] packages
    let packages_value = parameters.pop()?; // Object[]
    let location_value = parameters.pop()?; // String
    let version_value = parameters.pop()?; // String
    let is_open = parameters.pop_bool()?; // boolean
    let module = parameters.pop()?; // Module

    let module_name = get_module_name(&module)?;

    if let Some(name) = module_name {
        let version = if version_value.is_null() {
            None
        } else {
            Some(version_value.as_string()?)
        };

        let location = if location_value.is_null() {
            None
        } else {
            Some(location_value.as_string()?)
        };

        let packages = extract_packages(&packages_value)?;

        let mut defined_module = DefinedModule::new(name, is_open);
        defined_module.version = version;
        defined_module.location = location;
        defined_module.packages = packages;
        let vm = thread.vm()?;
        ristretto_types::ClassRegistry::for_vm(&*vm)?.register_module_packages(
            vm.garbage_collector(),
            &module,
            defined_module.packages.iter(),
        )?;
        defined_module.module_object = Some(module);
        vm.module_system().define_module(defined_module);
    }

    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_add_exports_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let mut parameters = Parameters::default();
        // Push parameters in reverse order (from, pn, to)
        parameters.push(Value::Object(None)); // from module (null = unnamed)
        parameters.push(Value::Object(None)); // package name (null)
        parameters.push(Value::Object(None)); // to module (null = unnamed)
        let result = add_exports_0(thread, parameters);
        assert!(result.is_ok());
        assert!(result.unwrap().is_none());
    }

    #[tokio::test]
    async fn test_add_exports_to_all_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let mut parameters = Parameters::default();
        // Push parameters in reverse order (from, pn)
        parameters.push(Value::Object(None)); // from module (null = unnamed)
        parameters.push(Value::Object(None)); // package name (null)
        let result = add_exports_to_all_0(thread, parameters);
        assert!(result.is_ok());
        assert!(result.unwrap().is_none());
    }

    #[tokio::test]
    async fn test_add_exports_to_all_unnamed_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let mut parameters = Parameters::default();
        // Push parameters in reverse order (from, pn)
        parameters.push(Value::Object(None)); // from module (null = unnamed)
        parameters.push(Value::Object(None)); // package name (null)
        let result = add_exports_to_all_unnamed_0(thread, parameters);
        assert!(result.is_ok());
        assert!(result.unwrap().is_none());
    }

    #[tokio::test]
    async fn test_add_reads_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let mut parameters = Parameters::default();
        // Push parameters in reverse order (from, to)
        parameters.push(Value::Object(None)); // from module (null = unnamed)
        parameters.push(Value::Object(None)); // to module (null = unnamed)
        let result = add_reads_0(thread, parameters);
        assert!(result.is_ok());
        assert!(result.unwrap().is_none());
    }

    #[tokio::test]
    async fn test_define_module_0_0() {
        let (_vm, thread) = crate::test::java11_thread().await.expect("thread");
        let mut parameters = Parameters::default();
        // Push parameters in reverse order: module, isOpen, version, location, packages
        parameters.push(Value::Object(None)); // module
        parameters.push(Value::Int(0)); // isOpen = false
        parameters.push(Value::Object(None)); // version
        parameters.push(Value::Object(None)); // location
        parameters.push(Value::Object(None)); // packages
        let result = define_module_0_0(thread, parameters);
        assert!(result.is_ok());
        assert!(result.unwrap().is_none());
    }

    #[tokio::test]
    async fn test_define_module_0_1() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let mut parameters = Parameters::default();
        // Push parameters in reverse order: module, isOpen, version, location, packages
        parameters.push(Value::Object(None)); // module
        parameters.push(Value::Int(0)); // isOpen = false
        parameters.push(Value::Object(None)); // version
        parameters.push(Value::Object(None)); // location
        parameters.push(Value::Object(None)); // packages
        let result = define_module_0_1(thread, parameters);
        assert!(result.is_ok());
        assert!(result.unwrap().is_none());
    }

    #[tokio::test]
    async fn test_get_module_name_null() {
        let result = get_module_name(&Value::Object(None));
        assert!(result.is_ok());
        assert!(result.unwrap().is_none());
    }

    #[tokio::test]
    async fn test_module_define_exports_and_reads_with_named_modules() -> Result<()> {
        use ristretto_classloader::{Object, Reference};
        use ristretto_types::JavaObject;

        // Java 11: define_module_0_0 with String[] packages, version, location
        let (vm11, thread11) = crate::test::java11_thread().await?;
        let gc11 = vm11.garbage_collector();
        let mod_cls11 = thread11.class("java/lang/Module").await?;
        let mod_a11 = Value::from_object(gc11, Object::new(mod_cls11.clone())?);
        mod_a11
            .as_object_mut()?
            .set_value("name", "mod.a".to_object(&thread11).await?)?;
        let unnamed11 = Value::from_object(gc11, Object::new(mod_cls11)?);
        assert_eq!(get_module_name(&unnamed11)?, None);
        assert_eq!(get_module_name(&mod_a11)?.as_deref(), Some("mod.a"));

        let str_arr11 = thread11.class("[Ljava/lang/String;").await?;
        let pkgs11 = Value::new_object(
            gc11,
            Reference::try_from((
                str_arr11,
                vec![
                    "com/example/a".to_object(&thread11).await?,
                    Value::Object(None),
                ],
            ))?,
        );
        let p11 = Parameters::new(vec![
            mod_a11,
            Value::from(true),
            "1.0".to_object(&thread11).await?,
            "jrt:/mod.a".to_object(&thread11).await?,
            pkgs11,
        ]);
        assert_eq!(define_module_0_0(thread11, p11)?, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_module_define_exports_and_reads_java25() -> Result<()> {
        use ristretto_classloader::{Object, Reference};
        use ristretto_types::JavaObject;
        // Java 25: define_module_0_1 + exports + reads
        let (vm25, thread25) = crate::test::java25_thread().await?;
        let gc25 = vm25.garbage_collector();
        let mod_cls25 = thread25.class("java/lang/Module").await?;
        let mod_a = Value::from_object(gc25, Object::new(mod_cls25.clone())?);
        mod_a
            .as_object_mut()?
            .set_value("name", "mod.one".to_object(&thread25).await?)?;
        let mod_b = Value::from_object(gc25, Object::new(mod_cls25)?);
        mod_b
            .as_object_mut()?
            .set_value("name", "mod.two".to_object(&thread25).await?)?;
        let obj_arr = thread25.class("[Ljava/lang/Object;").await?;
        let pkgs = Value::new_object(
            gc25,
            Reference::try_from((obj_arr, vec!["com/example/one".to_object(&thread25).await?]))?,
        );
        let p25 = Parameters::new(vec![
            mod_a.clone(),
            Value::from(false),
            "2.0".to_object(&thread25).await?,
            "jrt:/mod.one".to_object(&thread25).await?,
            pkgs,
        ]);
        assert_eq!(define_module_0_1(thread25.clone(), p25)?, None);

        let pkg = "com/example/one".to_object(&thread25).await?;
        assert_eq!(
            add_exports_0(
                thread25.clone(),
                Parameters::new(vec![mod_a.clone(), pkg.clone(), mod_b.clone()]),
            )?,
            None
        );
        assert_eq!(
            add_exports_to_all_0(
                thread25.clone(),
                Parameters::new(vec![mod_a.clone(), pkg.clone()]),
            )?,
            None
        );
        assert_eq!(
            add_exports_to_all_unnamed_0(
                thread25.clone(),
                Parameters::new(vec![mod_a.clone(), pkg]),
            )?,
            None
        );
        assert_eq!(
            add_reads_0(thread25, Parameters::new(vec![mod_a, mod_b]))?,
            None
        );
        Ok(())
    }
}
