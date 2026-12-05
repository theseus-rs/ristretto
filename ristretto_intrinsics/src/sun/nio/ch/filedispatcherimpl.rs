use crate::bounds;
use crate::java::io::filedescriptor::file_descriptor_from_java_object;
use crate::java::nio::mapped_regions::MappedRegions;
#[cfg(target_os = "windows")]
use crate::java::nio::mapped_regions::{MapMode, MappedRegion};
#[cfg(target_os = "windows")]
use crate::sun::nio::ch::iocp::mark_closed;
use crate::sun::nio::fs::managed_files;
#[cfg(target_os = "windows")]
use ristretto_classfile::JAVA_8;
#[cfg(not(target_family = "wasm"))]
use ristretto_classfile::JAVA_11;
use ristretto_classfile::JAVA_17;
use ristretto_classfile::JAVA_21;
#[cfg(target_os = "windows")]
use ristretto_classfile::JAVA_25;
#[cfg(not(target_os = "linux"))]
use ristretto_classfile::VersionSpecification::Any;
#[cfg(target_family = "unix")]
use ristretto_classfile::VersionSpecification::Between;
#[cfg(not(target_family = "wasm"))]
use ristretto_classfile::VersionSpecification::Equal;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::InternalError;
use ristretto_types::JavaError;
use ristretto_types::Thread;
use ristretto_types::VM;
use ristretto_types::{Parameters, Result};
use std::io::SeekFrom;
use std::sync::Arc;

fn io_status(operation: &str, error: &std::io::Error) -> Result<i64> {
    #[cfg(target_family = "unix")]
    match error.kind() {
        std::io::ErrorKind::WouldBlock => return Ok(-2),
        std::io::ErrorKind::Interrupted => return Ok(-3),
        _ => {}
    }
    Err(JavaError::IoException(format!("{operation}: {error}")).into())
}

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "sun/nio/ch/FileDispatcherImpl.canTransferToFromOverlappedMap0()Z",
    Equal(JAVA_17)
)]
pub fn can_transfer_to_from_overlapped_map_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Int(0))) // false
}

async fn close_internal<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let fd_value = parameters.pop()?;
    let vm = thread.vm()?;
    let fd = file_descriptor_from_java_object(&vm, &fd_value)?;
    if let Ok(regions) = vm.resource_manager().get_or_init(MappedRegions::new) {
        regions.detach_fd(fd);
    }
    #[cfg(target_os = "windows")]
    mark_closed(vm.as_ref(), fd);
    managed_files::close(vm.file_handles(), fd).await;
    #[cfg(target_family = "unix")]
    {
        #[expect(clippy::cast_possible_truncation)]
        let _ = super::posix::close_descriptor(&*vm, fd as i32)?;
    }
    // NIO SocketChannel/ServerSocketChannel route their close through
    // FileDispatcherImpl, so also clean up any socket-related state to
    // prevent leaking SocketHandle, SocketMode, SocketTimeout, and
    // SocketDomain entries.
    #[cfg(not(target_family = "wasm"))]
    {
        #[expect(clippy::cast_possible_truncation)]
        vm.socket_handles().remove(&(fd as i32)).await;
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/nio/ch/FileDispatcherImpl.close0(Ljava/io/FileDescriptor;)V",
    LessThanOrEqual(JAVA_17)
)]
pub async fn close_0<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    close_internal(thread, parameters).await
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "sun/nio/ch/FileDispatcherImpl.close0(Ljava/io/FileDescriptor;)V",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn close_0_windows<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    close_internal(thread, parameters).await
}

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "sun/nio/ch/FileDispatcherImpl.closeIntFD(I)V",
    LessThanOrEqual(JAVA_17)
)]
pub async fn close_int_fd<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let fd = parameters.pop_int()?;
    let vm = thread.vm()?;
    if let Ok(regions) = vm.resource_manager().get_or_init(MappedRegions::new) {
        regions.detach_fd(i64::from(fd));
    }
    managed_files::close(vm.file_handles(), i64::from(fd)).await;
    let _ = super::posix::close_descriptor(&*vm, fd)?;
    #[cfg(not(target_family = "wasm"))]
    vm.socket_handles().remove(&fd).await;
    Ok(None)
}

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "sun/nio/ch/FileDispatcherImpl.dup0(Ljava/io/FileDescriptor;Ljava/io/FileDescriptor;)V",
    Equal(JAVA_17)
)]
pub async fn dup_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let dst_fd_value = parameters.pop()?;
    let src_fd_value = parameters.pop()?;
    let vm = thread.vm()?;
    let src_fd = crate::java::io::socketfiledescriptor::get_fd(&src_fd_value)?;
    let dst_fd = crate::java::io::socketfiledescriptor::get_fd(&dst_fd_value)?;
    if super::datagramdispatcher::duplicate_socket(vm.as_ref(), src_fd, dst_fd).await? {
        return Ok(None);
    }

    let new_fd =
        managed_files::try_clone(vm.file_handles(), vm.resource_manager(), i64::from(src_fd))
            .await
            .map_err(|e| JavaError::IoException(format!("dup0: {e}")))?;

    let new_fd_int = i32::try_from(new_fd)
        .map_err(|_| InternalError("dup0: new fd out of i32 range".to_string()))?;
    let mut guard = dst_fd_value.as_reference_mut()?;
    let ristretto_classloader::FlatReferenceMut::Object(object) = &mut *guard else {
        return Err(InternalError(
            "dup0: destination is not an object".to_string(),
        ));
    };
    object.set_value("fd", Value::Int(new_fd_int))?;

    Ok(None)
}

