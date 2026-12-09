use crate::bounds;
use crate::java::io::filedescriptor::file_descriptor_from_java_object;
#[cfg(not(all(target_family = "wasm", not(target_os = "wasi"))))]
use crate::java::io::filedescriptor::raw_file_descriptor;
use crate::java::io::{filedescriptor, randomaccessfile};
use ristretto_classfile::VersionSpecification::{Any, GreaterThanOrEqual, LessThanOrEqual};
use ristretto_classfile::{JAVA_8, JAVA_17, JAVA_25};
use ristretto_classloader::{GcObject, Reference, Value};
use ristretto_macros::intrinsic_method;
#[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
use ristretto_types::JavaError::RuntimeException;
#[cfg(all(
    not(all(target_family = "wasm", not(target_os = "wasi"))),
    not(target_os = "windows")
))]
use ristretto_types::JavaError::{AccessControlException, IllegalArgumentException};
use ristretto_types::JavaError::{FileNotFoundException, IoException, NullPointerException};
use ristretto_types::Thread;
use ristretto_types::VM;
#[cfg(not(all(target_family = "wasm", not(target_os = "wasi"))))]
use ristretto_types::handles::FileHandle;
use ristretto_types::{Parameters, Result};
#[cfg(target_os = "wasi")]
use std::fs::OpenOptions;
#[cfg(all(
    not(all(target_family = "wasm", not(target_os = "wasi"))),
    not(target_os = "windows")
))]
use std::io::ErrorKind;
#[cfg(not(all(target_family = "wasm", not(target_os = "wasi"))))]
use std::io::SeekFrom;
#[cfg(target_os = "wasi")]
use std::io::{Read, Seek};
#[cfg(not(all(target_family = "wasm", not(target_os = "wasi"))))]
use std::path::PathBuf;
use std::sync::Arc;
#[cfg(not(target_family = "wasm"))]
use tokio::fs::OpenOptions;
#[cfg(not(target_family = "wasm"))]
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use zerocopy::transmute_ref;

#[cfg(target_os = "wasi")]
pub(crate) fn ensure_not_directory(file: &std::fs::File, path: &str) -> Result<()> {
    if file.metadata().is_ok_and(|metadata| metadata.is_dir()) {
        return Err(FileNotFoundException([path, " (Is a directory)"].concat()).into());
    }
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
pub(crate) async fn ensure_not_directory(file: &tokio::fs::File, path: &str) -> Result<()> {
    if file
        .metadata()
        .await
        .is_ok_and(|metadata| metadata.is_dir())
    {
        return Err(FileNotFoundException([path, " (Is a directory)"].concat()).into());
    }
    Ok(())
}

pub(crate) fn read_slice_bounds(
    bytes: Option<GcObject>,
    raw_offset: i32,
    raw_length: i32,
) -> Result<(GcObject, usize, usize)> {
    let Some(bytes_ref) = bytes else {
        return Err(NullPointerException(None).into());
    };
    let buffer_len = {
        let bytes_guard = bytes_ref.as_reference()?;
        let ristretto_classloader::FlatReference::ByteArray(bytes) = bytes_guard else {
            return Err(IoException("Cannot read bytes from reference".to_string()).into());
        };
        bytes.len()
    };
    let (offset, length) = bounds::check_slice_bounds(raw_offset, raw_length, buffer_len)?;
    Ok((bytes_ref, offset, length))
}

#[cfg(not(all(target_family = "wasm", not(target_os = "wasi"))))]
fn resolve_path<T: Thread + 'static>(thread: &Arc<T>, path: &str) -> Result<PathBuf> {
    let path_buf = PathBuf::from(path);
    if path_buf.is_absolute() {
        return Ok(path_buf);
    }
    let vm = thread.vm()?;
    if let Some(user_dir) = vm.system_properties().get("user.dir") {
        Ok(PathBuf::from(user_dir).join(path_buf))
    } else {
        Ok(path_buf)
    }
}

#[cfg(unix)]
fn non_regular_available(file: &tokio::fs::File) -> Option<u64> {
    use std::os::fd::AsRawFd;

    let mut available: libc::c_int = 0;
    #[expect(unsafe_code)]
    // SAFETY: `file` owns the open file descriptor for the duration of the call,
    // and `available` is a valid writable `c_int` output parameter for `FIONREAD`.
    let result = unsafe { libc::ioctl(file.as_raw_fd(), libc::FIONREAD, &raw mut available) };
    (result >= 0).then(|| u64::try_from(available).unwrap_or(0))
}

