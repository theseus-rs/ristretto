use ristretto_classfile::JavaStr;
use ristretto_types::Assignable;
use ristretto_types::Error::InternalError;
use ristretto_types::JavaError::{ClassNotFoundException, NullPointerException};
use ristretto_types::JavaObject;
use ristretto_types::VM;
use ristretto_types::{BoxFuture, ClassRegistry, Parameters, Result};

use byteorder::{BigEndian, WriteBytesExt};
use ristretto_classfile::VersionSpecification::{
    Any, GreaterThan, GreaterThanOrEqual, LessThanOrEqual,
};
use ristretto_classfile::attributes::{Attribute, InnerClass};
use ristretto_classfile::{
    CLASS_INITIALIZER_NAME, CONSTRUCTOR_NAME, ClassAccessFlags, FieldAccessFlags, FieldType,
    JAVA_8, JAVA_11, JAVA_17, JAVA_21, MethodAccessFlags,
};
use ristretto_classloader::{Class, FlatObjectView, GcObject, Method, Object, Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use std::sync::Arc;
use tracing::debug;

/// Read the internal name represented by a Class mirror.
///
/// Only mirror names may translate the hidden `/0x` suffix: an ordinary internal
/// name can legally end in the same text, while its binary mirror name uses dots.
pub(crate) fn get_class_name(class: &FlatObjectView<'_>) -> Result<String> {
    let name = class.value("name")?.as_string()?;
    Ok(internal_name_from_mirror(name))
}

fn internal_name_from_mirror(mut name: String) -> String {
    let component_end = if name.starts_with('[') && name.ends_with(';') {
        name.len() - 1
    } else {
        name.len()
    };
    // A hidden suffix has a fixed width. Check its only possible position rather
    // than searching ordinary mirror names for a marker that they cannot contain.
    if let Some(separator) = component_end.checked_sub(19)
        && name.as_bytes().get(separator..separator + 3) == Some(b"/0x")
        && name
            .as_bytes()
            .get(separator + 3..component_end)
            .is_some_and(|suffix| suffix.iter().all(u8::is_ascii_hexdigit))
    {
        name.replace_range(separator..=separator, "+");
    }
    // Reuse the mirror string allocation. Replacing single-byte ASCII preserves
    // UTF-8, including supplementary characters in class and package names.
    #[expect(unsafe_code, reason = "only ASCII dots are replaced by ASCII slashes")]
    // SAFETY: Only single-byte ASCII '.' is replaced by ASCII '/', preserving UTF-8 validity.
    for byte in unsafe { name.as_bytes_mut() } {
        if *byte == b'.' {
            *byte = b'/';
        }
    }
    name
}

/// Get the class of an object, handling special cases for `java/lang/Class`.
/// This WILL initialize the class if not already initialized.
///
/// # Errors
/// Returns an error if the class cannot be loaded or the object is invalid.
pub async fn get_class<T: Thread + 'static>(thread: &T, object: &Value) -> Result<Arc<Class>> {
    let vm = thread.vm()?;
    if let Some(class) = ClassRegistry::for_vm(&*vm)?.class(object) {
        return thread.resolve_class(&class, true).await;
    }
    {
        let object = object.as_object_ref()?;
        let class = object.class();
        if class.name() != "java/lang/Class" {
            return Ok(Arc::clone(class));
        }
    }

    let class_name = {
        let object = object.as_object_ref()?;
        get_class_name(&object)?
    };
    thread.class(class_name.as_str()).await
}

/// Get the class of an object WITHOUT initializing it.
/// This is used for reflection methods like `getSuperclass()` that should NOT trigger class
/// initialization per JVM specification.
///
/// # Errors
/// Returns an error if the class cannot be loaded or the object is invalid.
pub async fn get_class_no_init<T: Thread + 'static>(
    thread: &T,
    object: &Value,
) -> Result<Arc<Class>> {
    let vm = thread.vm()?;
    if let Some(class) = ClassRegistry::for_vm(&*vm)?.class(object) {
        return thread.resolve_class(&class, false).await;
    }
    {
        let object = object.as_object_ref()?;
        let class = object.class();
        if class.name() != "java/lang/Class" {
            return Ok(Arc::clone(class));
        }
    }

    let class_name = {
        let object = object.as_object_ref()?;
        get_class_name(&object)?
    };
    let class_name = JavaStr::cow_from_str(class_name.as_str());
    thread.load_and_link_class(&class_name).await
}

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
const BUILTIN_CLASSLOADER_NAMES: &[&str] = &[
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
fn is_builtin_class_loader(class: &Arc<Class>) -> Result<bool> {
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
    // A hidden class name contains '/', so it is not a binary name; JEP 371 keeps hidden
    // classes undiscoverable through Class.forName even though the VM can resolve the
    // public form internally from a Class mirror.
    if class_name.contains("/0x") {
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
    "java/lang/Class.getClassAccessFlagsRaw0()I",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn get_class_access_flags_raw_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let object = parameters.pop()?;
    let class = get_class_no_init(&thread, &object).await?;
    let class_file = class.class_file();
    let access_flags = &class_file.access_flags;
    #[expect(clippy::cast_lossless)]
    let class_access_flags = access_flags.bits() as i32;
    Ok(Some(Value::Int(class_access_flags)))
}

#[intrinsic_method("java/lang/Class.getClassFileVersion0()I", GreaterThanOrEqual(JAVA_21))]
pub async fn get_class_file_version_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let object = parameters.pop()?;
    let class = get_class_no_init(&thread, &object).await?;
    let class_file = class.class_file();
    let version = &class_file.version;
    #[expect(clippy::cast_lossless)]
    let major = version.major() as i32;
    #[expect(clippy::cast_lossless)]
    let minor = version.minor() as i32;
    let class_file_version = (minor << 16) | major;
    Ok(Some(Value::Int(class_file_version)))
}

#[intrinsic_method(
    "java/lang/Class.getComponentType()Ljava/lang/Class;",
    LessThanOrEqual(JAVA_8)
)]
pub async fn get_component_type<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let object = parameters.pop()?;
    let class = get_class_no_init(&thread, &object).await?;

    if !class.is_array() {
        return Ok(Some(Value::Object(None)));
    }

    let vm = thread.vm()?;
    let loader = vm.class_loader().read().await.clone();
    let component_class = loader
        .array_component_class(&class)
        .await?
        .ok_or_else(|| InternalError("array class has no component type".to_string()))?;
    let component_class = thread.resolve_class(&component_class, false).await?;
    let class_object = component_class.to_object(&thread).await?;

    Ok(Some(class_object))
}

#[intrinsic_method(
    "java/lang/Class.getConstantPool()Lsun/reflect/ConstantPool;",
    LessThanOrEqual(JAVA_8)
)]
pub async fn get_constant_pool_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let class_object = parameters.pop()?;
    let class = thread.class("sun.reflect.ConstantPool").await?;
    let mut constant_pool = Object::new_in_async(thread.vm()?.garbage_collector(), class).await?;
    constant_pool.set_value("constantPoolOop", class_object)?;
    Ok(Some(
        Value::try_new_object_async(
            thread.vm()?.garbage_collector(),
            Reference::Object(constant_pool),
        )
        .await?,
    ))
}

#[intrinsic_method(
    "java/lang/Class.getConstantPool()Ljdk/internal/reflect/ConstantPool;",
    GreaterThan(JAVA_8)
)]
pub async fn get_constant_pool_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let class_object = parameters.pop()?;
    let class = thread.class("jdk.internal.reflect.ConstantPool").await?;
    let mut constant_pool = Object::new_in_async(thread.vm()?.garbage_collector(), class).await?;
    constant_pool.set_value("constantPoolOop", class_object)?;
    Ok(Some(
        Value::try_new_object_async(
            thread.vm()?.garbage_collector(),
            Reference::Object(constant_pool),
        )
        .await?,
    ))
}

#[intrinsic_method("java/lang/Class.getDeclaredClasses0()[Ljava/lang/Class;", Any)]
pub async fn get_declared_classes_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let class = parameters.pop()?;
    let class = get_class_no_init(&*thread, &class).await?;
    let mut declared_classes = Vec::new();

    let class_file = class.class_file();
    let constant_pool = &class_file.constant_pool;
    let inner_classes = class_file
        .attributes
        .iter()
        .filter_map(|attribute| match attribute {
            Attribute::InnerClasses { classes, .. } => Some(classes.clone()),
            _ => None,
        })
        .flatten()
        .collect::<Vec<InnerClass>>();
    for inner_class in inner_classes {
        // Skip entries with outer_class_info_index of 0 (top-level, local, or anonymous classes)
        if inner_class.outer_class_info_index == 0 {
            continue;
        }
        let outer_class_name = constant_pool.try_get_class(inner_class.outer_class_info_index)?;
        if outer_class_name != class.java_name() {
            continue;
        }
        let inner_class_name = constant_pool.try_get_class(inner_class.class_info_index)?;
        let class = thread
            .load_referenced_class(&class, inner_class_name)
            .await?;
        let class = class.to_object(&thread).await?;
        declared_classes.push(class);
    }

    let class_array = thread.class("[Ljava/lang/Class;").await?;
    let declared_classes = {
        let reference = Reference::try_from((class_array, declared_classes))?;
        Value::try_new_object_async(thread.vm()?.garbage_collector(), reference).await?
    };
    Ok(Some(declared_classes))
}

#[intrinsic_method(
    "java/lang/Class.getDeclaredConstructors0(Z)[Ljava/lang/reflect/Constructor;",
    Any
)]
#[expect(clippy::too_many_lines)]
pub async fn get_declared_constructors_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let collector = vm.garbage_collector();
    let public_only = parameters.pop_bool()?;
    let object = parameters.pop()?;
    let class = get_class_no_init(&thread, &object).await?;
    let class_object = class.to_object(&thread).await?;

    let class_array = thread.class("[Ljava/lang/Class;").await?;
    let mut constructors = Vec::new();
    for (slot, method) in class.methods().iter().enumerate() {
        if method.name() != CONSTRUCTOR_NAME {
            continue;
        }

        let access_flags = method.access_flags();
        if public_only && !access_flags.contains(MethodAccessFlags::PUBLIC) {
            continue;
        }

        let mut parameters = Vec::new();
        for parameter in method.parameters() {
            let class_name = parameter.class_name();
            let class = thread
                .load_referenced_class(&class, &JavaStr::cow_from_str(&class_name))
                .await?;
            parameters.push(class.to_object(&thread).await?);
        }
        let parameter_types = {
            let reference = Reference::try_from((class_array.clone(), parameters))?;
            Value::try_new_object_async(thread.vm()?.garbage_collector(), reference).await?
        };
        let checked_exceptions = get_exceptions(&thread, &class, method).await?;
        let modifiers = Value::Int(i32::from(access_flags.bits()));
        let slot = Value::Int(i32::try_from(slot)?);

        let mut method_signature = Value::Object(None);
        let mut annotations = Value::Object(None);
        let mut parameter_annotations = Value::Object(None);
        for attribute in method.attributes() {
            match attribute {
                Attribute::Signature {
                    signature_index, ..
                } => {
                    let class_file = class.class_file();
                    let constant_pool = &class_file.constant_pool;
                    let signature = constant_pool.try_get_utf8(*signature_index)?;
                    method_signature = signature.to_object(&thread).await?;
                }
                Attribute::RuntimeVisibleAnnotations {
                    annotations: runtime_annotations,
                    ..
                } => {
                    let mut method_annotations = Vec::new();
                    method_annotations
                        .write_u16::<BigEndian>(u16::try_from(runtime_annotations.len())?)?;
                    for annotation in runtime_annotations {
                        annotation.to_bytes(&mut method_annotations)?;
                    }
                    let method_annotations: &[i8] =
                        zerocopy::transmute_ref!(method_annotations.as_slice());
                    annotations = Value::try_new_object_async(
                        collector,
                        Reference::from(method_annotations.to_vec()),
                    )
                    .await?;
                }
                Attribute::RuntimeVisibleParameterAnnotations {
                    parameter_annotations: runtime_parameter_annotations,
                    ..
                } => {
                    let mut method_parameter_annotations = Vec::new();
                    method_parameter_annotations
                        .push(u8::try_from(runtime_parameter_annotations.len())?);
                    for parameter_annotation in runtime_parameter_annotations {
                        parameter_annotation.to_bytes(&mut method_parameter_annotations)?;
                    }
                    let method_parameter_annotations: &[i8] =
                        zerocopy::transmute_ref!(method_parameter_annotations.as_slice());
                    parameter_annotations = Value::try_new_object_async(
                        collector,
                        Reference::from(method_parameter_annotations.to_vec()),
                    )
                    .await?;
                }
                _ => {}
            }
        }

        let constructor = thread
            .object(
                "java/lang/reflect/Constructor",
                "Ljava/lang/Class;[Ljava/lang/Class;[Ljava/lang/Class;IILjava/lang/String;[B[B",
                &[
                    class_object.clone(),
                    parameter_types,
                    checked_exceptions,
                    modifiers,
                    slot,
                    method_signature,
                    annotations,
                    parameter_annotations,
                ],
            )
            .await?;
        constructors.push(constructor);
    }
    let constructors_array_class = thread.class("[Ljava/lang/reflect/Constructor;").await?;
    let constructors = {
        let reference = Reference::try_from((constructors_array_class, constructors))?;
        Value::try_new_object_async(thread.vm()?.garbage_collector(), reference).await?
    };
    Ok(Some(constructors))
}