#[cfg(not(target_os = "linux"))]
#[intrinsic_method(
    "sun/nio/ch/FileDispatcherImpl.force0(Ljava/io/FileDescriptor;Z)I",
    Any
)]
pub async fn force_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let metadata_only = parameters.pop_int()? != 0;
    let fd_value = parameters.pop()?;
    let vm = thread.vm()?;
    let fd = file_descriptor_from_java_object(&vm, &fd_value)?;
    let file_handles = vm.file_handles();
    if let Ok(regions) = vm.resource_manager().get_or_init(MappedRegions::new) {
        for (address, region) in regions.writable_entries_for_fd(fd) {
            let bytes = vm.native_memory().read_bytes(address, region.length);
            let _ = regions.write_back(address, &bytes, region.position).await;
        }
    }
    if metadata_only {
        managed_files::sync_data(file_handles, fd)
            .await
            .map_err(|e| JavaError::IoException(format!("force0: {e}")))?;
    } else {
        managed_files::sync_all(file_handles, fd)
            .await
            .map_err(|e| JavaError::IoException(format!("force0: {e}")))?;
    }
    Ok(Some(Value::Int(0)))
}

#[cfg(target_os = "linux")]
#[intrinsic_method(
    "sun/nio/ch/FileDispatcherImpl.force0(Ljava/io/FileDescriptor;Z)I",
    LessThanOrEqual(JAVA_17)
)]
pub async fn force_0_linux<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let metadata_only = parameters.pop_int()? != 0;
    let fd_value = parameters.pop()?;
    let vm = thread.vm()?;
    let fd = file_descriptor_from_java_object(&vm, &fd_value)?;
    let file_handles = vm.file_handles();
    if let Ok(regions) = vm.resource_manager().get_or_init(MappedRegions::new) {
        for (address, region) in regions.writable_entries_for_fd(fd) {
            let bytes = vm.native_memory().read_bytes(address, region.length);
            let _ = regions.write_back(address, &bytes, region.position).await;
        }
    }
    if metadata_only {
        managed_files::sync_data(file_handles, fd)
            .await
            .map_err(|e| JavaError::IoException(format!("force0: {e}")))?;
    } else {
        managed_files::sync_all(file_handles, fd)
            .await
            .map_err(|e| JavaError::IoException(format!("force0: {e}")))?;
    }
    Ok(Some(Value::Int(0)))
}

#[cfg(target_family = "unix")]
#[intrinsic_method("sun/nio/ch/FileDispatcherImpl.init()V", LessThanOrEqual(JAVA_17))]
pub fn init<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[cfg(any(target_os = "linux", target_os = "wasi"))]
#[intrinsic_method("sun/nio/ch/FileDispatcherImpl.init0()V", GreaterThanOrEqual(JAVA_21))]
pub fn init_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

async fn lock_internal<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let shared = parameters.pop_int()? != 0;
    let size = parameters.pop_long()?;
    let pos = parameters.pop_long()?;
    let blocking = parameters.pop_int()? != 0;
    let fd_value = parameters.pop()?;
    let vm = thread.vm()?;
    let fd = file_descriptor_from_java_object(&vm, &fd_value)?;
    #[cfg(not(any(target_family = "unix", target_os = "windows")))]
    let _ = (pos, size);

    #[cfg(any(target_family = "unix", target_os = "windows"))]
    let value = managed_files::lock_range(
        vm.file_handles(),
        fd,
        u64::try_from(pos).map_err(|_| InternalError("lock0: negative position".to_string()))?,
        u64::try_from(size).map_err(|_| InternalError("lock0: negative size".to_string()))?,
        shared,
        blocking,
    )
    .await
    .map_err(|e| JavaError::IoException(format!("lock0: {e}")))?;
    #[cfg(not(any(target_family = "unix", target_os = "windows")))]
    let value = managed_files::lock(vm.file_handles(), fd, shared, blocking)
        .await
        .map_err(|e| JavaError::IoException(format!("lock0: {e}")))?;

    Ok(Some(Value::Int(value)))
}

#[intrinsic_method(
    "sun/nio/ch/FileDispatcherImpl.lock0(Ljava/io/FileDescriptor;ZJJZ)I",
    LessThanOrEqual(JAVA_17)
)]
pub async fn lock_0<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    lock_internal(thread, parameters).await
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "sun/nio/ch/FileDispatcherImpl.lock0(Ljava/io/FileDescriptor;ZJJZ)I",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn lock_0_windows<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    lock_internal(thread, parameters).await
}

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "sun/nio/ch/FileDispatcherImpl.preClose0(Ljava/io/FileDescriptor;)V",
    LessThanOrEqual(JAVA_17)
)]
pub async fn pre_close_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    if let Ok(fd_value) = parameters.pop() {
        let vm = thread.vm()?;
        if let Ok(fd) = file_descriptor_from_java_object(&vm, &fd_value)
            && let Ok(socket_fd) = i32::try_from(fd)
            && let Some(guard) = vm.socket_handles().get(&socket_fd).await
        {
            let socket = crate::net_helpers::socket_from_type(&guard.socket_type);
            // Darwin returns ENOTCONN for SHUT_RDWR after the peer sends FIN,
            // before shutting down our writer. Close each direction independently.
            let _ = socket.shutdown(std::net::Shutdown::Write);
            let _ = socket.shutdown(std::net::Shutdown::Read);
        }
    }
    Ok(None)
}

async fn pread_internal<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let position = parameters.pop_long()?;
    let count = parameters.pop_int()?;
    let address = parameters.pop_long()?;
    let fd_value = parameters.pop()?;
    let vm = thread.vm()?;
    let fd = file_descriptor_from_java_object(&vm, &fd_value)?;

    let count = usize::try_from(count)?;
    let offset = u64::try_from(position)
        .map_err(|_| InternalError("pread0: negative position".to_string()))?;
    let mut buf = vec![0u8; count];
    let n = managed_files::read_at(vm.file_handles(), fd, &mut buf, offset)
        .await
        .map_err(|e| JavaError::IoException(format!("pread0: {e}")))?;

    if n > 0 {
        let bytes = bounds::range_to(&buf, ..n, "pread0")?;
        vm.native_memory().write_bytes(address, bytes);
    }
    let result = if n == 0 && count > 0 {
        -1
    } else {
        i32::try_from(n)?
    };
    Ok(Some(Value::Int(result)))
}

