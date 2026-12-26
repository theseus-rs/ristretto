use super::resolution::resolve;
use super::{LookupModeFlags, MemberNameFlags};
use crate::java::lang::class::{get_class, get_class_name, get_class_no_init};
use crate::jdk::internal::misc::r#unsafe::STATIC_FIELD_OFFSET_MASK;
use ristretto_classfile::VersionSpecification::{Any, LessThanOrEqual};
use ristretto_classfile::{
    CLASS_INITIALIZER_NAME, CONSTRUCTOR_NAME, FieldAccessFlags, FieldType, JAVA_17,
    MethodAccessFlags, ReferenceKind,
};
use ristretto_classloader::{Class, FlatReference, FlatReferenceMut, Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::InternalError;
use ristretto_types::JavaError::NoSuchFieldError;
use ristretto_types::{JavaObject, Parameters, Result, Thread, VM};
use std::sync::Arc;

#[intrinsic_method(
    "java/lang/invoke/MethodHandleNatives.expand(Ljava/lang/invoke/MemberName;)V",
    Any
)]
pub async fn expand<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let member_name = parameters.pop()?;
    resolve(thread, member_name, None, &LookupModeFlags::empty(), false).await?;
    Ok(None)
}

#[intrinsic_method(
    "java/lang/invoke/MethodHandleNatives.getMemberVMInfo(Ljava/lang/invoke/MemberName;)Ljava/lang/Object;",
    Any
)]
pub async fn get_member_vm_info<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let member_name = parameters.pop()?;
    let (vmindex, flags) = {
        let member_name_ref = member_name.as_object_ref()?;
        let vmindex = member_name_ref.value("vmindex")?;
        let flags = member_name_ref.value("flags")?;
        (vmindex, flags)
    };

    let vmindex = vmindex.to_object(&thread).await?;
    let flags = flags.to_object(&thread).await?;
    let object_array_class = thread.class("[Ljava/lang/Object;").await?;
    let values = vec![vmindex, flags];
    let reference = Reference::try_from((object_array_class, values))?;
    let array = Value::try_new_object_async(thread.vm()?.garbage_collector(), reference).await?;
    Ok(Some(array))
}

/// Recursively collects all interfaces implemented by a class.
///
/// This includes directly implemented interfaces and all superinterfaces.
fn collect_interfaces(class: &Arc<Class>, result: &mut Vec<Arc<Class>>) -> Result<()> {
    let interfaces = class.interfaces()?;
    for interface in interfaces {
        // Avoid duplicates
        if !result.iter().any(|c| Arc::ptr_eq(c, &interface)) {
            result.push(interface.clone());
            // Recursively collect superinterfaces
            collect_interfaces(&interface, result)?;
        }
    }
    // Also collect interfaces from parent class
    if let Some(parent) = class.parent()? {
        collect_interfaces(&parent, result)?;
    }
    Ok(())
}

