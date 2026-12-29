use crate::DefinedModule;
use crate::Error::InternalError;
use crate::Result;
use crate::thread::Thread;
use ristretto_classfile::{CONSTRUCTOR_NAME, JAVA_8, JAVA_25, JavaStr};
use ristretto_classloader::{Class, ClassLoader, ClassLoaderType, Object, Value};
use std::sync::Arc;

/// Trait for converting a Rust value to a Java object.  Converts to objects of the primitive
/// wrapper, classes, and strings.
pub trait JavaObject {
    #[expect(async_fn_in_trait)]
    async fn to_object(&self, thread: &Thread) -> Result<Value>;
}

impl JavaObject for bool {
    async fn to_object(&self, thread: &Thread) -> Result<Value> {
        let value = Value::from(*self);
        let result = thread
            .try_invoke(
                "java.lang.Boolean",
                "valueOf(Z)Ljava/lang/Boolean;",
                &[value],
            )
            .await?;
        Ok(result)
    }
}

impl JavaObject for char {
    async fn to_object(&self, thread: &Thread) -> Result<Value> {
        let value = Value::from(*self);
        let result = thread
            .try_invoke(
                "java.lang.Character",
                "valueOf(C)Ljava/lang/Character;",
                &[value],
            )
            .await?;
        Ok(result)
    }
}

impl JavaObject for i8 {
    async fn to_object(&self, thread: &Thread) -> Result<Value> {
        let value = Value::from(*self);
        let result = thread
            .try_invoke("java.lang.Byte", "valueOf(B)Ljava/lang/Byte;", &[value])
            .await?;
        Ok(result)
    }
}

impl JavaObject for u8 {
    async fn to_object(&self, thread: &Thread) -> Result<Value> {
        let value: i8 = zerocopy::transmute!(*self);
        value.to_object(thread).await
    }
}

impl JavaObject for i16 {
    async fn to_object(&self, thread: &Thread) -> Result<Value> {
        let value = Value::from(*self);
        let result = thread
            .try_invoke("java.lang.Short", "valueOf(S)Ljava/lang/Short;", &[value])
            .await?;
        Ok(result)
    }
}

impl JavaObject for u16 {
    async fn to_object(&self, thread: &Thread) -> Result<Value> {
        let value: i16 = zerocopy::transmute!(*self);
        value.to_object(thread).await
    }
}

impl JavaObject for i32 {
    async fn to_object(&self, thread: &Thread) -> Result<Value> {
        let value = Value::from(*self);
        let result = thread
            .try_invoke(
                "java.lang.Integer",
                "valueOf(I)Ljava/lang/Integer;",
                &[value],
            )
            .await?;
        Ok(result)
    }
}

impl JavaObject for u32 {
    async fn to_object(&self, thread: &Thread) -> Result<Value> {
        let value: i32 = zerocopy::transmute!(*self);
        value.to_object(thread).await
    }
}

impl JavaObject for i64 {
    async fn to_object(&self, thread: &Thread) -> Result<Value> {
        let value = Value::from(*self);
        let result = thread
            .try_invoke("java.lang.Long", "valueOf(J)Ljava/lang/Long;", &[value])
            .await?;
        Ok(result)
    }
}

impl JavaObject for u64 {
    async fn to_object(&self, thread: &Thread) -> Result<Value> {
        let value: i64 = zerocopy::transmute!(*self);
        value.to_object(thread).await
    }
}

impl JavaObject for isize {
    async fn to_object(&self, thread: &Thread) -> Result<Value> {
        let value = *self as i64;
        value.to_object(thread).await
    }
}

impl JavaObject for usize {
    async fn to_object(&self, thread: &Thread) -> Result<Value> {
        let value = *self as u64;
        value.to_object(thread).await
    }
}

impl JavaObject for f32 {
    async fn to_object(&self, thread: &Thread) -> Result<Value> {
        let value = Value::from(*self);
        let result = thread
            .try_invoke("java.lang.Float", "valueOf(F)Ljava/lang/Float;", &[value])
            .await?;
        Ok(result)
    }
}

impl JavaObject for f64 {
    async fn to_object(&self, thread: &Thread) -> Result<Value> {
        let value = Value::from(*self);
        let result = thread
            .try_invoke("java.lang.Double", "valueOf(D)Ljava/lang/Double;", &[value])
            .await?;
        Ok(result)
    }
}

#[inline]
async fn cached_string_class(thread: &Thread, vm: &crate::VM) -> Result<Arc<Class>> {
    if let Some(class) = vm.cached_string_class() {
        return Ok(Arc::clone(class));
    }
    let class = thread.class("java.lang.String").await?;
    if class.is_initialized()? {
        vm.cache_string_class(Arc::clone(&class));
    }
    Ok(class)
}

impl JavaObject for &str {
    async fn to_object(&self, thread: &Thread) -> Result<Value> {
        let vm = thread.vm()?;
        let class = cached_string_class(thread, &vm).await?;
        vm.string_factory()
            .create_utf8_async(class, vm.garbage_collector(), self)
            .await
    }
}

impl JavaObject for &JavaStr {
    async fn to_object(&self, thread: &Thread) -> Result<Value> {
        if let Some(s) = self.as_str() {
            return s.to_object(thread).await;
        }

        // Decode directly to UTF-16 to preserve lone surrogates.
        let utf16 = self
            .to_utf16()
            .map_err(|e| InternalError(format!("Failed to decode MUTF-8 to UTF-16: {e}")))?;
        let vm = thread.vm()?;
        let class = cached_string_class(thread, &vm).await?;
        vm.string_factory()
            .create_utf16_async(class, vm.garbage_collector(), utf16)
            .await
    }
}

impl JavaObject for String {
    async fn to_object(&self, thread: &Thread) -> Result<Value> {
        let value = self.as_str();
        value.to_object(thread).await
    }
}

impl JavaObject for Value {
    async fn to_object(&self, thread: &Thread) -> Result<Self> {
        match self {
            Self::Int(value) => value.to_object(thread).await,
            Self::Long(value) => value.to_object(thread).await,
            Self::Float(value) => value.to_object(thread).await,
            Self::Double(value) => value.to_object(thread).await,
            Self::Object(_) => Ok(self.clone()),
            Self::Unused => Err(InternalError(
                "Cannot convert unused value to object".to_string(),
            )),
        }
    }
}

