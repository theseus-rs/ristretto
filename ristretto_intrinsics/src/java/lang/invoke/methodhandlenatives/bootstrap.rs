use crate::java::lang::class::get_class;
use ristretto_classfile::VersionSpecification::GreaterThan;
use ristretto_classfile::{Constant, ConstantPool, FieldType, JAVA_8, JavaStr, ReferenceKind};
use ristretto_classloader::{Class, FlatReferenceMut, Reference, Value};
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
                Ok(constant) => {
                    resolve_constant_to_value(&thread, &class, constant_pool, constant).await?
                }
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
    caller: &Arc<Class>,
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
            let class = thread.load_referenced_class(caller, class_name).await?;
            class.to_object(thread).await
        }
        Constant::MethodType(descriptor_index) => {
            let descriptor = constant_pool.try_get_utf8(*descriptor_index)?;
            resolve_method_type(thread, caller, descriptor).await
        }
        Constant::MethodHandle {
            reference_kind,
            reference_index,
        } => {
            resolve_method_handle(
                thread,
                caller,
                constant_pool,
                reference_kind,
                *reference_index,
            )
            .await
        }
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
    caller: &Arc<Class>,
    descriptor: &JavaStr,
) -> Result<Value> {
    let (params, ret) = FieldType::parse_method_descriptor(descriptor)?;
    let method_type_class = thread.class("java.lang.invoke.MethodType").await?;

    // Get return type class
    let return_class = if let Some(ret_type) = ret {
        let class_name = ret_type.class_name();
        let class = thread
            .load_referenced_class(caller, &JavaStr::cow_from_str(&class_name))
            .await?;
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
            let class = thread
                .load_referenced_class(caller, &JavaStr::cow_from_str(&class_name))
                .await?;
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
async fn resolve_method_handle<T: Thread + 'static>(
    thread: &T,
    caller: &Arc<Class>,
    constant_pool: &ConstantPool<'_>,
    reference_kind: &ReferenceKind,
    reference_index: u16,
) -> Result<Value> {
    let target = constant_pool.try_get(reference_index)?;

    let (class_index, name_and_type_index) = match target {
        Constant::FieldRef {
            class_index,
            name_and_type_index,
        }
        | Constant::MethodRef {
            class_index,
            name_and_type_index,
        }
        | Constant::InterfaceMethodRef {
            class_index,
            name_and_type_index,
        } => (*class_index, *name_and_type_index),
        Constant::MethodHandle {
            reference_kind,
            reference_index,
        } => {
            return Box::pin(resolve_method_handle(
                thread,
                caller,
                constant_pool,
                reference_kind,
                *reference_index,
            ))
            .await;
        }
        _ => {
            return Err(InternalError(format!(
                "Unsupported MethodHandle target constant type: {target:?}"
            )));
        }
    };
    let owner = thread
        .load_referenced_class(caller, constant_pool.try_get_class(class_index)?)
        .await?;
    let (name_index, descriptor_index) =
        constant_pool.try_get_name_and_type(name_and_type_index)?;
    let name = constant_pool.try_get_utf8(*name_index)?;
    let descriptor = constant_pool.try_get_utf8(*descriptor_index)?;
    let member_type = if matches!(target, Constant::FieldRef { .. }) {
        let field_type = FieldType::parse_java_str(descriptor)?.class_name();
        thread
            .load_referenced_class(caller, &JavaStr::cow_from_str(&field_type))
            .await?
            .to_object(thread)
            .await?
    } else {
        resolve_method_type(thread, caller, descriptor).await?
    };
    // The constant belongs to the referring class. A native frame has no Java caller
    // for MethodHandles.lookup(), and the JDK linker accepts the actual caller directly.
    let args = [
        caller.to_object(thread).await?,
        Value::Int(i32::from(reference_kind.kind())),
        owner.to_object(thread).await?,
        name.to_object(thread).await?,
        member_type,
    ];
    thread.try_invoke(
        "java/lang/invoke/MethodHandleNatives",
        "linkMethodHandleConstant(Ljava/lang/Class;ILjava/lang/Class;Ljava/lang/String;Ljava/lang/Object;)Ljava/lang/invoke/MethodHandle;",
        &args,
    ).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn bootstrap_handles_preserve_owner_and_invocation_type() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let caller = thread.class("Simple").await?;
        let mut pool = ConstantPool::new();
        let integer = pool.add_class("java/lang/Integer")?;
        let string = pool.add_class("java/lang/String")?;
        let list = pool.add_class("java/util/List")?;
        let simple = pool.add_class("Simple")?;
        let parse = pool.add_method_ref(integer, "parseInt", "(Ljava/lang/String;)I")?;
        let length = pool.add_method_ref(string, "length", "()I")?;
        let size = pool.add_interface_method_ref(list, "size", "()I")?;
        let constructor = pool.add_method_ref(simple, "<init>", "()V")?;
        let field = pool.add_field_ref(simple, "privateValue", "I")?;
        let answer = pool.add_field_ref(simple, "ANSWER", "I")?;
        let private_method = pool.add_method_ref(simple, "getPrivateValue", "()I")?;
        let max = pool.add_field_ref(integer, "MAX_VALUE", "I")?;
        for (kind, index, expected) in [
            (ReferenceKind::InvokeStatic, parse, "(Ljava/lang/String;)I"),
            (
                ReferenceKind::InvokeVirtual,
                length,
                "(Ljava/lang/String;)I",
            ),
            (ReferenceKind::InvokeInterface, size, "(Ljava/util/List;)I"),
            (ReferenceKind::NewInvokeSpecial, constructor, "()LSimple;"),
            (ReferenceKind::GetStatic, max, "()I"),
            (ReferenceKind::PutStatic, answer, "(I)V"),
            (ReferenceKind::InvokeSpecial, private_method, "(LSimple;)I"),
            (ReferenceKind::GetField, field, "(LSimple;)I"),
            (ReferenceKind::PutField, field, "(LSimple;I)V"),
        ] {
            let index = pool.add_method_handle(kind, index)?;
            let handle =
                resolve_constant_to_value(&*thread, &caller, &pool, pool.try_get(index)?).await?;
            let ty = thread
                .try_invoke(
                    "java/lang/invoke/MethodHandle",
                    "type()Ljava/lang/invoke/MethodType;",
                    &[handle],
                )
                .await?;
            let descriptor = thread
                .try_invoke(
                    "java/lang/invoke/MethodType",
                    "toMethodDescriptorString()Ljava/lang/String;",
                    &[ty],
                )
                .await?;
            assert_eq!(descriptor.as_string()?, expected);
        }
        Ok(())
    }

    #[tokio::test]
    async fn bootstrap_handle_checks_private_access_from_the_referring_class() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let caller = thread.class("HelloWorld").await?;
        let mut pool = ConstantPool::new();
        let owner = pool.add_class("Simple")?;
        let field = pool.add_field_ref(owner, "privateValue", "I")?;
        let handle = pool.add_method_handle(ReferenceKind::GetField, field)?;
        let error = resolve_constant_to_value(&*thread, &caller, &pool, pool.try_get(handle)?)
            .await
            .expect_err("unrelated class cannot resolve a private field handle");
        let ristretto_types::Error::Throwable(throwable) = error else {
            panic!("expected Java access error, got {error:?}");
        };
        assert_eq!(
            throwable.as_object_ref()?.class().name(),
            "java/lang/IllegalAccessError"
        );
        Ok(())
    }

    #[tokio::test]
    async fn bootstrap_method_type_constants_preserve_primitive_and_array_descriptors() -> Result<()>
    {
        let (_vm, thread) = crate::test::thread().await?;
        let caller = thread.class("java/lang/String").await?;
        let mut pool = ConstantPool::new();
        for descriptor in ["()V", "()J", "(ID[[Ljava/lang/String;[Z)[I"] {
            let index = pool.add_method_type(descriptor)?;
            let ty =
                resolve_constant_to_value(&*thread, &caller, &pool, pool.try_get(index)?).await?;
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
