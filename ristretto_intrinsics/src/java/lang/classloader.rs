use crate::bounds;
use crate::java::lang::class::{get_class, get_class_no_init};
use ristretto_classfile::VersionSpecification::{Any, GreaterThan, LessThanOrEqual};
use ristretto_classfile::{ClassFile, JAVA_8, JAVA_11, JAVA_PREVIEW_MINOR_VERSION, JavaStr};
use ristretto_classloader::{
    BorrowedReturn, BorrowedValue, Class, ClassLoader, GcObject, Object, Reference, Value,
};
use ristretto_macros::intrinsic_method;
use ristretto_types::Assignable;
use ristretto_types::JavaError::{
    ClassCircularityError, ClassFormatError, IndexOutOfBoundsException, LinkageError,
    NoClassDefFoundError, UnsupportedClassVersionError, VerifyError,
};
use ristretto_types::JavaObject;
use ristretto_types::ModuleAccess;
use ristretto_types::Thread;
use ristretto_types::VM;
use ristretto_types::{ClassRegistry, Parameters, Result};
use std::sync::{Arc, Weak};
use zerocopy::transmute_ref;

/// Map a `ClassFile` parse or format-check error to the JVMS-mandated Java error class.
fn map_class_file_parse_error(error: &ristretto_classfile::Error) -> ristretto_types::Error {
    match error {
        ristretto_classfile::Error::InvalidVersion { .. }
        | ristretto_classfile::Error::VerificationError(
            ristretto_classfile::verifiers::VerifyError::UnsupportedClassVersionError(_),
        ) => UnsupportedClassVersionError(error.to_string()).into(),
        ristretto_classfile::Error::InvalidArrayTypeCode(_)
        | ristretto_classfile::Error::InvalidInstruction(170 | 171 | 185 | 186) => {
            VerifyError(error.to_string()).into()
        }
        _ => ClassFormatError(error.to_string()).into(),
    }
}

/// Validate a class file's major and preview minor version against the running JVM release.
fn validate_class_file_version<V: VM>(vm: &V, class_file: &ClassFile<'_>) -> Result<()> {
    let vm_major = vm.java_class_file_version().major();
    let cf_major = class_file.version.major();
    let cf_minor = class_file.version.minor();
    if cf_major > vm_major {
        return Err(UnsupportedClassVersionError(format!(
            "class file version {cf_major}.{cf_minor} is not supported by this JVM (max {vm_major}.0)"
        ))
        .into());
    }
    if cf_minor == JAVA_PREVIEW_MINOR_VERSION {
        if !vm.preview_features() {
            return Err(UnsupportedClassVersionError(format!(
                "preview features are not enabled for class file version {cf_major}.{cf_minor}"
            ))
            .into());
        }
        if cf_major != vm_major {
            return Err(UnsupportedClassVersionError(format!(
                "preview class file version {cf_major}.{cf_minor} does not match JVM version {vm_major}"
            ))
            .into());
        }
    }
    Ok(())
}

/// Class-definition flag from `OpenJDK`'s `MethodHandleNatives.Constants`.
const NESTMATE_CLASS: i32 = 0x0000_0001;
const HIDDEN_CLASS: i32 = 0x0000_0002;
const STRONG_LOADER_LINK: i32 = 0x0000_0004;

/// Set the defining class loader and module on a class mirror created by defineClass.
///
/// Preserve the registered named module for a package owned by this loader. Other
/// packages use the loader's unnamed module.
pub(crate) fn set_defining_class_loader(class: &Value, class_loader: &Value) -> Result<()> {
    if class_loader.is_null() {
        return Ok(());
    }

    // Read the unnamed module from the classLoader before mutating the class mirror.
    // If the field doesn't exist (e.g. pre-Java 9), treat as no module.
    let unnamed_module = {
        let cl_obj = class_loader.as_object_ref()?;
        match cl_obj.value("unnamedModule") {
            Ok(module) => module,
            Err(ristretto_classloader::Error::FieldNotFound { .. }) => Value::Object(None),
            Err(e) => return Err(e.into()),
        }
    };

    let mut class_object = class.as_object_mut()?;
    class_object.set_value("classLoader", class_loader.clone())?;

    if !unnamed_module.is_null() {
        let existing = class_object.value("module")?;
        let owns_module = existing.as_object_ref().is_ok_and(|module| {
            matches!((module.value("loader"), class_loader),
                (Ok(Value::Object(Some(owner))), Value::Object(Some(loader))) if owner.ptr_eq(loader))
        });
        if !owns_module {
            class_object.set_value_unchecked("module", unnamed_module)?;
        }
    }
    Ok(())
}

/// Recover or create the defining loader's native metadata.
pub(crate) async fn defining_class_loader<T: Thread + 'static>(
    thread: &Arc<T>,
    java_loader: &Value,
) -> Result<Option<Weak<ClassLoader>>> {
    let loader = ClassRegistry::loader(&**thread, java_loader).await?;
    Ok(Some(Arc::downgrade(&loader)))
}

/// Resolve a direct superclass or superinterface during JVMS §5.3.5 derivation,
/// mapping missing-class errors to `NoClassDefFoundError`.
async fn resolve_derivation_class<T: Thread + 'static>(
    thread: &Arc<T>,
    defining_class: &Arc<Class>,
    name: &JavaStr,
) -> Result<Arc<Class>> {
    if defining_class.java_name() == name {
        return Err(ClassCircularityError(defining_class.name().to_string()).into());
    }
    match thread.load_referenced_class(defining_class, name).await {
        Ok(class) => Ok(class),
        Err(
            ristretto_types::Error::ClassLoaderError(ristretto_classloader::Error::ClassNotFound(
                message,
            ))
            | ristretto_types::Error::JavaError(ristretto_types::JavaError::ClassNotFoundException(
                message,
            )),
        ) => Err(NoClassDefFoundError(message).into()),
        Err(ristretto_types::Error::Throwable(cause)) => {
            let cause_class = cause.as_object_ref()?.class().clone();
            let cnfe = thread.class("java/lang/ClassNotFoundException").await?;
            if cnfe.is_assignable_from(&**thread, &cause_class).await? {
                let error = thread
                    .object(
                        "java/lang/NoClassDefFoundError",
                        "Ljava/lang/String;",
                        &[name.to_object(&**thread).await?],
                    )
                    .await?;
                let error = thread
                    .try_invoke(
                        "java/lang/Throwable",
                        "initCause(Ljava/lang/Throwable;)Ljava/lang/Throwable;",
                        &[error, cause],
                    )
                    .await?;
                return Err(ristretto_types::Error::Throwable(error));
            }
            Err(ristretto_types::Error::Throwable(cause))
        }
        Err(error) => Err(error),
    }
}

fn class_byte_range(offset: i32, length: i32, size: i32) -> Result<std::ops::Range<usize>> {
    let Some(end) = offset
        .checked_add(length)
        .filter(|&end| offset >= 0 && length >= 0 && end <= size)
    else {
        return Err(IndexOutOfBoundsException {
            index: offset,
            size,
        }
        .into());
    };
    Ok(usize::try_from(offset)?..usize::try_from(end)?)
}

/// Defines a class from raw classfile bytes through the full JVMS §5.3.5 derivation, validation,
/// and loader-registration pipeline (used by JNI `DefineClass`).
///
/// # Errors
/// Returns standard JVM linkage/format/version/circularity errors if class definition fails.
pub async fn define_class_from_bytes<T: Thread + 'static>(
    thread: &Arc<T>,
    expected_name: Option<String>,
    class_loader: &Value,
    bytes: &[u8],
) -> Result<Value> {
    // JNI `DefineClass` requires internal `/`-separated names; HotSpot rejects dotted binary names
    // with `NoClassDefFoundError`.
    if let Some(name) = &expected_name
        && name.contains('.')
    {
        return Err(NoClassDefFoundError(format!("IllegalName: {name}")).into());
    }
    let length = i32::try_from(bytes.len())
        .map_err(|_| ClassFormatError("Class buffer exceeds i32::MAX bytes".to_string()))?;
    let defining_loader = defining_class_loader(thread, class_loader).await?;
    let class_mirror = class_object_from_bytes(
        thread,
        expected_name,
        None,
        bytes,
        0,
        length,
        defining_loader,
        Value::Object(None),
        false,
    )
    .await?;
    set_defining_class_loader(&class_mirror, class_loader)?;
    Ok(class_mirror)
}

