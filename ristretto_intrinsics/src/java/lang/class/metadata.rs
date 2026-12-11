use super::members::get_exceptions;
use super::{get_class_no_init, resolve_referenced_class};
use byteorder::{BigEndian, WriteBytesExt};
use ristretto_classfile::VersionSpecification::{
    Any, GreaterThan, GreaterThanOrEqual, LessThanOrEqual,
};
use ristretto_classfile::attributes::Attribute;
use ristretto_classfile::{ClassAccessFlags, FieldType, JAVA_8, JAVA_11, JAVA_17, JavaStr};
use ristretto_classloader::{Class, Object, Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::{JavaObject, Parameters, Result, Thread, VM};
use std::sync::Arc;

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
            if host_class.is_array()
                || host_class.is_primitive()
                || !class.same_runtime_package(&host_class)?
            {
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
    let vm = thread.vm()?;
    // JDK 11 fails with NoClassDefFoundError/LinkageError on missing or invalid NestMembers;
    // JDK 15+ (JDK-8238358) silently omits unresolvable or invalid members.
    let strict_nest_members = vm.java_major_version() <= JAVA_11.java();
    let class_file = class.class_file();
    let mut members = Vec::new();
    members.push(object.clone());

    for attribute in &class_file.attributes {
        if let Attribute::NestMembers { class_indexes, .. } = attribute {
            let constant_pool = &class_file.constant_pool;
            for class_index in class_indexes {
                let class_name = constant_pool.try_get_class(*class_index)?;
                let member_class = match resolve_referenced_class(&thread, &class, class_name).await
                {
                    Ok(member_class) => member_class,
                    Err(error) => {
                        if strict_nest_members {
                            return Err(error);
                        }
                        continue;
                    }
                };
                if !strict_nest_members
                    && (member_class.is_array()
                        || member_class.is_primitive()
                        || !class.same_runtime_package(&member_class)?)
                {
                    continue;
                }
                let member_object = member_class.to_object(&thread).await?;
                members.push(member_object);
            }
        }
    }

    let class_array = thread.class("[Ljava/lang/Class;").await?;
    let reference = Reference::try_from((class_array, members))?;
    let members_array = Value::try_new_object_async(vm.garbage_collector(), reference).await?;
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
                let type_class = resolve_referenced_class(
                    &thread,
                    &class,
                    &JavaStr::cow_from_str(&type_class_name),
                )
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
        let return_type_class = resolve_referenced_class(
            thread,
            class,
            &JavaStr::cow_from_str(&return_type_class_name),
        )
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
    if parent_class.name() != "java/lang/Record" {
        return Ok(Some(Value::from(false)));
    }
    let class_file = class.class_file();
    let is_record = class_file.access_flags.contains(ClassAccessFlags::FINAL)
        && class_file
            .attributes
            .iter()
            .any(|attribute| matches!(attribute, Attribute::Record { .. }));
    Ok(Some(Value::from(is_record)))
}
