use crate::bounds;
#[cfg(not(all(target_family = "wasm", not(target_os = "wasi"))))]
use crate::java::io::filedescriptor::raw_file_descriptor;
use crate::java::io::filedescriptor::{fd_from_stream_borrowed, file_descriptor_from_java_object};
use crate::java::io::{filedescriptor, fileinputstream};
use crate::sun::nio::fs::managed_files;
use ristretto_classfile::JAVA_21;
use ristretto_classfile::VersionSpecification::{Any, GreaterThanOrEqual, LessThanOrEqual};
use ristretto_classfile::{JAVA_8, JAVA_17};
use ristretto_classloader::{BorrowedReturn, BorrowedValue, Value};
use ristretto_macros::intrinsic_method;
#[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
use ristretto_types::JavaError::RuntimeException;
use ristretto_types::JavaError::{FileNotFoundException, IoException, NullPointerException};
use ristretto_types::Thread;
use ristretto_types::VM;
#[cfg(not(all(target_family = "wasm", not(target_os = "wasi"))))]
use ristretto_types::handles::FileHandle;
use ristretto_types::handles::FileModeFlags;
use ristretto_types::{Parameters, Result};
#[cfg(target_os = "wasi")]
use std::fs::OpenOptions;
use std::io::SeekFrom;
#[cfg(target_os = "wasi")]
use std::io::{Read, Seek, Write};
#[cfg(not(all(target_family = "wasm", not(target_os = "wasi"))))]
use std::path::PathBuf;
use std::sync::Arc;
#[cfg(not(target_family = "wasm"))]
use tokio::fs::OpenOptions;
#[cfg(not(target_family = "wasm"))]
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use zerocopy::transmute_ref;

#[cfg(target_os = "windows")]
const RANDOM_ACCESS_SHARE_MODE: u32 = 0x0000_0003;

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

#[intrinsic_method("java/io/RandomAccessFile.close0()V", LessThanOrEqual(JAVA_8))]
pub async fn close_0<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    filedescriptor::close_0(thread, parameters).await
}

#[intrinsic_method("java/io/RandomAccessFile.getFilePointer()J", Any)]
pub async fn get_file_pointer<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let random_access_file = parameters.pop()?;
    let file_descriptor = {
        let random_access_file = random_access_file.as_object_ref()?;
        random_access_file.value("fd")?
    };
    let vm = thread.vm()?;
    let fd = file_descriptor_from_java_object(&vm, &file_descriptor)?;
    if fd < 0 {
        return Err(IoException("Stream Closed".to_string()).into());
    }

    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    if vm.file_handles().get(&fd).await.is_some() {
        return Ok(Some(Value::Long(0)));
    }

    let position = managed_files::seek(&*vm, fd, SeekFrom::Current(0))
        .await
        .map_err(|error| IoException(error.to_string()))?;

    let position = i64::try_from(position)?;
    Ok(Some(Value::Long(position)))
}

#[intrinsic_method("java/io/RandomAccessFile.initIDs()V", Any)]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method("java/io/RandomAccessFile.length()J", LessThanOrEqual(JAVA_17))]
pub async fn length<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    length_0(thread, parameters).await
}

#[intrinsic_method("java/io/RandomAccessFile.length0()J", GreaterThanOrEqual(JAVA_21))]
pub async fn length_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let random_access_file = parameters.pop()?;
    let file_descriptor = {
        let random_access_file = random_access_file.as_object_ref()?;
        random_access_file.value("fd")?
    };
    let vm = thread.vm()?;
    let fd = file_descriptor_from_java_object(&vm, &file_descriptor)?;
    if fd < 0 {
        return Err(IoException("Stream Closed".to_string()).into());
    }
    let length = managed_files::size(&*vm, fd)
        .await
        .map_err(|error| IoException(error.to_string()))?;
    let length = i64::try_from(length)?;
    Ok(Some(Value::Long(length)))
}

#[cfg(target_os = "wasi")]
fn open_file_for_mode(
    resolved_path: &std::path::Path,
    mode: FileModeFlags,
) -> std::io::Result<std::fs::File> {
    match mode {
        FileModeFlags::READ_ONLY => OpenOptions::new()
            .read(true)
            .write(false)
            .create(false)
            .open(resolved_path),
        _ => OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(resolved_path),
    }
}

