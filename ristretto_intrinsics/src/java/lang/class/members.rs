use super::{get_class_no_init, resolve_referenced_class};
use byteorder::{BigEndian, WriteBytesExt};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classfile::attributes::{Attribute, InnerClass};
use ristretto_classfile::{
    CLASS_INITIALIZER_NAME, CONSTRUCTOR_NAME, FieldAccessFlags, JAVA_11, JavaStr, MethodAccessFlags,
};
use ristretto_classloader::{Class, Method, Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::{JavaObject, Parameters, Result, Thread, VM};
use std::sync::Arc;

#[intrinsic_method("java/lang/Class.getDeclaredClasses0()[Ljava/lang/Class;", Any)]
pub async fn get_declared_classes_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let class = parameters.pop()?;
    let class = get_class_no_init(&*thread, &class).await?;
    let mut declared_classes = Vec::new();

    let class_file = class.current_class_file();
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
        let class = resolve_referenced_class(&thread, &class, inner_class_name).await?;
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
    thread.verify_class(&class).await?;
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
            let class =
                resolve_referenced_class(&thread, &class, &JavaStr::cow_from_str(&class_name))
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
                    let class_file = class.current_class_file();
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
    thread.verify_class(&class).await?;
    let class_object = class.to_object(&thread).await?;

    let mut fields = Vec::new();
    for field in class.declared_fields() {
        let access_flags = field.access_flags();
        if public_only && !access_flags.contains(FieldAccessFlags::PUBLIC) {
            continue;
        }

        let field_name = { thread.intern_string(field.name()).await? };

        let field_type_class_name = field.field_type().class_name();
        let field_type_class = resolve_referenced_class(
            &thread,
            &class,
            &JavaStr::cow_from_str(&field_type_class_name),
        )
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
                    let class_file = class.current_class_file();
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
    thread.verify_class(&class).await?;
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
            let class =
                resolve_referenced_class(&thread, &class, &JavaStr::cow_from_str(&class_name))
                    .await?;
            parameters.push(class.to_object(&thread).await?);
        }
        let parameter_types = {
            let reference = Reference::try_from((class_array.clone(), parameters))?;
            Value::try_new_object_async(thread.vm()?.garbage_collector(), reference).await?
        };
        let return_type = if let Some(return_type) = method.return_type() {
            let class_name = return_type.class_name();
            let class =
                resolve_referenced_class(&thread, &class, &JavaStr::cow_from_str(&class_name))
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
                    let class_file = class.current_class_file();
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
    let class_file = class.current_class_file();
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
                let outer = resolve_referenced_class(&thread, &class, outer_name).await?;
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
    let class_file = class.current_class_file();
    for attribute in &class_file.attributes {
        if let Attribute::EnclosingMethod {
            class_index,
            method_index,
            ..
        } = attribute
        {
            let constant_pool = &class_file.constant_pool;
            let class_name = constant_pool.try_get_class(*class_index)?;
            let class = resolve_referenced_class(&thread, &class, class_name).await?;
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
    let class_file = class.current_class_file();
    let constant_pool = &class_file.constant_pool;
    let class_array = thread.class("[Ljava/lang/Class;").await?;
    let mut exceptions = Vec::new();
    for attribute in method.attributes() {
        if let Attribute::Exceptions {
            exception_indexes, ..
        } = attribute
        {
            for exception_index in exception_indexes {
                let class_name = constant_pool.try_get_class(*exception_index)?;
                let exception = resolve_referenced_class(thread, class, class_name).await?;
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
