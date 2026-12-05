use crate::management::flags;
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

const FLAG_CLASS: &str = "com/sun/management/internal/Flag";

#[intrinsic_method(
    "com/sun/management/internal/Flag.getAllFlagNames()[Ljava/lang/String;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_all_flag_names<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    flags::get_all_flag_names(&thread).await
}

#[intrinsic_method(
    "com/sun/management/internal/Flag.getFlags([Ljava/lang/String;[Lcom/sun/management/internal/Flag;I)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_flags<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    flags::get_flags(&thread, parameters, FLAG_CLASS).await
}

#[intrinsic_method(
    "com/sun/management/internal/Flag.getInternalFlagCount()I",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn get_internal_flag_count<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    flags::get_internal_flag_count(&thread)
}

#[intrinsic_method(
    "com/sun/management/internal/Flag.initialize()V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn initialize<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method(
    "com/sun/management/internal/Flag.setBooleanValue(Ljava/lang/String;Z)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn set_boolean_value<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    flags::set_boolean_value(&thread, parameters)
}

#[intrinsic_method(
    "com/sun/management/internal/Flag.setDoubleValue(Ljava/lang/String;D)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn set_double_value<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    flags::set_double_value(&thread, parameters)
}

#[intrinsic_method(
    "com/sun/management/internal/Flag.setLongValue(Ljava/lang/String;J)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn set_long_value<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    flags::set_long_value(&thread, parameters)
}

#[intrinsic_method(
    "com/sun/management/internal/Flag.setStringValue(Ljava/lang/String;Ljava/lang/String;)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn set_string_value<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    flags::set_string_value(&thread, parameters)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classloader::{FlatReference, Reference};
    use ristretto_types::{JavaObject, VM};

    #[tokio::test]
    async fn test_flag_enumeration_and_setters() -> Result<()> {
        let (vm, _thread) = crate::test::thread().await?;
        let thread = vm
            .thread_handles()
            .get(&1)
            .await
            .expect("main")
            .thread
            .clone();
        assert!(initialize(thread.clone(), Parameters::default())?.is_none());

        let count = get_internal_flag_count(thread.clone(), Parameters::default())?
            .expect("count")
            .as_i32()?;
        assert!(count > 0);

        let names_val = get_all_flag_names(thread.clone(), Parameters::default())
            .await?
            .expect("names");
        let names_ref = names_val.as_reference()?;
        let FlatReference::Array(names_arr) = &*names_ref else {
            panic!("expected String[]");
        };
        assert_eq!(usize::try_from(count)?, names_arr.len());

        let flag_arr_cls = thread.class("[Lcom/sun/management/internal/Flag;").await?;
        let flag_arr = Value::new_object(
            vm.garbage_collector(),
            Reference::try_from((
                flag_arr_cls,
                vec![Value::Object(None); usize::try_from(count)?],
            ))?,
        );
        let found = get_flags(
            thread.clone(),
            Parameters::new(vec![Value::Object(None), flag_arr, Value::Int(count)]),
        )
        .await?
        .expect("found")
        .as_i32()?;
        assert_eq!(count, found);

        let opt_name = "HeapDumpOnOutOfMemoryError".to_object(&thread).await?;
        assert!(
            set_boolean_value(
                thread.clone(),
                Parameters::new(vec![opt_name, Value::from(true)]),
            )?
            .is_none()
        );
        let path_name = "HeapDumpPath".to_object(&thread).await?;
        let path_val = "/tmp/dump.hprof".to_object(&thread).await?;
        assert!(
            set_string_value(thread.clone(), Parameters::new(vec![path_name, path_val]))?.is_none()
        );

        let unknown = "NonExistentOption".to_object(&thread).await?;
        assert!(
            set_long_value(
                thread.clone(),
                Parameters::new(vec![unknown.clone(), Value::Long(1)])
            )
            .is_err()
        );
        assert!(
            set_double_value(thread, Parameters::new(vec![unknown, Value::Double(1.0)])).is_err()
        );
        Ok(())
    }
}