#[cfg(not(target_family = "wasm"))]
async fn open_file_for_mode(
    resolved_path: &std::path::Path,
    mode: FileModeFlags,
) -> std::io::Result<tokio::fs::File> {
    let mut options = OpenOptions::new();
    match mode {
        FileModeFlags::READ_ONLY => {
            options.read(true).write(false).create(false);
        }
        _ => {
            options.create(true).truncate(false).read(true).write(true);
        }
    }
    #[cfg(target_os = "windows")]
    {
        // RandomAccessFile shares reads and writes, but deliberately denies deletion.
        // FILE_SHARE_READ | FILE_SHARE_WRITE
        options.share_mode(RANDOM_ACCESS_SHARE_MODE);
    }
    options.open(resolved_path).await
}

#[intrinsic_method("java/io/RandomAccessFile.open0(Ljava/lang/String;I)V", Any)]
pub async fn open_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let mode = u16::try_from(parameters.pop_int()?)?;
    let mode = FileModeFlags::from_bits_truncate(mode);
    let path = parameters.pop()?.as_string()?;
    let random_access_file = parameters.pop()?;
    let file_descriptor = {
        let random_access_file = random_access_file.as_object_ref()?;
        random_access_file.value("fd")?
    };

    if path.is_empty() {
        return Err(FileNotFoundException("File path is empty".to_string()).into());
    }

    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    {
        let _ = thread;
        let _ = mode;
        let _ = file_descriptor;
        Err(RuntimeException(
            "java.io.RandomAccessFile.open0(Ljava/lang/String;I)V is not supported on WebAssembly"
                .to_string(),
        )
        .into())
    }

    #[cfg(not(all(target_family = "wasm", not(target_os = "wasi"))))]
    {
        let resolved_path = resolve_path(&thread, &path)?;
        let vm_check = thread.vm()?;
        if mode == FileModeFlags::READ_ONLY {
            crate::sandbox::check_file_read(vm_check.as_ref(), &resolved_path)?;
        } else {
            crate::sandbox::check_file_write(vm_check.as_ref(), &resolved_path)?;
        }
        #[cfg(target_os = "wasi")]
        let file_result = open_file_for_mode(&resolved_path, mode);
        #[cfg(not(target_family = "wasm"))]
        let file_result = open_file_for_mode(&resolved_path, mode).await;

        match file_result {
            Ok(file) => {
                #[cfg(target_os = "wasi")]
                fileinputstream::ensure_not_directory(&file, &path)?;
                #[cfg(not(target_family = "wasm"))]
                fileinputstream::ensure_not_directory(&file, &path).await?;
                #[cfg(unix)]
                let file = filedescriptor::reserve_stdio(file)?;
                let fd = raw_file_descriptor(&file)?;
                let vm = thread.vm()?;
                let file_handles = vm.file_handles();
                let file_handle: FileHandle = (file, mode).into();
                file_handles.insert(fd, file_handle).await?;

                {
                    let mut file_descriptor = file_descriptor.as_object_mut()?;
                    filedescriptor::set_file_descriptor(vm.as_ref(), &mut file_descriptor, fd)?;
                }
                {
                    let mut random_access_file = random_access_file.as_object_mut()?;
                    let read_and_write = mode != FileModeFlags::READ_ONLY;
                    random_access_file.set_value("rw", Value::from(read_and_write))?;
                }
                Ok(None)
            }
            Err(error) => Err(FileNotFoundException(
                [
                    &path,
                    " (",
                    &crate::java::io::filesystem::open_error_message(&error),
                    ")",
                ]
                .concat(),
            )
            .into()),
        }
    }
}

const SYNC_RAF_STACK_BUF: usize = 8192;

/// Zero-allocation synchronous fast path for `RandomAccessFile.read0()I` on regular files.
///
/// # Errors
/// Returns an `IoException` if the underlying read syscall fails.
pub fn read_0_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    let [BorrowedValue::Object(Some(raf))] = args else {
        return Ok(None);
    };
    let Some(fd) = fd_from_stream_borrowed(*raf) else {
        return Ok(None);
    };
    let vm = thread.vm()?;
    let mut byte = [0u8; 1];
    let Some(res) = managed_files::try_read_sync(&*vm, fd, &mut byte) else {
        return Ok(None);
    };
    let bytes_read = res.map_err(|error| IoException(error.to_string()))?;
    let val = if bytes_read == 0 {
        -1
    } else {
        i32::from(byte[0])
    };
    Ok(Some(BorrowedReturn::Int(val)))
}

