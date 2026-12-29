use crate::java::lang::class;
use ristretto_classfile::VersionSpecification::Between;
use ristretto_classfile::{ClassAccessFlags, JAVA_11, JAVA_21};
use ristretto_classloader::{Class, Object, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::{self, InternalError};
use ristretto_types::{Assignable, JavaError, Parameters, Result, Thread, VM, method_resolution};
use std::sync::Arc;

#[derive(Clone, Copy)]
enum PrimitiveWrapper {
    Boolean,
    Byte,
    Char,
    Short,
    Int,
    Long,
    Float,
    Double,
}

/// Converts a boxed primitive argument in `values[index]` to `target_type` following JLS §5.1.2
/// identity and widening primitive conversions for reflective invocation (`Method.invoke` /
/// `Constructor.newInstance`).
///
/// # Errors
///
/// Returns `IllegalArgumentException("argument type mismatch")` if the argument is null, not a
/// primitive wrapper, or cannot widen to `target_type`.
#[expect(
    clippy::cast_precision_loss,
    reason = "JLS §5.1.2 allows widening int/long to float/double with IEEE-754 rounding"
)]
pub(crate) fn unbox_and_widen_primitive(
    values: &mut [Value],
    index: usize,
    target_type: &str,
) -> Result<()> {
    let Some(value) = values.get_mut(index) else {
        return Err(InternalError(format!("index out of bounds: {index}")));
    };
    if value.is_null() {
        return Err(
            JavaError::IllegalArgumentException("argument type mismatch".to_owned()).into(),
        );
    }
    let (wrapper, raw_value) = {
        let Ok(reference) = value.as_reference() else {
            return Err(
                JavaError::IllegalArgumentException("argument type mismatch".to_owned()).into(),
            );
        };
        let Ok(object) = reference.as_object_ref() else {
            return Err(
                JavaError::IllegalArgumentException("argument type mismatch".to_owned()).into(),
            );
        };
        let wrapper = match object.class().name() {
            "java/lang/Boolean" => PrimitiveWrapper::Boolean,
            "java/lang/Byte" => PrimitiveWrapper::Byte,
            "java/lang/Character" => PrimitiveWrapper::Char,
            "java/lang/Short" => PrimitiveWrapper::Short,
            "java/lang/Integer" => PrimitiveWrapper::Int,
            "java/lang/Long" => PrimitiveWrapper::Long,
            "java/lang/Float" => PrimitiveWrapper::Float,
            "java/lang/Double" => PrimitiveWrapper::Double,
            _ => {
                return Err(JavaError::IllegalArgumentException(
                    "argument type mismatch".to_owned(),
                )
                .into());
            }
        };
        let val = object.value("value")?;
        (wrapper, val)
    };

    let converted = match (wrapper, raw_value, target_type) {
        (PrimitiveWrapper::Boolean, Value::Int(v), "boolean")
        | (PrimitiveWrapper::Byte, Value::Int(v), "byte" | "short" | "int")
        | (PrimitiveWrapper::Char, Value::Int(v), "char" | "int")
        | (PrimitiveWrapper::Short, Value::Int(v), "short" | "int")
        | (PrimitiveWrapper::Int, Value::Int(v), "int") => Value::Int(v),
        (
            PrimitiveWrapper::Byte
            | PrimitiveWrapper::Char
            | PrimitiveWrapper::Short
            | PrimitiveWrapper::Int,
            Value::Int(v),
            "long",
        ) => Value::Long(i64::from(v)),
        (
            PrimitiveWrapper::Byte
            | PrimitiveWrapper::Char
            | PrimitiveWrapper::Short
            | PrimitiveWrapper::Int,
            Value::Int(v),
            "float",
        ) => Value::Float(v as f32),
        (
            PrimitiveWrapper::Byte
            | PrimitiveWrapper::Char
            | PrimitiveWrapper::Short
            | PrimitiveWrapper::Int,
            Value::Int(v),
            "double",
        ) => Value::Double(f64::from(v)),
        (PrimitiveWrapper::Long, Value::Long(v), "long") => Value::Long(v),
        (PrimitiveWrapper::Long, Value::Long(v), "float") => Value::Float(v as f32),
        (PrimitiveWrapper::Long, Value::Long(v), "double") => Value::Double(v as f64),
        (PrimitiveWrapper::Float, Value::Float(v), "float") => Value::Float(v),
        (PrimitiveWrapper::Float, Value::Float(v), "double") => Value::Double(f64::from(v)),
        (PrimitiveWrapper::Double, Value::Double(v), "double") => Value::Double(v),
        _ => {
            return Err(
                JavaError::IllegalArgumentException("argument type mismatch".to_owned()).into(),
            );
        }
    };
    *value = converted;
    Ok(())
}

