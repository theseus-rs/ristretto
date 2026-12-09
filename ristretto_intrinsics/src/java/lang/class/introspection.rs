use super::get_class_no_init;
use ristretto_classfile::VersionSpecification::{
    Any, GreaterThan, GreaterThanOrEqual, LessThanOrEqual,
};
use ristretto_classfile::attributes::Attribute;
use ristretto_classfile::{ClassAccessFlags, JAVA_8, JAVA_17, JAVA_21};
use ristretto_classloader::{Class, Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::Assignable;
use ristretto_types::Error::InternalError;
use ristretto_types::JavaError::NullPointerException;
use ristretto_types::{
    JavaObject, Parameters, Result, Thread, VM, build_protection_domain_for_class,
};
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
    let target = if class.is_array() {
        class.array_base_class()
    } else {
        Some(&class)
    };
    let class_file_version = match target {
        Some(target) if !target.is_primitive() => {
            let version = &target.class_file().version;
            let major = i32::from(version.major());
            let minor = i32::from(version.minor());
            (minor << 16) | major
        }
        _ => {
            let vm = thread.vm()?;
            i32::from(vm.java_class_file_version().major())
        }
    };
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

/// Computes `Class.getModifiers()` flags for a class, primitive, or array type.
///
/// Per JVMS §5.3.3 and `Class.getModifiers()`, array classes inherit only the accessibility bits
/// (`PUBLIC | PRIVATE | PROTECTED`) of their component/element type combined with
/// `ABSTRACT | FINAL`, while primitive types and primitive arrays are `PUBLIC | ABSTRACT | FINAL`.
fn class_modifiers(class: &Class) -> i32 {
    const ACCESSIBILITY_MASK: i32 = 0x0001 | 0x0002 | 0x0004;
    let array_base_modifiers =
        i32::from((ClassAccessFlags::ABSTRACT | ClassAccessFlags::FINAL).bits());

    if class.is_array() {
        if let Some(base) = class.array_base_class() {
            let base_modifiers = class_modifiers(base);
            return (base_modifiers & ACCESSIBILITY_MASK) | array_base_modifiers;
        }
        return i32::from(
            (ClassAccessFlags::PUBLIC | ClassAccessFlags::ABSTRACT | ClassAccessFlags::FINAL)
                .bits(),
        );
    }

    if class.is_primitive() {
        return i32::from(
            (ClassAccessFlags::PUBLIC | ClassAccessFlags::ABSTRACT | ClassAccessFlags::FINAL)
                .bits(),
        );
    }

    let class_file = class.class_file();
    let class_name = class.name();

    // Inner classes store their Java-source accessibility (including PRIVATE/PROTECTED/STATIC)
    // in the InnerClasses attribute rather than the top-level class access_flags.
    for attribute in &class_file.attributes {
        if let Attribute::InnerClasses { classes, .. } = attribute {
            for inner_class in classes {
                if class_file
                    .constant_pool
                    .try_get_class(inner_class.class_info_index)
                    .is_ok_and(|inner_class_name| inner_class_name == class_name)
                {
                    return i32::from(inner_class.access_flags.bits());
                }
            }
        }
    }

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
    i32::from(access_flags & excluded_flags_mask)
}

#[intrinsic_method("java/lang/Class.getModifiers()I", Any)]
pub async fn get_modifiers<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let object = parameters.pop()?;
    let class = get_class_no_init(&thread, &object).await?;
    Ok(Some(Value::Int(class_modifiers(&class))))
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

/// Resolve (and lazily materialize/cache) the dynamic `ProtectionDomain` for `class` without
/// performing a `RuntimePermission("getProtectionDomain")` check.
pub(crate) async fn resolve_protection_domain_for_class<T: Thread + 'static>(
    thread: &Arc<T>,
    class: &Arc<Class>,
) -> Result<Value> {
    build_protection_domain_for_class(thread.as_ref(), class, None).await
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
    let protection_domain = resolve_protection_domain_for_class(&thread, &class).await?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_get_class_file_version_0_arrays_and_primitives() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        for name in ["int", "[I", "[Ljava/lang/String;"] {
            let class_obj = thread.class(name).await?.to_object(&thread).await?;
            let result = get_class_file_version_0(thread.clone(), Parameters::new(vec![class_obj]))
                .await?
                .ok_or_else(|| InternalError("missing class file version".to_string()))?;
            assert!(result.as_i32()? > 0);
        }
        Ok(())
    }
}
