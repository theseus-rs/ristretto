use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

/// `MappedByteBuffer.force0(FileDescriptor fd, long address, long length)` (Java <= 11).
///
/// Flushes any changes made to the mapped region back to the underlying file. For ranges that
/// are not part of a writable mapping or are not registered, this is a no-op (matching the
/// best-effort semantics required by the JVM specification; the OS may also no-op msync if
/// the page is clean or if the file does not require sync).
#[intrinsic_method(
    "java/nio/MappedByteBuffer.force0(Ljava/io/FileDescriptor;JJ)V",
    LessThanOrEqual(JAVA_11)
)]
pub async fn force_0<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    // On Unix the JDK can pass an empty FileDescriptor for a mapping. Its registered
    // region identifies the backing file for both versions of this native method.
    super::mappedmemoryutils::force_0(thread, parameters).await
}

/// `MappedByteBuffer.isLoaded0(long address, long length, int pageCount)` (Java <= 11).
///
/// Returns whether the entire region is resident in physical memory (`mincore` on Unix, `false`
/// on Windows, `true` on WebAssembly).
#[intrinsic_method("java/nio/MappedByteBuffer.isLoaded0(JJI)Z", LessThanOrEqual(JAVA_11))]
pub fn is_loaded_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _page_count = parameters.pop_int()?;
    let length = parameters.pop_long()?;
    let address = parameters.pop_long()?;
    let loaded = super::mappedmemoryutils::is_loaded_range(&thread, address, length)?;
    Ok(Some(Value::Int(i32::from(loaded))))
}

/// `MappedByteBuffer.load0(long address, long length)` (Java <= 11).
///
/// Advises the OS that the mapped region will be accessed soon.
#[intrinsic_method("java/nio/MappedByteBuffer.load0(JJ)V", LessThanOrEqual(JAVA_11))]
pub fn load_0<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    super::mappedmemoryutils::load_0(thread, parameters)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(not(target_family = "wasm"))]
    use crate::java::nio::mapped_regions::{MapMode, MappedRegion, MappedRegions};
    #[cfg(not(target_family = "wasm"))]
    use ristretto_types::VM;
    #[cfg(not(target_family = "wasm"))]
    use ristretto_types::handles::FileHandle;

    #[tokio::test]
    async fn test_force_0_no_region() -> Result<()> {
        let (_vm, thread) = crate::test::java11_thread().await?;
        let mut params = Parameters::default();
        params.push(Value::Object(None)); // this
        params.push(Value::Object(None)); // fd
        params.push_long(0xdead_beef);
        params.push_long(16);
        let result = force_0(thread, params).await?;
        assert!(result.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn test_force_0_zero_length() -> Result<()> {
        let (_vm, thread) = crate::test::java11_thread().await?;
        let mut params = Parameters::default();
        params.push(Value::Object(None));
        params.push(Value::Object(None));
        params.push_long(0);
        params.push_long(0);
        let result = force_0(thread, params).await?;
        assert!(result.is_none());
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn test_force_0_clamps_to_mapped_region() -> Result<()> {
        let (vm, thread) = crate::test::java11_thread().await?;
        let temp_file = tempfile::NamedTempFile::new()?;
        std::fs::write(temp_file.path(), b"000000")?;
        let file = tokio::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(temp_file.path())
            .await?;
        let fd = 4201;
        vm.file_handles()
            .insert(i64::from(fd), FileHandle::from((file, false)))
            .await?;

        let address = vm
            .native_memory()
            .allocate(6)
            .expect("native memory allocation");
        vm.native_memory().write_bytes(address, b"abcdef");
        let regions = vm.resource_manager().get_or_init(MappedRegions::new)?;
        regions
            .register(
                &*vm,
                address,
                MappedRegion {
                    channel_fd: Some(i64::from(fd)),
                    position: 0,
                    length: 6,
                    mode: MapMode::ReadWrite,
                    file_key: None,
                    path: None,
                },
            )
            .await?;

        let parameters = Parameters::new(vec![
            Value::Object(None),
            Value::Object(None),
            Value::Long(address - 2),
            Value::Long(10),
        ]);
        assert_eq!(None, force_0(thread, parameters).await?);
        assert_eq!(b"abcdef", std::fs::read(temp_file.path())?.as_slice());
        Ok(())
    }

    #[tokio::test]
    async fn test_is_loaded_0() -> Result<()> {
        let (_vm, thread) = crate::test::java11_thread().await?;
        let mut params = Parameters::default();
        params.push_long(0);
        params.push_long(16);
        params.push_int(1);
        let result = is_loaded_0(thread, params)?;
        #[cfg(target_family = "wasm")]
        let expected = 1;
        #[cfg(not(target_family = "wasm"))]
        let expected = 0;
        assert_eq!(result, Some(Value::Int(expected)));
        Ok(())
    }

    #[tokio::test]
    async fn test_load_0() -> Result<()> {
        let (_vm, thread) = crate::test::java11_thread().await?;
        let mut params = Parameters::default();
        params.push_long(0);
        params.push_long(16);
        let result = load_0(thread, params)?;
        assert!(result.is_none());
        Ok(())
    }
}
