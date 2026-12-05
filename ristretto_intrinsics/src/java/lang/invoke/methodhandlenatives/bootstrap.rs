use crate::java::lang::class::get_class;
use ristretto_classfile::VersionSpecification::GreaterThan;
use ristretto_classfile::{Constant, ConstantPool, FieldType, JAVA_8, JavaStr, ReferenceKind};
use ristretto_classloader::{FlatReferenceMut, Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::InternalError;
use ristretto_types::{JavaObject, Parameters, Result, Thread, VM};
use std::sync::Arc;

#[intrinsic_method(
    "java/lang/invoke/MethodHandleNatives.copyOutBootstrapArguments(Ljava/lang/Class;[III[Ljava/lang/Object;IZLjava/lang/Object;)V",
    GreaterThan(JAVA_8)
)]
pub async fn copy_out_bootstrap_arguments<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let if_not_available = parameters.pop()?;
    let resolve = parameters.pop_int()? != 0;
    let pos = parameters.pop_int()?;
    let buffer = parameters.pop()?;
    let end = parameters.pop_int()?;
    let start = parameters.pop_int()?;
    let index_info = parameters.pop()?;
    let caller = parameters.pop()?;

    // Get the class from the caller
    let class = get_class(&thread, &caller).await?;
    let constant_pool = class.constant_pool();

    // Get the index info array (contains bootstrap argument indices as int[])
    let index_info_array: Vec<i32> = {
        let index_info_vec = index_info.as_int_vec_ref()?;
        index_info_vec.to_vec()
    };

    // Copy arguments from start to end
    let start = usize::try_from(start)?;
    let end = usize::try_from(end)?;
    let mut pos = usize::try_from(pos)?;
    let mut values = Vec::new();

    for i in start..end {
        let cp_index = if let Some(idx) = index_info_array.get(i) {
            u16::try_from(*idx)?
        } else {
            continue;
        };

        let value = if resolve {
            // Resolve the constant pool entry to a Java object
            match constant_pool.try_get(cp_index) {
                Ok(constant) => resolve_constant_to_value(&thread, constant_pool, constant).await?,
                Err(_) => if_not_available.clone(),
            }
        } else {
            // Return the raw constant pool index or if_not_available
            if_not_available.clone()
        };
        values.push(value);
    }

    // Get mutable reference to the output buffer
    let mut buffer_reference = buffer.as_reference_mut()?;
    let FlatReferenceMut::Array(buffer_array) = &mut *buffer_reference else {
        return Err(InternalError("buf is not an array".to_string()));
    };

    for value in values {
        if pos >= buffer_array.len() {
            break;
        }
        buffer_array.set(pos, value)?;
        pos += 1;
    }

    Ok(None)
}

/// Resolves a constant pool entry to a Java Value.
///
/// This helper function converts constant pool entries to their corresponding Java object
/// representations for use with bootstrap method arguments.
async fn resolve_constant_to_value<T: Thread + 'static>(
    thread: &T,
    constant_pool: &ConstantPool<'_>,
    constant: &Constant<'_>,
) -> Result<Value> {
    match constant {
        Constant::Integer(value) => Ok(Value::from(*value)),
        Constant::Float(value) => Ok(Value::from(*value)),
        Constant::Long(value) => Ok(Value::from(*value)),
        Constant::Double(value) => Ok(Value::from(*value)),
        Constant::String(utf8_index) => {
            let string = constant_pool.try_get_utf8(*utf8_index)?;
            string.to_object(thread).await
        }
        Constant::Class(name_index) => {
            let class_name = constant_pool.try_get_utf8(*name_index)?;
            // Class resolution per JVM spec §5.4.3.1 should NOT trigger initialization
            let class = thread.load_and_link_class(class_name).await?;
            class.to_object(thread).await
        }
        Constant::MethodType(descriptor_index) => {
            let descriptor = constant_pool.try_get_utf8(*descriptor_index)?;
            resolve_method_type(thread, descriptor).await
        }
        Constant::MethodHandle {
            reference_kind,
            reference_index,
        } => resolve_method_handle(thread, constant_pool, reference_kind, *reference_index).await,
        Constant::Dynamic { .. } => {
            // Dynamic constants are resolved lazily via bootstrap methods. For now, return null as
            // a placeholder; full implementation would require invoking the bootstrap method
            // similar to invokedynamic.
            // TODO: Implement full dynamic constant resolution via bootstrap method invocation
            Ok(Value::Object(None))
        }
        _ => Err(InternalError(format!(
            "Unsupported constant type for bootstrap argument: {constant:?}"
        ))),
    }
}

