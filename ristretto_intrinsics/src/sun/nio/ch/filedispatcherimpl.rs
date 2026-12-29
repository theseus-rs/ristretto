use crate::bounds;
use crate::java::io::filedescriptor::file_descriptor_from_java_object;
#[cfg(target_os = "windows")]
use crate::java::nio::mapped_regions::MapMode;
use crate::java::nio::mapped_regions::MappedRegions;
#[cfg(target_os = "windows")]
use crate::java::nio::os_mapping;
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
    #[cfg(windows)]
    if error.kind() == std::io::ErrorKind::Interrupted {
        return Ok(-3);
    }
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

pub(super) async fn force_channel<T: Thread, V: VM>(
    thread: &T,
    vm: &V,
    fd: i64,
    metadata: bool,
) -> Result<Option<Value>> {
    let force = async {
        if metadata {
            managed_files::sync_all(vm, fd).await
        } else {
            managed_files::sync_data(vm, fd).await
        }
    };
    match super::channel_io(thread, fd, force).await {
        Ok(()) => Ok(Some(Value::Int(0))),
        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {
            Ok(Some(Value::Int(super::IOS_INTERRUPTED)))
        }
        Err(error) => Err(JavaError::IoException(format!("force0: {error}")).into()),
    }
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
    if fd > 2 {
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
    managed_files::stdio::check_close(&*vm, fd)?;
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
    if fd > 2 {
        let _ = super::posix::close_descriptor(&*vm, fd)?;
    }
    #[cfg(not(target_family = "wasm"))]
    vm.socket_handles().remove(&fd).await;
    managed_files::stdio::check_close(&*vm, i64::from(fd))?;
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

    let new_fd = managed_files::try_clone(&*vm, i64::from(src_fd))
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
    let meta_data = parameters.pop_int()? != 0;
    let fd_value = parameters.pop()?;
    let vm = thread.vm()?;
    let fd = file_descriptor_from_java_object(&vm, &fd_value)?;
    if let Ok(regions) = vm.resource_manager().get_or_init(MappedRegions::new) {
        for (address, region) in regions.writable_entries_for_fd(fd) {
            #[cfg(not(target_family = "wasm"))]
            if vm.native_memory().is_external_backing(address) {
                continue;
            }
            let bytes = vm.native_memory().read_bytes(address, region.length);
            let _ = regions.write_back(address, &bytes, region.position).await;
        }
    }
    force_channel(&*thread, &*vm, fd, meta_data).await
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
    let meta_data = parameters.pop_int()? != 0;
    let fd_value = parameters.pop()?;
    let vm = thread.vm()?;
    let fd = file_descriptor_from_java_object(&vm, &fd_value)?;
    if let Ok(regions) = vm.resource_manager().get_or_init(MappedRegions::new) {
        for (address, region) in regions.writable_entries_for_fd(fd) {
            #[cfg(not(target_family = "wasm"))]
            if vm.native_memory().is_external_backing(address) {
                continue;
            }
            let bytes = vm.native_memory().read_bytes(address, region.length);
            let _ = regions.write_back(address, &bytes, region.position).await;
        }
    }
    force_channel(&*thread, &*vm, fd, meta_data).await
}

#[cfg(not(target_os = "windows"))]
#[intrinsic_method("sun/nio/ch/FileDispatcherImpl.init()V", LessThanOrEqual(JAVA_17))]
pub fn init<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method("sun/nio/ch/FileDispatcherImpl.init0()V", GreaterThanOrEqual(JAVA_21))]
pub fn init_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

// FileChannelImpl registers the range before calling lock0, then calls
// release0 *before* signalling waiting threads on close. Track pending stdio
// lock loops so release0 cancels them and prevents a late acquisition from
// outliving close on Unix or failing UnlockFileEx on Windows.
#[cfg(any(unix, windows))]
type PendingLockMap =
    std::collections::HashMap<(i64, u64, u64), Vec<Arc<std::sync::atomic::AtomicBool>>>;

