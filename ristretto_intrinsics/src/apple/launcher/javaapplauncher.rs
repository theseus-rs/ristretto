use crate::java::lang::class;
use ahash::AHashMap;
use ristretto_classfile::JAVA_8;
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classloader::{Class, Value};
use ristretto_gc::sync::RwLock;
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaError::NullPointerException;
use ristretto_types::{Parameters, Result, Thread, VM};
use std::sync::Arc;

#[derive(Default)]
struct JavaAppLauncherRegistry {
    objects: RwLock<AHashMap<i64, Value>>,
}

impl JavaAppLauncherRegistry {
    fn for_vm<V: VM>(vm: &V) -> Result<Arc<Self>> {
        vm.resource_manager().get_or_init(Self::default)
    }
}

#[intrinsic_method(
    "apple/launcher/JavaAppLauncher.nativeConvertAndRelease(J)Ljava/lang/Object;",
    LessThanOrEqual(JAVA_8)
)]
pub fn native_convert_and_release<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let handle = parameters.pop_long()?;
    if handle == 0 {
        return Ok(Some(Value::Object(None)));
    }
    let vm = thread.vm()?;
    let value = JavaAppLauncherRegistry::for_vm(&*vm)?
        .objects
        .write()
        .remove(&handle)
        .unwrap_or(Value::Object(None));
    Ok(Some(value))
}

#[intrinsic_method(
    "apple/launcher/JavaAppLauncher.nativeInvokeNonPublic(Ljava/lang/Class;Ljava/lang/reflect/Method;[Ljava/lang/String;)V",
    LessThanOrEqual(JAVA_8)
)]
pub async fn native_invoke_non_public<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let args_array = parameters.pop()?;
    let method_ref = parameters.pop_reference()?;
    let class_ref = parameters.pop_reference()?;

    let Some(method_obj) = method_ref else {
        return Err(NullPointerException(Some("method is null".to_string())).into());
    };
    let method_val = Value::Object(Some(method_obj));
    let (name, declaring_class_val, parameter_types, return_type) = {
        let view = method_val.as_object_ref()?;
        let parameter_types: Vec<Value> = view.value("parameterTypes")?.try_into()?;
        let clazz = view.value("clazz")?;
        let declaring_class_val = if clazz.is_null() {
            Value::Object(class_ref)
        } else {
            clazz
        };
        (
            view.value("name")?.as_string()?,
            declaring_class_val,
            parameter_types,
            view.value("returnType")?,
        )
    };

    if declaring_class_val.is_null() {
        return Err(NullPointerException(Some("class is null".to_string())).into());
    }

    let declaring_class = class::get_class(&thread, &declaring_class_val).await?;
    let mut param_descriptors = String::new();
    for param_type in &parameter_types {
        let param_class = class::get_class(&thread, param_type).await?;
        param_descriptors.push_str(&Class::convert_to_descriptor(param_class.name()));
    }
    let return_class = class::get_class(&thread, &return_type).await?;
    let return_descriptor = Class::convert_to_descriptor(return_class.name());
    let descriptor = format!("({param_descriptors}){return_descriptor}");

    let method = declaring_class.try_get_method(&name, &descriptor)?;
    let _ = thread
        .execute(&declaring_class, &method, &[args_array])
        .await?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classloader::Reference;
    use ristretto_types::JavaObject;

    #[tokio::test]
    async fn test_native_convert_and_release() -> Result<()> {
        let (vm, thread) = crate::test::java8_thread().await?;
        let value = "application arguments".to_object(&thread).await?;
        JavaAppLauncherRegistry::for_vm(vm.as_ref())?
            .objects
            .write()
            .insert(1, value.clone());
        for (handle, expected) in [
            (0, Value::Object(None)),
            (1, value),
            (1, Value::Object(None)),
        ] {
            let result = native_convert_and_release(
                thread.clone(),
                Parameters::new(vec![Value::Long(handle)]),
            )?;
            assert_eq!(result, Some(expected));
        }
        Ok(())
    }

    #[tokio::test]
    async fn invokes_the_reflected_private_static_overload_with_the_launch_arguments() -> Result<()>
    {
        let (vm, thread) = crate::test::java8_thread().await?;
        let arrays = thread
            .class("java/util/Arrays")
            .await?
            .to_object(&thread)
            .await?;
        let object_array = thread
            .class("[Ljava/lang/Object;")
            .await?
            .to_object(&thread)
            .await?;
        let types = Reference::try_from((
            thread.class("[Ljava/lang/Class;").await?,
            vec![object_array],
        ))?;
        let method = vm
            .invoke(
                "java.lang.Class",
                "getDeclaredMethod(Ljava/lang/String;[Ljava/lang/Class;)Ljava/lang/reflect/Method;",
                &[
                    arrays.clone(),
                    "legacyMergeSort".to_object(&thread).await?,
                    Value::new_object(vm.garbage_collector(), types),
                ],
            )
            .await?
            .expect("private Java 8 Arrays method");
        let a = "a".to_object(&thread).await?;
        let z = "z".to_object(&thread).await?;
        let strings = Reference::try_from((
            thread.class("[Ljava/lang/String;").await?,
            vec![z.clone(), a.clone()],
        ))?;
        let args = Value::new_object(vm.garbage_collector(), strings);
        let result =
            native_invoke_non_public(thread, Parameters::new(vec![arrays, method, args.clone()]))
                .await?;
        assert_eq!(result, None);
        let sorted: Vec<Value> = args.try_into()?;
        assert_eq!(sorted, [a, z]);
        Ok(())
    }

    #[tokio::test]
    async fn test_native_invoke_non_public_null_method() {
        let (_vm, thread) = crate::test::java8_thread().await.expect("thread");
        let result = native_invoke_non_public(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
            ]),
        )
        .await;
        assert!(matches!(
            result,
            Err(ristretto_types::Error::JavaError(NullPointerException(_)))
        ));
    }
}