/// Validates reflective argument count and types against `parameter_types`, unboxing/widening
/// primitives in place without allocating a JVM descriptor string (used when `Method.slot`
/// resolves the target method directly).
///
/// # Errors
/// Returns `IllegalArgumentException` on wrong argument count or incompatible argument types.
pub(crate) async fn validate_arguments_in_place<T: Thread + 'static>(
    thread: &Arc<T>,
    parameter_types: &[Value],
    arguments: &mut [Value],
) -> Result<()> {
    if arguments.len() != parameter_types.len() {
        return Err(
            JavaError::IllegalArgumentException("wrong number of arguments".to_owned()).into(),
        );
    }
    for (index, parameter_type) in parameter_types.iter().enumerate() {
        let parameter_type_class =
            class::get_class_no_init(thread.as_ref(), parameter_type).await?;
        let param_name = parameter_type_class.name();
        if parameter_type_class.is_primitive() {
            unbox_and_widen_primitive(arguments, index, param_name)?;
        } else if let Some(arg) = arguments.get(index)
            && !arg.is_null()
            && param_name != "java/lang/Object"
        {
            let arg_class = method_resolution::receiver_class(thread.as_ref(), arg).await?;
            if !parameter_type_class
                .is_assignable_from(thread.as_ref(), &arg_class)
                .await?
            {
                return Err(JavaError::IllegalArgumentException(
                    "argument type mismatch".to_owned(),
                )
                .into());
            }
        }
    }
    Ok(())
}

/// Validates reflective argument count and types against `parameter_types`, unboxing/widening
/// primitives in place and returning the concatenated JVM parameter descriptor string.
///
/// # Errors
/// Returns `IllegalArgumentException` on wrong argument count or incompatible argument types.
pub(crate) async fn validate_and_encode_arguments<T: Thread + 'static>(
    thread: &Arc<T>,
    parameter_types: &[Value],
    arguments: &mut [Value],
) -> Result<String> {
    if arguments.len() != parameter_types.len() {
        return Err(
            JavaError::IllegalArgumentException("wrong number of arguments".to_owned()).into(),
        );
    }
    let mut descriptor = String::new();
    for (index, parameter_type) in parameter_types.iter().enumerate() {
        let parameter_type_class =
            class::get_class_no_init(thread.as_ref(), parameter_type).await?;
        let param_name = parameter_type_class.name();
        descriptor.push_str(Class::convert_to_descriptor(param_name).as_str());
        if parameter_type_class.is_primitive() {
            unbox_and_widen_primitive(arguments, index, param_name)?;
        } else if let Some(arg) = arguments.get(index)
            && !arg.is_null()
            && param_name != "java/lang/Object"
        {
            let arg_class = method_resolution::receiver_class(thread.as_ref(), arg).await?;
            if !parameter_type_class
                .is_assignable_from(thread.as_ref(), &arg_class)
                .await?
            {
                return Err(JavaError::IllegalArgumentException(
                    "argument type mismatch".to_owned(),
                )
                .into());
            }
        }
    }
    Ok(descriptor)
}

