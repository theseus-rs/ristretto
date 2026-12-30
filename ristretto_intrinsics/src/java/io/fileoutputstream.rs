use crate::bounds;
use crate::java::io::filedescriptor;
#[cfg(not(all(target_family = "wasm", not(target_os = "wasi"))))]
use crate::java::io::filedescriptor::raw_file_descriptor;
use crate::java::io::filedescriptor::{fd_from_stream_borrowed, file_descriptor_from_java_object};
use crate::sun::nio::fs::managed_files;
use ristretto_classfile::JAVA_8;
#[cfg(not(all(target_family = "wasm", not(target_os = "wasi"))))]
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::{Any, LessThanOrEqual};
use ristretto_classloader::{BorrowedReturn, BorrowedValue, Value};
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
#[cfg(not(all(target_family = "wasm", not(target_os = "wasi"))))]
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

#[intrinsic_method("java/io/FileOutputStream.close0()V", LessThanOrEqual(JAVA_8))]
pub async fn close_0<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    filedescriptor::close_0(thread, parameters).await
}

#[intrinsic_method("java/io/FileOutputStream.initIDs()V", Any)]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method("java/io/FileOutputStream.open0(Ljava/lang/String;Z)V", Any)]
#[expect(clippy::too_many_lines)]
pub async fn open_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let append = parameters.pop_bool()?;
    let path = parameters.pop()?;
    let path = path.as_string()?;
    let file_output_stream = parameters.pop()?;
    let file_descriptor = {
        let file_output_stream = file_output_stream.as_object_ref()?;
        file_output_stream.value("fd")?
    };

    if path.is_empty() {
        return Err(FileNotFoundException("File path is empty".to_string()).into());
    }

    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    {
        let _ = thread;
        let _ = append;
        let _ = file_descriptor;
        Err(RuntimeException(
            "java.io.FileOutputStream.open0(Ljava/lang/String;Z)V is not supported on WebAssembly"
                .to_string(),
        )
        .into())
    }

    #[cfg(not(all(target_family = "wasm", not(target_os = "wasi"))))]
    {
        let file_result;
        let resolved_path = resolve_path(&thread, &path)?;
        let vm_check = thread.vm()?;
        crate::sandbox::check_file_write(vm_check.as_ref(), &resolved_path)?;

        #[cfg(target_os = "wasi")]
        {
            file_result = if append {
                OpenOptions::new()
                    .create(true)
                    .read(false)
                    .append(true)
                    .open(&resolved_path)
            } else {
                OpenOptions::new()
                    .create(true)
                    .read(false)
                    .write(true)
                    .truncate(true)
                    .open(&resolved_path)
            };
        }

        #[cfg(not(target_family = "wasm"))]
        {
            file_result = if append {
                OpenOptions::new()
                    .create(true)
                    .read(false)
                    .write(true)
                    .append(true)
                    .open(&resolved_path)
                    .await
            } else {
                OpenOptions::new()
                    .create(true)
                    .read(false)
                    .write(true)
                    .truncate(true)
                    .open(&resolved_path)
                    .await
            };
        }

        match file_result {
            Ok(file) => {
                #[cfg(unix)]
                let file = filedescriptor::reserve_stdio(file)?;
                let fd = raw_file_descriptor(&file)?;
                let vm = thread.vm()?;
                let file_handles = vm.file_handles();
                let file_handle: FileHandle = (file, append).into();
                file_handles.insert(fd, file_handle).await?;

                {
                    let mut file_descriptor = file_descriptor.as_object_mut()?;
                    filedescriptor::set_file_descriptor(vm.as_ref(), &mut file_descriptor, fd)?;
                    if vm.java_class_file_version() >= &JAVA_11 {
                        file_descriptor.set_value("append", Value::from(append))?;
                    }
                }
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
                        ErrorKind::AlreadyExists if !append => {
                            IoException(["File exists and cannot be overwritten: ", &path].concat())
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

const SYNC_WRITE_STACK_BUF: usize = 8192;

/// Zero-allocation synchronous fast path for `FileOutputStream.write(IZ)V` on regular files.
///
/// # Errors
/// Returns an `IoException` if the underlying write syscall fails.
pub fn write_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    let [
        BorrowedValue::Object(Some(stream)),
        BorrowedValue::Int(byte_i32),
        BorrowedValue::Int(_append),
    ] = args
    else {
        return Ok(None);
    };
    let Some(fd) = fd_from_stream_borrowed(*stream) else {
        return Ok(None);
    };
    let vm = thread.vm()?;
    let byte = [byte_i32.to_le_bytes()[0]];
    let Some(res) = managed_files::try_write_all_sync(&*vm, fd, &byte) else {
        return Ok(None);
    };
    res.map_err(|error| IoException(error.to_string()))?;
    Ok(Some(BorrowedReturn::Void))
}

#[intrinsic_method("java/io/FileOutputStream.write(IZ)V", Any, fast_sync = write_fast)]
pub async fn write<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _append = parameters.pop_bool()?;
    let byte = [parameters.pop_int()?.to_le_bytes()[0]];
    let file_output_stream = parameters.pop()?;
    let file_descriptor = {
        let file_output_stream = file_output_stream.as_object_ref()?;
        file_output_stream.value("fd")?
    };
    let vm = thread.vm()?;
    let fd = file_descriptor_from_java_object(&vm, &file_descriptor)?;
    managed_files::write_all(&*vm, fd, &byte)
        .await
        .map_err(|error| IoException(error.to_string()))?;
    Ok(None)
}

/// Zero-allocation synchronous fast path for `FileOutputStream.writeBytes([BIIZ)V` on regular files.
///
/// # Errors
/// Returns an `IoException` if the underlying write syscall fails.
pub fn write_bytes_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    let [
        BorrowedValue::Object(Some(stream)),
        BorrowedValue::Object(Some(bytes)),
        BorrowedValue::Int(raw_offset),
        BorrowedValue::Int(raw_length),
        BorrowedValue::Int(_append),
    ] = args
    else {
        return Ok(None);
    };
    let Some(byte_len) = bytes.byte_array_len_fast() else {
        return Ok(None);
    };
    let Ok((offset, length)) = bounds::check_slice_bounds(*raw_offset, *raw_length, byte_len)
    else {
        return Ok(None);
    };
    if length > SYNC_WRITE_STACK_BUF {
        return Ok(None);
    }
    let Some(fd) = fd_from_stream_borrowed(*stream) else {
        return Ok(None);
    };
    if fd < 0 {
        return Ok(None);
    }
    if length == 0 {
        return Ok(Some(BorrowedReturn::Void));
    }
    let mut stack_buf = [0u8; SYNC_WRITE_STACK_BUF];
    let Some(slice) = stack_buf.get_mut(..length) else {
        return Ok(None);
    };
    if bytes.read_byte_array_slice(offset, slice).is_none() {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let Some(res) = managed_files::try_write_all_sync(&*vm, fd, slice) else {
        return Ok(None);
    };
    res.map_err(|error| IoException(error.to_string()))?;
    Ok(Some(BorrowedReturn::Void))
}

#[intrinsic_method(
    "java/io/FileOutputStream.writeBytes([BIIZ)V",
    Any,
    fast_sync = write_bytes_fast
)]
pub async fn write_bytes<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _append = parameters.pop_bool()?;
    let raw_length = parameters.pop_int()?;
    let raw_offset = parameters.pop_int()?;
    let bytes = parameters.pop()?;
    if bytes.is_null() {
        return Err(NullPointerException(None).into());
    }
    let bytes = {
        let bytes = bytes.as_byte_vec_ref()?;
        let bytes: &[u8] = transmute_ref!(&*bytes);
        bytes.to_vec()
    };
    let file_output_stream = parameters.pop()?;
    let (offset, length) = bounds::check_slice_bounds(raw_offset, raw_length, bytes.len())?;
    let file_descriptor = {
        let file_output_stream = file_output_stream.as_object_ref()?;
        file_output_stream.value("fd")?
    };
    let vm = thread.vm()?;
    let fd = file_descriptor_from_java_object(&vm, &file_descriptor)?;
    if length == 0 {
        return Ok(None);
    }
    let end = offset
        .checked_add(length)
        .ok_or_else(|| IoException("Write source range overflow".to_string()))?;

    let source = bounds::range(&bytes, offset..end, "FileOutputStream.write")?;
    managed_files::write_all(&*vm, fd, source)
        .await
        .map_err(|error| IoException(error.to_string()))?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classloader::Reference;

    #[tokio::test]
    async fn test_init_ids() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = init_ids(thread, Parameters::default())?;
        assert_eq!(None, result);
        Ok(())
    }

    #[tokio::test]
    async fn test_write_bytes_stdio_redirected() -> Result<()> {
        use ristretto_classloader::Object;

        let (vm, thread, (stdout_buf, stderr_buf)) = crate::test::version_thread_with_stdio(
            ristretto_classloader::JAVA_25_VERSION,
            Vec::new(),
        )
        .await?;

        let make_fos = |fd: i32| {
            let vm = vm.clone();
            let thread = thread.clone();
            async move {
                let fd_class = thread.class("java/io/FileDescriptor").await?;
                let mut fd_obj = Object::new(fd_class)?;
                fd_obj.set_value("fd", Value::Int(fd))?;
                fd_obj.set_value("handle", Value::Long(i64::from(fd)))?;
                let fd_val = Value::new_object(vm.garbage_collector(), Reference::Object(fd_obj));

                let fos_class = thread.class("java/io/FileOutputStream").await?;
                let mut fos_obj = Object::new(fos_class)?;
                fos_obj.set_value("fd", fd_val)?;
                Ok::<Value, ristretto_types::Error>(Value::new_object(
                    vm.garbage_collector(),
                    Reference::Object(fos_obj),
                ))
            }
        };

        let out_fos = make_fos(1).await?;
        let out_bytes = Value::new_object(
            vm.garbage_collector(),
            Reference::from(vec![b'o'.cast_signed(), b'k'.cast_signed()]),
        );
        write_bytes(
            thread.clone(),
            Parameters::new(vec![
                out_fos,
                out_bytes,
                Value::Int(0),
                Value::Int(2),
                Value::from(false),
            ]),
        )
        .await?;
        assert_eq!(*stdout_buf.lock().await, b"ok");

        let err_fos = make_fos(2).await?;
        let err_bytes = Value::new_object(
            vm.garbage_collector(),
            Reference::from(vec![b'e'.cast_signed(), b'r'.cast_signed()]),
        );
        write_bytes(
            thread.clone(),
            Parameters::new(vec![
                err_fos,
                err_bytes,
                Value::Int(0),
                Value::Int(2),
                Value::from(false),
            ]),
        )
        .await?;
        assert_eq!(*stderr_buf.lock().await, b"er");

        let in_fos = make_fos(0).await?;
        let in_bytes = Value::new_object(
            vm.garbage_collector(),
            Reference::from(vec![b'x'.cast_signed()]),
        );
        let result = write_bytes(
            thread,
            Parameters::new(vec![
                in_fos,
                in_bytes,
                Value::Int(0),
                Value::Int(1),
                Value::from(false),
            ]),
        )
        .await;
        crate::test::assert_stdio_io_exception("write stdin", result);

        Ok(())
    }
}
