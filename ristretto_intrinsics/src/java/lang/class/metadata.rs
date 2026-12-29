use super::members::get_exceptions;
use super::{get_class_no_init, resolve_referenced_class};
use byteorder::{BigEndian, WriteBytesExt};
use ristretto_classfile::VersionSpecification::{
    Any, GreaterThan, GreaterThanOrEqual, LessThanOrEqual,
};
use ristretto_classfile::attributes::Attribute;
use ristretto_classfile::{ClassAccessFlags, FieldType, JAVA_8, JAVA_15, JAVA_17, JavaStr};
use ristretto_classloader::{Class, Object, Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaError::IncompatibleClassChangeError;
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
    let class_file = class.current_class_file();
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

/// Resolve the validated nest host of `class` per JVMS §5.4.4 and JEP 181/371.
async fn resolve_nest_host<T: Thread + 'static>(
    thread: &Arc<T>,
    class: &Arc<Class>,
) -> Result<Arc<Class>> {
    if class.is_primitive() || class.is_array() {
        return Ok(class.clone());
    }
    if let Some(host) = class.dynamic_nest_host() {
        return Ok(host.clone());
    }
    if class.is_hidden() {
        return Ok(class.clone());
    }
    let class_file = class.current_class_file();
    for attribute in &class_file.attributes {
        if let Attribute::NestHost {
            host_class_index, ..
        } = attribute
        {
            let constant_pool = &class_file.constant_pool;
            let Ok(host_class_name) = constant_pool.try_get_class(*host_class_index) else {
                return Ok(class.clone());
            };
            if host_class_name.as_bytes().starts_with(b"[") {
                return Ok(class.clone());
            }
            let Ok(host_class) = thread.load_referenced_class(class, host_class_name).await else {
                return Ok(class.clone());
            };
            if host_class.is_primitive()
                || host_class.is_array()
                || !class.same_runtime_package(&host_class)?
            {
                return Ok(class.clone());
            }
            let host_file = host_class.current_class_file();
            let listed = Arc::ptr_eq(class, &host_class)
                || host_file.attributes.iter().any(|attr| {
                    if let Attribute::NestMembers { class_indexes, .. } = attr {
                        class_indexes.iter().any(|&idx| {
                            host_file
                                .constant_pool
                                .try_get_class(idx)
                                .is_ok_and(|member_name| member_name == class.java_name())
                        })
                    } else {
                        false
                    }
                });
            if !listed {
                return Ok(class.clone());
            }
            return Ok(host_class);
        }
    }
    Ok(class.clone())
}