#[intrinsic_method(
    "sun/nio/ch/FileDispatcherImpl.pread0(Ljava/io/FileDescriptor;JIJ)I",
    LessThanOrEqual(JAVA_17)
)]
pub async fn pread_0<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    pread_internal(thread, parameters).await
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "sun/nio/ch/FileDispatcherImpl.pread0(Ljava/io/FileDescriptor;JIJ)I",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn pread_0_windows<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    pread_internal(thread, parameters).await
}

async fn pwrite_internal<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let position = parameters.pop_long()?;
    let count = parameters.pop_int()?;
    let address = parameters.pop_long()?;
    let fd_value = parameters.pop()?;
    let vm = thread.vm()?;
    let fd = file_descriptor_from_java_object(&vm, &fd_value)?;

    let count = usize::try_from(count)?;
    let data = vm.native_memory().read_bytes(address, count);
    let offset = u64::try_from(position)
        .map_err(|_| InternalError("pwrite0: negative position".to_string()))?;
    let n = managed_files::write_at(vm.file_handles(), fd, &data, offset)
        .await
        .map_err(|e| JavaError::IoException(format!("pwrite0: {e}")))?;

    Ok(Some(Value::Int(i32::try_from(n)?)))
}

#[intrinsic_method(
    "sun/nio/ch/FileDispatcherImpl.pwrite0(Ljava/io/FileDescriptor;JIJ)I",
    LessThanOrEqual(JAVA_17)
)]
pub async fn pwrite_0<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    pwrite_internal(thread, parameters).await
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "sun/nio/ch/FileDispatcherImpl.pwrite0(Ljava/io/FileDescriptor;JIJ)I",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn pwrite_0_windows<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    pwrite_internal(thread, parameters).await
}

async fn read_internal<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let count = parameters.pop_int()?;
    let address = parameters.pop_long()?;
    let fd_value = parameters.pop()?;
    let vm = thread.vm()?;
    let fd = file_descriptor_from_java_object(&vm, &fd_value)?;

    #[cfg(not(target_family = "wasm"))]
    if let Ok(socket_fd) = i32::try_from(fd)
        && vm.socket_handles().get(&socket_fd).await.is_some()
    {
        return super::socketdispatcher::read_0(
            thread,
            Parameters::new(vec![fd_value, Value::Long(address), Value::Int(count)]),
        )
        .await;
    }

    let count = usize::try_from(count)?;
    let mut buf = vec![0u8; count];

    match managed_files::read(vm.file_handles(), fd, &mut buf).await {
        Ok(n) => {
            if n > 0 {
                let bytes = bounds::range_to(&buf, ..n, "read0")?;
                vm.native_memory().write_bytes(address, bytes);
            }
            let result = if n == 0 && count > 0 {
                -1
            } else {
                i32::try_from(n)?
            };
            Ok(Some(Value::Int(result)))
        }
        Err(error) => Ok(Some(Value::Int(i32::try_from(io_status(
            "FileDispatcherImpl.read0",
            &error,
        )?)?))),
    }
}

#[intrinsic_method(
    "sun/nio/ch/FileDispatcherImpl.read0(Ljava/io/FileDescriptor;JI)I",
    LessThanOrEqual(JAVA_17)
)]
pub async fn read_0<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    read_internal(thread, parameters).await
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "sun/nio/ch/FileDispatcherImpl.read0(Ljava/io/FileDescriptor;JI)I",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn read_0_windows<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    read_internal(thread, parameters).await
}

async fn readv_internal<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let count = parameters.pop_int()?;
    let address = parameters.pop_long()?;
    let fd_value = parameters.pop()?;
    let vm = thread.vm()?;
    let fd = file_descriptor_from_java_object(&vm, &fd_value)?;

    #[cfg(not(target_family = "wasm"))]
    if let Ok(socket_fd) = i32::try_from(fd)
        && vm.socket_handles().get(&socket_fd).await.is_some()
    {
        return super::socketdispatcher::readv_0(
            thread,
            Parameters::new(vec![fd_value, Value::Long(address), Value::Int(count)]),
        )
        .await;
    }

    let native_memory = vm.native_memory();
    let file_handles = vm.file_handles();

    let count = usize::try_from(count)?;
    let mut chunks = Vec::with_capacity(count);
    let mut iov_bases = Vec::with_capacity(count);

    for i in 0..count {
        let iov_offset = i64::try_from(i)? * 16;
        let iov_base = native_memory
            .read_i64(address + iov_offset)
            .ok_or_else(|| InternalError("readv0: bad iov_base".to_string()))?;
        let iov_len = native_memory
            .read_i64(address + iov_offset + 8)
            .ok_or_else(|| InternalError("readv0: bad iov_len".to_string()))?;
        let len = usize::try_from(iov_len)?;

        if len > 0 {
            chunks.push(vec![0u8; len]);
            iov_bases.push(iov_base);
        }
    }

    if chunks.is_empty() {
        return Ok(Some(Value::Long(0)));
    }

    let (n, returned_chunks) = match managed_files::readv(file_handles, fd, chunks).await {
        Ok(result) => result,
        Err(error) => {
            return Ok(Some(Value::Long(io_status(
                "FileDispatcherImpl.readv0",
                &error,
            )?)));
        }
    };

    if n == 0 {
        return Ok(Some(Value::Long(-1)));
    }

    let mut total: i64 = 0;
    let mut remaining = n;
    for (base, chunk) in iov_bases.iter().zip(returned_chunks) {
        if remaining == 0 {
            break;
        }
        let chunk_len = std::cmp::min(remaining, chunk.len());
        let bytes = bounds::range_to(&chunk, ..chunk_len, "readv0")?;
        native_memory.write_bytes(*base, bytes);
        total += i64::try_from(chunk_len)?;
        remaining -= chunk_len;
    }

    Ok(Some(Value::Long(total)))
}

#[intrinsic_method(
    "sun/nio/ch/FileDispatcherImpl.readv0(Ljava/io/FileDescriptor;JI)J",
    LessThanOrEqual(JAVA_17)
)]
pub async fn readv_0<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    readv_internal(thread, parameters).await
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "sun/nio/ch/FileDispatcherImpl.readv0(Ljava/io/FileDescriptor;JI)J",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn readv_0_windows<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    readv_internal(thread, parameters).await
}