/// Resolves a `MethodType` from a method descriptor.
async fn resolve_method_type<T: Thread + 'static>(
    thread: &T,
    descriptor: &JavaStr,
) -> Result<Value> {
    let (params, ret) = FieldType::parse_method_descriptor(descriptor)?;
    let method_type_class = thread.class("java.lang.invoke.MethodType").await?;

    // Get return type class
    let return_class = if let Some(ret_type) = ret {
        let class_name = ret_type.class_name();
        let class = thread.class(&class_name).await?;
        class.to_object(thread).await?
    } else {
        let void_class = thread.class("void").await?;
        void_class.to_object(thread).await?
    };

    // Build MethodType using methodType factory method
    if params.is_empty() {
        let method = method_type_class.try_get_method(
            "methodType",
            "(Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
        )?;
        thread
            .try_execute(&method_type_class, &method, &[return_class])
            .await
    } else {
        // Create parameter class array
        let class_array_class = thread.class("[Ljava/lang/Class;").await?;
        let mut param_classes = Vec::with_capacity(params.len());
        for param in params {
            let class_name = param.class_name();
            let class = thread.class(&class_name).await?;
            param_classes.push(class.to_object(thread).await?);
        }
        let reference = Reference::try_from((class_array_class, param_classes))?;
        let param_array =
            Value::try_new_object_async(thread.vm()?.garbage_collector(), reference).await?;

        let method = method_type_class.try_get_method(
            "methodType",
            "(Ljava/lang/Class;[Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
        )?;
        thread
            .try_execute(&method_type_class, &method, &[return_class, param_array])
            .await
    }
}