#[intrinsic_method("java/lang/Class.getDeclaredFields0(Z)[Ljava/lang/reflect/Field;", Any)]
pub async fn get_declared_fields_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let public_only = parameters.pop_bool()?;
    let object = parameters.pop()?;
    let vm = thread.vm()?;
    let class = get_class_no_init(&thread, &object).await?;
    let class_object = class.to_object(&thread).await?;

    let mut fields = Vec::new();
    for field in class.declared_fields() {
        let access_flags = field.access_flags();
        if public_only && !access_flags.contains(FieldAccessFlags::PUBLIC) {
            continue;
        }

        let field_name = { thread.intern_string(field.name()).await? };

        let field_type_class_name = field.field_type().class_name();
        let field_type_class = thread
            .load_referenced_class(&class, &JavaStr::cow_from_str(&field_type_class_name))
            .await?;
        let field_type = field_type_class.to_object(&thread).await?;
        let modifiers = Value::Int(i32::from(access_flags.bits()));
        let slot = Value::Int(i32::from(field.offset()));

        let mut field_signature = Value::Object(None);
        let mut annotations = Value::Object(None);
        for attribute in field.attributes() {
            match attribute {
                Attribute::Signature {
                    signature_index, ..
                } => {
                    let class_file = class.class_file();
                    let constant_pool = &class_file.constant_pool;
                    let signature = constant_pool.try_get_utf8(*signature_index)?;
                    field_signature = signature.to_object(&thread).await?;
                }
                Attribute::RuntimeVisibleAnnotations {
                    annotations: runtime_annotations,
                    ..
                } => {
                    let mut field_annotations = Vec::new();
                    field_annotations
                        .write_u16::<BigEndian>(u16::try_from(runtime_annotations.len())?)?;
                    for annotation in runtime_annotations {
                        annotation.to_bytes(&mut field_annotations)?;
                    }
                    let field_annotations: &[i8] =
                        zerocopy::transmute_ref!(field_annotations.as_slice());
                    annotations = Value::try_new_object_async(
                        thread.vm()?.garbage_collector(),
                        Reference::from(field_annotations.to_vec()),
                    )
                    .await?;
                }
                _ => {}
            }
        }

        let (descriptor, parameters) = if vm.java_major_version() <= JAVA_11.java() {
            (
                "Ljava/lang/Class;Ljava/lang/String;Ljava/lang/Class;IILjava/lang/String;[B",
                vec![
                    class_object.clone(),
                    field_name,
                    field_type,
                    modifiers,
                    slot,
                    field_signature,
                    annotations,
                ],
            )
        } else {
            let trusted_final =
                access_flags.contains(FieldAccessFlags::FINAL | FieldAccessFlags::STATIC);
            (
                "Ljava/lang/Class;Ljava/lang/String;Ljava/lang/Class;IZILjava/lang/String;[B",
                vec![
                    class_object.clone(),
                    field_name,
                    field_type,
                    modifiers,
                    Value::from(trusted_final),
                    slot,
                    field_signature,
                    annotations,
                ],
            )
        };
        let field = thread
            .object("java/lang/reflect/Field", descriptor, &parameters)
            .await?;
        fields.push(field);
    }
    let fields_array_class = thread.class("[Ljava/lang/reflect/Field;").await?;
    let fields = {
        let reference = Reference::try_from((fields_array_class, fields))?;
        Value::try_new_object_async(thread.vm()?.garbage_collector(), reference).await?
    };
    Ok(Some(fields))
}

#[intrinsic_method(
    "java/lang/Class.getDeclaredMethods0(Z)[Ljava/lang/reflect/Method;",
    Any
)]
#[expect(clippy::too_many_lines)]
pub async fn get_declared_methods_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let public_only = parameters.pop_bool()?;
    let object = parameters.pop()?;
    let class = get_class_no_init(&thread, &object).await?;
    let class_object = class.to_object(&thread).await?;

    let class_array = thread.class("[Ljava/lang/Class;").await?;
    let mut methods = Vec::new();
    for (slot, method) in class.methods().iter().enumerate() {
        let method_name = method.name();
        if [CLASS_INITIALIZER_NAME, CONSTRUCTOR_NAME].contains(&method_name) {
            continue;
        }

        let access_flags = method.access_flags();
        if public_only && !access_flags.contains(MethodAccessFlags::PUBLIC) {
            continue;
        }

        // Intern method name for correct reference equality in JDK code
        let method_name = { thread.intern_string(method_name).await? };
        let mut parameters = Vec::new();
        for parameter in method.parameters() {
            let class_name = parameter.class_name();
            let class = thread
                .load_referenced_class(&class, &JavaStr::cow_from_str(&class_name))
                .await?;
            parameters.push(class.to_object(&thread).await?);
        }
        let parameter_types = {
            let reference = Reference::try_from((class_array.clone(), parameters))?;
            Value::try_new_object_async(thread.vm()?.garbage_collector(), reference).await?
        };
        let return_type = if let Some(return_type) = method.return_type() {
            let class_name = return_type.class_name();
            let class = thread
                .load_referenced_class(&class, &JavaStr::cow_from_str(&class_name))
                .await?;
            class.to_object(&thread).await?
        } else {
            let class = thread.class("void").await?;
            class.to_object(&thread).await?
        };
        let checked_exceptions = get_exceptions(&thread, &class, method).await?;
        let modifiers = Value::Int(i32::from(access_flags.bits()));
        let slot = Value::Int(i32::try_from(slot)?);
        let mut method_signature = Value::Object(None);
        let mut annotations = Value::Object(None);
        let mut parameter_annotations = Value::Object(None);
        let mut annotation_default = Value::Object(None);
        for attribute in method.attributes() {
            match attribute {
                Attribute::Signature {
                    signature_index, ..
                } => {
                    let class_file = class.class_file();
                    let constant_pool = &class_file.constant_pool;
                    let signature = constant_pool.try_get_utf8(*signature_index)?;
                    method_signature = signature.to_object(&thread).await?;
                }
                Attribute::RuntimeVisibleAnnotations {
                    annotations: runtime_annotations,
                    ..
                } => {
                    let mut method_annotations = Vec::new();
                    method_annotations
                        .write_u16::<BigEndian>(u16::try_from(runtime_annotations.len())?)?;
                    for annotation in runtime_annotations {
                        annotation.to_bytes(&mut method_annotations)?;
                    }
                    let method_annotations: &[i8] =
                        zerocopy::transmute_ref!(method_annotations.as_slice());
                    annotations = Value::try_new_object_async(
                        thread.vm()?.garbage_collector(),
                        Reference::from(method_annotations.to_vec()),
                    )
                    .await?;
                }
                Attribute::RuntimeVisibleParameterAnnotations {
                    parameter_annotations: runtime_parameter_annotations,
                    ..
                } => {
                    let mut method_parameter_annotations = Vec::new();
                    method_parameter_annotations
                        .push(u8::try_from(runtime_parameter_annotations.len())?);
                    for parameter_annotation in runtime_parameter_annotations {
                        parameter_annotation.to_bytes(&mut method_parameter_annotations)?;
                    }
                    let method_parameter_annotations: &[i8] =
                        zerocopy::transmute_ref!(method_parameter_annotations.as_slice());
                    parameter_annotations = Value::try_new_object_async(
                        thread.vm()?.garbage_collector(),
                        Reference::from(method_parameter_annotations.to_vec()),
                    )
                    .await?;
                }
                Attribute::AnnotationDefault { element, .. } => {
                    let mut method_annotation_default = Vec::new();
                    element.to_bytes(&mut method_annotation_default)?;
                    let method_annotation_default: &[i8] =
                        zerocopy::transmute_ref!(method_annotation_default.as_slice());
                    annotation_default = Value::try_new_object_async(
                        thread.vm()?.garbage_collector(),
                        Reference::from(method_annotation_default.to_vec()),
                    )
                    .await?;
                }
                _ => {}
            }
        }

        let method = thread
            .object(
                "java/lang/reflect/Method",
                "Ljava/lang/Class;Ljava/lang/String;[Ljava/lang/Class;Ljava/lang/Class;[Ljava/lang/Class;IILjava/lang/String;[B[B[B",
                &[
                    class_object.clone(),
                    method_name,
                    parameter_types,
                    return_type,
                    checked_exceptions,
                    modifiers,
                    slot,
                    method_signature,
                    annotations,
                    parameter_annotations,
                    annotation_default,
                ],
            )
            .await?;
        methods.push(method);
    }
    let methods_array_class = thread.class("[Ljava/lang/reflect/Method;").await?;
    let methods = {
        let reference = Reference::try_from((methods_array_class, methods))?;
        Value::try_new_object_async(thread.vm()?.garbage_collector(), reference).await?
    };
    Ok(Some(methods))
}

#[intrinsic_method("java/lang/Class.getDeclaringClass0()Ljava/lang/Class;", Any)]
pub async fn get_declaring_class_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let object = parameters.pop()?;
    let class = get_class_no_init(&thread, &object).await?;

    if class.is_array() || class.is_primitive() {
        return Ok(Some(Value::Object(None)));
    }

    // Hidden classes (like lambda classes) don't have a declaring class
    if class.is_hidden() {
        return Ok(Some(Value::Object(None)));
    }

    // A dollar sign is legal in an ordinary binary name. Only InnerClasses metadata
    // establishes a declaring class; local and anonymous classes have no outer index.
    let class_file = class.class_file();
    let constant_pool = &class_file.constant_pool;
    for attribute in &class_file.attributes {
        if let Attribute::InnerClasses { classes, .. } = attribute {
            for inner in classes {
                if inner.outer_class_info_index == 0
                    || constant_pool.try_get_class(inner.class_info_index)? != class.java_name()
                {
                    continue;
                }
                let outer_name = constant_pool.try_get_class(inner.outer_class_info_index)?;
                let outer = thread.load_referenced_class(&class, outer_name).await?;
                return Ok(Some(outer.to_object(&thread).await?));
            }
        }
    }
    Ok(Some(Value::Object(None)))
}

