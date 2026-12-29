use super::{get_class, get_class_no_init};
use ristretto_classfile::JavaStr;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::{Class, GcObject, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaError::{ClassNotFoundException, NullPointerException};
use ristretto_types::{BoxFuture, ClassRegistry, JavaObject, Parameters, Result, Thread, VM};
use std::sync::Arc;
use tracing::debug;

#[intrinsic_method("java/lang/Class.desiredAssertionStatus0(Ljava/lang/Class;)Z", Any)]
pub async fn desired_assertion_status_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let class_object = parameters.pop()?;
    if class_object.is_null() {
        return Ok(Some(Value::from(false)));
    }

    let is_system_class = class_object
        .as_object_ref()?
        .value("classLoader")?
        .is_null();
    let class = get_class_no_init(&thread, &class_object).await?;
    if class.is_primitive() {
        return Ok(Some(Value::from(false)));
    }

    let mut target_name = class.name();
    if class.is_array() {
        let stripped = target_name.trim_start_matches('[');
        if let Some(element) = stripped.strip_prefix('L').and_then(|s| s.strip_suffix(';')) {
            target_name = element;
        } else {
            return Ok(Some(Value::from(false)));
        }
    }

    let vm = thread.vm()?;
    let enabled = vm
        .assertion_configuration()
        .desired_assertion_status(target_name, is_system_class);
    Ok(Some(Value::from(enabled)))
}

/// Known class names for built-in classloaders across JDK versions.
///
/// These are the exact internal-form class names used by the JDK's own classloaders. The function
/// uses class hierarchy walking as the primary check, with these names as the definitive reference
/// targets.
///
/// **Java 9+ ([JEP 261: Module System](https://openjdk.org/jeps/261)):**
/// - `jdk/internal/loader/BuiltinClassLoader`: abstract base for all built-in loaders
/// - `jdk/internal/loader/ClassLoaders$AppClassLoader`: application/system classloader
/// - `jdk/internal/loader/ClassLoaders$PlatformClassLoader`: platform classloader (replaces ext)
///
/// **Java 8 (and earlier):**
/// - `sun/misc/Launcher$AppClassLoader`: application/system classloader
/// - `sun/misc/Launcher$ExtClassLoader`: extension classloader
///
/// Validated against `OpenJDK` 8, 11, 17, 21, and 25.
pub(super) const BUILTIN_CLASSLOADER_NAMES: &[&str] = &[
    // Java 9+ hierarchy
    "jdk/internal/loader/BuiltinClassLoader",
    "jdk/internal/loader/ClassLoaders$AppClassLoader",
    "jdk/internal/loader/ClassLoaders$PlatformClassLoader",
    // Java 8 hierarchy
    "sun/misc/Launcher$AppClassLoader",
    "sun/misc/Launcher$ExtClassLoader",
];

/// Determines whether a classloader object is a JVM built-in classloader.
///
/// Walks the class hierarchy (the classloader's own class and all its superclasses)
/// to check if any match a known built-in classloader name.
///
/// Per JVM specification (JVMS §5.3.1), the bootstrap classloader is represented as `null`
/// and will not reach this function.
///
/// # Errors
/// Returns an error if the class hierarchy cannot be traversed (e.g., due to a poisoned lock).
pub(super) fn is_builtin_class_loader(class: &Arc<Class>) -> Result<bool> {
    if BUILTIN_CLASSLOADER_NAMES.contains(&class.name()) {
        return Ok(true);
    }
    let mut current = class.parent()?;
    while let Some(parent) = current {
        if BUILTIN_CLASSLOADER_NAMES.contains(&parent.name()) {
            return Ok(true);
        }
        current = parent.parent()?;
    }
    Ok(false)
}

/// Returns `true` if `class` is the JDK platform (`Java 9+`) or extension (`Java 8`) class loader.
///
/// Unlike the application/system class loader, these loaders sit above the application class path
/// and must never fall back to `vm.class_loader()` (which includes `-cp` user classes).
pub(super) fn is_platform_or_ext_class_loader(class: &Arc<Class>) -> Result<bool> {
    const PLATFORM_OR_EXT_NAMES: &[&str] = &[
        "jdk/internal/loader/ClassLoaders$PlatformClassLoader",
        "sun/misc/Launcher$ExtClassLoader",
    ];
    if PLATFORM_OR_EXT_NAMES.contains(&class.name()) {
        return Ok(true);
    }
    let mut current = class.parent()?;
    while let Some(parent) = current {
        if PLATFORM_OR_EXT_NAMES.contains(&parent.name()) {
            return Ok(true);
        }
        current = parent.parent()?;
    }
    Ok(false)
}

