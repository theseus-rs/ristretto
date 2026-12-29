use crate::Assignable;
use crate::Error::InternalError;
use crate::PrivilegedFrameGuard;
use crate::Result;
use crate::Thread;
use crate::VM;
use crate::module_access::{DefinedModule, ModuleAccess};
use ristretto_classfile::{JAVA_8, JAVA_25, JavaStr};
use ristretto_classloader::{Class, ClassLoader, ClassLoaderType, GcObject, Object, Value};
use std::ffi::OsStr;
use std::sync::Arc;

/// Trait for converting a Rust value to a Java object. Converts to objects of the primitive
/// wrapper, classes, and strings.
pub trait JavaObject<T: Thread> {
    /// Convert this value to a Java object.
    ///
    /// # Errors
    /// Returns an error if the conversion fails.
    fn to_object<'a>(&'a self, thread: &'a T) -> crate::BoxFuture<'a, Result<Value>>;
}

impl<T: Thread> JavaObject<T> for bool {
    fn to_object<'a>(&'a self, thread: &'a T) -> crate::BoxFuture<'a, Result<Value>> {
        let value = Value::from(*self);
        Box::pin(async move {
            let result = thread
                .try_invoke(
                    "java.lang.Boolean",
                    "valueOf(Z)Ljava/lang/Boolean;",
                    &[value],
                )
                .await?;
            Ok(result)
        })
    }
}

impl<T: Thread> JavaObject<T> for char {
    fn to_object<'a>(&'a self, thread: &'a T) -> crate::BoxFuture<'a, Result<Value>> {
        let value = Value::from(*self);
        Box::pin(async move {
            let result = thread
                .try_invoke(
                    "java.lang.Character",
                    "valueOf(C)Ljava/lang/Character;",
                    &[value],
                )
                .await?;
            Ok(result)
        })
    }
}

impl<T: Thread> JavaObject<T> for i8 {
    fn to_object<'a>(&'a self, thread: &'a T) -> crate::BoxFuture<'a, Result<Value>> {
        let value = Value::from(*self);
        Box::pin(async move {
            let result = thread
                .try_invoke("java.lang.Byte", "valueOf(B)Ljava/lang/Byte;", &[value])
                .await?;
            Ok(result)
        })
    }
}

impl<T: Thread> JavaObject<T> for u8 {
    fn to_object<'a>(&'a self, thread: &'a T) -> crate::BoxFuture<'a, Result<Value>> {
        let value: i8 = zerocopy::transmute!(*self);
        Box::pin(async move { value.to_object(thread).await })
    }
}

impl<T: Thread> JavaObject<T> for i16 {
    fn to_object<'a>(&'a self, thread: &'a T) -> crate::BoxFuture<'a, Result<Value>> {
        let value = Value::from(*self);
        Box::pin(async move {
            let result = thread
                .try_invoke("java.lang.Short", "valueOf(S)Ljava/lang/Short;", &[value])
                .await?;
            Ok(result)
        })
    }
}

impl<T: Thread> JavaObject<T> for u16 {
    fn to_object<'a>(&'a self, thread: &'a T) -> crate::BoxFuture<'a, Result<Value>> {
        let value: i16 = zerocopy::transmute!(*self);
        Box::pin(async move { value.to_object(thread).await })
    }
}

impl<T: Thread> JavaObject<T> for i32 {
    fn to_object<'a>(&'a self, thread: &'a T) -> crate::BoxFuture<'a, Result<Value>> {
        let value = Value::from(*self);
        Box::pin(async move {
            let result = thread
                .try_invoke(
                    "java.lang.Integer",
                    "valueOf(I)Ljava/lang/Integer;",
                    &[value],
                )
                .await?;
            Ok(result)
        })
    }
}

impl<T: Thread> JavaObject<T> for u32 {
    fn to_object<'a>(&'a self, thread: &'a T) -> crate::BoxFuture<'a, Result<Value>> {
        let value: i32 = zerocopy::transmute!(*self);
        Box::pin(async move { value.to_object(thread).await })
    }
}

impl<T: Thread> JavaObject<T> for i64 {
    fn to_object<'a>(&'a self, thread: &'a T) -> crate::BoxFuture<'a, Result<Value>> {
        let value = Value::from(*self);
        Box::pin(async move {
            let result = thread
                .try_invoke("java.lang.Long", "valueOf(J)Ljava/lang/Long;", &[value])
                .await?;
            Ok(result)
        })
    }
}

impl<T: Thread> JavaObject<T> for u64 {
    fn to_object<'a>(&'a self, thread: &'a T) -> crate::BoxFuture<'a, Result<Value>> {
        let value: i64 = zerocopy::transmute!(*self);
        Box::pin(async move { value.to_object(thread).await })
    }
}

impl<T: Thread> JavaObject<T> for isize {
    fn to_object<'a>(&'a self, thread: &'a T) -> crate::BoxFuture<'a, Result<Value>> {
        let value = *self as i64;
        Box::pin(async move { value.to_object(thread).await })
    }
}

impl<T: Thread> JavaObject<T> for usize {
    fn to_object<'a>(&'a self, thread: &'a T) -> crate::BoxFuture<'a, Result<Value>> {
        let value = *self as u64;
        Box::pin(async move { value.to_object(thread).await })
    }
}

impl<T: Thread> JavaObject<T> for f32 {
    fn to_object<'a>(&'a self, thread: &'a T) -> crate::BoxFuture<'a, Result<Value>> {
        let value = Value::from(*self);
        Box::pin(async move {
            let result = thread
                .try_invoke("java.lang.Float", "valueOf(F)Ljava/lang/Float;", &[value])
                .await?;
            Ok(result)
        })
    }
}

impl<T: Thread> JavaObject<T> for f64 {
    fn to_object<'a>(&'a self, thread: &'a T) -> crate::BoxFuture<'a, Result<Value>> {
        let value = Value::from(*self);
        Box::pin(async move {
            let result = thread
                .try_invoke("java.lang.Double", "valueOf(D)Ljava/lang/Double;", &[value])
                .await?;
            Ok(result)
        })
    }
}

impl<T: Thread> JavaObject<T> for str {
    fn to_object<'a>(&'a self, thread: &'a T) -> crate::BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            let class = thread.class("java.lang.String").await?;
            let vm = thread.vm()?;
            vm.string_factory()
                .create_utf8_async(class, vm.garbage_collector(), self)
                .await
        })
    }
}

impl<T: Thread> JavaObject<T> for &str {
    fn to_object<'a>(&'a self, thread: &'a T) -> crate::BoxFuture<'a, Result<Value>> {
        (**self).to_object(thread)
    }
}