#[intrinsic_method("java/lang/Class.getEnclosingMethod0()[Ljava/lang/Object;", Any)]
pub async fn get_enclosing_method_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let object = parameters.pop()?;
    let class = get_class_no_init(&thread, &object).await?;
    let class_file = class.class_file();
    for attribute in &class_file.attributes {
        if let Attribute::EnclosingMethod {
            class_index,
            method_index,
            ..
        } = attribute
        {
            let constant_pool = &class_file.constant_pool;
            let class_name = constant_pool.try_get_class(*class_index)?;
            let class = thread.load_referenced_class(&class, class_name).await?;
            let class = class.to_object(&thread).await?;
            let (method_name, method_descriptor) = if *method_index == 0 {
                (Value::Object(None), Value::Object(None))
            } else {
                let (name_index, descriptor_index) =
                    constant_pool.try_get_name_and_type(*method_index)?;
                let method_name = constant_pool.try_get_utf8(*name_index)?;
                // Intern method name for correct reference equality in JDK code
                let s = method_name.to_str_lossy();
                let method_name = { thread.intern_string(&s).await? };
                let method_descriptor = constant_pool.try_get_utf8(*descriptor_index)?;
                let method_descriptor = method_descriptor.to_object(&thread).await?;
                (method_name, method_descriptor)
            };
            let object_array_class = thread.class("[Ljava/lang/Object;").await?;
            let enclosing_information = vec![class, method_name, method_descriptor];
            let enclosing_information_array = {
                let reference = Reference::try_from((object_array_class, enclosing_information))?;
                Value::try_new_object_async(thread.vm()?.garbage_collector(), reference).await?
            };
            return Ok(Some(enclosing_information_array));
        }
    }

    Ok(Some(Value::Object(None)))
}

/// Get the exceptions declared by a method.
///
/// # Errors
/// Returns an error if the exception classes cannot be loaded.
pub async fn get_exceptions<T: Thread + 'static>(
    thread: &Arc<T>,
    class: &Arc<Class>,
    method: &Arc<Method>,
) -> Result<Value> {
    let constant_pool = class.constant_pool();
    let class_array = thread.class("[Ljava/lang/Class;").await?;
    let mut exceptions = Vec::new();
    for attribute in method.attributes() {
        if let Attribute::Exceptions {
            exception_indexes, ..
        } = attribute
        {
            for exception_index in exception_indexes {
                let class_name = constant_pool.try_get_class(*exception_index)?;
                let exception = thread.load_referenced_class(class, class_name).await?;
                let exception = exception.to_object(thread).await?;
                exceptions.push(exception);
            }
            break;
        }
    }
    let exceptions = {
        let reference = Reference::try_from((class_array, exceptions))?;
        Value::try_new_object_async(thread.vm()?.garbage_collector(), reference).await?
    };
    Ok(exceptions)
}

#[intrinsic_method("java/lang/Class.getGenericSignature0()Ljava/lang/String;", Any)]
pub async fn get_generic_signature_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let object = parameters.pop()?;
    let class = get_class_no_init(&thread, &object).await?;
    let class_file = class.class_file();
    let constant_pool = &class_file.constant_pool;

    for attribute in &class_file.attributes {
        if let Attribute::Signature {
            signature_index, ..
        } = attribute
        {
            let signature = constant_pool.try_get_utf8(*signature_index)?;
            let value = signature.to_object(&thread).await?;
            return Ok(Some(value));
        }
    }

    Ok(Some(Value::Object(None)))
}

#[intrinsic_method("java/lang/Class.getInterfaces0()[Ljava/lang/Class;", Any)]
pub async fn get_interfaces_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let class = parameters.pop()?;
    let class = get_class_no_init(&*thread, &class).await?;
    let mut interfaces = Vec::new();

    for interface in class.interfaces()? {
        let interface = interface.to_object(&thread).await?;
        interfaces.push(interface);
    }

    let class_array = thread.class("[Ljava/lang/Class;").await?;
    let reference = Reference::try_from((class_array, interfaces))?;
    let interfaces =
        Value::try_new_object_async(thread.vm()?.garbage_collector(), reference).await?;
    Ok(Some(interfaces))
}

#[intrinsic_method("java/lang/Class.getModifiers()I", Any)]
pub async fn get_modifiers<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let object = parameters.pop()?;
    let class = get_class_no_init(&thread, &object).await?;
    let class_file = class.class_file();
    let class_name = class.name();

    // Check if this class is an inner class by looking for $ in the name
    // and try to get modifiers from the InnerClasses attribute
    if class_name.contains('$') {
        // Find the enclosing class's InnerClasses attribute
        // The InnerClasses attribute is in the class file itself for inner classes
        for attribute in &class_file.attributes {
            if let Attribute::InnerClasses { classes, .. } = attribute {
                // Find the entry for this class
                for inner_class in classes {
                    // Get the inner class name from the constant pool
                    if class_file
                        .constant_pool
                        .try_get_class(inner_class.class_info_index)
                        .is_ok_and(|inner_class_name| inner_class_name == class_name)
                    {
                        // Found our class; return the access flags from the inner class entry
                        let modifiers = i32::from(inner_class.access_flags.bits());
                        return Ok(Some(Value::Int(modifiers)));
                    }
                }
            }
        }
    }

    // Fall back to class-level access flags
    let mut access_flags = class_file.access_flags.bits();
    if class_file
        .attributes
        .iter()
        .any(|attr| matches!(attr, Attribute::Synthetic { .. }))
    {
        access_flags |= ClassAccessFlags::SYNTHETIC.bits();
    }
    let excluded_flags = (ClassAccessFlags::MODULE | ClassAccessFlags::SUPER).bits();
    let excluded_flags_mask = !excluded_flags;
    let modifiers = i32::from(access_flags & excluded_flags_mask);

    Ok(Some(Value::Int(modifiers)))
}

#[intrinsic_method(
    "java/lang/Class.getName0()Ljava/lang/String;",
    LessThanOrEqual(JAVA_8)
)]
pub async fn get_name_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let object = parameters.pop()?;
    let class = get_class_no_init(&thread, &object).await?;
    let class_name = class.public_name();
    let value = class_name.to_object(&thread).await?;
    Ok(Some(value))
}

#[intrinsic_method("java/lang/Class.getNestHost0()Ljava/lang/Class;", GreaterThan(JAVA_8))]
pub async fn get_nest_host_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let object = parameters.pop()?;
    let class = get_class_no_init(&thread, &object).await?;
    if let Some(host) = class.dynamic_nest_host() {
        return Ok(Some(host.to_object(&thread).await?));
    }
    if class.is_hidden() {
        return Ok(Some(object));
    }
    let class_file = class.class_file();
    for attribute in &class_file.attributes {
        if let Attribute::NestHost {
            host_class_index, ..
        } = attribute
        {
            let constant_pool = &class_file.constant_pool;
            let host_class_name = constant_pool.try_get_class(*host_class_index)?;
            let Ok(host_class) = thread.load_referenced_class(&class, host_class_name).await else {
                return Ok(Some(object));
            };
            if !class.same_runtime_package(&host_class)? {
                return Ok(Some(object));
            }
            let host_file = host_class.class_file();
            let listed = Arc::ptr_eq(&class, &host_class)
                || host_file.attributes.iter().any(|attr| {
                    if let Attribute::NestMembers { class_indexes, .. } = attr {
                        class_indexes.iter().any(|&idx| {
                            host_file
                                .constant_pool
                                .try_get_class(idx)
                                .is_ok_and(|member_name| member_name == class.name())
                        })
                    } else {
                        false
                    }
                });
            if !listed {
                return Ok(Some(object));
            }
            let host_class_object = host_class.to_object(&thread).await?;
            return Ok(Some(host_class_object));
        }
    }
    Ok(Some(object))
}

#[intrinsic_method(
    "java/lang/Class.getNestMembers0()[Ljava/lang/Class;",
    GreaterThan(JAVA_8)
)]
pub async fn get_nest_members_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let object = parameters.pop()?;
    let class = get_class_no_init(&thread, &object).await?;
    let class_file = class.class_file();
    let mut members = Vec::new();
    members.push(object.clone());

    for attribute in &class_file.attributes {
        if let Attribute::NestMembers { class_indexes, .. } = attribute {
            let constant_pool = &class_file.constant_pool;
            for class_index in class_indexes {
                let class_name = constant_pool.try_get_class(*class_index)?;
                let member_class = thread.load_referenced_class(&class, class_name).await?;
                let member_object = member_class.to_object(&thread).await?;
                members.push(member_object);
            }
        }
    }

    let class_array = thread.class("[Ljava/lang/Class;").await?;
    let reference = Reference::try_from((class_array, members))?;
    let members_array =
        Value::try_new_object_async(thread.vm()?.garbage_collector(), reference).await?;
    Ok(Some(members_array))
}

#[intrinsic_method(
    "java/lang/Class.getPermittedSubclasses0()[Ljava/lang/Class;",
    GreaterThanOrEqual(JAVA_17)
)]
pub async fn get_permitted_subclasses_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let object = parameters.pop()?;
    let class = get_class_no_init(&thread, &object).await?;
    let class_file = class.class_file();
    let Some(class_indexes) = class_file.attributes.iter().find_map(|attr| match attr {
        Attribute::PermittedSubclasses { class_indexes, .. } => Some(class_indexes),
        _ => None,
    }) else {
        return Ok(Some(Value::Object(None)));
    };

    let mut permitted = Vec::with_capacity(class_indexes.len());
    for &index in class_indexes {
        if let Ok(name) = class_file.constant_pool.try_get_class(index)
            && let Ok(sub_class) = thread.class_java_str(name).await
        {
            permitted.push(sub_class.to_object(&thread).await?);
        }
    }
    let class_array_class = thread.class("[Ljava/lang/Class;").await?;
    let reference = Reference::try_from((class_array_class, permitted))?;
    let array = Value::new_object(thread.vm()?.garbage_collector(), reference);
    Ok(Some(array))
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

#[intrinsic_method(
    "java/lang/Class.getProtectionDomain0()Ljava/security/ProtectionDomain;",
    LessThanOrEqual(JAVA_21)
)]
pub async fn get_protection_domain_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let object = parameters.pop()?;
    let class = get_class_no_init(&thread, &object).await?;
    if let Some(protection_domain) = class.protection_domain()? {
        return Ok(Some(protection_domain));
    }
    // Classes loaded by the bootstrap class loader have no ProtectionDomain
    let Some(url_str) = class.class_file().code_source_url.as_deref() else {
        return Ok(Some(Value::Object(None)));
    };

    let url_string = url_str.to_object(&thread).await?;
    let url = thread
        .object("java/net/URL", "Ljava/lang/String;", &[url_string])
        .await?;
    let code_source = thread
        .object(
            "java/security/CodeSource",
            "Ljava/net/URL;[Ljava/security/cert/Certificate;",
            &[url, Value::Object(None)],
        )
        .await?;
    let protection_domain = thread
        .object(
            "java/security/ProtectionDomain",
            "Ljava/security/CodeSource;Ljava/security/PermissionCollection;",
            &[code_source, Value::Object(None)],
        )
        .await?;
    class.set_protection_domain(Some(protection_domain.clone()))?;
    Ok(Some(protection_domain))
}

#[intrinsic_method("java/lang/Class.getRawAnnotations()[B", Any)]
pub async fn get_raw_annotations<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let object = parameters.pop()?;
    let class = get_class_no_init(&thread, &object).await?;
    let class_file = class.class_file();
    let mut bytes = Vec::new();
    let annotations = class_file
        .attributes
        .iter()
        .filter_map(|attribute| {
            if let Attribute::RuntimeVisibleAnnotations { annotations, .. } = attribute {
                Some(annotations)
            } else {
                None
            }
        })
        .flatten()
        .collect::<Vec<_>>();
    let annotations_length = u16::try_from(annotations.len())?;
    bytes.write_u16::<BigEndian>(annotations_length)?;
    for annotation in annotations {
        annotation.to_bytes(&mut bytes)?;
    }
    let bytes: &[i8] = zerocopy::transmute_ref!(bytes.as_slice());
    Ok(Some(
        Value::try_new_object_async(
            thread.vm()?.garbage_collector(),
            Reference::from(bytes.to_vec()),
        )
        .await?,
    ))
}