#[intrinsic_method("java/io/RandomAccessFile.read0()I", Any, fast_sync = read_0_fast)]
pub async fn read_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let random_access_file = parameters.pop()?;
    let file_descriptor = {
        let random_access_file = random_access_file.as_object_ref()?;
        random_access_file.value("fd")?
    };
    let vm = thread.vm()?;
    let fd = file_descriptor_from_java_object(&vm, &file_descriptor)?;
    if fd < 0 {
        return Err(IoException("Stream Closed".to_string()).into());
    }
    let file_handles = vm.file_handles();
    let mut file_handle = file_handles
        .get_mut(&fd)
        .await
        .ok_or_else(|| IoException(format!("File handle not found: {fd}")))?;
    let file = &mut file_handle.file;
    let mut byte = [0u8; 1];
    let bytes_read: usize;

    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    {
        let _ = (file, &mut byte);
        bytes_read = 0;
    }

    #[cfg(target_os = "wasi")]
    {
        bytes_read = file
            .read(&mut byte)
            .map_err(|error| IoException(error.to_string()))?;
    }

    #[cfg(not(target_family = "wasm"))]
    {
        bytes_read = file
            .read(&mut byte)
            .await
            .map_err(|error| IoException(error.to_string()))?;
    }

    let result = if bytes_read == 0 {
        -1
    } else {
        i32::from(byte[0])
    };
    Ok(Some(Value::Int(result)))
}

/// Zero-allocation synchronous fast path for `RandomAccessFile.readBytes[0]([BII)I` on regular files.
///
/// # Errors
/// Returns an `IoException` if the underlying read syscall fails.
pub fn read_bytes_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    let [
        BorrowedValue::Object(Some(raf)),
        BorrowedValue::Object(Some(bytes)),
        BorrowedValue::Int(raw_offset),
        BorrowedValue::Int(raw_length),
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
    if length > SYNC_RAF_STACK_BUF {
        return Ok(None);
    }
    let Some(fd) = fd_from_stream_borrowed(*raf) else {
        return Ok(None);
    };
    if fd < 0 {
        return Ok(None);
    }
    if length == 0 {
        return Ok(Some(BorrowedReturn::Int(0)));
    }
    let vm = thread.vm()?;
    let mut stack_buf = [0u8; SYNC_RAF_STACK_BUF];
    let Some(slice) = stack_buf.get_mut(..length) else {
        return Ok(None);
    };
    let Some(res) = managed_files::try_read_sync(&*vm, fd, slice) else {
        return Ok(None);
    };
    let bytes_read = res.map_err(|error| IoException(error.to_string()))?;
    if bytes_read == 0 {
        return Ok(Some(BorrowedReturn::Int(-1)));
    }
    let Some(read_slice) = slice.get(..bytes_read) else {
        return Err(IoException("Read destination range overflow".to_string()).into());
    };
    if bytes.write_byte_array_slice(offset, read_slice).is_none() {
        return Err(IoException("Read destination range overflow".to_string()).into());
    }
    Ok(Some(BorrowedReturn::Int(i32::try_from(bytes_read)?)))
}

#[intrinsic_method(
    "java/io/RandomAccessFile.readBytes([BII)I",
    LessThanOrEqual(JAVA_17),
    fast_sync = read_bytes_fast
)]
pub async fn read_bytes<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    read_bytes_0(thread, parameters).await
}

#[intrinsic_method(
    "java/io/RandomAccessFile.readBytes0([BII)I",
    GreaterThanOrEqual(JAVA_21),
    fast_sync = read_bytes_fast
)]
pub async fn read_bytes_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let raw_length = parameters.pop_int()?;
    let raw_offset = parameters.pop_int()?;
    let bytes = parameters.pop_reference()?;
    let random_access_file = parameters.pop()?;
    let (bytes_ref, offset, length) =
        fileinputstream::read_slice_bounds(bytes, raw_offset, raw_length)?;
    let file_descriptor = {
        let random_access_file = random_access_file.as_object_ref()?;
        random_access_file.value("fd")?
    };
    let vm = thread.vm()?;
    let fd = file_descriptor_from_java_object(&vm, &file_descriptor)?;
    if fd < 0 {
        return Err(IoException("Stream Closed".to_string()).into());
    }
    if length == 0 {
        return Ok(Some(Value::Int(0)));
    }

    let file_handles = vm.file_handles();
    let mut file_handle = file_handles
        .get_mut(&fd)
        .await
        .ok_or_else(|| IoException(format!("File handle not found: {fd}")))?;
    let file = &mut file_handle.file;

    let mut buffer = vec![0u8; length];
    let bytes_read: usize;

    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    {
        let _ = file;
        bytes_read = 0;
        buffer.resize(bytes_read, 0);
    }

    #[cfg(target_os = "wasi")]
    {
        let buffer_slice =
            bounds::range_mut(&mut buffer, 0..length, "RandomAccessFile.read buffer")?;
        bytes_read = file
            .read(buffer_slice)
            .map_err(|error| IoException(error.to_string()))?;
    }

    #[cfg(not(target_family = "wasm"))]
    {
        let buffer_slice =
            bounds::range_mut(&mut buffer, 0..length, "RandomAccessFile.read buffer")?;
        bytes_read = file
            .read(buffer_slice)
            .await
            .map_err(|error| IoException(error.to_string()))?;
    }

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
            let target =
                bounds::range_mut(bytes, offset..end, "RandomAccessFile.read destination")?;
            let source = bounds::range_to(buffer, ..bytes_read, "RandomAccessFile.read source")?;
            target.copy_from_slice(source);
        }
        i32::try_from(bytes_read)?
    };
    Ok(Some(Value::Int(bytes_read)))
}