impl<T: Thread> JavaObject<T> for String {
    fn to_object<'a>(&'a self, thread: &'a T) -> crate::BoxFuture<'a, Result<Value>> {
        self.as_str().to_object(thread)
    }
}

impl<T, S> JavaObject<T> for [S]
where
    T: Thread,
    S: AsRef<OsStr>,
{
    fn to_object<'a>(&'a self, thread: &'a T) -> crate::BoxFuture<'a, Result<Value>> {
        let strings = self
            .iter()
            .map(|value| value.as_ref().to_string_lossy().into_owned())
            .collect::<Vec<_>>();

        Box::pin(async move {
            let mut values = Vec::with_capacity(strings.len());
            for string in &strings {
                values.push(string.to_object(thread).await?);
            }

            let class = thread.class("[Ljava/lang/String;").await?;
            let vm = thread.vm()?;
            let array =
                GcObject::try_from_reference_values_async(vm.garbage_collector(), &class, &values)
                    .await?;
            Ok(Value::Object(Some(array)))
        })
    }
}

impl<T: Thread> JavaObject<T> for &JavaStr {
    fn to_object<'a>(&'a self, thread: &'a T) -> crate::BoxFuture<'a, Result<Value>> {
        // Borrow UTF-8 when possible without allocating another future.
        if let Some(s) = self.as_str() {
            return s.to_object(thread);
        }

        // Decode directly to UTF-16 to preserve lone surrogates.
        let utf16 = self.to_utf16().unwrap_or_default();
        Box::pin(async move {
            let class = thread.class("java.lang.String").await?;
            let vm = thread.vm()?;
            vm.string_factory()
                .create_utf16_async(class, vm.garbage_collector(), utf16)
                .await
        })
    }
}

impl<T: Thread> JavaObject<T> for Value {
    fn to_object<'a>(&'a self, thread: &'a T) -> crate::BoxFuture<'a, Result<Value>> {
        let val = self.clone();
        Box::pin(async move {
            match &val {
                Self::Int(value) => value.to_object(thread).await,
                Self::Long(value) => value.to_object(thread).await,
                Self::Float(value) => value.to_object(thread).await,
                Self::Double(value) => value.to_object(thread).await,
                Self::Object(_) => Ok(val),
                Self::Unused => Err(InternalError(
                    "Cannot convert unused value to object".to_string(),
                )),
            }
        })
    }
}

fn to_class_loader_object<'a, T: Thread + 'static>(
    thread: &'a T,
    class_loader: &'a Arc<ClassLoader>,
) -> crate::BoxFuture<'a, Result<Value>> {
    Box::pin(async move {
        // Reuse the JDK's application loader and its boot/platform parent chain.
        // A separate BuiltinClassLoader with a null parent cannot load uncached JDK classes.
        let is_system_or_jar = class_loader.loader_type() == Some(ClassLoaderType::System)
            || class_loader.name() == "jar";
        if is_system_or_jar {
            let vm = thread.vm()?;
            let root = vm.class_loader().read().await.clone();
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

        let _privileged = PrivilegedFrameGuard::enter(thread, None, None);
        let vm = thread.vm()?;
        let builtin_class_loader = if *vm.java_class_file_version() == JAVA_8 {
            // Application mirrors must carry the real loader so caller-based
            // Class.forName remains distinct from an explicit bootstrap lookup.
            let builtin_class_loader = thread
                .try_invoke(
                    "java.lang.ClassLoader",
                    "getSystemClassLoader()Ljava/lang/ClassLoader;",
                    &[],
                )
                .await?;
            class_loader
                .set_object(Some(builtin_class_loader.clone()))
                .await;
            builtin_class_loader
        } else {
            let name: Value = name.to_object(thread).await?;
            let parent_class_loader = match class_loader.parent().await {
                Some(parent_class_loader) => {
                    to_class_loader_object(thread, &parent_class_loader).await?
                }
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
            let builtin_class_loader = thread
                .object(
                    "jdk.internal.loader.BuiltinClassLoader",
                    "Ljava/lang/String;Ljdk/internal/loader/BuiltinClassLoader;Ljdk/internal/loader/URLClassPath;",
                    &[name, parent_class_loader, url_class_path],
                )
                .await?;
            class_loader
                .set_object(Some(builtin_class_loader.clone()))
                .await;
            builtin_class_loader
        };

        Ok(builtin_class_loader)
    })
}

impl<T: Thread + 'static> JavaObject<T> for Arc<ClassLoader> {
    fn to_object<'a>(&'a self, thread: &'a T) -> crate::BoxFuture<'a, Result<Value>> {
        Box::pin(async move { to_class_loader_object(thread, self).await })
    }
}

/// Convert a Class to a Class object.
fn to_class_object<'a, T: Thread + 'static>(
    thread: &'a T,
    class: &'a Arc<Class>,
) -> crate::BoxFuture<'a, Result<Value>> {
    Box::pin(async move {
        let vm = thread.vm()?;
        let java_version = vm.java_class_file_version();

        // Return cached object if available, updating module if necessary
        if let Some(object) = class.object()? {
            crate::ClassRegistry::for_vm(&*vm)?.register_mirror(&object, class.clone());
            if *java_version > JAVA_8 {
                update_cached_class_module(thread, class, &object).await?;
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
                Some(class_loader) => to_class_loader_object(thread, &class_loader).await?,
                None => Value::Object(None),
            }
        } else {
            component_type_object
                .as_object_ref()?
                .value("classLoader")?
        };
        let module = if *java_version > JAVA_8 && !component_type_object.is_null() {
            component_type_object.as_object_ref()?.value("module")?
        } else if let Some(module) =
            crate::ClassRegistry::for_vm(&*vm)?.package_module(class, &class_loader_object)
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
        crate::ClassRegistry::for_vm(&*vm)?.register_mirror(&result, class.clone());
        Ok(result)
    })
}