#[intrinsic_method("java/lang/Class.getRawTypeAnnotations()[B", Any)]
pub async fn get_raw_type_annotations<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let object = parameters.pop()?;
    let class = get_class_no_init(&thread, &object).await?;
    let class_file = class.class_file();
    let mut bytes = Vec::new();
    let annotations = class_file
        .attributes
        .iter()
        .filter_map(|attribute| {
            if let Attribute::RuntimeVisibleTypeAnnotations {
                type_annotations, ..
            } = attribute
            {
                Some(type_annotations)
            } else {
                None
            }
        })
        .flatten()
        .collect::<Vec<_>>();
    let annotations_length = u16::try_from(annotations.len())?;
    bytes.write_u16::<BigEndian>(annotations_length)?;
    for annotation in annotations {
        annotation.to_bytes(&mut bytes)?;
    }
    let bytes: &[i8] = zerocopy::transmute_ref!(bytes.as_slice());
    Ok(Some(
        Value::try_new_object_async(
            thread.vm()?.garbage_collector(),
            Reference::from(bytes.to_vec()),
        )
        .await?,
    ))
}

#[intrinsic_method(
    "java/lang/Class.getRecordComponents0()[Ljava/lang/reflect/RecordComponent;",
    GreaterThanOrEqual(JAVA_17)
)]
pub async fn get_record_components_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let gc = vm.garbage_collector();
    let object = parameters.pop()?;
    let class = get_class_no_init(&thread, &object).await?;
    let class_object = class.to_object(&thread).await?;
    let class_file = class.class_file();
    let constant_pool = &class_file.constant_pool;
    let mut record_components = Vec::new();

    // Find Record attribute
    for attribute in &class_file.attributes {
        if let Attribute::Record { records, .. } = attribute {
            for record in records {
                let name = constant_pool.try_get_utf8(record.name_index)?;
                let descriptor = constant_pool.try_get_utf8(record.descriptor_index)?;

                let name_object = name.to_object(&thread).await?;

                // Resolve type from descriptor
                let type_class_name = FieldType::parse_java_str(descriptor)?.class_name();
                let type_class = thread
                    .load_referenced_class(&class, &JavaStr::cow_from_str(&type_class_name))
                    .await?;
                let type_object = type_class.to_object(&thread).await?;

                let mut generic_signature = Value::Object(None);
                let mut annotations = Value::Object(None);
                let mut type_annotations = Value::Object(None);

                for attributes in &record.attributes {
                    match attributes {
                        Attribute::Signature {
                            signature_index, ..
                        } => {
                            let signature = constant_pool.try_get_utf8(*signature_index)?;
                            generic_signature = signature.to_object(&thread).await?;
                        }
                        Attribute::RuntimeVisibleAnnotations {
                            annotations: runtime_annotations,
                            ..
                        } => {
                            let mut bytes = Vec::new();
                            bytes.write_u16::<BigEndian>(u16::try_from(
                                runtime_annotations.len(),
                            )?)?;
                            for runtime_annotation in runtime_annotations {
                                runtime_annotation.to_bytes(&mut bytes)?;
                            }
                            let bytes: &[i8] = zerocopy::transmute_ref!(bytes.as_slice());
                            annotations =
                                Value::try_new_object_async(gc, Reference::from(bytes.to_vec()))
                                    .await?;
                        }
                        Attribute::RuntimeVisibleTypeAnnotations {
                            type_annotations: runtime_annotations,
                            ..
                        } => {
                            let mut bytes = Vec::new();
                            bytes.write_u16::<BigEndian>(u16::try_from(
                                runtime_annotations.len(),
                            )?)?;
                            for runtime_annotation in runtime_annotations {
                                runtime_annotation.to_bytes(&mut bytes)?;
                            }
                            let bytes: &[i8] = zerocopy::transmute_ref!(bytes.as_slice());
                            type_annotations =
                                Value::try_new_object_async(gc, Reference::from(bytes.to_vec()))
                                    .await?;
                        }
                        _ => {}
                    }
                }

                // Create accessor Method object for the record component. The accessor method has
                // the same name as the component and returns the component type
                let name_lossy = name.to_str_lossy();
                let descriptor_lossy = descriptor.to_str_lossy();
                let accessor_method = create_accessor_method(
                    &thread,
                    &class,
                    &class_object,
                    &name_lossy,
                    &descriptor_lossy,
                )
                .await?;

                // Create RecordComponent by setting fields directly (no public constructor)
                let record_component_class =
                    thread.class("java/lang/reflect/RecordComponent").await?;
                let mut component = Object::new_in_async(gc, record_component_class).await?;
                component.set_value("clazz", object.clone())?;
                component.set_value("name", name_object)?;
                component.set_value("type", type_object)?;
                component.set_value("accessor", accessor_method)?;
                component.set_value("signature", generic_signature)?;
                component.set_value("annotations", annotations)?;
                component.set_value("typeAnnotations", type_annotations)?;

                record_components
                    .push(Value::try_new_object_async(gc, Reference::Object(component)).await?);
            }
        }
    }

    let record_component_array_class = thread.class("[Ljava/lang/reflect/RecordComponent;").await?;
    let reference = Reference::try_from((record_component_array_class, record_components))?;
    let result_array = Value::try_new_object_async(gc, reference).await?;
    Ok(Some(result_array))
}

/// Create a Method object for a record component accessor
#[expect(clippy::too_many_lines)]
async fn create_accessor_method<T: Thread + 'static>(
    thread: &Arc<T>,
    class: &Arc<Class>,
    class_object: &Value,
    accessor_name: &str,
    return_descriptor: &str,
) -> Result<Value> {
    let class_array = thread.class("[Ljava/lang/Class;").await?;

    // Find the accessor method in the class
    for (slot, method) in class.methods().iter().enumerate() {
        if method.name() != accessor_name {
            continue;
        }

        // Accessor methods have no parameters
        if !method.parameters().is_empty() {
            continue;
        }

        // Check return type matches
        let method_return_type = method.return_type();
        let expected_return_type = FieldType::parse(return_descriptor)?;
        if method_return_type != Some(&expected_return_type) {
            continue;
        }

        let access_flags = method.access_flags();
        let method_name_value = accessor_name.to_object(thread).await?;
        let parameter_types = {
            let reference = Reference::try_from((class_array.clone(), Vec::<Value>::new()))?;
            Value::try_new_object_async(thread.vm()?.garbage_collector(), reference).await?
        };

        let return_type_class_name = expected_return_type.class_name();
        let return_type_class = thread
            .load_referenced_class(class, &JavaStr::cow_from_str(&return_type_class_name))
            .await?;
        let return_type_value = return_type_class.to_object(thread).await?;

        let checked_exceptions = get_exceptions(thread, class, method).await?;
        let modifiers = Value::Int(i32::from(access_flags.bits()));
        let slot_value = Value::Int(i32::try_from(slot)?);

        let mut method_signature = Value::Object(None);
        let mut annotations = Value::Object(None);
        let mut parameter_annotations = Value::Object(None);
        let mut annotation_default = Value::Object(None);

        for attribute in method.attributes() {
            match attribute {
                Attribute::Signature {
                    signature_index, ..
                } => {
                    let class_file = class.class_file();
                    let constant_pool = &class_file.constant_pool;
                    let signature = constant_pool.try_get_utf8(*signature_index)?;
                    method_signature = signature.to_object(thread).await?;
                }
                Attribute::RuntimeVisibleAnnotations {
                    annotations: runtime_annotations,
                    ..
                } => {
                    let mut method_annotations = Vec::new();
                    method_annotations
                        .write_u16::<BigEndian>(u16::try_from(runtime_annotations.len())?)?;
                    for annotation in runtime_annotations {
                        annotation.to_bytes(&mut method_annotations)?;
                    }
                    let method_annotations: &[i8] =
                        zerocopy::transmute_ref!(method_annotations.as_slice());
                    annotations = Value::try_new_object_async(
                        thread.vm()?.garbage_collector(),
                        Reference::from(method_annotations.to_vec()),
                    )
                    .await?;
                }
                Attribute::RuntimeVisibleParameterAnnotations {
                    parameter_annotations: runtime_parameter_annotations,
                    ..
                } => {
                    let mut method_parameter_annotations = Vec::new();
                    method_parameter_annotations
                        .push(u8::try_from(runtime_parameter_annotations.len())?);
                    for parameter_annotation in runtime_parameter_annotations {
                        parameter_annotation.to_bytes(&mut method_parameter_annotations)?;
                    }
                    let method_parameter_annotations: &[i8] =
                        zerocopy::transmute_ref!(method_parameter_annotations.as_slice());
                    parameter_annotations = Value::try_new_object_async(
                        thread.vm()?.garbage_collector(),
                        Reference::from(method_parameter_annotations.to_vec()),
                    )
                    .await?;
                }
                Attribute::AnnotationDefault { element, .. } => {
                    let mut method_annotation_default = Vec::new();
                    element.to_bytes(&mut method_annotation_default)?;
                    let method_annotation_default: &[i8] =
                        zerocopy::transmute_ref!(method_annotation_default.as_slice());
                    annotation_default = Value::try_new_object_async(
                        thread.vm()?.garbage_collector(),
                        Reference::from(method_annotation_default.to_vec()),
                    )
                    .await?;
                }
                _ => {}
            }
        }

        let method_object = thread
            .object(
                "java/lang/reflect/Method",
                "Ljava/lang/Class;Ljava/lang/String;[Ljava/lang/Class;Ljava/lang/Class;[Ljava/lang/Class;IILjava/lang/String;[B[B[B",
                &[
                    class_object.clone(),
                    method_name_value,
                    parameter_types,
                    return_type_value,
                    checked_exceptions,
                    modifiers,
                    slot_value,
                    method_signature,
                    annotations,
                    parameter_annotations,
                    annotation_default,
                ],
            )
            .await?;
        return Ok(method_object);
    }

    // Return null if accessor not found (shouldn't happen for valid records)
    Ok(Value::Object(None))
}

#[intrinsic_method(
    "java/lang/Class.getSigners()[Ljava/lang/Object;",
    LessThanOrEqual(JAVA_21)
)]
pub async fn get_signers<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let object = parameters.pop()?;
    let class = get_class_no_init(&thread, &object).await?;
    if class.is_primitive() || class.is_array() {
        return Ok(Some(Value::Object(None)));
    }
    Ok(Some(class.signers()?.unwrap_or(Value::Object(None))))
}

#[intrinsic_method(
    "java/lang/Class.getSimpleBinaryName0()Ljava/lang/String;",
    GreaterThan(JAVA_8)
)]
pub async fn get_simple_binary_name_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let object = parameters.pop()?;
    let class = get_class_no_init(&thread, &object).await?;
    let class_name = class.name();

    // Hidden classes (like lambda classes) return null for simple binary name
    // Lambda classes have "$$Lambda" in their name
    if class.is_hidden() || class_name.contains("$$Lambda") || class.is_hidden() {
        return Ok(Some(Value::Object(None)));
    }

    // Find the last '$' to get the simple binary name
    let Some((_, binary_name)) = class_name.rsplit_once('$') else {
        return Ok(Some(Value::Object(None)));
    };

    // If the binary name is empty or starts with a digit (anonymous class), return null
    // Anonymous classes have names like "Test$1" where the part after $ is numeric
    if binary_name.is_empty() {
        return Ok(Some(Value::Object(None)));
    }

    // Check if it's an anonymous class (name is purely numeric or starts with digit)
    if binary_name
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_digit())
    {
        // This is an anonymous class or local class
        // For local classes like "Test$1LocalClass", we should return "LocalClass"
        // For anonymous classes like "Test$1", we should return null
        let local_name = binary_name.trim_start_matches(|c: char| c.is_ascii_digit());
        if local_name.is_empty() {
            // Anonymous class; purely numeric, return null
            return Ok(Some(Value::Object(None)));
        }
        // Local class; return the part after the digits
        let value: Value = local_name.to_string().to_object(&thread).await?;
        return Ok(Some(value));
    }

    // Named inner class; return the full name after $
    let value: Value = binary_name.to_string().to_object(&thread).await?;
    Ok(Some(value))
}

