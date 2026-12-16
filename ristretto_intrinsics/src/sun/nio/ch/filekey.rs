use crate::java::io::filedescriptor::file_descriptor_from_java_object;
use crate::sun::nio::fs::managed_files;
use ristretto_classfile::JAVA_21;
use ristretto_classfile::JAVA_25;
use ristretto_classfile::VersionSpecification::Equal;
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::InternalError;
use ristretto_types::JavaError;
use ristretto_types::Thread;
#[cfg(target_os = "windows")]
use ristretto_types::VM;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

/// `sun.nio.ch.FileKey.init(Ljava/io/FileDescriptor;)V` (Java <= 21).
///
/// Instance method whose receiver is a `FileKey` object. Looks up file information for the
/// supplied `FileDescriptor` and stores the platform-specific identity fields on the receiver:
/// * Unix: `st_dev` and `st_ino`.
/// * Windows: `dwVolumeSerialNumber`, `nFileIndexHigh`, and `nFileIndexLow`.
#[intrinsic_method(
    "sun/nio/ch/FileKey.init(Ljava/io/FileDescriptor;)V",
    LessThanOrEqual(JAVA_21)
)]
pub async fn init_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let fd_value = parameters.pop()?;
    let this = parameters.pop_reference()?;

    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    if this.is_none() || fd_value.is_null() {
        return Err(JavaError::UnsupportedOperationException(
            "File keys are not available on WebAssembly".to_string(),
        )
        .into());
    }

    let Some(this) = this else {
        return Err(InternalError("FileKey.init: this is null".to_string()));
    };
    let vm = thread.vm()?;
    let fd = file_descriptor_from_java_object(&vm, &fd_value)?;

    #[cfg(not(target_os = "windows"))]
    let identity = file_key(&*vm, fd).await?;

    #[cfg(target_os = "windows")]
    let identity = {
        if let Some((serial, _n_links, index)) =
            crate::sun::nio::fs::windowsnativedispatcher::file_identity(&*vm, fd).await
        {
            #[expect(clippy::cast_possible_wrap)]
            let high = (index >> 32) as i64;
            #[expect(clippy::cast_possible_wrap)]
            let low = (index & 0xFFFF_FFFF) as i64;
            (i64::from(serial), high, low)
        } else if vm.file_handles().get(&fd).await.is_none()
            && managed_files::stdio::StdioStream::from_fd(fd).is_some()
        {
            (0i64, 0i64, fd)
        } else {
            return Err(JavaError::IoException(
                "FileKey.init: file identity unavailable".to_string(),
            )
            .into());
        }
    };

    let this_value = Value::Object(Some(this));
    let mut object = this_value.as_object_mut()?;

    #[cfg(not(target_os = "windows"))]
    {
        let (dev, ino) = identity;
        object.set_value("st_dev", Value::Long(dev))?;
        object.set_value("st_ino", Value::Long(ino))?;
    }

    #[cfg(target_os = "windows")]
    {
        let (serial, high, low) = identity;
        object.set_value("dwVolumeSerialNumber", Value::Long(serial))?;
        object.set_value("nFileIndexHigh", Value::Long(high))?;
        object.set_value("nFileIndexLow", Value::Long(low))?;
    }

    Ok(None)
}

#[cfg(not(target_os = "windows"))]
async fn file_key<V: ristretto_types::VM>(vm: &V, fd: i64) -> Result<(i64, i64)> {
    // Streams without a host inode still need a stable key so tryLock reaches lock0.
    match managed_files::metadata(vm, fd).await {
        #[cfg(target_family = "unix")]
        Ok(metadata) => {
            use std::os::unix::fs::MetadataExt;
            Ok((metadata.dev().cast_signed(), metadata.ino().cast_signed()))
        }
        #[cfg(target_family = "wasm")]
        Ok(_) => Err(JavaError::UnsupportedOperationException(
            "File keys are not available on WebAssembly".to_string(),
        )
        .into()),
        Err(error)
            if error.kind() == std::io::ErrorKind::Unsupported
                && managed_files::stdio::StdioStream::from_fd(fd).is_some() =>
        {
            Ok((0, fd))
        }
        #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
        Err(_) => Err(JavaError::UnsupportedOperationException(
            "File keys are not available on WebAssembly".to_string(),
        )
        .into()),
        #[cfg(not(all(target_family = "wasm", not(target_os = "wasi"))))]
        Err(error) => Err(JavaError::IoException(format!("FileKey.init: {error}")).into()),
    }
}