/// Determines whether a `Throwable` value is a `ClassNotFoundException` or a subclass thereof.
///
/// Walks the class hierarchy of the throwable's runtime class to check if any class in the chain
/// matches `java/lang/ClassNotFoundException`. This is necessary because `ClassNotFoundException`
/// is not final and custom subclasses may be thrown by classloaders.
fn is_class_not_found_exception(throwable: &Value) -> bool {
    let Some(obj) = throwable.as_object_ref().ok() else {
        return false;
    };
    let mut current_class = Arc::clone(obj.class());
    loop {
        if current_class.name() == "java/lang/ClassNotFoundException" {
            return true;
        }
        match current_class.parent() {
            Ok(Some(parent)) => current_class = parent,
            _ => return false,
        }
    }
}

/// Explicit bootstrap requests cannot use the caller-stack fallback or the
/// application loader's registration cache.
async fn for_name_bootstrap<T: Thread + 'static>(
    thread: &Arc<T>,
    class_name: &str,
    initialize: bool,
) -> Result<Value> {
    let vm = thread.vm()?;
    let mut loader = vm.class_loader().read().await.clone();
    while let Some(parent) = loader.parent().await {
        loader = parent;
    }
    let class = loader
        .load(&JavaStr::cow_from_str(class_name))
        .await
        .map_err(|_| ClassNotFoundException(class_name.to_string()))?;
    if class.is_primitive() {
        return Err(ClassNotFoundException(class_name.to_string()).into());
    }
    if initialize && !class.is_array() {
        thread.class(class.name()).await?;
    }
    class.to_object(thread).await
}

/// Resolve through the requested initiating loader, reusing its successful resolutions.
/// Java loaders receive binary component names, never array descriptors.
async fn for_name_array<T: Thread + 'static>(
    thread: &Arc<T>,
    class_name: &str,
    class_loader: Value,
) -> Result<Value> {
    // A Java loader with a known Rust counterpart can resolve its own namespace
    // directly. Unknown custom definitions still require Java loadClass below.
    if let Some(loader) =
        crate::java::lang::classloader::defining_class_loader(thread, &class_loader)
            .await?
            .and_then(|loader| loader.upgrade())
        && loader.loader_type().is_some()
        && let Ok(class) = loader.load(&JavaStr::cow_from_str(class_name)).await
    {
        let known_component = match class.array_base_class() {
            Some(component) => component.class_loader()?.is_some(),
            None => true,
        };
        if known_component {
            return class.to_object(thread).await;
        }
    }
    let base = class_name.trim_start_matches('[');
    if let Some(component) = base
        .strip_prefix('L')
        .and_then(|name| name.strip_suffix(';'))
    {
        if component.is_empty() || component.contains(['[', ';']) {
            return Err(ClassNotFoundException(class_name.to_string()).into());
        }
        let component_name = component.to_object(thread).await?;
        let component = for_name_0_boxed(
            thread.clone(),
            Parameters::new(vec![
                component_name,
                Value::from(false),
                class_loader,
                Value::Object(None),
            ]),
        )
        .await?
        .ok_or_else(|| ClassNotFoundException(class_name.to_string()))?;
        let component = get_class_no_init(&**thread, &component).await?;
        let vm = thread.vm()?;
        let loader = vm.class_loader().read().await.clone();
        let class = loader
            .array_class(&component, class_name.len() - base.len())
            .await
            .map_err(|_| ClassNotFoundException(class_name.to_string()))?;
        return class.to_object(thread).await;
    }
    let vm = thread.vm()?;
    let loader = vm.class_loader().read().await.clone();
    let class = loader
        .load(&JavaStr::cow_from_str(class_name))
        .await
        .map_err(|_| ClassNotFoundException(class_name.to_string()))?;
    class.to_object(thread).await
}