/// Resolves a `MethodHandle` from a constant pool `MethodHandle` entry.
#[expect(clippy::too_many_lines)]
async fn resolve_method_handle<T: Thread + 'static>(
    thread: &T,
    constant_pool: &ConstantPool<'_>,
    reference_kind: &ReferenceKind,
    reference_index: u16,
) -> Result<Value> {
    let target = constant_pool.try_get(reference_index)?;

    // Extract class name, member name, and descriptor from the target constant
    let (class_name, member_name, member_descriptor, is_method) = match target {
        Constant::FieldRef {
            class_index,
            name_and_type_index,
        } => {
            let class_name = constant_pool.try_get_class(*class_index)?;
            let (name_index, type_index) =
                constant_pool.try_get_name_and_type(*name_and_type_index)?;
            let name = constant_pool.try_get_utf8(*name_index)?;
            let descriptor = constant_pool.try_get_utf8(*type_index)?;
            (class_name, name, descriptor, false)
        }
        Constant::MethodRef {
            class_index,
            name_and_type_index,
        }
        | Constant::InterfaceMethodRef {
            class_index,
            name_and_type_index,
        } => {
            let class_name = constant_pool.try_get_class(*class_index)?;
            let (name_index, type_index) =
                constant_pool.try_get_name_and_type(*name_and_type_index)?;
            let name = constant_pool.try_get_utf8(*name_index)?;
            let descriptor = constant_pool.try_get_utf8(*type_index)?;
            (class_name, name, descriptor, true)
        }
        Constant::MethodHandle {
            reference_kind: nested_reference_kind,
            reference_index: nested_reference_index,
        } => {
            return Box::pin(resolve_method_handle(
                thread,
                constant_pool,
                nested_reference_kind,
                *nested_reference_index,
            ))
            .await;
        }
        _ => {
            return Err(InternalError(format!(
                "Unsupported MethodHandle target constant type: {target:?}"
            )));
        }
    };

    // Get the class and lookup object
    // Per JVM spec §5.4.3, method handle resolution should only load and link the class,
    // NOT initialize it. Initialization is deferred until the method handle is invoked.
    let class = thread.load_and_link_class(class_name).await?;
    let class_object = class.to_object(thread).await?;
    let lookup_class = thread
        .class("java.lang.invoke.MethodHandles$Lookup")
        .await?;

    // Get a trusted lookup for bootstrap resolution
    let method_handles_class = thread.class("java.lang.invoke.MethodHandles").await?;
    let lookup_method = method_handles_class
        .try_get_method("lookup", "()Ljava/lang/invoke/MethodHandles$Lookup;")?;
    let empty_args: &[Value] = &[];
    let lookup = thread
        .try_execute(&method_handles_class, &lookup_method, empty_args)
        .await?;

    // Build the Java String and MethodType for the member
    let name_value = member_name.to_object(thread).await?;
    let method_type = if is_method {
        resolve_method_type(thread, member_descriptor).await?
    } else {
        // not used for fields
        Value::Object(None)
    };

    // Select and call the right Lookup method based on ReferenceKind
    match (reference_kind, is_method) {
        (ReferenceKind::InvokeStatic, true) => {
            let find_method = lookup_class.try_get_method(
                "findStatic",
                "(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
            )?;
            thread
                .try_execute(
                    &lookup_class,
                    &find_method,
                    &[lookup, class_object, name_value, method_type],
                )
                .await
        }
        (ReferenceKind::InvokeVirtual | ReferenceKind::InvokeInterface, true) => {
            let find_method = lookup_class.try_get_method(
                "findVirtual",
                "(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
            )?;
            thread
                .try_execute(
                    &lookup_class,
                    &find_method,
                    &[lookup, class_object, name_value, method_type],
                )
                .await
        }
        (ReferenceKind::InvokeSpecial, true) => {
            let find_method = lookup_class.try_get_method(
                "findSpecial",
                "(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
            )?;
            thread
                .try_execute(
                    &lookup_class,
                    &find_method,
                    &[
                        lookup,
                        class_object.clone(),
                        name_value,
                        method_type,
                        class_object,
                    ],
                )
                .await
        }
        (ReferenceKind::NewInvokeSpecial, true) => {
            let find_method = lookup_class.try_get_method(
                "findConstructor",
                "(Ljava/lang/Class;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
            )?;
            thread
                .try_execute(
                    &lookup_class,
                    &find_method,
                    &[lookup, class_object, method_type],
                )
                .await
        }
        (ReferenceKind::GetField, false) => {
            let find_method = lookup_class.try_get_method(
                "findGetter",
                "(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
            )?;
            let field_type = FieldType::parse_java_str(member_descriptor)?.class_name();
            let field_class = thread.class(&field_type).await?;
            let field_class_object = field_class.to_object(thread).await?;
            thread
                .try_execute(
                    &lookup_class,
                    &find_method,
                    &[lookup, class_object, name_value, field_class_object],
                )
                .await
        }
        (ReferenceKind::GetStatic, false) => {
            let find_method = lookup_class.try_get_method(
                "findStaticGetter",
                "(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
            )?;
            let field_type = FieldType::parse_java_str(member_descriptor)?.class_name();
            let field_class = thread.class(&field_type).await?;
            let field_class_object = field_class.to_object(thread).await?;
            thread
                .try_execute(
                    &lookup_class,
                    &find_method,
                    &[lookup, class_object, name_value, field_class_object],
                )
                .await
        }
        (ReferenceKind::PutField, false) => {
            let find_method = lookup_class.try_get_method(
                "findSetter",
                "(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
            )?;
            let field_type = FieldType::parse_java_str(member_descriptor)?.class_name();
            let field_class = thread.class(&field_type).await?;
            let field_class_object = field_class.to_object(thread).await?;
            thread
                .try_execute(
                    &lookup_class,
                    &find_method,
                    &[lookup, class_object, name_value, field_class_object],
                )
                .await
        }
        (ReferenceKind::PutStatic, false) => {
            let find_method = lookup_class.try_get_method(
                "findStaticSetter",
                "(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
            )?;
            let field_type = FieldType::parse_java_str(member_descriptor)?.class_name();
            let field_class = thread.class(&field_type).await?;
            let field_class_object = field_class.to_object(thread).await?;
            thread
                .try_execute(
                    &lookup_class,
                    &find_method,
                    &[lookup, class_object, name_value, field_class_object],
                )
                .await
        }
        _ => Err(InternalError(format!(
            "Unsupported method handle reference kind: {reference_kind:?} is_method: {is_method}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn bootstrap_method_type_constants_preserve_primitive_and_array_descriptors() -> Result<()>
    {
        let (_vm, thread) = crate::test::thread().await?;
        let mut pool = ConstantPool::new();
        for descriptor in ["()V", "()J", "(ID[[Ljava/lang/String;[Z)[I"] {
            let index = pool.add_method_type(descriptor)?;
            let ty = resolve_constant_to_value(&*thread, &pool, pool.try_get(index)?).await?;
            let round_trip = thread
                .try_invoke(
                    "java/lang/invoke/MethodType",
                    "toMethodDescriptorString()Ljava/lang/String;",
                    &[ty],
                )
                .await?;
            assert_eq!(round_trip.as_string()?, descriptor);
        }
        Ok(())
    }
}