/// Zero-allocation synchronous fast path for `RandomAccessFile.seek0(J)V` on regular files.
///
/// # Errors
/// Returns an `IoException` if the underlying `lseek` fails.
pub fn seek_0_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    let [
        BorrowedValue::Object(Some(raf)),
        BorrowedValue::Long(pos_i64),
    ] = args
    else {
        return Ok(None);
    };
    let Ok(pos) = u64::try_from(*pos_i64) else {
        return Ok(None);
    };
    let Some(fd) = fd_from_stream_borrowed(*raf) else {
        return Ok(None);
    };
    let vm = thread.vm()?;
    let Some(res) = managed_files::try_seek_sync(&*vm, fd, pos) else {
        return Ok(None);
    };
    res.map_err(|error| IoException(error.to_string()))?;
    Ok(Some(BorrowedReturn::Void))
}

#[intrinsic_method("java/io/RandomAccessFile.seek0(J)V", Any, fast_sync = seek_0_fast)]
pub async fn seek_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let position = u64::try_from(parameters.pop_long()?)?;
    let random_access_file = parameters.pop()?;
    let file_descriptor = {
        let random_access_file = random_access_file.as_object_ref()?;
        random_access_file.value("fd")?
    };
    let vm = thread.vm()?;
    let file_handles = vm.file_handles();
    let fd = file_descriptor_from_java_object(&vm, &file_descriptor)?;
    if fd < 0 {
        return Err(IoException("Stream Closed".to_string()).into());
    }
    let mut file_handle = file_handles
        .get_mut(&fd)
        .await
        .ok_or_else(|| IoException(format!("File handle not found: {fd}")))?;
    let file = &mut file_handle.file;

    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    {
        let _ = position;
        let _ = file;
    }

    #[cfg(target_os = "wasi")]
    let _ = file.seek(SeekFrom::Start(position))?;

    #[cfg(not(target_family = "wasm"))]
    let _ = file.seek(SeekFrom::Start(position)).await?;

    Ok(None)
}

#[intrinsic_method("java/io/RandomAccessFile.setLength(J)V", LessThanOrEqual(JAVA_17))]
pub async fn set_length<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    set_length_0(thread, parameters).await
}

#[intrinsic_method("java/io/RandomAccessFile.setLength0(J)V", GreaterThanOrEqual(JAVA_21))]
pub async fn set_length_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let length = u64::try_from(parameters.pop_long()?)
        .map_err(|_| IoException("Negative file length".to_string()))?;
    let random_access_file = parameters.pop()?;
    let file_descriptor = {
        let random_access_file = random_access_file.as_object_ref()?;
        random_access_file.value("fd")?
    };
    let vm = thread.vm()?;
    let file_handles = vm.file_handles();
    let fd = file_descriptor_from_java_object(&vm, &file_descriptor)?;
    if fd < 0 {
        return Err(IoException("Stream Closed".to_string()).into());
    }
    let mut file_handle = file_handles
        .get_mut(&fd)
        .await
        .ok_or_else(|| IoException(format!("File handle not found: {fd}")))?;
    let file = &mut file_handle.file;

    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    {
        let _ = length;
        let _ = file;
    }

    #[cfg(target_os = "wasi")]
    {
        file.set_len(length)
            .map_err(|error| IoException(error.to_string()))?;
        if file
            .stream_position()
            .map_err(|error| IoException(error.to_string()))?
            > length
        {
            file.seek(SeekFrom::Start(length))
                .map_err(|error| IoException(error.to_string()))?;
        }
    }

    #[cfg(not(target_family = "wasm"))]
    {
        file.set_len(length)
            .await
            .map_err(|error| IoException(error.to_string()))?;
        if file
            .stream_position()
            .await
            .map_err(|error| IoException(error.to_string()))?
            > length
        {
            file.seek(SeekFrom::Start(length))
                .await
                .map_err(|error| IoException(error.to_string()))?;
        }
    }

    Ok(None)
}

