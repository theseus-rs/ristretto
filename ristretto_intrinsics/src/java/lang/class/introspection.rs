use super::get_class_no_init;
use ristretto_classfile::VersionSpecification::{
    Any, GreaterThan, GreaterThanOrEqual, LessThanOrEqual,
};
use ristretto_classfile::attributes::Attribute;
use ristretto_classfile::{ClassAccessFlags, JAVA_8, JAVA_17, JAVA_21};
use ristretto_classloader::{
    BorrowedObject, BorrowedReturn, BorrowedValue, Class, Reference, Value,
};
use ristretto_macros::intrinsic_method;
use ristretto_types::Assignable;
use ristretto_types::ClassRegistry;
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

/// Zero-refcount fast path for `java/lang/Class.getModifiers()I`.
///
/// # Errors
/// Never returns an error; delegates unresolved mirrors to `get_modifiers`.
pub fn get_modifiers_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    let [BorrowedValue::Object(Some(mirror))] = args else {
        return Ok(None);
    };
    let Some(mods) = with_mirror_class_fast(thread, *mirror, class_modifiers) else {
        return Ok(None);
    };
    Ok(Some(BorrowedReturn::Int(mods)))
}

#[intrinsic_method(
    "java/lang/Class.getModifiers()I",
    Any,
    fast_sync = get_modifiers_fast
)]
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
    Ok(Some(class.signers()?.unwrap_or_else(Value::null)))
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

/// Zero-refcount fast path for `java/lang/Class.getSuperclass()Ljava/lang/Class;`.
///
/// # Errors
/// Never returns an error; delegates unmaterialized or unloadable parent mirrors to `get_superclass`.
pub fn get_superclass_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    let [BorrowedValue::Object(Some(mirror))] = args else {
        return Ok(None);
    };
    let Some(result) = with_mirror_class_fast(thread, *mirror, |class| {
        if class.is_primitive() || class.is_interface() {
            return Some(BorrowedReturn::Null);
        }
        let parent_opt = class.superclass_ref_fast()?;
        let Some(parent) = parent_opt else {
            return (class.name() == "java/lang/Object").then_some(BorrowedReturn::Null);
        };
        if parent.is_unloadable() {
            return None;
        }
        let mirror_hdr = parent.cached_object_header();
        (!mirror_hdr.is_null()).then_some(BorrowedReturn::PinnedHeader(mirror_hdr))
    }) else {
        return Ok(None);
    };
    Ok(result)
}

#[intrinsic_method(
    "java/lang/Class.getSuperclass()Ljava/lang/Class;",
    Any,
    fast_sync = get_superclass_fast
)]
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

#[inline]
pub(super) fn with_mirror_class_fast<T: Thread + 'static, R>(
    thread: &Arc<T>,
    mirror: BorrowedObject<'_>,
    f: impl FnOnce(&Class) -> R,
) -> Option<R> {
    if let Some(cls) = mirror.mirror_class_ref_fast() {
        return Some(f(cls));
    }
    let vm = thread.vm().ok()?;
    let cls =
        ClassRegistry::with_for_vm(&*vm, |reg| reg.class_by_identity(mirror.identity())).ok()??;
    Some(f(&cls))
}

/// Zero-refcount fast path for `java/lang/Class.isArray()Z`.
///
/// # Errors
/// Never returns an error.
pub fn is_array_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    let [BorrowedValue::Object(Some(mirror))] = args else {
        return Ok(None);
    };
    let Some(is_arr) = with_mirror_class_fast(thread, *mirror, Class::is_array) else {
        return Ok(None);
    };
    Ok(Some(BorrowedReturn::Int(i32::from(is_arr))))
}

#[intrinsic_method(
    "java/lang/Class.isArray()Z",
    LessThanOrEqual(JAVA_21),
    fast_sync = is_array_fast
)]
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

