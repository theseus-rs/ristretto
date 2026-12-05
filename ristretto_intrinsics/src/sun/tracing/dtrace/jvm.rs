use crate::java::lang::classloader::{
    class_object_from_bytes, defining_class_loader, set_defining_class_loader,
};
use ahash::AHashSet;
use portable_atomic::{AtomicI64, Ordering};
use ristretto_classfile::JAVA_8;
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classloader::Value;
use ristretto_gc::sync::RwLock;
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaError::NullPointerException;
use ristretto_types::{Parameters, Result, Thread, VM};
use std::sync::Arc;

struct DTraceState {
    next_handle: AtomicI64,
    activations: RwLock<AHashSet<i64>>,
}

impl DTraceState {
    fn for_vm<V: VM>(vm: &V) -> Result<Arc<Self>> {
        vm.resource_manager().get_or_init(|| Self {
            next_handle: AtomicI64::new(1),
            activations: RwLock::new(AHashSet::new()),
        })
    }
}

#[intrinsic_method(
    "sun/tracing/dtrace/JVM.activate0(Ljava/lang/String;[Lsun/tracing/dtrace/DTraceProvider;)J",
    LessThanOrEqual(JAVA_8)
)]
pub fn activate_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _providers = parameters.pop_reference()?;
    let _module_name = parameters.pop_reference()?;
    let vm = thread.vm()?;
    let state = DTraceState::for_vm(&*vm)?;
    let handle = state.next_handle.fetch_add(1, Ordering::Relaxed);
    state.activations.write().insert(handle);
    Ok(Some(Value::Long(handle)))
}

#[intrinsic_method(
    "sun/tracing/dtrace/JVM.defineClass0(Ljava/lang/ClassLoader;Ljava/lang/String;[BII)Ljava/lang/Class;",
    LessThanOrEqual(JAVA_8)
)]
pub async fn define_class_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let length = parameters.pop_int()?;
    let offset = parameters.pop_int()?;
    let bytes_val = parameters.pop()?;
    let name_ref = parameters.pop_reference()?;
    let loader_val = parameters.pop()?;

    if bytes_val.is_null() {
        return Err(NullPointerException(Some("class bytes array is null".to_string())).into());
    }

    let bytes: Vec<u8> = bytes_val
        .as_byte_vec_ref()?
        .iter()
        .map(|&byte| byte.cast_unsigned())
        .collect();
    let expected_name = match name_ref {
        Some(obj) => Some(Value::Object(Some(obj)).as_string()?),
        None => None,
    };

    let defining_loader = defining_class_loader(&thread, &loader_val).await?;
    let class_object = class_object_from_bytes(
        &thread,
        expected_name,
        None,
        &bytes,
        offset,
        length,
        defining_loader,
        Value::Object(None),
        false,
    )
    .await?;
    set_defining_class_loader(&class_object, &loader_val)?;
    Ok(Some(class_object))
}

#[intrinsic_method("sun/tracing/dtrace/JVM.dispose0(J)V", LessThanOrEqual(JAVA_8))]
pub fn dispose_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let activation_handle = parameters.pop_long()?;
    let vm = thread.vm()?;
    let state = DTraceState::for_vm(&*vm)?;
    state.activations.write().remove(&activation_handle);
    Ok(None)
}

#[intrinsic_method(
    "sun/tracing/dtrace/JVM.isEnabled0(Ljava/lang/reflect/Method;)Z",
    LessThanOrEqual(JAVA_8)
)]
pub fn is_enabled_0<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _method = parameters.pop_reference()?;
    Ok(Some(Value::from(false)))
}

#[intrinsic_method("sun/tracing/dtrace/JVM.isSupported0()Z", LessThanOrEqual(JAVA_8))]
pub fn is_supported_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    // Matches OpenJDK without DTrace USDT privileges so ProviderFactory falls back cleanly to
    // NullProviderFactory.
    Ok(Some(Value::from(false)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_activate_and_dispose_0() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let handle = activate_0(
            thread.clone(),
            Parameters::new(vec![Value::Object(None), Value::Object(None)]),
        )?
        .expect("handle")
        .as_i64()?;
        assert!(handle >= 1);
        let disposed = dispose_0(thread, Parameters::new(vec![Value::Long(handle)]))?;
        assert_eq!(disposed, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_define_class_0_null_bytes_throws_npe() {
        let (_vm, thread) = crate::test::java8_thread().await.expect("thread");
        let result = define_class_0(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
                Value::Int(0),
                Value::Int(0),
            ]),
        )
        .await;
        assert!(matches!(
            result,
            Err(ristretto_types::Error::JavaError(NullPointerException(_)))
        ));
    }

    #[tokio::test]
    async fn test_define_class_0_valid_classfile() -> Result<()> {
        let (vm, thread) = crate::test::java8_thread().await?;
        let mut class_file = ristretto_classfile::ClassFile {
            version: JAVA_8,
            ..Default::default()
        };
        let class_name_idx = class_file
            .constant_pool
            .add_class("DTraceSyntheticProvider")?;
        let super_idx = class_file.constant_pool.add_class("java/lang/Object")?;
        class_file.this_class = class_name_idx;
        class_file.super_class = super_idx;
        let mut raw = Vec::new();
        class_file.to_bytes(&mut raw)?;
        let len = i32::try_from(raw.len())?;
        let signed: Vec<i8> = raw.into_iter().map(u8::cast_signed).collect();
        let bytes_val = Value::new_object(
            vm.garbage_collector(),
            ristretto_classloader::Reference::from(signed),
        );
        let name_val =
            ristretto_types::JavaObject::to_object(&"DTraceSyntheticProvider", &thread).await?;
        let defined = define_class_0(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                name_val,
                bytes_val,
                Value::Int(0),
                Value::Int(len),
            ]),
        )
        .await?
        .expect("defined class");
        let defined_name = defined.as_object_ref()?.value("name")?.as_string()?;
        assert_eq!(defined_name, "DTraceSyntheticProvider");
        Ok(())
    }

    #[tokio::test]
    async fn test_is_enabled_0() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = is_enabled_0(thread, Parameters::new(vec![Value::Object(None)]))?;
        assert_eq!(result, Some(Value::from(false)));
        Ok(())
    }

    #[tokio::test]
    async fn test_is_supported_0() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = is_supported_0(thread, Parameters::default())?;
        assert_eq!(result, Some(Value::from(false)));
        Ok(())
    }
}