async fn release_internal<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let size = parameters.pop_long()?;
    let pos = parameters.pop_long()?;
    let fd_value = parameters.pop()?;
    let vm = thread.vm()?;
    let fd = file_descriptor_from_java_object(&vm, &fd_value)?;
    #[cfg(not(any(target_family = "unix", target_os = "windows")))]
    let _ = (pos, size);

    #[cfg(any(target_family = "unix", target_os = "windows"))]
    managed_files::unlock_range(
        vm.file_handles(),
        fd,
        u64::try_from(pos).map_err(|_| InternalError("release0: negative position".to_string()))?,
        u64::try_from(size).map_err(|_| InternalError("release0: negative size".to_string()))?,
    )
    .await
    .map_err(|e| JavaError::IoException(format!("release0: {e}")))?;
    #[cfg(not(any(target_family = "unix", target_os = "windows")))]
    managed_files::unlock(vm.file_handles(), fd)
        .await
        .map_err(|e| JavaError::IoException(format!("release0: {e}")))?;

    Ok(None)
}

#[intrinsic_method(
    "sun/nio/ch/FileDispatcherImpl.release0(Ljava/io/FileDescriptor;JJ)V",
    LessThanOrEqual(JAVA_17)
)]
pub async fn release_0<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    release_internal(thread, parameters).await
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "sun/nio/ch/FileDispatcherImpl.release0(Ljava/io/FileDescriptor;JJ)V",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn release_0_windows<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    release_internal(thread, parameters).await
}

async fn seek_internal<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let pos = parameters.pop_long()?;
    let fd_value = parameters.pop()?;
    let vm = thread.vm()?;
    let fd = file_descriptor_from_java_object(&vm, &fd_value)?;

    let result = if pos == -1 {
        // Return current position
        managed_files::seek(vm.file_handles(), fd, SeekFrom::Current(0))
            .await
            .map_err(|e| JavaError::IoException(format!("seek0: {e}")))?
    } else {
        let offset = u64::try_from(pos)
            .map_err(|_| InternalError("seek0: negative position".to_string()))?;
        managed_files::seek(vm.file_handles(), fd, SeekFrom::Start(offset))
            .await
            .map_err(|e| JavaError::IoException(format!("seek0: {e}")))?
    };
    Ok(Some(Value::Long(i64::try_from(result)?)))
}

#[intrinsic_method(
    "sun/nio/ch/FileDispatcherImpl.seek0(Ljava/io/FileDescriptor;J)J",
    LessThanOrEqual(JAVA_17)
)]
pub async fn seek_0<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    seek_internal(thread, parameters).await
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "sun/nio/ch/FileDispatcherImpl.seek0(Ljava/io/FileDescriptor;J)J",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn seek_0_windows<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    seek_internal(thread, parameters).await
}

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "sun/nio/ch/FileDispatcherImpl.setDirect0(Ljava/io/FileDescriptor;)I",
    Between(JAVA_11, JAVA_17)
)]
pub fn set_direct_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Int(-1)))
}

async fn size_internal<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let fd_value = parameters.pop()?;
    let vm = thread.vm()?;
    let fd = file_descriptor_from_java_object(&vm, &fd_value)?;
    let size = managed_files::metadata(vm.file_handles(), fd)
        .await
        .map_err(|e| JavaError::IoException(format!("size0: {e}")))?
        .len();
    Ok(Some(Value::Long(i64::try_from(size)?)))
}

#[intrinsic_method(
    "sun/nio/ch/FileDispatcherImpl.size0(Ljava/io/FileDescriptor;)J",
    LessThanOrEqual(JAVA_17)
)]
pub async fn size_0<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    size_internal(thread, parameters).await
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "sun/nio/ch/FileDispatcherImpl.size0(Ljava/io/FileDescriptor;)J",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn size_0_windows<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    size_internal(thread, parameters).await
}

#[intrinsic_method(
    "sun/nio/ch/FileDispatcherImpl.transferTo0(Ljava/io/FileDescriptor;JJLjava/io/FileDescriptor;Z)J",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn transfer_to_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    // Return IOStatus.UNSUPPORTED_CASE (-6) or IOStatus.UNSUPPORTED (-4)
    Ok(Some(Value::Long(-4)))
}

async fn truncate_internal<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let size = parameters.pop_long()?;
    let fd_value = parameters.pop()?;
    let vm = thread.vm()?;
    let fd = file_descriptor_from_java_object(&vm, &fd_value)?;
    let size =
        u64::try_from(size).map_err(|_| InternalError("truncate0: negative size".to_string()))?;
    managed_files::set_len(vm.file_handles(), fd, size)
        .await
        .map_err(|e| JavaError::IoException(format!("truncate0: {e}")))?;
    Ok(Some(Value::Int(0)))
}