/// `sun.nio.ch.FileKey.init(Ljava/io/FileDescriptor;[J)V` (Unix, Java 25+).
///
/// Static method that fills the supplied `long[]` with `[st_dev, st_ino]` taken from the metadata
/// of the file referenced by the supplied `FileDescriptor`.
#[cfg(not(target_os = "windows"))]
#[intrinsic_method("sun/nio/ch/FileKey.init(Ljava/io/FileDescriptor;[J)V", Equal(JAVA_25))]
pub async fn init_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Some(finfo) = parameters.pop_reference()? else {
        return Err(InternalError("FileKey.init: finfo is null".to_string()));
    };
    let fd = parameters.pop()?;
    let vm = thread.vm()?;
    let fd = file_descriptor_from_java_object(&vm, &fd)?;
    let (dev, ino) = file_key(&*vm, fd).await?;

    let mut guard = finfo.as_reference_mut()?;
    let ristretto_classloader::FlatReferenceMut::LongArray(values) = &mut guard else {
        return Err(InternalError(
            "FileKey.init: finfo is not a long array".to_string(),
        ));
    };
    let [device, inode, ..] = values else {
        return Err(InternalError("FileKey.init: finfo length < 2".to_string()));
    };
    *device = dev;
    *inode = ino;

    Ok(None)
}

/// `sun.nio.ch.FileKey.init(Ljava/io/FileDescriptor;[I)V` (Windows, Java 25+).
///
/// Static method that fills the supplied `int[]` with the volume serial number and file index
/// (high/low halves) taken from the metadata of the file referenced by the supplied
/// `FileDescriptor`.
#[cfg(target_os = "windows")]
#[intrinsic_method("sun/nio/ch/FileKey.init(Ljava/io/FileDescriptor;[I)V", Equal(JAVA_25))]
pub async fn init_2<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Some(finfo) = parameters.pop_reference()? else {
        return Err(InternalError("FileKey.init: finfo is null".to_string()));
    };
    let fd = parameters.pop()?;
    let vm = thread.vm()?;
    let fd = file_descriptor_from_java_object(&vm, &fd)?;
    let (serial, index) = if let Some((serial, _n_links, index)) =
        crate::sun::nio::fs::windowsnativedispatcher::file_identity(&*vm, fd).await
    {
        (serial, index)
    } else if vm.file_handles().get(&fd).await.is_none()
        && managed_files::stdio::StdioStream::from_fd(fd).is_some()
    {
        (0u32, fd.cast_unsigned())
    } else {
        return Err(
            JavaError::IoException("FileKey.init: file identity unavailable".to_string()).into(),
        );
    };

    let mut guard = finfo.as_reference_mut()?;
    let ristretto_classloader::FlatReferenceMut::IntArray(values) = &mut guard else {
        return Err(InternalError(
            "FileKey.init: finfo is not an int array".to_string(),
        ));
    };
    let [serial_value, index_high, index_low, ..] = values else {
        return Err(InternalError("FileKey.init: finfo length < 3".to_string()));
    };
    #[expect(clippy::cast_possible_wrap)]
    {
        *serial_value = serial as i32;
        *index_high = (index >> 32) as i32;
        *index_low = (index & 0xFFFF_FFFF) as i32;
    }

    Ok(None)
}

/// `sun.nio.ch.FileKey.initIDs()V`.
///
/// In `OpenJDK` this caches `jfieldID` references; we have nothing to do.
#[intrinsic_method("sun/nio/ch/FileKey.initIDs()V", LessThanOrEqual(JAVA_21))]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[cfg(test)]
#[cfg(not(target_family = "wasm"))]
mod tests {
    use super::*;
    #[cfg(target_family = "unix")]
    use ristretto_classloader::FlatReference;
    use ristretto_classloader::{Object, Reference};
    use ristretto_types::VM;
    use ristretto_types::handles::{FileHandle, FileModeFlags};
    use std::io::Write;
    use tempfile::NamedTempFile;

