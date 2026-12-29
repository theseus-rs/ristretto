use crate::management::gc_info;
use ristretto_classfile::JAVA_8;
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

const BUILDER_SIG: &str = "Lsun/management/GcInfoBuilder;";

#[intrinsic_method(
    "sun/management/GcInfoBuilder.fillGcAttributeInfo(Ljava/lang/management/GarbageCollectorMXBean;I[Ljava/lang/String;[C[Ljava/lang/String;)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn fill_gc_attribute_info<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _arg4 = parameters.pop_reference()?;
    let _arg3 = parameters.pop_reference()?;
    let _arg2 = parameters.pop_reference()?;
    let _arg1 = parameters.pop_int()?;
    let _arg0 = parameters.pop_reference()?;
    let _ = parameters.pop_reference(); // receiver `this`
    Ok(None)
}

#[intrinsic_method(
    "sun/management/GcInfoBuilder.getLastGcInfo0(Ljava/lang/management/GarbageCollectorMXBean;I[Ljava/lang/Object;[C[Ljava/lang/management/MemoryUsage;[Ljava/lang/management/MemoryUsage;)Lcom/sun/management/GcInfo;",
    LessThanOrEqual(JAVA_8)
)]
pub async fn get_last_gc_info_0<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    gc_info::get_last_gc_info_0(&thread, parameters, BUILDER_SIG).await
}

#[intrinsic_method(
    "sun/management/GcInfoBuilder.getNumGcExtAttributes(Ljava/lang/management/GarbageCollectorMXBean;)I",
    LessThanOrEqual(JAVA_8)
)]
pub fn get_num_gc_ext_attributes<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _gc = parameters.pop_reference()?;
    let _ = parameters.pop_reference(); // receiver `this`
    Ok(Some(Value::Int(0)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_java8_gc_info_builder_attrs() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let count = get_num_gc_ext_attributes(
            thread.clone(),
            Parameters::new(vec![Value::Object(None), Value::Object(None)]),
        )?
        .expect("count")
        .as_i32()?;
        assert_eq!(0, count);

        let filled = fill_gc_attribute_info(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Int(0),
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
            ]),
        )?;
        assert!(filled.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn test_get_last_gc_info_0_before_and_after_gc() -> Result<()> {
        use ristretto_classloader::Reference;
        use ristretto_types::{JavaObject, VM};

        let (vm, thread) = crate::test::java8_thread().await?;
        let null_info = get_last_gc_info_0(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Int(0),
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
            ]),
        )
        .await?;
        assert_eq!(Some(Value::Object(None)), null_info);

        let _ = vm.garbage_collector().collect_full();
        let gc_mgr = gc_info::make_gc_manager(&thread).await?;
        let pool_name = "Heap".to_object(&thread).await?;
        let str_arr_cls = thread.class("[Ljava/lang/String;").await?;
        let pool_names = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::try_from((str_arr_cls, vec![pool_name]))?,
        )
        .await?;
        let builder = thread
            .object(
                "sun/management/GcInfoBuilder",
                "Ljava/lang/management/GarbageCollectorMXBean;[Ljava/lang/String;",
                &[gc_mgr.clone(), pool_names],
            )
            .await?;
        let mu_arr_cls = thread.class("[Ljava/lang/management/MemoryUsage;").await?;
        let before = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::try_from((mu_arr_cls.clone(), vec![Value::Object(None)]))?,
        )
        .await?;
        let after_arr = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::try_from((mu_arr_cls, vec![Value::Object(None)]))?,
        )
        .await?;
        let obj_arr_cls = thread.class("[Ljava/lang/Object;").await?;
        let ext_vals = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::try_from((obj_arr_cls, Vec::<Value>::new()))?,
        )
        .await?;
        let ext_types =
            Value::try_new_object_async(vm.garbage_collector(), Reference::CharArray(Vec::new()))
                .await?;
        let after = get_last_gc_info_0(
            thread,
            Parameters::new(vec![
                builder,
                gc_mgr,
                Value::Int(0),
                ext_vals,
                ext_types,
                before,
                after_arr,
            ]),
        )
        .await?;
        assert!(after.is_some_and(|v| !v.is_null()));
        Ok(())
    }
}
