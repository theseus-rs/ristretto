use crate::bounds;
use crate::java::io::filedescriptor::file_descriptor_from_java_object;
#[cfg(not(all(target_family = "wasm", not(target_os = "wasi"))))]
use crate::java::io::filedescriptor::raw_file_descriptor;
use crate::java::io::{filedescriptor, randomaccessfile};
use crate::sun::nio::fs::managed_files;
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
use std::path::PathBuf;
use std::sync::Arc;
#[cfg(not(target_family = "wasm"))]
use tokio::fs::OpenOptions;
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
    let fd = file_descriptor_from_java_object(&vm, &file_descriptor)?;
    let available_bytes = managed_files::available(&*vm, fd)
        .await
        .map_err(|error| IoException(error.to_string()))?;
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
    let fd = file_descriptor_from_java_object(&vm, &file_descriptor)?;
    // Windows OpenJDK's handleIsRegularFile selects the native seek path
    // even for NUL. VM-provided streams still need the read-based fallback.
    #[cfg(windows)]
    if let Some(stream) = managed_files::StdioStream::from_fd(fd)
        && !stream.is_redirected(&*vm)
    {
        return Ok(Some(Value::from(true)));
    }
    let is_regular_file = managed_files::is_regular_file(&*vm, fd).await;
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
                #[cfg(unix)]
                let file = filedescriptor::reserve_stdio(file)?;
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
                        ErrorKind::IsADirectory => {
                            FileNotFoundException([&path, " (Is a directory)"].concat())
                        }
                        ErrorKind::PermissionDenied => {
                            AccessControlException(["Access denied: ", &path].concat())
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
    if length == 0 {
        return Ok(Some(Value::Int(0)));
    }
    let mut buffer = vec![0u8; length];
    let bytes_read = {
        #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
        if vm.file_handles().get(&fd).await.is_some() {
            0
        } else {
            managed_files::read(&*vm, fd, &mut buffer)
                .await
                .map_err(|error| IoException(error.to_string()))?
        }

        #[cfg(not(all(target_family = "wasm", not(target_os = "wasi"))))]
        {
            managed_files::read(&*vm, fd, &mut buffer)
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

    let skipped_bytes = managed_files::skip(&*vm, fd, skip_bytes)
        .await
        .map_err(|error| IoException(error.to_string()))?;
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
    async fn test_concurrent_skip_counts_only_own_bytes() -> Result<()> {
        let (vm, thread) = crate::test::java17_thread().await?;
        let file = tokio::fs::File::from_std(tempfile::tempfile()?);
        let fd = 4100;
        vm.file_handles()
            .insert(fd, FileHandle::from((file, false)))
            .await?;
        let skip = |amount| {
            skip_0(
                thread.clone(),
                Parameters::new(vec![Value::Long(fd), Value::Long(amount)]),
            )
        };
        let results = tokio::join!(skip(1), skip(1), skip(1));
        for result in <[_; 3]>::from(results) {
            assert_eq!(result?, Some(Value::Long(1)));
        }
        assert_eq!(
            managed_files::seek(&*vm, fd, std::io::SeekFrom::Current(0)).await?,
            3
        );
        assert_eq!(skip(-2).await?, Some(Value::Long(-2)));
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

    #[cfg(not(target_family = "wasm"))]
    async fn create_fis_for_fd(
        vm: &Arc<ristretto_vm::VM>,
        thread: &Arc<ristretto_vm::Thread>,
        fd: i32,
    ) -> Result<(Value, Value)> {
        let fd_class = thread.class("java/io/FileDescriptor").await?;
        let mut descriptor = Object::new(fd_class)?;
        descriptor.set_value("fd", Value::Int(fd))?;
        if cfg!(target_os = "windows")
            || vm.java_class_file_version() >= &ristretto_classfile::JAVA_11
        {
            descriptor.set_value("handle", Value::Long(i64::from(fd)))?;
        }
        let descriptor = Value::new_object(vm.garbage_collector(), Reference::Object(descriptor));

        let fis_class = thread.class("java/io/FileInputStream").await?;
        let mut fis = Object::new(fis_class)?;
        fis.set_value("fd", descriptor.clone())?;
        let fis = Value::new_object(vm.garbage_collector(), Reference::Object(fis));
        Ok((fis, descriptor))
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn test_stdio_is_regular_file_available_length_position_skip() -> Result<()> {
        let (vm, thread, _stdio) = crate::test::version_thread_with_stdio(
            ristretto_classloader::JAVA_25_VERSION,
            b"abcdef".to_vec(),
        )
        .await?;
        let (fis, descriptor) = create_fis_for_fd(&vm, &thread, 0).await?;

        // Redirected stdin is not a regular file.
        let is_regular = is_regular_file_0(
            thread.clone(),
            Parameters::new(vec![fis.clone(), descriptor.clone()]),
        )
        .await?;
        assert_eq!(Some(Value::from(false)), is_regular);

        // Available bytes for redirected stdin/stdout/stderr is 0.
        for fd in [0, 1, 2] {
            let (stream, _) = create_fis_for_fd(&vm, &thread, fd).await?;
            let avail = available_0(thread.clone(), Parameters::new(vec![stream])).await?;
            assert_eq!(Some(Value::Int(0)), avail);
        }

        // length0 on Unix returns 0 for redirected stdin; on Windows fails with non-disk error.
        let length_res = length_0(thread.clone(), Parameters::new(vec![fis.clone()])).await;
        #[cfg(not(target_os = "windows"))]
        assert_eq!(Some(Value::Long(0)), length_res?);
        #[cfg(target_os = "windows")]
        crate::test::assert_stdio_io_exception("length0", length_res);

        crate::test::assert_stdio_io_exception(
            "position0",
            position_0(thread.clone(), Parameters::new(vec![fis.clone()])).await,
        );
        crate::test::assert_stdio_io_exception(
            "skip0",
            skip_0(thread.clone(), Parameters::new(vec![fis, Value::Long(3)])).await,
        );

        let (stdout_fis, _) = create_fis_for_fd(&vm, &thread, 1).await?;
        let buf = Value::new_object(vm.garbage_collector(), Reference::from(vec![0i8; 4]));
        crate::test::assert_stdio_io_exception(
            "read stdout",
            read_bytes(
                thread,
                Parameters::new(vec![stdout_fis, buf, Value::Int(0), Value::Int(4)]),
            )
            .await,
        );

        Ok(())
    }
}