    /// Helper: create a `FileDescriptor` Java object whose `fd` field is set.
    async fn create_file_descriptor(thread: &Arc<ristretto_vm::Thread>, fd: i32) -> Result<Value> {
        let vm = thread.vm()?;
        let class = thread.class("java/io/FileDescriptor").await?;
        let mut object = Object::new(class)?;
        object.set_value("fd", Value::Int(fd))?;
        // On Windows the resolver may also read `handle`; default to -1 so `fd` wins.
        let _ = object.set_value("handle", Value::Long(-1));
        Ok(Value::new_object(
            vm.garbage_collector(),
            Reference::Object(object),
        ))
    }

    /// Helper: open a temp file and register it under a managed fd.
    async fn open_test_file() -> (
        Arc<ristretto_vm::VM>,
        Arc<ristretto_vm::Thread>,
        NamedTempFile,
        i64,
    ) {
        let (vm, thread) = crate::test::java25_thread().await.expect("thread");
        let mut tmp = NamedTempFile::new().expect("tmp");
        tmp.write_all(b"filekey-test").expect("write");
        tmp.flush().expect("flush");
        let path = tmp.path().to_path_buf();
        let std_file = std::fs::OpenOptions::new()
            .read(true)
            .open(&path)
            .expect("open");
        let tokio_file = tokio::fs::File::from_std(std_file);
        let handle: FileHandle = (tokio_file, FileModeFlags::READ_ONLY).into();
        let fd = i64::from(vm.next_nio_fd());
        vm.file_handles().insert(fd, handle).await.expect("insert");
        (vm, thread, tmp, fd)
    }

    #[tokio::test]
    async fn test_init_0_null_this() {
        let (_vm, thread) = crate::test::java21_thread().await.expect("thread");
        let result = init_0(
            thread,
            Parameters::new(vec![Value::Object(None), Value::Object(None)]),
        )
        .await;
        assert_eq!(
            "Internal error: FileKey.init: this is null",
            result.unwrap_err().to_string()
        );
    }

    #[tokio::test]
    async fn test_init_0_invalid_fd() -> Result<()> {
        let (vm, thread) = crate::test::java21_thread().await?;
        let class = thread.class("java/io/FileDescriptor").await?;
        let object = Object::new(class)?;
        let this = Value::new_object(vm.garbage_collector(), Reference::Object(object));
        let fd = create_file_descriptor(&thread, 9_999_999).await?;
        let result = init_0(thread, Parameters::new(vec![this, fd])).await;
        let message = result.unwrap_err().to_string();
        assert!(
            message.contains("FileKey.init"),
            "unexpected error: {message}"
        );
        Ok(())
    }