// Keep the erased return type outside the recursive async bodies so nightly
// Send checking terminates without adding allocations to cached lookups.
fn for_name_0_boxed<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> BoxFuture<'static, Result<Option<Value>>> {
    Box::pin(for_name_0(thread, parameters))
}

/// Resolve without initialization, consulting only this initiating loader's cache.
async fn load_class_for_name<T: Thread + 'static>(
    thread: &Arc<T>,
    loader: &GcObject,
    name: &str,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let registry = ClassRegistry::for_vm(&*vm)?;
    let loader = Value::Object(Some(loader.clone()));
    if let Some(value) = registry.initiated_class(&loader, name) {
        return Ok(Some(value));
    }

    let class_name = name.to_object(thread).await?;
    let result = thread
        .invoke(
            "java/lang/ClassLoader",
            "loadClass(Ljava/lang/String;)Ljava/lang/Class;",
            &[loader.clone(), class_name],
        )
        .await?;
    // Record loading before initialization: even a failed initializer does
    // not undo successful resolution through this initiating loader.
    if let Some(class) = &result {
        let definition = get_class_no_init(&**thread, class).await?;
        ClassRegistry::loader(&**thread, &loader)
            .await?
            .record_initiated(&definition)?;
        registry.register_initiated_class(vm.garbage_collector(), &loader, name, class);
    }
    Ok(result)
}

#[intrinsic_method(
    "java/lang/Class.forName0(Ljava/lang/String;ZLjava/lang/ClassLoader;Ljava/lang/Class;)Ljava/lang/Class;",
    Any
)]
pub async fn for_name_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _caller = parameters.pop_reference()?;
    let class_loader = parameters.pop_reference()?;
    let initialize = parameters.pop_bool()?;
    let object = parameters.pop()?;
    if object.is_null() {
        return Err(NullPointerException(Some("className cannot be null".to_string())).into());
    }

    let class_name = object.as_string()?;
    // Class.forName requires binary names (dot-separated) or array descriptors with dot-separated
    // element names; slash-separated internal names (including hidden class names) are rejected.
    if class_name.contains('/') {
        return Err(ClassNotFoundException(class_name).into());
    }

    if class_loader.is_none() {
        return Ok(Some(
            for_name_bootstrap(&thread, &class_name, initialize).await?,
        ));
    }
    if class_name.starts_with('[') {
        return Ok(Some(
            for_name_array(&thread, &class_name, Value::Object(class_loader)).await?,
        ));
    }

    // When a custom ClassLoader is provided and the class is not an array type, delegate to
    // ClassLoader.loadClass(). Array classes are created by the VM directly and are not loaded
    // through ClassLoader.loadClass() per the JVM specification (JVMS §5.3.2).
    if let Some(class_loader_ref) = class_loader {
        // Capture the classloader's class eagerly (cheap Arc refcount increment) so we can walk the
        // hierarchy lazily only if loadClass fails.
        let loader_class = class_loader_ref.as_reference().ok().and_then(|guard| {
            guard
                .as_object_ref()
                .ok()
                .map(|obj| Arc::clone(obj.class()))
        });

        let load_result = load_class_for_name(&thread, &class_loader_ref, &class_name).await;

        // Happy path: loadClass returned a non-null class value.
        // Per JVM spec §12.4.1, Class.forName(name, true, loader) must initialize the
        // class before returning. The Java ClassLoader.loadClass only loads/links; we
        // must perform initialization ourselves when the caller requested it.
        if let Ok(Some(value)) = &load_result
            && !value.is_null()
        {
            if initialize {
                let _class = get_class(&*thread, value).await?;
            }
            return load_result;
        }

        // loadClass failed or returned null/None. Determine if this is a built-in classloader
        // by walking its class hierarchy. This check is deferred to here (not computed eagerly)
        // to avoid the cost of hierarchy walking on the common success path.
        let is_builtin = match &loader_class {
            Some(class) => is_builtin_class_loader(class)?,
            None => false,
        };

        let is_platform_or_ext = match &loader_class {
            Some(class) => is_platform_or_ext_class_loader(class)?,
            None => false,
        };

        match load_result {
            Ok(_) if is_builtin => {
                // Built-in classloader returned null. Fall through to try the Rust-side classloader
                // below. This handles cases where the Java-side classloader hierarchy is not fully
                // functional (e.g., during bootstrap or when module resolution has issues) but the
                // class is available through the VM's own class path.
                debug!(
                    "Built-in classloader returned null for '{}'; falling back to VM classloader",
                    class_name
                );
            }
            Err(ristretto_types::Error::JavaError(ClassNotFoundException(_))) if is_builtin => {
                // Built-in classloader threw ClassNotFoundException. Fall through to try the
                // Rust-side classloader as above. Only ClassNotFoundException is caught here; other
                // exceptions (SecurityException, LinkageError, NoClassDefFoundError, etc.) are
                // propagated immediately since they indicate real failures that should not be
                // silently retried.
                debug!(
                    "Built-in classloader threw ClassNotFoundException for '{}'; \
                     falling back to VM classloader",
                    class_name
                );
            }
            Err(ristretto_types::Error::Throwable(throwable)) if is_builtin => {
                // Java-thrown exceptions arrive as Throwable(value). Check if the throwable
                // is a ClassNotFoundException (or subclass) before falling through.
                let is_cnf = is_class_not_found_exception(&throwable);
                if is_cnf {
                    debug!(
                        "Built-in classloader threw ClassNotFoundException for '{}'; \
                         falling back to VM classloader",
                        class_name
                    );
                } else {
                    return Err(ristretto_types::Error::Throwable(throwable));
                }
            }
            Ok(_) => return Err(ClassNotFoundException(class_name).into()),
            Err(e) => return Err(e),
        }

        // Platform/extension loaders must only fall back to the runtime bootstrap loader,
        // never to the application classpath loader (which breaks RMI LoaderHandler proxy
        // resolution when MarshalInputStream passes PlatformClassLoader as defaultLoader).
        if is_platform_or_ext {
            return Ok(Some(
                for_name_bootstrap(&thread, &class_name, initialize).await?,
            ));
        }
    }
    let class = if initialize {
        thread
            .class(&class_name)
            .await
            .map_err(|_| ClassNotFoundException(class_name.clone()))?
    } else {
        // The built-in Java loader can fall back to its Rust class path, but an
        // explicit lookup must not select a different loader from the call stack.
        let vm = thread.vm()?;
        let loader = vm.class_loader().read().await.clone();
        loader
            .load(&JavaStr::cow_from_str(&class_name))
            .await
            .map_err(|_| ClassNotFoundException(class_name.clone()))?
    };

    if class.is_primitive() {
        return Err(ClassNotFoundException(class_name).into());
    }

    let class_object = class.to_object(&thread).await?;
    Ok(Some(class_object))
}