#[intrinsic_method(
    "java/lang/invoke/MethodHandleNatives.getMembers(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/String;ILjava/lang/Class;I[Ljava/lang/invoke/MemberName;)I",
    LessThanOrEqual(JAVA_17)
)]
#[expect(clippy::too_many_lines)]
pub async fn get_members<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let results = parameters.pop()?;
    let skip = parameters.pop_int()?;
    let _caller = parameters.pop()?;
    let match_flags = parameters.pop_int()?;
    let match_sig = parameters.pop()?;
    let match_name = parameters.pop()?;
    let defc = parameters.pop()?;

    let class = get_class(&thread, &defc).await?;
    let match_name = if match_name.is_null() {
        None
    } else {
        Some(match_name.as_string()?)
    };
    let match_sig = if match_sig.is_null() {
        None
    } else {
        Some(match_sig.as_string()?)
    };

    let match_flags = MemberNameFlags::from_bits_truncate(match_flags);

    let mut members = Vec::new();
    let mut classes_to_search = Vec::new();
    classes_to_search.push(class.clone());

    // An interface search also visits the superclass chain.
    if match_flags.intersects(MemberNameFlags::SUPERCLASSES | MemberNameFlags::INTERFACES) {
        let mut current_class = class.clone();
        while let Some(parent) = current_class.parent()? {
            classes_to_search.push(parent.clone());
            current_class = parent;
        }
    }

    // Add interfaces to search if INTERFACES flag is set
    if match_flags.contains(MemberNameFlags::INTERFACES) {
        collect_interfaces(&class, &mut classes_to_search)?;
    }

    for class in classes_to_search {
        if match_flags.contains(MemberNameFlags::IS_FIELD) {
            for field in class.declared_fields() {
                if let Some(name) = &match_name
                    && field.name() != name
                {
                    continue;
                }
                let descriptor = field.field_type().descriptor();
                if let Some(sig) = &match_sig
                    && descriptor != *sig
                {
                    continue;
                }
                let reference_kind = if field.access_flags().contains(FieldAccessFlags::STATIC) {
                    ReferenceKind::GetStatic
                } else {
                    ReferenceKind::GetField
                };
                members.push((
                    class.clone(),
                    field.name().to_string(),
                    descriptor,
                    field.access_flags().bits(),
                    MemberNameFlags::IS_FIELD,
                    reference_kind,
                ));
            }
        }

        if match_flags.contains(MemberNameFlags::IS_METHOD)
            || match_flags.contains(MemberNameFlags::IS_CONSTRUCTOR)
        {
            for method in class.methods() {
                let method_name = method.name();
                let flags = if method_name == CONSTRUCTOR_NAME {
                    if !match_flags.contains(MemberNameFlags::IS_CONSTRUCTOR) {
                        continue;
                    }
                    MemberNameFlags::IS_CONSTRUCTOR
                } else {
                    if !match_flags.contains(MemberNameFlags::IS_METHOD) {
                        continue;
                    }
                    if method_name == CLASS_INITIALIZER_NAME {
                        continue;
                    }
                    MemberNameFlags::IS_METHOD
                };

                if let Some(name) = &match_name
                    && method_name != name
                {
                    continue;
                }
                if let Some(sig) = &match_sig
                    && method.descriptor() != sig
                {
                    continue;
                }
                let reference_kind = if flags.contains(MemberNameFlags::IS_CONSTRUCTOR) {
                    ReferenceKind::NewInvokeSpecial
                } else if method.access_flags().contains(MethodAccessFlags::STATIC) {
                    ReferenceKind::InvokeStatic
                } else if method.access_flags().contains(MethodAccessFlags::PRIVATE) {
                    ReferenceKind::InvokeSpecial
                } else if class.is_interface() {
                    ReferenceKind::InvokeInterface
                } else {
                    ReferenceKind::InvokeVirtual
                };
                members.push((
                    class.clone(),
                    method_name.to_string(),
                    method.descriptor().to_string(),
                    method.access_flags().bits(),
                    flags,
                    reference_kind,
                ));
            }
        }
    }

    let results_len = {
        let results_guard = results.as_reference()?;
        match &*results_guard {
            FlatReference::Array(arr) => arr.len(),
            _ => return Err(InternalError("results is not an array".to_string())),
        }
    };

    let skip = usize::try_from(skip).unwrap_or(0);
    // The Java factory requests another page when the remaining count exceeds its buffer.
    let remaining = members.len().saturating_sub(skip);
    let mut resolved_members = Vec::new();

    for (class, name, descriptor, modifiers, flags, reference_kind) in
        members.into_iter().skip(skip).take(results_len)
    {
        let class_val = class.to_object(&thread).await?;
        let name_val = name.to_object(&thread).await?;
        let type_val = descriptor.to_object(&thread).await?;
        let reference_kind =
            i32::from(reference_kind.kind()) << MemberNameFlags::REFERENCE_KIND_SHIFT.bits();
        let flags_val = Value::Int(i32::from(modifiers) | flags.bits() | reference_kind);
        resolved_members.push((class_val, name_val, type_val, flags_val));
    }

    let mut results_guard = results.as_reference_mut()?;
    let FlatReferenceMut::Array(results_array) = &mut *results_guard else {
        return Err(InternalError("results is not an array".to_string()));
    };

    for (index, (class_val, name_val, type_val, flags_val)) in
        resolved_members.into_iter().enumerate()
    {
        if let Some(Value::Object(Some(member_name_ref))) = results_array.get(index) {
            let mut member_name = member_name_ref.as_reference_mut()?;
            if let FlatReferenceMut::Object(ref mut object) = member_name {
                object.set_value("clazz", class_val)?;
                object.set_value("name", name_val)?;
                object.set_value("type", type_val)?;
                object.set_value("flags", flags_val)?;
            }
        }
    }

    Ok(Some(Value::Int(i32::try_from(remaining)?)))
}

