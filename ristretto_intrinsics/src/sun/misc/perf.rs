use crate::management::perf;
use ristretto_classfile::JAVA_8;
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method(
    "sun/misc/Perf.attach(Ljava/lang/String;II)Ljava/nio/ByteBuffer;",
    LessThanOrEqual(JAVA_8)
)]
pub async fn attach<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    perf::attach(&thread, parameters).await
}

#[intrinsic_method(
    "sun/misc/Perf.createByteArray(Ljava/lang/String;II[BI)Ljava/nio/ByteBuffer;",
    LessThanOrEqual(JAVA_8)
)]
pub async fn create_byte_array<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    perf::create_byte_array(&thread, parameters).await
}

#[intrinsic_method(
    "sun/misc/Perf.createLong(Ljava/lang/String;IIJ)Ljava/nio/ByteBuffer;",
    LessThanOrEqual(JAVA_8)
)]
pub async fn create_long<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    perf::create_long(&thread, parameters).await
}

#[intrinsic_method(
    "sun/misc/Perf.detach(Ljava/nio/ByteBuffer;)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn detach<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _buffer = parameters.pop()?;
    let _this = parameters.pop()?;
    Ok(None)
}

#[intrinsic_method("sun/misc/Perf.highResCounter()J", LessThanOrEqual(JAVA_8))]
pub fn high_res_counter<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(perf::high_res_counter()))
}

#[intrinsic_method("sun/misc/Perf.highResFrequency()J", LessThanOrEqual(JAVA_8))]
pub fn high_res_frequency<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(perf::high_res_frequency()))
}

#[intrinsic_method("sun/misc/Perf.registerNatives()V", LessThanOrEqual(JAVA_8))]
pub fn register_natives<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classloader::Reference;
    use ristretto_types::{JavaObject, VM};

    #[tokio::test]
    async fn test_java8_perf() -> Result<()> {
        let (vm, thread) = crate::test::java8_thread().await?;
        let attached = attach(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Int(0),
                Value::Int(0),
            ]),
        )
        .await?
        .expect("ByteBuffer");
        assert!(attached.as_object_ref()?.value("capacity")?.as_i32()? >= 32);

        let name = "java8.bytes".to_object(&thread).await?;
        let arr = Value::new_object(vm.garbage_collector(), Reference::from(vec![1i8, 2]));
        let ba = create_byte_array(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                name,
                Value::Int(1),
                Value::Int(5),
                arr,
                Value::Int(8),
            ]),
        )
        .await?
        .expect("ByteBuffer");
        assert_eq!(8, ba.as_object_ref()?.value("capacity")?.as_i32()?);

        let long_name = "java8.long".to_object(&thread).await?;
        let lb = create_long(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                long_name,
                Value::Int(2),
                Value::Int(4),
                Value::Long(99),
            ]),
        )
        .await?
        .expect("ByteBuffer");
        assert_eq!(8, lb.as_object_ref()?.value("capacity")?.as_i32()?);

        assert_eq!(
            None,
            detach(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), Value::Object(None)]),
            )?
        );
        assert!(high_res_counter(thread.clone(), Parameters::default())?.is_some());
        assert_eq!(
            Some(Value::Long(1_000_000_000)),
            high_res_frequency(thread.clone(), Parameters::default())?
        );
        assert_eq!(None, register_natives(thread, Parameters::default())?);
        Ok(())
    }
}