#[cfg(not(target_family = "wasm"))]
async fn file_available(file: &mut tokio::fs::File) -> u64 {
    if let Ok(metadata) = file.metadata().await
        && metadata.is_file()
    {
        return match file.stream_position().await {
            Ok(current_position) => metadata.len().saturating_sub(current_position),
            Err(_) => 0,
        };
    }

    #[cfg(unix)]
    if let Some(bytes) = non_regular_available(file) {
        return bytes;
    }

    let Ok(current_position) = file.stream_position().await else {
        return 0;
    };
    let Ok(end_position) = file.seek(SeekFrom::End(0)).await else {
        return 0;
    };
    let remaining = end_position.saturating_sub(current_position);
    let _ = file.seek(SeekFrom::Start(current_position)).await;
    remaining
}

#[intrinsic_method("java/io/FileInputStream.available0()I", Any)]
pub async fn available_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let file_input_stream = parameters.pop()?;
    let file_descriptor = {
        let file_input_stream = file_input_stream.as_object_ref()?;
        file_input_stream.value("fd")?
    };
    let vm = thread.vm()?;
    let file_handles = vm.file_handles();
    let fd = file_descriptor_from_java_object(&vm, &file_descriptor)?;
    if fd == 0 && file_handles.get(&fd).await.is_none() {
        return Ok(Some(Value::Int(0)));
    }
    let mut file_handle = file_handles
        .get_mut(&fd)
        .await
        .ok_or_else(|| IoException(format!("File handle not found: {fd}")))?;
    let file = &mut file_handle.file;
    let available_bytes: u64;

    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    {
        let _ = file;
        available_bytes = 0;
    }

    #[cfg(target_os = "wasi")]
    {
        available_bytes = match (file.stream_position(), file.metadata()) {
            (Ok(current_position), Ok(metadata)) if metadata.is_file() => {
                metadata.len().saturating_sub(current_position)
            }
            (Ok(current_position), _) => match file.seek(SeekFrom::End(0)) {
                Ok(end_position) => {
                    let remaining = end_position.saturating_sub(current_position);
                    let _ = file.seek(SeekFrom::Start(current_position));
                    remaining
                }
                Err(_) => 0,
            },
            _ => 0,
        };
    }

    #[cfg(not(target_family = "wasm"))]
    {
        available_bytes = file_available(file).await;
    }

    let available_bytes = i32::try_from(available_bytes).unwrap_or(i32::MAX);
    Ok(Some(Value::Int(available_bytes)))
}

#[intrinsic_method("java/io/FileInputStream.close0()V", LessThanOrEqual(JAVA_8))]
pub async fn close_0<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    filedescriptor::close_0(thread, parameters).await
}

#[intrinsic_method("java/io/FileInputStream.initIDs()V", Any)]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method(
    "java/io/FileInputStream.isRegularFile0(Ljava/io/FileDescriptor;)Z",
    GreaterThanOrEqual(JAVA_25)
)]
pub async fn is_regular_file_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let file_descriptor_or_stream = parameters.pop()?;
    let file_descriptor = match file_descriptor_or_stream {
        value @ Value::Object(_) => {
            let object = value.as_object_ref()?;
            if object.class().name() == "java/io/FileDescriptor" {
                value.clone()
            } else {
                object.value("fd")?
            }
        }
        value => value,
    };
    let vm = thread.vm()?;
    let file_handles = vm.file_handles();
    let fd = file_descriptor_from_java_object(&vm, &file_descriptor)?;
    let file_handle = file_handles
        .get(&fd)
        .await
        .ok_or_else(|| IoException(format!("File handle not found: {fd}")))?;
    let file = &file_handle.file;
    let is_regular_file: bool;

    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    {
        let _ = file;
        is_regular_file = false;
    }

    #[cfg(target_os = "wasi")]
    {
        let metadata = file.metadata()?;
        is_regular_file = metadata.is_file();
    }

    #[cfg(not(target_family = "wasm"))]
    {
        let metadata = file.metadata().await?;
        is_regular_file = metadata.is_file();
    }

    Ok(Some(Value::from(is_regular_file)))
}

#[intrinsic_method("java/io/FileInputStream.length0()J", GreaterThanOrEqual(JAVA_17))]
pub async fn length_0<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    randomaccessfile::length_0(thread, parameters).await
}