#[intrinsic_method(
    "sun/nio/ch/FileDispatcherImpl.truncate0(Ljava/io/FileDescriptor;J)I",
    LessThanOrEqual(JAVA_17)
)]
pub async fn truncate_0<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    truncate_internal(thread, parameters).await
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "sun/nio/ch/FileDispatcherImpl.truncate0(Ljava/io/FileDescriptor;J)I",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn truncate_0_windows<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    truncate_internal(thread, parameters).await
}

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "sun/nio/ch/FileDispatcherImpl.write0(Ljava/io/FileDescriptor;JI)I",
    LessThanOrEqual(JAVA_17)
)]
pub async fn write_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let count = parameters.pop_int()?;
    let address = parameters.pop_long()?;
    let fd_value = parameters.pop()?;
    let vm = thread.vm()?;
    let fd = file_descriptor_from_java_object(&vm, &fd_value)?;

    if let Ok(socket_fd) = i32::try_from(fd)
        && vm.socket_handles().get(&socket_fd).await.is_some()
    {
        return super::socketdispatcher::write_0(
            thread,
            Parameters::new(vec![fd_value, Value::Long(address), Value::Int(count)]),
        )
        .await;
    }

    let count = usize::try_from(count)?;
    let data = vm.native_memory().read_bytes(address, count);

    match managed_files::write(vm.file_handles(), fd, &data).await {
        Ok(n) => Ok(Some(Value::Int(i32::try_from(n)?))),
        Err(error) => Ok(Some(Value::Int(i32::try_from(io_status(
            "FileDispatcherImpl.write0",
            &error,
        )?)?))),
    }
}

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "sun/nio/ch/FileDispatcherImpl.writev0(Ljava/io/FileDescriptor;JI)J",
    LessThanOrEqual(JAVA_17)
)]
pub async fn writev_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let count = parameters.pop_int()?;
    let address = parameters.pop_long()?;
    let fd_value = parameters.pop()?;
    let vm = thread.vm()?;
    let fd = file_descriptor_from_java_object(&vm, &fd_value)?;

    if let Ok(socket_fd) = i32::try_from(fd)
        && vm.socket_handles().get(&socket_fd).await.is_some()
    {
        return super::socketdispatcher::writev_0(
            thread,
            Parameters::new(vec![fd_value, Value::Long(address), Value::Int(count)]),
        )
        .await;
    }

    let native_memory = vm.native_memory();
    let file_handles = vm.file_handles();
    let mut chunks = Vec::new();

    for i in 0..count {
        let iov_offset = i64::from(i) * 16;
        let iov_base = native_memory
            .read_i64(address + iov_offset)
            .ok_or_else(|| InternalError("writev0: bad iov_base".to_string()))?;
        let iov_len = native_memory
            .read_i64(address + iov_offset + 8)
            .ok_or_else(|| InternalError("writev0: bad iov_len".to_string()))?;
        let len = usize::try_from(iov_len)?;
        if len > 0 {
            chunks.push(native_memory.read_bytes(iov_base, len));
        }
    }

    if chunks.is_empty() {
        return Ok(Some(Value::Long(0)));
    }

    let n = match managed_files::writev(file_handles, fd, chunks).await {
        Ok(n) => n,
        Err(error) => {
            return Ok(Some(Value::Long(io_status(
                "FileDispatcherImpl.writev0",
                &error,
            )?)));
        }
    };

    Ok(Some(Value::Long(i64::try_from(n)?)))
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "sun/nio/ch/FileDispatcherImpl.allocationGranularity0()J",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn allocation_granularity0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Long(65536)))
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "sun/nio/ch/FileDispatcherImpl.available0(Ljava/io/FileDescriptor;)I",
    Equal(JAVA_25)
)]
pub async fn available0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let fd_value = parameters.pop_reference()?;
    let vm = thread.vm()?;
    let fd = file_descriptor_from_java_object(&vm, &Value::from(fd_value))?;
    let metadata = managed_files::metadata(vm.file_handles(), fd)
        .await
        .map_err(|e| JavaError::IoException(format!("available0: {e}")))?;
    let pos = managed_files::seek(vm.file_handles(), fd, SeekFrom::Current(0))
        .await
        .map_err(|e| JavaError::IoException(format!("available0: {e}")))?;
    let remaining = metadata.len().saturating_sub(pos);
    let result = i32::try_from(remaining).unwrap_or(i32::MAX);
    Ok(Some(Value::Int(result)))
}

#[cfg(target_os = "windows")]
#[intrinsic_method("sun/nio/ch/FileDispatcherImpl.closeByHandle(J)V", Equal(JAVA_8))]
pub async fn close_by_handle<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let handle = parameters.pop_long()?;
    let vm = thread.vm()?;
    mark_closed(vm.as_ref(), handle);
    managed_files::close(vm.file_handles(), handle).await;
    #[expect(clippy::cast_possible_truncation)]
    vm.socket_handles().remove(&(handle as i32)).await;
    Ok(None)
}

#[cfg(target_os = "windows")]
#[intrinsic_method("sun/nio/ch/FileDispatcherImpl.duplicateHandle(J)J", Any)]
pub async fn duplicate_handle<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let handle = parameters.pop_long()?;
    let vm = thread.vm()?;
    let duplicate = managed_files::try_clone(vm.file_handles(), vm.resource_manager(), handle)
        .await
        .map_err(|error| JavaError::IoException(format!("duplicateHandle: {error}")))?;
    Ok(Some(Value::Long(duplicate)))
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "sun/nio/ch/FileDispatcherImpl.isOther0(Ljava/io/FileDescriptor;)Z",
    Equal(JAVA_25)
)]
pub async fn is_other0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let fd_value = parameters.pop()?;
    let vm = thread.vm()?;
    let fd = file_descriptor_from_java_object(&vm, &fd_value)?;
    let metadata = managed_files::metadata(vm.file_handles(), fd)
        .await
        .map_err(|e| JavaError::IoException(format!("isOther0: {e}")))?;
    let is_other = !metadata.is_file() && !metadata.is_dir() && !metadata.is_symlink();
    Ok(Some(Value::Int(i32::from(is_other))))
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "sun/nio/ch/FileDispatcherImpl.map0(Ljava/io/FileDescriptor;IJJZ)J",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn map0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _is_sync = parameters.pop_bool()?;
    let length = parameters.pop_long()?;
    let position = parameters.pop_long()?;
    let prot = parameters.pop_int()?;
    let fd_value = parameters.pop()?;
    let vm = thread.vm()?;
    let fd = file_descriptor_from_java_object(&vm, &fd_value)?;

    let length =
        u64::try_from(length).map_err(|_| InternalError("map0: negative length".to_string()))?;
    let position = u64::try_from(position)
        .map_err(|_| InternalError("map0: negative position".to_string()))?;
    let len =
        usize::try_from(length).map_err(|_| InternalError("map0: length too large".to_string()))?;

    let address = vm
        .native_memory()
        .allocate(len.max(1))
        .ok_or_else(|| JavaError::OutOfMemoryError(format!("Unable to map {len} bytes")))?;
    let file_handles = vm.file_handles();
    let mut buf = Vec::new();
    if buf.try_reserve_exact(len).is_err() {
        vm.native_memory().free(address);
        return Err(JavaError::OutOfMemoryError(format!("Unable to map {len} bytes")).into());
    }
    buf.resize(len, 0);
    if len > 0
        && let Err(error) = managed_files::read_at(file_handles, fd, &mut buf, position).await
    {
        vm.native_memory().free(address);
        return Err(JavaError::IoException(format!("map0: {error}")).into());
    }
    if len > 0 {
        vm.native_memory().write_bytes(address, &buf);
    }
    let mode = MapMode::from_int(prot).unwrap_or(MapMode::ReadOnly);
    let path = path_for_fd(file_handles, fd).await;
    let regions = vm.resource_manager().get_or_init(MappedRegions::new)?;
    regions
        .register(
            &*vm,
            address,
            MappedRegion {
                channel_fd: Some(fd),
                position,
                length: len,
                mode,
                file_key: None,
                path,
            },
        )
        .await?;
    Ok(Some(Value::Long(address)))
}

