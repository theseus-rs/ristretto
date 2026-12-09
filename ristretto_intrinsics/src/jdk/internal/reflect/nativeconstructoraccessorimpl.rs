use crate::java::lang::class;
use ristretto_classfile::VersionSpecification::Between;
use ristretto_classfile::{JAVA_11, JAVA_21};
use ristretto_classloader::{Class, Object, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::{self, InternalError};
use ristretto_types::Thread;
use ristretto_types::VM;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

/// Converts an object in a vector to a primitive value if it is a primitive object.
///
/// # Errors
///
/// If the object is not a primitive or cannot be converted to a primitive.
pub(crate) fn unbox_primitive(values: &mut [Value], index: usize) -> Result<()> {
    let Some(value) = values.get_mut(index) else {
        return Err(InternalError(format!("index out of bounds: {index}")));
    };
    let unboxed_value = {
        let reference = value.as_reference()?;
        let object = reference.as_object_ref()?;
        object.value("value")?
    };
    *value = unboxed_value;
    Ok(())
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
    let class = class::get_class(&thread, &class_object).await?;

    let mut descriptor = String::from("(");
    for (index, parameter_type) in parameter_types.iter().enumerate() {
        let parameter_type_class = class::get_class(&thread, parameter_type).await?;
        let class_name = parameter_type_class.name();
        let class_descriptor = Class::convert_to_descriptor(class_name);
        descriptor.push_str(class_descriptor.as_str());
        if parameter_type_class.is_primitive() {
            unbox_primitive(&mut arguments, index)?;
        }
    }
    descriptor.push_str(")V");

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
}
