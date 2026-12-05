use crate::management::flags;
use ristretto_classfile::JAVA_8;
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

const FLAG_CLASS: &str = "sun/management/Flag";

#[intrinsic_method(
    "sun/management/Flag.getAllFlagNames()[Ljava/lang/String;",
    LessThanOrEqual(JAVA_8)
)]
pub async fn get_all_flag_names<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    flags::get_all_flag_names(&thread).await
}

#[intrinsic_method(
    "sun/management/Flag.getFlags([Ljava/lang/String;[Lsun/management/Flag;I)I",
    LessThanOrEqual(JAVA_8)
)]
pub async fn get_flags<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    flags::get_flags(&thread, parameters, FLAG_CLASS).await
}

#[intrinsic_method("sun/management/Flag.getInternalFlagCount()I", LessThanOrEqual(JAVA_8))]
pub fn get_internal_flag_count<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    flags::get_internal_flag_count(&thread)
}

#[intrinsic_method("sun/management/Flag.initialize()V", LessThanOrEqual(JAVA_8))]
pub fn initialize<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method(
    "sun/management/Flag.setBooleanValue(Ljava/lang/String;Z)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn set_boolean_value<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    flags::set_boolean_value(&thread, parameters)
}

#[intrinsic_method(
    "sun/management/Flag.setDoubleValue(Ljava/lang/String;D)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn set_double_value<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    flags::set_double_value(&thread, parameters)
}

#[intrinsic_method(
    "sun/management/Flag.setLongValue(Ljava/lang/String;J)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn set_long_value<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    flags::set_long_value(&thread, parameters)
}

#[intrinsic_method(
    "sun/management/Flag.setStringValue(Ljava/lang/String;Ljava/lang/String;)V",
    LessThanOrEqual(JAVA_8)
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
    use ristretto_classloader::Reference;
    use ristretto_types::{JavaObject, VM};

    #[tokio::test]
    async fn test_java8_flags() -> Result<()> {
        let (vm, thread) = crate::test::java8_thread().await?;
        assert!(initialize(thread.clone(), Parameters::default())?.is_none());
        let count = get_internal_flag_count(thread.clone(), Parameters::default())?
            .expect("count")
            .as_i32()?;
        assert!(count > 0);
        let _names = get_all_flag_names(thread.clone(), Parameters::default())
            .await?
            .expect("names");
        let flag_arr_cls = thread.class("[Lsun/management/Flag;").await?;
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

        let opt_name = "PrintGC".to_object(&thread).await?;
        assert!(
            set_boolean_value(
                thread.clone(),
                Parameters::new(vec![opt_name, Value::from(true)]),
            )?
            .is_none()
        );
        assert!(vm.garbage_collector().verbose());
        let path_name = "HeapDumpPath".to_object(&thread).await?;
        let path_val = "out.hprof".to_object(&thread).await?;
        assert!(
            set_string_value(thread.clone(), Parameters::new(vec![path_name, path_val]))?.is_none()
        );
        let bad = "NoSuchFlag".to_object(&thread).await?;
        assert!(
            set_long_value(
                thread.clone(),
                Parameters::new(vec![bad.clone(), Value::Long(0)])
            )
            .is_err()
        );
        assert!(set_double_value(thread, Parameters::new(vec![bad, Value::Double(0.0)])).is_err());
        Ok(())
    }
}