#[cfg(target_os = "windows")]
#[expect(unsafe_code)]
async fn path_for_fd(
    file_handles: &ristretto_types::handles::HandleManager<
        i64,
        ristretto_types::handles::FileHandle,
    >,
    fd: i64,
) -> Option<String> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::GetFinalPathNameByHandleW;
    let handle = file_handles.get(&fd).await?;
    let raw = handle.file.as_raw_handle();
    let mut buf = [0u16; 1024];
    // SAFETY: `raw` is a valid open file handle borrowed from `handle`, and `buf` is writable for
    // `buf.len()` `u16` elements.
    let len = unsafe {
        GetFinalPathNameByHandleW(
            raw,
            buf.as_mut_ptr(),
            u32::try_from(buf.len()).unwrap_or(0),
            0,
        )
    };
    if len == 0 {
        return None;
    }
    let len = usize::try_from(len).ok()?.min(buf.len());
    Some(String::from_utf16_lossy(buf.get(..len)?))
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "sun/nio/ch/FileDispatcherImpl.maxDirectTransferSize0()I",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn max_direct_transfer_size0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Int(i32::MAX)))
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "sun/nio/ch/FileDispatcherImpl.setDirect0(Ljava/io/FileDescriptor;Ljava/nio/CharBuffer;)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn set_direct0<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _buffer = parameters.pop_reference()?;
    let _fd_obj = parameters.pop_reference()?;
    // O_DIRECT / FILE_FLAG_NO_BUFFERING is not supported in this managed VM;
    // return -1 per JVM convention to signal "not supported".
    Ok(Some(Value::Int(-1)))
}