/// Create a `java.lang.Class` object from a byte array.
/// This method is used by the `defineClass0`, `defineClass1`, and `defineClass2` native methods.
/// The `defineClass0` method is used by Java 8 and earlier versions.
#[expect(
    clippy::too_many_arguments,
    reason = "wrapper forwarding JVMS §5.3.5 class-definition parameters"
)]
pub(crate) async fn class_object_from_bytes<T: Thread + 'static>(
    thread: &Arc<T>,
    expected_name: Option<String>,
    source_file: Option<GcObject>,
    bytes: &[u8],
    offset: i32,
    length: i32,
    defining_class_loader: Option<Weak<ClassLoader>>,
    protection_domain: Value,
    is_hidden: bool,
) -> Result<Value> {
    class_object_from_bytes_with_options(
        thread,
        expected_name,
        source_file,
        bytes,
        offset,
        length,
        defining_class_loader,
        protection_domain,
        is_hidden,
        false,
    )
    .await
}

#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "class definition validates bounds, runs instrumentation transformers, checks format/duplicates, and links hierarchy in one cohesive JVMS §5.3.5 flow"
)]
async fn class_object_from_bytes_with_options<T: Thread + 'static>(
    thread: &Arc<T>,
    expected_name: Option<String>,
    source_file: Option<GcObject>,
    bytes: &[u8],
    offset: i32,
    length: i32,
    defining_class_loader: Option<Weak<ClassLoader>>,
    protection_domain: Value,
    is_hidden: bool,
    strong_loader_link: bool,
) -> Result<Value> {
    let range = class_byte_range(offset, length, i32::try_from(bytes.len())?)?;
    let bytes = bounds::range(bytes, range, "ClassLoader.defineClass bytes")?;
    let vm = thread.vm()?;
    let upgraded_loader = defining_class_loader.as_ref().and_then(Weak::upgrade);
    let mut retransform_base_bytes: Option<Vec<u8>> = None;
    let transformed_owned: Vec<u8>;
    let effective_bytes: &[u8] = if !is_hidden
        && ristretto_types::InstrumentationManager::try_for_vm(&*vm)
            .is_some_and(|mgr| mgr.has_active_transformers())
    {
        let class_name_for_transform = if let Some(expected) = &expected_name {
            expected.replace('.', "/")
        } else {
            let parsed =
                ClassFile::from_bytes(bytes).map_err(|error| map_class_file_parse_error(&error))?;
            parsed
                .class_name()
                .map_err(|error| ClassFormatError(error.to_string()))?
                .to_str_lossy()
                .into_owned()
        };
        let loader_obj = match &upgraded_loader {
            Some(loader) => loader.object().await.unwrap_or_else(Value::null),
            None => Value::Object(None),
        };
        let module_obj = if *vm.java_class_file_version() >= ristretto_classfile::JAVA_9 {
            if loader_obj.is_null() {
                let pkg = ClassLoader::package_from_class_name(&class_name_for_transform);
                vm.module_system()
                    .get_module_for_package(pkg)
                    .or_else(|| vm.module_system().boot_unnamed_module())
                    .unwrap_or_else(Value::null)
            } else if let Ok(obj) = loader_obj.as_object_ref() {
                obj.value("unnamedModule").unwrap_or_else(|_| Value::null())
            } else {
                Value::Object(None)
            }
        } else {
            Value::Object(None)
        };
        let (final_bytes, base_bytes) = thread
            .transform_class_file_bytes(ristretto_types::ClassTransformRequest {
                class_loader: &loader_obj,
                module: &module_obj,
                class_name: &class_name_for_transform,
                class_being_redefined: &Value::Object(None),
                protection_domain: &protection_domain,
                classfile_buffer: bytes.to_vec(),
                is_retransform: false,
            })
            .await?;
        retransform_base_bytes = Some(base_bytes);
        transformed_owned = final_bytes;
        &transformed_owned
    } else {
        bytes
    };

    let mut class_file = match ClassFile::from_bytes(effective_bytes) {
        Ok(class_file) => class_file,
        Err(error) => return Err(map_class_file_parse_error(&error)),
    };

    // JVMS §4.1 / §5.3.5: validate major version and preview minor version against this JVM.
    validate_class_file_version(&*vm, &class_file)?;

    // JVMS §4.8: validate structural class-file format before comparing names so malformed
    // internal names (e.g., dotted binary names) report ClassFormatError.
    if let Err(error) = class_file.verify_format() {
        return Err(map_class_file_parse_error(&error));
    }

    // JVMS §5.3.5 step 1: validate the class file's internal binary name against the
    // requested name before registration.
    let actual_name = class_file
        .class_name()
        .map_err(|error| ClassFormatError(error.to_string()))?;
    let actual_name_str = actual_name.to_str_lossy().into_owned();
    if !is_hidden && let Some(expected) = expected_name {
        let expected_internal = expected.replace('.', "/");
        if expected_internal != actual_name_str {
            return Err(NoClassDefFoundError(format!(
                "{actual_name_str} (wrong name: {expected_internal})"
            ))
            .into());
        }
    }

    // JVMS §5.3.5 step 2: reject duplicate definitions in the same defining loader.
    if !is_hidden
        && let Some(loader) = &upgraded_loader
        && loader.find_loaded_local(actual_name).await.is_some()
    {
        return Err(LinkageError(format!(
            "loader attempted duplicate class definition for {actual_name_str}"
        ))
        .into());
    }

    if let Some(source_file) = source_file {
        let _source_file = source_file.as_reference()?.as_string()?;
        // TODO: implement setting the source file
    }

    // Only an explicit hidden-class flag makes a definition hidden.
    //
    // Guessing from the class name (`$$` was previously treated as a hidden-class marker) breaks ordinary generated classes: Spring CGLIB names its enhanced configuration classes `X$$SpringCGLIB$$0`, and such a class must remain findable by name via `Class.forName`.

    let jfr_is_event_subclass = if class_file.super_class != 0
        && let Ok(super_name) = class_file
            .constant_pool
            .try_get_class(class_file.super_class)
    {
        let super_str = super_name.to_str_lossy();
        if ristretto_classloader::jfr::is_jfr_event_base(&super_str) {
            true
        } else if ristretto_classloader::jfr::is_definitely_not_jfr_event_superclass(&super_str) {
            false
        } else if let Some(loader) = &upgraded_loader {
            loader.is_jfr_event_superclass(&super_str).await
        } else {
            let vm_loader = vm.class_loader().read().await.clone();
            vm_loader.is_jfr_event_superclass(&super_str).await
        }
    } else {
        false
    };
    let jfr_prep = if jfr_is_event_subclass
        || ristretto_classloader::jfr::is_jfr_event_base(&actual_name_str)
    {
        ristretto_classloader::jfr::prepare_jfr_class_file(
            &mut class_file,
            vm.java_class_file_version().major(),
            jfr_is_event_subclass,
        )?
    } else {
        ristretto_classloader::jfr::JfrPreparation::default()
    };

    let hidden_suffix = if is_hidden {
        Some(vm.next_hidden_class_suffix()?)
    } else {
        None
    };
    let build_class = |cf: ClassFile<'static>,
                       prep: &ristretto_classloader::jfr::JfrPreparation,
                       base_bytes: Option<&[u8]>|
     -> Result<Arc<Class>> {
        let class = if let Some(suffix) = hidden_suffix {
            Class::from_hidden_with_options(
                defining_class_loader.clone(),
                cf,
                suffix,
                strong_loader_link,
            )?
        } else {
            let class = Class::from(defining_class_loader.clone(), cf)?;
            if let Some(base) = base_bytes {
                class.set_retransform_base_bytes(Some(Arc::from(base)));
            }
            class
        };
        class.apply_jfr_preparation(prep);
        Ok(class)
    };
    let mut class = build_class(class_file, &jfr_prep, retransform_base_bytes.as_deref())?;

    // JVMS §5.3.5 steps 3-4: derive direct superclass and superinterfaces while detecting
    // cycles and hierarchy/final-override violations before recording the definition.
    let loader_id = upgraded_loader
        .as_ref()
        .map_or(0, |loader| Arc::as_ptr(loader) as usize);
    let registry = ClassRegistry::for_vm(&*vm)?;
    let derivation_guard =
        registry.begin_derivation(thread.logical_thread_id(), loader_id, class.name())?;

    let super_class_index = class.class_file().super_class;
    if super_class_index != 0 {
        let super_class_name = class.constant_pool().try_get_class(super_class_index)?;
        let super_class = resolve_derivation_class(thread, &class, super_class_name).await?;
        // Custom Java class loaders can load indirect `jdk.jfr.Event` superclasses only during
        // derivation (when the Rust loader has no class path entries to peek beforehand). Run
        // Stage 1 JFR preparation now before linking, registration, or mirror creation.
        if super_class.is_jfr_event_hierarchy() && !class.is_jfr_event_hierarchy() {
            let mut prepared_cf = class.class_file().clone();
            let late_prep = ristretto_classloader::jfr::prepare_jfr_class_file(
                &mut prepared_cf,
                vm.java_class_file_version().major(),
                true,
            )?;
            class = build_class(prepared_cf, &late_prep, retransform_base_bytes.as_deref())?;
        }
        class.set_parent(Some(super_class))?;
    } else if class.name() != "java/lang/Object" {
        return Err(ClassFormatError(format!("Class {} has no superclass", class.name())).into());
    }

    let interface_indices: Vec<u16> = class.class_file().interfaces.clone();
    if !interface_indices.is_empty() {
        let mut interfaces = Vec::with_capacity(interface_indices.len());
        for interface_index in interface_indices {
            let interface_name = class.constant_pool().try_get_class(interface_index)?;
            let interface_class = resolve_derivation_class(thread, &class, interface_name).await?;
            interfaces.push(interface_class);
        }
        class.set_interfaces(interfaces)?;
    }

    class.validate_hierarchy()?;
    drop(derivation_guard);

    if !protection_domain.is_null() {
        class.set_protection_domain(Some(protection_domain.clone()))?;
    }

    // Enforce `ClassLoader.checkPackageAccess(Class, ProtectionDomain)` for cross-loader
    // supertypes when a SecurityManager is installed (matching HotSpot's
    // `SystemDictionary::validate_protection_domain`).
    if !is_hidden
        && !protection_domain.is_null()
        && let Some(loader) = &upgraded_loader
        && loader.loader_type() != Some(ristretto_classloader::ClassLoaderType::Bootstrap)
        && let Some(loader_obj) = loader.object().await
        && !loader_obj.is_null()
    {
        let root = vm.class_loader().read().await.clone();
        let has_sm = if let Ok(sys_name) = JavaStr::try_from_str("java/lang/System")
            && let Some(sys_class) = root.find_loaded(sys_name).await
        {
            sys_class
                .static_value("security")
                .is_ok_and(|value| !value.is_null())
        } else {
            false
        };
        if has_sm
            && let Ok(cl_class) = thread.class("java/lang/ClassLoader").await
            && let Some(check_method) = cl_class.method(
                "checkPackageAccess",
                "(Ljava/lang/Class;Ljava/security/ProtectionDomain;)V",
            )
        {
            let mut supertypes = Vec::new();
            if let Some(parent) = class.parent()? {
                supertypes.push(parent);
            }
            supertypes.extend(class.interfaces()?);
            for supertype in supertypes {
                let same_loader = match supertype.class_loader()? {
                    Some(super_loader) => Arc::ptr_eq(loader, &super_loader),
                    None => false,
                };
                if same_loader || supertype.name() == "java/lang/Object" {
                    continue;
                }
                if !supertype.name().contains('/') {
                    continue;
                }
                let super_mirror = supertype.to_object(thread).await?;
                let _ = thread
                    .execute(
                        &cl_class,
                        &check_method,
                        &[loader_obj.clone(), super_mirror, protection_domain.clone()],
                    )
                    .await?;
            }
        }
    }

    // Register the class with the VM so it can be found later.
    thread.register_class(class.clone()).await?;

    let class = class.to_object(thread).await?;
    Ok(class)
}

