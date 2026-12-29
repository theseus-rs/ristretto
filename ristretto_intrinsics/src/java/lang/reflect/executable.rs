use crate::java::lang::class::get_class_no_init;
use byteorder::{BigEndian, WriteBytesExt};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classfile::attributes::Attribute;
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaObject;
use ristretto_types::Thread;
use ristretto_types::VM;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method(
    "java/lang/reflect/Executable.getParameters0()[Ljava/lang/reflect/Parameter;",
    Any
)]
pub async fn get_parameters_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    // 'this' is the Executable (Method or Constructor)
    let executable = parameters.pop()?;

    let (declaring_class_value, slot) = {
        let executable_obj = executable.as_object_ref()?;
        let declaring_class_value = executable_obj.value("clazz")?;
        let slot_i32 = executable_obj.value("slot")?.as_i32()?;
        let slot = usize::try_from(slot_i32).map_err(|_| {
            ristretto_types::Error::InternalError(format!("Invalid slot value: {slot_i32}"))
        })?;
        (declaring_class_value, slot)
    };

    let declaring_class = get_class_no_init(&thread, &declaring_class_value).await?;

    // Get the method from the slot (index into class.methods())
    let methods = declaring_class.methods();
    let method = methods.get(slot).ok_or_else(|| {
        ristretto_types::Error::InternalError(format!("Method slot {slot} out of bounds"))
    })?;

    // Look for MethodParameters attribute
    for attribute in method.attributes() {
        if let Attribute::MethodParameters {
            parameters: method_parameters,
            ..
        } = attribute
        {
            let class_file = declaring_class.current_class_file();
            let constant_pool = &class_file.constant_pool;
            let parameter_array_class = thread.class("[Ljava/lang/reflect/Parameter;").await?;
            let mut result_params = Vec::new();

            for (index, param) in method_parameters.iter().enumerate() {
                // Get parameter name from constant pool (if name_index is non-zero).
                // Per HotSpot JVM_GetMethodParameters and Executable.parameterData(), an invalid
                // constant-pool index or wrong tag throws IllegalArgumentException, which
                // Executable converts to MalformedParametersException.
                let name_value = if param.name_index == 0 {
                    Value::Object(None)
                } else {
                    let name = constant_pool.try_get_utf8(param.name_index).map_err(|_| {
                        ristretto_types::JavaError::IllegalArgumentException(format!(
                            "Invalid constant pool index {} in MethodParameters",
                            param.name_index
                        ))
                    })?;
                    name.to_object(&thread).await?
                };

                // Modifiers from access flags
                let modifiers = Value::Int(i32::from(param.access_flags.bits()));

                // Create Parameter object using constructor: (String, int, Executable, int)
                let parameter = thread
                    .object(
                        "java/lang/reflect/Parameter",
                        "Ljava/lang/String;ILjava/lang/reflect/Executable;I",
                        &[
                            name_value,
                            modifiers,
                            executable.clone(),
                            Value::Int(i32::try_from(index)?),
                        ],
                    )
                    .await?;
                result_params.push(parameter);
            }

            let result = Reference::try_from((parameter_array_class, result_params))?;
            return Ok(Some(
                Value::try_new_object_async(thread.vm()?.garbage_collector(), result).await?,
            ));
        }
    }

    // No MethodParameters attribute; return null (JVM behavior)
    Ok(Some(Value::Object(None)))
}