#[intrinsic_method(
    "java/lang/Class.getPrimitiveClass(Ljava/lang/String;)Ljava/lang/Class;",
    Any
)]
pub async fn get_primitive_class<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let primitive = parameters.pop()?;
    let class_name = primitive.as_string()?;
    let class = thread.class(&class_name).await?;
    let class = class.to_object(&thread).await?;
    Ok(Some(class))
}

#[intrinsic_method("java/lang/Class.registerNatives()V", Any)]
pub fn register_natives<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classfile::attributes::{Attribute, Instruction};
    use ristretto_classfile::{
        ClassAccessFlags, ClassFile, ConstantPool, JAVA_21, Method, MethodAccessFlags,
    };
    use ristretto_classloader::Object;

    #[tokio::test]
    async fn test_desired_assertion_status_0_variants() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        // Null class -> false
        assert_eq!(
            desired_assertion_status_0(thread.clone(), Parameters::new(vec![Value::Object(None)]))
                .await?,
            Some(Value::from(false))
        );
        // Primitive, primitive array, object array, normal class
        for name in ["int", "[I", "[Ljava/lang/String;", "java/lang/String"] {
            let mirror = thread.class(name).await?.to_object(&thread).await?;
            let res =
                desired_assertion_status_0(thread.clone(), Parameters::new(vec![mirror])).await?;
            assert_eq!(res, Some(Value::from(false)));
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_loader_and_exception_helpers() -> Result<()> {
        let (_vm, thread) = crate::test::java25_thread().await?;
        let plat = thread
            .class("jdk/internal/loader/ClassLoaders$PlatformClassLoader")
            .await?;
        assert!(is_builtin_class_loader(&plat)?);
        assert!(is_platform_or_ext_class_loader(&plat)?);

        // Synthetic subclass of PlatformClassLoader walks parent chain
        let mut cp = ConstantPool::default();
        let this_c = cp.add_class("com/test/SubPlatform")?;
        let sup_c = cp.add_class("jdk/internal/loader/ClassLoaders$PlatformClassLoader")?;
        let sub_plat = Class::from(
            None,
            ClassFile {
                version: JAVA_21,
                constant_pool: cp,
                this_class: this_c,
                super_class: sup_c,
                ..Default::default()
            },
        )?;
        sub_plat.set_parent(Some(plat))?;
        assert!(is_builtin_class_loader(&sub_plat)?);
        assert!(is_platform_or_ext_class_loader(&sub_plat)?);

        let obj_cls = thread.class("java/lang/Object").await?;
        assert!(!is_builtin_class_loader(&obj_cls)?);
        assert!(!is_platform_or_ext_class_loader(&obj_cls)?);

        // is_class_not_found_exception
        assert!(!is_class_not_found_exception(&Value::Int(0)));
        assert!(!is_class_not_found_exception(&Value::Object(None)));
        let cnf_obj = thread
            .object("java/lang/ClassNotFoundException", "", &[] as &[Value])
            .await?;
        assert!(is_class_not_found_exception(&cnf_obj));
        let re_obj = thread
            .object("java/lang/RuntimeException", "", &[] as &[Value])
            .await?;
        assert!(!is_class_not_found_exception(&re_obj));
        Ok(())
    }

    #[tokio::test]
    async fn test_for_name_0_bootstrap_and_arrays() -> Result<()> {
        let (_vm, thread) = crate::test::java25_thread().await?;

        // Null className -> NPE
        let null_p = Parameters::new(vec![
            Value::Object(None),
            Value::from(false),
            Value::Object(None),
            Value::Object(None),
        ]);
        assert!(for_name_0(thread.clone(), null_p).await.is_err());

        // Slash-separated name -> CNFE
        let slash_p = Parameters::new(vec![
            "java/lang/String".to_object(&thread).await?,
            Value::from(false),
            Value::Object(None),
            Value::Object(None),
        ]);
        assert!(for_name_0(thread.clone(), slash_p).await.is_err());

        // Bootstrap primitive -> CNFE; bootstrap valid class with init = true/false
        let prim_p = Parameters::new(vec![
            "int".to_object(&thread).await?,
            Value::from(false),
            Value::Object(None),
            Value::Object(None),
        ]);
        assert!(for_name_0(thread.clone(), prim_p).await.is_err());

        let boot_ok = Parameters::new(vec![
            "java.lang.String".to_object(&thread).await?,
            Value::from(true),
            Value::Object(None),
            Value::Object(None),
        ]);
        assert!(for_name_0(thread.clone(), boot_ok).await?.is_some());

        // Array resolution via built-in AppClassLoader & custom loader
        let loaders = thread.class("jdk/internal/loader/ClassLoaders").await?;
        let app_loader = loaders.static_value("APP_LOADER")?;
        for arr_name in ["[Ljava.lang.String;", "[I"] {
            let p = Parameters::new(vec![
                arr_name.to_object(&thread).await?,
                Value::from(false),
                app_loader.clone(),
                Value::Object(None),
            ]);
            assert!(for_name_0(thread.clone(), p).await?.is_some());
        }

        // Custom loader array resolution hits for_name_0_boxed + array_class + invalid component
        Ok(())
    }

    #[tokio::test]
    async fn test_for_name_0_custom_loader_arrays() -> Result<()> {
        let (_vm, thread) = crate::test::java25_thread().await?;
        let cl_cls = thread.class("java/lang/ClassLoader").await?;
        let custom_loader =
            Value::from_object(thread.vm()?.garbage_collector(), Object::new(cl_cls)?);
        for bad_arr in ["[L;", "[Lfoo[bar;"] {
            let p = Parameters::new(vec![
                bad_arr.to_object(&thread).await?,
                Value::from(false),
                custom_loader.clone(),
                Value::Object(None),
            ]);
            assert!(for_name_0(thread.clone(), p).await.is_err());
        }
        let arr_custom = Parameters::new(vec![
            "[Ljava.lang.String;".to_object(&thread).await?,
            Value::from(false),
            custom_loader.clone(),
            Value::Object(None),
        ]);
        assert!(for_name_0(thread.clone(), arr_custom).await?.is_some());

        let prim_custom = Parameters::new(vec![
            "[I".to_object(&thread).await?,
            Value::from(false),
            custom_loader,
            Value::Object(None),
        ]);
        assert!(for_name_0(thread, prim_custom).await?.is_some());
        Ok(())
    }

    #[tokio::test]
    async fn test_for_name_0_loaders_and_fallbacks() -> Result<()> {
        let (_vm, thread) = crate::test::java25_thread().await?;
        let loaders = thread.class("jdk/internal/loader/ClassLoaders").await?;
        let app_loader = loaders.static_value("APP_LOADER")?;
        let plat_loader = loaders.static_value("PLATFORM_LOADER")?;

        // AppClassLoader success + cache hit + initialize = true
        for init in [false, true] {
            let p = Parameters::new(vec![
                "java.lang.String".to_object(&thread).await?,
                Value::from(init),
                app_loader.clone(),
                Value::Object(None),
            ]);
            assert!(for_name_0(thread.clone(), p).await?.is_some());
        }

        // AppClassLoader missing class -> falls back to VM classloader and fails with CNFE
        for init in [false, true] {
            let p = Parameters::new(vec![
                "com.nonexistent.MissingClass".to_object(&thread).await?,
                Value::from(init),
                app_loader.clone(),
                Value::Object(None),
            ]);
            assert!(for_name_0(thread.clone(), p).await.is_err());
        }

        // PlatformClassLoader missing class -> falls back to for_name_bootstrap
        let plat_miss = Parameters::new(vec![
            "com.nonexistent.PlatMissing".to_object(&thread).await?,
            Value::from(false),
            plat_loader,
            Value::Object(None),
        ]);
        assert!(for_name_0(thread.clone(), plat_miss).await.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn test_for_name_0_custom_null_loader() -> Result<()> {
        let (vm, thread) = crate::test::java25_thread().await?;
        // Custom ClassLoader subclass whose loadClass returns null -> CNFE
        let boot = vm.class_loader().read().await.clone();
        let cl_base = thread.class("java/lang/ClassLoader").await?;
        let mut cp = ConstantPool::default();
        let this_c = cp.add_class("com/test/NullLoader")?;
        let sup_c = cp.add_class("java/lang/ClassLoader")?;
        let code_name = cp.add_utf8("Code")?;
        let load_name = cp.add_utf8("loadClass")?;
        let load_desc = cp.add_utf8("(Ljava/lang/String;)Ljava/lang/Class;")?;
        let null_loader_cls = Class::from(
            Some(Arc::downgrade(&boot)),
            ClassFile {
                version: JAVA_21,
                constant_pool: cp,
                access_flags: ClassAccessFlags::PUBLIC,
                this_class: this_c,
                super_class: sup_c,
                methods: vec![Method {
                    access_flags: MethodAccessFlags::PUBLIC,
                    name_index: load_name,
                    descriptor_index: load_desc,
                    attributes: vec![Attribute::Code {
                        name_index: code_name,
                        max_stack: 2,
                        max_locals: 2,
                        code: vec![Instruction::Aconst_null, Instruction::Areturn],
                        exception_table: Vec::new(),
                        attributes: Vec::new(),
                    }],
                }],
                ..Default::default()
            },
        )?;
        null_loader_cls.set_parent(Some(cl_base))?;
        let null_loader_obj =
            Value::from_object(vm.garbage_collector(), Object::new(null_loader_cls)?);
        let p_null = Parameters::new(vec![
            "com.test.SomeClass".to_object(&thread).await?,
            Value::from(false),
            null_loader_obj,
            Value::Object(None),
        ]);
        assert!(for_name_0(thread, p_null).await.is_err());
        Ok(())
    }
}
