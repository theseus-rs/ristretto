use crate::management::gc_info;
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

const BUILDER_SIG: &str = "Lcom/sun/management/internal/GcInfoBuilder;";

#[intrinsic_method(
    "com/sun/management/internal/GcInfoBuilder.fillGcAttributeInfo(Ljava/lang/management/GarbageCollectorMXBean;I[Ljava/lang/String;[C[Ljava/lang/String;)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn fill_gc_attribute_info<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _descriptions = parameters.pop_reference()?;
    let _types = parameters.pop_reference()?;
    let _attribute_names = parameters.pop_reference()?;
    let _num_attributes = parameters.pop_int()?;
    let _gc = parameters.pop_reference()?;
    let _ = parameters.pop_reference(); // receiver `this`
    Ok(None)
}

#[intrinsic_method(
    "com/sun/management/internal/GcInfoBuilder.getLastGcInfo0(Ljava/lang/management/GarbageCollectorMXBean;I[Ljava/lang/Object;[C[Ljava/lang/management/MemoryUsage;[Ljava/lang/management/MemoryUsage;)Lcom/sun/management/GcInfo;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_last_gc_info_0<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    gc_info::get_last_gc_info_0(&thread, parameters, BUILDER_SIG).await
}

#[intrinsic_method(
    "com/sun/management/internal/GcInfoBuilder.getNumGcExtAttributes(Ljava/lang/management/GarbageCollectorMXBean;)I",
    GreaterThanOrEqual(JAVA_11)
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
    async fn test_gc_info_builder_attrs() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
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
}