#[intrinsic_method("java/io/FileInputStream.open0(Ljava/lang/String;)V", Any)]
pub async fn open_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let path = parameters.pop()?;
    let path = path.as_string()?;
    let file_input_stream = parameters.pop()?;
    let file_descriptor = {
        let file_input_stream = file_input_stream.as_object_ref()?;
        file_input_stream.value("fd")?
    };

    if path.is_empty() {
        return Err(FileNotFoundException("File path is empty".to_string()).into());
    }

    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    {
        let _ = thread;
        let _ = file_descriptor;
        Err(RuntimeException(
            "java.io.FileInputStream.open0(Ljava/lang/String;)V is not supported on WebAssembly"
                .to_string(),
        )
        .into())
    }

    #[cfg(not(all(target_family = "wasm", not(target_os = "wasi"))))]
    {
        let file_result;
        let resolved_path = resolve_path(&thread, &path)?;

        #[cfg(target_os = "wasi")]
        {
            file_result = OpenOptions::new()
                .create(false)
                .read(true)
                .write(false)
                .open(&resolved_path);
        }

        #[cfg(not(target_family = "wasm"))]
        {
            file_result = OpenOptions::new()
                .create(false)
                .read(true)
                .write(false)
                .open(&resolved_path)
                .await;
        }

        match file_result {
            Ok(file) => {
                #[cfg(target_os = "wasi")]
                ensure_not_directory(&file, &path)?;
                #[cfg(not(target_family = "wasm"))]
                ensure_not_directory(&file, &path).await?;
                let fd = raw_file_descriptor(&file)?;
                let vm = thread.vm()?;
                let file_handles = vm.file_handles();
                let file_handle: FileHandle = (file, false).into();
                file_handles.insert(fd, file_handle).await?;

                let mut file_descriptor = file_descriptor.as_object_mut()?;
                filedescriptor::set_file_descriptor(vm.as_ref(), &mut file_descriptor, fd)?;
                Ok(None)
            }
            Err(error) => {
                #[cfg(not(target_os = "windows"))]
                {
                    let error = match error.kind() {
                        ErrorKind::NotFound => {
                            FileNotFoundException([&path, " (No such file or directory)"].concat())
                        }
                        ErrorKind::PermissionDenied => {
                            AccessControlException(["Access denied: ", &path].concat())
                        }
                        ErrorKind::IsADirectory => {
                            FileNotFoundException([&path, " (Is a directory)"].concat())
                        }
                        ErrorKind::InvalidInput => {
                            IllegalArgumentException(["Invalid file path: ", &path].concat())
                        }
                        ErrorKind::InvalidFilename => {
                            IoException(["Invalid filename: ", &path].concat())
                        }
                        _ => IoException(format!("IO error opening file '{path}': {error}")),
                    };
                    Err(error.into())
                }
                #[cfg(target_os = "windows")]
                {
                    Err(FileNotFoundException(
                        [
                            &path,
                            " (",
                            &crate::java::io::filesystem::open_error_message(&error),
                            ")",
                        ]
                        .concat(),
                    )
                    .into())
                }
            }
        }
    }
}

#[intrinsic_method("java/io/FileInputStream.position0()J", GreaterThanOrEqual(JAVA_17))]
pub async fn position_0<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    randomaccessfile::get_file_pointer(thread, parameters).await
}

#[intrinsic_method("java/io/FileInputStream.read0()I", Any)]
pub async fn read_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let file_input_stream = parameters.pop()?;
    let bytes = Value::try_new_object_async(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0i8; 1]),
    )
    .await?;
    let mut parameters = Parameters::default();
    parameters.push(file_input_stream);
    parameters.push(bytes.clone());
    parameters.push_int(0); // offset
    parameters.push_int(1); // length

    let mut result = if let Some(Value::Int(read_result)) = read_bytes(thread, parameters).await? {
        read_result
    } else {
        -1 // Default to -1 if no byte is read
    };
    if result > 0 {
        let bytes = bytes.as_byte_vec_ref()?;
        let byte = bytes.first().copied().unwrap_or_default();
        #[expect(clippy::cast_sign_loss)]
        let byte = byte as u8;
        result = i32::from(byte);
    }

    Ok(Some(Value::Int(result)))
}