#[intrinsic_method(
    "java/lang/invoke/MethodHandleNatives.init(Ljava/lang/invoke/MemberName;Ljava/lang/Object;)V",
    Any
)]
pub async fn init<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let ref_object = parameters.pop()?;
    let member_name = parameters.pop()?;

    if ref_object.is_null() {
        return Ok(None);
    }

    let ref_class_name = {
        let ref_object = ref_object.as_object_ref()?;
        ref_object.class().name().to_string()
    };

    match ref_class_name.as_str() {
        "java/lang/reflect/Method" => {
            init_from_method(&thread, member_name, ref_object).await?;
        }
        "java/lang/reflect/Constructor" => {
            init_from_constructor(&thread, member_name, ref_object).await?;
        }
        "java/lang/reflect/Field" => {
            init_from_field(&thread, &member_name, &ref_object)?;
        }
        _ => {
            // Unknown ref type, leave MemberName uninitialized
        }
    }

    Ok(None)
}

/// Initializes a `MemberName` from a java.lang.reflect.Method object.
async fn init_from_method<T: Thread + 'static>(
    thread: &T,
    member_name: Value,
    method_ref: Value,
) -> Result<()> {
    let (clazz, name, modifiers, parameter_types, return_type) = {
        let method_object = method_ref.as_object_ref()?;
        let clazz = method_object.value("clazz")?;
        let name = method_object.value("name")?;
        let modifiers = method_object.value("modifiers")?.as_i32()?;
        let parameter_types = method_object.value("parameterTypes")?;
        let return_type = method_object.value("returnType")?;
        (clazz, name, modifiers, parameter_types, return_type)
    };

    // Build the method type from parameter and return types
    let method_type_class = thread.class("java.lang.invoke.MethodType").await?;
    let method_type = if parameter_types.is_null() {
        let method = method_type_class.try_get_method(
            "methodType",
            "(Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
        )?;
        thread
            .try_execute(&method_type_class, &method, &[return_type])
            .await?
    } else {
        let method = method_type_class.try_get_method(
            "methodType",
            "(Ljava/lang/Class;[Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
        )?;
        thread
            .try_execute(&method_type_class, &method, &[return_type, parameter_types])
            .await?
    };

    let declaring_class = get_class_no_init(thread, &clazz).await?;
    let is_static = (modifiers & i32::from(MethodAccessFlags::STATIC.bits())) != 0;
    let is_private = (modifiers & i32::from(MethodAccessFlags::PRIVATE.bits())) != 0;
    let is_constructor = name.as_string().is_ok_and(|n| n == CONSTRUCTOR_NAME);
    let reference_kind = i32::from(if is_static {
        ReferenceKind::InvokeStatic.kind()
    } else if is_private || is_constructor {
        ReferenceKind::InvokeSpecial.kind()
    } else if declaring_class.is_interface() {
        ReferenceKind::InvokeInterface.kind()
    } else {
        ReferenceKind::InvokeVirtual.kind()
    });
    let flags = MemberNameFlags::IS_METHOD.bits()
        | modifiers
        | (reference_kind << MemberNameFlags::REFERENCE_KIND_SHIFT.bits());

    let mut member_name_object = member_name.as_object_mut()?;
    member_name_object.set_value("clazz", clazz)?;
    member_name_object.set_value("name", name)?;
    member_name_object.set_value("type", method_type)?;
    member_name_object.set_value("flags", Value::Int(flags))?;

    Ok(())
}

/// Initializes a `MemberName` from a java.lang.reflect.Constructor object.
async fn init_from_constructor<T: Thread + 'static>(
    thread: &T,
    member_name: Value,
    constructor_ref: Value,
) -> Result<()> {
    let (clazz, modifiers, parameter_types) = {
        let constructor_object = constructor_ref.as_object_ref()?;
        let clazz = constructor_object.value("clazz")?;
        let modifiers = constructor_object.value("modifiers")?.as_i32()?;
        let parameter_types = constructor_object.value("parameterTypes")?;
        (clazz, modifiers, parameter_types)
    };

    // Constructor name is always "<init>"
    let name = CONSTRUCTOR_NAME.to_object(thread).await?;

    // Return type is void
    let void_class = thread.class("void").await?;
    let return_type = void_class.to_object(thread).await?;

    // Build the method type from parameter and return types
    let method_type_class = thread.class("java.lang.invoke.MethodType").await?;
    let method_type = if parameter_types.is_null() {
        let method = method_type_class.try_get_method(
            "methodType",
            "(Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
        )?;
        thread
            .try_execute(&method_type_class, &method, &[return_type])
            .await?
    } else {
        let method = method_type_class.try_get_method(
            "methodType",
            "(Ljava/lang/Class;[Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
        )?;
        thread
            .try_execute(&method_type_class, &method, &[return_type, parameter_types])
            .await?
    };

    // REF_newInvokeSpecial = 8 for constructors
    let flags = MemberNameFlags::IS_CONSTRUCTOR.bits() | modifiers | (8 << 24);

    let mut member_name_object = member_name.as_object_mut()?;
    member_name_object.set_value("clazz", clazz)?;
    member_name_object.set_value("name", name)?;
    member_name_object.set_value("type", method_type)?;
    member_name_object.set_value("flags", Value::Int(flags))?;

    Ok(())
}

