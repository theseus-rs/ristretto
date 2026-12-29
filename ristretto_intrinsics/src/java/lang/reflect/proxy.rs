use crate::bounds;
use crate::java::lang::classloader::defining_class_loader;
use ristretto_classfile::ClassFile;
use ristretto_classfile::JAVA_8;
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classloader::{Class, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaError::ClassFormatError;
use ristretto_types::JavaObject;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;
use tracing::error;
use zerocopy::transmute_ref;

#[intrinsic_method(
    "java/lang/reflect/Proxy.defineClass0(Ljava/lang/ClassLoader;Ljava/lang/String;[BII)Ljava/lang/Class;",
    LessThanOrEqual(JAVA_8)
)]
pub async fn define_class_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let length = parameters.pop_int()?;
    let offset = parameters.pop_int()?;
    let bytes = parameters.pop()?;
    let _name = parameters.pop()?;
    let class_loader = parameters.pop()?;

    let bytes = {
        let bytes = bytes.as_byte_vec_ref()?;
        let bytes: &[u8] = transmute_ref!(&*bytes);
        bytes.to_vec()
    };
    let offset = usize::try_from(offset)?;
    let length = usize::try_from(length)?;
    let end = offset.checked_add(length).ok_or_else(|| {
        ristretto_types::Error::InternalError("defineClass0 range overflow".into())
    })?;
    let class_bytes = bounds::range(&bytes, offset..end, "Proxy.defineClass0 bytes")?;
    let vm = thread.vm()?;
    let mut retransform_base_bytes: Option<Vec<u8>> = None;
    let transformed_owned: Vec<u8>;
    let effective_bytes: &[u8] = if ristretto_types::InstrumentationManager::try_for_vm(&*vm)
        .is_some_and(|mgr| mgr.has_active_transformers())
    {
        let parsed_name = ClassFile::from_bytes(class_bytes)
            .map_err(|error| ClassFormatError(error.to_string()))?
            .class_name()
            .map_err(|error| ClassFormatError(error.to_string()))?
            .to_str_lossy()
            .into_owned();
        let (final_bytes, base_bytes) = thread
            .transform_class_file_bytes(ristretto_types::ClassTransformRequest {
                class_loader: &class_loader,
                module: &Value::Object(None),
                class_name: &parsed_name,
                class_being_redefined: &Value::Object(None),
                protection_domain: &Value::Object(None),
                classfile_buffer: class_bytes.to_vec(),
                is_retransform: false,
            })
            .await?;
        retransform_base_bytes = Some(base_bytes);
        transformed_owned = final_bytes;
        &transformed_owned
    } else {
        class_bytes
    };

    let class_file = match ClassFile::from_bytes(effective_bytes) {
        Ok(class_file) => class_file,
        Err(error) => {
            error!("ClassFormatError in Proxy.defineClass0: {error}");
            return Err(ClassFormatError(error.to_string()).into());
        }
    };

    let defining_loader = defining_class_loader(&thread, &class_loader).await?;
    let class = Class::from(defining_loader, class_file)?;
    if let Some(base) = retransform_base_bytes {
        class.set_retransform_base_bytes(Some(Arc::from(base)));
    }
    thread.register_class(class.clone()).await?;
    let class_object = class.to_object(&thread).await?;

    if !class_loader.is_null() {
        let mut object = class_object.as_object_mut()?;
        object.set_value("classLoader", class_loader)?;
    }

    Ok(Some(class_object))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classfile::{ClassAccessFlags, ConstantPool};
    use ristretto_classloader::Reference;
    use ristretto_types::{AgentCapabilities, InstrumentationManager, VM};

    fn synthetic_class_bytes(class_name: &str) -> Result<Vec<i8>> {
        let mut constant_pool = ConstantPool::default();
        let this_class = constant_pool.add_class(class_name)?;
        let super_class = constant_pool.add_class("java/lang/Object")?;
        let class_file = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            constant_pool,
            this_class,
            super_class,
            ..Default::default()
        };
        let mut raw = Vec::new();
        class_file.to_bytes(&mut raw)?;
        Ok(raw.into_iter().map(u8::cast_signed).collect())
    }

    #[tokio::test]
    async fn test_define_class_0() -> Result<()> {
        let (vm, thread) = crate::test::java8_thread().await?;
        // Empty parameters -> error
        assert!(
            define_class_0(thread.clone(), Parameters::default())
                .await
                .is_err()
        );

        // Valid class with null classLoader
        let bytes = synthetic_class_bytes("com/example/SyntheticProxyA")?;
        let len = i32::try_from(bytes.len())?;
        let bytes_val = Value::new_object(vm.garbage_collector(), Reference::from(bytes));
        let params = Parameters::new(vec![
            Value::Object(None),
            Value::Object(None),
            bytes_val,
            Value::Int(0),
            Value::Int(len),
        ]);
        let defined = define_class_0(thread.clone(), params)
            .await?
            .expect("class");
        assert!(!defined.is_null());

        // Valid class with non-null classLoader
        let sys_loader = thread
            .try_invoke(
                "java.lang.ClassLoader",
                "getSystemClassLoader()Ljava/lang/ClassLoader;",
                &[] as &[Value],
            )
            .await?;
        let bytes2 = synthetic_class_bytes("com/example/SyntheticProxyB")?;
        let len2 = i32::try_from(bytes2.len())?;
        let second_bytes_val = Value::new_object(vm.garbage_collector(), Reference::from(bytes2));
        let params2 = Parameters::new(vec![
            sys_loader,
            Value::Object(None),
            second_bytes_val,
            Value::Int(0),
            Value::Int(len2),
        ]);
        let defined2 = define_class_0(thread, params2).await?.expect("class");
        let obj = defined2.as_object_ref()?;
        assert!(!obj.value("classLoader")?.is_null());
        Ok(())
    }

    #[tokio::test]
    async fn test_define_class_0_errors_and_transformer() -> Result<()> {
        let (vm, thread) = crate::test::java8_thread().await?;
        let bad_bytes =
            Value::new_object(vm.garbage_collector(), Reference::from(vec![0i8, 1, 2, 3]));

        // Range overflow (i32::MAX + 1)
        let overflow_params = Parameters::new(vec![
            Value::Object(None),
            Value::Object(None),
            bad_bytes.clone(),
            Value::Int(i32::MAX),
            Value::Int(1),
        ]);
        assert!(
            define_class_0(thread.clone(), overflow_params)
                .await
                .is_err()
        );

        // Invalid class bytes -> ClassFormatError
        let bad_params = Parameters::new(vec![
            Value::Object(None),
            Value::Object(None),
            bad_bytes.clone(),
            Value::Int(0),
            Value::Int(4),
        ]);
        assert!(matches!(
            define_class_0(thread.clone(), bad_params).await,
            Err(ristretto_types::Error::JavaError(ClassFormatError(_)))
        ));

        // Activate instrumentation transformer and exercise both valid and invalid class bytes
        let mgr = InstrumentationManager::for_vm(&*vm)?;
        let entry =
            mgr.register_agent("proxy.jar".to_string(), AgentCapabilities::default(), false);
        mgr.set_has_transformers(entry.handle(), true);

        let valid_bytes = synthetic_class_bytes("com/example/SyntheticProxyTransformed")?;
        let valid_len = i32::try_from(valid_bytes.len())?;
        let valid_val = Value::new_object(vm.garbage_collector(), Reference::from(valid_bytes));
        let xform_params = Parameters::new(vec![
            Value::Object(None),
            Value::Object(None),
            valid_val,
            Value::Int(0),
            Value::Int(valid_len),
        ]);
        let defined = define_class_0(thread.clone(), xform_params)
            .await?
            .expect("class");
        assert!(!defined.is_null());

        let bad_xform_params = Parameters::new(vec![
            Value::Object(None),
            Value::Object(None),
            bad_bytes,
            Value::Int(0),
            Value::Int(4),
        ]);
        assert!(matches!(
            define_class_0(thread, bad_xform_params).await,
            Err(ristretto_types::Error::JavaError(ClassFormatError(_)))
        ));
        Ok(())
    }
}
