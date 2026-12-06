use super::get_class_no_init;
use ristretto_classfile::VersionSpecification::{
    Any, GreaterThan, GreaterThanOrEqual, LessThanOrEqual,
};
use ristretto_classfile::attributes::Attribute;
use ristretto_classfile::{ClassAccessFlags, JAVA_8, JAVA_17, JAVA_21};
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::Assignable;
use ristretto_types::Error::InternalError;
use ristretto_types::JavaError::NullPointerException;
use ristretto_types::{JavaObject, Parameters, Result, Thread, VM};
use std::sync::Arc;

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
