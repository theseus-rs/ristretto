use super::{
    BOOLEAN_SIZE, BYTE_SIZE, CHAR_SIZE, DOUBLE_SIZE, FLOAT_SIZE, INT_SIZE, LONG_SIZE,
    REFERENCE_SIZE, SHORT_SIZE, STATIC_FIELD_OFFSET_MASK,
};
use crate::java::lang::class::{get_class, get_class_no_init};
use crate::java::lang::classloader::{
    class_object_from_bytes, defining_class_loader, set_defining_class_loader,
};
use crate::java::lang::reflect::field::reflected_field;
use ahash::AHashMap;
use ristretto_classfile::VersionSpecification::{Equal, GreaterThanOrEqual};
use ristretto_classfile::{ClassFile, Constant, FieldAccessFlags, JAVA_11, JavaString};
use ristretto_classloader::{BorrowedReturn, BorrowedValue, Class, GcObject, Object, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::InternalError;
use ristretto_types::JavaError::{ClassFormatError, NullPointerException};
use ristretto_types::{JavaObject, Parameters, Result, Thread, VM};
use std::sync::Arc;
use tracing::{debug, error};
use zerocopy::transmute_ref;

/// Zero-refcount synchronous fast path for `Unsafe.allocateInstance(Class)` when the target
/// class is already initialized, concrete, linked, and fits in the current thread's TLAB.
///
/// # Errors
/// Returns an error if the VM or class registry cannot be accessed.
pub fn allocate_instance_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    let [_, BorrowedValue::Object(Some(mirror))] = args else {
        return Ok(None);
    };
    let vm = thread.vm()?;
    let reg = ristretto_types::ClassRegistry::for_vm(&*vm)?;
    let Some(cls) = reg.class_by_identity(mirror.identity()) else {
        return Ok(None);
    };
    if !matches!(cls.is_initialized(), Ok(true)) {
        return Ok(None);
    }
    let collector = vm.garbage_collector();
    Ok(GcObject::try_new_instance_tlab_for_class(collector, &cls).map(BorrowedReturn::Object))
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.allocateInstance(Ljava/lang/Class;)Ljava/lang/Object;",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = allocate_instance_fast
)]
pub async fn allocate_instance<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let class_object = parameters.pop()?;
    let class = get_class(&thread, &class_object).await?;
    let object = Object::new_in_async(thread.vm()?.garbage_collector(), class).await?;
    let vm = thread.vm()?;
    let collector = vm.garbage_collector();
    Ok(Some(Value::try_from_object_async(collector, object).await?))
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.arrayBaseOffset0(Ljava/lang/Class;)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn array_base_offset_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Int(0)))
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.arrayIndexScale0(Ljava/lang/Class;)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn array_index_scale_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let object = parameters.pop()?;
    let class = get_class(&thread, &object).await?;
    let class_name = class.name();
    let scale = match class_name {
        "[Z" => BOOLEAN_SIZE, // boolean
        "[B" => BYTE_SIZE,    // byte
        "[C" => CHAR_SIZE,    // char (Java is 2 bytes)
        "[S" => SHORT_SIZE,   // short
        "[I" => INT_SIZE,     // int
        "[F" => FLOAT_SIZE,   // float
        "[J" => LONG_SIZE,    // long
        "[D" => DOUBLE_SIZE,  // double
        _ if class_name.starts_with("[L") || class_name.starts_with("[[") => REFERENCE_SIZE,
        _ => {
            return Err(InternalError(
                ["Unknown array class type '", class_name, "'"].concat(),
            ));
        }
    };
    Ok(Some(Value::Int(i32::try_from(scale)?)))
}