#[intrinsic_method("java/io/FileInputStream.readBytes([BII)I", Any)]
pub async fn read_bytes<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let raw_length = parameters.pop_int()?;
    let raw_offset = parameters.pop_int()?;
    let bytes = parameters.pop_reference()?;
    let file_input_stream = parameters.pop()?;
    let (bytes_ref, offset, length) = read_slice_bounds(bytes, raw_offset, raw_length)?;
    let file_descriptor = {
        let file_input_stream = file_input_stream.as_object_ref()?;
        file_input_stream.value("fd")?
    };
    let vm = thread.vm()?;
    let fd = file_descriptor_from_java_object(&vm, &file_descriptor)?;
    let mut buffer = vec![0u8; length];

    let bytes_read = if fd == 0 {
        let stdin_lock = vm.stdin();

        #[cfg(not(target_family = "wasm"))]
        {
            let (data, n) = tokio::task::spawn_blocking(move || {
                let mut stdin = stdin_lock.blocking_lock();
                let mut buf = vec![0u8; length];
                let buf_slice =
                    bounds::range_mut(&mut buf, 0..length, "FileInputStream.read stdin")?;
                let n = stdin
                    .read(buf_slice)
                    .map_err(|error| IoException(error.to_string()))?;
                Ok::<_, ristretto_types::Error>((buf, n))
            })
            .await
            .map_err(|error| IoException(error.to_string()))??;
            let target = bounds::range_to_mut(&mut buffer, ..n, "FileInputStream.read buffer")?;
            let source = bounds::range_to(&data, ..n, "FileInputStream.read source")?;
            target.copy_from_slice(source);
            n
        }

        #[cfg(target_family = "wasm")]
        {
            let mut stdin = stdin_lock.lock().await;
            let buffer_slice =
                bounds::range_mut(&mut buffer, 0..length, "FileInputStream.read stdin")?;
            stdin
                .read(buffer_slice)
                .map_err(|error| IoException(error.to_string()))?
        }
    } else {
        let file_handles = vm.file_handles();
        let mut file_handle = file_handles
            .get_mut(&fd)
            .await
            .ok_or_else(|| IoException(format!("File handle not found: {fd}")))?;
        let file = &mut file_handle.file;

        #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
        {
            let _ = file;
            0
        }

        #[cfg(target_os = "wasi")]
        {
            let buffer_slice =
                bounds::range_mut(&mut buffer, 0..length, "FileInputStream.read file")?;
            file.read(buffer_slice)
                .map_err(|error| IoException(error.to_string()))?
        }

        #[cfg(not(target_family = "wasm"))]
        {
            let buffer_slice =
                bounds::range_mut(&mut buffer, 0..length, "FileInputStream.read file")?;
            file.read(buffer_slice)
                .await
                .map_err(|error| IoException(error.to_string()))?
        }
    };

    let mut bytes_guard = bytes_ref.as_reference_mut()?;
    let ristretto_classloader::FlatReferenceMut::ByteArray(ref mut bytes) = bytes_guard else {
        return Err(IoException("Cannot read bytes from reference".to_string()).into());
    };

    let bytes_read = if bytes_read == 0 && length > 0 {
        -1
    } else {
        let buffer: &[i8] = transmute_ref!(buffer.as_slice());
        if bytes_read > 0 {
            let end = offset
                .checked_add(bytes_read)
                .ok_or_else(|| IoException("Read destination range overflow".to_string()))?;
            let target = bounds::range_mut(bytes, offset..end, "FileInputStream.read destination")?;
            let source = bounds::range_to(buffer, ..bytes_read, "FileInputStream.read source")?;
            target.copy_from_slice(source);
        }
        i32::try_from(bytes_read)?
    };
    Ok(Some(Value::Int(bytes_read)))
}