/// Zero-refcount fast path for `java/lang/Class.isAssignableFrom(Ljava/lang/Class;)Z`.
///
/// # Errors
/// Returns `NullPointerException` if the argument is `null`.
pub fn is_assignable_from_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    let [
        BorrowedValue::Object(Some(this_mirror)),
        BorrowedValue::Object(other_mirror),
    ] = args
    else {
        return Ok(None);
    };
    let Some(other_mirror) = other_mirror else {
        return Err(NullPointerException(Some("object cannot be null".to_string())).into());
    };
    let Some(assignable) = with_mirror_class_fast(thread, *this_mirror, |this_class| {
        with_mirror_class_fast(thread, *other_mirror, |other_class| {
            if this_class.is_primitive() || other_class.is_primitive() {
                return Some(std::ptr::eq(this_class, other_class));
            }
            ristretto_types::is_assignable_from_sync(this_class, other_class)
                .ok()
                .flatten()
        })
        .flatten()
    })
    .flatten() else {
        return Ok(None);
    };
    Ok(Some(BorrowedReturn::Int(i32::from(assignable))))
}

#[intrinsic_method(
    "java/lang/Class.isAssignableFrom(Ljava/lang/Class;)Z",
    Any,
    fast_sync = is_assignable_from_fast
)]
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

/// Zero-refcount fast path for `java/lang/Class.isHidden()Z`.
///
/// # Errors
/// Never returns an error.
pub fn is_hidden_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    let [BorrowedValue::Object(Some(mirror))] = args else {
        return Ok(None);
    };
    let Some(hidden) = with_mirror_class_fast(thread, *mirror, Class::is_hidden) else {
        return Ok(None);
    };
    Ok(Some(BorrowedReturn::Int(i32::from(hidden))))
}

#[intrinsic_method(
    "java/lang/Class.isHidden()Z",
    GreaterThanOrEqual(JAVA_17),
    fast_sync = is_hidden_fast
)]
pub async fn is_hidden<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let object = parameters.pop()?;
    let class = get_class_no_init(&thread, &object).await?;
    Ok(Some(Value::from(class.is_hidden())))
}

/// Zero-refcount fast path for `java/lang/Class.isInstance(Ljava/lang/Object;)Z`.
///
/// # Errors
/// Never returns an error.
pub fn is_instance_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    let [
        BorrowedValue::Object(Some(self_mirror)),
        BorrowedValue::Object(compare),
    ] = args
    else {
        return Ok(None);
    };
    let Some(compare) = compare else {
        return Ok(Some(BorrowedReturn::Int(0)));
    };
    let Some(compare_class) = compare.class_ref_fast() else {
        return Ok(None);
    };
    let Some(assignable) = with_mirror_class_fast(thread, *self_mirror, |self_class| {
        if self_class.is_primitive() {
            return Some(false);
        }
        ristretto_types::is_assignable_from_sync(self_class, compare_class)
            .ok()
            .flatten()
    })
    .flatten() else {
        return Ok(None);
    };
    Ok(Some(BorrowedReturn::Int(i32::from(assignable))))
}

#[intrinsic_method(
    "java/lang/Class.isInstance(Ljava/lang/Object;)Z",
    Any,
    fast_sync = is_instance_fast
)]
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

/// Zero-refcount fast path for `java/lang/Class.isInterface()Z`.
///
/// # Errors
/// Never returns an error.
pub fn is_interface_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    let [BorrowedValue::Object(Some(mirror))] = args else {
        return Ok(None);
    };
    let Some(is_iface) = with_mirror_class_fast(thread, *mirror, Class::is_interface) else {
        return Ok(None);
    };
    Ok(Some(BorrowedReturn::Int(i32::from(is_iface))))
}

#[intrinsic_method(
    "java/lang/Class.isInterface()Z",
    LessThanOrEqual(JAVA_21),
    fast_sync = is_interface_fast
)]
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

/// Zero-refcount fast path for `java/lang/Class.isPrimitive()Z`.
///
/// # Errors
/// Never returns an error.
pub fn is_primitive_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    let [BorrowedValue::Object(Some(mirror))] = args else {
        return Ok(None);
    };
    let Some(is_prim) = with_mirror_class_fast(thread, *mirror, Class::is_primitive) else {
        return Ok(None);
    };
    Ok(Some(BorrowedReturn::Int(i32::from(is_prim))))
}