/// Zero-allocation synchronous fast path for `RandomAccessFile.write0(I)V` on regular files.
///
/// # Errors
/// Returns an `IoException` if the underlying write syscall fails.
pub fn write_0_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    let [
        BorrowedValue::Object(Some(raf)),
        BorrowedValue::Int(byte_i32),
    ] = args
    else {
        return Ok(None);
    };
    let Some(fd) = fd_from_stream_borrowed(*raf) else {
        return Ok(None);
    };
    let vm = thread.vm()?;
    let byte = [byte_i32.to_le_bytes()[0]];
    let Some(res) = managed_files::try_write_all_random_access_sync(&*vm, fd, &byte) else {
        return Ok(None);
    };
    res.map_err(|error| IoException(error.to_string()))?;
    Ok(Some(BorrowedReturn::Void))
}

#[intrinsic_method("java/io/RandomAccessFile.write0(I)V", Any, fast_sync = write_0_fast)]
pub async fn write_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let byte = [parameters.pop_int()?.to_le_bytes()[0]];
    let random_access_file = parameters.pop()?;
    let file_descriptor = {
        let random_access_file = random_access_file.as_object_ref()?;
        random_access_file.value("fd")?
    };
    let vm = thread.vm()?;
    let fd = file_descriptor_from_java_object(&vm, &file_descriptor)?;
    if fd < 0 {
        return Err(IoException("Stream Closed".to_string()).into());
    }
    let file_handles = vm.file_handles();
    let mut file_handle = file_handles
        .get_mut(&fd)
        .await
        .ok_or_else(|| IoException(format!("File handle not found: {fd}")))?;
    if file_handle.mode == FileModeFlags::READ_ONLY {
        #[cfg(target_os = "windows")]
        let message = crate::java::io::filesystem::access_denied_message();
        #[cfg(not(target_os = "windows"))]
        let message = "Bad file descriptor";
        return Err(IoException(message.to_string()).into());
    }
    let mode = file_handle.mode;

    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    {
        let _ = (byte, &mut file_handle.file);
    }

    #[cfg(target_os = "wasi")]
    {
        file_handle
            .file
            .write_all(&byte)
            .map_err(|error| IoException(error.to_string()))?;
        file_handle
            .file
            .flush()
            .map_err(|error| IoException(error.to_string()))?;
    }

    #[cfg(not(target_family = "wasm"))]
    {
        file_handle
            .tokio_write_pending
            .store(true, std::sync::atomic::Ordering::Release);
        file_handle
            .file
            .write_all(&byte)
            .await
            .map_err(|error| IoException(error.to_string()))?;
        file_handle
            .file
            .flush()
            .await
            .map_err(|error| IoException(error.to_string()))?;
        file_handle
            .tokio_write_pending
            .store(false, std::sync::atomic::Ordering::Release);
    }

    match mode {
        FileModeFlags::SYNCHRONIZE_ALL => {
            #[cfg(target_os = "wasi")]
            file_handle
                .file
                .sync_all()
                .map_err(|error| IoException(error.to_string()))?;
            #[cfg(not(target_family = "wasm"))]
            file_handle
                .file
                .sync_all()
                .await
                .map_err(|error| IoException(error.to_string()))?;
        }
        FileModeFlags::SYNCHRONIZE_DATA => {
            #[cfg(target_os = "wasi")]
            file_handle
                .file
                .sync_data()
                .map_err(|error| IoException(error.to_string()))?;
            #[cfg(not(target_family = "wasm"))]
            file_handle
                .file
                .sync_data()
                .await
                .map_err(|error| IoException(error.to_string()))?;
        }
        _ => {}
    }

    Ok(None)
}