async fn apply_constant_pool_patches<T: Thread + 'static>(
    thread: &Arc<T>,
    class_file: &mut ClassFile<'static>,
    cp_patches: &Value,
) -> Result<AHashMap<u16, Value>> {
    let mut live_patches = AHashMap::new();
    if cp_patches.is_null() {
        return Ok(live_patches);
    }

    let (_, patches) = cp_patches.as_class_vec_ref()?;

    for (index, patch) in patches.into_iter().enumerate() {
        if index == 0 || patch.is_null() {
            continue;
        }
        let cp_index = u16::try_from(index).map_err(|_| {
            ristretto_types::JavaError::IllegalArgumentException(format!(
                "Constant pool patch index out of range: {index}"
            ))
        })?;
        let Some(existing) = class_file.constant_pool.get(cp_index).cloned() else {
            return Err(
                ristretto_types::JavaError::IllegalArgumentException(format!(
                    "Constant pool patch index out of bounds: {cp_index}"
                ))
                .into(),
            );
        };

        match existing {
            Constant::Utf8(_) => {
                let text = patch.as_string()?;
                class_file
                    .constant_pool
                    .set(cp_index, Constant::Utf8(JavaString::from(text).into()))?;
            }
            Constant::Integer(_) => {
                let value = patch.as_object_ref()?.value("value")?.as_i32()?;
                class_file
                    .constant_pool
                    .set(cp_index, Constant::Integer(value))?;
            }
            Constant::Float(_) => {
                let value = patch.as_object_ref()?.value("value")?.as_f32()?;
                class_file
                    .constant_pool
                    .set(cp_index, Constant::Float(value))?;
            }
            Constant::Long(_) => {
                let value = patch.as_object_ref()?.value("value")?.as_i64()?;
                class_file
                    .constant_pool
                    .set(cp_index, Constant::Long(value))?;
            }
            Constant::Double(_) => {
                let value = patch.as_object_ref()?.value("value")?.as_f64()?;
                class_file
                    .constant_pool
                    .set(cp_index, Constant::Double(value))?;
            }
            Constant::Class(_) => {
                let patch_class_name = patch.as_object_ref()?.class().name().to_string();
                if patch_class_name == "java/lang/String" {
                    let target_name = patch.as_string()?.replace('.', "/");
                    let utf8_index = class_file.constant_pool.add_utf8(target_name)?;
                    class_file
                        .constant_pool
                        .set(cp_index, Constant::Class(utf8_index))?;
                } else if patch_class_name == "java/lang/Class" {
                    let target_class = get_class_no_init(thread, &patch).await?;
                    let utf8_index = class_file.constant_pool.add_utf8(target_class.name())?;
                    class_file
                        .constant_pool
                        .set(cp_index, Constant::Class(utf8_index))?;
                    live_patches.insert(cp_index, patch);
                } else {
                    return Err(
                        ristretto_types::JavaError::IllegalArgumentException(format!(
                            "Unsupported Class CP patch type: {patch_class_name}"
                        ))
                        .into(),
                    );
                }
            }
            Constant::String(_) => {
                // Preserve the Constant::String slot so `ldc` routes through
                // `resolve_reference_constant` and returns the live patched object.
                live_patches.insert(cp_index, patch);
            }
            other => {
                return Err(
                    ristretto_types::JavaError::IllegalArgumentException(format!(
                        "Unsupported constant pool patch target at index {cp_index}: {other:?}"
                    ))
                    .into(),
                );
            }
        }
    }

    Ok(live_patches)
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.defineAnonymousClass0(Ljava/lang/Class;[B[Ljava/lang/Object;)Ljava/lang/Class;",
    Equal(JAVA_11)
)]
pub async fn define_anonymous_class_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let cp_patches = parameters.pop()?;
    let bytes = parameters.pop()?;
    let host_class_object = parameters.pop()?;

    if host_class_object.is_null() {
        return Err(NullPointerException(Some("host class is null".to_string())).into());
    }
    if bytes.is_null() {
        return Err(NullPointerException(Some("class bytes array is null".to_string())).into());
    }

    let host_class = get_class(&thread, &host_class_object).await?;
    let host_class_loader = host_class_object.as_object_ref()?.value("classLoader")?;

    let bytes = {
        let bytes = bytes.as_byte_vec_ref()?;
        let bytes: &[u8] = transmute_ref!(&*bytes);
        bytes.to_vec()
    };

    let mut class_file = match ClassFile::from_bytes(&bytes) {
        Ok(class_file) => class_file,
        Err(error) => {
            error!("ClassFormatError in defineAnonymousClass0: {error}");
            return Err(ClassFormatError(error.to_string()).into());
        }
    };
    let live_patches = apply_constant_pool_patches(&thread, &mut class_file, &cp_patches).await?;
    debug!(
        "Defined anonymous class name: {class_name:?}",
        class_name = class_file.class_name()
    );

    let class_loader = host_class.class_loader()?;
    let vm = thread.vm()?;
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
        } else if let Some(loader) = &class_loader {
            loader.is_jfr_event_superclass(&super_str).await
                || (loader.loader_type().is_none()
                    && thread
                        .load_referenced_class(&host_class, super_name)
                        .await
                        .is_ok_and(|super_cls| super_cls.is_jfr_event_hierarchy()))
        } else {
            false
        }
    } else {
        false
    };
    let jfr_prep = if jfr_is_event_subclass {
        ristretto_classloader::jfr::prepare_jfr_class_file(
            &mut class_file,
            vm.java_class_file_version().major(),
            true,
        )?
    } else {
        ristretto_classloader::jfr::JfrPreparation::default()
    };
    let class_loader_weak = class_loader.clone().map(|cl| Arc::downgrade(&cl));
    let suffix = vm.next_hidden_class_suffix()?;
    let class = match Class::from_anonymous(class_loader_weak, class_file, suffix) {
        Ok(class) => class,
        Err(error) => {
            error!("Class::from_anonymous failed in defineAnonymousClass0: {error:?}");
            return Err(InternalError(format!(
                "Class::from_anonymous failed: {error}"
            )));
        }
    };
    class.apply_jfr_preparation(&jfr_prep);
    if !live_patches.is_empty() {
        class.set_constant_pool_patches(live_patches)?;
    }

    // An anonymous class inherits the runtime package, module, protection domain, class loader,
    // and nest host of its host class.
    class.set_module_name(host_class.module_name()?)?;
    let host_protection_domain = crate::java::lang::class::get_protection_domain_0(
        thread.clone(),
        Parameters::new(vec![host_class_object.clone()]),
    )
    .await?
    .filter(|value| !value.is_null());
    class.set_protection_domain(host_protection_domain)?;
    let host = ristretto_types::method_resolution::nest_host(&*thread, &host_class).await?;
    class.set_dynamic_nest_host(host)?;

    // Register the class with the defining loader so internal resolution succeeds without colliding
    // with other anonymous classes defined from identical bytecode.
    if let Some(loader) = class_loader {
        loader.register(class.clone()).await?;
    } else {
        thread.register_class(class.clone()).await?;
    }

    let class_object = class.to_object(&thread).await?;
    set_defining_class_loader(&class_object, &host_class_loader)?;
    Ok(Some(class_object))
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.defineClass0(Ljava/lang/String;[BIILjava/lang/ClassLoader;Ljava/security/ProtectionDomain;)Ljava/lang/Class;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn define_class_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let protection_domain = parameters.pop()?;
    let class_loader = parameters.pop()?;
    let length = parameters.pop_int()?;
    let offset = parameters.pop_int()?;
    let bytes = parameters.pop()?;
    let name = parameters.pop()?;

    if bytes.is_null() {
        return Err(NullPointerException(Some("class bytes array is null".to_string())).into());
    }

    let expected_name = if name.is_null() {
        None
    } else {
        Some(name.as_string()?)
    };

    let bytes = {
        let bytes = bytes.as_byte_vec_ref()?;
        let bytes: &[u8] = transmute_ref!(&*bytes);
        bytes.to_vec()
    };

    let defining_loader = defining_class_loader(&thread, &class_loader).await?;
    let class_object = class_object_from_bytes(
        &thread,
        expected_name,
        None,
        &bytes,
        offset,
        length,
        defining_loader,
        protection_domain,
        false,
    )
    .await?;
    set_defining_class_loader(&class_object, &class_loader)?;
    Ok(Some(class_object))
}