async fn to_class_loader_object(thread: &Thread, class_loader: &Arc<ClassLoader>) -> Result<Value> {
    // Reuse the JDK's application loader and its boot/platform parent chain.
    // A separate BuiltinClassLoader with a null parent cannot load uncached JDK classes.
    let is_system_or_jar =
        class_loader.loader_type() == Some(ClassLoaderType::System) || class_loader.name() == "jar";
    if is_system_or_jar {
        let vm = thread.vm()?;
        let root = vm.root_class_loader();
        if *vm.java_class_file_version() == JAVA_8 {
            if let Some(cl_class) = root
                .find_loaded(JavaStr::try_from_str("java/lang/ClassLoader")?)
                .await
                && let Ok(object) = cl_class.static_value("scl")
                && !object.is_null()
            {
                class_loader.set_object(Some(object.clone())).await;
                return Ok(object);
            }
        } else if let Some(loaders) = root
            .find_loaded(JavaStr::try_from_str("jdk/internal/loader/ClassLoaders")?)
            .await
            && let Ok(object) = loaders.static_value("APP_LOADER")
            && !object.is_null()
        {
            class_loader.set_object(Some(object.clone())).await;
            return Ok(object);
        }
    }
    if let Some(object) = class_loader.object().await {
        return Ok(object);
    }

    let name = class_loader.name();
    if class_loader.loader_type() == Some(ClassLoaderType::Bootstrap) {
        let builtin_class_loader = Value::Object(None);
        class_loader
            .set_object(Some(builtin_class_loader.clone()))
            .await;
        return Ok(builtin_class_loader);
    }

    let _privileged = ristretto_types::PrivilegedFrameGuard::enter(thread, None, None);
    let vm = thread.vm()?;
    let builtin_class_loader = if *vm.java_class_file_version() == JAVA_8 {
        // Application mirrors must carry the real loader so caller-based
        // Class.forName remains distinct from an explicit bootstrap lookup.
        let builtin_class_loader = thread
            .try_invoke(
                "java.lang.ClassLoader",
                "getSystemClassLoader()Ljava/lang/ClassLoader;",
                &[] as &[Value],
            )
            .await?;
        class_loader
            .set_object(Some(builtin_class_loader.clone()))
            .await;
        builtin_class_loader
    } else {
        let name: Value = name.to_object(thread).await?;
        let parent_class_loader = match class_loader.parent().await {
            Some(parent_class_loader) => Box::pin(parent_class_loader.to_object(thread)).await?,
            None => Value::Object(None),
        };
        let class_path = class_loader.class_path().to_string();
        let class_path_object: Value = class_path.to_object(thread).await?;
        let url_class_path = thread
            .object(
                "jdk.internal.loader.URLClassPath",
                "Ljava/lang/String;Z",
                &[class_path_object, Value::from(false)],
            )
            .await?;
        let object = instantiate_builtin_loader(
            thread,
            &vm,
            class_loader,
            name,
            parent_class_loader,
            url_class_path,
        )
        .await?;

        class_loader.set_object(Some(object.clone())).await;
        object
    };

    Ok(builtin_class_loader)
}

async fn instantiate_builtin_loader(
    thread: &Thread,
    vm: &Arc<crate::VM>,
    class_loader: &Arc<ClassLoader>,
    name: Value,
    parent_class_loader: Value,
    url_class_path: Value,
) -> Result<Value> {
    let loader_class_name = if class_loader.loader_type() == Some(ClassLoaderType::System) {
        "jdk.internal.loader.ClassLoaders$AppClassLoader"
    } else {
        "jdk.internal.loader.BuiltinClassLoader"
    };
    let loader_class = thread.class(loader_class_name).await?;
    let builtin_class = thread
        .class("jdk.internal.loader.BuiltinClassLoader")
        .await?;
    let init_descriptor = "(Ljava/lang/String;Ljdk/internal/loader/BuiltinClassLoader;Ljdk/internal/loader/URLClassPath;)V";
    let Some(init_method) = builtin_class.method(CONSTRUCTOR_NAME, init_descriptor) else {
        return Err(InternalError(
            [
                "No constructor found: BuiltinClassLoader.<init>",
                init_descriptor,
            ]
            .concat(),
        ));
    };
    let gc = vm.garbage_collector();
    let instance = Object::new_in_async(gc, loader_class).await?;
    let object = Value::try_from_object_async(gc, instance).await?;
    let parameters = [object.clone(), name, parent_class_loader, url_class_path];
    Box::pin(thread.execute(&builtin_class, &init_method, &parameters)).await?;
    Ok(object)
}

impl JavaObject for Arc<ClassLoader> {
    async fn to_object(&self, thread: &Thread) -> Result<Value> {
        to_class_loader_object(thread, self).await
    }
}