/// Zero-allocation synchronous fast path for `RandomAccessFile.writeBytes[0]([BII)V` on regular files.
///
/// # Errors
/// Returns an `IoException` if the underlying write syscall fails.
pub fn write_bytes_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    let [
        BorrowedValue::Object(Some(raf)),
        BorrowedValue::Object(Some(bytes)),
        BorrowedValue::Int(raw_offset),
        BorrowedValue::Int(raw_length),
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
    if length > SYNC_RAF_STACK_BUF {
        return Ok(None);
    }
    let Some(fd) = fd_from_stream_borrowed(*raf) else {
        return Ok(None);
    };
    if fd < 0 {
        return Ok(None);
    }
    if length == 0 {
        return Ok(Some(BorrowedReturn::Void));
    }
    let mut stack_buf = [0u8; SYNC_RAF_STACK_BUF];
    let Some(slice) = stack_buf.get_mut(..length) else {
        return Ok(None);
    };
    if bytes.read_byte_array_slice(offset, slice).is_none() {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let Some(res) = managed_files::try_write_all_random_access_sync(&*vm, fd, slice) else {
        return Ok(None);
    };
    res.map_err(|error| IoException(error.to_string()))?;
    Ok(Some(BorrowedReturn::Void))
}

#[intrinsic_method(
    "java/io/RandomAccessFile.writeBytes([BII)V",
    LessThanOrEqual(JAVA_17),
    fast_sync = write_bytes_fast
)]
pub async fn write_bytes<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    write_bytes_0(thread, parameters).await
}