#[cfg(any(unix, windows))]
#[derive(Default)]
struct PendingStdioLocks(parking_lot::Mutex<PendingLockMap>);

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
    let value = {
        use std::sync::atomic::{AtomicBool, Ordering};

        let position = u64::try_from(pos)
            .map_err(|_| InternalError("lock0: negative position".to_string()))?;
        let length =
            u64::try_from(size).map_err(|_| InternalError("lock0: negative size".to_string()))?;
        // Neither blocking F_SETLKW nor LockFileEx observes VM signals.
        // Retry nonblocking requests so close cannot leave a lock behind.
        let interruptible = blocking && (0..=2).contains(&fd);
        let pending = if interruptible {
            let pending = vm
                .resource_manager()
                .get_or_init(PendingStdioLocks::default)?;
            let cancelled = Arc::new(AtomicBool::new(false));
            pending
                .0
                .lock()
                .entry((fd, position, length))
                .or_default()
                .push(cancelled.clone());
            Some((pending, cancelled))
        } else {
            None
        };
        let result = async {
            loop {
                if interruptible
                    && (pending
                        .as_ref()
                        .is_some_and(|(_, cancelled)| cancelled.load(Ordering::Acquire))
                        || super::nativethread::take_signal(&*thread)?)
                {
                    break Ok::<_, ristretto_types::Error>(2); // FileDispatcher.INTERRUPTED
                }
                let result = managed_files::lock_range(
                    &*vm,
                    fd,
                    position,
                    length,
                    shared,
                    blocking && !interruptible,
                )
                .await
                .map_err(|e| JavaError::IoException(format!("lock0: {e}")))?;
                if result != -1 || !interruptible {
                    break Ok(result);
                }
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
        }
        .await;
        if let Some((pending, cancelled)) = pending {
            {
                let mut map = pending.0.lock();
                if let Some(entries) = map.get_mut(&(fd, position, length)) {
                    entries.retain(|entry| !Arc::ptr_eq(entry, &cancelled));
                    if entries.is_empty() {
                        map.remove(&(fd, position, length));
                    }
                }
            }
            if cancelled.load(Ordering::Acquire) {
                if matches!(result, Ok(0)) {
                    managed_files::unlock_range(&*vm, fd, position, length)
                        .await
                        .map_err(|e| JavaError::IoException(format!("release0: {e}")))?;
                }
                return Ok(Some(Value::Int(2)));
            }
        }
        result?
    };
    #[cfg(not(any(target_family = "unix", target_os = "windows")))]
    let value = managed_files::lock(&*vm, fd, shared, blocking)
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
    let n = managed_files::read_at(&*vm, fd, &mut buf, offset)
        .await
        .map_err(|e| JavaError::IoException(format!("pread0: {e}")))?;

    if n > 0 {
        let bytes = bounds::range_to(&buf, ..n, "pread0")?;
        crate::foreign_memory::write_bytes(vm.native_memory(), address, bytes)?;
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
    let data = crate::foreign_memory::read_bytes(vm.native_memory(), address, count)?;
    let offset = u64::try_from(position)
        .map_err(|_| InternalError("pwrite0: negative position".to_string()))?;
    let n = managed_files::write_at(&*vm, fd, &data, offset)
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

    match super::channel_io(&*thread, fd, managed_files::read(&*vm, fd, &mut buf)).await {
        Ok(n) => {
            if n > 0 {
                let bytes = bounds::range_to(&buf, ..n, "read0")?;
                crate::foreign_memory::write_bytes(vm.native_memory(), address, bytes)?;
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

    let entries = super::iovec::parse_iovecs(native_memory, address, count)?;
    let mut chunks = Vec::with_capacity(entries.len());
    let mut iov_bases = Vec::with_capacity(entries.len());
    for (base, len) in entries {
        if len > 0 {
            chunks.push(vec![0u8; len]);
            iov_bases.push(base);
        }
    }

    if chunks.is_empty() {
        return Ok(Some(Value::Long(0)));
    }

    let (n, returned_chunks) =
        match super::channel_io(&*thread, fd, managed_files::readv(&*vm, fd, chunks)).await {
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
        crate::foreign_memory::write_bytes(native_memory, *base, bytes)?;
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

    #[cfg(any(unix, windows))]
    {
        let position = u64::try_from(pos)
            .map_err(|_| InternalError("release0: negative position".to_string()))?;
        let length = u64::try_from(size)
            .map_err(|_| InternalError("release0: negative size".to_string()))?;
        if let Some(pending) = vm.resource_manager().get::<PendingStdioLocks>()
            && let Some(entries) = pending.0.lock().remove(&(fd, position, length))
        {
            for entry in entries {
                entry.store(true, std::sync::atomic::Ordering::Release);
            }
            return Ok(None);
        }
        managed_files::unlock_range(&*vm, fd, position, length)
            .await
            .map_err(|e| JavaError::IoException(format!("release0: {e}")))?;
    }
    #[cfg(not(any(target_family = "unix", target_os = "windows")))]
    managed_files::unlock(&*vm, fd)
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
        managed_files::seek(&*vm, fd, SeekFrom::Current(0))
            .await
            .map_err(|e| JavaError::IoException(format!("seek0: {e}")))?
    } else {
        let offset = u64::try_from(pos)
            .map_err(|_| InternalError("seek0: negative position".to_string()))?;
        managed_files::seek(&*vm, fd, SeekFrom::Start(offset))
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
    let size = managed_files::size(&*vm, fd)
        .await
        .map_err(|e| JavaError::IoException(format!("size0: {e}")))?;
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
pub async fn transfer_to_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    if parameters.is_empty() {
        return Ok(Some(Value::Long(-4)));
    }
    let _append = parameters.pop_bool()?;
    // JDK 21 disables direct transfers to *all* files after one unsupported
    // file target. On Unix managed files already carry O_APPEND, so use the
    // same direct path as JDK 17. Keep Java's append-aware fallback elsewhere.
    let destination = parameters.pop()?;
    let vm = thread.vm()?;
    let fd = file_descriptor_from_java_object(&vm, &destination)?;
    let direct_files = cfg!(unix) && vm.java_class_file_version() == &JAVA_21;
    if !direct_files && (!matches!(fd, 1 | 2) || vm.file_handles().get(&fd).await.is_some()) {
        return Ok(Some(Value::Long(-6)));
    }
    parameters.push(destination);
    super::filechannelimpl::transfer_to_0(thread, parameters).await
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
    managed_files::set_len(&*vm, fd, size)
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

#[cfg(not(target_os = "windows"))]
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

    #[cfg(target_family = "unix")]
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
    let data = crate::foreign_memory::read_bytes(
        vm.native_memory(),
        address,
        super::write_size(fd, count),
    )?;

    match super::channel_io(&*thread, fd, managed_files::write(&*vm, fd, &data)).await {
        Ok(n) => Ok(Some(Value::Int(i32::try_from(n)?))),
        Err(error) => Ok(Some(Value::Int(i32::try_from(io_status(
            "FileDispatcherImpl.write0",
            &error,
        )?)?))),
    }
}

#[cfg(not(target_os = "windows"))]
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

    #[cfg(target_family = "unix")]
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
    let mut entries = super::iovec::parse_iovecs(native_memory, address, count)?;
    super::limit_write_iovecs(fd, &mut entries);
    let mut chunks = Vec::with_capacity(entries.len());
    for (base, len) in entries {
        if len != 0 {
            chunks.push(crate::foreign_memory::read_bytes(native_memory, base, len)?);
        }
    }

    if chunks.is_empty() {
        return Ok(Some(Value::Long(0)));
    }

    let n = match super::channel_io(&*thread, fd, managed_files::writev(&*vm, fd, chunks)).await {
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
    let granularity = i64::try_from(os_mapping::allocation_granularity()).unwrap_or(65536);
    Ok(Some(Value::Long(granularity)))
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
    let result = managed_files::available(&*vm, fd)
        .await
        .map_err(|e| JavaError::IoException(format!("available0: {e}")))?;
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
    managed_files::stdio::check_close(&*vm, handle)?;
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
    let duplicate = managed_files::try_clone(&*vm, handle)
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
    let is_other = managed_files::is_other(&*vm, fd)
        .await
        .map_err(|e| JavaError::IoException(format!("isOther0: {e}")))?;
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
    let file_handles = vm.file_handles();
    let mode = MapMode::from_int(prot).unwrap_or(MapMode::ReadOnly);
    let path = path_for_fd(file_handles, fd).await;
    let regions = vm.resource_manager().get_or_init(MappedRegions::new)?;
    let address = regions
        .map_file(&*vm, fd, mode, position, len, None, path)
        .await?;
    Ok(Some(Value::Long(address)))
}

#[cfg(target_os = "windows")]
#[expect(unsafe_code)]
async fn path_for_fd(
    file_handles: &ristretto_types::handles::FileHandleManager,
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
    parameters: Parameters,
) -> Result<Option<Value>> {
    transfer_from0_inner(thread, parameters).await
}

#[cfg(all(test, unix, not(target_os = "linux")))]
async fn transfer_from0<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    transfer_from0_inner(thread, parameters).await
}

#[cfg(any(target_os = "linux", all(test, unix)))]
async fn transfer_from0_inner<T: Thread + 'static>(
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
    let offset = if append {
        None
    } else {
        Some(
            u64::try_from(position)
                .map_err(|_| InternalError("transferFrom0: negative position".to_string()))?,
        )
    };
    let mut buf = super::transfer_buffer(count)?;
    let result = if managed_files::is_regular_file(&*vm, src_fd).await {
        let channel_fd = if (0..=2).contains(&src_fd) {
            src_fd
        } else {
            dst_fd
        };
        super::channel_io(
            &*thread,
            channel_fd,
            managed_files::transfer_regular(&*vm, src_fd, dst_fd, buf, offset),
        )
        .await
    } else {
        // An opaque reader has no seek operation. Reserve its bytes until
        // the positional write reports how many of them actually arrived.
        let input = if src_fd == 0 && vm.is_stdin_redirected() {
            Some(
                vm.resource_manager()
                    .get_or_init(super::interruptible::InputWorker::default)?,
            )
        } else {
            None
        };
        let transfer = async {
            let mut pending = if let Some(input) = &input {
                Some(super::channel_io(&*thread, src_fd, input.fill(vm.stdin(), buf.len())).await?)
            } else {
                None
            };
            let bytes = if let Some(input) = pending.as_mut() {
                input.bytes(buf.len())?
            } else {
                let n = super::channel_io(
                    &*thread,
                    src_fd,
                    managed_files::read(&*vm, src_fd, &mut buf),
                )
                .await?;
                buf.get(..n)
                    .ok_or_else(|| std::io::Error::other("invalid transfer count"))?
            };
            if bytes.is_empty() {
                return Ok(0);
            }
            let pos = match offset {
                Some(pos) => pos,
                None => managed_files::size(&*vm, dst_fd).await?,
            };
            let written = super::channel_io(
                &*thread,
                dst_fd,
                managed_files::write_at(&*vm, dst_fd, bytes, pos),
            )
            .await?;
            if written == 0 {
                return Err(std::io::ErrorKind::WriteZero.into());
            }
            if let Some(mut pending) = pending {
                pending.consume(written);
            }
            Ok(written)
        };
        transfer.await
    };
    let status = match result {
        Ok(0) => -1, // IOStatus.EOF
        Ok(n) => i64::try_from(n)?,
        Err(error) => io_status("transferFrom0", &error)?,
    };
    Ok(Some(Value::Long(status)))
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
    let data = crate::foreign_memory::read_bytes(
        vm.native_memory(),
        address,
        super::write_size(fd, count),
    )?;

    if append {
        let _ = managed_files::seek(&*vm, fd, SeekFrom::End(0)).await;
    }

    match super::channel_io(&*thread, fd, managed_files::write(&*vm, fd, &data)).await {
        Ok(n) => Ok(Some(Value::Int(i32::try_from(n)?))),
        Err(error) => Ok(Some(Value::Int(i32::try_from(io_status(
            "FileDispatcherImpl.write0",
            &error,
        )?)?))),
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
    let mut entries = super::iovec::parse_iovecs(native_memory, address, count)?;
    super::limit_write_iovecs(fd, &mut entries);
    let mut chunks = Vec::with_capacity(entries.len());
    for (base, len) in entries {
        if len != 0 {
            chunks.push(crate::foreign_memory::read_bytes(native_memory, base, len)?);
        }
    }

    if chunks.is_empty() {
        return Ok(Some(Value::Long(0)));
    }

    if append {
        let _ = managed_files::seek(&*vm, fd, SeekFrom::End(0)).await;
    }

    match super::channel_io(&*thread, fd, managed_files::writev(&*vm, fd, chunks)).await {
        Ok(n) => Ok(Some(Value::Long(i64::try_from(n)?))),
        Err(error) => Ok(Some(Value::Long(io_status(
            "FileDispatcherImpl.writev0",
            &error,
        )?))),
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod stdio_tests;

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
        let result = transfer_to_0(thread, Parameters::default()).await.unwrap();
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

    #[cfg(not(target_family = "wasm"))]
    pub(super) async fn make_stdio_fd<T: Thread + 'static>(
        thread: &Arc<T>,
        fd: i32,
    ) -> Result<Value> {
        use ristretto_classloader::{Object, Reference};

        let vm = thread.vm()?;
        let class = thread.class("java/io/FileDescriptor").await?;
        let mut object = Object::new(class)?;
        object.set_value("fd", Value::Int(fd))?;
        object.set_value("handle", Value::Long(i64::from(fd)))?;
        Ok(Value::new_object(
            vm.garbage_collector(),
            Reference::Object(object),
        ))
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn test_stdio_query_and_read_intrinsics_redirected_java17() -> Result<()> {
        let (vm, thread, _stdio) = crate::test::version_thread_with_stdio(
            ristretto_classloader::JAVA_17_VERSION,
            b"abcDEF".to_vec(),
        )
        .await?;

        let stdin_fd = make_stdio_fd(&thread, 0).await?;
        let stdout_fd = make_stdio_fd(&thread, 1).await?;
        let stderr_fd = make_stdio_fd(&thread, 2).await?;

        for fd in [&stdin_fd, &stdout_fd, &stderr_fd] {
            for meta in [0, 1] {
                #[cfg(not(target_os = "linux"))]
                let res = force_0(
                    thread.clone(),
                    Parameters::new(vec![fd.clone(), Value::Int(meta)]),
                )
                .await?;
                #[cfg(target_os = "linux")]
                let res = force_0_linux(
                    thread.clone(),
                    Parameters::new(vec![fd.clone(), Value::Int(meta)]),
                )
                .await?;
                assert_eq!(Some(Value::Int(0)), res);
            }
        }

        let size_res = size_0(thread.clone(), Parameters::new(vec![stdin_fd.clone()])).await;
        #[cfg(not(target_os = "windows"))]
        assert_eq!(Some(Value::Long(0)), size_res?);
        #[cfg(target_os = "windows")]
        crate::test::assert_stdio_io_exception("size_0", size_res);

        let read_addr = vm.native_memory().allocate(3).expect("read buf");
        let n = read_0(
            thread.clone(),
            Parameters::new(vec![
                stdin_fd.clone(),
                Value::Long(read_addr),
                Value::Int(3),
            ]),
        )
        .await?;
        assert_eq!(Some(Value::Int(3)), n);
        assert_eq!(vm.native_memory().read_bytes(read_addr, 3), b"abc");

        let v1 = vm.native_memory().allocate(1).expect("v1");
        let v2 = vm.native_memory().allocate(2).expect("v2");
        let mut iov_bytes = Vec::new();
        for word in [usize::try_from(v1)?, 1usize, usize::try_from(v2)?, 2usize] {
            iov_bytes.extend_from_slice(&word.to_ne_bytes());
        }
        let iov_addr = vm
            .native_memory()
            .allocate(iov_bytes.len())
            .expect("iov table");
        vm.native_memory().write_bytes(iov_addr, &iov_bytes);
        let nv = readv_0(
            thread,
            Parameters::new(vec![stdin_fd, Value::Long(iov_addr), Value::Int(2)]),
        )
        .await?;
        assert_eq!(Some(Value::Long(3)), nv);
        assert_eq!(vm.native_memory().read_bytes(v1, 1), b"D");
        assert_eq!(vm.native_memory().read_bytes(v2, 2), b"EF");
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn test_stdio_write_intrinsics_redirected_java17() -> Result<()> {
        let (vm, thread, (stdout_buf, stderr_buf)) =
            crate::test::version_thread_with_stdio(ristretto_classloader::JAVA_17_VERSION, vec![])
                .await?;

        let stdout_fd = make_stdio_fd(&thread, 1).await?;
        let stderr_fd = make_stdio_fd(&thread, 2).await?;
        let out_addr = vm.native_memory().allocate(2).expect("out buf");
        vm.native_memory().write_bytes(out_addr, b"hi");
        let err_addr = vm.native_memory().allocate(2).expect("err buf");
        vm.native_memory().write_bytes(err_addr, b"er");

        #[cfg(target_family = "unix")]
        {
            assert_eq!(
                Some(Value::Int(2)),
                write_0(
                    thread.clone(),
                    Parameters::new(vec![
                        stdout_fd.clone(),
                        Value::Long(out_addr),
                        Value::Int(2),
                    ]),
                )
                .await?
            );
            assert_eq!(
                Some(Value::Int(2)),
                write_0(
                    thread.clone(),
                    Parameters::new(vec![stderr_fd, Value::Long(err_addr), Value::Int(2)]),
                )
                .await?
            );

            let w1 = vm.native_memory().allocate(1).expect("w1");
            let w2 = vm.native_memory().allocate(1).expect("w2");
            vm.native_memory().write_bytes(w1, b"!");
            vm.native_memory().write_bytes(w2, b"?");
            let mut wiov_bytes = Vec::new();
            for word in [usize::try_from(w1)?, 1usize, usize::try_from(w2)?, 1usize] {
                wiov_bytes.extend_from_slice(&word.to_ne_bytes());
            }
            let wiov_addr = vm
                .native_memory()
                .allocate(wiov_bytes.len())
                .expect("wiov table");
            vm.native_memory().write_bytes(wiov_addr, &wiov_bytes);
            assert_eq!(
                Some(Value::Long(2)),
                writev_0(
                    thread,
                    Parameters::new(vec![stdout_fd, Value::Long(wiov_addr), Value::Int(2)]),
                )
                .await?
            );
            assert_eq!(*stdout_buf.lock().await, b"hi!?");
            assert_eq!(*stderr_buf.lock().await, b"er");
        }

        #[cfg(target_os = "windows")]
        {
            assert_eq!(
                Some(Value::Int(2)),
                write0(
                    thread.clone(),
                    Parameters::new(vec![
                        stdout_fd,
                        Value::Long(out_addr),
                        Value::Int(2),
                        Value::from(false),
                    ]),
                )
                .await?
            );
            assert_eq!(
                Some(Value::Int(2)),
                write0(
                    thread,
                    Parameters::new(vec![
                        stderr_fd,
                        Value::Long(err_addr),
                        Value::Int(2),
                        Value::from(false),
                    ]),
                )
                .await?
            );
            assert_eq!(*stdout_buf.lock().await, b"hi");
            assert_eq!(*stderr_buf.lock().await, b"er");
        }

        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn test_stdio_unsupported_intrinsics_redirected_java17() -> Result<()> {
        let (vm, thread, _stdio) = crate::test::version_thread_with_stdio(
            ristretto_classloader::JAVA_17_VERSION,
            b"abc".to_vec(),
        )
        .await?;

        let stdin_fd = make_stdio_fd(&thread, 0).await?;
        let stdout_fd = make_stdio_fd(&thread, 1).await?;
        let buf_addr = vm.native_memory().allocate(3).expect("buf");
        vm.native_memory().write_bytes(buf_addr, b"hi!");

        let lock_params = Parameters::new(vec![
            stdout_fd.clone(),
            Value::Int(0),
            Value::Long(0),
            Value::Long(10),
            Value::Int(0),
        ]);
        crate::test::assert_stdio_io_exception("lock_0", lock_0(thread.clone(), lock_params).await);
        let rel_params = Parameters::new(vec![stdout_fd.clone(), Value::Long(0), Value::Long(10)]);
        crate::test::assert_stdio_io_exception(
            "release_0",
            release_0(thread.clone(), rel_params).await,
        );
        let pread_params = Parameters::new(vec![
            stdin_fd.clone(),
            Value::Long(buf_addr),
            Value::Int(3),
            Value::Long(0),
        ]);
        crate::test::assert_stdio_io_exception(
            "pread_0",
            pread_0(thread.clone(), pread_params).await,
        );
        let pwrite_params = Parameters::new(vec![
            stdout_fd.clone(),
            Value::Long(buf_addr),
            Value::Int(2),
            Value::Long(0),
        ]);
        crate::test::assert_stdio_io_exception(
            "pwrite_0",
            pwrite_0(thread.clone(), pwrite_params).await,
        );
        let seek_params = Parameters::new(vec![stdin_fd.clone(), Value::Long(-1)]);
        crate::test::assert_stdio_io_exception("seek_0", seek_0(thread.clone(), seek_params).await);
        let trunc_params = Parameters::new(vec![stdout_fd.clone(), Value::Long(0)]);
        crate::test::assert_stdio_io_exception(
            "truncate_0",
            truncate_0(thread.clone(), trunc_params).await,
        );

        #[cfg(target_family = "unix")]
        {
            let dst_fd = make_stdio_fd(&thread, -1).await?;
            let dup_params = Parameters::new(vec![stdout_fd, dst_fd]);
            crate::test::assert_stdio_io_exception("dup_0", dup_0(thread, dup_params).await);
        }

        #[cfg(target_os = "windows")]
        {
            crate::test::assert_stdio_io_exception(
                "duplicate_handle",
                duplicate_handle(thread.clone(), Parameters::new(vec![Value::Long(1)])).await,
            );
            assert_eq!(
                Some(Value::Int(0)),
                available0(thread.clone(), Parameters::new(vec![stdin_fd.clone()])).await?
            );
            assert_eq!(
                Some(Value::Int(1)),
                is_other0(thread, Parameters::new(vec![stdin_fd])).await?
            );
        }

        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_transfer_from0_from_redirected_stdin() -> Result<()> {
        use ristretto_classloader::{Object, Reference};
        use ristretto_types::handles::{FileHandle, FileModeFlags};

        let (vm, thread, _stdio) = crate::test::version_thread_with_stdio(
            ristretto_classloader::JAVA_25_VERSION,
            b"stdin-transfer".to_vec(),
        )
        .await?;

        let temp = tempfile::NamedTempFile::new()?;
        let file = tokio::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(temp.path())
            .await?;
        let dst_num = i64::from(vm.next_nio_fd());
        vm.file_handles()
            .insert(dst_num, FileHandle::from((file, FileModeFlags::READ_WRITE)))
            .await?;

        let make_fd = |fd: i32| {
            let vm = vm.clone();
            let thread = thread.clone();
            async move {
                let class = thread.class("java/io/FileDescriptor").await?;
                let mut object = Object::new(class)?;
                object.set_value("fd", Value::Int(fd))?;
                object.set_value("handle", Value::Long(i64::from(fd)))?;
                Ok::<Value, ristretto_types::Error>(Value::new_object(
                    vm.garbage_collector(),
                    Reference::Object(object),
                ))
            }
        };

        let src_fd = make_fd(0).await?;
        let dst_fd = make_fd(i32::try_from(dst_num)?).await?;

        let transferred = transfer_from0(
            thread,
            Parameters::new(vec![
                src_fd,
                dst_fd,
                Value::Long(0),
                Value::Long(14),
                Value::from(false),
            ]),
        )
        .await?;
        assert_eq!(Some(Value::Long(14)), transferred);
        assert_eq!(std::fs::read(temp.path())?, b"stdin-transfer");
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_file_dispatcher_file_socket_dup_pread_iov_and_transfer_paths() -> Result<()> {
        use crate::java::io::socketfiledescriptor::set_fd;
        use ristretto_classloader::{Object, Reference};
        use ristretto_types::handles::{FileHandle, FileModeFlags, SocketHandle, SocketType};

        let (vm, thread) = crate::test::java17_thread().await?;
        let mem = vm.native_memory();
        let make_fd = |fd: i32| {
            let vm = vm.clone();
            let thread = thread.clone();
            async move {
                let class = thread.class("java/io/FileDescriptor").await?;
                let mut object = Object::new(class)?;
                object.set_value("fd", Value::Int(fd))?;
                object.set_value("handle", Value::Long(i64::from(fd)))?;
                Ok::<Value, ristretto_types::Error>(Value::new_object(
                    vm.garbage_collector(),
                    Reference::Object(object),
                ))
            }
        };

        let temp = tempfile::NamedTempFile::new_in(crate::properties::host_temp_dir())?;
        std::fs::write(temp.path(), b"abcdefgh")?;
        let file = tokio::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(temp.path())
            .await?;
        let fd_num = vm.next_nio_fd();
        vm.file_handles()
            .insert(
                i64::from(fd_num),
                FileHandle::from((file, FileModeFlags::READ_WRITE)),
            )
            .await?;
        let fd_obj = make_fd(fd_num).await?;
        let buf = mem.allocate(16).expect("buf");

        // pread_0: valid read, EOF read, and negative position error
        assert_eq!(
            pread_0(
                thread.clone(),
                Parameters::new(vec![
                    fd_obj.clone(),
                    Value::Long(buf),
                    Value::Int(4),
                    Value::Long(2)
                ]),
            )
            .await?,
            Some(Value::Int(4))
        );
        assert_eq!(mem.read_bytes(buf, 4), b"cdef");
        assert_eq!(
            pread_0(
                thread.clone(),
                Parameters::new(vec![
                    fd_obj.clone(),
                    Value::Long(buf),
                    Value::Int(4),
                    Value::Long(100)
                ]),
            )
            .await?,
            Some(Value::Int(-1))
        );
        assert!(
            pread_0(
                thread.clone(),
                Parameters::new(vec![
                    fd_obj.clone(),
                    Value::Long(buf),
                    Value::Int(4),
                    Value::Long(-1)
                ]),
            )
            .await
            .is_err()
        );
        // pwrite_0, lock_0, release_0, seek_0 negative-position errors
        assert!(
            pwrite_0(
                thread.clone(),
                Parameters::new(vec![
                    fd_obj.clone(),
                    Value::Long(buf),
                    Value::Int(4),
                    Value::Long(-1)
                ]),
            )
            .await
            .is_err()
        );
        assert!(
            lock_0(
                thread.clone(),
                Parameters::new(vec![
                    fd_obj.clone(),
                    Value::Int(0),
                    Value::Long(-1),
                    Value::Long(4),
                    Value::Int(0),
                ]),
            )
            .await
            .is_err()
        );
        assert!(
            release_0(
                thread.clone(),
                Parameters::new(vec![fd_obj.clone(), Value::Long(-1), Value::Long(4)]),
            )
            .await
            .is_err()
        );
        assert!(
            release_0(
                thread.clone(),
                Parameters::new(vec![fd_obj.clone(), Value::Long(0), Value::Long(-1)]),
            )
            .await
            .is_err()
        );
        assert!(
            seek_0(
                thread.clone(),
                Parameters::new(vec![fd_obj.clone(), Value::Long(-2)]),
            )
            .await
            .is_err()
        );

        // dup_0 on real file (success + non-object dst error)
        let dup_dst = make_fd(-1).await?;
        dup_0(
            thread.clone(),
            Parameters::new(vec![fd_obj.clone(), dup_dst.clone()]),
        )
        .await?;
        let dup_fd_num = dup_dst.as_object_ref()?.value("fd")?.as_i32()?;
        assert!(dup_fd_num > 0);
        let bad_dst =
            Value::try_new_object_async(vm.garbage_collector(), Reference::from(vec![0i8; 2]))
                .await?;
        assert!(
            dup_0(
                thread.clone(),
                Parameters::new(vec![fd_obj.clone(), bad_dst])
            )
            .await
            .is_err()
        );
        close_int_fd(
            thread.clone(),
            Parameters::new(vec![Value::Int(dup_fd_num)]),
        )
        .await?;

        // readv_0 / writev_0 with 0-len iovecs, multi-buffer partial read, EOF, and bad fd error
        let mut zero_iov = Vec::new();
        for w in [usize::try_from(buf)?, 0usize] {
            zero_iov.extend_from_slice(&w.to_ne_bytes());
        }
        let z_iov = mem.allocate(zero_iov.len()).expect("z_iov");
        mem.write_bytes(z_iov, &zero_iov);
        assert_eq!(
            readv_0(
                thread.clone(),
                Parameters::new(vec![fd_obj.clone(), Value::Long(z_iov), Value::Int(1)]),
            )
            .await?,
            Some(Value::Long(0))
        );
        assert_eq!(
            writev_0(
                thread.clone(),
                Parameters::new(vec![fd_obj.clone(), Value::Long(z_iov), Value::Int(1)]),
            )
            .await?,
            Some(Value::Long(0))
        );

        // 2-entry iovec reading 8-byte file (buffer1=8, buffer2=8 -> buffer2 hits remaining==0 break), then EOF
        let mut two_iov_b = Vec::new();
        for (base, len) in [
            (usize::try_from(buf)?, 8usize),
            (usize::try_from(buf)? + 8, 8usize),
        ] {
            two_iov_b.extend_from_slice(&base.to_ne_bytes());
            two_iov_b.extend_from_slice(&len.to_ne_bytes());
        }
        let t_iov = mem.allocate(two_iov_b.len()).expect("t_iov");
        mem.write_bytes(t_iov, &two_iov_b);
        assert_eq!(
            readv_0(
                thread.clone(),
                Parameters::new(vec![fd_obj.clone(), Value::Long(t_iov), Value::Int(2)]),
            )
            .await?,
            Some(Value::Long(8))
        );
        assert_eq!(
            readv_0(
                thread.clone(),
                Parameters::new(vec![fd_obj.clone(), Value::Long(t_iov), Value::Int(2)]),
            )
            .await?,
            Some(Value::Long(-1))
        );

        // truncate_0 success + bad fd errors for readv_0/writev_0/seek_0/size_0
        assert_eq!(
            truncate_0(
                thread.clone(),
                Parameters::new(vec![fd_obj.clone(), Value::Long(4)]),
            )
            .await?,
            Some(Value::Int(0))
        );
        let bad_fd = make_fd(999_777).await?;
        assert!(
            readv_0(
                thread.clone(),
                Parameters::new(vec![bad_fd.clone(), Value::Long(t_iov), Value::Int(1)])
            )
            .await
            .is_err()
        );
        assert!(
            writev_0(
                thread.clone(),
                Parameters::new(vec![bad_fd.clone(), Value::Long(t_iov), Value::Int(1)])
            )
            .await
            .is_err()
        );
        assert!(
            seek_0(
                thread.clone(),
                Parameters::new(vec![bad_fd.clone(), Value::Long(0)])
            )
            .await
            .is_err()
        );
        assert!(
            size_0(thread.clone(), Parameters::new(vec![bad_fd]))
                .await
                .is_err()
        );

        // Socket delegation in FileDispatcherImpl (read_0, readv_0, write_0, writev_0)
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let (cli, (srv, _)) = tokio::try_join!(
            tokio::net::TcpStream::connect(listener.local_addr()?),
            listener.accept()
        )?;
        let cfd = vm.next_nio_fd();
        let sfd = vm.next_nio_fd();
        vm.socket_handles()
            .insert(cfd, SocketHandle::new(SocketType::TcpStream(Arc::new(cli))))
            .await?;
        vm.socket_handles()
            .insert(sfd, SocketHandle::new(SocketType::TcpStream(Arc::new(srv))))
            .await?;
        let cfd_obj = make_fd(cfd).await?;
        let sfd_obj = make_fd(sfd).await?;
        set_fd(&cfd_obj, cfd)?;
        set_fd(&sfd_obj, sfd)?;
        mem.write_bytes(buf, b"12345678");
        assert_eq!(
            write_0(
                thread.clone(),
                Parameters::new(vec![cfd_obj.clone(), Value::Long(buf), Value::Int(4)]),
            )
            .await?,
            Some(Value::Int(4))
        );
        assert_eq!(
            read_0(
                thread.clone(),
                Parameters::new(vec![sfd_obj.clone(), Value::Long(buf), Value::Int(4)]),
            )
            .await?,
            Some(Value::Int(4))
        );
        assert_eq!(
            writev_0(
                thread.clone(),
                Parameters::new(vec![cfd_obj, Value::Long(t_iov), Value::Int(1)]),
            )
            .await?,
            Some(Value::Long(8))
        );
        assert_eq!(
            readv_0(
                thread.clone(),
                Parameters::new(vec![sfd_obj, Value::Long(t_iov), Value::Int(1)]),
            )
            .await?,
            Some(Value::Long(8))
        );
        vm.socket_handles().remove(&cfd).await;
        vm.socket_handles().remove(&sfd).await;

        // transfer_from0: count <= 0, negative pos, regular-file-to-regular-file + EOF
        let temp2 = tempfile::NamedTempFile::new_in(crate::properties::host_temp_dir())?;
        let dst_file = tokio::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(temp2.path())
            .await?;
        let dst_num = vm.next_nio_fd();
        vm.file_handles()
            .insert(
                i64::from(dst_num),
                FileHandle::from((dst_file, FileModeFlags::READ_WRITE)),
            )
            .await?;
        let dst_obj = make_fd(dst_num).await?;
        assert_eq!(
            transfer_from0(
                thread.clone(),
                Parameters::new(vec![
                    fd_obj.clone(),
                    dst_obj.clone(),
                    Value::Long(0),
                    Value::Long(0),
                    Value::from(false),
                ]),
            )
            .await?,
            Some(Value::Long(0))
        );
        assert!(
            transfer_from0(
                thread.clone(),
                Parameters::new(vec![
                    fd_obj.clone(),
                    dst_obj.clone(),
                    Value::Long(-1),
                    Value::Long(4),
                    Value::from(false),
                ]),
            )
            .await
            .is_err()
        );
        seek_0(
            thread.clone(),
            Parameters::new(vec![fd_obj.clone(), Value::Long(0)]),
        )
        .await?;
        assert_eq!(
            transfer_from0(
                thread.clone(),
                Parameters::new(vec![
                    fd_obj.clone(),
                    dst_obj.clone(),
                    Value::Long(0),
                    Value::Long(4),
                    Value::from(false),
                ]),
            )
            .await?,
            Some(Value::Long(4))
        );
        // Second transfer hits EOF -> -1
        assert_eq!(
            transfer_from0(
                thread.clone(),
                Parameters::new(vec![
                    fd_obj.clone(),
                    dst_obj.clone(),
                    Value::Long(4),
                    Value::Long(4),
                    Value::from(false),
                ]),
            )
            .await?,
            Some(Value::Long(-1))
        );
        close_0(thread.clone(), Parameters::new(vec![fd_obj])).await?;
        close_0(thread, Parameters::new(vec![dst_obj])).await?;
        mem.free(buf);
        mem.free(z_iov);
        mem.free(t_iov);
        Ok(())
    }
}