/// Convert a Class to a Class object.
///
/// # Errors
///
/// An error will be returned if the conversion fails.
async fn to_class_object(thread: &Thread, class: &Arc<Class>) -> Result<Value> {
    let vm = thread.vm()?;
    let java_version = vm.java_class_file_version();

    // Return cached object if available, updating module if necessary
    if let Some(object) = class.object()? {
        if !class.is_mirror_registered() {
            vm.cached_class_registry()?
                .register_mirror(&object, class.clone());
            class.mark_mirror_registered();
        }
        if *java_version > JAVA_8 {
            let expected_module = class.canonical_module_header();
            let already_canonical = if !expected_module.is_null()
                && let Ok(view) = object.as_object_ref()
                && let Some(slot) = vm.class_module_slot(view.class())
                && let Ok(Value::Object(Some(current_mod))) = view.value_at_slot(slot)
            {
                current_mod.header_ptr() == expected_module
            } else {
                false
            };
            if !already_canonical {
                update_cached_class_module(thread, class, &object).await?;
            }
        }
        return Ok(object);
    }

    // Build class name and get class loader object
    let class_name = class.public_name();
    let name = class_name.to_object(thread).await?;
    // Array mirrors inherit their component's Java loader, including custom
    // loaders whose definitions do not yet have a Rust loader counterpart.
    let component_type_object = get_component_type_object(thread, class).await?;
    let class_loader_object = if component_type_object.is_null() {
        match class.class_loader()? {
            Some(class_loader) => Box::pin(to_class_loader_object(thread, &class_loader)).await?,
            None => Value::Object(None),
        }
    } else {
        component_type_object
            .as_object_ref()?
            .value("classLoader")?
    };
    let module = if *java_version > JAVA_8 && !component_type_object.is_null() {
        component_type_object.as_object_ref()?.value("module")?
    } else if let Some(module) = vm
        .cached_class_registry()?
        .package_module(class, &class_loader_object)
    {
        class.set_module_name(Some(module.as_object_ref()?.value("name")?.as_string()?))?;
        module
    } else {
        let module = get_class_module(thread, class, &class_loader_object).await?;
        if class.module_name()?.is_none()
            && !module.is_null()
            && let Ok(obj) = module.as_object_ref()
            && let Ok(name_val) = obj.value("name")
            && !name_val.is_null()
            && let Ok(name) = name_val.as_string()
        {
            class.set_module_name(Some(name))?;
        }
        module
    };

    // Build constructor parameters based on Java version
    let (descriptor, parameters, module) = build_class_constructor_params(
        thread,
        class,
        java_version,
        class_loader_object,
        component_type_object,
        module,
    )
    .await?;

    // Create the Class object
    let object_value = thread
        .object("java.lang.Class", descriptor, &parameters)
        .await?;

    {
        let mut object = object_value.as_object_mut()?;
        object.set_value("name", name)?;

        if !matches!(module, Value::Object(None)) {
            object.set_value_unchecked("module", module)?;
        }
    }

    let result = class.set_object_if_absent(object_value)?;
    vm.cached_class_registry()?
        .register_mirror(&result, class.clone());
    class.mark_mirror_registered();
    Ok(result)
}

/// Determines whether `class` is a primitive (or primitive array) belonging to `java.base`,
/// together with the package name used to resolve its defining module.
fn module_package_for_class(class: &Class) -> (bool, &str) {
    let raw_name = class.name();
    let element_name = raw_name.trim_start_matches('[');
    let is_primitive_or_prim_array =
        class.is_primitive() || (class.is_array() && !element_name.starts_with('L'));
    let package = if class.is_array() {
        element_name
            .strip_prefix('L')
            .and_then(|s| s.strip_suffix(';'))
            .map_or("", ClassLoader::package_from_class_name)
    } else {
        ClassLoader::package_from_class_name(raw_name)
    };
    (is_primitive_or_prim_array, package)
}

/// Records `module` as the canonical `java.lang.Module` header for `class`, allowing subsequent
/// `to_class_object` and sync `ldc` fast paths to skip `update_cached_class_module`.
///
/// Named modules must already have both `layer` and `descriptor` populated so temporary pre-boot
/// placeholder `Module` stubs (created by `create_named_boot_module` before `ModuleBootstrap.boot`
/// or `Module.defineModule0` registers the real `Module`) are never pinned as canonical.
#[inline]
fn record_canonical_module(class: &Class, module: &Value) {
    let Value::Object(Some(m)) = module else {
        return;
    };
    let Ok(obj) = module.as_object_ref() else {
        return;
    };
    let is_named = obj.value("name").is_ok_and(|v| !v.is_null());
    if is_named {
        let has_layer = obj.value("layer").is_ok_and(|v| !v.is_null());
        let has_descriptor = obj.value("descriptor").is_ok_and(|v| !v.is_null());
        if !has_layer || !has_descriptor {
            return;
        }
    }
    class.set_canonical_module_header(m.header_ptr());
}

/// Resolves the canonical boot-layer `java.lang.Module` object for a bootstrap class (or
/// primitive / primitive array class) using its precomputed module name when available.
fn canonical_boot_module_for_class(vm: &crate::VM, class: &Arc<Class>) -> Option<Value> {
    let (is_primitive_or_prim_array, package) = module_package_for_class(class);
    if package.is_empty() && is_primitive_or_prim_array {
        vm.module_system()
            .get_module("java.base")
            .and_then(|m| m.module_object)
            .or_else(|| vm.module_system().get_module_for_package("java/lang"))
    } else if let Ok(Some(module_name)) = class.module_name() {
        vm.module_system()
            .get_module(&module_name)
            .and_then(|m| m.module_object)
            .or_else(|| vm.module_system().get_module_for_package(package))
    } else {
        vm.module_system().get_module_for_package(package)
    }
}