#[intrinsic_method(
    "java/io/RandomAccessFile.writeBytes0([BII)V",
    GreaterThanOrEqual(JAVA_21),
    fast_sync = write_bytes_fast
)]
#[expect(clippy::too_many_lines)]
pub async fn write_bytes_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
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
    if fd < 0 {
        return Err(IoException("Stream Closed".to_string()).into());
    }
    if length == 0 {
        return Ok(None);
    }

    let file_handles = vm.file_handles();
    #[cfg_attr(
        all(target_family = "wasm", not(target_os = "wasi")),
        expect(unused_mut, reason = "browser wasm target has no native file write")
    )]
    let mut file_handle = file_handles
        .get_mut(&fd)
        .await
        .ok_or_else(|| IoException(format!("File handle not found: {fd}")))?;
    if file_handle.mode == FileModeFlags::READ_ONLY {
        #[cfg(target_os = "windows")]
        let message = crate::java::io::filesystem::access_denied_message();
        #[cfg(not(target_os = "windows"))]
        let message = "Bad file descriptor";
        return Err(IoException(message.to_string()).into());
    }
    let mode = file_handle.mode;

    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    {
        let _ = length;
        let _ = offset;
        let _ = bytes;
    }

    #[cfg(target_os = "wasi")]
    {
        let end = offset
            .checked_add(length)
            .ok_or_else(|| IoException("Write source range overflow".to_string()))?;
        let source = bounds::range(&bytes, offset..end, "RandomAccessFile.write")?;
        file_handle
            .file
            .write_all(source)
            .map_err(|error| IoException(error.to_string()))?;
        file_handle
            .file
            .flush()
            .map_err(|error| IoException(error.to_string()))?;
    }

    #[cfg(not(target_family = "wasm"))]
    {
        let end = offset
            .checked_add(length)
            .ok_or_else(|| IoException("Write source range overflow".to_string()))?;
        let source = bounds::range(&bytes, offset..end, "RandomAccessFile.write")?;
        file_handle
            .tokio_write_pending
            .store(true, std::sync::atomic::Ordering::Release);
        file_handle
            .file
            .write_all(source)
            .await
            .map_err(|error| IoException(error.to_string()))?;
        file_handle
            .file
            .flush()
            .await
            .map_err(|error| IoException(error.to_string()))?;
        file_handle
            .tokio_write_pending
            .store(false, std::sync::atomic::Ordering::Release);
    }

    match mode {
        FileModeFlags::READ_ONLY => {
            return Err(IoException(format!(
                "Cannot read from file opened in read-only mode: {fd}"
            ))
            .into());
        }
        FileModeFlags::SYNCHRONIZE_ALL => {
            #[cfg(target_os = "wasi")]
            file_handle
                .file
                .sync_all()
                .map_err(|error| IoException(error.to_string()))?;

            #[cfg(not(target_family = "wasm"))]
            file_handle
                .file
                .sync_all()
                .await
                .map_err(|error| IoException(error.to_string()))?;
        }
        FileModeFlags::SYNCHRONIZE_DATA => {
            #[cfg(target_os = "wasi")]
            file_handle
                .file
                .sync_data()
                .map_err(|error| IoException(error.to_string()))?;

            #[cfg(not(target_family = "wasm"))]
            file_handle
                .file
                .sync_data()
                .await
                .map_err(|error| IoException(error.to_string()))?;
        }
        _ => {
            // Nothing required for other modes
        }
    }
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
    #[expect(clippy::too_many_lines)]
    async fn test_random_access_file_full_lifecycle_and_errors() -> Result<()> {
        use ristretto_classloader::Object;
        use ristretto_types::JavaObject;

        let (vm, thread) = crate::test::thread().await?;
        let dir = tempfile::tempdir_in(crate::properties::host_temp_dir())?;
        let file_path = dir.path().join("raf.dat");
        let path_str = file_path.to_string_lossy().to_string();

        let raf_cls = thread.class("java/io/RandomAccessFile").await?;
        let make_raf = || {
            let thread = thread.clone();
            let raf_cls = raf_cls.clone();
            let gc = vm.garbage_collector().clone();
            async move {
                let mut obj = Object::new(raf_cls)?;
                let fd_obj = thread
                    .object("java/io/FileDescriptor", "", &[] as &[Value])
                    .await?;
                obj.set_value("fd", fd_obj)?;
                Ok::<Value, ristretto_types::Error>(
                    Value::try_new_object_async(&gc, Reference::Object(obj)).await?,
                )
            }
        };

        let raf = make_raf().await?;

        // Error paths: empty path, missing file (READ_ONLY), directory path, closed fd ops
        let empty_str = "".to_object(&thread).await?;
        assert!(
            open_0(
                thread.clone(),
                Parameters::new(vec![
                    raf.clone(),
                    empty_str,
                    Value::Int(i32::from(FileModeFlags::READ_ONLY.bits())),
                ]),
            )
            .await
            .is_err()
        );
        let j_path = path_str.as_str().to_object(&thread).await?;
        assert!(
            open_0(
                thread.clone(),
                Parameters::new(vec![
                    raf.clone(),
                    j_path.clone(),
                    Value::Int(i32::from(FileModeFlags::READ_ONLY.bits())),
                ]),
            )
            .await
            .is_err()
        );
        let dir_str = dir.path().to_string_lossy().to_string();
        let j_dir = dir_str.as_str().to_object(&thread).await?;
        assert!(
            open_0(
                thread.clone(),
                Parameters::new(vec![
                    raf.clone(),
                    j_dir,
                    Value::Int(i32::from(FileModeFlags::READ_ONLY.bits())),
                ]),
            )
            .await
            .is_err()
        );
        assert!(
            get_file_pointer(thread.clone(), Parameters::new(vec![raf.clone()]))
                .await
                .is_err()
        );
        assert!(
            length(thread.clone(), Parameters::new(vec![raf.clone()]))
                .await
                .is_err()
        );
        assert!(
            seek_0(
                thread.clone(),
                Parameters::new(vec![raf.clone(), Value::Long(0)]),
            )
            .await
            .is_err()
        );
        assert!(
            set_length(
                thread.clone(),
                Parameters::new(vec![raf.clone(), Value::Long(4)]),
            )
            .await
            .is_err()
        );
        let buf = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::from(vec![
                b'A'.cast_signed(),
                b'B'.cast_signed(),
                b'C'.cast_signed(),
            ]),
        )
        .await?;
        assert!(
            read_bytes(
                thread.clone(),
                Parameters::new(vec![raf.clone(), buf.clone(), Value::Int(0), Value::Int(1)]),
            )
            .await
            .is_err()
        );
        assert!(
            write_bytes(
                thread.clone(),
                Parameters::new(vec![raf.clone(), buf.clone(), Value::Int(0), Value::Int(1)]),
            )
            .await
            .is_err()
        );
        assert!(
            write_bytes_0(
                thread.clone(),
                Parameters::new(vec![
                    raf.clone(),
                    Value::Object(None),
                    Value::Int(0),
                    Value::Int(1),
                ]),
            )
            .await
            .is_err()
        );

        // Open RW, write0 + writeBytes (len=0 and slice), length, seek0, read0, readBytes, EOF, setLength
        open_0(
            thread.clone(),
            Parameters::new(vec![
                raf.clone(),
                j_path.clone(),
                Value::Int(i32::from(FileModeFlags::READ_WRITE.bits())),
            ]),
        )
        .await?;
        write_0(
            thread.clone(),
            Parameters::new(vec![raf.clone(), Value::Int(i32::from(b'Z'))]),
        )
        .await?;
        write_bytes(
            thread.clone(),
            Parameters::new(vec![raf.clone(), buf.clone(), Value::Int(0), Value::Int(0)]),
        )
        .await?;
        write_bytes(
            thread.clone(),
            Parameters::new(vec![raf.clone(), buf.clone(), Value::Int(0), Value::Int(3)]),
        )
        .await?;
        assert_eq!(
            get_file_pointer(thread.clone(), Parameters::new(vec![raf.clone()])).await?,
            Some(Value::Long(4))
        );
        assert_eq!(
            length(thread.clone(), Parameters::new(vec![raf.clone()])).await?,
            Some(Value::Long(4))
        );

        // Seek back to 0 and read0 + readBytes (len=0, slice, EOF)
        seek_0(
            thread.clone(),
            Parameters::new(vec![raf.clone(), Value::Long(0)]),
        )
        .await?;
        assert_eq!(
            read_0(thread.clone(), Parameters::new(vec![raf.clone()])).await?,
            Some(Value::Int(i32::from(b'Z')))
        );
        let rbuf =
            Value::try_new_object_async(vm.garbage_collector(), Reference::from(vec![0i8; 8]))
                .await?;
        assert_eq!(
            read_bytes(
                thread.clone(),
                Parameters::new(vec![
                    raf.clone(),
                    rbuf.clone(),
                    Value::Int(0),
                    Value::Int(0)
                ]),
            )
            .await?,
            Some(Value::Int(0))
        );
        assert_eq!(
            read_bytes(
                thread.clone(),
                Parameters::new(vec![
                    raf.clone(),
                    rbuf.clone(),
                    Value::Int(1),
                    Value::Int(3)
                ]),
            )
            .await?,
            Some(Value::Int(3))
        );
        assert_eq!(
            read_bytes(
                thread.clone(),
                Parameters::new(vec![raf.clone(), rbuf, Value::Int(0), Value::Int(4)]),
            )
            .await?,
            Some(Value::Int(-1))
        );

        // setLength negative -> error; setLength shrink clamps stream position
        assert!(
            set_length_0(
                thread.clone(),
                Parameters::new(vec![raf.clone(), Value::Long(-1)]),
            )
            .await
            .is_err()
        );
        set_length(
            thread.clone(),
            Parameters::new(vec![raf.clone(), Value::Long(2)]),
        )
        .await?;
        assert_eq!(
            length_0(thread.clone(), Parameters::new(vec![raf.clone()])).await?,
            Some(Value::Long(2))
        );
        assert_eq!(
            get_file_pointer(thread.clone(), Parameters::new(vec![raf.clone()])).await?,
            Some(Value::Long(2))
        );

        // Close via close_0 (Java 8)
        let fd_val = raf.as_object_ref()?.value("fd")?;
        close_0(thread.clone(), Parameters::new(vec![fd_val])).await?;

        // Open SYNCHRONIZE_ALL, SYNCHRONIZE_DATA, and READ_ONLY (writing fails)
        for mode in [
            FileModeFlags::SYNCHRONIZE_ALL,
            FileModeFlags::SYNCHRONIZE_DATA,
            FileModeFlags::READ_ONLY,
        ] {
            let r = make_raf().await?;
            open_0(
                thread.clone(),
                Parameters::new(vec![
                    r.clone(),
                    j_path.clone(),
                    Value::Int(i32::from(mode.bits())),
                ]),
            )
            .await?;
            let wres = write_bytes_0(
                thread.clone(),
                Parameters::new(vec![r.clone(), buf.clone(), Value::Int(0), Value::Int(1)]),
            )
            .await;
            if mode == FileModeFlags::READ_ONLY {
                assert!(wres.is_err());
            } else {
                assert!(wres.is_ok());
            }
            let fd_v = r.as_object_ref()?.value("fd")?;
            close_0(thread.clone(), Parameters::new(vec![fd_v])).await?;
        }
        Ok(())
    }

    #[tokio::test]
    #[cfg(target_os = "windows")]
    async fn test_writable_random_access_files_share_writes() {
        let directory = tempfile::tempdir().expect("temp directory");
        let path = directory.path().join("shared-random-access-file");
        let open = || {
            let mut options = OpenOptions::new();
            options
                .create(true)
                .read(true)
                .write(true)
                .share_mode(RANDOM_ACCESS_SHARE_MODE);
            options
        };

        let _first = open().open(&path).await.expect("first writable open");
        let _second = open().open(&path).await.expect("second writable open");
        assert!(std::fs::remove_file(&path).is_err());
    }
}