#[intrinsic_method("java/lang/Class.getNestHost0()Ljava/lang/Class;", GreaterThan(JAVA_8))]
pub async fn get_nest_host_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let object = parameters.pop()?;
    let class = get_class_no_init(&thread, &object).await?;
    let host = resolve_nest_host(&thread, &class).await?;
    if Arc::ptr_eq(&host, &class) {
        return Ok(Some(object));
    }
    let host_class_object = host.to_object(&thread).await?;
    Ok(Some(host_class_object))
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
    let host = resolve_nest_host(&thread, &class).await?;
    let vm = thread.vm()?;
    // Java 15+ (JDK-8238358 / JDK-8254312) silently skips unresolvable or invalid NestMembers;
    // Java 11-14 throws LinkageError (NoClassDefFoundError / IncompatibleClassChangeError).
    let ignore_invalid = *vm.java_class_file_version() >= JAVA_15;
    let mut member_classes = vec![host.clone()];

    let host_file = host.current_class_file();
    for attribute in &host_file.attributes {
        if let Attribute::NestMembers { class_indexes, .. } = attribute {
            let constant_pool = &host_file.constant_pool;
            for &class_index in class_indexes {
                let class_name = match constant_pool.try_get_class(class_index) {
                    Ok(class_name) => class_name,
                    Err(error) => {
                        if ignore_invalid {
                            continue;
                        }
                        return Err(error.into());
                    }
                };
                if class_name.as_bytes().starts_with(b"[") {
                    if ignore_invalid {
                        continue;
                    }
                    return Err(IncompatibleClassChangeError(format!(
                        "Nest member {} is an array class",
                        class_name.to_str_lossy()
                    ))
                    .into());
                }
                let member_class = match resolve_referenced_class(&thread, &host, class_name).await
                {
                    Ok(member_class) => member_class,
                    Err(error) => {
                        if ignore_invalid {
                            continue;
                        }
                        return Err(error);
                    }
                };
                if member_class.is_primitive()
                    || member_class.is_array()
                    || !member_class.same_runtime_package(&host)?
                {
                    if ignore_invalid {
                        continue;
                    }
                    return Err(IncompatibleClassChangeError(format!(
                        "Type {} is not a nest member of {}",
                        member_class.name(),
                        host.name()
                    ))
                    .into());
                }
                if member_classes
                    .iter()
                    .any(|existing| Arc::ptr_eq(existing, &member_class))
                {
                    continue;
                }
                // Bidirectional validation: the member must declare `host` as its nest host.
                let member_host = resolve_nest_host(&thread, &member_class).await?;
                if !Arc::ptr_eq(&member_host, &host) {
                    if ignore_invalid {
                        continue;
                    }
                    return Err(IncompatibleClassChangeError(format!(
                        "Type {} is not a nest member of {}",
                        member_class.name(),
                        host.name()
                    ))
                    .into());
                }
                member_classes.push(member_class);
            }
        }
    }

    let mut members = Vec::with_capacity(member_classes.len());
    for member_class in &member_classes {
        members.push(member_class.to_object(&thread).await?);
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
    if class.is_array() || class.is_primitive() {
        return Ok(Some(Value::Object(None)));
    }
    let class_file = class.current_class_file();
    if class_file.access_flags.contains(ClassAccessFlags::FINAL) {
        return Ok(Some(Value::Object(None)));
    }
    let Some(class_indexes) = class_file.attributes.iter().find_map(|attr| match attr {
        Attribute::PermittedSubclasses { class_indexes, .. } => Some(class_indexes),
        _ => None,
    }) else {
        return Ok(Some(Value::Object(None)));
    };

    let mut permitted_classes: Vec<Arc<Class>> = Vec::with_capacity(class_indexes.len());
    for &index in class_indexes {
        let Ok(name) = class_file.constant_pool.try_get_class(index) else {
            continue;
        };
        // Load through the sealed class's defining loader without triggering `<clinit>`.
        let Ok(sub_class) = thread.load_referenced_class(&class, name).await else {
            continue;
        };
        if sub_class.is_array() || sub_class.is_primitive() {
            continue;
        }
        // Per JEP 409, retain only direct subclasses / subinterfaces of `class`.
        let is_direct_subtype = if class.is_interface() {
            sub_class
                .interfaces()?
                .iter()
                .any(|iface| Arc::ptr_eq(iface, &class))
        } else {
            sub_class
                .parent()?
                .is_some_and(|parent| Arc::ptr_eq(&parent, &class))
        };
        if !is_direct_subtype {
            continue;
        }
        if permitted_classes
            .iter()
            .any(|existing| Arc::ptr_eq(existing, &sub_class))
        {
            continue;
        }
        permitted_classes.push(sub_class);
    }

    let mut permitted = Vec::with_capacity(permitted_classes.len());
    for sub_class in &permitted_classes {
        permitted.push(sub_class.to_object(&thread).await?);
    }
    let class_array_class = thread.class("[Ljava/lang/Class;").await?;
    let reference = Reference::try_from((class_array_class, permitted))?;
    let array = Value::try_new_object_async(thread.vm()?.garbage_collector(), reference).await?;
    Ok(Some(array))
}