#[intrinsic_method(
    "java/lang/ClassLoader.defineClass0(Ljava/lang/String;[BIILjava/security/ProtectionDomain;)Ljava/lang/Class;",
    LessThanOrEqual(JAVA_8)
)]
pub async fn define_class_0_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let protection_domain = parameters.pop()?;
    let length = parameters.pop_int()?;
    let offset = parameters.pop_int()?;
    let bytes = parameters.pop()?;
    let bytes = {
        let bytes = bytes.as_byte_vec_ref()?;
        let bytes: &[u8] = transmute_ref!(&*bytes);
        bytes.to_vec()
    };
    let expected_class_name = parameters
        .pop_reference()?
        .map(|name| name.as_reference()?.as_string())
        .transpose()?;
    let class_loader = parameters.pop()?;
    let defining_loader = defining_class_loader(&thread, &class_loader).await?;
    let class = class_object_from_bytes(
        &thread,
        expected_class_name,
        None,
        &bytes,
        offset,
        length,
        defining_loader,
        protection_domain,
        false,
    )
    .await?;
    set_defining_class_loader(&class, &class_loader)?;
    Ok(Some(class))
}

#[intrinsic_method(
    "java/lang/ClassLoader.defineClass1(Ljava/lang/String;[BIILjava/security/ProtectionDomain;Ljava/lang/String;)Ljava/lang/Class;",
    LessThanOrEqual(JAVA_8)
)]
pub async fn define_class_1_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let source_file = parameters.pop_reference()?;
    let protection_domain = parameters.pop()?;
    let length = parameters.pop_int()?;
    let offset = parameters.pop_int()?;
    let bytes = parameters.pop()?;
    let bytes = {
        let bytes = bytes.as_byte_vec_ref()?;
        let bytes: &[u8] = transmute_ref!(&*bytes);
        bytes.to_vec()
    };
    let expected_class_name = parameters
        .pop_reference()?
        .map(|name| name.as_reference()?.as_string())
        .transpose()?;
    let class_loader = parameters.pop()?;
    let defining_loader = defining_class_loader(&thread, &class_loader).await?;
    let class = class_object_from_bytes(
        &thread,
        expected_class_name,
        source_file,
        &bytes,
        offset,
        length,
        defining_loader,
        protection_domain,
        false,
    )
    .await?;
    set_defining_class_loader(&class, &class_loader)?;
    Ok(Some(class))
}

#[intrinsic_method(
    "java/lang/ClassLoader.defineClass2(Ljava/lang/String;Ljava/nio/ByteBuffer;IILjava/security/ProtectionDomain;Ljava/lang/String;)Ljava/lang/Class;",
    LessThanOrEqual(JAVA_8)
)]
pub async fn define_class_2_0<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    // Java 8 takes the loader as its receiver. Later JDKs pass it as the first argument.
    define_class_2_1(thread, parameters).await
}