#[intrinsic_method("java/lang/Class.getSuperclass()Ljava/lang/Class;", Any)]
pub async fn get_superclass<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let object = parameters.pop()?;
    let class = get_class_no_init(&thread, &object).await?;
    if class.is_primitive() || class.is_interface() {
        return Ok(Some(Value::Object(None)));
    }

    match class.parent()? {
        Some(parent) => {
            let class = parent.to_object(&thread).await?;
            Ok(Some(class))
        }
        None => Ok(Some(Value::Object(None))),
    }
}

#[intrinsic_method(
    "java/lang/Class.initClassName()Ljava/lang/String;",
    GreaterThan(JAVA_8)
)]
pub async fn init_class_name<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let object = parameters.pop()?;
    let class = get_class_no_init(&thread, &object).await?;
    let class_name = class.public_name();
    let value = class_name.to_object(&thread).await?;
    Ok(Some(value))
}

#[intrinsic_method("java/lang/Class.isArray()Z", LessThanOrEqual(JAVA_21))]
pub async fn is_array<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let object = parameters.pop()?;
    let class = get_class_no_init(&thread, &object).await?;
    if class.is_array() {
        Ok(Some(Value::from(true)))
    } else {
        Ok(Some(Value::from(false)))
    }
}

#[intrinsic_method("java/lang/Class.isAssignableFrom(Ljava/lang/Class;)Z", Any)]
pub async fn is_assignable_from<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let object_parameter = parameters.pop()?;
    if object_parameter.is_null() {
        return Err(NullPointerException(Some("object cannot be null".to_string())).into());
    }
    let class_parameter = get_class_no_init(&thread, &object_parameter).await?;
    let object = parameters.pop()?;
    let class = get_class_no_init(&thread, &object).await?;
    if class.is_assignable_from(&thread, &class_parameter).await? {
        Ok(Some(Value::from(true)))
    } else {
        Ok(Some(Value::from(false)))
    }
}

#[intrinsic_method("java/lang/Class.isHidden()Z", GreaterThanOrEqual(JAVA_17))]
pub async fn is_hidden<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let object = parameters.pop()?;
    let class = get_class_no_init(&thread, &object).await?;
    Ok(Some(Value::from(class.is_hidden())))
}

#[intrinsic_method("java/lang/Class.isInstance(Ljava/lang/Object;)Z", Any)]
pub async fn is_instance<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let compare_object = parameters.pop()?;
    let self_object = parameters.pop()?;
    let self_class = get_class_no_init(&thread, &self_object).await?;

    if compare_object.is_null() || !compare_object.is_object() {
        return Ok(Some(Value::from(false)));
    }
    let compare_object_class =
        ristretto_types::method_resolution::receiver_class(&*thread, &compare_object).await?;
    if self_class
        .is_assignable_from(&thread, &compare_object_class)
        .await?
    {
        Ok(Some(Value::from(true)))
    } else {
        Ok(Some(Value::from(false)))
    }
}

#[intrinsic_method("java/lang/Class.isInterface()Z", LessThanOrEqual(JAVA_21))]
pub async fn is_interface<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let object = parameters.pop()?;
    let class = get_class_no_init(&thread, &object).await?;
    if class.is_interface() {
        Ok(Some(Value::from(true)))
    } else {
        Ok(Some(Value::from(false)))
    }
}

#[intrinsic_method("java/lang/Class.isPrimitive()Z", LessThanOrEqual(JAVA_21))]
pub async fn is_primitive<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let object = parameters.pop()?;
    let class = get_class_no_init(&thread, &object).await?;
    if class.is_primitive() {
        Ok(Some(Value::from(true)))
    } else {
        Ok(Some(Value::from(false)))
    }
}

#[intrinsic_method("java/lang/Class.isRecord0()Z", GreaterThanOrEqual(JAVA_17))]
pub async fn is_record_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value = parameters.pop()?;
    let class = get_class_no_init(&thread, &value).await?;
    let Some(parent_class) = class.parent()? else {
        return Ok(Some(Value::from(false)));
    };
    let parent_class_name = parent_class.name();
    let is_record = parent_class_name == "java/lang/Record";
    Ok(Some(Value::from(is_record)))
}

