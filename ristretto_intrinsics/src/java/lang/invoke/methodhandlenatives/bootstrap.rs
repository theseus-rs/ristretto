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

    #[tokio::test]
    async fn test_resolve_constant_primitives_strings_classes_dynamic_and_errors() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let caller = thread.class("java/lang/String").await?;
        let mut pool = ConstantPool::new();
        let i_idx = pool.add_integer(42)?;
        let f_idx = pool.add_float(1.5)?;
        let l_idx = pool.add_long(99)?;
        let d_idx = pool.add_double(2.5)?;
        let s_idx = pool.add_string("hello")?;
        let c_idx = pool.add_class("java/lang/Integer")?;
        let utf8_idx = pool.add_utf8("rawUtf8")?;
        let str_cls = pool.add_class("java/lang/String")?;
        let len_ref = pool.add_method_ref(str_cls, "length", "()I")?;
        let mh1 = pool.add_method_handle(ReferenceKind::InvokeVirtual, len_ref)?;
        let mh2 = pool.add_method_handle(ReferenceKind::InvokeVirtual, mh1)?;
        let bad_mh = pool.add_method_handle(ReferenceKind::InvokeStatic, i_idx)?;

        assert_eq!(
            resolve_constant_to_value(&*thread, &caller, &pool, pool.try_get(i_idx)?).await?,
            Value::Int(42)
        );
        assert_eq!(
            resolve_constant_to_value(&*thread, &caller, &pool, pool.try_get(f_idx)?).await?,
            Value::Float(1.5)
        );
        assert_eq!(
            resolve_constant_to_value(&*thread, &caller, &pool, pool.try_get(l_idx)?).await?,
            Value::Long(99)
        );
        assert_eq!(
            resolve_constant_to_value(&*thread, &caller, &pool, pool.try_get(d_idx)?).await?,
            Value::Double(2.5)
        );
        assert_eq!(
            resolve_constant_to_value(&*thread, &caller, &pool, pool.try_get(s_idx)?)
                .await?
                .as_string()?,
            "hello"
        );
        assert!(
            !resolve_constant_to_value(&*thread, &caller, &pool, pool.try_get(c_idx)?)
                .await?
                .is_null()
        );

        // Dynamic constant placeholder returns null
        let dyn_const = Constant::Dynamic {
            bootstrap_method_attr_index: 0,
            name_and_type_index: 0,
        };
        assert!(
            resolve_constant_to_value(&*thread, &caller, &pool, &dyn_const)
                .await?
                .is_null()
        );
        // Unsupported constant (Utf8) returns InternalError
        assert!(
            resolve_constant_to_value(&*thread, &caller, &pool, pool.try_get(utf8_idx)?)
                .await
                .is_err()
        );
        // Nested MethodHandle resolves recursively
        assert!(
            !resolve_constant_to_value(&*thread, &caller, &pool, pool.try_get(mh2)?)
                .await?
                .is_null()
        );
        // MethodHandle with unsupported target constant returns InternalError
        assert!(
            resolve_constant_to_value(&*thread, &caller, &pool, pool.try_get(bad_mh)?)
                .await
                .is_err()
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_copy_out_bootstrap_arguments_resolve_fallback_and_errors() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let caller_cls = thread.class("java/lang/String").await?;
        let caller = caller_cls.to_object(&thread).await?;
        let cp = caller_cls.constant_pool();
        let valid_class_idx = (1..=u16::try_from(cp.len()).unwrap_or(1))
            .find(|&i| matches!(cp.try_get(i), Ok(Constant::Class(_))))
            .expect("class cp entry");
        let sentinel = "MISSING".to_object(&thread).await?;
        let obj_arr_cls = thread.class("[Ljava/lang/Object;").await?;

        // 1. resolve=true with valid entry, invalid CP index (9999), and out-of-range index_info
        let index_info = Value::new_object(
            gc,
            Reference::from(vec![i32::from(valid_class_idx), 9999i32]),
        );
        let buffer = Value::new_object(
            gc,
            Reference::try_from((obj_arr_cls.clone(), vec![Value::Object(None); 2]))?,
        );
        let params = Parameters::new(vec![
            caller.clone(),
            index_info.clone(),
            Value::Int(0),
            Value::Int(3), // end > index_info.len() tests `else { continue; }`
            buffer.clone(),
            Value::Int(0),
            Value::Int(1), // resolve = true
            sentinel.clone(),
        ]);
        copy_out_bootstrap_arguments(thread.clone(), params).await?;
        {
            let (_, elems) = buffer.as_class_vec_ref()?;
            assert!(!elems.first().expect("0").is_null());
            assert_eq!(elems.get(1).expect("1").as_string()?, "MISSING");
        }

        // 2. resolve=false & buffer shorter than values (`if pos >= buffer_array.len() { break; }`)
        let small_buf = Value::new_object(
            gc,
            Reference::try_from((obj_arr_cls, vec![Value::Object(None)]))?,
        );
        let params2 = Parameters::new(vec![
            caller.clone(),
            index_info.clone(),
            Value::Int(0),
            Value::Int(2),
            small_buf,
            Value::Int(0),
            Value::Int(0), // resolve = false
            sentinel.clone(),
        ]);
        copy_out_bootstrap_arguments(thread.clone(), params2).await?;

        // 3. Non-array buffer -> InternalError("buf is not an array")
        let non_array = thread
            .object("java/lang/Object", "", &[] as &[Value])
            .await?;
        let params3 = Parameters::new(vec![
            caller,
            index_info,
            Value::Int(0),
            Value::Int(1),
            non_array,
            Value::Int(0),
            Value::Int(0),
            sentinel,
        ]);
        assert!(copy_out_bootstrap_arguments(thread, params3).await.is_err());
        Ok(())
    }
}