#[intrinsic_method(
    "java/lang/ClassLoader.defineClass0(Ljava/lang/ClassLoader;Ljava/lang/Class;Ljava/lang/String;[BIILjava/security/ProtectionDomain;ZILjava/lang/Object;)Ljava/lang/Class;",
    GreaterThan(JAVA_11)
)]
pub async fn define_class_0_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let class_data = parameters.pop()?;
    let flags = parameters.pop_int()?;
    let initialize = parameters.pop_bool()?;
    let protection_domain = parameters.pop()?;
    let length = parameters.pop_int()?;
    let offset = parameters.pop_int()?;
    let bytes = parameters.pop()?;
    let bytes = {
        let bytes = bytes.as_byte_vec_ref()?;
        let bytes: &[u8] = transmute_ref!(&*bytes);
        bytes.to_vec()
    };
    let name_value = parameters.pop()?;
    let expected_name = if name_value.is_null() {
        None
    } else {
        Some(name_value.as_string()?)
    };
    let lookup = parameters.pop()?;
    let lookup_class = get_class(&thread, &lookup).await?;
    let effective_protection_domain = if protection_domain.is_null() {
        crate::java::lang::class::resolve_protection_domain_for_class(&thread, &lookup_class)
            .await?
    } else {
        protection_domain
    };
    // Runtime package identity includes the defining loader in the Rust class metadata.
    let defining_class_loader = lookup_class.class_loader()?.as_ref().map(Arc::downgrade);
    let is_hidden = flags & HIDDEN_CLASS != 0;
    let strong_loader_link = flags & STRONG_LOADER_LINK != 0;
    let class = class_object_from_bytes_with_options(
        &thread,
        if is_hidden { None } else { expected_name },
        None,
        &bytes,
        offset,
        length,
        defining_class_loader,
        effective_protection_domain,
        is_hidden,
        strong_loader_link,
    )
    .await?;
    // JVMS 5.3.5 and MethodHandles.Lookup#defineHiddenClass require a generated
    // hidden class to live in the lookup class's runtime package and module. The
    // class bytes alone do not carry module membership, so inherit it explicitly.
    // Do not initialize the generated class until classData has been installed;
    // LambdaForm hidden classes read it from their class initializer.
    let defined_class = get_class_no_init(&*thread, &class).await?;
    defined_class.set_module_name(lookup_class.module_name()?)?;
    if defined_class.is_hidden() && flags & NESTMATE_CLASS != 0 {
        let host = ristretto_types::method_resolution::nest_host(&*thread, &lookup_class).await?;
        defined_class.set_dynamic_nest_host(host)?;
    }
    let class_loader = parameters.pop()?;
    set_defining_class_loader(&class, &class_loader)?;
    // Preserve the lookup class's Java Module object on the defined class mirror (e.g. for
    // hidden classes in named boot-layer modules loaded by a built-in class loader).
    if let Ok(lookup_module) = lookup.as_object_ref().and_then(|o| o.value("module"))
        && !lookup_module.is_null()
    {
        let mut class_object = class.as_object_mut()?;
        class_object.set_value_unchecked("module", lookup_module)?;
    }
    // Set classData for hidden classes; this is used by StringConcatFactory and others
    if !class_data.is_null() {
        let mut class_object = class.as_object_mut()?;
        class_object.set_value("classData", class_data)?;
    }
    if is_hidden
        && let Ok(vm) = thread.vm()
        && crate::jdk::internal::misc::cds::CdsState::for_vm(&*vm)
            .is_ok_and(|cds| cds.is_dumping_archive())
        && let Ok(range) = class_byte_range(offset, length, i32::try_from(bytes.len())?)
        && let Some(raw_slice) = bytes.get(range)
        && let Ok(archive) =
            crate::java::lang::invoke::lambdaproxyclassarchive::LambdaProxyArchive::for_vm(&*vm)
    {
        archive.stage_hidden_class_bytes(&defined_class, raw_slice.to_vec());
    }
    if initialize {
        thread.resolve_class(&defined_class, true).await?;
    }
    Ok(Some(class))
}

/// Defines a hidden nestmate class from pre-validated bytecode bytes using `lookup_class` as the
/// nestmate host, inheriting its defining class loader, runtime package, module, and
/// `ProtectionDomain` (used by `LambdaProxyClassArchive.findFromArchive`).
pub(crate) async fn define_hidden_nestmate_class<T: Thread + 'static>(
    thread: &Arc<T>,
    lookup_mirror: &Value,
    lookup_class: &Arc<Class>,
    bytes: &[u8],
    strong_loader_link: bool,
    initialize: bool,
) -> Result<Value> {
    let effective_protection_domain =
        crate::java::lang::class::resolve_protection_domain_for_class(thread, lookup_class).await?;
    let defining_class_loader = lookup_class.class_loader()?.as_ref().map(Arc::downgrade);
    let length = i32::try_from(bytes.len())?;
    let class = class_object_from_bytes_with_options(
        thread,
        None,
        None,
        bytes,
        0,
        length,
        defining_class_loader,
        effective_protection_domain,
        true,
        strong_loader_link,
    )
    .await?;
    let defined_class = get_class_no_init(&**thread, &class).await?;
    defined_class.set_module_name(lookup_class.module_name()?)?;
    let host = ristretto_types::method_resolution::nest_host(&**thread, lookup_class).await?;
    defined_class.set_dynamic_nest_host(host)?;

    let class_loader = lookup_mirror
        .as_object_ref()
        .ok()
        .and_then(|o| o.value("classLoader").ok())
        .unwrap_or_else(Value::null);
    set_defining_class_loader(&class, &class_loader)?;
    if let Ok(lookup_module) = lookup_mirror
        .as_object_ref()
        .and_then(|o| o.value("module"))
        && !lookup_module.is_null()
    {
        let mut class_object = class.as_object_mut()?;
        class_object.set_value_unchecked("module", lookup_module)?;
    }
    if initialize {
        thread.resolve_class(&defined_class, true).await?;
    }
    Ok(class)
}

#[intrinsic_method(
    "java/lang/ClassLoader.defineClass1(Ljava/lang/ClassLoader;Ljava/lang/String;[BIILjava/security/ProtectionDomain;Ljava/lang/String;)Ljava/lang/Class;",
    GreaterThan(JAVA_8)
)]
pub async fn define_class_1_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let source_file = parameters.pop_reference()?;
    let protection_domain = parameters.pop()?;
    let length = parameters.pop_int()?;
    let offset = parameters.pop_int()?;
    let bytes = parameters.pop()?;
    let bytes = {
        let bytes = bytes.as_byte_vec_ref()?;
        let bytes: &[u8] = transmute_ref!(&*bytes);
        bytes.to_vec()
    };
    let name_value = parameters.pop()?;
    let expected_name = if name_value.is_null() {
        None
    } else {
        Some(name_value.as_string()?)
    };
    let class_loader = parameters.pop()?;
    let defining_loader = defining_class_loader(&thread, &class_loader).await?;
    let class = class_object_from_bytes(
        &thread,
        expected_name,
        source_file,
        &bytes,
        offset,
        length,
        defining_loader,
        protection_domain,
        false,
    )
    .await?;
    set_defining_class_loader(&class, &class_loader)?;
    Ok(Some(class))
}

#[intrinsic_method(
    "java/lang/ClassLoader.defineClass2(Ljava/lang/ClassLoader;Ljava/lang/String;Ljava/nio/ByteBuffer;IILjava/security/ProtectionDomain;Ljava/lang/String;)Ljava/lang/Class;",
    GreaterThan(JAVA_8)
)]
pub async fn define_class_2_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let source_file = parameters.pop_reference()?;
    let protection_domain = parameters.pop()?;
    let length = parameters.pop_int()?;
    let offset = parameters.pop_int()?;
    let byte_buffer = parameters.pop()?;
    let bytes = {
        let buffer = byte_buffer.as_object_ref()?;
        let capacity = buffer.value("capacity")?.as_i32()?;
        let range = class_byte_range(offset, length, capacity)?;
        let array = buffer.value("hb")?;
        if array.is_null() {
            let base = buffer.value("address")?.as_i64()?;
            let address = base.checked_add(i64::from(offset)).ok_or_else(|| {
                ClassFormatError("Invalid direct class buffer address".to_string())
            })?;
            crate::foreign_memory::try_read_bytes(
                thread.vm()?.native_memory(),
                address,
                range.len(),
            )
            .ok_or_else(|| ClassFormatError("Unreadable direct class buffer".to_string()))?
        } else {
            let base = usize::try_from(buffer.value("offset")?.as_i32()?)?;
            let array = array.as_byte_vec_ref()?;
            let raw: &[u8] = transmute_ref!(&*array);
            let view = bounds::range_from(raw, base.., "ClassLoader buffer offset")?;
            bounds::range(view, range, "ClassLoader buffer bytes")?.to_vec()
        }
    };
    let name_value = parameters.pop()?;
    let expected_name = if name_value.is_null() {
        None
    } else {
        Some(name_value.as_string()?)
    };
    let class_loader = parameters.pop()?;
    let defining_loader = defining_class_loader(&thread, &class_loader).await?;
    let class = class_object_from_bytes(
        &thread,
        expected_name,
        source_file,
        &bytes,
        0,
        length,
        defining_loader,
        protection_domain,
        false,
    )
    .await?;
    set_defining_class_loader(&class, &class_loader)?;
    Ok(Some(class))
}