#[intrinsic_method("java/lang/Class.getRawAnnotations()[B", Any)]
pub async fn get_raw_annotations<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let object = parameters.pop()?;
    let class = get_class_no_init(&thread, &object).await?;
    let class_file = class.current_class_file();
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
    let class_file = class.current_class_file();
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
#[expect(clippy::too_many_lines)]
pub async fn get_record_components_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let gc = vm.garbage_collector();
    let object = parameters.pop()?;
    let class = get_class_no_init(&thread, &object).await?;
    if !is_valid_record(&class)? {
        return Ok(Some(Value::Object(None)));
    }
    let class_object = class.to_object(&thread).await?;
    let class_file = class.current_class_file();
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
                    let class_file = class.current_class_file();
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

/// Returns `true` if `class` is a valid Java record class: `final`, direct superclass
/// `java/lang/Record`, and declaring a `Record` classfile attribute (JVMS §4.7.30).
fn is_valid_record(class: &Class) -> Result<bool> {
    if class.is_array() || class.is_primitive() || class.is_interface() {
        return Ok(false);
    }
    let class_file = class.current_class_file();
    if !class_file.access_flags.contains(ClassAccessFlags::FINAL) {
        return Ok(false);
    }
    let Some(parent_class) = class.parent()? else {
        return Ok(false);
    };
    if parent_class.name() != "java/lang/Record" {
        return Ok(false);
    }
    let has_record_attribute = class_file
        .attributes
        .iter()
        .any(|attr| matches!(attr, Attribute::Record { .. }));
    Ok(has_record_attribute)
}