/// Update the module field on a cached Class object for Java 9+.
/// This handles the case where the Class object was created before the module system was
/// fully initialized.
///
/// # Errors
///
/// An error will be returned if the module cannot be updated.
async fn update_cached_class_module(
    thread: &Thread,
    class: &Arc<Class>,
    object: &Value,
) -> Result<()> {
    let vm = thread.vm()?;
    let current_module = object.as_object_ref()?.value("module")?;
    if !current_module.is_null() {
        // Check if this is an unnamed module that should be upgraded to a named module.
        // During early bootstrap, classes get assigned to the unnamed module before
        // ModuleBootstrap.boot() defines the named modules.
        let is_unnamed = current_module
            .as_object_ref()
            .map_or(true, |obj| obj.value("name").map_or(true, |v| v.is_null()));
        if !is_unnamed {
            // Even if a named module is already set, ensure it is the canonical
            // Module instance for the package. Multiple Module objects may have been
            // created for the same module (e.g. java.base) at different bootstrap
            // stages, which breaks JDK identity comparisons such as
            // `callerModule == declaringModule` in
            // `AccessibleObject.checkCanSetAccessible`.
            if let Some(loader) = class.class_loader()?
                && loader.loader_type() != Some(ClassLoaderType::Bootstrap)
            {
                record_canonical_module(class, &current_module);
                return Ok(());
            }
            if let Some(canonical) = canonical_boot_module_for_class(&vm, class) {
                record_canonical_module(class, &canonical);
                let same_identity = match (&canonical, &current_module) {
                    (Value::Object(Some(a)), Value::Object(Some(b))) => a.ptr_eq(b),
                    (Value::Object(None), Value::Object(None)) => true,
                    _ => false,
                };
                if !same_identity {
                    object
                        .as_object_mut()?
                        .set_value_unchecked("module", canonical)?;
                }
            }
            return Ok(());
        }
        // If the unnamed module belongs to a non-bootstrap class loader (loader != null),
        // it was correctly set by defineClass and should not be overwritten.
        let has_real_loader = current_module
            .as_object_ref()
            .is_ok_and(|obj| obj.value("loader").is_ok_and(|v| !v.is_null()));
        if has_real_loader {
            record_canonical_module(class, &current_module);
            return Ok(());
        }
        // Fall through to check if a named module is now available
    }

    // Try to upgrade to a named module first (bootstrap classes loaded from system modules).
    // Array classes inherit the module of their element type (primitive arrays belong to java.base).
    if let Some(module) = canonical_boot_module_for_class(&vm, class) {
        record_canonical_module(class, &module);
        object
            .as_object_mut()?
            .set_value_unchecked("module", module)?;
        return Ok(());
    }

    if let Some(class_loader) = class.class_loader()? {
        let class_loader_object = Box::pin(to_class_loader_object(thread, &class_loader)).await?;
        if !class_loader_object.is_null() {
            let mut module = thread
                .try_invoke(
                    "java.lang.ClassLoader",
                    "getUnnamedModule()Ljava/lang/Module;",
                    std::slice::from_ref(&class_loader_object),
                )
                .await?;
            if module.is_null() {
                module = create_unnamed_module(thread, &class_loader_object).await?;
                if !module.is_null() {
                    let _ = class_loader_object
                        .as_object_mut()?
                        .set_value_unchecked("unnamedModule", module.clone());
                }
            }
            if !module.is_null() {
                record_canonical_module(class, &module);
                object
                    .as_object_mut()?
                    .set_value_unchecked("module", module)?;
            }
        }
    } else {
        let module = if let Some(module) = vm.module_system().boot_unnamed_module() {
            module
        } else {
            let module = create_boot_unnamed_module(thread).await?;
            if !module.is_null() {
                vm.module_system().set_boot_unnamed_module(module.clone());
            }
            module
        };
        if !module.is_null() {
            object
                .as_object_mut()?
                .set_value_unchecked("module", module)?;
        }
    }

    Ok(())
}

/// Create an unnamed module for the boot class loader.
async fn create_boot_unnamed_module(thread: &Thread) -> Result<Value> {
    // Create a new Module object for an unnamed module.
    // The unnamed module has:
    // - layer = null
    // - name = null
    // - loader = null (boot class loader)
    // - descriptor = null
    let module_class_name = JavaStr::try_from_str("java/lang/Module")?;
    let module_class = thread.load_and_link_class(module_class_name).await?;
    let vm = thread.vm()?;
    let module_object = Object::new_in_async(vm.garbage_collector(), module_class).await?;
    // All fields remain null/default which is correct for an unnamed boot module

    Ok(Value::try_from_object_async(vm.garbage_collector(), module_object).await?)
}

/// Create a minimal named module for a bootstrap class loaded while the VM is using the
/// resolved package-to-module map.
async fn create_named_boot_module(
    thread: &Thread,
    module_name: &str,
    package: &str,
) -> Result<Value> {
    let vm = thread.vm()?;
    if let Some(module) = vm
        .module_system()
        .get_module(module_name)
        .and_then(|module| module.module_object)
    {
        return Ok(module);
    }

    let module_class_name = JavaStr::try_from_str("java/lang/Module")?;
    let module_class = thread.load_and_link_class(module_class_name).await?;
    let mut module_object = Object::new_in_async(vm.garbage_collector(), module_class).await?;
    let name = module_name.to_object(thread).await?;
    module_object.set_value_unchecked("name", name)?;
    module_object.set_value_unchecked("loader", Value::Object(None))?;
    let module = Value::try_from_object_async(vm.garbage_collector(), module_object).await?;

    let mut defined_module = DefinedModule::new(module_name.to_string(), false);
    if vm.module_system().is_resolved_materialized() {
        let packages = vm
            .module_system()
            .resolved_configuration()
            .packages_for_module(module_name);
        if packages.is_empty() {
            defined_module.packages.insert(package.replace('/', "."));
        } else {
            for package in packages {
                defined_module.packages.insert(package.replace('/', "."));
            }
        }
    } else if !package.is_empty() {
        defined_module.packages.insert(package.replace('/', "."));
    }
    defined_module.module_object = Some(module.clone());
    vm.module_system().define_module(defined_module);

    Ok(module)
}