/// Update the module field on a cached Class object for Java 9+.
fn update_cached_class_module<'a, T: Thread + 'static>(
    thread: &'a T,
    class: &'a Arc<Class>,
    object: &'a Value,
) -> crate::BoxFuture<'a, Result<()>> {
    Box::pin(async move {
        let vm = thread.vm()?;
        let current_module = object.as_object_ref()?.value("module")?;
        if !current_module.is_null() {
            return Ok(());
        }

        if let Some(class_loader) = class.class_loader()? {
            let class_loader_object = to_class_loader_object(thread, &class_loader).await?;
            if !class_loader_object.is_null() {
                let mut module = thread
                    .try_invoke(
                        "java.lang.ClassLoader",
                        "getUnnamedModule()Ljava/lang/Module;",
                        std::slice::from_ref(&class_loader_object),
                    )
                    .await?;

                // If the unnamed module is null, create one
                if module.is_null() {
                    module = create_unnamed_module(thread, &class_loader_object).await?;
                    // Store it in the class loader's unnamedModule field
                    let mut loader_obj = class_loader_object.as_object_mut()?;
                    let _ = loader_obj.set_value_unchecked("unnamedModule", module.clone());
                }

                let mut object_mut = object.as_object_mut()?;
                object_mut.set_value_unchecked("module", module)?;
            }
        } else {
            // For bootstrap classes, try named module first, then unnamed
            if let Ok(Some(module_name)) = class.module_name()
                && let Some(module) = vm
                    .module_system()
                    .get_module(&module_name)
                    .and_then(|m| m.module_object)
            {
                let mut object_mut = object.as_object_mut()?;
                object_mut.set_value_unchecked("module", module)?;
                return Ok(());
            }

            let package = ClassLoader::package_from_class_name(class.name());

            // First, try to get the module from the defined modules (from defineModule0)
            if let Some(module) = vm.module_system().get_module_for_package(package) {
                let mut object_mut = object.as_object_mut()?;
                object_mut.set_value_unchecked("module", module)?;
                return Ok(());
            }

            // Fall back to the boot loader's unnamed module
            if let Some(module) = vm.module_system().boot_unnamed_module() {
                let mut object_mut = object.as_object_mut()?;
                object_mut.set_value_unchecked("module", module)?;
                return Ok(());
            }

            // If no boot unnamed module exists yet, create one
            let module = create_boot_unnamed_module(thread).await?;
            vm.module_system().set_boot_unnamed_module(module.clone());
            let mut object_mut = object.as_object_mut()?;
            object_mut.set_value_unchecked("module", module)?;
        }

        Ok(())
    })
}

/// Create an unnamed module for the boot class loader.
fn create_boot_unnamed_module<T: Thread + 'static>(
    thread: &T,
) -> crate::BoxFuture<'_, Result<Value>> {
    Box::pin(async move {
        let module_class_name = JavaStr::try_from_str("java/lang/Module")?;
        let module_class = thread.load_and_link_class(module_class_name).await?;
        let vm = thread.vm()?;
        let module_object = Object::new_in_async(vm.garbage_collector(), module_class).await?;

        Ok(Value::try_from_object_async(vm.garbage_collector(), module_object).await?)
    })
}

/// Create a minimal named module for a bootstrap class loaded while the VM is using the
/// resolved package-to-module map.
fn create_named_boot_module<'a, T: Thread + 'static>(
    thread: &'a T,
    module_name: &'a str,
    package: &'a str,
) -> crate::BoxFuture<'a, Result<Value>> {
    Box::pin(async move {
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
        if vm.module_system().is_resolved_configuration_materialized() {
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
    })
}

/// Get the module for a class based on Java version and class loader.
fn get_class_module<'a, T: Thread + 'static>(
    thread: &'a T,
    class: &'a Arc<Class>,
    class_loader_object: &'a Value,
) -> crate::BoxFuture<'a, Result<Value>> {
    Box::pin(async move {
        let vm = thread.vm()?;
        let java_version = vm.java_class_file_version();

        if *java_version <= JAVA_8 {
            return Ok(Value::Object(None));
        }

        if class_loader_object.is_null() {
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

            if package.is_empty() && class.is_primitive() {
                if let Some(module) = vm
                    .module_system()
                    .get_module("java.base")
                    .and_then(|m| m.module_object)
                {
                    return Ok(module);
                }
                if let Some(module) = vm.module_system().get_module_for_package("java/lang") {
                    return Ok(module);
                }
            }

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

            if let Some(module) = vm.module_system().boot_unnamed_module() {
                return Ok(module);
            }

            let module = create_boot_unnamed_module(thread).await?;
            if !module.is_null() {
                vm.module_system().set_boot_unnamed_module(module.clone());
            }
            return Ok(module);
        }

        // For classes loaded by built-in loaders or a loader that owns the package's named module,
        // assign the registered named module instead of the loader's unnamed module.
        let package = ClassLoader::package_from_class_name(class.name());
        if let Some(module) = vm.module_system().get_module_for_package(package) {
            let same_loader = module.as_object_ref().is_ok_and(|m| {
                matches!(
                    (m.value("loader"), class_loader_object),
                    (Ok(Value::Object(Some(owner))), Value::Object(Some(loader)))
                        if owner.ptr_eq(loader)
                )
            });
            let builtin_loader = class.class_loader()?.is_some_and(|loader| {
                matches!(
                    loader.loader_type(),
                    Some(
                        ClassLoaderType::Bootstrap
                            | ClassLoaderType::Platform
                            | ClassLoaderType::System
                    )
                )
            });
            if same_loader || builtin_loader {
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

        if module.is_null() {
            let module = create_unnamed_module(thread, class_loader_object).await?;
            let mut loader_obj = class_loader_object.as_object_mut()?;
            let _ = loader_obj.set_value_unchecked("unnamedModule", module.clone());
            return Ok(module);
        }

        Ok(module)
    })
}

/// Create an unnamed module for the given class loader.
fn create_unnamed_module<'a, T: Thread + 'static>(
    thread: &'a T,
    class_loader_object: &'a Value,
) -> crate::BoxFuture<'a, Result<Value>> {
    Box::pin(async move {
        let module_class_name = JavaStr::try_from_str("java/lang/Module")?;
        let module_class = thread.load_and_link_class(module_class_name).await?;
        let vm = thread.vm()?;
        let mut module_object = Object::new_in_async(vm.garbage_collector(), module_class).await?;
        module_object.set_value_unchecked("loader", class_loader_object.clone())?;

        Ok(Value::try_from_object_async(vm.garbage_collector(), module_object).await?)
    })
}

