use crate::management::perf;
use ristretto_classfile::VersionSpecification::{Between, GreaterThan, GreaterThanOrEqual};
use ristretto_classfile::{JAVA_11, JAVA_17};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method(
    "jdk/internal/perf/Perf.attach(Ljava/lang/String;II)Ljava/nio/ByteBuffer;",
    Between(JAVA_11, JAVA_17)
)]
pub async fn attach<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    perf::attach(&thread, parameters).await
}

#[intrinsic_method(
    "jdk/internal/perf/Perf.attach0(I)Ljava/nio/ByteBuffer;",
    GreaterThan(JAVA_17)
)]
pub async fn attach_0<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    perf::attach_0(&thread, parameters).await
}

#[intrinsic_method(
    "jdk/internal/perf/Perf.createByteArray(Ljava/lang/String;II[BI)Ljava/nio/ByteBuffer;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn create_byte_array<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    perf::create_byte_array(&thread, parameters).await
}

#[intrinsic_method(
    "jdk/internal/perf/Perf.createLong(Ljava/lang/String;IIJ)Ljava/nio/ByteBuffer;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn create_long<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    perf::create_long(&thread, parameters).await
}

#[intrinsic_method(
    "jdk/internal/perf/Perf.detach(Ljava/nio/ByteBuffer;)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn detach<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method(
    "jdk/internal/perf/Perf.highResCounter()J",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn high_res_counter<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(perf::high_res_counter()))
}

#[intrinsic_method(
    "jdk/internal/perf/Perf.highResFrequency()J",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn high_res_frequency<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(perf::high_res_frequency()))
}

#[intrinsic_method(
    "jdk/internal/perf/Perf.registerNatives()V",
    GreaterThanOrEqual(JAVA_11)
)]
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
    async fn test_attach() -> Result<()> {
        let (_vm, thread) = crate::test::java17_thread().await?;
        let mut parameters = Parameters::default();
        parameters.push(Value::Object(None)); // this
        parameters.push(Value::Object(None)); // user
        parameters.push_int(0); // lvmid
        parameters.push_int(0); // mode
        let result = attach(thread, parameters).await?.expect("ByteBuffer");
        let cap = result.as_object_ref()?.value("capacity")?.as_i32()?;
        assert!(
            cap >= 32,
            "hsperfdata snapshot must have prologue + entries"
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_attach_0_and_hsperfdata_magic() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let mut parameters = Parameters::default();
        parameters.push(Value::Object(None)); // this
        parameters.push_int(0); // lvmid
        let buf = attach_0(thread, parameters).await?.expect("ByteBuffer");
        let backing = buf.as_object_ref()?.value("hb")?;
        let bytes = backing.as_byte_vec_ref()?;
        assert!(bytes.len() >= 32);
        // Magic 0xcafec0c0 big-endian, major version 2, minor version 0
        let header: Vec<u8> = bytes.iter().take(7).map(|b| b.cast_unsigned()).collect();
        assert_eq!(
            header.as_slice(),
            &[
                0xca,
                0xfe,
                0xc0,
                0xc0,
                header.get(4).copied().unwrap_or(0),
                2,
                0
            ]
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_create_byte_array_respects_max_length() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let vm = thread.vm()?;
        let collector = vm.garbage_collector();
        let name = "test.bytes".to_object(&thread).await?;
        let bytes: Vec<i8> = vec![1, 2, 3];
        let byte_array = Value::new_object(collector, Reference::from(bytes));
        let mut parameters = Parameters::default();
        parameters.push(Value::Object(None)); // this
        parameters.push(name);
        parameters.push_int(1); // Constant
        parameters.push_int(5); // String
        parameters.push(byte_array);
        parameters.push_int(10); // maxLength
        let buf = create_byte_array(thread, parameters).await?.expect("buf");
        assert_eq!(10, buf.as_object_ref()?.value("capacity")?.as_i32()?);
        Ok(())
    }

    #[tokio::test]
    async fn test_create_long_native_endian() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let name = "test.long".to_object(&thread).await?;
        let mut parameters = Parameters::default();
        parameters.push(Value::Object(None)); // this
        parameters.push(name);
        parameters.push_int(2); // Monotonic
        parameters.push_int(4); // Events
        parameters.push_long(0x0102_0304_0506_0708);
        let buf = create_long(thread, parameters).await?.expect("buf");
        let backing = buf.as_object_ref()?.value("hb")?;
        let raw: Vec<u8> = backing
            .as_byte_vec_ref()?
            .iter()
            .map(|b| b.cast_unsigned())
            .collect();
        assert_eq!(raw, 0x0102_0304_0506_0708i64.to_ne_bytes());
        Ok(())
    }

    #[tokio::test]
    async fn test_detach_and_counters() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(detach(thread.clone(), Parameters::default())?, None);
        assert_eq!(
            register_natives(thread.clone(), Parameters::default())?,
            None
        );
        assert_eq!(
            high_res_frequency(thread.clone(), Parameters::default())?,
            Some(Value::Long(1_000_000_000))
        );
        let c1 = high_res_counter(thread.clone(), Parameters::default())?
            .expect("long")
            .as_i64()?;
        let c2 = high_res_counter(thread, Parameters::default())?
            .expect("long")
            .as_i64()?;
        assert!(c2 >= c1);
        Ok(())
    }
}