/// Get the module for a class based on Java version and class loader.
///
/// # Errors
///
/// An error will be returned if the module cannot be retrieved.
async fn get_class_module(
    thread: &Thread,
    class: &Arc<Class>,
    class_loader_object: &Value,
) -> Result<Value> {
    let vm = thread.vm()?;
    let java_version = vm.java_class_file_version();

    if *java_version <= JAVA_8 {
        return Ok(Value::Object(None));
    }

    if class_loader_object.is_null() {
        // For bootstrap-loaded classes, try to find the correct named module first (e.g., java.base
        // for java.lang.String). If not found, fall back to the boot loader's unnamed module.
        let package = ClassLoader::package_from_class_name(class.name());

        if let Ok(Some(module_name)) = class.module_name() {
            if let Some(module) = vm
                .module_system()
                .get_module(&module_name)
                .and_then(|m| m.module_object)
            {
                return Ok(module);
            }
            return create_named_boot_module(thread, &module_name, package).await;
        }

        // Primitive types (int, boolean, etc.) have no package but belong to java.base
        if package.is_empty() && class.is_primitive() {
            if let Some(module) = vm
                .module_system()
                .get_module("java.base")
                .and_then(|m| m.module_object)
            {
                return Ok(module);
            }
            if vm.module_system().is_standard_system_only() {
                return create_named_boot_module(thread, "java.base", "java/lang").await;
            }
            if let Some(module) = vm.module_system().get_module_for_package("java/lang") {
                return Ok(module);
            }
        }

        // First, try to get the module from the defined modules (from defineModule0)
        // This should have a complete Module object with descriptor
        if let Some(module) = vm.module_system().get_module_for_package(package) {
            return Ok(module);
        }

        if let Some(module_name) = vm
            .module_system()
            .resolved_configuration()
            .find_module_for_package(package)
        {
            return create_named_boot_module(thread, module_name, package).await;
        }

        // Fall back to the boot loader's unnamed module
        // Note: VM level checks in invoke0 enforce JPMS for system modules
        if let Some(module) = vm.module_system().boot_unnamed_module() {
            return Ok(module);
        }

        // If no boot unnamed module exists yet, create one
        let module = create_boot_unnamed_module(thread).await?;
        if !module.is_null() {
            vm.module_system().set_boot_unnamed_module(module.clone());
        }
        return Ok(module);
    }

    // For classes whose defining loader owns the package's named module (e.g., --module-path
    // modules owned by the application class loader, or dynamically defined ModuleLayer modules),
    // assign that named module instead of the loader's unnamed module. Never assign a module owned
    // by a different non-null ClassLoader (e.g., a dynamic layer's custom loader) to a class
    // loaded from the classpath by a built-in loader.
    let package = ClassLoader::package_from_class_name(class.name());
    if let Some(module) = vm.module_system().get_module_for_package(package) {
        let same_loader = module.as_object_ref().is_ok_and(|m| {
            matches!(
                (m.value("loader"), class_loader_object),
                (Ok(Value::Object(Some(owner))), Value::Object(Some(loader)))
                    if owner.ptr_eq(loader)
            )
        });
        let boot_module_on_builtin_loader = module
            .as_object_ref()
            .is_ok_and(|m| matches!(m.value("loader"), Ok(Value::Object(None))))
            && class.class_loader()?.is_some_and(|loader| {
                matches!(
                    loader.loader_type(),
                    Some(
                        ClassLoaderType::Bootstrap
                            | ClassLoaderType::Platform
                            | ClassLoaderType::System
                    )
                )
            });
        if same_loader || boot_module_on_builtin_loader {
            return Ok(module);
        }
    }

    // Try to get the unnamed module from the class loader
    let module = thread
        .try_invoke(
            "java.lang.ClassLoader",
            "getUnnamedModule()Ljava/lang/Module;",
            std::slice::from_ref(class_loader_object),
        )
        .await?;

    // If the unnamed module is null, we need to create one.
    // This can happen if the ClassLoader was not fully initialized through
    // the normal JDK initialization path.
    if module.is_null() {
        // Create an unnamed module for this class loader
        let module = create_unnamed_module(thread, class_loader_object).await?;
        // Store it in the class loader's unnamedModule field
        if !module.is_null() {
            let mut loader_obj = class_loader_object.as_object_mut()?;
            // Try to set the field; it might be final, so we use set_value_unchecked
            let _ = loader_obj.set_value_unchecked("unnamedModule", module.clone());
        }
        return Ok(module);
    }

    Ok(module)
}

/// Create an unnamed module for the given class loader.
async fn create_unnamed_module(thread: &Thread, class_loader_object: &Value) -> Result<Value> {
    // Create a new Module object for an unnamed module.
    // The unnamed module has:
    // - layer = null
    // - name = null
    // - loader = the class loader
    // - descriptor = null
    //
    // We can't call the Module(ClassLoader) constructor directly as it's package-private.
    // Instead, we create the object and set the fields directly.
    let module_class_name = JavaStr::try_from_str("java/lang/Module")?;
    let module_class = thread.load_and_link_class(module_class_name).await?;
    let vm = thread.vm()?;
    let mut module_object = Object::new_in_async(vm.garbage_collector(), module_class).await?;

    // Set the loader field to the class loader
    module_object.set_value_unchecked("loader", class_loader_object.clone())?;
    // layer and descriptor remain null (default)
    // name remains null (unnamed module)

    Ok(Value::try_from_object_async(vm.garbage_collector(), module_object).await?)
}

/// Build the constructor descriptor and parameters for creating a Class object based on Java version.
///
/// # Returns
///
/// A tuple containing the constructor descriptor, parameters, and module value.
async fn build_class_constructor_params(
    thread: &Thread,
    class: &Arc<Class>,
    java_version: &ristretto_classfile::Version,
    class_loader_object: Value,
    component_type_object: Value,
    module: Value,
) -> Result<(&'static str, Vec<Value>, Value)> {
    if *java_version <= JAVA_8 {
        Ok((
            "Ljava/lang/ClassLoader;",
            vec![class_loader_object],
            Value::Object(None),
        ))
    } else if *java_version < JAVA_25 {
        Ok((
            "Ljava/lang/ClassLoader;Ljava/lang/Class;",
            vec![class_loader_object, component_type_object],
            module,
        ))
    } else {
        let modifiers = Value::from(class.class_file().access_flags.bits());
        let protection_domain =
            ristretto_types::build_protection_domain_for_class(thread, class, None).await?;
        let primitive = Value::from(class.is_primitive());
        Ok((
            "Ljava/lang/ClassLoader;Ljava/lang/Class;CLjava/security/ProtectionDomain;Z",
            vec![
                class_loader_object,
                component_type_object,
                modifiers,
                protection_domain,
                primitive,
            ],
            module,
        ))
    }
}

/// Get the component type object for an array class.
///
/// # Errors
///
/// An error will be returned if the component type cannot be converted to a Class object.
async fn get_component_type_object(thread: &Thread, class: &Arc<Class>) -> Result<Value> {
    if !class.is_array() {
        return Ok(Value::Object(None));
    }
    let vm = thread.vm()?;
    let loader = vm.root_class_loader();
    if let Some(component) = loader.array_component_class(class).await? {
        let component = ristretto_types::Thread::resolve_class(thread, &component, false).await?;
        Box::pin(to_class_object(thread, &component)).await
    } else {
        Ok(Value::Object(None))
    }
}