/// Resolve (and lazily build/cache) the dynamic `ProtectionDomain` for `class`.
///
/// Uses `SecureClassLoader.getProtectionDomain(CodeSource)` when `class`'s defining loader is a
/// `SecureClassLoader` (granting default `AppClassLoader`/`URLClassLoader` permissions and
/// sharing cached domains per `CodeSource`), and falls back to the 4-argument dynamic
/// `ProtectionDomain(CodeSource, PermissionCollection, ClassLoader, Principal[])` constructor so
/// `Policy` is dynamically consulted.
///
/// When `code_signers` is `Some` (from signed JAR verification), it is attached to the
/// `CodeSource` and replaces any previously unverified domain.
pub fn build_protection_domain_for_class<'a, T: Thread + 'static>(
    thread: &'a T,
    class: &'a Arc<Class>,
    code_signers: Option<Value>,
) -> crate::BoxFuture<'a, Result<Value>> {
    Box::pin(async move {
        if code_signers.is_none()
            && let Some(existing) = class.protection_domain()?
        {
            return Ok(existing);
        }
        if class.is_primitive() || class.is_array() {
            return Ok(Value::Object(None));
        }
        let class_loader = class.class_loader()?;
        if let Some(loader) = &class_loader
            && loader.loader_type() == Some(ClassLoaderType::Bootstrap)
        {
            return Ok(Value::Object(None));
        }
        let Some(url_str) = class.class_file().code_source_url.as_deref() else {
            return Ok(Value::Object(None));
        };

        let _privileged = PrivilegedFrameGuard::enter(thread, None, None);
        let url_string = url_str.to_object(thread).await?;
        let url = thread
            .object("java/net/URL", "Ljava/lang/String;", &[url_string])
            .await?;
        let code_source = match code_signers {
            Some(signers) if !signers.is_null() => {
                thread
                    .object(
                        "java/security/CodeSource",
                        "Ljava/net/URL;[Ljava/security/CodeSigner;",
                        &[url, signers],
                    )
                    .await?
            }
            _ => {
                thread
                    .object(
                        "java/security/CodeSource",
                        "Ljava/net/URL;[Ljava/security/cert/Certificate;",
                        &[url, Value::Object(None)],
                    )
                    .await?
            }
        };

        let loader_obj = match &class_loader {
            Some(loader) => to_class_loader_object(thread, loader).await?,
            None => Value::Object(None),
        };

        if !loader_obj.is_null()
            && let Ok(loader_class) = loader_obj.as_object_ref().map(|obj| obj.class().clone())
            && let Ok(secure_cl_class) = thread.class("java/security/SecureClassLoader").await
            && secure_cl_class
                .is_assignable_from(thread, &loader_class)
                .await
                .unwrap_or(false)
            && let Some(method) = secure_cl_class.method(
                "getProtectionDomain",
                "(Ljava/security/CodeSource;)Ljava/security/ProtectionDomain;",
            )
            && let Ok(pd) = thread
                .try_execute(
                    &secure_cl_class,
                    &method,
                    &[loader_obj.clone(), code_source.clone()],
                )
                .await
            && !pd.is_null()
        {
            class.set_protection_domain(Some(pd.clone()))?;
            return Ok(pd);
        }

        let pd = thread
            .object(
                "java/security/ProtectionDomain",
                "Ljava/security/CodeSource;Ljava/security/PermissionCollection;Ljava/lang/ClassLoader;[Ljava/security/Principal;",
                &[code_source, Value::Object(None), loader_obj, Value::Object(None)],
            )
            .await?;
        class.set_protection_domain(Some(pd.clone()))?;
        Ok(pd)
    })
}

/// Build the constructor descriptor and parameters for creating a Class object.
fn build_class_constructor_params<'a, T: Thread + 'static>(
    thread: &'a T,
    class: &'a Arc<Class>,
    java_version: &'a ristretto_classfile::Version,
    class_loader_object: Value,
    component_type_object: Value,
    module: Value,
) -> crate::BoxFuture<'a, Result<(&'static str, Vec<Value>, Value)>> {
    Box::pin(async move {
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
            let protection_domain = build_protection_domain_for_class(thread, class, None).await?;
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
    })
}

/// Get the component type object for an array class.
fn get_component_type_object<'a, T: Thread + 'static>(
    thread: &'a T,
    class: &'a Arc<Class>,
) -> crate::BoxFuture<'a, Result<Value>> {
    Box::pin(async move {
        if !class.is_array() {
            return Ok(Value::Object(None));
        }
        let vm = thread.vm()?;
        let loader = vm.class_loader().read().await.clone();
        if let Some(component) = loader.array_component_class(class).await? {
            let component = thread.resolve_class(&component, false).await?;
            to_class_object(thread, &component).await
        } else {
            Ok(Value::Object(None))
        }
    })
}