#[intrinsic_method("java/lang/Class.isRecord0()Z", GreaterThanOrEqual(JAVA_17))]
pub async fn is_record_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value = parameters.pop()?;
    let class = get_class_no_init(&thread, &value).await?;
    let is_record = is_valid_record(&class)?;
    Ok(Some(Value::from(is_record)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classfile::attributes::{
        Annotation, AnnotationElement, ParameterAnnotation, Record, TargetType, TypeAnnotation,
    };
    use ristretto_classfile::{
        ClassFile, ConstantPool, JAVA_11, Method, MethodAccessFlags, Version,
    };
    use ristretto_classloader::ClassLoader;

    #[expect(clippy::too_many_arguments)]
    fn make_class(
        loader: &Arc<ClassLoader>,
        version: Version,
        name: &str,
        super_name: &str,
        flags: ClassAccessFlags,
        mut cp: ConstantPool<'static>,
        methods: Vec<Method>,
        attributes: Vec<Attribute>,
    ) -> Result<Arc<Class>> {
        let this_class = cp.add_class(name)?;
        let super_class = cp.add_class(super_name)?;
        let cf = ClassFile {
            version,
            constant_pool: cp,
            access_flags: flags,
            this_class,
            super_class,
            methods,
            attributes,
            ..Default::default()
        };
        Ok(Class::from(Some(Arc::downgrade(loader)), cf)?)
    }

    #[tokio::test]
    async fn test_resolve_nest_host_and_get_nest_host_0() -> Result<()> {
        let (vm, thread) = crate::test::java17_thread().await?;
        let boot = vm.class_loader().read().await.clone();

        // Primitive & array return self
        let int_cls = thread.class("int").await?;
        assert!(Arc::ptr_eq(
            &resolve_nest_host(&thread, &int_cls).await?,
            &int_cls
        ));
        let arr_cls = thread.class("[Ljava/lang/String;").await?;
        assert!(Arc::ptr_eq(
            &resolve_nest_host(&thread, &arr_cls).await?,
            &arr_cls
        ));

        // Hidden class with and without dynamic nest host
        let str_cls = thread.class("java/lang/String").await?;
        let mut hcp = ConstantPool::default();
        let h_this = hcp.add_class("com/nest/Hidden")?;
        let h_sup = hcp.add_class("java/lang/Object")?;
        let h_cf = ClassFile {
            version: JAVA_17,
            constant_pool: hcp,
            this_class: h_this,
            super_class: h_sup,
            ..Default::default()
        };
        let hidden = Class::from_hidden_with_options(Some(Arc::downgrade(&boot)), h_cf, 1, false)?;
        assert!(Arc::ptr_eq(
            &resolve_nest_host(&thread, &hidden).await?,
            &hidden
        ));
        hidden.set_dynamic_nest_host(str_cls.clone())?;
        assert!(Arc::ptr_eq(
            &resolve_nest_host(&thread, &hidden).await?,
            &str_cls
        ));

        // Invalid NestHost attributes (bad cp index, array name, missing class, wrong pkg, unreciprocated)
        let host_unlisted = make_class(
            &boot,
            JAVA_17,
            "com/nest/UnlistedHost",
            "java/lang/Object",
            ClassAccessFlags::PUBLIC,
            ConstantPool::default(),
            Vec::new(),
            Vec::new(),
        )?;
        boot.register(host_unlisted).await?;
        for (cls_name, host_target, bad_idx) in [
            ("com/nest/BadIdx", None, true),
            ("com/nest/ArrHost", Some("[Ljava/lang/String;"), false),
            ("com/nest/MissingHost", Some("com/nest/DoesNotExist"), false),
            ("com/nest/WrongPkg", Some("java/lang/String"), false),
            ("com/nest/NotListed", Some("com/nest/UnlistedHost"), false),
        ] {
            let mut cp = ConstantPool::default();
            let attr_name = cp.add_utf8("NestHost")?;
            let host_idx = if bad_idx {
                cp.add_integer(1)?
            } else {
                cp.add_class(host_target.expect("host name"))?
            };
            let member = make_class(
                &boot,
                JAVA_17,
                cls_name,
                "java/lang/Object",
                ClassAccessFlags::PUBLIC,
                cp,
                Vec::new(),
                vec![Attribute::NestHost {
                    name_index: attr_name,
                    host_class_index: host_idx,
                }],
            )?;
            let mirror = member.to_object(&thread).await?;
            let got = get_nest_host_0(thread.clone(), Parameters::new(vec![mirror]))
                .await?
                .expect("host mirror");
            assert_eq!(get_class_no_init(&thread, &got).await?.name(), cls_name);
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_get_nest_host_0_valid_bidirectional() -> Result<()> {
        let (vm, thread) = crate::test::java17_thread().await?;
        let boot = vm.class_loader().read().await.clone();

        // Valid bidirectional nest host + member
        let mut h_cp = ConstantPool::default();
        let nm_name = h_cp.add_utf8("NestMembers")?;
        let m_idx = h_cp.add_class("com/nest/GoodMember")?;
        let good_host = make_class(
            &boot,
            JAVA_17,
            "com/nest/GoodHost",
            "java/lang/Object",
            ClassAccessFlags::PUBLIC,
            h_cp,
            Vec::new(),
            vec![Attribute::NestMembers {
                name_index: nm_name,
                class_indexes: vec![m_idx],
            }],
        )?;
        boot.register(good_host).await?;
        let mut m_cp = ConstantPool::default();
        let host_attr_name = m_cp.add_utf8("NestHost")?;
        let h_idx = m_cp.add_class("com/nest/GoodHost")?;
        let good_member = make_class(
            &boot,
            JAVA_17,
            "com/nest/GoodMember",
            "java/lang/Object",
            ClassAccessFlags::PUBLIC,
            m_cp,
            Vec::new(),
            vec![Attribute::NestHost {
                name_index: host_attr_name,
                host_class_index: h_idx,
            }],
        )?;
        let member_mirror = good_member.to_object(&thread).await?;
        let resolved = get_nest_host_0(thread.clone(), Parameters::new(vec![member_mirror]))
            .await?
            .expect("host");
        assert_eq!(
            get_class_no_init(&thread, &resolved).await?.name(),
            "com/nest/GoodHost"
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_get_nest_members_0_java11_and_java17() -> Result<()> {
        // Java 11: strict errors on invalid NestMembers entries
        let (vm11, thread11) = crate::test::java11_thread().await?;
        let boot11 = vm11.class_loader().read().await.clone();
        let unrecip11 = make_class(
            &boot11,
            JAVA_11,
            "com/nest11/Unrecip",
            "java/lang/Object",
            ClassAccessFlags::PUBLIC,
            ConstantPool::default(),
            Vec::new(),
            Vec::new(),
        )?;
        boot11.register(unrecip11).await?;

        for (name, target, bad_cp) in [
            ("com/nest11/H1", None, true),
            ("com/nest11/H2", Some("[I"), false),
            ("com/nest11/H3", Some("com/nest11/Missing"), false),
            ("com/nest11/H4", Some("java/lang/String"), false),
            ("com/nest11/H5", Some("com/nest11/Unrecip"), false),
        ] {
            let mut cp = ConstantPool::default();
            let nm_name = cp.add_utf8("NestMembers")?;
            let idx = if bad_cp {
                cp.add_integer(9)?
            } else {
                cp.add_class(target.expect("target"))?
            };
            let host = make_class(
                &boot11,
                JAVA_11,
                name,
                "java/lang/Object",
                ClassAccessFlags::PUBLIC,
                cp,
                Vec::new(),
                vec![Attribute::NestMembers {
                    name_index: nm_name,
                    class_indexes: vec![idx],
                }],
            )?;
            let mirror = host.to_object(&thread11).await?;
            assert!(
                get_nest_members_0(thread11.clone(), Parameters::new(vec![mirror]))
                    .await
                    .is_err()
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_get_nest_members_0_java17_ignores_invalid() -> Result<()> {
        // Java 17: ignores all invalid/duplicate entries, keeps host + valid bidirectional member
        let (vm17, thread17) = crate::test::java17_thread().await?;
        let boot17 = vm17.class_loader().read().await.clone();
        let unrecip17 = make_class(
            &boot17,
            JAVA_17,
            "com/nest17/Unrecip",
            "java/lang/Object",
            ClassAccessFlags::PUBLIC,
            ConstantPool::default(),
            Vec::new(),
            Vec::new(),
        )?;
        boot17.register(unrecip17).await?;
        let mut mcp = ConstantPool::default();
        let nh_name = mcp.add_utf8("NestHost")?;
        let h_idx = mcp.add_class("com/nest17/Host")?;
        let valid_m = make_class(
            &boot17,
            JAVA_17,
            "com/nest17/Valid",
            "java/lang/Object",
            ClassAccessFlags::PUBLIC,
            mcp,
            Vec::new(),
            vec![Attribute::NestHost {
                name_index: nh_name,
                host_class_index: h_idx,
            }],
        )?;
        boot17.register(valid_m).await?;

        let mut hcp = ConstantPool::default();
        let members_attr_name = hcp.add_utf8("NestMembers")?;
        let bad_idx = hcp.add_integer(1)?;
        let arr_idx = hcp.add_class("[I")?;
        let miss_idx = hcp.add_class("com/nest17/Missing")?;
        let pkg_idx = hcp.add_class("java/lang/String")?;
        let unrec_idx = hcp.add_class("com/nest17/Unrecip")?;
        let valid_idx = hcp.add_class("com/nest17/Valid")?;
        let host17 = make_class(
            &boot17,
            JAVA_17,
            "com/nest17/Host",
            "java/lang/Object",
            ClassAccessFlags::PUBLIC,
            hcp,
            Vec::new(),
            vec![Attribute::NestMembers {
                name_index: members_attr_name,
                class_indexes: vec![
                    bad_idx, arr_idx, miss_idx, pkg_idx, unrec_idx, valid_idx, valid_idx,
                ],
            }],
        )?;
        boot17.register(host17.clone()).await?;
        let mirror = host17.to_object(&thread17).await?;
        let arr = get_nest_members_0(thread17, Parameters::new(vec![mirror]))
            .await?
            .expect("members");
        let guard = arr.as_reference()?;
        let (_, elems) = guard.as_class_vec_ref()?;
        assert_eq!(elems.len(), 2);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_permitted_subclasses_0_and_raw_type_annotations() -> Result<()> {
        let (vm, thread) = crate::test::java17_thread().await?;
        let boot = vm.class_loader().read().await.clone();

        // Primitive, array, final, and non-sealed return null
        for cls_name in ["int", "[I", "java/lang/String", "java/lang/Object"] {
            let mirror = thread.class(cls_name).await?.to_object(&thread).await?;
            assert_eq!(
                get_permitted_subclasses_0(thread.clone(), Parameters::new(vec![mirror])).await?,
                Some(Value::Object(None))
            );
        }

        // Sealed class with mixed PermittedSubclasses entries
        let mut scp = ConstantPool::default();
        let ps_name = scp.add_utf8("PermittedSubclasses")?;
        let bad_idx = scp.add_integer(5)?;
        let miss_idx = scp.add_class("com/seal/Missing")?;
        let arr_idx = scp.add_class("[I")?;
        let non_dir_idx = scp.add_class("java/lang/String")?;
        let sub_idx = scp.add_class("com/seal/Sub")?;
        let sealed = make_class(
            &boot,
            JAVA_17,
            "com/seal/Base",
            "java/lang/Object",
            ClassAccessFlags::PUBLIC,
            scp,
            Vec::new(),
            vec![Attribute::PermittedSubclasses {
                name_index: ps_name,
                class_indexes: vec![bad_idx, miss_idx, arr_idx, non_dir_idx, sub_idx, sub_idx],
            }],
        )?;
        let sub = make_class(
            &boot,
            JAVA_17,
            "com/seal/Sub",
            "com/seal/Base",
            ClassAccessFlags::PUBLIC | ClassAccessFlags::FINAL,
            ConstantPool::default(),
            Vec::new(),
            Vec::new(),
        )?;
        sub.set_parent(Some(sealed.clone()))?;
        boot.register(sealed.clone()).await?;
        boot.register(sub).await?;

        let mirror = sealed.to_object(&thread).await?;
        let res = get_permitted_subclasses_0(thread.clone(), Parameters::new(vec![mirror]))
            .await?
            .expect("permitted");
        assert_eq!(res.as_reference()?.as_class_vec_ref()?.1.len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn test_sealed_interface_and_raw_type_annotations() -> Result<()> {
        let (vm, thread) = crate::test::java17_thread().await?;
        let boot = vm.class_loader().read().await.clone();

        // Sealed interface + RuntimeVisibleAnnotations + RuntimeVisibleTypeAnnotations
        let mut icp = ConstantPool::default();
        let ps_i = icp.add_utf8("PermittedSubclasses")?;
        let impl_idx = icp.add_class("com/seal/Impl")?;
        let rva_name = icp.add_utf8("RuntimeVisibleAnnotations")?;
        let type_ann_name = icp.add_utf8("RuntimeVisibleTypeAnnotations")?;
        let ann_ty = icp.add_utf8("Ljava/lang/Deprecated;")?;
        let iface = make_class(
            &boot,
            JAVA_17,
            "com/seal/Iface",
            "java/lang/Object",
            ClassAccessFlags::PUBLIC | ClassAccessFlags::INTERFACE | ClassAccessFlags::ABSTRACT,
            icp,
            Vec::new(),
            vec![
                Attribute::PermittedSubclasses {
                    name_index: ps_i,
                    class_indexes: vec![impl_idx],
                },
                Attribute::RuntimeVisibleAnnotations {
                    name_index: rva_name,
                    annotations: vec![Annotation {
                        type_index: ann_ty,
                        elements: Vec::new(),
                    }],
                },
                Attribute::RuntimeVisibleTypeAnnotations {
                    name_index: type_ann_name,
                    type_annotations: vec![TypeAnnotation {
                        target_type: TargetType::Empty { target_type: 19 },
                        type_path: Vec::new(),
                        type_index: ann_ty,
                        elements: Vec::new(),
                    }],
                },
            ],
        )?;
        let mut imp_cp = ConstantPool::default();
        let imp_this = imp_cp.add_class("com/seal/Impl")?;
        let imp_sup = imp_cp.add_class("java/lang/Object")?;
        let imp_iface = imp_cp.add_class("com/seal/Iface")?;
        let imp = Class::from(
            Some(Arc::downgrade(&boot)),
            ClassFile {
                version: JAVA_17,
                constant_pool: imp_cp,
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::FINAL,
                this_class: imp_this,
                super_class: imp_sup,
                interfaces: vec![imp_iface],
                ..Default::default()
            },
        )?;
        imp.set_interfaces(vec![iface.clone()])?;
        boot.register(iface.clone()).await?;
        boot.register(imp).await?;

        let imirror = iface.to_object(&thread).await?;
        let ires =
            get_permitted_subclasses_0(thread.clone(), Parameters::new(vec![imirror.clone()]))
                .await?
                .expect("iface permitted");
        assert_eq!(ires.as_reference()?.as_class_vec_ref()?.1.len(), 1);
        let raw_ann = get_raw_annotations(thread.clone(), Parameters::new(vec![imirror.clone()]))
            .await?
            .expect("raw ann");
        assert!(!raw_ann.as_byte_vec_ref()?.is_empty());
        let raw_type_ann = get_raw_type_annotations(thread, Parameters::new(vec![imirror]))
            .await?
            .expect("raw type ann");
        assert!(!raw_type_ann.as_byte_vec_ref()?.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn test_is_record_0_and_get_record_components_0() -> Result<()> {
        let (vm, thread) = crate::test::java17_thread().await?;
        let boot = vm.class_loader().read().await.clone();

        // Non-record classes return false / null
        for cls_name in [
            "int",
            "[I",
            "java/lang/Runnable",
            "java/lang/Object",
            "java/lang/String",
        ] {
            let mirror = thread.class(cls_name).await?.to_object(&thread).await?;
            assert_eq!(
                is_record_0(thread.clone(), Parameters::new(vec![mirror.clone()])).await?,
                Some(Value::from(false))
            );
            assert_eq!(
                get_record_components_0(thread.clone(), Parameters::new(vec![mirror])).await?,
                Some(Value::Object(None))
            );
        }

        // Valid final Record subclass with rich component & accessor attributes
        let rec_cls = build_test_record_class(&thread, &boot).await?;
        let mirror = rec_cls.to_object(&thread).await?;
        assert_eq!(
            is_record_0(thread.clone(), Parameters::new(vec![mirror.clone()])).await?,
            Some(Value::from(true))
        );
        let comps = get_record_components_0(thread, Parameters::new(vec![mirror]))
            .await?
            .expect("components");
        let guard = comps.as_reference()?;
        let (_, elems) = guard.as_class_vec_ref()?;
        assert_eq!(elems.len(), 2);
        Ok(())
    }

    fn build_record_methods(
        cp: &mut ConstantPool<'static>,
        comp_name: u16,
        comp_sig: u16,
        sig_attr: u16,
        rva_attr: u16,
        dep_attr: u16,
        ann_ty: u16,
    ) -> Result<Vec<Method>> {
        let param_ann_attr = cp.add_utf8("RuntimeVisibleParameterAnnotations")?;
        let ad_attr = cp.add_utf8("AnnotationDefault")?;
        let int_const = cp.add_integer(42)?;
        let other_name = cp.add_utf8("other")?;
        let acc_with_param = cp.add_utf8("(I)Ljava/lang/String;")?;
        let acc_wrong_ret = cp.add_utf8("()I")?;
        let acc_ok_desc = cp.add_utf8("()Ljava/lang/String;")?;
        Ok(vec![
            Method {
                access_flags: MethodAccessFlags::PUBLIC,
                name_index: other_name,
                descriptor_index: acc_wrong_ret,
                attributes: Vec::new(),
            },
            Method {
                access_flags: MethodAccessFlags::PUBLIC,
                name_index: comp_name,
                descriptor_index: acc_with_param,
                attributes: Vec::new(),
            },
            Method {
                access_flags: MethodAccessFlags::PUBLIC,
                name_index: comp_name,
                descriptor_index: acc_wrong_ret,
                attributes: Vec::new(),
            },
            Method {
                access_flags: MethodAccessFlags::PUBLIC,
                name_index: comp_name,
                descriptor_index: acc_ok_desc,
                attributes: vec![
                    Attribute::Signature {
                        name_index: sig_attr,
                        signature_index: comp_sig,
                    },
                    Attribute::RuntimeVisibleAnnotations {
                        name_index: rva_attr,
                        annotations: vec![Annotation {
                            type_index: ann_ty,
                            elements: Vec::new(),
                        }],
                    },
                    Attribute::RuntimeVisibleParameterAnnotations {
                        name_index: param_ann_attr,
                        parameter_annotations: vec![ParameterAnnotation {
                            annotations: Vec::new(),
                        }],
                    },
                    Attribute::AnnotationDefault {
                        name_index: ad_attr,
                        element: AnnotationElement::Int {
                            const_value_index: int_const,
                        },
                    },
                    Attribute::Deprecated {
                        name_index: dep_attr,
                    },
                ],
            },
        ])
    }

    async fn build_test_record_class<T: Thread + 'static>(
        thread: &Arc<T>,
        boot: &Arc<ClassLoader>,
    ) -> Result<Arc<Class>> {
        let record_base = thread.class("java/lang/Record").await?;
        let mut cp = ConstantPool::default();
        let rec_attr = cp.add_utf8("Record")?;
        let sig_attr = cp.add_utf8("Signature")?;
        let rva_attr = cp.add_utf8("RuntimeVisibleAnnotations")?;
        let type_ann_attr = cp.add_utf8("RuntimeVisibleTypeAnnotations")?;
        let dep_attr = cp.add_utf8("Deprecated")?;
        let ann_ty = cp.add_utf8("Ljava/lang/Deprecated;")?;
        let comp_name = cp.add_utf8("value")?;
        let comp_desc = cp.add_utf8("Ljava/lang/String;")?;
        let comp_sig = cp.add_utf8("Ljava/lang/String;")?;
        let miss_name = cp.add_utf8("missingAccessor")?;
        let miss_desc = cp.add_utf8("I")?;
        let methods = build_record_methods(
            &mut cp, comp_name, comp_sig, sig_attr, rva_attr, dep_attr, ann_ty,
        )?;
        let rec_cls = make_class(
            boot,
            JAVA_17,
            "com/rec/MyRecord",
            "java/lang/Record",
            ClassAccessFlags::PUBLIC | ClassAccessFlags::FINAL,
            cp,
            methods,
            vec![Attribute::Record {
                name_index: rec_attr,
                records: vec![
                    Record {
                        name_index: comp_name,
                        descriptor_index: comp_desc,
                        attributes: vec![
                            Attribute::Signature {
                                name_index: sig_attr,
                                signature_index: comp_sig,
                            },
                            Attribute::RuntimeVisibleAnnotations {
                                name_index: rva_attr,
                                annotations: vec![Annotation {
                                    type_index: ann_ty,
                                    elements: Vec::new(),
                                }],
                            },
                            Attribute::RuntimeVisibleTypeAnnotations {
                                name_index: type_ann_attr,
                                type_annotations: vec![TypeAnnotation {
                                    target_type: TargetType::Empty { target_type: 19 },
                                    type_path: Vec::new(),
                                    type_index: ann_ty,
                                    elements: Vec::new(),
                                }],
                            },
                            Attribute::Deprecated {
                                name_index: dep_attr,
                            },
                        ],
                    },
                    Record {
                        name_index: miss_name,
                        descriptor_index: miss_desc,
                        attributes: Vec::new(),
                    },
                ],
            }],
        )?;
        rec_cls.set_parent(Some(record_base))?;
        boot.register(rec_cls.clone()).await?;
        Ok(rec_cls)
    }
}