#[cfg(target_os = "linux")]
#[intrinsic_method(
    "sun/nio/ch/FileDispatcherImpl.transferFrom0(Ljava/io/FileDescriptor;Ljava/io/FileDescriptor;JJZ)J",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn transfer_from0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let append = parameters.pop_bool()?;
    let count = parameters.pop_long()?;
    let position = parameters.pop_long()?;
    let dst_fd_value = parameters.pop()?;
    let src_fd_value = parameters.pop()?;
    let vm = thread.vm()?;
    let src_fd = file_descriptor_from_java_object(&vm, &src_fd_value)?;
    let dst_fd = file_descriptor_from_java_object(&vm, &dst_fd_value)?;

    if count <= 0 {
        return Ok(Some(Value::Long(0)));
    }
    let count_usize = usize::try_from(count)
        .map_err(|_| InternalError("transferFrom0: count too large".to_string()))?;
    let file_handles = vm.file_handles();
    let mut buf = vec![0u8; count_usize];
    let n = managed_files::read(file_handles, src_fd, &mut buf)
        .await
        .map_err(|e| JavaError::IoException(format!("transferFrom0: {e}")))?;
    if n == 0 {
        // IOStatus.EOF
        return Ok(Some(Value::Long(-1)));
    }
    let written = if append {
        managed_files::seek(file_handles, dst_fd, SeekFrom::End(0))
            .await
            .map_err(|e| JavaError::IoException(format!("transferFrom0: {e}")))?;
        let bytes = bounds::range_to(&buf, ..n, "transferFrom0")?;
        managed_files::write(file_handles, dst_fd, bytes)
            .await
            .map_err(|e| JavaError::IoException(format!("transferFrom0: {e}")))?
    } else {
        let offset = u64::try_from(position)
            .map_err(|_| InternalError("transferFrom0: negative position".to_string()))?;
        let bytes = bounds::range_to(&buf, ..n, "transferFrom0")?;
        managed_files::write_at(file_handles, dst_fd, bytes, offset)
            .await
            .map_err(|e| JavaError::IoException(format!("transferFrom0: {e}")))?
    };
    Ok(Some(Value::Long(i64::try_from(written)?)))
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "sun/nio/ch/FileDispatcherImpl.unmap0(JJ)I",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn unmap0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let length = parameters.pop_long()?;
    let address = parameters.pop_long()?;
    let vm = thread.vm()?;
    let regions = vm.resource_manager().get_or_init(MappedRegions::new)?;
    regions.unmap(&*vm, address, length).await;
    Ok(Some(Value::Int(0)))
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "sun/nio/ch/FileDispatcherImpl.write0(Ljava/io/FileDescriptor;JIZ)I",
    Any
)]
pub async fn write0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let append = parameters.pop_bool()?;
    let count = parameters.pop_int()?;
    let address = parameters.pop_long()?;
    let fd_value = parameters.pop()?;
    let vm = thread.vm()?;
    let fd = file_descriptor_from_java_object(&vm, &fd_value)?;

    let count = usize::try_from(count)?;
    let data = vm.native_memory().read_bytes(address, count);

    if append {
        let _ = managed_files::seek(vm.file_handles(), fd, SeekFrom::End(0)).await;
    }

    match managed_files::write(vm.file_handles(), fd, &data).await {
        Ok(n) => Ok(Some(Value::Int(i32::try_from(n)?))),
        Err(error) => {
            Err(JavaError::IoException(format!("FileDispatcherImpl.write0: {error}")).into())
        }
    }
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "sun/nio/ch/FileDispatcherImpl.writev0(Ljava/io/FileDescriptor;JIZ)J",
    Any
)]
pub async fn writev0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let append = parameters.pop_bool()?;
    let count = parameters.pop_int()?;
    let address = parameters.pop_long()?;
    let fd_value = parameters.pop()?;
    let vm = thread.vm()?;
    let fd = file_descriptor_from_java_object(&vm, &fd_value)?;

    let native_memory = vm.native_memory();
    let file_handles = vm.file_handles();
    let mut chunks = Vec::new();

    for i in 0..count {
        let iov_offset = i64::from(i) * 16;
        let iov_base = native_memory
            .read_i64(address + iov_offset)
            .ok_or_else(|| InternalError("writev0: bad iov_base".to_string()))?;
        let iov_len = native_memory
            .read_i64(address + iov_offset + 8)
            .ok_or_else(|| InternalError("writev0: bad iov_len".to_string()))?;
        let len = usize::try_from(iov_len)?;
        if len > 0 {
            chunks.push(native_memory.read_bytes(iov_base, len));
        }
    }

    if chunks.is_empty() {
        return Ok(Some(Value::Long(0)));
    }

    if append {
        let _ = managed_files::seek(file_handles, fd, SeekFrom::End(0)).await;
    }

    let n = managed_files::writev(file_handles, fd, chunks)
        .await
        .map_err(|e| JavaError::IoException(format!("writev0: {e}")))?;

    Ok(Some(Value::Long(i64::try_from(n)?)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_family = "unix")]
    #[tokio::test]
    async fn test_can_transfer_to_from_overlapped_map_0() {
        let (_vm, thread) = crate::test::java17_thread().await.expect("thread");
        let result = can_transfer_to_from_overlapped_map_0(thread, Parameters::default());
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_close_0() {
        let (_vm, thread) = crate::test::java17_thread().await.expect("thread");
        let result = close_0(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[cfg(target_family = "unix")]
    #[tokio::test]
    async fn test_close_int_fd() {
        let (_vm, thread) = crate::test::java17_thread().await.expect("thread");
        let params = Parameters::new(vec![Value::Int(-1)]);
        let result = close_int_fd(thread, params).await;
        assert!(result.is_ok());
    }

    #[cfg(target_family = "unix")]
    #[tokio::test]
    async fn test_dup_0() {
        let (_vm, thread) = crate::test::java17_thread().await.expect("thread");
        let result = dup_0(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[cfg(target_family = "unix")]
    #[tokio::test]
    async fn test_dup_0_replaces_datagram_socket_before_donor_closes() -> Result<()> {
        use crate::java::io::socketfiledescriptor::{get_fd, set_fd};
        use ristretto_types::handles::{SocketHandle, SocketType};
        use std::io::Read;
        use std::net::UdpSocket;
        use std::time::Duration;

        let (vm, thread) = crate::test::java17_thread().await?;
        let source = thread.object("java/io/FileDescriptor", "", &[]).await?;
        let target = thread.object("java/io/FileDescriptor", "", &[]).await?;
        let source_fd = vm.next_nio_fd();
        let target_fd = vm.next_nio_fd();
        set_fd(&source, source_fd)?;
        set_fd(&target, target_fd)?;

        let donor = UdpSocket::bind("127.0.0.1:0")?;
        let address = donor.local_addr()?;
        donor.set_read_timeout(Some(Duration::from_secs(2)))?;
        let mut donor_handle = SocketHandle::new(SocketType::Raw(donor.into()));
        donor_handle.timeout = Some(Duration::from_secs(2));
        vm.socket_handles().insert(source_fd, donor_handle).await?;
        let original = UdpSocket::bind("127.0.0.1:0")?;
        let original_address = original.local_addr()?;
        let original_handle = SocketHandle::new(SocketType::Raw(original.into()));
        let original_lifecycle = original_handle.lifecycle.clone();
        vm.socket_handles()
            .insert(target_fd, original_handle)
            .await?;

        let parameters = Parameters::new(vec![source.clone(), target.clone()]);
        dup_0(thread.clone(), parameters).await?;
        assert_eq!(get_fd(&target)?, target_fd);
        assert_eq!(get_fd(&source)?, source_fd);
        assert!(original_lifecycle.is_closed());
        let sender = UdpSocket::bind(original_address)?;
        let donor_handle = vm.socket_handles().get(&source_fd).await.expect("donor");
        assert!(!donor_handle.lifecycle.is_closed());
        drop(donor_handle);
        close_0(thread, Parameters::new(vec![source])).await?;
        assert!(vm.socket_handles().get(&source_fd).await.is_none());
        sender.send_to(b"packet", address)?;
        let replacement = vm
            .socket_handles()
            .get(&target_fd)
            .await
            .expect("replacement");
        assert_eq!(replacement.timeout, Some(Duration::from_secs(2)));
        assert!(!replacement.lifecycle.is_closed());
        let mut bytes = [0; 6];
        let mut socket = replacement.socket_type.as_raw().expect("datagram socket");
        assert_eq!(socket.read(&mut bytes)?, bytes.len());
        assert_eq!(&bytes, b"packet");
        Ok(())
    }

    #[cfg(not(target_os = "linux"))]
    #[tokio::test]
    async fn test_force_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = force_0(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[cfg(target_family = "unix")]
    #[tokio::test]
    async fn test_init() -> Result<()> {
        let (_vm, thread) = crate::test::java17_thread().await?;
        let result = init(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_init_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = init_0(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_lock_0() {
        let (_vm, thread) = crate::test::java17_thread().await.expect("thread");
        let result = lock_0(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[cfg(target_family = "unix")]
    #[tokio::test]
    async fn test_pre_close_0() {
        let (_vm, thread) = crate::test::java17_thread().await.expect("thread");
        let result = pre_close_0(thread, Parameters::default()).await;
        assert!(result.is_ok());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn pre_close_sends_eof_after_the_peer_half_closes() -> Result<()> {
        use crate::java::io::socketfiledescriptor::set_fd;
        use ristretto_types::handles::{SocketHandle, SocketType};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let (vm, thread) = crate::test::java8_thread().await?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let (mut peer, (mut server, _)) = tokio::try_join!(
            tokio::net::TcpStream::connect(listener.local_addr()?),
            listener.accept()
        )?;
        peer.shutdown().await?;
        let mut byte = [0];
        assert_eq!(server.read(&mut byte).await?, 0);
        server.write_all(b"reply").await?;
        let fd = vm.next_nio_fd();
        vm.socket_handles()
            .insert(
                fd,
                SocketHandle::new(SocketType::TcpStream(Arc::new(server))),
            )
            .await?;
        let descriptor = thread
            .object("java.io.FileDescriptor", "", &[] as &[Value])
            .await?;
        set_fd(&descriptor, fd)?;
        pre_close_0(thread, Parameters::new(vec![descriptor])).await?;
        let mut reply = Vec::new();
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            peer.read_to_end(&mut reply),
        )
        .await
        .map_err(std::io::Error::other)??;
        assert_eq!(reply, b"reply");
        assert!(vm.socket_handles().remove(&fd).await.is_some());
        Ok(())
    }

    #[tokio::test]
    async fn test_pread_0() {
        let (_vm, thread) = crate::test::java17_thread().await.expect("thread");
        let result = pread_0(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_pwrite_0() {
        let (_vm, thread) = crate::test::java17_thread().await.expect("thread");
        let result = pwrite_0(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_read_0() {
        let (_vm, thread) = crate::test::java17_thread().await.expect("thread");
        let result = read_0(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_readv_0() {
        let (_vm, thread) = crate::test::java17_thread().await.expect("thread");
        let result = readv_0(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_release_0() {
        let (_vm, thread) = crate::test::java17_thread().await.expect("thread");
        let result = release_0(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_seek_0() {
        let (_vm, thread) = crate::test::java17_thread().await.expect("thread");
        let result = seek_0(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[cfg(target_family = "unix")]
    #[tokio::test]
    async fn test_set_direct_0() {
        let (_vm, thread) = crate::test::java17_thread().await.expect("thread");
        let result = set_direct_0(thread, Parameters::default()).expect("set_direct_0");
        assert_eq!(result, Some(Value::Int(-1)));
    }

    #[tokio::test]
    async fn test_size_0() {
        let (_vm, thread) = crate::test::java17_thread().await.expect("thread");
        let result = size_0(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_transfer_to_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = transfer_to_0(thread, Parameters::default()).unwrap();
        assert_eq!(result, Some(Value::Long(-4)));
    }

    #[tokio::test]
    async fn test_truncate_0() {
        let (_vm, thread) = crate::test::java17_thread().await.expect("thread");
        let result = truncate_0(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[cfg(target_family = "unix")]
    #[tokio::test]
    async fn test_write_0() {
        let (_vm, thread) = crate::test::java17_thread().await.expect("thread");
        let result = write_0(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[cfg(target_family = "unix")]
    #[tokio::test]
    async fn test_writev_0() {
        let (_vm, thread) = crate::test::java17_thread().await.expect("thread");
        let result = writev_0(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_allocation_granularity0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = allocation_granularity0(thread, Parameters::default());
        assert_eq!(Some(Value::Long(65536)), result.unwrap());
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_available0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = available0(thread, Parameters::new(vec![Value::Object(None)])).await;
        assert!(result.is_err());
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_close_by_handle() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = close_by_handle(thread, Parameters::new(vec![Value::Long(-1)]))
            .await
            .expect("close_by_handle");
        assert_eq!(result, None);
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_duplicate_handle() -> Result<()> {
        use ristretto_types::handles::FileHandle;

        let (vm, thread) = crate::test::thread().await?;
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("duplicate-handle");
        let file = tokio::fs::File::create(path).await?;
        let original = 42;
        vm.file_handles()
            .insert(original, FileHandle::from((file, false)))
            .await?;

        let result = duplicate_handle(thread, Parameters::new(vec![Value::Long(original)])).await?;
        let Some(Value::Long(duplicate)) = result else {
            return Err(InternalError(
                "duplicateHandle returned no handle".to_string(),
            ));
        };
        assert_ne!(original, duplicate);
        assert!(vm.file_handles().get(&duplicate).await.is_some());
        managed_files::close(vm.file_handles(), original).await;
        managed_files::close(vm.file_handles(), duplicate).await;
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_is_other0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = is_other0(thread, Parameters::new(vec![Value::Object(None)])).await;
        assert!(result.is_err());
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_map0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = map0(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Int(0),
                Value::Long(0),
                Value::Long(0),
                Value::from(false),
            ]),
        )
        .await;
        assert!(result.is_err());
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_max_direct_transfer_size0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = max_direct_transfer_size0(thread, Parameters::default());
        assert_eq!(Some(Value::Int(i32::MAX)), result.unwrap());
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_set_direct0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = set_direct0(
            thread,
            Parameters::new(vec![Value::Object(None), Value::Object(None)]),
        )
        .expect("set_direct0");
        assert_eq!(result, Some(Value::Int(-1)));
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_transfer_from0_zero_count() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = transfer_from0(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Long(0),
                Value::Long(0),
                Value::from(false),
            ]),
        )
        .await;
        // With null FileDescriptor objects, file_descriptor_from_java_object
        // returns an error before count==0 is checked.
        assert!(result.is_err());
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_unmap0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = unmap0(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0)]),
        )
        .await
        .expect("unmap0");
        assert_eq!(result, Some(Value::Int(0)));
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_write0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = write0(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(0),
                Value::Int(0),
                Value::from(false),
            ]),
        )
        .await;
        assert!(result.is_err());
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_writev0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = writev0(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(0),
                Value::Int(0),
                Value::from(false),
            ]),
        )
        .await;
        assert!(result.is_err());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_transfer_from0_linux_ge_v21() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = transfer_from0(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Long(0),
                Value::Long(0),
                Value::from(false),
            ]),
        )
        .await;
        assert!(result.is_err());
    }
}