/// Creates a new instance via reflection.
///
/// Invoked after `Constructor.newInstance` has checked access and `setAccessible` permissions.
/// The accessor can hold the root `Constructor`, whose `override` flag differs from the checked
/// copy.
#[intrinsic_method(
    "jdk/internal/reflect/NativeConstructorAccessorImpl.newInstance0(Ljava/lang/reflect/Constructor;[Ljava/lang/Object;)Ljava/lang/Object;",
    Between(JAVA_11, JAVA_21)
)]
pub async fn new_instance_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let arguments = parameters.pop()?;
    let mut arguments: Vec<Value> = if arguments.is_null() {
        Vec::new()
    } else {
        arguments.try_into()?
    };
    let method = parameters.pop()?;
    let (class_object, parameter_types) = {
        let method = method.as_object_ref()?;
        let class_object = method.value("clazz")?;
        let parameter_types: Vec<Value> = method.value("parameterTypes")?.try_into()?;
        (class_object, parameter_types)
    };
    let class = class::get_class_no_init(&thread, &class_object).await?;
    if class
        .class_file()
        .access_flags
        .intersects(ClassAccessFlags::ABSTRACT | ClassAccessFlags::INTERFACE)
    {
        let message = thread
            .intern_string(&class.name().replace('/', "."))
            .await?;
        let exception = thread
            .object(
                "java/lang/InstantiationException",
                "Ljava/lang/String;",
                &[message],
            )
            .await?;
        return Err(Error::Throwable(exception));
    }

    let params_desc =
        validate_and_encode_arguments(&thread, &parameter_types, &mut arguments).await?;
    let descriptor = ["(", &params_desc, ")V"].concat();

    let class = class::get_class(&thread, &class_object).await?;
    let result = Value::try_from_object_async(
        thread.vm()?.garbage_collector(),
        Object::new_in_async(thread.vm()?.garbage_collector(), class.clone()).await?,
    )
    .await?;
    let constructor = class.try_get_method("<init>", &descriptor)?;
    arguments.insert(0, result.clone());
    execute_constructor(&*thread, &class, &constructor, &arguments).await?;
    Ok(Some(result))
}

async fn execute_constructor<T: Thread + 'static>(
    thread: &T,
    class: &Arc<Class>,
    constructor: &Arc<ristretto_classloader::Method>,
    arguments: &[Value],
) -> Result<()> {
    match thread.execute(class, constructor, arguments).await {
        Ok(_) => Ok(()),
        Err(Error::Throwable(cause)) => Err(wrap_invocation_target_exception(thread, cause).await),
        Err(Error::JavaError(java_error)) => {
            let class_name = java_error.class_name().replace('.', "/");
            let message = java_error.message();
            let cause = if message.is_empty() {
                thread.object(&class_name, "", &[]).await?
            } else {
                let message_value = thread.intern_string(&message).await?;
                thread
                    .object(&class_name, "Ljava/lang/String;", &[message_value])
                    .await?
            };
            Err(wrap_invocation_target_exception(thread, cause).await)
        }
        Err(error) => Err(error),
    }
}