    #[cfg(target_family = "unix")]
    #[tokio::test]
    async fn test_init_1_null_finfo() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = init_1(
            thread,
            Parameters::new(vec![Value::Object(None), Value::Object(None)]),
        )
        .await;
        assert_eq!(
            "Internal error: FileKey.init: finfo is null",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_family = "unix")]
    #[tokio::test]
    async fn test_init_1_wrong_array_type() -> Result<()> {
        let (vm, thread) = crate::test::java25_thread().await?;
        let finfo = Value::new_object(vm.garbage_collector(), Reference::from(vec![0i32; 2]));
        let fd = create_file_descriptor(&thread, -1).await?;
        let result = init_1(thread, Parameters::new(vec![fd, finfo])).await;
        let message = result.unwrap_err().to_string();
        assert!(
            message.contains("FileKey.init"),
            "unexpected error: {message}"
        );
        Ok(())
    }

    #[cfg(target_family = "unix")]
    #[tokio::test]
    async fn test_init_1_short_array() -> Result<()> {
        let (vm, thread, _tmp, fd_num) = open_test_file().await;
        let finfo = Value::new_object(vm.garbage_collector(), Reference::from(vec![0i64; 1]));
        let fd = create_file_descriptor(&thread, i32::try_from(fd_num)?).await?;
        let result = init_1(thread, Parameters::new(vec![fd, finfo])).await;
        assert_eq!(
            "Internal error: FileKey.init: finfo length < 2",
            result.unwrap_err().to_string()
        );
        Ok(())
    }

    #[cfg(target_family = "unix")]
    #[tokio::test]
    async fn test_init_1_success() -> Result<()> {
        let (vm, thread, _tmp, fd_num) = open_test_file().await;
        let finfo = Value::new_object(vm.garbage_collector(), Reference::from(vec![0i64; 2]));
        let fd = create_file_descriptor(&thread, i32::try_from(fd_num)?).await?;
        let result = init_1(thread, Parameters::new(vec![fd, finfo.clone()])).await?;
        assert_eq!(None, result);
        let guard = finfo.as_reference()?;
        let FlatReference::LongArray(values) = &*guard else {
            panic!("expected long array");
        };
        // st_ino should be non-zero for a real file on a real filesystem.
        assert!(
            matches!(values.get(1), Some(st_ino) if *st_ino != 0),
            "expected non-zero st_ino, got {values:?}"
        );
        Ok(())
    }

    #[cfg(target_family = "unix")]
    #[tokio::test]
    async fn test_init_redirected_stdio_synthetic_key() -> Result<()> {
        let (vm, thread, _stdio) = crate::test::version_thread_with_stdio(
            ristretto_classloader::JAVA_25_VERSION,
            Vec::new(),
        )
        .await?;
        let finfo = Value::new_object(vm.garbage_collector(), Reference::from(vec![-1i64; 2]));
        let fd = create_file_descriptor(&thread, 1).await?;
        let result = init_1(thread, Parameters::new(vec![fd, finfo.clone()])).await?;
        assert_eq!(None, result);
        let guard = finfo.as_reference()?;
        let FlatReference::LongArray(values) = &*guard else {
            panic!("expected long array");
        };
        assert_eq!(values, &[0i64, 1i64]);
        Ok(())
    }

    #[tokio::test]
    async fn test_init_ids() -> Result<()> {
        let (_vm, thread) = crate::test::java21_thread().await?;
        let result = init_ids(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_init_2_null_finfo() {
        let (_vm, thread) = crate::test::java25_thread().await.expect("thread");
        let result = init_2(
            thread,
            Parameters::new(vec![Value::Object(None), Value::Object(None)]),
        )
        .await;
        assert_eq!(
            "Internal error: FileKey.init: finfo is null",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_init_2_wrong_array_type() -> Result<()> {
        let (vm, thread) = crate::test::java25_thread().await?;
        let finfo = Value::new_object(vm.garbage_collector(), Reference::from(vec![0i64; 3]));
        let fd = create_file_descriptor(&thread, -1).await?;
        let result = init_2(thread, Parameters::new(vec![fd, finfo])).await;
        let message = result.unwrap_err().to_string();
        assert!(
            message.contains("FileKey.init"),
            "unexpected error: {message}"
        );
        Ok(())
    }
}

#[cfg(test)]
#[cfg(target_family = "wasm")]
mod wasm_tests {
    use super::*;

    #[cfg(not(target_os = "wasi"))]
    #[tokio::test]
    async fn test_init_0_unsupported() {
        let (_vm, thread) = crate::test::java21_thread().await.expect("thread");
        let result = init_0(
            thread,
            Parameters::new(vec![Value::Object(None), Value::Object(None)]),
        )
        .await;
        assert_eq!(
            "File keys are not available on WebAssembly",
            result.unwrap_err().to_string()
        );
    }

    #[tokio::test]
    async fn test_stdio_file_keys() -> Result<()> {
        let (vm, _thread, _) = crate::test::version_thread_with_stdio(
            ristretto_classloader::JAVA_17_VERSION,
            Vec::new(),
        )
        .await?;
        for fd in 0..=2 {
            assert_eq!(file_key(&*vm, fd).await?, (0, fd));
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_init_ids() {
        let (_vm, thread) = crate::test::java21_thread().await.expect("thread");
        let result = init_ids(thread, Parameters::default()).expect("ok");
        assert_eq!(result, None);
    }
}