#[cfg(any())]
#[intrinsic_method(
    "jdk/internal/misc/Unsafe.defineHiddenClass(Ljava/lang/String;[BIILjava/lang/ClassLoader;Ljava/security/ProtectionDomain;ZILjava/lang/Object;)Ljava/lang/Class;",
    Any
)]
pub async fn define_hidden_class<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _class_data = parameters.pop()?;
    let _flags = parameters.pop_int()?;
    let _initialize = parameters.pop_bool()?;
    let _protection_domain = parameters.pop()?;
    let class_loader = parameters.pop()?;
    let length = parameters.pop_int()?;
    let offset = parameters.pop_int()?;
    let bytes = parameters.pop()?;
    let _name = parameters.pop()?;
    let _unsafe = parameters.pop()?;

    let bytes = {
        let bytes = bytes.as_byte_vec_ref()?;
        let bytes: &[u8] = transmute_ref!(&*bytes);
        bytes.to_vec()
    };
    let offset = usize::try_from(offset)?;
    let length = usize::try_from(length)?;

    let class_file = ClassFile::from_bytes(&bytes[offset..offset + length])
        .map_err(|e| ClassFormatError(e.to_string()))?;

    // Generate a unique suffix for the hidden class name
    let vm = thread.vm()?;
    let suffix = vm.next_hidden_class_suffix()?;
    let class = Class::from_hidden(None, class_file, suffix)?;

    // Register the hidden class so it can be found later
    thread.register_class(class.clone()).await?;

    let class_object = class.to_object(&thread).await?;

    if !class_loader.is_null() {
        let mut object = class_object.as_object_mut()?;
        object.set_value("classLoader", class_loader)?;
    }

    Ok(Some(class_object))
}