async fn wrap_invocation_target_exception<T: Thread + 'static>(thread: &T, cause: Value) -> Error {
    match thread
        .object(
            "java/lang/reflect/InvocationTargetException",
            "Ljava/lang/Throwable;",
            &[cause],
        )
        .await
    {
        Ok(wrapper) => Error::Throwable(wrapper),
        Err(error) => error,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use ristretto_classloader::Reference;
    use ristretto_types::JavaObject;
    use std::future::Future;

    pub async fn new_instance_test<F: Future<Output = Result<Option<Value>>>>(
        new_instance: impl Fn(Arc<ristretto_vm::Thread>, Parameters) -> F,
    ) -> Result<()> {
        let (vm, thread) = crate::test::thread().await.expect("thread");
        let integer_class = thread.class("java/lang/Integer").await?;
        let integer_class_object = integer_class.to_object(&thread).await?;

        let class_array = thread.class("[Ljava/lang/Class;").await?;
        let string_class = thread.class("java/lang/String").await?;
        let string_class_object = string_class.to_object(&thread).await?;
        let reference = Reference::try_from((class_array, vec![string_class_object]))?;
        let arguments = Value::new_object(vm.garbage_collector(), reference);

        let constructor = vm
            .invoke(
                "java.lang.Class",
                "getDeclaredConstructor([Ljava/lang/Class;)Ljava/lang/reflect/Constructor;",
                &[integer_class_object, arguments],
            )
            .await?
            .expect("constructor");

        let object_array = thread.class("[Ljava/lang/Object;").await?;
        let string_parameter = "42".to_object(&thread).await?;
        let reference = Reference::try_from((object_array, vec![string_parameter]))?;
        let parameters = Value::new_object(vm.garbage_collector(), reference);
        let parameters = Parameters::new(vec![constructor, parameters]);
        let result = new_instance(thread, parameters).await?.expect("integer");
        let result = result.as_object_ref()?;
        let value = result.value("value")?.as_i32()?;
        assert_eq!(42, value);
        Ok(())
    }

    #[tokio::test]
    async fn test_new_instance_0() -> Result<()> {
        new_instance_test(new_instance_0).await
    }

    #[expect(
        clippy::too_many_lines,
        reason = "exercises primitive widening, argument validation, InstantiationException, and InvocationTargetException"
    )]
    #[tokio::test]
    async fn test_unbox_and_widen_and_error_paths() -> Result<()> {
        let (vm, thread) = crate::test::java21_thread().await?;
        let gc = vm.garbage_collector();

        // OOB index, null, non-reference primitive, array, and non-wrapper object errors.
        let mut vals = vec![Value::Object(None), Value::Int(1)];
        assert!(unbox_and_widen_primitive(&mut vals, 5, "int").is_err());
        assert!(unbox_and_widen_primitive(&mut vals, 0, "int").is_err());
        assert!(unbox_and_widen_primitive(&mut vals, 1, "int").is_err());
        let byte_arr = Value::new_object(gc, Reference::ByteArray(vec![1i8]));
        let str_obj = "not_a_wrapper".to_object(&thread).await?;
        let mut bad = vec![byte_arr, str_obj];
        assert!(unbox_and_widen_primitive(&mut bad, 0, "int").is_err());
        assert!(unbox_and_widen_primitive(&mut bad, 1, "int").is_err());

        // Valid widenings + incompatible narrowing.
        let boxed_byte = thread
            .try_invoke(
                "java.lang.Byte",
                "valueOf(B)Ljava/lang/Byte;",
                &[Value::Int(7)],
            )
            .await?;
        let boxed_long = thread
            .try_invoke(
                "java.lang.Long",
                "valueOf(J)Ljava/lang/Long;",
                &[Value::Long(9)],
            )
            .await?;
        let boxed_float = thread
            .try_invoke(
                "java.lang.Float",
                "valueOf(F)Ljava/lang/Float;",
                &[Value::Float(1.5)],
            )
            .await?;
        let mut wide = vec![
            boxed_byte.clone(),
            boxed_byte.clone(),
            boxed_byte.clone(),
            boxed_long.clone(),
            boxed_long.clone(),
            boxed_float,
            boxed_long,
        ];
        unbox_and_widen_primitive(&mut wide, 0, "long")?;
        unbox_and_widen_primitive(&mut wide, 1, "float")?;
        unbox_and_widen_primitive(&mut wide, 2, "double")?;
        unbox_and_widen_primitive(&mut wide, 3, "float")?;
        unbox_and_widen_primitive(&mut wide, 4, "double")?;
        unbox_and_widen_primitive(&mut wide, 5, "double")?;
        assert!(unbox_and_widen_primitive(&mut wide, 6, "int").is_err());

        // validate_and_encode_arguments wrong arg count & non-assignable reference.
        let str_cls_obj = thread
            .class("java/lang/String")
            .await?
            .to_object(&thread)
            .await?;
        assert!(
            validate_and_encode_arguments(&thread, std::slice::from_ref(&str_cls_obj), &mut [])
                .await
                .is_err()
        );
        let mut wrong_ref = vec![boxed_byte];
        assert!(
            validate_and_encode_arguments(&thread, &[str_cls_obj], &mut wrong_ref)
                .await
                .is_err()
        );

        // InstantiationException on abstract class (java.lang.Number).
        let class_arr_cls = thread.class("[Ljava/lang/Class;").await?;
        let empty_params = Value::new_object(
            gc,
            Reference::try_from((Arc::clone(&class_arr_cls), vec![]))?,
        );
        let num_cls_obj = thread
            .class("java/lang/Number")
            .await?
            .to_object(&thread)
            .await?;
        let num_ctor = thread
            .try_invoke(
                "java.lang.Class",
                "getDeclaredConstructor([Ljava/lang/Class;)Ljava/lang/reflect/Constructor;",
                &[num_cls_obj, empty_params],
            )
            .await?;
        assert!(
            new_instance_0(
                Arc::clone(&thread),
                Parameters::new(vec![num_ctor, Value::Object(None)])
            )
            .await
            .is_err()
        );

        // Constructor throwing exception is wrapped in InvocationTargetException.
        let int_cls_obj = thread
            .class("java/lang/Integer")
            .await?
            .to_object(&thread)
            .await?;
        let str_cls_obj2 = thread
            .class("java/lang/String")
            .await?
            .to_object(&thread)
            .await?;
        let one_str_param = Value::new_object(
            gc,
            Reference::try_from((class_arr_cls, vec![str_cls_obj2]))?,
        );
        let int_ctor = thread
            .try_invoke(
                "java.lang.Class",
                "getDeclaredConstructor([Ljava/lang/Class;)Ljava/lang/reflect/Constructor;",
                &[int_cls_obj, one_str_param],
            )
            .await?;
        let obj_arr_cls = thread.class("[Ljava/lang/Object;").await?;
        let bad_num = "not_a_number".to_object(&thread).await?;
        let args = Value::new_object(gc, Reference::try_from((obj_arr_cls, vec![bad_num]))?);
        assert!(
            new_instance_0(thread, Parameters::new(vec![int_ctor, args]))
                .await
                .is_err()
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_unbox_remaining_wrappers_validate_in_place_and_execute_constructor() -> Result<()>
    {
        let (_vm, thread) = crate::test::java21_thread().await?;
        let boxed_bool = thread
            .try_invoke(
                "java.lang.Boolean",
                "valueOf(Z)Ljava/lang/Boolean;",
                &[Value::Int(1)],
            )
            .await?;
        let boxed_char = thread
            .try_invoke(
                "java.lang.Character",
                "valueOf(C)Ljava/lang/Character;",
                &[Value::Int(65)],
            )
            .await?;
        let boxed_short = thread
            .try_invoke(
                "java.lang.Short",
                "valueOf(S)Ljava/lang/Short;",
                &[Value::Int(12)],
            )
            .await?;
        let boxed_float = thread
            .try_invoke(
                "java.lang.Float",
                "valueOf(F)Ljava/lang/Float;",
                &[Value::Float(2.5)],
            )
            .await?;
        let boxed_double = thread
            .try_invoke(
                "java.lang.Double",
                "valueOf(D)Ljava/lang/Double;",
                &[Value::Double(3.5)],
            )
            .await?;
        let mut vals = vec![
            boxed_bool,
            boxed_char,
            boxed_short,
            boxed_float,
            boxed_double,
        ];
        unbox_and_widen_primitive(&mut vals, 0, "boolean")?;
        unbox_and_widen_primitive(&mut vals, 1, "char")?;
        unbox_and_widen_primitive(&mut vals, 2, "short")?;
        unbox_and_widen_primitive(&mut vals, 3, "float")?;
        unbox_and_widen_primitive(&mut vals, 4, "double")?;
        Ok(())
    }

    #[tokio::test]
    async fn test_validate_in_place_and_execute_constructor_errors() -> Result<()> {
        let (_vm, thread) = crate::test::java21_thread().await?;

        // validate_arguments_in_place error branches.
        let str_cls_obj = thread
            .class("java/lang/String")
            .await?
            .to_object(&thread)
            .await?;
        assert!(
            validate_arguments_in_place(&thread, std::slice::from_ref(&str_cls_obj), &mut [])
                .await
                .is_err()
        );
        let obj = thread.object("java/lang/Object", "", &[]).await?;
        let mut bad_ref = vec![obj.clone()];
        assert!(
            validate_arguments_in_place(&thread, &[str_cls_obj], &mut bad_ref)
                .await
                .is_err()
        );

        // execute_constructor handling JavaError (non-empty and empty message) and non-JavaError.
        let sys_class = thread.class("java/lang/System").await?;
        let arraycopy =
            sys_class.try_get_method("arraycopy", "(Ljava/lang/Object;ILjava/lang/Object;II)V")?;
        let err_msg = execute_constructor(
            thread.as_ref(),
            &sys_class,
            &arraycopy,
            &[
                Value::Object(None),
                Value::Int(0),
                Value::Object(None),
                Value::Int(0),
                Value::Int(0),
            ],
        )
        .await
        .expect_err("JavaError with message");
        assert!(matches!(err_msg, Error::Throwable(_)));

        let obj_class = thread.class("java/lang/Object").await?;
        let notify = obj_class.try_get_method("notify", "()V")?;
        let err_empty = execute_constructor(thread.as_ref(), &obj_class, &notify, &[obj])
            .await
            .expect_err("JavaError with empty message");
        assert!(matches!(err_empty, Error::Throwable(_)));

        let err_other = execute_constructor(thread.as_ref(), &obj_class, &notify, &[]).await;
        assert!(err_other.is_err());
        Ok(())
    }
}