impl JavaObject for Arc<Class> {
    async fn to_object(&self, thread: &Thread) -> Result<Value> {
        // Construction installs componentType once; cached mirrors retain that
        // identity and do not need another component lookup on every access.
        to_class_object(thread, self).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classfile::JavaString;
    use ristretto_classloader::JAVA_8_VERSION;

    #[tokio::test]
    async fn boxing_a_vm_value_preserves_its_type_payload_and_reference_identity() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        for (input, wrapper) in [
            (Value::Int(i32::MIN), "java/lang/Integer"),
            (Value::Long(i64::MAX), "java/lang/Long"),
            (Value::Float(f32::MIN_POSITIVE), "java/lang/Float"),
            (Value::Double(f64::MAX), "java/lang/Double"),
        ] {
            let boxed = input.to_object(&thread).await?;
            let object = boxed.as_object_ref()?;
            assert_eq!(object.class().name(), wrapper);
            assert_eq!(object.value("value")?, input);
        }
        let original = "already boxed".to_object(&thread).await?;
        let boxed = original.to_object(&thread).await?;
        let (Value::Object(Some(original)), Value::Object(Some(boxed))) = (original, boxed) else {
            panic!("expected a string reference");
        };
        assert!(original.ptr_eq(&boxed));
        assert!(Value::Object(None).to_object(&thread).await?.is_null());
        assert!(matches!(
            Value::Unused.to_object(&thread).await,
            Err(InternalError(_))
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_bool_to_object() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let original_value = true;
        let value: Value = original_value.to_object(&thread).await?;
        let value = value.as_bool()?;
        assert_eq!(original_value, value);
        Ok(())
    }

    #[tokio::test]
    async fn test_char_to_object() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let original_value = '*';
        let value: Value = original_value.to_object(&thread).await?;
        let value = value.as_char()?;
        assert_eq!(original_value, value);
        Ok(())
    }

    #[tokio::test]
    async fn test_i8_to_object() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let original_value = 42i8;
        let value: Value = original_value.to_object(&thread).await?;
        let value = value.as_i8()?;
        assert_eq!(original_value, value);
        Ok(())
    }