/// Initializes a `MemberName` from a java.lang.reflect.Field object.
fn init_from_field<T: Thread + 'static>(
    _thread: &T,
    member_name: &Value,
    field_ref: &Value,
) -> Result<()> {
    let (clazz, name, field_type, modifiers) = {
        let field_object = field_ref.as_object_ref()?;
        let clazz = field_object.value("clazz")?;
        let name = field_object.value("name")?;
        let field_type = field_object.value("type")?;
        let modifiers = field_object.value("modifiers")?.as_i32()?;
        (clazz, name, field_type, modifiers)
    };

    // Default to getField/getStatic based on static modifier
    let is_static = (modifiers & i32::from(FieldAccessFlags::STATIC.bits())) != 0;
    let ref_kind = i32::from(if is_static {
        ReferenceKind::GetStatic.kind()
    } else {
        ReferenceKind::GetField.kind()
    });
    let flags = MemberNameFlags::IS_FIELD.bits() | modifiers | (ref_kind << 24);

    let mut member_name_object = member_name.as_object_mut()?;
    member_name_object.set_value("clazz", clazz)?;
    member_name_object.set_value("name", name)?;
    member_name_object.set_value("type", field_type)?;
    member_name_object.set_value("flags", Value::Int(flags))?;

    Ok(())
}

pub(super) fn member_field_type(mirror: &Value) -> Result<Option<FieldType>> {
    if mirror.is_null() {
        return Ok(None);
    }
    let descriptor = if mirror.as_object_ref()?.class().name() == "java/lang/String" {
        mirror.as_string()?
    } else {
        Class::convert_to_descriptor(&get_class_name(&*mirror.as_object_ref()?)?)
    };
    Ok(Some(FieldType::parse(&descriptor)?))
}

pub(crate) async fn member_field_offset<T: Thread + 'static>(
    thread: &T,
    member: &Value,
    is_static: bool,
) -> Result<i64> {
    let (owner, name, ty) = {
        let member = member.as_object_ref()?;
        let index = member.value("vmindex")?;
        if !index.is_null() {
            return Ok(index.as_i64()?);
        }
        (
            member.value("clazz")?,
            member.value("name")?.as_string()?,
            member.value("type")?,
        )
    };
    // Members created by reflection or enumeration can lack a cached offset.
    let class = get_class_no_init(thread, &owner).await?;
    let Some((declaring, field)) = class.resolve_field(&name, member_field_type(&ty)?.as_ref())?
    else {
        return Err(NoSuchFieldError(name).into());
    };
    let offset = if is_static {
        declaring.field_storage_slot(&field)?
    } else {
        declaring.field_byte_offset_for(&field)?
    };
    Ok(i64::try_from(offset)?)
}

#[intrinsic_method(
    "java/lang/invoke/MethodHandleNatives.objectFieldOffset(Ljava/lang/invoke/MemberName;)J",
    Any
)]
pub async fn object_field_offset<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let member_name = parameters.pop()?;
    let offset = member_field_offset(&*thread, &member_name, false).await?;
    Ok(Some(Value::Long(offset)))
}

#[intrinsic_method(
    "java/lang/invoke/MethodHandleNatives.staticFieldBase(Ljava/lang/invoke/MemberName;)Ljava/lang/Object;",
    Any
)]
pub fn static_field_base<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let member_name = parameters.pop()?;
    let member_name = member_name.as_object_ref()?;
    let class = member_name.value("clazz")?;
    Ok(Some(class))
}

#[intrinsic_method(
    "java/lang/invoke/MethodHandleNatives.staticFieldOffset(Ljava/lang/invoke/MemberName;)J",
    Any
)]
pub async fn static_field_offset<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let member_name = parameters.pop()?;
    let offset = member_field_offset(&*thread, &member_name, true).await?;
    // Mark this as a static field offset by setting the high bit
    let offset = offset | STATIC_FIELD_OFFSET_MASK;
    Ok(Some(Value::Long(offset)))
}