#[intrinsic_method(
    "java/lang/ClassLoader.findBootstrapClass(Ljava/lang/String;)Ljava/lang/Class;",
    Any
)]
pub async fn find_bootstrap_class<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let class_name = parameters.pop()?.as_string()?;
    // findBootstrapClass searches only the bootstrap classpath.  Use the bootstrap
    // (root) classloader directly so that application level classloaders are not
    // consulted, matching the JVM spec semantics.
    let vm = thread.vm()?;
    let bootstrap = {
        let class_loader_lock = vm.class_loader();
        let class_loader = class_loader_lock.read().await;
        class_loader.bootstrap().await?
    };
    let internal_name = class_name.replace('.', "/");
    let class_name_jstr = JavaStr::cow_from_str(&internal_name);
    let class = if let Some(existing) = bootstrap.find_loaded(&class_name_jstr).await {
        existing
    } else if !internal_name.starts_with('[')
        && ristretto_types::InstrumentationManager::try_for_vm(&*vm)
            .is_some_and(|mgr| mgr.has_active_transformers())
    {
        let Ok((raw_bytes, code_source_url)) = bootstrap.read_class_bytes(&internal_name).await
        else {
            return Ok(Some(Value::Object(None)));
        };
        let module_obj = if *vm.java_class_file_version() >= ristretto_classfile::JAVA_9 {
            let pkg = ClassLoader::package_from_class_name(&internal_name);
            vm.module_system()
                .get_module_for_package(pkg)
                .or_else(|| vm.module_system().boot_unnamed_module())
                .unwrap_or_else(Value::null)
        } else {
            Value::Object(None)
        };
        let (transformed, retransform_base) = thread
            .transform_class_file_bytes(ristretto_types::ClassTransformRequest {
                class_loader: &Value::Object(None),
                module: &module_obj,
                class_name: &internal_name,
                class_being_redefined: &Value::Object(None),
                protection_domain: &Value::Object(None),
                classfile_buffer: raw_bytes,
                is_retransform: false,
            })
            .await?;
        let mut class_file = ClassFile::from_bytes(&transformed)
            .map_err(|error| map_class_file_parse_error(&error))?;
        class_file.code_source_url = code_source_url;
        let (class, _) = bootstrap
            .define_class_from_file(class_file, Some(Arc::from(retransform_base)))
            .await?;
        thread.resolve_class(&class, false).await?
    } else {
        let Ok(class) = bootstrap.load(&class_name_jstr).await else {
            return Ok(Some(Value::Object(None)));
        };
        class
    };
    let class = class.to_object(&thread).await?;
    Ok(Some(class))
}

#[intrinsic_method(
    "java/lang/ClassLoader.findBuiltinLib(Ljava/lang/String;)Ljava/lang/String;",
    LessThanOrEqual(JAVA_11)
)]
pub async fn find_builtin_lib<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let library_name_str = parameters.pop()?.as_string()?;
    // These libraries are implemented by Ristretto intrinsics rather than host shared objects.
    // Java 8 and 11 load net, nio, and sctp before invoking the SCTP native entry points.
    // Also support JEP 178 statically linked JNI libraries exporting `JNI_OnLoad_<lib>`.
    if crate::native_library::is_intrinsic_native_library(&library_name_str)
        || crate::native_library::has_static_jni_onload(&library_name_str)
    {
        let library_name = library_name_str.to_object(&thread).await?;
        return Ok(Some(library_name));
    }
    Ok(Some(Value::Object(None)))
}

/// Synchronous zero-allocation fast path for `ClassLoader.findLoadedClass0(String)Class`.
///
/// Checks the VM's `initiated_classes` table and already-registered `ClassLoader` caches without
/// async suspension, returning cached `Class` mirrors (or `null` when not loaded). Falls back to
/// [`find_loaded_class_0`] only when a custom loader or class mirror has not yet been initialized.
///
/// # Errors
/// Returns an error if the VM or `ClassRegistry` cannot be accessed.
pub fn find_loaded_class_0_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    let [
        BorrowedValue::Object(java_loader),
        BorrowedValue::Object(Some(name_str)),
    ] = args
    else {
        return Ok(None);
    };
    let vm = thread.vm()?;
    let registry = ClassRegistry::for_vm(&*vm)?;
    let result = name_str.with_java_str_fast(|class_name_jstr| -> Option<BorrowedReturn> {
        let class_name_str = class_name_jstr.as_str()?;
        if let Some(loader_obj) = java_loader
            && let Some(Value::Object(Some(class_obj))) =
                registry.initiated_class_by_id(loader_obj.identity(), class_name_str)
        {
            return Some(BorrowedReturn::Object(class_obj));
        }
        let class_loader = ClassRegistry::try_loader_sync(&*vm, *java_loader)?;
        let raw_bytes = class_name_jstr.as_bytes();
        let class = if raw_bytes.contains(&b'.') {
            if raw_bytes.len() <= 256 {
                let mut internal_buf = [0u8; 256];
                let dst = internal_buf.get_mut(..raw_bytes.len())?;
                for (d, &s) in dst.iter_mut().zip(raw_bytes) {
                    *d = if s == b'.' { b'/' } else { s };
                }
                let internal_jstr = JavaStr::from_mutf8(dst).ok()?;
                if class_loader.loader_type().is_none() {
                    class_loader.find_loaded_local_sync(internal_jstr)
                } else {
                    class_loader.find_loaded_sync(internal_jstr)
                }
            } else {
                let mut internal_bytes = raw_bytes.to_vec();
                for b in &mut internal_bytes {
                    if *b == b'.' {
                        *b = b'/';
                    }
                }
                let internal_jstr = JavaStr::from_mutf8(&internal_bytes).ok()?;
                if class_loader.loader_type().is_none() {
                    class_loader.find_loaded_local_sync(internal_jstr)
                } else {
                    class_loader.find_loaded_sync(internal_jstr)
                }
            }
        } else if class_loader.loader_type().is_none() {
            class_loader.find_loaded_local_sync(class_name_jstr)
        } else {
            class_loader.find_loaded_sync(class_name_jstr)
        };
        let Some(class) = class else {
            return Some(BorrowedReturn::Null);
        };
        if class.is_unloadable() {
            let Value::Object(Some(obj)) = class.object().ok()?? else {
                return None;
            };
            return Some(BorrowedReturn::Object(obj));
        }
        let hdr = class.cached_object_header();
        if hdr.is_null() {
            return None;
        }
        Some(BorrowedReturn::PinnedHeader(hdr))
    });
    Ok(result.flatten())
}

#[intrinsic_method(
    "java/lang/ClassLoader.findLoadedClass0(Ljava/lang/String;)Ljava/lang/Class;",
    Any,
    fast_sync = find_loaded_class_0_fast
)]
pub async fn find_loaded_class_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let class_name = parameters.pop()?.as_string()?;
    let java_loader = parameters.pop()?;
    // Per JVM spec, findLoadedClass only checks whether the class was already loaded;
    // it must not trigger new class loading. Delegated resolutions belong to the
    // initiating loader even when the definition lives outside its parent chain.
    let vm = thread.vm()?;
    if let Some(class) = ClassRegistry::for_vm(&*vm)?.initiated_class(&java_loader, &class_name) {
        return Ok(Some(class));
    }
    let class_loader = ClassRegistry::loader(&*thread, &java_loader).await?;
    let class_name_jstr = JavaStr::cow_from_str(&class_name);
    let class = if class_loader.loader_type().is_none() {
        class_loader.find_loaded_local(&class_name_jstr).await
    } else {
        class_loader.find_loaded(&class_name_jstr).await
    };
    let Some(class) = class else {
        return Ok(Some(Value::Object(None)));
    };
    let class = class.to_object(&thread).await?;
    Ok(Some(class))
}

#[intrinsic_method(
    "java/lang/ClassLoader.initSystemClassLoader()Ljava/lang/ClassLoader;",
    LessThanOrEqual(JAVA_8)
)]
pub async fn init_system_class_loader<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    if *vm.java_class_file_version() > JAVA_8
        && let Ok(class_loaders) = thread.class("jdk/internal/loader/ClassLoaders").await
        && let Ok(method) =
            class_loaders.try_get_method("appClassLoader", "()Ljava/lang/ClassLoader;")
        && let Ok(Some(loader)) = thread
            .execute(&class_loaders, &method, &[] as &[Value])
            .await
    {
        let cl_class = thread.class("java/lang/ClassLoader").await?;
        cl_class.set_static_value("scl", loader.clone())?;
        return Ok(Some(loader));
    }
    Ok(Some(Value::Object(None)))
}