#[intrinsic_method(
    "java/lang/Class.isPrimitive()Z",
    LessThanOrEqual(JAVA_21),
    fast_sync = is_primitive_fast
)]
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

    #[tokio::test]
    async fn test_get_superclass_fast_falls_back_on_unlinked_class() -> Result<()> {
        use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool};
        use ristretto_classloader::{BorrowedObject, Class};

        let (_vm, thread) = crate::test::thread().await?;
        let mut cp = ConstantPool::default();
        let this_idx = cp.add_class("UnlinkedSuperFastTest")?;
        let super_idx = cp.add_class("java/lang/Object")?;
        let unlinked = Class::from(
            None,
            ClassFile {
                constant_pool: cp,
                access_flags: ClassAccessFlags::PUBLIC,
                this_class: this_idx,
                super_class: super_idx,
                ..Default::default()
            },
        )?;
        assert!(!unlinked.is_linked());
        let mirror = unlinked.to_object(&thread).await?;
        let Value::Object(Some(mirror_obj)) = mirror else {
            return Err(InternalError("expected Class mirror object".to_string()));
        };
        let fast = get_superclass_fast(
            &thread,
            &[BorrowedValue::Object(Some(BorrowedObject::from_gc_object(
                &mirror_obj,
            )))],
        )?;
        assert!(
            fast.is_none(),
            "get_superclass_fast must fall back to slow path on unlinked class instead of returning Null"
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_modifiers_component_type_signers_and_simple_binary_name() -> Result<()> {
        use ristretto_classfile::attributes::Attribute;
        use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, JAVA_17};

        // Java 8 getComponentType for array, primitive array, and non-array
        let (_vm8, thread8) = crate::test::java8_thread().await?;
        for (name, expected_some) in [
            ("[Ljava/lang/String;", true),
            ("[I", true),
            ("java/lang/String", false),
        ] {
            let mirror = thread8.class(name).await?.to_object(&thread8).await?;
            let res = get_component_type(thread8.clone(), Parameters::new(vec![mirror]))
                .await?
                .expect("component type");
            assert_eq!(!res.is_null(), expected_some);
        }

        // Java 17 modifiers (array, primitive array, primitive, synthetic), signers, simple binary names
        let (vm, thread) = crate::test::java17_thread().await?;
        let gc = vm.garbage_collector();
        for name in ["[Ljava/lang/String;", "[I", "int"] {
            let cls = thread.class(name).await?;
            assert!(class_modifiers(&cls) != 0);
            let mirror = cls.to_object(&thread).await?;
            assert_eq!(
                get_signers(thread.clone(), Parameters::new(vec![mirror])).await?,
                Some(Value::Object(None))
            );
        }

        // Synthetic attribute sets SYNTHETIC modifier bit
        let mut cp = ConstantPool::default();
        let this_idx = cp.add_class("com/test/SynMod")?;
        let super_idx = cp.add_class("java/lang/Object")?;
        let syn_name = cp.add_utf8("Synthetic")?;
        let syn_cls = Class::from(
            None,
            ClassFile {
                version: JAVA_17,
                constant_pool: cp,
                access_flags: ClassAccessFlags::PUBLIC,
                this_class: this_idx,
                super_class: super_idx,
                attributes: vec![Attribute::Synthetic {
                    name_index: syn_name,
                }],
                ..Default::default()
            },
        )?;
        assert_ne!(
            class_modifiers(&syn_cls) & i32::from(ClassAccessFlags::SYNTHETIC.bits()),
            0
        );

        // setSigners / getSigners round-trip + clear
        let obj_mirror = thread
            .class("java/lang/Object")
            .await?
            .to_object(&thread)
            .await?;
        let obj_arr_cls = thread.class("[Ljava/lang/Object;").await?;
        let signers = Value::try_new_object_async(
            gc,
            Reference::try_from((obj_arr_cls, vec!["sig".to_object(&thread).await?]))?,
        )
        .await?;
        set_signers(
            thread.clone(),
            Parameters::new(vec![obj_mirror.clone(), signers]),
        )
        .await?;
        assert!(
            !get_signers(thread.clone(), Parameters::new(vec![obj_mirror.clone()]))
                .await?
                .expect("signers")
                .is_null()
        );
        set_signers(
            thread,
            Parameters::new(vec![obj_mirror, Value::Object(None)]),
        )
        .await?;
        Ok(())
    }

    #[tokio::test]
    async fn test_simple_binary_name_0_variants() -> Result<()> {
        use ristretto_classfile::{ClassFile, ConstantPool, JAVA_17};

        let (_vm, thread) = crate::test::java17_thread().await?;
        // get_simple_binary_name_0: hidden, empty trailing $, anon $1, local $1Local, inner $Inner
        let mut hcp = ConstantPool::default();
        let h_this = hcp.add_class("com/test/Hid$Inner")?;
        let h_sup = hcp.add_class("java/lang/Object")?;
        let hidden = Class::from_hidden_with_options(
            None,
            ClassFile {
                version: JAVA_17,
                constant_pool: hcp,
                this_class: h_this,
                super_class: h_sup,
                ..Default::default()
            },
            1,
            false,
        )?;
        let h_mirror = hidden.to_object(&thread).await?;
        assert_eq!(
            get_simple_binary_name_0(thread.clone(), Parameters::new(vec![h_mirror])).await?,
            Some(Value::Object(None))
        );
        for (name, expected) in [
            ("com/test/Outer$", None),
            ("com/test/Outer$1", None),
            ("com/test/Outer$1Local", Some("Local")),
            ("com/test/Outer$Named", Some("Named")),
        ] {
            let mut ncp = ConstantPool::default();
            let tc = ncp.add_class(name)?;
            let sc = ncp.add_class("java/lang/Object")?;
            let c = Class::from(
                None,
                ClassFile {
                    version: JAVA_17,
                    constant_pool: ncp,
                    this_class: tc,
                    super_class: sc,
                    ..Default::default()
                },
            )?;
            let m = c.to_object(&thread).await?;
            let got = get_simple_binary_name_0(thread.clone(), Parameters::new(vec![m]))
                .await?
                .expect("result");
            match expected {
                Some(exp) => assert_eq!(got.as_string()?, exp),
                None => assert!(got.is_null()),
            }
        }
        Ok(())
    }

    fn as_bo(v: &Value) -> Result<BorrowedObject<'_>> {
        if let Value::Object(Some(gc_obj)) = v {
            Ok(BorrowedObject::from_gc_object(gc_obj))
        } else {
            Err(InternalError("expected object".to_string()))
        }
    }

    #[tokio::test]
    async fn test_introspection_fast_paths() -> Result<()> {
        let (_vm, thread) = crate::test::java21_thread().await?;
        let obj_m = thread
            .class("java/lang/Object")
            .await?
            .to_object(&thread)
            .await?;
        let str_m = thread
            .class("java/lang/String")
            .await?
            .to_object(&thread)
            .await?;
        let int_m = thread.class("int").await?.to_object(&thread).await?;
        let arr_m = thread.class("[I").await?.to_object(&thread).await?;
        let iface_m = thread
            .class("java/lang/Runnable")
            .await?
            .to_object(&thread)
            .await?;

        // Empty args return Ok(None) on all fast paths
        assert!(get_modifiers_fast(&thread, &[])?.is_none());
        assert!(get_superclass_fast(&thread, &[])?.is_none());
        assert!(is_array_fast(&thread, &[])?.is_none());
        assert!(is_assignable_from_fast(&thread, &[])?.is_none());
        assert!(is_hidden_fast(&thread, &[])?.is_none());
        assert!(is_instance_fast(&thread, &[])?.is_none());
        assert!(is_interface_fast(&thread, &[])?.is_none());
        assert!(is_primitive_fast(&thread, &[])?.is_none());

        // Valid fast path invocations
        assert!(
            get_modifiers_fast(&thread, &[BorrowedValue::Object(Some(as_bo(&str_m)?))])?.is_some()
        );
        assert!(matches!(
            get_superclass_fast(&thread, &[BorrowedValue::Object(Some(as_bo(&int_m)?))])?,
            Some(BorrowedReturn::Null)
        ));
        assert!(matches!(
            get_superclass_fast(&thread, &[BorrowedValue::Object(Some(as_bo(&obj_m)?))])?,
            Some(BorrowedReturn::Null)
        ));
        assert!(matches!(
            get_superclass_fast(&thread, &[BorrowedValue::Object(Some(as_bo(&str_m)?))])?,
            Some(BorrowedReturn::PinnedHeader(_))
        ));
        assert!(matches!(
            is_array_fast(&thread, &[BorrowedValue::Object(Some(as_bo(&arr_m)?))])?,
            Some(BorrowedReturn::Int(1))
        ));
        assert!(matches!(
            is_interface_fast(&thread, &[BorrowedValue::Object(Some(as_bo(&iface_m)?))])?,
            Some(BorrowedReturn::Int(1))
        ));
        assert!(matches!(
            is_primitive_fast(&thread, &[BorrowedValue::Object(Some(as_bo(&int_m)?))])?,
            Some(BorrowedReturn::Int(1))
        ));
        assert!(matches!(
            is_hidden_fast(&thread, &[BorrowedValue::Object(Some(as_bo(&str_m)?))])?,
            Some(BorrowedReturn::Int(0))
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_assignable_and_instance_fast_paths() -> Result<()> {
        let (_vm, thread) = crate::test::java21_thread().await?;
        let obj_m = thread
            .class("java/lang/Object")
            .await?
            .to_object(&thread)
            .await?;
        let str_m = thread
            .class("java/lang/String")
            .await?
            .to_object(&thread)
            .await?;
        let int_m = thread.class("int").await?.to_object(&thread).await?;
        let str_inst = "abc".to_object(&thread).await?;
        assert!(
            is_assignable_from_fast(
                &thread,
                &[
                    BorrowedValue::Object(Some(as_bo(&obj_m)?)),
                    BorrowedValue::Object(None),
                ],
            )
            .is_err()
        );
        assert!(matches!(
            is_assignable_from_fast(
                &thread,
                &[
                    BorrowedValue::Object(Some(as_bo(&int_m)?)),
                    BorrowedValue::Object(Some(as_bo(&int_m)?)),
                ],
            )?,
            Some(BorrowedReturn::Int(1))
        ));
        assert!(matches!(
            is_assignable_from_fast(
                &thread,
                &[
                    BorrowedValue::Object(Some(as_bo(&obj_m)?)),
                    BorrowedValue::Object(Some(as_bo(&str_m)?)),
                ],
            )?,
            Some(BorrowedReturn::Int(1))
        ));
        assert!(matches!(
            is_instance_fast(
                &thread,
                &[
                    BorrowedValue::Object(Some(as_bo(&obj_m)?)),
                    BorrowedValue::Object(None),
                ],
            )?,
            Some(BorrowedReturn::Int(0))
        ));
        assert!(matches!(
            is_instance_fast(
                &thread,
                &[
                    BorrowedValue::Object(Some(as_bo(&int_m)?)),
                    BorrowedValue::Object(Some(as_bo(&str_inst)?)),
                ],
            )?,
            Some(BorrowedReturn::Int(0))
        ));
        assert!(matches!(
            is_instance_fast(
                &thread,
                &[
                    BorrowedValue::Object(Some(as_bo(&obj_m)?)),
                    BorrowedValue::Object(Some(as_bo(&str_inst)?)),
                ],
            )?,
            Some(BorrowedReturn::Int(1))
        ));
        // Slow is_instance with non-object Value
        assert_eq!(
            is_instance(thread, Parameters::new(vec![obj_m, Value::Int(5)])).await?,
            Some(Value::from(false))
        );
        Ok(())
    }
}