impl<T: Thread + 'static> JavaObject<T> for Arc<Class> {
    fn to_object<'a>(&'a self, thread: &'a T) -> crate::BoxFuture<'a, Result<Value>> {
        // Construction installs componentType once; reuse the cached mirror and
        // the existing future instead of wrapping it in another allocation.
        to_class_object(thread, self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils;
    use ahash::AHashMap;
    use ristretto_classfile::{
        JAVA_8, JAVA_9, JAVA_11, JAVA_16, JAVA_17, JAVA_25, JavaStr, JavaString, Version,
    };
    use ristretto_classloader::ClassPath;
    use ristretto_classloader::module::ResolvedConfiguration;
    use std::ffi::OsString;

    fn class_with_loader(name: &str, class_loader: &Arc<ClassLoader>) -> Result<Arc<Class>> {
        let class_file = test_utils::class_file(name, &[], None)?;
        let class = Class::from(Some(Arc::downgrade(class_loader)), class_file)?;
        Ok(class)
    }

    fn class_object_with_null_module<T: Thread + 'static>(
        thread: &T,
    ) -> crate::BoxFuture<'_, Result<Value>> {
        Box::pin(async move {
            thread
                .object("java.lang.Class", "Ljava/lang/ClassLoader;", &[])
                .await
        })
    }

    #[tokio::test]
    async fn test_primitive_and_value_to_object() -> Result<()> {
        let vm = test_utils::MockVm::new(JAVA_17);
        let thread = test_utils::MockThread::new(vm);

        assert_eq!(true.to_object(&*thread).await?, Value::Int(1));
        assert_eq!('*'.to_object(&*thread).await?, Value::Int(42));
        assert_eq!(42i8.to_object(&*thread).await?, Value::Int(42));
        assert_eq!(42u8.to_object(&*thread).await?, Value::Int(42));
        assert_eq!(42i16.to_object(&*thread).await?, Value::Int(42));
        assert_eq!(42u16.to_object(&*thread).await?, Value::Int(42));
        assert_eq!(42i32.to_object(&*thread).await?, Value::Int(42));
        assert_eq!(42u32.to_object(&*thread).await?, Value::Int(42));
        assert_eq!(42i64.to_object(&*thread).await?, Value::Long(42));
        assert_eq!(42u64.to_object(&*thread).await?, Value::Long(42));
        assert_eq!(42isize.to_object(&*thread).await?, Value::Long(42));
        assert_eq!(42usize.to_object(&*thread).await?, Value::Long(42));
        assert_eq!(42.5f32.to_object(&*thread).await?, Value::Float(42.5));
        assert_eq!(42.5f64.to_object(&*thread).await?, Value::Double(42.5));

        assert_eq!(Value::Int(1).to_object(&*thread).await?, Value::Int(1));
        assert_eq!(Value::Long(2).to_object(&*thread).await?, Value::Long(2));
        assert_eq!(
            Value::Float(3.0).to_object(&*thread).await?,
            Value::Float(3.0)
        );
        assert_eq!(
            Value::Double(4.0).to_object(&*thread).await?,
            Value::Double(4.0)
        );
        assert_eq!(
            Value::Object(None).to_object(&*thread).await?,
            Value::Object(None)
        );
        assert!(Value::Unused.to_object(&*thread).await.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn test_string_storage() -> Result<()> {
        for version in [JAVA_8, JAVA_9, JAVA_11, JAVA_16, JAVA_17, JAVA_25] {
            let (vm, thread) = string_thread(&version).await?;
            for input in [
                "",
                "java/lang/String",
                "a\0b",
                "\u{7f}\u{80}\u{ff}",
                "\u{100}\u{7ff}\u{800}\u{d7ff}\u{e000}\u{ffff}",
                "\u{1f600}\u{10ffff}",
                "ascii \u{e9}\0\u{100}\u{1f600}",
            ] {
                let owned = input.to_owned();
                let java_string = JavaString::from(input);
                let expected: Vec<u16> = input.encode_utf16().collect();
                for value in [
                    input.to_object(&*thread).await?,
                    owned.to_object(&*thread).await?,
                    java_string.as_java_str().to_object(&*thread).await?,
                ] {
                    assert_string_storage(&value, &expected, version)?;
                    assert_eq!(input, value.as_string()?);
                }
            }
            assert_eq!(0, vm.java_class_file_version_reads());
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_java_str_preserves_surrogates() -> Result<()> {
        // Lone high/low surrogates, a reversed pair, and a valid pair.
        let inputs: &[(&[u8], &[u16])] = &[
            (&[0xed, 0xa0, 0x80], &[0xd800]),
            (&[0xed, 0xbf, 0xbf], &[0xdfff]),
            (&[0xed, 0xb0, 0x80, 0xed, 0xa0, 0x80], &[0xdc00, 0xd800]),
            (&[0xed, 0xa0, 0xbd, 0xed, 0xb8, 0x80], &[0xd83d, 0xde00]),
        ];
        for version in [JAVA_8, JAVA_9, JAVA_11, JAVA_16, JAVA_17, JAVA_25] {
            let (vm, thread) = string_thread(&version).await?;
            for (bytes, expected) in inputs {
                let java_str = JavaStr::from_mutf8(bytes)?;
                let value = java_str.to_object(&*thread).await?;
                assert_string_storage(&value, expected, version)?;
            }
            assert_eq!(0, vm.java_class_file_version_reads());
        }
        Ok(())
    }

    async fn string_thread(
        version: &Version,
    ) -> Result<(Arc<test_utils::MockVm>, Arc<test_utils::MockThread>)> {
        let vm = test_utils::MockVm::new(*version);
        let thread = test_utils::MockThread::new(vm.clone());
        let fields: &[(&str, &str)] = if version <= &JAVA_8 {
            &[("value", "[C"), ("hash", "I")]
        } else if version >= &JAVA_17 {
            &[
                ("value", "[B"),
                ("hash", "I"),
                ("coder", "B"),
                ("hashIsZero", "Z"),
            ]
        } else {
            &[("value", "[B"), ("hash", "I"), ("coder", "B")]
        };
        thread
            .register_class(test_utils::class("java/lang/String", fields)?)
            .await?;
        Ok((vm, thread))
    }

    fn assert_string_storage(value: &Value, expected: &[u16], version: Version) -> Result<()> {
        let object = value.as_object_ref()?;
        assert_eq!("java/lang/String", object.class().name());
        assert_eq!(Value::Int(0), object.value("hash")?);
        let array = object.value("value")?;
        if version <= JAVA_8 {
            assert_eq!(expected, &*array.as_char_vec_ref()?);
        } else {
            let latin1 = expected.iter().all(|&unit| unit <= 0xff);
            assert_eq!(Value::Int(i32::from(!latin1)), object.value("coder")?);
            let bytes = array.as_byte_vec_ref()?;
            if latin1 {
                let actual: Vec<u16> = bytes
                    .iter()
                    .map(|&byte| u16::from(byte.cast_unsigned()))
                    .collect();
                assert_eq!(expected, actual);
            } else {
                assert_eq!(expected.len() * 2, bytes.len());
                let actual: Vec<u16> = bytes
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|&pair| u16::from_ne_bytes(pair.map(i8::cast_unsigned)))
                    .collect();
                assert_eq!(expected, actual);
            }
            if version >= JAVA_17 {
                assert_eq!(Value::Int(0), object.value("hashIsZero")?);
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_string_and_java_str_to_object_versions() -> Result<()> {
        let java8_thread = test_utils::MockThread::new(test_utils::MockVm::new(JAVA_8));
        assert!("latin".to_object(&*java8_thread).await?.is_object());

        let java17_thread = test_utils::MockThread::new(test_utils::MockVm::new(JAVA_17));
        assert!("latin".to_object(&*java17_thread).await?.is_object());
        assert!("\u{0100}".to_object(&*java17_thread).await?.is_object());
        assert!(
            "owned"
                .to_string()
                .to_object(&*java17_thread)
                .await?
                .is_object()
        );

        let java11_thread = test_utils::MockThread::new(test_utils::MockVm::new(JAVA_11));
        assert!("latin".to_object(&*java11_thread).await?.is_object());

        let fast_java_str = JavaStr::try_from_str("fast")?;
        assert!(fast_java_str.to_object(&*java17_thread).await?.is_object());

        let slow_latin1 = JavaString::from("a\u{0}b");
        assert!(
            slow_latin1
                .as_java_str()
                .to_object(&*java17_thread)
                .await?
                .is_object()
        );

        let slow_utf16 = JavaString::from("\u{1f600}");
        assert!(
            slow_utf16
                .as_java_str()
                .to_object(&*java17_thread)
                .await?
                .is_object()
        );
        assert!(
            slow_utf16
                .as_java_str()
                .to_object(&*java8_thread)
                .await?
                .is_object()
        );
        assert!(
            slow_latin1
                .as_java_str()
                .to_object(&*java11_thread)
                .await?
                .is_object()
        );

        let bad_vm = test_utils::MockVm::new(JAVA_17);
        let bad_thread = test_utils::MockThread::new(bad_vm);
        let bad_string_class = test_utils::class(
            "java/lang/String",
            &[("value", "[B"), ("hash", "I"), ("coder", "I")],
        )
        .expect("bad string class");
        bad_thread.register_class(bad_string_class).await?;
        assert!("bad".to_object(&*bad_thread).await.is_err());
        assert!(
            slow_latin1
                .as_java_str()
                .to_object(&*bad_thread)
                .await
                .is_err()
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_string_slices_to_object() -> Result<()> {
        let thread = test_utils::MockThread::new(test_utils::MockVm::new(JAVA_17));

        let str_values = ["str one", "str two"];
        assert_string_array(
            &str_values.as_slice().to_object(&*thread).await?,
            &str_values,
        )?;

        let string_values = [String::from("String one"), String::from("String two")];
        assert_string_array(
            &string_values.as_slice().to_object(&*thread).await?,
            &["String one", "String two"],
        )?;

        let os_str_values = [OsStr::new("OsStr one"), OsStr::new("OsStr two")];
        assert_string_array(
            &os_str_values.as_slice().to_object(&*thread).await?,
            &["OsStr one", "OsStr two"],
        )?;

        let os_string_values = [
            OsString::from("OsString one"),
            OsString::from("OsString two"),
        ];
        assert_string_array(
            &os_string_values.as_slice().to_object(&*thread).await?,
            &["OsString one", "OsString two"],
        )?;

        assert_string_array(&(&[] as &[&str]).to_object(&*thread).await?, &[] as &[&str])?;
        Ok(())
    }

    fn assert_string_array(value: &Value, expected: &[&str]) -> Result<()> {
        let (class, values) = value.as_class_vec_ref()?;
        assert_eq!("[Ljava/lang/String;", class.name());
        assert_eq!(expected.len(), values.len());
        for (value, expected) in values.iter().zip(expected) {
            assert_eq!(*expected, value.as_string()?);
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_class_loader_to_object_paths() -> Result<()> {
        let java17_thread = test_utils::MockThread::new(test_utils::MockVm::new(JAVA_17));
        let cached_loader = ClassLoader::new("cached", ClassPath::new(Vec::new()));
        cached_loader.set_object(Some(Value::Int(99))).await;
        assert_eq!(
            cached_loader.to_object(&*java17_thread).await?,
            Value::Int(99)
        );

        let bootstrap_loader =
            ClassLoader::new_builtin(ClassLoaderType::Bootstrap, ClassPath::new(Vec::new()));
        assert_eq!(
            bootstrap_loader.to_object(&*java17_thread).await?,
            Value::Object(None)
        );

        let java8_thread = test_utils::MockThread::new(test_utils::MockVm::new(JAVA_8));
        let java8_loader = ClassLoader::new("app", ClassPath::new(Vec::new()));
        java8_thread.fail_next_try_invoke();
        assert!(java8_loader.to_object(&*java8_thread).await.is_err());
        assert!(java8_loader.object().await.is_none());

        let parent_loader = ClassLoader::new("parent", ClassPath::new(Vec::new()));
        let child_loader = ClassLoader::new("child", ClassPath::new(Vec::new()));
        child_loader.set_parent(Some(parent_loader)).await;
        assert!(child_loader.to_object(&*java17_thread).await?.is_object());

        let no_parent_loader = ClassLoader::new("standalone", ClassPath::new(Vec::new()));
        assert!(
            no_parent_loader
                .to_object(&*java17_thread)
                .await?
                .is_object()
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_class_to_object_constructor_versions_and_modules() -> Result<()> {
        let java8_thread = test_utils::MockThread::new(test_utils::MockVm::new(JAVA_8));
        let java8_class = test_utils::class("example/Java8Class", &[])?;
        assert!(java8_class.to_object(&*java8_thread).await?.is_object());

        let java17_vm = test_utils::MockVm::new(JAVA_17);
        let java17_thread = test_utils::MockThread::new(java17_vm.clone());
        let package_module = java17_vm.object_value("java/lang/Module")?;
        java17_vm
            .module_system()
            .set_module_for_package("example", package_module);
        let mapped_module_class = test_utils::class("example/MappedModuleClass", &[])?;
        assert!(
            mapped_module_class
                .to_object(&*java17_thread)
                .await?
                .is_object()
        );

        let boot_module = java17_vm.object_value("java/lang/Module")?;
        java17_vm
            .module_system()
            .set_boot_unnamed_module(boot_module);
        let boot_module_class = test_utils::class("other/BootModuleClass", &[])?;
        assert!(
            boot_module_class
                .to_object(&*java17_thread)
                .await?
                .is_object()
        );

        let fresh_thread = test_utils::MockThread::new(test_utils::MockVm::new(JAVA_17));
        let creates_boot_module_class = test_utils::class("fresh/BootModuleClass", &[])?;
        assert!(
            creates_boot_module_class
                .to_object(&*fresh_thread)
                .await?
                .is_object()
        );

        let loader = ClassLoader::new("loader", ClassPath::new(Vec::new()));
        let loaded_class = class_with_loader("loaded/WithLoader", &loader)?;
        assert!(loaded_class.to_object(&*java17_thread).await?.is_object());
        let second_loaded_class = class_with_loader("loaded/SecondWithLoader", &loader)?;
        assert!(
            second_loaded_class
                .to_object(&*java17_thread)
                .await?
                .is_object()
        );

        let java25_thread = test_utils::MockThread::new(test_utils::MockVm::new(JAVA_25));
        let with_code_source = test_utils::class_with_code_source(
            "example/WithCodeSource",
            &[],
            "file:/tmp/example.jar",
        )
        .expect("class with code source");
        assert!(
            with_code_source
                .to_object(&*java25_thread)
                .await?
                .is_object()
        );
        let without_code_source = test_utils::class("example/WithoutCodeSource", &[])?;
        assert!(
            without_code_source
                .to_object(&*java25_thread)
                .await?
                .is_object()
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_class_to_object_creates_named_boot_module() -> Result<()> {
        let package_map =
            AHashMap::from_iter([("named/package".to_string(), "named.module".to_string())]);
        let configuration = ResolvedConfiguration::new(
            std::collections::BTreeMap::new(),
            package_map,
            AHashMap::default(),
            AHashMap::default(),
        );
        let vm = test_utils::MockVm::with_resolved_configuration(JAVA_17, configuration);
        let thread = test_utils::MockThread::new(vm.clone());

        let class = test_utils::class("named/package/First", &[])?;
        assert!(class.to_object(&*thread).await?.is_object());

        let defined_module = vm
            .module_system()
            .get_module("named.module")
            .expect("named module");
        assert!(defined_module.module_object.is_some());
        assert!(defined_module.packages.contains("named.package"));

        let second_class = test_utils::class("named/package/Second", &[])?;
        assert!(second_class.to_object(&*thread).await?.is_object());
        assert_eq!(
            defined_module.module_object,
            vm.module_system()
                .get_module("named.module")
                .and_then(|module| module.module_object)
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_cached_class_module_updates() -> Result<()> {
        let java8_thread = test_utils::MockThread::new(test_utils::MockVm::new(JAVA_8));
        let java8_class = test_utils::class("cached/Java8", &[])?;
        java8_class.set_object(Some(class_object_with_null_module(&*java8_thread).await?))?;
        assert!(java8_class.to_object(&*java8_thread).await?.is_object());

        let loader_thread = test_utils::MockThread::new(test_utils::MockVm::new(JAVA_17));
        let loader = ClassLoader::new("loader", ClassPath::new(Vec::new()));
        let loaded_class = class_with_loader("cached/Loaded", &loader)?;
        let cached_object = class_object_with_null_module(&*loader_thread).await?;
        loaded_class.set_object(Some(cached_object))?;
        assert!(loaded_class.to_object(&*loader_thread).await?.is_object());
        let second_loaded_class = class_with_loader("cached/SecondLoaded", &loader)?;
        let second_cached_object = class_object_with_null_module(&*loader_thread).await?;
        second_loaded_class.set_object(Some(second_cached_object))?;
        assert!(
            second_loaded_class
                .to_object(&*loader_thread)
                .await?
                .is_object()
        );
        let bootstrap_loader =
            ClassLoader::new_builtin(ClassLoaderType::Bootstrap, ClassPath::new(Vec::new()));
        let bootstrap_loaded_class =
            class_with_loader("cached/BootstrapLoaded", &bootstrap_loader)?;
        let bootstrap_cached_object = class_object_with_null_module(&*loader_thread).await?;
        bootstrap_loaded_class.set_object(Some(bootstrap_cached_object))?;
        assert!(
            bootstrap_loaded_class
                .to_object(&*loader_thread)
                .await?
                .is_object()
        );

        let bad_cached_class = test_utils::class("bad/Cached", &[])?;
        bad_cached_class.set_object(Some(Value::Int(0)))?;
        assert!(bad_cached_class.to_object(&*loader_thread).await.is_err());

        let mapped_vm = test_utils::MockVm::new(JAVA_17);
        let mapped_thread = test_utils::MockThread::new(mapped_vm.clone());
        let module = mapped_vm.object_value("java/lang/Module")?;
        mapped_vm
            .module_system()
            .set_module_for_package("cached", module);
        let mapped_class = test_utils::class("cached/Mapped", &[])?;
        mapped_class.set_object(Some(class_object_with_null_module(&*mapped_thread).await?))?;
        assert!(mapped_class.to_object(&*mapped_thread).await?.is_object());

        let boot_vm = test_utils::MockVm::new(JAVA_17);
        let boot_thread = test_utils::MockThread::new(boot_vm.clone());
        let boot_module = boot_vm.object_value("java/lang/Module")?;
        boot_vm.module_system().set_boot_unnamed_module(boot_module);
        let boot_class = test_utils::class("boot/Cached", &[])?;
        boot_class.set_object(Some(class_object_with_null_module(&*boot_thread).await?))?;
        assert!(boot_class.to_object(&*boot_thread).await?.is_object());

        let fresh_thread = test_utils::MockThread::new(test_utils::MockVm::new(JAVA_17));
        let fresh_class = test_utils::class("fresh/Cached", &[])?;
        fresh_class.set_object(Some(class_object_with_null_module(&*fresh_thread).await?))?;
        assert!(fresh_class.to_object(&*fresh_thread).await?.is_object());

        let already_set_class = test_utils::class("already/Set", &[])?;
        let already_set_object = class_object_with_null_module(&*fresh_thread).await?;
        {
            let mut object = already_set_object.as_object_mut()?;
            let module = fresh_thread
                .vm()?
                .object("java/lang/Module", "()V", &[])
                .await?;
            object.set_value_unchecked("module", module)?;
        }
        already_set_class.set_object(Some(already_set_object))?;
        assert!(
            already_set_class
                .to_object(&*fresh_thread)
                .await?
                .is_object()
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_array_class_to_object_sets_component_type() -> Result<()> {
        let thread = test_utils::MockThread::new(test_utils::MockVm::new(JAVA_17));
        let component_class = thread.class("int").await?;
        let loader = thread.vm()?.class_loader().read().await.clone();
        loader.register(component_class.clone()).await?;
        let array_class = loader.array_class(&component_class, 1).await?;
        let array = array_class.to_object(&*thread).await?;
        let component = component_class.to_object(&*thread).await?;
        assert_eq!(array.as_object_ref()?.value("componentType")?, component);
        let cached = array_class.to_object(&*thread).await?;
        assert_eq!(cached, array);
        assert_eq!(cached.as_object_ref()?.value("componentType")?, component);
        Ok(())
    }

    fn class_with_static_fields(name: &str, fields: &[(&str, &str)]) -> Result<Arc<Class>> {
        let mut cf = test_utils::class_file(name, fields, None)?;
        for field in &mut cf.fields {
            field.access_flags |= ristretto_classfile::FieldAccessFlags::STATIC;
        }
        Ok(Class::from(None, cf)?)
    }

    #[expect(clippy::too_many_lines)]
    #[tokio::test]
    async fn test_java_object_system_loader_and_module_branches() -> Result<()> {
        // Java 8: non-failing ClassLoader::to_object + System loader reusing `ClassLoader.scl`.
        let vm8 = test_utils::MockVm::new(JAVA_8);
        let thread8 = test_utils::MockThread::new(vm8.clone());
        let app8 = ClassLoader::new("app", ClassPath::new(Vec::new()));
        let app8_obj = app8.to_object(&*thread8).await?;
        assert_eq!(app8.object().await, Some(app8_obj));

        let cl_cls = class_with_static_fields(
            "java/lang/ClassLoader",
            &[("scl", "Ljava/lang/ClassLoader;")],
        )?;
        let scl_obj = vm8.object_value("java/lang/ClassLoader")?;
        cl_cls.set_static_value("scl", scl_obj.clone())?;
        vm8.class_loader().read().await.register(cl_cls).await?;
        let sys8 = ClassLoader::new_builtin(ClassLoaderType::System, ClassPath::new(Vec::new()));
        assert_eq!(sys8.to_object(&*thread8).await?, scl_obj);

        // Java 17: System loader reusing `ClassLoaders.APP_LOADER`.
        let vm17 = test_utils::MockVm::new(JAVA_17);
        let thread17 = test_utils::MockThread::new(vm17.clone());
        let loaders_cls = class_with_static_fields(
            "jdk/internal/loader/ClassLoaders",
            &[("APP_LOADER", "Ljava/lang/ClassLoader;")],
        )?;
        let app_loader_obj = vm17.object_value("java/lang/ClassLoader")?;
        loaders_cls.set_static_value("APP_LOADER", app_loader_obj.clone())?;
        vm17.class_loader()
            .read()
            .await
            .register(loaders_cls)
            .await?;
        let sys17 = ClassLoader::new_builtin(ClassLoaderType::System, ClassPath::new(Vec::new()));
        assert_eq!(sys17.to_object(&*thread17).await?, app_loader_obj);

        // Package module lookup from ClassRegistry on class mirror creation.
        let named_mod = vm17.object_value("java/lang/Module")?;
        let mod_name = "custom.mod".to_object(&*thread17).await?;
        {
            let mut m = named_mod.as_object_mut()?;
            m.set_value_unchecked("name", mod_name)?;
            m.set_value_unchecked("loader", app_loader_obj.clone())?;
        }
        let pkg = "reg.pkg".to_string();
        crate::ClassRegistry::for_vm(&*vm17)?.register_module_packages(
            vm17.garbage_collector(),
            &named_mod,
            std::iter::once(&pkg),
        )?;
        let reg_cls = class_with_loader("reg/pkg/Widget", &sys17)?;
        let reg_mirror = reg_cls.to_object(&*thread17).await?;
        assert_eq!(reg_mirror.as_object_ref()?.value("module")?, named_mod);
        assert_eq!(reg_cls.module_name()?.as_deref(), Some("custom.mod"));

        // Bootstrap class with pre-assigned module_name:
        // 1) cached mirror update using existing defined module_object.
        let mut def_mod = DefinedModule::new("boot.named".to_string(), false);
        let boot_mod_obj = vm17.object_value("java/lang/Module")?;
        def_mod.module_object = Some(boot_mod_obj.clone());
        vm17.module_system().define_module(def_mod);
        let cached_named = test_utils::class("boot/named/Cached", &[])?;
        cached_named.set_module_name(Some("boot.named".to_string()))?;
        cached_named.set_object(Some(class_object_with_null_module(&*thread17).await?))?;
        let cached_mirror = cached_named.to_object(&*thread17).await?;
        assert_eq!(
            cached_mirror.as_object_ref()?.value("module")?,
            boot_mod_obj
        );

        // 2) uncached bootstrap class with module_name not yet defined -> create_named_boot_module.
        let uncached_named = test_utils::class("fresh/modpkg/Item", &[])?;
        uncached_named.set_module_name(Some("fresh.named".to_string()))?;
        let uncached_mirror = uncached_named.to_object(&*thread17).await?;
        assert!(!uncached_mirror.as_object_ref()?.value("module")?.is_null());

        // 3) primitive class resolving java/lang module via get_module_for_package("java/lang").
        let java_base_mod = vm17.object_value("java/lang/Module")?;
        vm17.module_system()
            .set_module_for_package("java/lang", java_base_mod.clone());
        let prim_cls = test_utils::class("boolean", &[])?;
        let prim_mirror = prim_cls.to_object(&*thread17).await?;
        assert_eq!(prim_mirror.as_object_ref()?.value("module")?, java_base_mod);

        // 4) Additional branches: non-null module on cached mirror, custom loader unnamed module,
        //    get_class_module with named module on java.base and builtin loader, and Java 25 constructor.
        let already_mod = prim_cls.to_object(&*thread17).await?;
        assert_eq!(already_mod.as_object_ref()?.value("module")?, java_base_mod);

        // Cached mirror on custom loader with null module -> update_cached_class_module loader path.
        let custom_cl = ClassLoader::new_custom("modcl", ClassPath::new(Vec::new()));
        let custom_cl_obj = vm17.object_value("java/lang/ClassLoader")?;
        custom_cl.set_object(Some(custom_cl_obj.clone())).await;
        let cached_custom_cls = class_with_loader("custom/CachedNoMod", &custom_cl)?;
        cached_custom_cls.set_object(Some(class_object_with_null_module(&*thread17).await?))?;
        let cached_custom_mirror = cached_custom_cls.to_object(&*thread17).await?;
        assert!(
            !cached_custom_mirror
                .as_object_ref()?
                .value("module")?
                .is_null()
        );

        // Builtin System loader class whose package has a registered module -> returns that module.
        let builtin_pkg_mod = vm17.object_value("java/lang/Module")?;
        vm17.module_system()
            .set_module_for_package("sys/pkg", builtin_pkg_mod.clone());
        let sys_pkg_cls = class_with_loader("sys/pkg/App", &sys17)?;
        let sys_pkg_mirror = sys_pkg_cls.to_object(&*thread17).await?;
        assert_eq!(
            sys_pkg_mirror.as_object_ref()?.value("module")?,
            builtin_pkg_mod
        );

        // Array class inheriting component's classLoader and module.
        let arr_cls = sys17.array_class(&sys_pkg_cls, 1).await?;
        thread17.register_class(sys_pkg_cls.clone()).await?;
        vm17.class_loader()
            .read()
            .await
            .register(sys_pkg_cls)
            .await?;
        let arr_mirror = arr_cls.to_object(&*thread17).await?;
        assert!(!arr_mirror.as_object_ref()?.value("module")?.is_null());

        // Java 25 class constructor params & protection domain (with code_source_url + signers).
        let vm25 = test_utils::MockVm::new(JAVA_25);
        let thread25 = test_utils::MockThread::new(vm25.clone());
        let mut cf25 = test_utils::class_file("app/Signed", &[], None)?;
        cf25.code_source_url = Some("file:///tmp/app.jar".to_string());
        let app_cl25 = ClassLoader::new_custom("app25", ClassPath::new(Vec::new()));
        let app_cl25_obj = vm25.object_value("java/lang/ClassLoader")?;
        app_cl25.set_object(Some(app_cl25_obj)).await;
        let cls25 = Class::from(Some(Arc::downgrade(&app_cl25)), cf25)?;
        let mirror25 = cls25.to_object(&*thread25).await?;
        assert!(mirror25.is_object());
        let signers = vm25.object_value("java/lang/Object")?;
        let pd_signed =
            build_protection_domain_for_class(&*thread25, &cls25, Some(signers)).await?;
        assert!(pd_signed.is_object());
        // Cached protection domain fast path.
        let pd_cached = build_protection_domain_for_class(&*thread25, &cls25, None).await?;
        assert_eq!(pd_cached, pd_signed);
        // Primitive/array/bootstrap return null protection domain.
        let boot_loader25 =
            ClassLoader::new_builtin(ClassLoaderType::Bootstrap, ClassPath::new(Vec::new()));
        let boot_type25 = class_with_loader("boot/Cls", &boot_loader25)?;
        assert!(
            build_protection_domain_for_class(&*thread25, &boot_type25, None)
                .await?
                .is_null()
        );
        assert!(
            build_protection_domain_for_class(&*thread25, &prim_cls, None)
                .await?
                .is_null()
        );
        // Java 17 ClassLoader::to_object with parent chain (bootstrap -> child).
        let child_cl = ClassLoader::new("child", ClassPath::new(Vec::new()));
        child_cl.set_parent(Some(boot_loader25)).await;
        let child_obj = child_cl.to_object(&*thread17).await?;
        assert!(child_obj.is_object());
        Ok(())
    }
}