#[intrinsic_method("java/lang/reflect/Executable.getTypeAnnotationBytes0()[B", Any)]
pub async fn get_type_annotation_bytes_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    // 'this' is the Executable (Method or Constructor)
    let executable = parameters.pop()?;

    let (declaring_class_value, slot) = {
        let executable_obj = executable.as_object_ref()?;
        let declaring_class_value = executable_obj.value("clazz")?;
        let slot_i32 = executable_obj.value("slot")?.as_i32()?;
        let slot = usize::try_from(slot_i32).map_err(|_| {
            ristretto_types::Error::InternalError(format!("Invalid slot value: {slot_i32}"))
        })?;
        (declaring_class_value, slot)
    };

    let declaring_class = get_class_no_init(&thread, &declaring_class_value).await?;

    // Get the method from the slot (index into class.methods())
    let methods = declaring_class.methods();
    let method = methods.get(slot).ok_or_else(|| {
        ristretto_types::Error::InternalError(format!("Method slot {slot} out of bounds"))
    })?;

    // Collect runtime-visible type annotations only (JVMS §4.7.21 forbids exposing
    // RuntimeInvisibleTypeAnnotations via reflection).
    let mut all_type_annotations = Vec::new();

    for attribute in method.attributes() {
        if let Attribute::RuntimeVisibleTypeAnnotations {
            type_annotations, ..
        } = attribute
        {
            all_type_annotations.extend(type_annotations.iter().cloned());
        }
    }

    // If no type annotations, return null
    if all_type_annotations.is_empty() {
        return Ok(Some(Value::Object(None)));
    }

    // Serialize the type annotations to bytes
    let mut bytes = Vec::new();
    let type_annotations_length = u16::try_from(all_type_annotations.len())?;
    bytes.write_u16::<BigEndian>(type_annotations_length)?;
    for type_annotation in &all_type_annotations {
        type_annotation.to_bytes(&mut bytes)?;
    }

    // Create byte array
    let bytes: Vec<i8> = bytes.into_iter().map(u8::cast_signed).collect();
    let result = Reference::from(bytes);
    Ok(Some(
        Value::try_new_object_async(thread.vm()?.garbage_collector(), result).await?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classfile::attributes::{
        AnnotationElement, AnnotationValuePair, MethodParameter, MethodParameterAccessFlags,
        TargetPath, TargetType, TypeAnnotation,
    };
    use ristretto_classfile::{
        ClassAccessFlags, ClassFile, ConstantPool, Method, MethodAccessFlags,
    };
    use ristretto_classloader::{Class, Object};

    fn make_synthetic_methods(constant_pool: &mut ConstantPool<'_>) -> Result<Vec<Method>> {
        let m0_name = constant_pool.add_utf8("mWithMeta")?;
        let m0_desc = constant_pool.add_utf8("(II)V")?;
        let m1_name = constant_pool.add_utf8("mPlain")?;
        let m1_desc = constant_pool.add_utf8("()V")?;
        let m2_name = constant_pool.add_utf8("mBadParams")?;
        let m2_desc = constant_pool.add_utf8("(I)V")?;
        let mp_attr = constant_pool.add_utf8("MethodParameters")?;
        let rvta_attr = constant_pool.add_utf8("RuntimeVisibleTypeAnnotations")?;
        let param_a = constant_pool.add_utf8("paramA")?;
        let anno_type = constant_pool.add_utf8("Ljava/lang/Deprecated;")?;
        let anno_elem_name = constant_pool.add_utf8("value")?;
        let anno_const = constant_pool.add_integer(1)?;
        let type_annotation = TypeAnnotation {
            target_type: TargetType::Empty { target_type: 19 },
            type_path: vec![TargetPath {
                type_path_kind: 3,
                type_argument_index: 0,
            }],
            type_index: anno_type,
            elements: vec![AnnotationValuePair {
                name_index: anno_elem_name,
                value: AnnotationElement::Byte {
                    const_value_index: anno_const,
                },
            }],
        };
        Ok(vec![
            Method {
                access_flags: MethodAccessFlags::PUBLIC,
                name_index: m0_name,
                descriptor_index: m0_desc,
                attributes: vec![
                    Attribute::MethodParameters {
                        name_index: mp_attr,
                        parameters: vec![
                            MethodParameter {
                                name_index: param_a,
                                access_flags: MethodParameterAccessFlags::FINAL,
                            },
                            MethodParameter {
                                name_index: 0,
                                access_flags: MethodParameterAccessFlags::SYNTHETIC,
                            },
                        ],
                    },
                    Attribute::RuntimeVisibleTypeAnnotations {
                        name_index: rvta_attr,
                        type_annotations: vec![type_annotation],
                    },
                ],
            },
            Method {
                access_flags: MethodAccessFlags::PUBLIC,
                name_index: m1_name,
                descriptor_index: m1_desc,
                attributes: Vec::new(),
            },
            Method {
                access_flags: MethodAccessFlags::PUBLIC,
                name_index: m2_name,
                descriptor_index: m2_desc,
                attributes: vec![Attribute::MethodParameters {
                    name_index: mp_attr,
                    parameters: vec![MethodParameter {
                        name_index: 9999,
                        access_flags: MethodParameterAccessFlags::empty(),
                    }],
                }],
            },
        ])
    }

    async fn build_synthetic_executable_class<T: Thread + 'static>(
        thread: &Arc<T>,
        class_name: &str,
    ) -> Result<Value> {
        let mut constant_pool = ConstantPool::default();
        let this_class = constant_pool.add_class(class_name)?;
        let super_class = constant_pool.add_class("java/lang/Object")?;
        let methods = make_synthetic_methods(&mut constant_pool)?;
        let class_file = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            constant_pool,
            this_class,
            super_class,
            methods,
            ..Default::default()
        };
        let class = Class::from(None, class_file)?;
        let object_class = thread.class("java/lang/Object").await?;
        class.set_parent(Some(object_class))?;
        class.finalize_field_layout()?;
        thread.register_class(class.clone()).await?;
        class.to_object(thread).await
    }

    async fn make_method_mirror<T: Thread + 'static>(
        thread: &Arc<T>,
        declaring_class_obj: Value,
        slot: i32,
    ) -> Result<Value> {
        let method_class = thread.class("java/lang/reflect/Method").await?;
        let mut obj = Object::new(method_class)?;
        obj.set_value("clazz", declaring_class_obj)?;
        obj.set_value("slot", Value::Int(slot))?;
        Ok(Value::from_object(thread.vm()?.garbage_collector(), obj))
    }

    #[tokio::test]
    async fn test_get_parameters_0_named_unnamed_and_missing() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let class_obj = build_synthetic_executable_class(&thread, "TestExecParams").await?;

        // Slot 0 has named and unnamed MethodParameters
        let method0 = make_method_mirror(&thread, class_obj.clone(), 0).await?;
        let params_arr = get_parameters_0(thread.clone(), Parameters::new(vec![method0]))
            .await?
            .expect("Parameter[]");
        let guard = params_arr.as_reference()?;
        let (_, elements) = guard.as_class_vec_ref()?;
        assert_eq!(elements.len(), 2);
        let first = elements.first().expect("first param").as_object_ref()?;
        assert_eq!(first.value("name")?.as_string()?, "paramA");
        assert_eq!(
            first.value("modifiers")?.as_i32()?,
            i32::from(MethodParameterAccessFlags::FINAL.bits())
        );
        let second = elements.get(1).expect("second param").as_object_ref()?;
        assert!(second.value("name")?.is_null());
        assert_eq!(
            second.value("modifiers")?.as_i32()?,
            i32::from(MethodParameterAccessFlags::SYNTHETIC.bits())
        );
        drop(first);
        drop(second);
        drop(guard);

        // Slot 1 has no MethodParameters attribute -> null
        let method1 = make_method_mirror(&thread, class_obj, 1).await?;
        let none_val = get_parameters_0(thread, Parameters::new(vec![method1]))
            .await?
            .expect("null value");
        assert!(none_val.is_null());
        Ok(())
    }

    #[tokio::test]
    async fn test_get_parameters_0_error_paths() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let class_obj = build_synthetic_executable_class(&thread, "TestExecParamsErr").await?;

        // Invalid constant pool index -> IllegalArgumentException
        let method2 = make_method_mirror(&thread, class_obj.clone(), 2).await?;
        let err = get_parameters_0(thread.clone(), Parameters::new(vec![method2])).await;
        assert!(matches!(
            err,
            Err(ristretto_types::Error::JavaError(
                ristretto_types::JavaError::IllegalArgumentException(_)
            ))
        ));

        // Negative slot -> InternalError
        let neg = make_method_mirror(&thread, class_obj.clone(), -1).await?;
        assert!(
            get_parameters_0(thread.clone(), Parameters::new(vec![neg]))
                .await
                .is_err()
        );

        // Out-of-bounds slot -> InternalError
        let oob = make_method_mirror(&thread, class_obj, 99).await?;
        assert!(
            get_parameters_0(thread, Parameters::new(vec![oob]))
                .await
                .is_err()
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_get_type_annotation_bytes_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert!(
            get_type_annotation_bytes_0(thread.clone(), Parameters::default())
                .await
                .is_err()
        );

        let class_obj = build_synthetic_executable_class(&thread, "TestExecTypeAnnos").await?;

        // Slot 0 has RuntimeVisibleTypeAnnotations -> non-null byte[]
        let method0 = make_method_mirror(&thread, class_obj.clone(), 0).await?;
        let bytes_val = get_type_annotation_bytes_0(thread.clone(), Parameters::new(vec![method0]))
            .await?
            .expect("byte[]");
        {
            let bytes = bytes_val.as_byte_vec_ref()?;
            assert!(bytes.len() > 2);
            assert_eq!(bytes.first().copied(), Some(0));
            assert_eq!(bytes.get(1).copied(), Some(1));
        }

        // Slot 1 has no type annotations -> null
        let method1 = make_method_mirror(&thread, class_obj.clone(), 1).await?;
        let null_val = get_type_annotation_bytes_0(thread.clone(), Parameters::new(vec![method1]))
            .await?
            .expect("null");
        assert!(null_val.is_null());

        // Negative slot and OOB slot -> errors
        let neg = make_method_mirror(&thread, class_obj.clone(), -1).await?;
        assert!(
            get_type_annotation_bytes_0(thread.clone(), Parameters::new(vec![neg]))
                .await
                .is_err()
        );
        let oob = make_method_mirror(&thread, class_obj, 99).await?;
        assert!(
            get_type_annotation_bytes_0(thread, Parameters::new(vec![oob]))
                .await
                .is_err()
        );
        Ok(())
    }
}