#[intrinsic_method("java/io/FileInputStream.skip0(J)J", Any)]
pub async fn skip_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let skip_bytes = parameters.pop_long()?;
    let vm = thread.vm()?;
    let file_handles = vm.file_handles();
    let stream_or_descriptor = parameters.pop()?;
    let fd = match stream_or_descriptor {
        Value::Int(fd) => i64::from(fd),
        Value::Long(fd) => fd,
        value @ Value::Object(_) => {
            let file_descriptor_or_fd = {
                let object = value.as_object_ref()?;
                object.value("fd").unwrap_or_else(|_| value.clone())
            };
            match file_descriptor_or_fd {
                Value::Int(fd) => i64::from(fd),
                Value::Long(fd) => fd,
                file_descriptor => file_descriptor_from_java_object(&vm, &file_descriptor)?,
            }
        }
        value => {
            return Err(
                IoException(format!("Invalid FileInputStream.skip0 receiver: {value}")).into(),
            );
        }
    };
    let mut file_handle = file_handles
        .get_mut(&fd)
        .await
        .ok_or_else(|| IoException(format!("File handle not found: {fd}")))?;
    let file = &mut file_handle.file;
    let original_position: u64;
    let current_position: u64;

    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    {
        let _ = skip_bytes;
        let _ = file;
        original_position = 0;
        current_position = 0;
    }

    #[cfg(target_os = "wasi")]
    {
        original_position = file
            .stream_position()
            .map_err(|error| IoException(error.to_string()))?;
        current_position = file
            .seek(SeekFrom::Current(skip_bytes))
            .map_err(|error| IoException(error.to_string()))?;
    }

    #[cfg(not(target_family = "wasm"))]
    {
        original_position = file
            .stream_position()
            .await
            .map_err(|error| IoException(error.to_string()))?;
        current_position = file
            .seek(SeekFrom::Current(skip_bytes))
            .await
            .map_err(|error| IoException(error.to_string()))?;
    }

    let original_position = i64::try_from(original_position)?;
    let current_position = i64::try_from(current_position)?;
    let skipped_bytes = current_position - original_position;
    Ok(Some(Value::Long(skipped_bytes)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(not(target_family = "wasm"))]
    use ristretto_classloader::{Object, Reference};
    #[cfg(not(target_family = "wasm"))]
    use ristretto_types::VM;
    #[cfg(not(target_family = "wasm"))]
    use ristretto_types::handles::FileHandle;

    #[tokio::test]
    async fn test_init_ids() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = init_ids(thread, Parameters::default())?;
        assert_eq!(None, result);
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn test_skip_0_receiver_forms() -> Result<()> {
        let (vm, thread) = crate::test::java17_thread().await?;
        let temp_file = tempfile::NamedTempFile::new()?;
        std::fs::write(temp_file.path(), b"abcdef")?;

        for fd in [4101, 4102, 4103] {
            let file = OpenOptions::new().read(true).open(temp_file.path()).await?;
            vm.file_handles()
                .insert(i64::from(fd), FileHandle::from((file, false)))
                .await?;
        }

        let mut parameters = Parameters::new(vec![Value::Int(4101), Value::Long(2)]);
        assert_eq!(
            Some(Value::Long(2)),
            skip_0(thread.clone(), std::mem::take(&mut parameters)).await?
        );

        let parameters = Parameters::new(vec![Value::Long(4102), Value::Long(3)]);
        assert_eq!(
            Some(Value::Long(3)),
            skip_0(thread.clone(), parameters).await?
        );

        let class = thread.class("java/io/FileDescriptor").await?;
        let mut descriptor = Object::new(class)?;
        descriptor.set_value("fd", Value::Int(4103))?;
        let descriptor = Value::new_object(vm.garbage_collector(), Reference::Object(descriptor));
        let parameters = Parameters::new(vec![descriptor, Value::Long(4)]);
        assert_eq!(
            Some(Value::Long(4)),
            skip_0(thread.clone(), parameters).await?
        );

        let parameters = Parameters::new(vec![Value::Float(1.0), Value::Long(1)]);
        assert!(skip_0(thread, parameters).await.is_err());
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_available_0_pipe_reports_buffered_bytes() -> Result<()> {
        use std::io::Write;
        use std::os::fd::OwnedFd;

        let (vm, thread) = crate::test::java17_thread().await?;
        let (reader, mut writer) = std::io::pipe()?;
        writer.write_all(b"hello pipe\n")?;
        drop(writer);

        let reader_fd: OwnedFd = reader.into();
        let std_file = std::fs::File::from(reader_fd);
        let tokio_file = tokio::fs::File::from_std(std_file);
        let fd = 4201;
        vm.file_handles()
            .insert(i64::from(fd), FileHandle::from((tokio_file, false)))
            .await?;

        let fd_class = thread.class("java/io/FileDescriptor").await?;
        let mut descriptor = Object::new(fd_class)?;
        descriptor.set_value("fd", Value::Int(fd))?;
        let descriptor = Value::new_object(vm.garbage_collector(), Reference::Object(descriptor));

        let fis_class = thread.class("java/io/FileInputStream").await?;
        let mut fis = Object::new(fis_class)?;
        fis.set_value("fd", descriptor)?;
        let fis = Value::new_object(vm.garbage_collector(), Reference::Object(fis));

        let available = available_0(thread, Parameters::new(vec![fis])).await?;
        assert_eq!(Some(Value::Int(11)), available);
        Ok(())
    }
}
