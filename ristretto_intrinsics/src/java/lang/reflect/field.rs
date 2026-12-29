use crate::java::lang::class::get_class_no_init;
use byteorder::{BigEndian, WriteBytesExt};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classfile::attributes::Attribute;
use ristretto_classloader::{Class, Field, Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::VM;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

/// Recover the declaration identified by java.lang.reflect.Field.slot.
pub(crate) async fn reflected_field<T: Thread + 'static>(
    thread: &T,
    mirror: &Value,
) -> Result<(Arc<Class>, Arc<Field>)> {
    let (owner, slot) = {
        let mirror = mirror.as_object_ref()?;
        (mirror.value("clazz")?, mirror.value("slot")?.as_i32()?)
    };
    let class = get_class_no_init(thread, &owner).await?;
    let field = class
        .declared_fields()
        .into_iter()
        .find(|field| i32::from(field.offset()) == slot)
        .ok_or_else(|| {
            ristretto_types::Error::InternalError(format!(
                "Invalid field slot {slot} in {}",
                class.name()
            ))
        })?;
    Ok((class, field))
}

#[intrinsic_method("java/lang/reflect/Field.getTypeAnnotationBytes0()[B", Any)]
pub async fn get_type_annotation_bytes_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    // 'this' is the Field object
    let field_obj = parameters.pop()?;

    let (_, field) = reflected_field(&*thread, &field_obj).await?;

    // Collect runtime-visible type annotations only (JVMS §4.7.21 forbids exposing
    // RuntimeInvisibleTypeAnnotations via reflection).
    let mut all_type_annotations = Vec::new();

    for attribute in field.attributes() {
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
    let result = Reference::from(bytes);
    Ok(Some(
        Value::try_new_object_async(thread.vm()?.garbage_collector(), result).await?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classfile::attributes::{
        AnnotationElement, AnnotationValuePair, TargetPath, TargetType, TypeAnnotation,
    };
    use ristretto_classfile::{
        BaseType, ClassAccessFlags, ClassFile, ConstantPool, Field as ClassFileField,
        FieldAccessFlags, FieldType,
    };
    use ristretto_classloader::Object;
    use ristretto_types::JavaObject;

    async fn build_synthetic_field_class<T: Thread + 'static>(
        thread: &Arc<T>,
    ) -> Result<(Arc<Class>, Value)> {
        let mut constant_pool = ConstantPool::default();
        let this_class = constant_pool.add_class("TestFieldTypeAnnos")?;
        let super_class = constant_pool.add_class("java/lang/Object")?;
        let f0_name = constant_pool.add_utf8("annotated")?;
        let f1_name = constant_pool.add_utf8("plain")?;
        let int_desc = constant_pool.add_utf8("I")?;
        let rvta_attr = constant_pool.add_utf8("RuntimeVisibleTypeAnnotations")?;
        let anno_type = constant_pool.add_utf8("Ljava/lang/Deprecated;")?;
        let anno_elem_name = constant_pool.add_utf8("value")?;
        let anno_const = constant_pool.add_integer(7)?;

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

        let fields = vec![
            ClassFileField {
                access_flags: FieldAccessFlags::PUBLIC,
                name_index: f0_name,
                descriptor_index: int_desc,
                field_type: FieldType::Base(BaseType::Int),
                attributes: vec![Attribute::RuntimeVisibleTypeAnnotations {
                    name_index: rvta_attr,
                    type_annotations: vec![type_annotation],
                }],
            },
            ClassFileField {
                access_flags: FieldAccessFlags::PUBLIC,
                name_index: f1_name,
                descriptor_index: int_desc,
                field_type: FieldType::Base(BaseType::Int),
                attributes: Vec::new(),
            },
        ];

        let class_file = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            constant_pool,
            this_class,
            super_class,
            fields,
            ..Default::default()
        };
        let class = Class::from(None, class_file)?;
        let object_class = thread.class("java/lang/Object").await?;
        class.set_parent(Some(object_class))?;
        class.finalize_field_layout()?;
        thread.register_class(class.clone()).await?;
        let class_obj = class.to_object(thread).await?;
        Ok((class, class_obj))
    }

    async fn make_field_mirror<T: Thread + 'static>(
        thread: &Arc<T>,
        class_obj: Value,
        slot: i32,
    ) -> Result<Value> {
        let field_class = thread.class("java/lang/reflect/Field").await?;
        let mut obj = Object::new(field_class)?;
        obj.set_value("clazz", class_obj)?;
        obj.set_value("slot", Value::Int(slot))?;
        Ok(Value::from_object(thread.vm()?.garbage_collector(), obj))
    }

    #[tokio::test]
    async fn test_get_type_annotation_bytes_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert!(
            get_type_annotation_bytes_0(thread.clone(), Parameters::default())
                .await
                .is_err()
        );

        let (class, class_obj) = build_synthetic_field_class(&thread).await?;
        let annotated_slot = i32::from(class.declared_field("annotated")?.offset());
        let plain_slot = i32::from(class.declared_field("plain")?.offset());

        // Annotated field returns serialized byte array
        let field0 = make_field_mirror(&thread, class_obj.clone(), annotated_slot).await?;
        let bytes_val = get_type_annotation_bytes_0(thread.clone(), Parameters::new(vec![field0]))
            .await?
            .expect("byte[]");
        {
            let bytes = bytes_val.as_byte_vec_ref()?;
            assert!(bytes.len() > 2);
            assert_eq!(bytes.first().copied(), Some(0));
            assert_eq!(bytes.get(1).copied(), Some(1));
        }

        // Plain field returns null
        let field1 = make_field_mirror(&thread, class_obj.clone(), plain_slot).await?;
        let null_val = get_type_annotation_bytes_0(thread.clone(), Parameters::new(vec![field1]))
            .await?
            .expect("null");
        assert!(null_val.is_null());

        // Invalid slot returns InternalError
        let bad_field = make_field_mirror(&thread, class_obj, 999).await?;
        assert!(
            get_type_annotation_bytes_0(thread, Parameters::new(vec![bad_field]))
                .await
                .is_err()
        );
        Ok(())
    }
}