/// Zero-refcount fast path for `jdk/internal/misc/Unsafe.ensureClassInitialized0(Ljava/lang/Class;)V`
/// when the target class is already initialized.
///
/// # Errors
/// Returns an error if the VM or class registry cannot be accessed.
pub fn ensure_class_initialized_0_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    let [_, BorrowedValue::Object(Some(mirror))] = args else {
        return Ok(None);
    };
    let vm = thread.vm()?;
    let reg = ristretto_types::ClassRegistry::for_vm(&*vm)?;
    if let Some(cls) = reg.class_by_identity(mirror.identity())
        && matches!(cls.is_initialized(), Ok(true))
    {
        return Ok(Some(BorrowedReturn::Void));
    }
    Ok(None)
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.ensureClassInitialized0(Ljava/lang/Class;)V",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = ensure_class_initialized_0_fast
)]
pub async fn ensure_class_initialized_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let class_object = parameters.pop()?;
    // Initialize the definition represented by this mirror, preserving its defining loader.
    get_class(&*thread, &class_object).await?;

    Ok(None)
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.objectFieldOffset0(Ljava/lang/reflect/Field;)J",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn object_field_offset_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let field = parameters.pop()?;
    let (class, field) = reflected_field(&*thread, &field).await?;
    if field.access_flags().contains(FieldAccessFlags::STATIC) {
        return Err(ristretto_types::JavaError::IllegalArgumentException(
            "Expected an instance field".into(),
        )
        .into());
    }
    let offset = i64::try_from(class.field_byte_offset_for(&field)?)?;
    Ok(Some(Value::Long(offset)))
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.objectFieldOffset1(Ljava/lang/Class;Ljava/lang/String;)J",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn object_field_offset_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let field_name = parameters.pop()?.as_string()?;
    let class_object = parameters.pop()?;
    let class = get_class_no_init(&*thread, &class_object).await?;
    let offset = class.object_field_byte_offset(&field_name)?;
    let offset = i64::try_from(offset)?;
    Ok(Some(Value::Long(offset)))
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.shouldBeInitialized0(Ljava/lang/Class;)Z",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn should_be_initialized_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let class_object = parameters.pop()?;
    let class = get_class_no_init(&*thread, &class_object).await?;

    // Returns true if the class has NOT been initialized yet
    let is_initialized = class.is_initialized()?;
    Ok(Some(Value::from(!is_initialized)))
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.staticFieldBase0(Ljava/lang/reflect/Field;)Ljava/lang/Object;",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn static_field_base_0<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let field = parameters.pop()?;
    let class = {
        let field = field.as_object_ref()?;
        field.value("clazz")?
    };
    Ok(Some(class))
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.staticFieldOffset0(Ljava/lang/reflect/Field;)J",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn static_field_offset_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let field = parameters.pop()?;
    let (class, field) = reflected_field(&*thread, &field).await?;
    if !field.access_flags().contains(FieldAccessFlags::STATIC) {
        return Err(ristretto_types::JavaError::IllegalArgumentException(
            "Expected a static field".into(),
        )
        .into());
    }
    let offset = i64::try_from(class.field_storage_slot(&field)?)?;
    Ok(Some(Value::Long(offset | STATIC_FIELD_OFFSET_MASK)))
}