#[intrinsic_method("java/lang/ClassLoader.registerNatives()V", Any)]
pub fn register_natives<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method(
    "java/lang/ClassLoader.resolveClass0(Ljava/lang/Class;)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn resolve_class_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    // Ristretto resolves classes when they are loaded
    Ok(None)
}

#[intrinsic_method(
    "java/lang/ClassLoader.retrieveDirectives()Ljava/lang/AssertionStatusDirectives;",
    Any
)]
pub async fn retrieve_directives<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let config = vm.assertion_configuration();
    let class_rules = config.class_rules();
    let package_rules = config.package_rules();

    let mut classes = Vec::with_capacity(class_rules.len());
    let mut class_enabled = Vec::with_capacity(class_rules.len());
    for (class_name, enabled) in class_rules {
        classes.push(class_name.to_object(&thread).await?);
        class_enabled.push(*enabled);
    }

    let mut packages = Vec::with_capacity(package_rules.len());
    let mut package_enabled = Vec::with_capacity(package_rules.len());
    for (package_name, enabled) in package_rules {
        let package_value = match package_name {
            Some(name) => name.to_object(&thread).await?,
            None => Value::Object(None),
        };
        packages.push(package_value);
        package_enabled.push(*enabled);
    }

    let string_array_class = thread.class("[Ljava/lang/String;").await?;
    let gc = vm.garbage_collector();
    let classes_array = Value::try_new_object_async(
        gc,
        Reference::try_from((string_array_class.clone(), classes))?,
    )
    .await?;
    let class_enabled_array =
        Value::try_new_object_async(gc, Reference::from(class_enabled)).await?;
    let packages_array =
        Value::try_new_object_async(gc, Reference::try_from((string_array_class, packages))?)
            .await?;
    let package_enabled_array =
        Value::try_new_object_async(gc, Reference::from(package_enabled)).await?;

    let directives_class = thread.class("java/lang/AssertionStatusDirectives").await?;
    let mut directives = Object::new(directives_class)?;
    directives.set_value("classes", classes_array)?;
    directives.set_value("classEnabled", class_enabled_array)?;
    directives.set_value("packages", packages_array)?;
    directives.set_value("packageEnabled", package_enabled_array)?;
    directives.set_value("deflt", Value::from(config.user_default()))?;
    Ok(Some(Value::try_from_object_async(gc, directives).await?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classloader::{ClassLoaderType, Reference};

    #[tokio::test]
    async fn define_class_from_heap_buffer_with_nonzero_array_offset() -> Result<()> {
        let (vm, thread) = crate::test::java25_thread().await?;
        let bytes = include_bytes!("../../../../classes/Minimum.class");
        let mut payload = vec![0i8; 5];
        payload.extend(bytes.iter().map(|byte| byte.cast_signed()));
        payload.push(0);
        let array = Value::new_object(vm.garbage_collector(), Reference::ByteArray(payload));
        let length = i32::try_from(bytes.len())?;
        let parent = thread
            .try_invoke(
                "java/nio/ByteBuffer",
                "wrap([BII)Ljava/nio/ByteBuffer;",
                &[array, Value::Int(2), Value::Int(length + 3)],
            )
            .await?;
        let view = thread
            .try_invoke(
                "java/nio/HeapByteBuffer",
                "slice()Ljava/nio/ByteBuffer;",
                &[parent],
            )
            .await?;
        assert_eq!(view.as_object_ref()?.value("offset")?.as_i32()?, 2);
        let parameters = Parameters::new(vec![
            Value::Object(None),
            Value::Object(None),
            view,
            Value::Int(3),
            Value::Int(length),
            Value::Object(None),
            Value::Object(None),
        ]);
        let class = define_class_2_1(thread.clone(), parameters)
            .await?
            .expect("defined class");
        assert_eq!(get_class_no_init(&*thread, &class).await?.name(), "Minimum");
        Ok(())
    }

    #[test]
    fn class_byte_ranges_check_position_and_length() -> Result<()> {
        assert_eq!(3..8, class_byte_range(3, 5, 8)?);
        assert_eq!(8..8, class_byte_range(8, 0, 8)?);
        for (offset, length, size) in [(-1, 1, 8), (1, -1, 8), (3, 6, 8), (i32::MAX, 1, i32::MAX)] {
            assert!(matches!(class_byte_range(offset, length, size),
                Err(ristretto_types::Error::JavaError(IndexOutOfBoundsException { index, size: capacity }))
                    if index == offset && capacity == size));
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_native_definition_preserves_builtin_loader_identity() -> Result<()> {
        let (vm, thread) = crate::test::java25_thread().await?;
        let loaders = thread.class("jdk/internal/loader/ClassLoaders").await?;
        let java_loader = loaders.static_value("APP_LOADER")?;
        assert!(!java_loader.is_null());
        let app_class = java_loader.as_object_ref()?.class().clone();
        let expected = vm.class_loader().read().await.clone();
        assert_eq!(expected.loader_type(), Some(ClassLoaderType::System));
        let bytes = include_bytes!("../../../../classes/Minimum.class");
        let byte_values = bytes
            .iter()
            .map(|value| i8::from_ne_bytes([*value]))
            .collect();
        let bytes_value =
            Value::new_object(vm.garbage_collector(), Reference::ByteArray(byte_values));
        let parameters = Parameters::new(vec![
            java_loader.clone(),
            Value::Object(None),
            bytes_value,
            Value::Int(0),
            Value::Int(i32::try_from(bytes.len())?),
            Value::Object(None),
            Value::Object(None),
        ]);
        let mirror = define_class_1_1(thread.clone(), parameters)
            .await?
            .expect("defined class");
        let class = get_class_no_init(&*thread, &mirror).await?;
        assert!(Arc::ptr_eq(
            &expected,
            &class.class_loader()?.expect("defining loader")
        ));
        let actual = mirror.as_object_ref()?.value("classLoader")?;
        assert!(matches!(
            (&java_loader, &actual),
            (Value::Object(Some(expected)), Value::Object(Some(actual)))
                if expected.ptr_eq(actual)
        ));

        // Another instance of the same built-in loader class is a different loader.
        let other_instance =
            Value::from_object(vm.garbage_collector(), Object::new(app_class.clone())?);
        let other_loader = defining_class_loader(&thread, &other_instance)
            .await?
            .and_then(|loader| loader.upgrade())
            .expect("custom loader metadata");
        assert_eq!(other_loader.loader_type(), None);
        assert!(!Arc::ptr_eq(&expected, &other_loader));

        // A same-named class from an unrelated loader must not acquire system privileges.
        let unrelated = Class::from(None, app_class.class_file().clone())?;
        unrelated.set_parent(app_class.parent()?)?;
        let unrelated = Value::from_object(vm.garbage_collector(), Object::new(unrelated)?);
        let unrelated_loader = defining_class_loader(&thread, &unrelated)
            .await?
            .and_then(|loader| loader.upgrade())
            .expect("unrelated loader metadata");
        assert_eq!(unrelated_loader.loader_type(), None);
        assert!(!Arc::ptr_eq(&expected, &unrelated_loader));
        assert!(!Arc::ptr_eq(&other_loader, &unrelated_loader));
        Ok(())
    }

    #[tokio::test]
    async fn test_find_builtin_lib() -> Result<()> {
        let (_vm, thread) = crate::test::java11_thread().await?;
        let mut parameters = Parameters::default();
        parameters.push("foo".to_object(&thread).await?);
        let result = find_builtin_lib(thread.clone(), parameters).await?;
        assert_eq!(result, Some(Value::Object(None)));

        for library in [
            "awt", "jpeg", "javajpeg", "jimage", "net", "nio", "prefs", "sctp", "zip",
        ] {
            let mut parameters = Parameters::default();
            parameters.push(library.to_object(&thread).await?);
            let result = find_builtin_lib(thread.clone(), parameters).await?;
            let expected = library.to_object(&thread).await?;
            assert_eq!(result, Some(expected));
        }

        let mut parameters = Parameters::default();
        parameters.push("/usr/lib/libinternet.so".to_object(&thread).await?);
        let result = find_builtin_lib(thread, parameters).await?;
        assert_eq!(result, Some(Value::Object(None)));
        Ok(())
    }

    #[tokio::test]
    async fn test_init_system_class_loader() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = init_system_class_loader(thread, Parameters::default()).await?;
        assert!(result.is_some());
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
    async fn test_resolve_class_0() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = resolve_class_0(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_retrieve_directives() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = retrieve_directives(thread, Parameters::default())
            .await?
            .expect("directives");
        let directives = result.as_object_ref()?;
        assert_eq!(
            directives.class().name(),
            "java/lang/AssertionStatusDirectives"
        );
        assert!(!directives.value("deflt")?.as_bool()?);
        let classes: Vec<Value> = directives.value("classes")?.try_into()?;
        assert_eq!(classes, Vec::<Value>::new());
        let packages: Vec<Value> = directives.value("packages")?.try_into()?;
        assert_eq!(packages, Vec::<Value>::new());
        Ok(())
    }

    fn build_class_bytes(
        version: ristretto_classfile::Version,
        name: &str,
        super_name: Option<&str>,
        interfaces: &[&str],
    ) -> Result<Vec<u8>> {
        let mut cp = ristretto_classfile::ConstantPool::default();
        let this_class = cp.add_class(name)?;
        let super_class = match super_name {
            Some(s) => cp.add_class(s)?,
            None => 0,
        };
        let mut iface_indices = Vec::with_capacity(interfaces.len());
        for iface in interfaces {
            iface_indices.push(cp.add_class(iface)?);
        }
        let cf = ClassFile {
            version,
            constant_pool: cp,
            access_flags: ristretto_classfile::ClassAccessFlags::PUBLIC,
            this_class,
            super_class,
            interfaces: iface_indices,
            ..Default::default()
        };
        let mut bytes = Vec::new();
        cf.to_bytes(&mut bytes)?;
        Ok(bytes)
    }

    #[test]
    fn test_map_class_file_parse_error() {
        let ver_err = ristretto_classfile::Error::InvalidVersion {
            major: 99,
            minor: 0,
        };
        assert!(matches!(
            map_class_file_parse_error(&ver_err),
            ristretto_types::Error::JavaError(UnsupportedClassVersionError(_))
        ));
        let v_err = ristretto_classfile::Error::VerificationError(
            ristretto_classfile::verifiers::VerifyError::UnsupportedClassVersionError(
                "bad".to_string(),
            ),
        );
        assert!(matches!(
            map_class_file_parse_error(&v_err),
            ristretto_types::Error::JavaError(UnsupportedClassVersionError(_))
        ));
        let arr_err = ristretto_classfile::Error::InvalidArrayTypeCode(99);
        assert!(matches!(
            map_class_file_parse_error(&arr_err),
            ristretto_types::Error::JavaError(VerifyError(_))
        ));
        let ins_err = ristretto_classfile::Error::InvalidInstruction(170);
        assert!(matches!(
            map_class_file_parse_error(&ins_err),
            ristretto_types::Error::JavaError(VerifyError(_))
        ));
        let fmt_err = ristretto_classfile::Error::InvalidMagicNumber(0);
        assert!(matches!(
            map_class_file_parse_error(&fmt_err),
            ristretto_types::Error::JavaError(ClassFormatError(_))
        ));
    }

    #[tokio::test]
    async fn test_validate_version_preview_and_assertion_directives() -> Result<()> {
        let (vm17, _t17) = crate::test::java17_thread().await?;
        let future_cf = ClassFile {
            version: ristretto_classfile::JAVA_21,
            ..Default::default()
        };
        assert!(validate_class_file_version(vm17.as_ref(), &future_cf).is_err());
        let preview_cf = ClassFile {
            version: ristretto_classfile::Version::Java17 {
                minor: JAVA_PREVIEW_MINOR_VERSION,
            },
            ..Default::default()
        };
        assert!(validate_class_file_version(vm17.as_ref(), &preview_cf).is_err());

        // VM with preview features enabled and custom assertion directives
        let mut assertions = ristretto_types::AssertionConfiguration::new();
        assertions.set_class_assertion_status("com.example.Foo", true);
        assertions.set_package_assertion_status(Some("com.example"), true);
        assertions.set_package_assertion_status(None, false);
        let gc = ristretto_gc::GarbageCollector::with_config(
            ristretto_gc::ConfigurationBuilder::new().threads(1).build(),
        );
        let cfg = ristretto_vm::ConfigurationBuilder::new()
            .java_version(ristretto_classloader::DEFAULT_JAVA_VERSION)
            .verify_mode(ristretto_classfile::VerifyMode::None)
            .preview_features()
            .assertion_configuration(assertions)
            .garbage_collector(gc)
            .batch_compilation(false)
            .build()?;
        let vm = ristretto_vm::VM::new(cfg).await?;
        let thread = VM::thread_handles(vm.as_ref())
            .get(&1)
            .await
            .expect("main thread")
            .thread
            .clone();

        // Preview enabled: matching major succeeds, mismatched major fails
        let matching_preview = ClassFile {
            version: ristretto_classfile::Version::Java25 {
                minor: JAVA_PREVIEW_MINOR_VERSION,
            },
            ..Default::default()
        };
        validate_class_file_version(vm.as_ref(), &matching_preview)?;
        let old_preview_cf = ClassFile {
            version: ristretto_classfile::Version::Java11 {
                minor: JAVA_PREVIEW_MINOR_VERSION,
            },
            ..Default::default()
        };
        assert!(validate_class_file_version(vm.as_ref(), &old_preview_cf).is_err());

        let directives = retrieve_directives(thread, Parameters::default())
            .await?
            .expect("directives");
        let dir_obj = directives.as_object_ref()?;
        let classes: Vec<Value> = dir_obj.value("classes")?.try_into()?;
        let packages: Vec<Value> = dir_obj.value("packages")?.try_into()?;
        assert_eq!(classes.len(), 1);
        assert_eq!(packages.len(), 2);
        Ok(())
    }

    #[tokio::test]
    async fn test_define_class_from_bytes_and_derivation_errors() -> Result<()> {
        let (_vm, thread) = crate::test::java17_thread().await?;

        // Dotted expected name rejected
        let bytes = build_class_bytes(
            ristretto_classfile::JAVA_17,
            "com/test/DefOk",
            Some("java/lang/Object"),
            &["java/io/Serializable"],
        )?;
        assert!(
            define_class_from_bytes(
                &thread,
                Some("com.test.DefOk".to_string()),
                &Value::Object(None),
                &bytes,
            )
            .await
            .is_err()
        );

        // Valid define_class_from_bytes + duplicate LinkageError
        let mirror = define_class_from_bytes(
            &thread,
            Some("com/test/DefOk".to_string()),
            &Value::Object(None),
            &bytes,
        )
        .await?;
        assert_eq!(
            get_class_no_init(&*thread, &mirror).await?.name(),
            "com/test/DefOk"
        );
        assert!(
            define_class_from_bytes(
                &thread,
                Some("com/test/DefOk".to_string()),
                &Value::Object(None),
                &bytes,
            )
            .await
            .is_err()
        );

        // Invalid bytes, wrong name, no superclass, circularity, missing superclass
        Ok(())
    }

    #[tokio::test]
    async fn test_define_class_derivation_error_cases() -> Result<()> {
        let (_vm, thread) = crate::test::java17_thread().await?;
        assert!(
            define_class_from_bytes(&thread, None, &Value::Object(None), b"bad")
                .await
                .is_err()
        );
        let bytes2 = build_class_bytes(
            ristretto_classfile::JAVA_17,
            "com/test/DefWrong",
            Some("java/lang/Object"),
            &[],
        )?;
        assert!(
            define_class_from_bytes(
                &thread,
                Some("com/test/Other".to_string()),
                &Value::Object(None),
                &bytes2,
            )
            .await
            .is_err()
        );
        let no_super =
            build_class_bytes(ristretto_classfile::JAVA_17, "com/test/NoSup", None, &[])?;
        assert!(
            define_class_from_bytes(&thread, None, &Value::Object(None), &no_super)
                .await
                .is_err()
        );
        let self_sup = build_class_bytes(
            ristretto_classfile::JAVA_17,
            "com/test/SelfSup",
            Some("com/test/SelfSup"),
            &[],
        )?;
        assert!(
            define_class_from_bytes(&thread, None, &Value::Object(None), &self_sup)
                .await
                .is_err()
        );
        let miss_sup = build_class_bytes(
            ristretto_classfile::JAVA_17,
            "com/test/MissSup",
            Some("com/test/DoesNotExist"),
            &[],
        )?;
        assert!(
            define_class_from_bytes(&thread, None, &Value::Object(None), &miss_sup)
                .await
                .is_err()
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_define_class_java8_variants_and_set_loader() -> Result<()> {
        let (vm, thread) = crate::test::java8_thread().await?;
        let gc = vm.garbage_collector();
        let cl_cls = thread.class("java/lang/ClassLoader").await?;
        let cl_obj = Value::from_object(gc, Object::new(cl_cls)?);

        // define_class_0_0
        let b0 = build_class_bytes(JAVA_8, "com/j8/C0", Some("java/lang/Object"), &[])?;
        let arr0 = Value::new_object(
            gc,
            Reference::ByteArray(b0.iter().copied().map(u8::cast_signed).collect()),
        );
        let pd = thread
            .object("java/lang/Object", "", &[] as &[Value])
            .await?;
        let p0 = Parameters::new(vec![
            cl_obj.clone(),
            "com.j8.C0".to_object(&thread).await?,
            arr0,
            Value::Int(0),
            Value::Int(i32::try_from(b0.len())?),
            pd.clone(),
        ]);
        let m0 = define_class_0_0(thread.clone(), p0)
            .await?
            .expect("C0 mirror");
        assert_eq!(get_class_no_init(&*thread, &m0).await?.name(), "com/j8/C0");

        // define_class_1_0 with source file
        let b1 = build_class_bytes(JAVA_8, "com/j8/C1", Some("java/lang/Object"), &[])?;
        let arr1 = Value::new_object(
            gc,
            Reference::ByteArray(b1.iter().copied().map(u8::cast_signed).collect()),
        );
        let p1 = Parameters::new(vec![
            cl_obj.clone(),
            "com.j8.C1".to_object(&thread).await?,
            arr1,
            Value::Int(0),
            Value::Int(i32::try_from(b1.len())?),
            pd,
            "C1.java".to_object(&thread).await?,
        ]);
        let m1 = define_class_1_0(thread.clone(), p1)
            .await?
            .expect("C1 mirror");
        assert_eq!(get_class_no_init(&*thread, &m1).await?.name(), "com/j8/C1");

        // define_class_2_0 with HeapByteBuffer
        let b2 = build_class_bytes(JAVA_8, "com/j8/C2", Some("java/lang/Object"), &[])?;
        let arr2 = Value::new_object(
            gc,
            Reference::ByteArray(b2.iter().copied().map(u8::cast_signed).collect()),
        );
        let buf = thread
            .try_invoke(
                "java/nio/ByteBuffer",
                "wrap([B)Ljava/nio/ByteBuffer;",
                &[arr2],
            )
            .await?;
        let p2 = Parameters::new(vec![
            cl_obj,
            "com.j8.C2".to_object(&thread).await?,
            buf,
            Value::Int(0),
            Value::Int(i32::try_from(b2.len())?),
            Value::Object(None),
            Value::Object(None),
        ]);
        let m2 = define_class_2_0(thread.clone(), p2)
            .await?
            .expect("C2 mirror");
        assert_eq!(get_class_no_init(&*thread, &m2).await?.name(), "com/j8/C2");
        assert_eq!(
            init_system_class_loader(thread, Parameters::default()).await?,
            Some(Value::Object(None))
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_define_hidden_class_direct_buffer_and_lookups() -> Result<()> {
        let (vm, thread) = crate::test::java25_thread().await?;
        let gc = vm.garbage_collector();
        let lookup_cls = thread.class("java/lang/String").await?;
        let lookup_mirror = lookup_cls.to_object(&thread).await?;

        // define_class_0_1 with HIDDEN_CLASS | NESTMATE_CLASS | STRONG_LOADER_LINK + classData + init
        let hb = build_class_bytes(
            ristretto_classfile::JAVA_21,
            "java/lang/HiddenTest",
            Some("java/lang/Object"),
            &[],
        )?;
        let h_arr = Value::new_object(
            gc,
            Reference::ByteArray(hb.iter().copied().map(u8::cast_signed).collect()),
        );
        let class_data = "payload".to_object(&thread).await?;
        let p01 = Parameters::new(vec![
            Value::Object(None),
            lookup_mirror.clone(),
            "java.lang.HiddenTest".to_object(&thread).await?,
            h_arr,
            Value::Int(0),
            Value::Int(i32::try_from(hb.len())?),
            Value::Object(None),
            Value::from(true),
            Value::Int(HIDDEN_CLASS | NESTMATE_CLASS | STRONG_LOADER_LINK),
            class_data,
        ]);
        let hm = define_class_0_1(thread.clone(), p01)
            .await?
            .expect("hidden mirror");
        assert!(get_class_no_init(&*thread, &hm).await?.is_hidden());

        // define_hidden_nestmate_class
        let hm2 =
            define_hidden_nestmate_class(&thread, &lookup_mirror, &lookup_cls, &hb, true, true)
                .await?;
        assert!(get_class_no_init(&*thread, &hm2).await?.is_hidden());
        Ok(())
    }

    #[tokio::test]
    async fn test_define_class_direct_buffer_and_class_lookups() -> Result<()> {
        let (vm, thread) = crate::test::java25_thread().await?;

        // Direct ByteBuffer define_class_2_1
        let db = build_class_bytes(
            ristretto_classfile::JAVA_21,
            "com/test/DirectBuf",
            Some("java/lang/Object"),
            &[],
        )?;
        let len_i32 = i32::try_from(db.len())?;
        let direct_buf = thread
            .try_invoke(
                "java/nio/ByteBuffer",
                "allocateDirect(I)Ljava/nio/ByteBuffer;",
                &[Value::Int(len_i32)],
            )
            .await?;
        let addr = direct_buf.as_object_ref()?.value("address")?.as_i64()?;
        for (i, byte) in db.iter().enumerate() {
            vm.native_memory()
                .write_bytes(addr + i64::try_from(i)?, &[*byte]);
        }
        let pd = Parameters::new(vec![
            Value::Object(None),
            "com.test.DirectBuf".to_object(&thread).await?,
            direct_buf,
            Value::Int(0),
            Value::Int(len_i32),
            Value::Object(None),
            Value::Object(None),
        ]);
        let dm = define_class_2_1(thread.clone(), pd)
            .await?
            .expect("direct mirror");
        assert_eq!(
            get_class_no_init(&*thread, &dm).await?.name(),
            "com/test/DirectBuf"
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_find_bootstrap_and_loaded_class_0() -> Result<()> {
        let (vm, thread) = crate::test::java25_thread().await?;
        let gc = vm.garbage_collector();
        // find_bootstrap_class (loaded, newly loaded, missing)
        let f1 = find_bootstrap_class(
            thread.clone(),
            Parameters::new(vec!["java.lang.String".to_object(&thread).await?]),
        )
        .await?;
        assert!(f1.is_some_and(|v| !v.is_null()));
        let f2 = find_bootstrap_class(
            thread.clone(),
            Parameters::new(vec!["java.util.BitSet".to_object(&thread).await?]),
        )
        .await?;
        assert!(f2.is_some_and(|v| !v.is_null()));
        let f3 = find_bootstrap_class(
            thread.clone(),
            Parameters::new(vec!["com.missing.NoSuchBoot".to_object(&thread).await?]),
        )
        .await?;
        assert_eq!(f3, Some(Value::Object(None)));

        // find_loaded_class_0 (bootstrap found + missing, custom loader local)
        let fl1 = find_loaded_class_0(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                "java/lang/String".to_object(&thread).await?,
            ]),
        )
        .await?;
        assert!(fl1.is_some_and(|v| !v.is_null()));
        let cl_cls = thread.class("java/lang/ClassLoader").await?;
        let custom_cl = Value::from_object(gc, Object::new(cl_cls)?);
        let fl2 = find_loaded_class_0(
            thread.clone(),
            Parameters::new(vec![
                custom_cl,
                "com/missing/NotLoaded".to_object(&thread).await?,
            ]),
        )
        .await?;
        assert_eq!(fl2, Some(Value::Object(None)));
        Ok(())
    }
}