    #[tokio::test]
    async fn test_u8_to_object() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let original_value = 42u8;
        let value: Value = original_value.to_object(&thread).await?;
        let value = value.as_u8()?;
        assert_eq!(original_value, value);
        Ok(())
    }

    #[tokio::test]
    async fn test_i16_to_object() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let original_value = 42i16;
        let value: Value = original_value.to_object(&thread).await?;
        let value = value.as_i16()?;
        assert_eq!(original_value, value);
        Ok(())
    }

    #[tokio::test]
    async fn test_u16_to_object() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let original_value = 42u16;
        let value: Value = original_value.to_object(&thread).await?;
        let value = value.as_u16()?;
        assert_eq!(original_value, value);
        Ok(())
    }

    #[tokio::test]
    async fn test_i32_to_object() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let original_value = 42i32;
        let value: Value = original_value.to_object(&thread).await?;
        let value = value.as_i32()?;
        assert_eq!(original_value, value);
        Ok(())
    }

    #[tokio::test]
    async fn test_u32_to_object() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let original_value = 42u32;
        let value: Value = original_value.to_object(&thread).await?;
        let value = value.as_u32()?;
        assert_eq!(original_value, value);
        Ok(())
    }

    #[tokio::test]
    async fn test_i64_to_object() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let original_value = 42i64;
        let value: Value = original_value.to_object(&thread).await?;
        let value = value.as_i64()?;
        assert_eq!(original_value, value);
        Ok(())
    }

    #[tokio::test]
    async fn test_u64_to_object() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let original_value = 42u64;
        let value: Value = original_value.to_object(&thread).await?;
        let value = value.as_u64()?;
        assert_eq!(original_value, value);
        Ok(())
    }

    #[tokio::test]
    async fn test_isize_to_object() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let original_value = 42isize;
        let value: Value = original_value.to_object(&thread).await?;
        let value = value.as_isize()?;
        assert_eq!(original_value, value);
        Ok(())
    }

    #[tokio::test]
    async fn test_usize_to_object() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let original_value = 42usize;
        let value: Value = original_value.to_object(&thread).await?;
        let value = value.as_usize()?;
        assert_eq!(original_value, value);
        Ok(())
    }

    #[tokio::test]
    async fn test_f32_to_object() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let original_value = 42.1f32;
        let value: Value = original_value.to_object(&thread).await?;
        let value = value.as_f32()?;
        let value = value - original_value;
        assert!(value.abs() < 0.1f32);
        Ok(())
    }

    #[tokio::test]
    async fn test_f64_to_object() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let original_value = 42.1f64;
        let value: Value = original_value.to_object(&thread).await?;
        let value = value.as_f64()?;
        let value = value - original_value;
        assert!(value.abs() < 0.1f64);
        Ok(())
    }

    #[tokio::test]
    async fn test_str_to_object() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        for input in [
            "",
            "foo",
            "a\0b",
            "\u{7f}\u{80}\u{ff}",
            "\u{100}",
            "\u{1f600}",
        ] {
            let value = input.to_object(&thread).await?;
            assert_eq!(input, value.as_string()?);
            let object = value.as_object_ref()?;
            let coder = i32::from(!input.chars().all(|c| u32::from(c) <= 0xff));
            assert_eq!(Value::Int(coder), object.value("coder")?);
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_java_str_to_object() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        for input in [
            "",
            "foo",
            "a\0b",
            "\u{7f}\u{80}\u{ff}",
            "\u{100}",
            "\u{1f600}",
        ] {
            let java_string = JavaString::from(input);
            let value = java_string.as_java_str().to_object(&thread).await?;
            assert_eq!(input, value.as_string()?);
        }

        // Verify raw code units because Rust strings cannot represent lone surrogates.
        let java_str = JavaStr::from_mutf8(&[0xed, 0xa0, 0x80, b'a', 0xed, 0xbf, 0xbf])?;
        let value = java_str.to_object(&thread).await?;
        let object = value.as_object_ref()?;
        assert_eq!(Value::Int(1), object.value("coder")?);
        let array = object.value("value")?;
        let expected: Vec<i8> = [0xd800u16, 0x0061, 0xdfff]
            .into_iter()
            .flat_map(|unit| unit.to_ne_bytes().map(u8::cast_signed))
            .collect();
        assert_eq!(expected.as_slice(), &*array.as_byte_vec_ref()?);
        Ok(())
    }

    #[tokio::test]
    async fn test_string_to_object() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let original_value = "foo".to_string();
        let value: Value = original_value.to_object(&thread).await?;
        let value = value.as_string()?;
        assert_eq!(original_value, value);
        Ok(())
    }

    fn same_reference(left: &Value, right: &Value) -> bool {
        matches!((left, right), (Value::Object(Some(left)), Value::Object(Some(right))) if left.ptr_eq(right))
    }

    #[tokio::test]
    async fn test_java8_class_loader_mirrors() -> Result<()> {
        let gc_config = ristretto_gc::ConfigurationBuilder::new().threads(1).build();
        let configuration = crate::ConfigurationBuilder::new()
            .java_version(JAVA_8_VERSION)
            .garbage_collector(ristretto_gc::GarbageCollector::with_config(gc_config))
            .batch_compilation(false)
            .build()?;
        let vm = crate::VM::new(configuration).await?;
        let thread = vm.primordial_thread().await?;
        let system = thread
            .try_invoke(
                "java.lang.ClassLoader",
                "getSystemClassLoader()Ljava/lang/ClassLoader;",
                &[] as &[Value],
            )
            .await?;
        assert!(!system.is_null());

        // Use fresh Rust loaders to exercise both conversion paths before caching.
        let loader = ClassLoader::new_builtin(
            ClassLoaderType::System,
            ristretto_classloader::ClassPath::new(Vec::new()),
        );
        let mirror = loader.to_object(&thread).await?;
        assert!(same_reference(&system, &mirror));
        assert!(same_reference(&mirror, &loader.to_object(&thread).await?));

        let loader = ClassLoader::new_builtin(
            ClassLoaderType::System,
            ristretto_classloader::ClassPath::new(Vec::new()),
        );
        let mirror = ristretto_types::JavaObject::to_object(&loader, thread.as_ref()).await?;
        assert!(same_reference(&system, &mirror));
        assert!(same_reference(
            &mirror,
            &ristretto_types::JavaObject::to_object(&loader, thread.as_ref()).await?
        ));

        let bootstrap = ClassLoader::new_builtin(
            ClassLoaderType::Bootstrap,
            ristretto_classloader::ClassPath::new(Vec::new()),
        );
        assert!(bootstrap.to_object(&thread).await?.is_null());
        assert!(
            ristretto_types::JavaObject::to_object(&bootstrap, thread.as_ref())
                .await?
                .is_null()
        );
        Ok(())
    }

    #[tokio::test]
    async fn custom_loader_mirrors_preserve_parentage_and_unnamed_module_identity() -> Result<()> {
        use ristretto_classloader::ClassPath;

        let (vm, _) = crate::test::thread().await?;
        let thread = vm.primordial_thread().await?;
        for intrinsic_api in [false, true] {
            let parent = ClassLoader::new("custom-parent", ClassPath::new(Vec::new()));
            let child = ClassLoader::new("custom-child", ClassPath::new(Vec::new()));
            child.set_parent(Some(parent.clone())).await;
            let mirror = if intrinsic_api {
                ristretto_types::JavaObject::to_object(&child, thread.as_ref()).await?
            } else {
                child.to_object(&thread).await?
            };
            let parent_mirror = parent.to_object(&thread).await?;
            assert!(same_reference(&mirror, &child.to_object(&thread).await?));
            for (loader, name) in [(&mirror, "custom-child"), (&parent_mirror, "custom-parent")] {
                let args = std::slice::from_ref(loader);
                assert_eq!(
                    thread
                        .try_invoke("java/lang/ClassLoader", "getName()Ljava/lang/String;", args)
                        .await?
                        .as_string()?,
                    name
                );
                let unnamed = thread
                    .try_invoke(
                        "java/lang/ClassLoader",
                        "getUnnamedModule()Ljava/lang/Module;",
                        args,
                    )
                    .await?;
                assert!(unnamed.as_object_ref()?.value("name")?.is_null());
                assert!(same_reference(
                    &unnamed.as_object_ref()?.value("loader")?,
                    loader
                ));
                assert!(same_reference(
                    &unnamed,
                    &thread
                        .try_invoke(
                            "java/lang/ClassLoader",
                            "getUnnamedModule()Ljava/lang/Module;",
                            args
                        )
                        .await?
                ));
            }
            assert!(same_reference(
                &mirror.as_object_ref()?.value("parent")?,
                &parent_mirror
            ));
            assert!(parent_mirror.as_object_ref()?.value("parent")?.is_null());
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_class_to_object() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let original_value = thread.class("[I").await?;
        let value: Value = original_value.to_object(&thread).await?;
        let object = value.as_object_ref()?;
        let class = object.class();
        assert_eq!("java/lang/Class", class.name());
        Ok(())
    }

    #[tokio::test]
    async fn cached_bootstrap_mirrors_acquire_the_canonical_java_base_module() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let base = vm
            .module_system()
            .get_module_for_package("java/lang")
            .expect("java.base");
        let unnamed = create_boot_unnamed_module(&thread).await?;
        let duplicate_base = create_boot_unnamed_module(&thread).await?;
        let name = "java.base".to_object(&thread).await?;
        duplicate_base.as_object_mut()?.set_value("name", name)?;
        assert!(!same_reference(&duplicate_base, &base));

        for name in ["int", "java/lang/Number"] {
            let class = thread.class(name).await?;
            let first = class.to_object(&thread).await?;
            for early_module in [Value::Object(None), unnamed.clone(), duplicate_base.clone()] {
                first.as_object_mut()?.set_value("module", early_module)?;
                let refreshed = class.to_object(&thread).await?;
                assert!(same_reference(&first, &refreshed));
                let module = thread
                    .try_invoke(
                        "java/lang/Class",
                        "getModule()Ljava/lang/Module;",
                        &[refreshed],
                    )
                    .await?;
                assert!(same_reference(&base, &module), "{name}");
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_create_named_boot_module_fallback() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let module = create_named_boot_module(&thread, "test.module", "test/package").await?;
        let module_object = module.as_object_ref()?;
        assert_eq!("test.module", module_object.value("name")?.as_string()?);

        let defined_module = vm
            .module_system()
            .get_module("test.module")
            .expect("defined module");
        assert!(defined_module.packages.contains("test.package"));
        assert_eq!(Some(module.clone()), defined_module.module_object);

        let cached = create_named_boot_module(&thread, "test.module", "ignored/package").await?;
        assert_eq!(module, cached);
        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "exercises pre-boot stub upgrade, canonical module updates, and Platform loader mirror"
    )]
    #[tokio::test]
    async fn stub_named_boot_module_is_not_pinned_and_upgrades_to_real_module() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();

        let mut cp = ristretto_classfile::ConstantPool::default();
        let this_class = cp.add_class("test/stub/Sample")?;
        let super_class = cp.add_class("java/lang/Object")?;
        let class = Class::from(
            None,
            ristretto_classfile::ClassFile {
                this_class,
                super_class,
                constant_pool: cp,
                ..Default::default()
            },
        )?;
        class.set_module_name(Some("test.stub.mod".to_string()))?;

        // 1. Register a pre-boot placeholder stub (`layer == null`, `descriptor == null`).
        let stub = create_named_boot_module(&thread, "test.stub.mod", "test/stub").await?;
        assert!(stub.as_object_ref()?.value("layer")?.is_null());
        assert!(stub.as_object_ref()?.value("descriptor")?.is_null());

        // Create and re-read the mirror while only the stub exists.
        let mirror = class.to_object(&thread).await?;
        let mirror_again = class.to_object(&thread).await?;
        assert!(same_reference(&mirror, &mirror_again));
        assert!(same_reference(
            &mirror_again.as_object_ref()?.value("module")?,
            &stub
        ));
        assert!(
            class.canonical_module_header().is_null(),
            "pre-boot stub Module without layer/descriptor must not be stamped as canonical"
        );

        // 2. Replace the stub in ModuleSystem with a fully initialized Module (non-null layer & descriptor).
        let boot_layer = thread
            .try_invoke(
                "java.lang.ModuleLayer",
                "boot()Ljava/lang/ModuleLayer;",
                &[] as &[Value],
            )
            .await?;
        let base_mod = vm
            .module_system()
            .get_module("java.base")
            .and_then(|m| m.module_object)
            .expect("java.base module");
        let base_desc = base_mod.as_object_ref()?.value("descriptor")?;
        assert!(!boot_layer.is_null());
        assert!(!base_desc.is_null());

        let module_class = thread.class("java/lang/Module").await?;
        let mut real_obj = Object::new_in_async(gc, module_class).await?;
        real_obj.set_value_unchecked("name", "test.stub.mod".to_object(&thread).await?)?;
        real_obj.set_value_unchecked("layer", boot_layer)?;
        real_obj.set_value_unchecked("descriptor", base_desc)?;
        let real_module = Value::try_from_object_async(gc, real_obj).await?;
        assert!(!same_reference(&stub, &real_module));

        let mut defined = DefinedModule::new("test.stub.mod".to_string(), false);
        defined.packages.insert("test.stub".to_string());
        defined.module_object = Some(real_module.clone());
        vm.module_system().define_module(defined);

        // 3. Subsequent to_object() must upgrade the cached mirror to the real Module and stamp it.
        let upgraded = class.to_object(&thread).await?;
        assert!(same_reference(&mirror, &upgraded));
        assert!(
            same_reference(&upgraded.as_object_ref()?.value("module")?, &real_module),
            "cached mirror must upgrade from pre-boot stub to the real Module"
        );
        let Value::Object(Some(real_gc)) = &real_module else {
            panic!("real_module should be an object");
        };
        assert_eq!(class.canonical_module_header(), real_gc.header_ptr());

        // Exercise canonical_boot_module_for_class, get_component_type_object, to_class_loader_object
        let int_arr = thread.class("[I").await?;
        let comp = get_component_type_object(&thread, &int_arr).await?;
        assert!(!comp.is_null());
        let obj_cls = thread.class("java/lang/Object").await?;
        assert!(
            get_component_type_object(&thread, &obj_cls)
                .await?
                .is_null()
        );
        let _ = canonical_boot_module_for_class(&vm, &obj_cls);
        let loader = vm.class_loader().read().await.clone();
        let loader_obj = to_class_loader_object(&thread, &loader).await?;
        let _ = get_class_module(&thread, &obj_cls, &loader_obj).await?;

        // Cover `update_cached_class_module` custom-loader unnamed module upgrade (`L580-603`),
        // no-loader boot unnamed module fallback (`L608-612`), and Platform builtin loader (`L258-268`)!
        let custom_cl = ClassLoader::new_custom(
            "mod-upgrade-cl",
            ristretto_classloader::ClassPath::new(Vec::new()),
        );
        let mut upgrade_cp = ristretto_classfile::ConstantPool::default();
        let tc_u = upgrade_cp.add_class("custom/pkg/ModUpgrade")?;
        let sc_u = upgrade_cp.add_class("java/lang/Object")?;
        let cf_u = ristretto_classfile::ClassFile {
            constant_pool: upgrade_cp,
            this_class: tc_u,
            super_class: sc_u,
            ..Default::default()
        };
        let cls_with_cl = Class::from(Some(Arc::downgrade(&custom_cl)), cf_u.clone())?;
        let mirror_cl = cls_with_cl.to_object(&thread).await?;
        mirror_cl
            .as_object_mut()?
            .set_value_unchecked("module", Value::Object(None))?;
        update_cached_class_module(&thread, &cls_with_cl, &mirror_cl).await?;
        assert!(!mirror_cl.as_object_ref()?.value("module")?.is_null());

        let cls_no_cl = Class::from(None, cf_u)?;
        let mirror_no_cl = cls_no_cl.to_object(&thread).await?;
        mirror_no_cl
            .as_object_mut()?
            .set_value_unchecked("module", Value::Object(None))?;
        update_cached_class_module(&thread, &cls_no_cl, &mirror_no_cl).await?;
        assert!(!mirror_no_cl.as_object_ref()?.value("module")?.is_null());

        let plat_cl = ClassLoader::new_builtin(
            ClassLoaderType::Platform,
            ristretto_classloader::ClassPath::new(Vec::new()),
        );
        let plat_obj = to_class_loader_object(&thread, &plat_cl).await?;
        assert!(!plat_obj.is_null());
        Ok(())
    }
}