#[intrinsic_method("java/lang/Class.registerNatives()V", Any)]
pub fn register_natives<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method(
    "java/lang/Class.setSigners([Ljava/lang/Object;)V",
    LessThanOrEqual(JAVA_21)
)]
pub async fn set_signers<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let signers = parameters.pop()?;
    let object = parameters.pop()?;
    let class = get_class_no_init(&thread, &object).await?;
    if !class.is_primitive() && !class.is_array() {
        let signers = if signers.is_null() {
            None
        } else {
            Some(signers)
        };
        class.set_signers(signers)?;
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classfile::attributes::Instruction;
    use ristretto_classfile::{ClassFile, ConstantPool, Version};
    use ristretto_classfile::{Field, FieldType, Method};
    use ristretto_types::Error::JavaError;

    #[test]
    fn test_internal_name_from_mirror() {
        for (mirror, internal) in [
            ("ordinary.0x000000000000002a", "ordinary/0x000000000000002a"),
            ("ordinary/0x000000000000002a", "ordinary+0x000000000000002a"),
            ("Generated+0xbar", "Generated+0xbar"),
            (
                "[Lordinary.0x000000000000002a;",
                "[Lordinary/0x000000000000002a;",
            ),
            (
                "[Lordinary/0x000000000000002a;",
                "[Lordinary+0x000000000000002a;",
            ),
            (
                "[[Lpkg.Generated/0x000000000000002a;",
                "[[Lpkg/Generated+0x000000000000002a;",
            ),
            ("[[I", "[[I"),
            (
                "pkg.😀.Generated/0x000000000000002a",
                "pkg/😀/Generated+0x000000000000002a",
            ),
        ] {
            assert_eq!(internal_name_from_mirror(mirror.to_string()), internal);
        }
    }

    #[tokio::test]
    async fn test_desired_assertion_status_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let class = thread.class("java.lang.String").await?;
        let class_object = class.to_object(&thread).await?;
        let result =
            desired_assertion_status_0(thread, Parameters::new(vec![class_object])).await?;
        assert_eq!(result, Some(Value::from(false)));
        Ok(())
    }

    #[tokio::test]
    async fn test_for_name_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let object = "java.lang.String".to_object(&thread).await?;
        let parameters = Parameters::new(vec![
            object,
            Value::from(true),
            Value::Object(None),
            Value::Object(None),
        ]);
        let result = for_name_0(thread, parameters).await?;
        let class_object = result.expect("class");
        let class_object = class_object.as_object_ref()?;
        let class_name = class_object.value("name")?.as_string()?;
        assert_eq!(class_name.as_str(), "java.lang.String");
        Ok(())
    }

    #[tokio::test]
    async fn test_for_name_0_npe() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let object = Value::Object(None);
        let parameters = Parameters::new(vec![
            object,
            Value::from(true),
            Value::Object(None),
            Value::Object(None),
        ]);
        let result = for_name_0(thread, parameters).await;
        assert!(matches!(
            result,
            Err(JavaError(NullPointerException(Some(_))))
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_for_name_0_class_not_found() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let object = "foo".to_object(&thread).await?;
        let parameters = Parameters::new(vec![
            object,
            Value::from(true),
            Value::Object(None),
            Value::Object(None),
        ]);
        let result = for_name_0(thread, parameters).await;
        assert!(matches!(result, Err(JavaError(ClassNotFoundException(_)))));
        Ok(())
    }

    #[tokio::test]
    async fn test_for_name_0_primitive_class_not_found() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let object = "int".to_object(&thread).await?;
        let parameters = Parameters::new(vec![
            object,
            Value::from(true),
            Value::Object(None),
            Value::Object(None),
        ]);
        let result = for_name_0(thread, parameters).await;
        assert!(matches!(result, Err(JavaError(ClassNotFoundException(_)))));
        Ok(())
    }

    #[tokio::test]
    async fn test_is_builtin_class_loader_java9_app() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let class = thread
            .class("jdk.internal.loader.ClassLoaders$AppClassLoader")
            .await?;
        assert!(is_builtin_class_loader(&class)?);
        Ok(())
    }

    #[tokio::test]
    async fn test_is_builtin_class_loader_java9_platform() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let class = thread
            .class("jdk.internal.loader.ClassLoaders$PlatformClassLoader")
            .await?;
        assert!(is_builtin_class_loader(&class)?);
        Ok(())
    }

    #[tokio::test]
    async fn test_is_builtin_class_loader_java9_builtin_base() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let class = thread
            .class("jdk.internal.loader.BuiltinClassLoader")
            .await?;
        assert!(is_builtin_class_loader(&class)?);
        Ok(())
    }

    #[tokio::test]
    async fn test_is_builtin_class_loader_java8_app() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let class = thread.class("sun.misc.Launcher$AppClassLoader").await?;
        assert!(is_builtin_class_loader(&class)?);
        Ok(())
    }

    #[tokio::test]
    async fn test_is_builtin_class_loader_java8_ext() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let class = thread.class("sun.misc.Launcher$ExtClassLoader").await?;
        assert!(is_builtin_class_loader(&class)?);
        Ok(())
    }

    #[tokio::test]
    async fn test_is_builtin_class_loader_custom_returns_false() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        // URLClassLoader is not a built-in classloader
        let class = thread.class("java.net.URLClassLoader").await?;
        assert!(!is_builtin_class_loader(&class)?);
        Ok(())
    }

    #[tokio::test]
    async fn test_is_builtin_class_loader_base_classloader_returns_false() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        // java.lang.ClassLoader itself is not a built-in classloader
        let class = thread.class("java.lang.ClassLoader").await?;
        assert!(!is_builtin_class_loader(&class)?);
        Ok(())
    }

    #[test]
    fn test_builtin_classloader_names_constant() {
        // Verify the constant contains expected entries for both Java 8 and 9+
        assert!(BUILTIN_CLASSLOADER_NAMES.contains(&"jdk/internal/loader/BuiltinClassLoader"));
        assert!(
            BUILTIN_CLASSLOADER_NAMES.contains(&"jdk/internal/loader/ClassLoaders$AppClassLoader")
        );
        assert!(
            BUILTIN_CLASSLOADER_NAMES
                .contains(&"jdk/internal/loader/ClassLoaders$PlatformClassLoader")
        );
        assert!(BUILTIN_CLASSLOADER_NAMES.contains(&"sun/misc/Launcher$AppClassLoader"));
        assert!(BUILTIN_CLASSLOADER_NAMES.contains(&"sun/misc/Launcher$ExtClassLoader"));
        // Bootstrap classloader is null per JVMS §5.3.1, so should NOT be listed
        assert!(
            !BUILTIN_CLASSLOADER_NAMES
                .iter()
                .any(|n| n.contains("BootClassLoader"))
        );
    }

    async fn test_for_name_0_with_version(
        version_thread: impl Future<Output = Result<(Arc<ristretto_vm::VM>, Arc<ristretto_vm::Thread>)>>,
    ) -> Result<()> {
        let (_vm, thread) = version_thread.await?;
        let object = "java.lang.String".to_object(&thread).await?;
        let parameters = Parameters::new(vec![
            object,
            Value::from(true),
            Value::Object(None),
            Value::Object(None),
        ]);
        let result = for_name_0(thread, parameters).await?;
        let class_object = result.expect("class");
        let class_object = class_object.as_object_ref()?;
        let class_name = class_object.value("name")?.as_string()?;
        assert_eq!(class_name.as_str(), "java.lang.String");
        Ok(())
    }

    #[tokio::test]
    async fn test_for_name_0_java8() -> Result<()> {
        Box::pin(test_for_name_0_with_version(crate::test::java8_thread())).await
    }

    #[tokio::test]
    async fn test_for_name_0_java11() -> Result<()> {
        Box::pin(test_for_name_0_with_version(crate::test::java11_thread())).await
    }

    #[tokio::test]
    async fn test_for_name_0_java17() -> Result<()> {
        Box::pin(test_for_name_0_with_version(crate::test::java17_thread())).await
    }

    #[tokio::test]
    async fn test_for_name_0_java21() -> Result<()> {
        Box::pin(test_for_name_0_with_version(crate::test::java21_thread())).await
    }

    #[tokio::test]
    async fn test_for_name_0_java25() -> Result<()> {
        Box::pin(test_for_name_0_with_version(crate::test::java25_thread())).await
    }

    async fn test_for_name_0_no_init_with_version(
        version_thread: impl Future<Output = Result<(Arc<ristretto_vm::VM>, Arc<ristretto_vm::Thread>)>>,
    ) -> Result<()> {
        let (_vm, thread) = version_thread.await?;
        let object = "java.lang.StringBuilder".to_object(&thread).await?;
        let parameters = Parameters::new(vec![
            object,
            Value::from(false),
            Value::Object(None),
            Value::Object(None),
        ]);
        let result = for_name_0(thread, parameters).await?;
        let class_object = result.expect("class");
        let class_object = class_object.as_object_ref()?;
        let class_name = class_object.value("name")?.as_string()?;
        assert_eq!(class_name.as_str(), "java.lang.StringBuilder");
        Ok(())
    }

    #[tokio::test]
    async fn test_for_name_0_no_init_java8() -> Result<()> {
        Box::pin(test_for_name_0_no_init_with_version(
            crate::test::java8_thread(),
        ))
        .await
    }

    #[tokio::test]
    async fn test_for_name_0_no_init_java11() -> Result<()> {
        Box::pin(test_for_name_0_no_init_with_version(
            crate::test::java11_thread(),
        ))
        .await
    }

    #[tokio::test]
    async fn test_for_name_0_no_init_java17() -> Result<()> {
        Box::pin(test_for_name_0_no_init_with_version(
            crate::test::java17_thread(),
        ))
        .await
    }

    #[tokio::test]
    async fn test_for_name_0_no_init_java21() -> Result<()> {
        Box::pin(test_for_name_0_no_init_with_version(
            crate::test::java21_thread(),
        ))
        .await
    }

    #[tokio::test]
    async fn test_for_name_0_no_init_java25() -> Result<()> {
        Box::pin(test_for_name_0_no_init_with_version(
            crate::test::java25_thread(),
        ))
        .await
    }

    async fn test_for_name_0_array_with_version(
        version_thread: impl Future<Output = Result<(Arc<ristretto_vm::VM>, Arc<ristretto_vm::Thread>)>>,
    ) -> Result<()> {
        let (_vm, thread) = version_thread.await?;
        let object = "[Ljava.lang.String;".to_object(&thread).await?;
        let parameters = Parameters::new(vec![
            object,
            Value::from(true),
            Value::Object(None),
            Value::Object(None),
        ]);
        let result = for_name_0(thread, parameters).await?;
        assert!(result.is_some());
        Ok(())
    }

    #[tokio::test]
    async fn test_for_name_0_array_java8() -> Result<()> {
        Box::pin(test_for_name_0_array_with_version(
            crate::test::java8_thread(),
        ))
        .await
    }

    #[tokio::test]
    async fn test_for_name_0_array_java11() -> Result<()> {
        Box::pin(test_for_name_0_array_with_version(
            crate::test::java11_thread(),
        ))
        .await
    }

    #[tokio::test]
    async fn test_for_name_0_array_java17() -> Result<()> {
        Box::pin(test_for_name_0_array_with_version(
            crate::test::java17_thread(),
        ))
        .await
    }

    #[tokio::test]
    async fn test_for_name_0_array_java21() -> Result<()> {
        Box::pin(test_for_name_0_array_with_version(
            crate::test::java21_thread(),
        ))
        .await
    }

    #[tokio::test]
    async fn test_for_name_0_array_java25() -> Result<()> {
        Box::pin(test_for_name_0_array_with_version(
            crate::test::java25_thread(),
        ))
        .await
    }

    #[tokio::test]
    async fn test_get_class_access_flags_raw_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let class = thread.class("java.lang.String").await?;
        let class_object = class.to_object(&thread).await?;
        let parameters = Parameters::new(vec![class_object]);
        let result = get_class_access_flags_raw_0(thread, parameters).await?;
        let access_flags = result.expect("access_flags").as_i32()?;
        assert_eq!(access_flags, 49);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_class_file_version_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let class = thread.class("java.lang.Object").await?;
        let class_object = class.to_object(&thread).await?;
        let parameters = Parameters::new(vec![class_object]);
        let result = get_class_file_version_0(thread, parameters).await?;
        let version = result.expect("version").as_i32()?;
        assert_eq!(version, i32::from(Version::Java25 { minor: 0 }.major()));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_component_type() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let class = thread.class("[I").await?;
        let class_object = class.to_object(&thread).await?;
        let parameters = Parameters::new(vec![class_object]);
        let result = get_component_type(thread.clone(), parameters).await?;
        let class_object = result.expect("class");
        let class_object = class_object.as_object_ref()?;
        let class_name = class_object.value("name")?.as_string()?;
        assert_eq!(class_name.as_str(), "int");
        drop(class_object);

        let class = thread
            .class("[Ljava/util/concurrent/ConcurrentHashMap$Segment;")
            .await?;
        let class_object = class.to_object(&thread).await?;
        let result = get_component_type(thread, Parameters::new(vec![class_object])).await?;
        let component = result.expect("component class");
        let component = component.as_object_ref()?;
        assert_eq!(
            component.value("name")?.as_string()?,
            "java.util.concurrent.ConcurrentHashMap$Segment"
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_get_component_type_null() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let class = thread.class("java.lang.String").await?;
        let class_object = class.to_object(&thread).await?;
        let parameters = Parameters::new(vec![class_object]);
        let result = get_component_type(thread, parameters).await?;
        assert_eq!(result, Some(Value::Object(None)));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_constant_pool_0() -> Result<()> {
        let (vm, thread) = crate::test::java8_thread().await?;
        // This test only applies to Java 8 where sun.reflect.ConstantPool exists
        if vm.java_major_version() > JAVA_8.java() {
            // sun.reflect.ConstantPool doesn't exist in Java 9+
            return Ok(());
        }
        let class = thread.class("java.lang.String").await?;
        let class_object = class.to_object(&thread).await?;
        let parameters = Parameters::new(vec![class_object]);
        let constant_pool = get_constant_pool_0(thread, parameters)
            .await?
            .expect("constant pool");
        let constant_pool = constant_pool.as_object_ref()?;
        let class_object = constant_pool.value("constantPoolOop")?;
        let class_object = class_object.as_object_ref()?;
        let class_name = class_object.value("name")?.as_string()?;
        assert_eq!(class_name, "java.lang.String");
        Ok(())
    }

    #[tokio::test]
    async fn test_get_constant_pool_1() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let class = thread.class("java.lang.String").await?;
        let class_object = class.to_object(&thread).await?;
        let parameters = Parameters::new(vec![class_object]);
        let constant_pool = get_constant_pool_1(thread, parameters)
            .await?
            .expect("constant pool");
        let constant_pool = constant_pool.as_object_ref()?;
        let class_object = constant_pool.value("constantPoolOop")?;
        let class_object = class_object.as_object_ref()?;
        let class_name = class_object.value("name")?.as_string()?;
        assert_eq!(class_name, "java.lang.String");
        Ok(())
    }

    #[tokio::test]
    async fn test_get_declared_classes_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let class = thread.class("java.lang.String").await?;
        let class_object = class.to_object(&thread).await?;
        let parameters = Parameters::new(vec![class_object]);
        let value = get_declared_classes_0(thread, parameters)
            .await?
            .expect("interfaces");
        let (class, values) = value.as_class_vec_ref()?;
        assert_eq!(class.name(), "[Ljava/lang/Class;");
        let mut class_names = Vec::new();
        for value in &values {
            let object = value.as_object_ref()?;
            let class_name = object.value("name")?;
            let class_name = class_name.as_string()?;
            class_names.push(class_name);
        }
        assert_eq!(
            class_names,
            vec!["java.lang.String$CaseInsensitiveComparator",]
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_get_declared_constructors_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let class = thread.class("java.lang.Integer").await?;
        let class_object = class.to_object(&thread).await?;
        let parameters = Parameters::new(vec![class_object, Value::from(false)]);
        let value = get_declared_constructors_0(thread, parameters)
            .await?
            .expect("constructors");
        let (class, values) = value.as_class_vec_ref()?;
        assert_eq!(class.name(), "[Ljava/lang/reflect/Constructor;");
        assert_eq!(2, values.len());
        Ok(())
    }

    #[tokio::test]
    async fn test_get_declared_fields_0() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let class = thread.class("java.lang.Integer").await?;
        let class_object = class.to_object(&thread).await?;
        let parameters = Parameters::new(vec![class_object, Value::from(false)]);
        let value = get_declared_fields_0(thread, parameters)
            .await?
            .expect("fields");
        let (class, values) = value.as_class_vec_ref()?;
        assert_eq!(class.name(), "[Ljava/lang/reflect/Field;");
        let mut signatures = Vec::new();
        for value in values {
            let result = vm
                .invoke(
                    "java.lang.reflect.Field",
                    "toString()Ljava/lang/String;",
                    &[value],
                )
                .await?;
            let signature = result.expect("string").as_string()?;
            signatures.push(signature);
        }
        signatures.sort();
        assert_eq!(
            signatures,
            vec![
                "private final int java.lang.Integer.value",
                "private static final long java.lang.Integer.serialVersionUID",
                "public static final int java.lang.Integer.BYTES",
                "public static final int java.lang.Integer.MAX_VALUE",
                "public static final int java.lang.Integer.MIN_VALUE",
                "public static final int java.lang.Integer.SIZE",
                "public static final java.lang.Class java.lang.Integer.TYPE",
                "static final byte[] java.lang.Integer.digits",
            ]
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_get_declared_methods_0() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let class = thread.class("java.lang.Boolean").await?;
        let class_object = class.to_object(&thread).await?;
        let parameters = Parameters::new(vec![class_object, Value::from(false)]);
        let value = get_declared_methods_0(thread, parameters)
            .await?
            .expect("methods");
        let (class, values) = value.as_class_vec_ref()?;
        assert_eq!(class.name(), "[Ljava/lang/reflect/Method;");
        let mut method_names = Vec::new();
        for value in values {
            let result = vm
                .invoke(
                    "java.lang.reflect.Method",
                    "getName()Ljava/lang/String;",
                    &[value],
                )
                .await?;
            let method_name = result.expect("string").as_string()?;
            method_names.push(method_name);
        }
        method_names.sort();
        assert_eq!(
            method_names,
            vec![
                "booleanValue",
                "compare",
                "compareTo",
                "compareTo",
                "describeConstable",
                "equals",
                "getBoolean",
                "hashCode",
                "hashCode",
                "logicalAnd",
                "logicalOr",
                "logicalXor",
                "parseBoolean",
                "toString",
                "toString",
                "valueOf",
                "valueOf",
            ]
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_get_declaring_class_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let object = thread
            .object(
                "java.util.HashMap$Node",
                "ILjava/lang/Object;Ljava/lang/Object;Ljava/util/HashMap$Node;",
                &[
                    Value::Int(0),
                    Value::Object(None),
                    Value::Object(None),
                    Value::Object(None),
                ],
            )
            .await?;
        let parameters = Parameters::new(vec![object]);
        let result = get_declaring_class_0(thread, parameters).await?;
        let class_object = result.expect("class");
        let class_object = class_object.as_object_ref()?;
        let class_name = class_object.value("name")?.as_string()?;
        assert_eq!(class_name.as_str(), "java.util.HashMap");
        Ok(())
    }

    #[tokio::test]
    async fn test_get_declaring_class_0_primitive() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let class = thread.class("int").await?;
        let class_object = class.to_object(&thread).await?;
        let parameters = Parameters::new(vec![class_object]);
        let result = get_declaring_class_0(thread, parameters).await?;
        assert_eq!(result, Some(Value::Object(None)));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_declaring_class_0_non_inner() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let object = "foo".to_object(&thread).await?;
        let parameters = Parameters::new(vec![object]);
        let result = get_declaring_class_0(thread, parameters).await?;
        assert_eq!(result, Some(Value::Object(None)));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_generic_signature_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        // java.util.ArrayList has a generic signature
        let class = thread.class("java.util.ArrayList").await?;
        let class_object = class.to_object(&thread).await?;
        let parameters = Parameters::new(vec![class_object]);
        let result = get_generic_signature_0(thread, parameters).await?;
        let signature = result.expect("signature");
        let signature = signature.as_string()?;
        // ArrayList<E> implements List<E>, etc.
        assert!(signature.contains("<E:Ljava/lang/Object;>"));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_generic_signature_0_no_signature() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        // java.lang.Object has no generic signature
        let class = thread.class("java.lang.Object").await?;
        let class_object = class.to_object(&thread).await?;
        let parameters = Parameters::new(vec![class_object]);
        let result = get_generic_signature_0(thread, parameters).await?;
        assert_eq!(result, Some(Value::Object(None)));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_interfaces_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let class = thread.class("java.lang.String").await?;
        let object = class.to_object(&thread).await?;
        let parameters = Parameters::new(vec![object]);
        let value = get_interfaces_0(thread, parameters)
            .await?
            .expect("interfaces");
        let (class, values) = value.as_class_vec_ref()?;
        assert_eq!(class.name(), "[Ljava/lang/Class;");
        let mut class_names = Vec::new();
        for value in &values {
            let object = value.as_object_ref()?;
            let class_name = object.value("name")?;
            let class_name = class_name.as_string()?;
            class_names.push(class_name);
        }
        assert_eq!(
            class_names,
            vec![
                "java.io.Serializable",
                "java.lang.Comparable",
                "java.lang.CharSequence",
                "java.lang.constant.Constable",
                "java.lang.constant.ConstantDesc"
            ]
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_get_modifiers() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let object = "foo".to_object(&thread).await?;
        let parameters = Parameters::new(vec![object]);
        let result = get_modifiers(thread, parameters).await?;
        let modifiers = result.expect("modifiers").as_i32()?;
        assert_eq!(modifiers, 17);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_name_0() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let object = "foo".to_object(&thread).await?;
        let parameters = Parameters::new(vec![object]);
        let result = get_name_0(thread, parameters).await?;
        let class_name = result.expect("object").as_string()?;
        assert_eq!(class_name.as_str(), "java.lang.String");
        Ok(())
    }

    #[tokio::test]
    async fn test_get_nest_host_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let class = thread.class("java.lang.String").await?;
        let class_object = class.to_object(&thread).await?;
        let parameters = Parameters::new(vec![class_object.clone()]);
        let result = get_nest_host_0(thread, parameters).await?;
        let host_class = result.expect("class");
        let host_class = host_class.as_object_ref()?;
        let class_name = host_class.value("name")?.as_string()?;
        // java.lang.String is its own nest host
        assert_eq!(class_name.as_str(), "java.lang.String");
        Ok(())
    }

    #[tokio::test]
    async fn test_get_nest_members_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let class = thread.class("java.lang.String").await?;
        let class_object = class.to_object(&thread).await?;
        let parameters = Parameters::new(vec![class_object]);
        let result = get_nest_members_0(thread, parameters).await?;
        let members = result.expect("members");
        let (class, values) = members.as_class_vec_ref()?;
        assert_eq!(class.name(), "[Ljava/lang/Class;");
        // At least the class itself should be in the nest members
        assert_ne!(values, [] as [Value; 0]);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_permitted_subclasses_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let object = "foo".to_object(&thread).await?;
        let parameters = Parameters::new(vec![object]);
        let result = get_permitted_subclasses_0(thread, parameters).await?;
        assert_eq!(result, Some(Value::Object(None)));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_primitive_class() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let object = "int".to_object(&thread).await?;
        let parameters = Parameters::new(vec![object]);
        let result = get_primitive_class(thread, parameters).await?;
        let class_object = result.expect("class");
        let class_object = class_object.as_object_ref()?;
        let class_name = class_object.value("name")?.as_string()?;
        assert_eq!(class_name.as_str(), "int");
        Ok(())
    }

    #[tokio::test]
    async fn test_get_protection_domain_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let class = thread.class("java.lang.String").await?;
        let class_object = class.to_object(&thread).await?;
        let parameters = Parameters::new(vec![class_object]);
        let result = get_protection_domain_0(thread, parameters).await?;
        // Classes loaded by the bootstrap loader return null
        assert_eq!(result, Some(Value::Object(None)));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_protection_domain_0_with_code_source() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let vm = thread.vm()?;
        let class_loader_lock = vm.class_loader();
        let class_loader = class_loader_lock.read().await;

        let mut class_file = create_mock_record_class_file()?;
        class_file.code_source_url = Some("file:/test/classes/".to_string());
        let class = Class::from(Some(Arc::downgrade(&class_loader)), class_file)?;
        class_loader.register(class.clone()).await?;

        let class_object = class.to_object(&thread).await?;
        let parameters = Parameters::new(vec![class_object]);
        let result = get_protection_domain_0(thread, parameters).await?;
        let protection_domain = result.expect("protection domain");
        assert!(!protection_domain.is_null());
        Ok(())
    }

    #[tokio::test]
    async fn test_get_raw_annotations() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let class = thread.class("java.lang.String").await?;
        let class_object = class.to_object(&thread).await?;
        let parameters = Parameters::new(vec![class_object]);
        let value = get_raw_annotations(thread, parameters)
            .await?
            .expect("bytes");
        let bytes = value.as_byte_vec_ref()?;
        assert_eq!(*bytes, [0, 0]);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_raw_type_annotations() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let class = thread.class("java.lang.String").await?;
        let class_object = class.to_object(&thread).await?;
        let parameters = Parameters::new(vec![class_object]);
        let value = get_raw_type_annotations(thread, parameters)
            .await?
            .expect("bytes");
        let bytes = value.as_byte_vec_ref()?;
        assert_eq!(*bytes, [0, 0]);
        Ok(())
    }

    fn create_record_component_class_file() -> Result<ClassFile<'static>> {
        let mut cp = ConstantPool::new();
        let class_name_idx = cp.add_class("java/lang/reflect/RecordComponent")?;
        let super_class_idx = cp.add_class("java/lang/Object")?;

        let class_desc_str = "Ljava/lang/Class;";
        let string_desc_str = "Ljava/lang/String;";
        let method_desc_str = "Ljava/lang/reflect/Method;";
        let byte_array_desc_str = "[B";

        let class_desc_utf8 = cp.add_utf8(class_desc_str)?;
        let string_desc_utf8 = cp.add_utf8(string_desc_str)?;
        let method_desc_utf8 = cp.add_utf8(method_desc_str)?;
        let byte_array_desc_utf8 = cp.add_utf8(byte_array_desc_str)?;

        // Field: clazz (Class)
        let clazz_field = Field {
            access_flags: FieldAccessFlags::PRIVATE,
            name_index: cp.add_utf8("clazz")?,
            descriptor_index: class_desc_utf8,
            field_type: FieldType::parse(class_desc_str)?,
            attributes: vec![],
        };

        // Field: name (String)
        let name_field = Field {
            access_flags: FieldAccessFlags::PRIVATE,
            name_index: cp.add_utf8("name")?,
            descriptor_index: string_desc_utf8,
            field_type: FieldType::parse(string_desc_str)?,
            attributes: vec![],
        };

        // Field: type (Class)
        let type_field = Field {
            access_flags: FieldAccessFlags::PRIVATE,
            name_index: cp.add_utf8("type")?,
            descriptor_index: class_desc_utf8,
            field_type: FieldType::parse(class_desc_str)?,
            attributes: vec![],
        };

        // Field: accessor (Method)
        let accessor_field = Field {
            access_flags: FieldAccessFlags::PRIVATE,
            name_index: cp.add_utf8("accessor")?,
            descriptor_index: method_desc_utf8,
            field_type: FieldType::parse(method_desc_str)?,
            attributes: vec![],
        };

        // Field: signature (String)
        let signature_field = Field {
            access_flags: FieldAccessFlags::PRIVATE,
            name_index: cp.add_utf8("signature")?,
            descriptor_index: string_desc_utf8,
            field_type: FieldType::parse(string_desc_str)?,
            attributes: vec![],
        };

        // Field: annotations (byte[])
        let annotations_field = Field {
            access_flags: FieldAccessFlags::PRIVATE,
            name_index: cp.add_utf8("annotations")?,
            descriptor_index: byte_array_desc_utf8,
            field_type: FieldType::parse(byte_array_desc_str)?,
            attributes: vec![],
        };

        // Field: typeAnnotations (byte[])
        let type_annotations_field = Field {
            access_flags: FieldAccessFlags::PRIVATE,
            name_index: cp.add_utf8("typeAnnotations")?,
            descriptor_index: byte_array_desc_utf8,
            field_type: FieldType::parse(byte_array_desc_str)?,
            attributes: vec![],
        };

        // Simple no-arg constructor (just return)
        let code = vec![Instruction::Return];
        let code_attr = Attribute::Code {
            name_index: cp.add_utf8("Code")?,
            max_stack: 1,
            max_locals: 1,
            code,
            exception_table: vec![],
            attributes: vec![],
        };

        let init_method = Method {
            access_flags: MethodAccessFlags::PRIVATE,
            name_index: cp.add_utf8(CONSTRUCTOR_NAME)?,
            descriptor_index: cp.add_utf8("()V")?,
            attributes: vec![code_attr],
        };

        Ok(ClassFile {
            version: JAVA_17,
            constant_pool: cp,
            this_class: class_name_idx,
            super_class: super_class_idx,
            fields: vec![
                clazz_field,
                name_field,
                type_field,
                accessor_field,
                signature_field,
                annotations_field,
                type_annotations_field,
            ],
            methods: vec![init_method],
            ..Default::default()
        })
    }

    fn create_mock_record_class_file() -> Result<ClassFile<'static>> {
        let class_name = "MockRecord";
        let mut constant_pool = ConstantPool::new();
        let this_class_idx = constant_pool.add_class(class_name)?;
        let super_class_idx = constant_pool.add_class("java/lang/Record")?;

        let name_idx = constant_pool.add_utf8("id")?;
        let descriptor_idx = constant_pool.add_utf8("I")?;
        let name_second_idx = constant_pool.add_utf8("name")?;
        let descriptor_second_idx = constant_pool.add_utf8("Ljava/lang/String;")?;

        let record_attr = Attribute::Record {
            name_index: constant_pool.add_utf8("Record")?,
            records: vec![
                ristretto_classfile::attributes::Record {
                    name_index: name_idx,
                    descriptor_index: descriptor_idx,
                    attributes: vec![],
                },
                ristretto_classfile::attributes::Record {
                    name_index: name_second_idx,
                    descriptor_index: descriptor_second_idx,
                    attributes: vec![],
                },
            ],
        };

        Ok(ClassFile {
            version: JAVA_17,
            constant_pool,
            this_class: this_class_idx,
            super_class: super_class_idx,
            attributes: vec![record_attr],
            ..Default::default()
        })
    }

    #[tokio::test]
    async fn test_get_record_components_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let vm = thread.vm()?;
        let class_loader_lock = vm.class_loader();
        let class_loader = class_loader_lock.read().await;

        // 1. Define java.lang.reflect.RecordComponent class
        let class_file = create_record_component_class_file()?;
        let rc_class = Class::from(Some(Arc::downgrade(&class_loader)), class_file)?;
        class_loader.register(rc_class.clone()).await?;

        // 2. Construct MockRecord class
        let class_file = create_mock_record_class_file()?;
        let class = Class::from(Some(Arc::downgrade(&class_loader)), class_file)?;
        class_loader.register(class.clone()).await?;

        // Test getRecordComponents
        let class_object = class.to_object(&thread).await?;
        let parameters = Parameters::new(vec![class_object]);
        let result = get_record_components_0(thread.clone(), parameters).await?;

        let components = result.expect("components");
        let (_class, values) = components.as_class_vec_ref()?;

        assert_eq!(values.len(), 2);
        let [first_component, second_component] = &*values else {
            panic!("expected exactly two record components");
        };

        // Verify first component (id)
        let comp1 = first_component.as_object_ref()?;
        let name_val = comp1.value("name")?;
        assert_eq!(name_val.as_string()?, "id");
        let type_val = comp1.value("type")?;
        let type_object = type_val.as_object_ref()?;
        let type_name = type_object.value("name")?.as_string()?;
        assert_eq!(type_name, "int");

        // Verify second component (name)
        let comp2 = second_component.as_object_ref()?;
        assert_eq!(comp2.value("name")?.as_string()?, "name");
        let type_val2 = comp2.value("type")?;
        let type_obj2 = type_val2.as_object_ref()?;
        let type_name2 = type_obj2.value("name")?.as_string()?;
        assert_eq!(type_name2, "java.lang.String");

        Ok(())
    }

    #[tokio::test]
    async fn test_get_signers() -> Result<()> {
        let (_vm, thread) = crate::test::java21_thread().await?;
        let class = thread.class("java.lang.String").await?;
        let class_object = class.to_object(&thread).await?;
        let result = get_signers(thread, Parameters::new(vec![class_object])).await?;
        assert_eq!(result, Some(Value::Object(None)));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_simple_binary_name_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let object = thread
            .object(
                "java.util.HashMap$Node",
                "ILjava/lang/Object;Ljava/lang/Object;Ljava/util/HashMap$Node;",
                &[
                    Value::Int(0),
                    Value::Object(None),
                    Value::Object(None),
                    Value::Object(None),
                ],
            )
            .await?;
        let parameters = Parameters::new(vec![object]);
        let result = get_simple_binary_name_0(thread, parameters).await?;
        let result_object = result.expect("string").as_string()?;
        assert_eq!(result_object.as_str(), "Node");
        Ok(())
    }

    #[tokio::test]
    async fn test_get_simple_binary_name_0_non_inner_class_returns_none() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let object = "foo".to_object(&thread).await?;
        let parameters = Parameters::new(vec![object]);
        let result = get_simple_binary_name_0(thread, parameters).await?;
        assert_eq!(result, Some(Value::Object(None)));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_superclass() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let object = "foo".to_object(&thread).await?;
        let parameters = Parameters::new(vec![object]);
        let result = get_superclass(thread, parameters).await?.expect("result");
        let result_object = result.as_object_ref()?;
        let class_name = result_object.value("name")?.as_string()?;
        assert_eq!(class_name, "java.lang.Object");
        Ok(())
    }

    #[tokio::test]
    async fn test_get_superclass_primitive() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let class = thread.class("int").await?;
        let object = class.to_object(&thread).await?;
        let parameters = Parameters::new(vec![object]);
        let result = get_superclass(thread, parameters).await?;
        assert_eq!(Some(Value::Object(None)), result);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_superclass_void() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let class = thread.class("void").await?;
        let object = class.to_object(&thread).await?;
        let parameters = Parameters::new(vec![object]);
        let result = get_superclass(thread, parameters).await?;
        assert_eq!(Some(Value::Object(None)), result);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_superclass_interface() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let class = thread.class("java.io.Serializable").await?;
        let object = class.to_object(&thread).await?;
        let parameters = Parameters::new(vec![object]);
        let result = get_superclass(thread, parameters).await?;
        assert_eq!(Some(Value::Object(None)), result);
        Ok(())
    }

    #[tokio::test]
    async fn test_init_class_name() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let object = "foo".to_object(&thread).await?;
        let parameters = Parameters::new(vec![object]);
        let result = init_class_name(thread, parameters).await?.expect("result");
        let result_object = result.as_string()?;
        assert_eq!(result_object, "java.lang.String");
        Ok(())
    }

    #[tokio::test]
    async fn test_is_array() -> Result<()> {
        let (_vm, thread) = crate::test::java21_thread().await?;
        let class = thread.class("[I").await?;
        let object = class.to_object(&thread).await?;
        let parameters = Parameters::new(vec![object]);
        let result = is_array(thread, parameters).await?;
        assert_eq!(result, Some(Value::from(true)));
        Ok(())
    }

    #[tokio::test]
    async fn test_is_array_false() -> Result<()> {
        let (_vm, thread) = crate::test::java21_thread().await?;
        let class = thread.class("int").await?;
        let object = class.to_object(&thread).await?;
        let parameters = Parameters::new(vec![object]);
        let result = is_array(thread, parameters).await?;
        assert_eq!(result, Some(Value::from(false)));
        Ok(())
    }

    #[tokio::test]
    async fn test_is_assignable_from() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let object = thread
            .object("java.lang.Object", "", &[] as &[Value])
            .await?;
        let string_object = "foo".to_object(&thread).await?;
        let parameters = Parameters::new(vec![object, string_object]);
        let result = is_assignable_from(thread, parameters).await?;
        assert_eq!(result, Some(Value::from(true)));
        Ok(())
    }

    #[tokio::test]
    async fn test_is_assignable_from_false() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let object = thread
            .object("java.lang.Object", "", &[] as &[Value])
            .await?;
        let string_object = "foo".to_object(&thread).await?;
        let parameters = Parameters::new(vec![string_object, object]);
        let result = is_assignable_from(thread, parameters).await?;
        assert_eq!(result, Some(Value::from(false)));
        Ok(())
    }

    #[tokio::test]
    async fn test_is_assignable_from_npe() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let object = thread
            .object("java.lang.Object", "", &[] as &[Value])
            .await?;
        let null_object = Value::Object(None);
        let parameters = Parameters::new(vec![object, null_object]);
        let result = is_assignable_from(thread, parameters).await;
        assert!(matches!(
            result,
            Err(JavaError(NullPointerException(Some(_))))
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_is_hidden() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let class = thread.class("java.lang.Object").await?;
        let object = class.to_object(&thread).await?;
        let parameters = Parameters::new(vec![object]);
        let result = is_hidden(thread, parameters).await?;
        assert_eq!(result, Some(Value::from(false)));
        Ok(())
    }

    #[tokio::test]
    async fn test_is_instance() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let object = thread
            .object("java.lang.Object", "", &[] as &[Value])
            .await?;
        let string_object = "foo".to_object(&thread).await?;
        let parameters = Parameters::new(vec![object, string_object]);
        let result = is_instance(thread, parameters).await?;
        assert_eq!(result, Some(Value::from(true)));
        Ok(())
    }

    #[tokio::test]
    async fn test_is_instance_false() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let object = thread
            .object("java.lang.Object", "", &[] as &[Value])
            .await?;
        let null_object = Value::Object(None);
        let parameters = Parameters::new(vec![object, null_object]);
        let result = is_instance(thread, parameters).await?;
        assert_eq!(result, Some(Value::from(false)));
        Ok(())
    }

    #[tokio::test]
    async fn test_is_interface() -> Result<()> {
        let (_vm, thread) = crate::test::java21_thread().await?;
        let class = thread.class("java.lang.Cloneable").await?;
        let object = class.to_object(&thread).await?;
        let parameters = Parameters::new(vec![object]);
        let result = is_interface(thread, parameters).await?;
        assert_eq!(result, Some(Value::from(true)));
        Ok(())
    }

    #[tokio::test]
    async fn test_is_interface_false() -> Result<()> {
        let (_vm, thread) = crate::test::java21_thread().await?;
        let class = thread.class("java.lang.Integer").await?;
        let object = class.to_object(&thread).await?;
        let parameters = Parameters::new(vec![object]);
        let result = is_interface(thread, parameters).await?;
        assert_eq!(result, Some(Value::from(false)));
        Ok(())
    }

    #[tokio::test]
    async fn test_is_primitive() -> Result<()> {
        let (_vm, thread) = crate::test::java21_thread().await?;
        let class = thread.class("int").await?;
        let object = class.to_object(&thread).await?;
        let parameters = Parameters::new(vec![object]);
        let result = is_primitive(thread, parameters).await?;
        assert_eq!(result, Some(Value::from(true)));
        Ok(())
    }

    #[tokio::test]
    async fn test_is_primitive_false() -> Result<()> {
        let (_vm, thread) = crate::test::java21_thread().await?;
        let class = thread.class("java.lang.Integer").await?;
        let object = class.to_object(&thread).await?;
        let parameters = Parameters::new(vec![object]);
        let result = is_primitive(thread, parameters).await?;
        assert_eq!(result, Some(Value::from(false)));
        Ok(())
    }

    #[tokio::test]
    async fn test_is_record_0_false() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let class = thread.class("java.lang.Integer").await?;
        let object = class.to_object(&thread).await?;
        let parameters = Parameters::new(vec![object]);
        let result = is_record_0(thread, parameters).await?;
        assert_eq!(result, Some(Value::from(false)));
        Ok(())
    }

    #[tokio::test]
    async fn test_is_hidden_false() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let class = thread.class("java.lang.String").await?;
        let object = class.to_object(&thread).await?;
        let parameters = Parameters::new(vec![object]);
        let result = is_hidden(thread, parameters).await?;
        assert_eq!(result, Some(Value::from(false)));
        Ok(())
    }

    #[tokio::test]
    async fn test_is_hidden_true() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;

        // Load a class file and create a hidden class from it (ArrayList has no sealed supertypes)
        let class = thread.class("java.util.ArrayList").await?;
        let class_file = class.class_file().clone();

        // Create a hidden class
        let vm = thread.vm()?;
        let suffix = vm.next_hidden_class_suffix()?;
        let hidden_class = Class::from_hidden(None, class_file, suffix)?;

        // Register the hidden class so it can be found
        thread.register_class(hidden_class.clone()).await?;

        // Get the class object for the hidden class
        let object = hidden_class.to_object(&thread).await?;

        let parameters = Parameters::new(vec![object]);
        let result = is_hidden(thread, parameters).await?;
        assert_eq!(result, Some(Value::from(true)));
        Ok(())
    }

    #[tokio::test]
    async fn test_register_natives() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = register_natives(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_set_signers() -> Result<()> {
        let (vm, thread) = crate::test::java21_thread().await?;
        let class = thread.class("java.lang.Integer").await?;
        let class_object = class.to_object(&thread).await?;
        let object_array_class = thread.class("[Ljava/lang/Object;").await?;
        let signer = "test-signer".to_object(&thread).await?;
        let signers = Value::new_object(
            vm.garbage_collector(),
            Reference::try_from((object_array_class, vec![signer]))?,
        );
        let result = set_signers(
            thread.clone(),
            Parameters::new(vec![class_object.clone(), signers.clone()]),
        )
        .await?;
        assert_eq!(result, None);

        let retrieved = get_signers(thread.clone(), Parameters::new(vec![class_object.clone()]))
            .await?
            .expect("signers");
        assert_eq!(retrieved, signers);

        // Clearing signers with null resets getSigners to null.
        set_signers(
            thread.clone(),
            Parameters::new(vec![class_object.clone(), Value::Object(None)]),
        )
        .await?;
        let cleared = get_signers(thread, Parameters::new(vec![class_object])).await?;
        assert_eq!(cleared, Some(Value::Object(None)));
        Ok(())
    }
}
