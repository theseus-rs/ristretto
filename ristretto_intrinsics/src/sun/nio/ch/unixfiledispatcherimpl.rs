use crate::bounds;
use crate::java::io::socketfiledescriptor::get_fd;
use crate::java::nio::mapped_regions::{MapMode, MappedRegions};
use crate::sun::nio::fs::managed_files;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classfile::{JAVA_21, JAVA_25};
use ristretto_classloader::{BorrowedObject, BorrowedReturn, BorrowedValue, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::InternalError;
use ristretto_types::JavaError;
use ristretto_types::Thread;
use ristretto_types::VM;
use ristretto_types::{Parameters, Result};
use std::io::SeekFrom;
#[cfg(target_family = "unix")]
use std::os::unix::fs::MetadataExt;
use std::sync::Arc;

fn io_status(operation: &str, error: &std::io::Error) -> Result<i64> {
    match error.kind() {
        std::io::ErrorKind::WouldBlock => Ok(-2),
        std::io::ErrorKind::Interrupted => Ok(-3),
        _ => Err(JavaError::IoException(format!("{operation}: {error}")).into()),
    }
}

#[cfg_attr(
    target_family = "wasm",
    expect(
        clippy::unused_async,
        reason = "native platforms read metadata asynchronously"
    )
)]
async fn file_key<V: VM>(vm: &V, fd: i64) -> Option<(u64, u64)> {
    #[cfg(target_family = "wasm")]
    {
        let _ = (vm, fd);
        None
    }
    #[cfg(target_family = "unix")]
    managed_files::metadata(vm, fd)
        .await
        .ok()
        .map(|metadata| (metadata.dev(), metadata.ino()))
}

async fn flush_writable_mappings<V: VM>(vm: &V, fd: i64) {
    let Ok(regions) = vm.resource_manager().get_or_init(MappedRegions::new) else {
        return;
    };
    if !regions.has_emulated_writable_mappings() {
        return;
    }
    let current_file_key = file_key(vm, fd).await;
    for (address, region) in regions.writable_entries_for_fd(fd) {
        // Real OS `mmap` mappings are coherent with the OS page cache directly; only flush
        // heap-emulated (WebAssembly / synthetic) mappings back to the file.
        #[cfg(not(target_family = "wasm"))]
        if vm.native_memory().is_external_backing(address) {
            continue;
        }
        if region.file_key.is_some() && region.file_key != current_file_key {
            continue;
        }
        let bytes = vm.native_memory().read_bytes(address, region.length);
        let _ = regions.write_back(address, &bytes, region.position).await;
    }
}

#[inline]
fn fd_from_descriptor_borrowed(fd_obj: BorrowedObject<'_>) -> Option<i64> {
    #[cfg(unix)]
    {
        fd_obj.field_i32_fast("fd").map(i64::from)
    }
    #[cfg(not(unix))]
    {
        let _ = fd_obj;
        None
    }
}

#[inline]
fn no_emulated_writable_mappings<V: VM + ?Sized>(vm: &V) -> bool {
    vm.resource_manager()
        .get::<MappedRegions>()
        .is_none_or(|r| !r.has_emulated_writable_mappings())
}

#[intrinsic_method(
    "sun/nio/ch/UnixFileDispatcherImpl.allocationGranularity0()J",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn allocation_granularity_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    #[cfg(target_family = "unix")]
    #[expect(unsafe_code)]
    // SAFETY: `sysconf(_SC_PAGESIZE)` takes no pointers and is safe to call on Unix.
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    #[cfg(target_family = "wasm")]
    let page_size = 65536;
    if page_size <= 0 {
        return Err(JavaError::IoException(
            "allocationGranularity0: unable to determine the system page size".to_string(),
        )
        .into());
    }
    Ok(Some(Value::Long(platform_long_to_i64(page_size))))
}

fn platform_long_to_i64<T: Into<i64>>(value: T) -> i64 {
    value.into()
}

#[intrinsic_method(
    "sun/nio/ch/UnixFileDispatcherImpl.available0(Ljava/io/FileDescriptor;)I",
    GreaterThanOrEqual(JAVA_25)
)]
pub async fn available_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let fd_value = parameters.pop()?;
    let fd = i64::from(get_fd(&fd_value)?);
    let vm = thread.vm()?;
    let available = managed_files::available(&*vm, fd)
        .await
        .map_err(|e| JavaError::IoException(format!("available0: {e}")))?;
    Ok(Some(Value::Int(available)))
}

#[intrinsic_method(
    "sun/nio/ch/UnixFileDispatcherImpl.closeIntFD(I)V",
    GreaterThanOrEqual(JAVA_21)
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
    #[cfg(target_family = "unix")]
    if fd > 2 {
        let _ = super::posix::close_descriptor(&*vm, fd)?;
    }
    #[cfg(not(target_family = "wasm"))]
    vm.socket_handles().remove(&fd).await;
    managed_files::stdio::check_close(&*vm, i64::from(fd))?;
    Ok(None)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ForceSyncMode {
    DataOnly,
    DataAndMetadata,
}

fn force_sync_mode(meta_data: bool) -> ForceSyncMode {
    if meta_data {
        ForceSyncMode::DataAndMetadata
    } else {
        ForceSyncMode::DataOnly
    }
}

#[intrinsic_method(
    "sun/nio/ch/UnixFileDispatcherImpl.force0(Ljava/io/FileDescriptor;Z)I",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn force_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let meta_data = parameters.pop_int()? != 0;
    let fd_value = parameters.pop()?;
    let fd = i64::from(get_fd(&fd_value)?);
    let vm = thread.vm()?;
    flush_writable_mappings(&*vm, fd).await;
    let mode = force_sync_mode(meta_data);
    super::filedispatcherimpl::force_channel(
        &*thread,
        &*vm,
        fd,
        mode == ForceSyncMode::DataAndMetadata,
    )
    .await
}

#[intrinsic_method(
    "sun/nio/ch/UnixFileDispatcherImpl.isOther0(Ljava/io/FileDescriptor;)Z",
    GreaterThanOrEqual(JAVA_25)
)]
pub async fn is_other_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let fd_value = parameters.pop()?;
    let fd = i64::from(get_fd(&fd_value)?);
    let vm = thread.vm()?;
    let is_other = managed_files::is_other(&*vm, fd)
        .await
        .map_err(|e| JavaError::IoException(format!("isOther0: {e}")))?;
    Ok(Some(Value::Int(i32::from(is_other))))
}

#[intrinsic_method(
    "sun/nio/ch/UnixFileDispatcherImpl.lock0(Ljava/io/FileDescriptor;ZJJZ)I",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn lock_0<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    super::filedispatcherimpl::lock_0(thread, parameters).await
}

#[intrinsic_method(
    "sun/nio/ch/UnixFileDispatcherImpl.map0(Ljava/io/FileDescriptor;IJJZ)J",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn map_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _is_sync = parameters.pop_int()? != 0;
    let length = parameters.pop_long()?;
    let position = parameters.pop_long()?;
    let prot = parameters.pop_int()?;
    let fd_value = parameters.pop()?;
    let fd = i64::from(get_fd(&fd_value)?);
    let vm = thread.vm()?;
    let length =
        u64::try_from(length).map_err(|_| InternalError("map0: negative length".to_string()))?;
    let position = u64::try_from(position)
        .map_err(|_| InternalError("map0: negative position".to_string()))?;

    let len =
        usize::try_from(length).map_err(|_| InternalError("map0: length too large".to_string()))?;
    let mode = MapMode::from_int(prot).unwrap_or(MapMode::ReadOnly);
    let file_key = file_key(&*vm, fd).await;
    let regions = vm.resource_manager().get_or_init(MappedRegions::new)?;
    let address = regions
        .map_file(&*vm, fd, mode, position, len, file_key, None)
        .await?;
    Ok(Some(Value::Long(address)))
}

/// Returns `true` when it is sound to dereference a raw pointer validated via
/// `vm.native_memory().fast_regions()` synchronously without holding the `NativeMemory` lock:
/// an unmap fence barrier must be installed AND the current OS thread must hold an active
/// `MUTATOR_ATTACHED` guard on this VM's GC handshake coordinator so concurrent
/// `NativeMemory::free` / `unmap0` / `closeScope0` cannot complete unmapping while the syscall runs.
#[cfg(not(target_family = "wasm"))]
#[inline]
fn fast_native_ptr_safe<V: VM>(vm: &V) -> bool {
    vm.native_memory().has_unmap_barrier() && vm.garbage_collector().is_current_thread_attached()
}

/// Zero-copy synchronous fast path for `UnixFileDispatcherImpl.pread0(FileDescriptor, long, int, long)I`.
///
/// # Errors
/// Returns an `IoException` if the underlying `pread` syscall fails.
pub fn pread_0_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    let [
        BorrowedValue::Object(Some(fd_obj)),
        BorrowedValue::Long(address),
        BorrowedValue::Int(count_i32),
        BorrowedValue::Long(position),
    ] = args
    else {
        return Ok(None);
    };
    if *count_i32 < 0 || *position < 0 || thread.is_interrupted(false) {
        return Ok(None);
    }
    let Some(fd) = fd_from_descriptor_borrowed(*fd_obj) else {
        return Ok(None);
    };
    if fd < 0 {
        return Ok(None);
    }
    #[expect(clippy::cast_sign_loss)]
    let count = *count_i32 as usize;
    #[expect(clippy::cast_sign_loss)]
    let offset = *position as u64;
    let vm = thread.vm()?;
    if !no_emulated_writable_mappings(&*vm) {
        return Ok(None);
    }
    if count == 0 {
        return Ok(None);
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (vm, fd, address, count, offset);
        Ok(None)
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let mut last_slot = 0u64;
        if !fast_native_ptr_safe(&*vm)
            || !vm
                .native_memory()
                .fast_regions()
                .contains(*address, count, true, &mut last_slot)
        {
            return Ok(None);
        }
        // SAFETY: `fast_native_ptr_safe` verified an installed unmap barrier and active
        // `MUTATOR_ATTACHED` guard on this VM's collector, and `[address, address + count)` is
        // validated writable in `fast_regions()`, so concurrent unmaps cannot complete until this
        // synchronous call returns.
        #[expect(unsafe_code, reason = "validated native buffer direct pread")]
        let Some(res) =
            (unsafe { managed_files::try_pread_raw_ptr_sync(&*vm, fd, *address, count, offset) })
        else {
            return Ok(None);
        };
        let n = res.map_err(|e| JavaError::IoException(format!("pread0: {e}")))?;
        let result = if n == 0 { -1 } else { i32::try_from(n)? };
        Ok(Some(BorrowedReturn::Int(result)))
    }
}

#[intrinsic_method(
    "sun/nio/ch/UnixFileDispatcherImpl.pread0(Ljava/io/FileDescriptor;JIJ)I",
    GreaterThanOrEqual(JAVA_21),
    fast_sync = pread_0_fast
)]
pub async fn pread_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let position = parameters.pop_long()?;
    let count = parameters.pop_int()?;
    let address = parameters.pop_long()?;
    let fd_value = parameters.pop()?;
    let fd = i64::from(get_fd(&fd_value)?);

    let count = usize::try_from(count)?;
    let vm = thread.vm()?;
    flush_writable_mappings(&*vm, fd).await;

    // Save current position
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
    // Return -1 for EOF per JVM spec
    let result = if n == 0 && count > 0 {
        -1
    } else {
        i32::try_from(n)?
    };
    Ok(Some(Value::Int(result)))
}

/// Zero-copy synchronous fast path for `UnixFileDispatcherImpl.pwrite0(FileDescriptor, long, int, long)I`.
///
/// # Errors
/// Returns an `IoException` if the underlying `pwrite` syscall fails.
pub fn pwrite_0_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    let [
        BorrowedValue::Object(Some(fd_obj)),
        BorrowedValue::Long(address),
        BorrowedValue::Int(count_i32),
        BorrowedValue::Long(position),
    ] = args
    else {
        return Ok(None);
    };
    if *count_i32 < 0 || *position < 0 || thread.is_interrupted(false) {
        return Ok(None);
    }
    let Some(fd) = fd_from_descriptor_borrowed(*fd_obj) else {
        return Ok(None);
    };
    if fd < 0 {
        return Ok(None);
    }
    #[expect(clippy::cast_sign_loss)]
    let count = *count_i32 as usize;
    #[expect(clippy::cast_sign_loss)]
    let offset = *position as u64;
    if count == 0 {
        return Ok(None);
    }
    let vm = thread.vm()?;
    #[cfg(target_family = "wasm")]
    {
        let _ = (vm, fd, address, count, offset);
        Ok(None)
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let mut last_slot = 0u64;
        if !fast_native_ptr_safe(&*vm)
            || !vm
                .native_memory()
                .fast_regions()
                .contains(*address, count, false, &mut last_slot)
        {
            return Ok(None);
        }
        // SAFETY: `fast_native_ptr_safe` verified an installed unmap barrier and active
        // `MUTATOR_ATTACHED` guard on this VM's collector, and `[address, address + count)` is
        // validated readable in `fast_regions()`.
        #[expect(unsafe_code, reason = "validated native buffer direct pwrite")]
        let Some(res) =
            (unsafe { managed_files::try_pwrite_raw_ptr_sync(&*vm, fd, *address, count, offset) })
        else {
            return Ok(None);
        };
        let n = res.map_err(|e| JavaError::IoException(format!("pwrite0: {e}")))?;
        Ok(Some(BorrowedReturn::Int(i32::try_from(n)?)))
    }
}

#[intrinsic_method(
    "sun/nio/ch/UnixFileDispatcherImpl.pwrite0(Ljava/io/FileDescriptor;JIJ)I",
    GreaterThanOrEqual(JAVA_21),
    fast_sync = pwrite_0_fast
)]
pub async fn pwrite_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let position = parameters.pop_long()?;
    let count = parameters.pop_int()?;
    let address = parameters.pop_long()?;
    let fd_value = parameters.pop()?;
    let fd = i64::from(get_fd(&fd_value)?);

    let count = usize::try_from(count)?;
    let vm = thread.vm()?;

    let data = crate::foreign_memory::read_bytes(vm.native_memory(), address, count)?;
    // Save current position
    let offset = u64::try_from(position)
        .map_err(|_| InternalError("pwrite0: negative position".to_string()))?;
    let n = managed_files::write_at(&*vm, fd, &data, offset)
        .await
        .map_err(|e| JavaError::IoException(format!("pwrite0: {e}")))?;

    Ok(Some(Value::Int(i32::try_from(n)?)))
}

/// Zero-copy synchronous fast path for `UnixFileDispatcherImpl.read0(FileDescriptor, long, int)I`.
///
/// # Errors
/// Returns an `IoException` if the underlying `read` syscall fails.
pub fn read_0_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    let [
        BorrowedValue::Object(Some(fd_obj)),
        BorrowedValue::Long(address),
        BorrowedValue::Int(count_i32),
    ] = args
    else {
        return Ok(None);
    };
    if *count_i32 < 0 || thread.is_interrupted(false) {
        return Ok(None);
    }
    let Some(fd) = fd_from_descriptor_borrowed(*fd_obj) else {
        return Ok(None);
    };
    if fd < 0 {
        return Ok(None);
    }
    #[expect(clippy::cast_sign_loss)]
    let count = *count_i32 as usize;
    let vm = thread.vm()?;
    if !no_emulated_writable_mappings(&*vm) {
        return Ok(None);
    }
    if count == 0 {
        return Ok(None);
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (vm, fd, address, count);
        Ok(None)
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let mut last_slot = 0u64;
        if !fast_native_ptr_safe(&*vm)
            || !vm
                .native_memory()
                .fast_regions()
                .contains(*address, count, true, &mut last_slot)
        {
            return Ok(None);
        }
        // SAFETY: `fast_native_ptr_safe` verified an installed unmap barrier and active
        // `MUTATOR_ATTACHED` guard on this VM's collector, and `[address, address + count)` is
        // validated writable in `fast_regions()`.
        #[expect(unsafe_code, reason = "validated native buffer direct read")]
        let Some(res) =
            (unsafe { managed_files::try_read_raw_ptr_sync(&*vm, fd, *address, count) })
        else {
            return Ok(None);
        };
        match res {
            Ok(n) => {
                let result = if n == 0 { -1 } else { i32::try_from(n)? };
                Ok(Some(BorrowedReturn::Int(result)))
            }
            Err(error) => Ok(Some(BorrowedReturn::Int(i32::try_from(io_status(
                "UnixFileDispatcherImpl.read0",
                &error,
            )?)?))),
        }
    }
}

#[intrinsic_method(
    "sun/nio/ch/UnixFileDispatcherImpl.read0(Ljava/io/FileDescriptor;JI)I",
    GreaterThanOrEqual(JAVA_21),
    fast_sync = read_0_fast
)]
pub async fn read_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let count = parameters.pop_int()?;
    let address = parameters.pop_long()?;
    let fd_value = parameters.pop()?;
    let fd = i64::from(get_fd(&fd_value)?);

    let count = usize::try_from(count)?;
    let mut buf = vec![0u8; count];

    let vm = thread.vm()?;
    flush_writable_mappings(&*vm, fd).await;
    match super::channel_io(&*thread, fd, managed_files::read(&*vm, fd, &mut buf)).await {
        Ok(n) => {
            if n > 0 {
                let bytes = bounds::range_to(&buf, ..n, "read0")?;
                crate::foreign_memory::write_bytes(vm.native_memory(), address, bytes)?;
            }
            // Return -1 for EOF per JVM spec
            let result = if n == 0 && count > 0 {
                -1
            } else {
                i32::try_from(n)?
            };
            Ok(Some(Value::Int(result)))
        }
        Err(error) => Ok(Some(Value::Int(i32::try_from(io_status(
            "UnixFileDispatcherImpl.read0",
            &error,
        )?)?))),
    }
}

#[intrinsic_method(
    "sun/nio/ch/UnixFileDispatcherImpl.readv0(Ljava/io/FileDescriptor;JI)J",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn readv_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let count = parameters.pop_int()?;
    let address = parameters.pop_long()?;
    let fd_value = parameters.pop()?;
    let fd = i64::from(get_fd(&fd_value)?);

    let vm = thread.vm()?;
    let native_memory = vm.native_memory();
    flush_writable_mappings(&*vm, fd).await;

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
                    "UnixFileDispatcherImpl.readv0",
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
    "sun/nio/ch/UnixFileDispatcherImpl.release0(Ljava/io/FileDescriptor;JJ)V",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn release_0<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    super::filedispatcherimpl::release_0(thread, parameters).await
}

/// Zero-allocation synchronous fast path for `UnixFileDispatcherImpl.seek0(FileDescriptor, long)J`.
///
/// # Errors
/// Returns an `IoException` if the underlying `lseek` syscall fails.
pub fn seek_0_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    let [
        BorrowedValue::Object(Some(fd_obj)),
        BorrowedValue::Long(pos),
    ] = args
    else {
        return Ok(None);
    };
    if *pos < -1 {
        return Ok(None);
    }
    let Some(fd) = fd_from_descriptor_borrowed(*fd_obj) else {
        return Ok(None);
    };
    let vm = thread.vm()?;
    let Some(res) = managed_files::try_seek_offset_sync(&*vm, fd, *pos) else {
        return Ok(None);
    };
    let result = res.map_err(|e| JavaError::IoException(format!("seek0: {e}")))?;
    Ok(Some(BorrowedReturn::Long(result)))
}

#[intrinsic_method(
    "sun/nio/ch/UnixFileDispatcherImpl.seek0(Ljava/io/FileDescriptor;J)J",
    GreaterThanOrEqual(JAVA_21),
    fast_sync = seek_0_fast
)]
pub async fn seek_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let pos = parameters.pop_long()?;
    let fd_value = parameters.pop()?;
    let fd = i64::from(get_fd(&fd_value)?);

    let vm = thread.vm()?;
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
    "sun/nio/ch/UnixFileDispatcherImpl.setDirect0(Ljava/io/FileDescriptor;)I",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn set_direct_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    // O_DIRECT not supported in managed VM; return -1 per JVM convention
    Ok(Some(Value::Int(-1)))
}

#[intrinsic_method(
    "sun/nio/ch/UnixFileDispatcherImpl.size0(Ljava/io/FileDescriptor;)J",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn size_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let fd_value = parameters.pop()?;
    let fd = i64::from(get_fd(&fd_value)?);
    let vm = thread.vm()?;
    let size = managed_files::size(&*vm, fd)
        .await
        .map_err(|e| JavaError::IoException(format!("size0: {e}")))?;
    Ok(Some(Value::Long(i64::try_from(size)?)))
}

#[intrinsic_method(
    "sun/nio/ch/UnixFileDispatcherImpl.truncate0(Ljava/io/FileDescriptor;J)I",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn truncate_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let size = parameters.pop_long()?;
    let fd_value = parameters.pop()?;
    let fd = i64::from(get_fd(&fd_value)?);
    let vm = thread.vm()?;
    let size =
        u64::try_from(size).map_err(|_| InternalError("truncate0: negative size".to_string()))?;
    managed_files::set_len(&*vm, fd, size)
        .await
        .map_err(|e| JavaError::IoException(format!("truncate0: {e}")))?;
    Ok(Some(Value::Int(0)))
}

#[intrinsic_method(
    "sun/nio/ch/UnixFileDispatcherImpl.unmap0(JJ)I",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn unmap_0<T: Thread + 'static>(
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

/// Zero-copy synchronous fast path for `UnixFileDispatcherImpl.write0(FileDescriptor, long, int)I`.
///
/// # Errors
/// Returns an `IoException` if the underlying `write` syscall fails.
pub fn write_0_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    let [
        BorrowedValue::Object(Some(fd_obj)),
        BorrowedValue::Long(address),
        BorrowedValue::Int(count_i32),
    ] = args
    else {
        return Ok(None);
    };
    if *count_i32 < 0 || thread.is_interrupted(false) {
        return Ok(None);
    }
    let Some(fd) = fd_from_descriptor_borrowed(*fd_obj) else {
        return Ok(None);
    };
    if fd < 0 {
        return Ok(None);
    }
    #[expect(clippy::cast_sign_loss)]
    let count = super::write_size(fd, *count_i32 as usize);
    if count == 0 {
        return Ok(None);
    }
    let vm = thread.vm()?;
    #[cfg(target_family = "wasm")]
    {
        let _ = (vm, fd, address, count);
        Ok(None)
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let mut last_slot = 0u64;
        if !fast_native_ptr_safe(&*vm)
            || !vm
                .native_memory()
                .fast_regions()
                .contains(*address, count, false, &mut last_slot)
        {
            return Ok(None);
        }
        // SAFETY: `fast_native_ptr_safe` verified an installed unmap barrier and active
        // `MUTATOR_ATTACHED` guard on this VM's collector, and `[address, address + count)` is
        // validated readable in `fast_regions()`.
        #[expect(unsafe_code, reason = "validated native buffer direct write")]
        let Some(res) =
            (unsafe { managed_files::try_write_raw_ptr_sync(&*vm, fd, *address, count) })
        else {
            return Ok(None);
        };
        match res {
            Ok(n) => Ok(Some(BorrowedReturn::Int(i32::try_from(n)?))),
            Err(error) => Ok(Some(BorrowedReturn::Int(i32::try_from(io_status(
                "UnixFileDispatcherImpl.write0",
                &error,
            )?)?))),
        }
    }
}

#[intrinsic_method(
    "sun/nio/ch/UnixFileDispatcherImpl.write0(Ljava/io/FileDescriptor;JI)I",
    GreaterThanOrEqual(JAVA_21),
    fast_sync = write_0_fast
)]
pub async fn write_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let count = parameters.pop_int()?;
    let address = parameters.pop_long()?;
    let fd_value = parameters.pop()?;
    let fd = i64::from(get_fd(&fd_value)?);

    let count = usize::try_from(count)?;
    let vm = thread.vm()?;
    let data = crate::foreign_memory::read_bytes(
        vm.native_memory(),
        address,
        super::write_size(fd, count),
    )?;

    match super::channel_io(&*thread, fd, managed_files::write(&*vm, fd, &data)).await {
        Ok(n) => Ok(Some(Value::Int(i32::try_from(n)?))),
        Err(error) => Ok(Some(Value::Int(i32::try_from(io_status(
            "UnixFileDispatcherImpl.write0",
            &error,
        )?)?))),
    }
}

#[intrinsic_method(
    "sun/nio/ch/UnixFileDispatcherImpl.writev0(Ljava/io/FileDescriptor;JI)J",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn writev_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let count = parameters.pop_int()?;
    let address = parameters.pop_long()?;
    let fd_value = parameters.pop()?;
    let fd = i64::from(get_fd(&fd_value)?);

    let vm = thread.vm()?;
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
                "UnixFileDispatcherImpl.writev0",
                &error,
            )?)));
        }
    };

    Ok(Some(Value::Long(i64::try_from(n)?)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_allocation_granularity_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = allocation_granularity_0(thread, Parameters::default())
            .expect("allocation_granularity_0");
        assert!(matches!(result, Some(Value::Long(size)) if size > 0));
    }

    #[tokio::test]
    async fn test_available_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = available_0(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_close_int_fd() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let params = Parameters::new(vec![Value::Int(-1)]);
        let result = close_int_fd(thread, params).await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_force_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = force_0(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[test]
    fn test_force_sync_mode_metadata_flag() {
        assert_eq!(force_sync_mode(true), ForceSyncMode::DataAndMetadata);
        assert_eq!(force_sync_mode(false), ForceSyncMode::DataOnly);
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn test_force_0_metadata_true_and_false() -> Result<()> {
        use ristretto_classloader::{Object, Reference};
        use ristretto_types::handles::{FileHandle, FileModeFlags};
        use std::io::Write;

        let (vm, thread) = crate::test::thread().await?;
        let mut tmp = tempfile::NamedTempFile::new()?;
        tmp.write_all(b"force0 metadata test")?;
        tmp.flush()?;
        let std_file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(tmp.path())?;
        let tokio_file = tokio::fs::File::from_std(std_file);
        let fd = vm.next_nio_fd();
        vm.file_handles()
            .insert(
                i64::from(fd),
                FileHandle::from((tokio_file, FileModeFlags::READ_WRITE)),
            )
            .await?;

        let fd_class = thread.class("java/io/FileDescriptor").await?;
        let mut fd_obj = Object::new(fd_class)?;
        fd_obj.set_value("fd", Value::Int(fd))?;
        let fd_val = Value::new_object(vm.garbage_collector(), Reference::Object(fd_obj));

        // metaData = true -> sync_all (data + metadata)
        let res_all = force_0(
            thread.clone(),
            Parameters::new(vec![fd_val.clone(), Value::Int(1)]),
        )
        .await?;
        assert_eq!(res_all, Some(Value::Int(0)));

        // metaData = false -> sync_data (data only)
        let res_data = force_0(thread, Parameters::new(vec![fd_val, Value::Int(0)])).await?;
        assert_eq!(res_data, Some(Value::Int(0)));
        Ok(())
    }

    #[tokio::test]
    async fn test_is_other_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = is_other_0(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_lock_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = lock_0(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_map_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = map_0(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_pread_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = pread_0(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_pwrite_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = pwrite_0(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_read_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = read_0(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_readv_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = readv_0(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_release_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = release_0(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_seek_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = seek_0(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_set_direct_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = set_direct_0(thread, Parameters::default()).expect("set_direct_0");
        assert_eq!(result, Some(Value::Int(-1)));
    }

    #[tokio::test]
    async fn test_size_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = size_0(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_truncate_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = truncate_0(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_unmap_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = unmap_0(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_write_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = write_0(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_writev_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = writev_0(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[cfg(target_family = "unix")]
    async fn make_stdio_fd<T: Thread + 'static>(thread: &Arc<T>, fd: i32) -> Result<Value> {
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

    #[cfg(target_family = "unix")]
    #[tokio::test]
    async fn test_stdio_query_and_read_intrinsics_redirected() -> Result<()> {
        let (vm, thread, _stdio) = crate::test::version_thread_with_stdio(
            ristretto_classloader::JAVA_25_VERSION,
            b"hello-stdio".to_vec(),
        )
        .await?;

        let stdin_fd = make_stdio_fd(&thread, 0).await?;
        let stdout_fd = make_stdio_fd(&thread, 1).await?;
        let stderr_fd = make_stdio_fd(&thread, 2).await?;

        for fd in [&stdin_fd, &stdout_fd, &stderr_fd] {
            let avail = available_0(thread.clone(), Parameters::new(vec![fd.clone()])).await?;
            assert_eq!(Some(Value::Int(0)), avail);
            for meta in [0, 1] {
                let res = force_0(
                    thread.clone(),
                    Parameters::new(vec![fd.clone(), Value::Int(meta)]),
                )
                .await?;
                assert_eq!(Some(Value::Int(0)), res);
            }
            let other = is_other_0(thread.clone(), Parameters::new(vec![fd.clone()])).await?;
            assert_eq!(Some(Value::Int(1)), other);
            let sz = size_0(thread.clone(), Parameters::new(vec![fd.clone()])).await?;
            assert_eq!(Some(Value::Long(0)), sz);
        }

        // read_0 on stdin
        let read_addr = vm.native_memory().allocate(5).expect("read buf");
        let n = read_0(
            thread.clone(),
            Parameters::new(vec![
                stdin_fd.clone(),
                Value::Long(read_addr),
                Value::Int(5),
            ]),
        )
        .await?;
        assert_eq!(Some(Value::Int(5)), n);
        assert_eq!(vm.native_memory().read_bytes(read_addr, 5), b"hello");

        // readv_0 on stdin
        let v1 = vm.native_memory().allocate(1).expect("v1");
        let v2 = vm.native_memory().allocate(5).expect("v2");
        let mut iov_bytes = Vec::new();
        for word in [usize::try_from(v1)?, 1usize, usize::try_from(v2)?, 5usize] {
            iov_bytes.extend_from_slice(&word.to_ne_bytes());
        }
        let iov_addr = vm
            .native_memory()
            .allocate(iov_bytes.len())
            .expect("iov table");
        vm.native_memory().write_bytes(iov_addr, &iov_bytes);
        let nv = readv_0(
            thread.clone(),
            Parameters::new(vec![stdin_fd.clone(), Value::Long(iov_addr), Value::Int(2)]),
        )
        .await?;
        assert_eq!(Some(Value::Long(6)), nv);
        assert_eq!(vm.native_memory().read_bytes(v1, 1), b"-");
        assert_eq!(vm.native_memory().read_bytes(v2, 5), b"stdio");

        // EOF on stdin
        let eof = read_0(
            thread,
            Parameters::new(vec![stdin_fd, Value::Long(read_addr), Value::Int(5)]),
        )
        .await?;
        assert_eq!(Some(Value::Int(-1)), eof);

        Ok(())
    }

    #[cfg(target_family = "unix")]
    #[tokio::test]
    async fn test_stdio_write_intrinsics_redirected() -> Result<()> {
        let (vm, thread, (stdout_buf, stderr_buf)) =
            crate::test::version_thread_with_stdio(ristretto_classloader::JAVA_25_VERSION, vec![])
                .await?;

        let stdout_fd = make_stdio_fd(&thread, 1).await?;
        let stderr_fd = make_stdio_fd(&thread, 2).await?;

        let out_addr = vm.native_memory().allocate(3).expect("out buf");
        vm.native_memory().write_bytes(out_addr, b"out");
        assert_eq!(
            Some(Value::Int(3)),
            write_0(
                thread.clone(),
                Parameters::new(vec![
                    stdout_fd.clone(),
                    Value::Long(out_addr),
                    Value::Int(3),
                ]),
            )
            .await?
        );

        let err_addr = vm.native_memory().allocate(3).expect("err buf");
        vm.native_memory().write_bytes(err_addr, b"err");
        assert_eq!(
            Some(Value::Int(3)),
            write_0(
                thread.clone(),
                Parameters::new(vec![stderr_fd, Value::Long(err_addr), Value::Int(3)]),
            )
            .await?
        );

        let w1 = vm.native_memory().allocate(2).expect("w1");
        let w2 = vm.native_memory().allocate(2).expect("w2");
        vm.native_memory().write_bytes(w1, b"-1");
        vm.native_memory().write_bytes(w2, b"-2");
        let mut wiov_bytes = Vec::new();
        for word in [usize::try_from(w1)?, 2usize, usize::try_from(w2)?, 2usize] {
            wiov_bytes.extend_from_slice(&word.to_ne_bytes());
        }
        let wiov_addr = vm
            .native_memory()
            .allocate(wiov_bytes.len())
            .expect("wiov table");
        vm.native_memory().write_bytes(wiov_addr, &wiov_bytes);
        assert_eq!(
            Some(Value::Long(4)),
            writev_0(
                thread,
                Parameters::new(vec![stdout_fd, Value::Long(wiov_addr), Value::Int(2)]),
            )
            .await?
        );
        assert_eq!(*stdout_buf.lock().await, b"out-1-2");
        assert_eq!(*stderr_buf.lock().await, b"err");

        Ok(())
    }

    #[cfg(target_family = "unix")]
    #[tokio::test]
    async fn test_stdio_unsupported_intrinsics_redirected() -> Result<()> {
        let (vm, thread, _stdio) = crate::test::version_thread_with_stdio(
            ristretto_classloader::JAVA_25_VERSION,
            b"hello".to_vec(),
        )
        .await?;

        let stdin_fd = make_stdio_fd(&thread, 0).await?;
        let stdout_fd = make_stdio_fd(&thread, 1).await?;
        let buf_addr = vm.native_memory().allocate(4).expect("buf");
        vm.native_memory().write_bytes(buf_addr, b"test");

        crate::test::assert_stdio_io_exception(
            "lock_0",
            lock_0(
                thread.clone(),
                Parameters::new(vec![
                    stdout_fd.clone(),
                    Value::Int(0),
                    Value::Long(0),
                    Value::Long(10),
                    Value::Int(0),
                ]),
            )
            .await,
        );
        crate::test::assert_stdio_io_exception(
            "release_0",
            release_0(
                thread.clone(),
                Parameters::new(vec![stdout_fd.clone(), Value::Long(0), Value::Long(10)]),
            )
            .await,
        );
        crate::test::assert_stdio_io_exception(
            "pread_0",
            pread_0(
                thread.clone(),
                Parameters::new(vec![
                    stdin_fd.clone(),
                    Value::Long(buf_addr),
                    Value::Int(4),
                    Value::Long(0),
                ]),
            )
            .await,
        );
        crate::test::assert_stdio_io_exception(
            "pwrite_0",
            pwrite_0(
                thread.clone(),
                Parameters::new(vec![
                    stdout_fd.clone(),
                    Value::Long(buf_addr),
                    Value::Int(4),
                    Value::Long(0),
                ]),
            )
            .await,
        );
        crate::test::assert_stdio_io_exception(
            "seek_0",
            seek_0(
                thread.clone(),
                Parameters::new(vec![stdin_fd, Value::Long(-1)]),
            )
            .await,
        );
        crate::test::assert_stdio_io_exception(
            "truncate_0",
            truncate_0(thread, Parameters::new(vec![stdout_fd, Value::Long(0)])).await,
        );

        Ok(())
    }

    #[cfg(all(target_family = "unix", not(target_family = "wasm")))]
    async fn open_temp_rw_fd<T: Thread + 'static>(
        vm: &T::Vm,
        thread: &Arc<T>,
    ) -> Result<(tempfile::NamedTempFile, Value)> {
        use ristretto_classloader::{Object, Reference};
        use ristretto_types::handles::{FileHandle, FileModeFlags};

        let tmp = tempfile::NamedTempFile::new()?;
        let std_file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(tmp.path())?;
        let fd = vm.next_nio_fd();
        vm.file_handles()
            .insert(
                i64::from(fd),
                FileHandle::from((
                    tokio::fs::File::from_std(std_file),
                    FileModeFlags::READ_WRITE,
                )),
            )
            .await?;

        let fd_class = thread.class("java/io/FileDescriptor").await?;
        let mut fd_obj = Object::new(fd_class)?;
        fd_obj.set_value("fd", Value::Int(fd))?;
        let fd_val = Value::new_object(vm.garbage_collector(), Reference::Object(fd_obj));
        Ok((tmp, fd_val))
    }

    #[cfg(all(target_family = "unix", not(target_family = "wasm")))]
    #[tokio::test]
    async fn test_foreign_host_buffer_read_write_and_positioned_io() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let (tmp, fd_val) = open_temp_rw_fd(&*vm, &thread).await?;

        // PNG signature followed by payload (matches LWJGL STBIWriteCallback foreign buffer writes).
        let src_png = b"\x89PNG\r\n\x1a\nicon-payload".to_vec();
        let src_usize = src_png.as_ptr().expose_provenance();
        let src_addr = i64::try_from(src_usize)?;
        let src_len = i32::try_from(src_png.len())?;

        // Without foreign access enabled, write0 must fail instead of silently writing zeros.
        let denied = write_0(
            thread.clone(),
            Parameters::new(vec![
                fd_val.clone(),
                Value::Long(src_addr),
                Value::Int(src_len),
            ]),
        )
        .await;
        assert!(denied.is_err());
        assert_eq!(std::fs::read(tmp.path())?, Vec::<u8>::new());

        // Registered foreign range permits write0 without global foreign access.
        vm.native_memory()
            .register_foreign_range(src_usize, src_png.len());
        let written = write_0(
            thread.clone(),
            Parameters::new(vec![
                fd_val.clone(),
                Value::Long(src_addr),
                Value::Int(src_len),
            ]),
        )
        .await?;
        assert_eq!(written, Some(Value::Int(src_len)));
        force_0(
            thread.clone(),
            Parameters::new(vec![fd_val.clone(), Value::Int(0)]),
        )
        .await?;
        assert_eq!(std::fs::read(tmp.path())?, src_png);

        // Enable global foreign access and exercise read0, pwrite0, and pread0.
        vm.native_memory().set_allow_foreign_host_access(true);

        let mut dst = vec![0u8; src_png.len()];
        let dst_addr = i64::try_from(dst.as_mut_ptr().expose_provenance())?;
        seek_0(
            thread.clone(),
            Parameters::new(vec![fd_val.clone(), Value::Long(0)]),
        )
        .await?;
        let read_back = read_0(
            thread.clone(),
            Parameters::new(vec![
                fd_val.clone(),
                Value::Long(dst_addr),
                Value::Int(src_len),
            ]),
        )
        .await?;
        assert_eq!(read_back, Some(Value::Int(src_len)));
        assert_eq!(dst, src_png);

        let patch = b"PATCHED!";
        let patch_addr = i64::try_from(patch.as_ptr().expose_provenance())?;
        let pwritten = pwrite_0(
            thread.clone(),
            Parameters::new(vec![
                fd_val.clone(),
                Value::Long(patch_addr),
                Value::Int(i32::try_from(patch.len())?),
                Value::Long(8),
            ]),
        )
        .await?;
        assert_eq!(pwritten, Some(Value::Int(8)));

        let mut pread_buf = [0u8; 8];
        let pread_addr = i64::try_from(pread_buf.as_mut_ptr().expose_provenance())?;
        let pread_n = pread_0(
            thread,
            Parameters::new(vec![
                fd_val,
                Value::Long(pread_addr),
                Value::Int(8),
                Value::Long(8),
            ]),
        )
        .await?;
        assert_eq!(pread_n, Some(Value::Int(8)));
        assert_eq!(&pread_buf, patch);

        Ok(())
    }

    #[cfg(all(target_family = "unix", not(target_family = "wasm")))]
    #[tokio::test]
    async fn test_foreign_host_buffer_vectored_io() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        vm.native_memory().set_allow_foreign_host_access(true);
        let (_tmp, fd_val) = open_temp_rw_fd(&*vm, &thread).await?;

        let part1 = b"\x89PNG";
        let part2 = b"\r\n\x1a\n";
        let mut iov_bytes = Vec::new();
        for (ptr, len) in [
            (part1.as_ptr().expose_provenance(), part1.len()),
            (part2.as_ptr().expose_provenance(), part2.len()),
        ] {
            iov_bytes.extend_from_slice(&ptr.to_ne_bytes());
            iov_bytes.extend_from_slice(&len.to_ne_bytes());
        }
        let iov_addr = i64::try_from(iov_bytes.as_ptr().expose_provenance())?;
        let vwritten = writev_0(
            thread.clone(),
            Parameters::new(vec![fd_val.clone(), Value::Long(iov_addr), Value::Int(2)]),
        )
        .await?;
        assert_eq!(vwritten, Some(Value::Long(8)));

        let mut rpart1 = [0u8; 4];
        let mut rpart2 = [0u8; 4];
        let mut riov_bytes = Vec::new();
        for (ptr, len) in [
            (rpart1.as_mut_ptr().expose_provenance(), rpart1.len()),
            (rpart2.as_mut_ptr().expose_provenance(), rpart2.len()),
        ] {
            riov_bytes.extend_from_slice(&ptr.to_ne_bytes());
            riov_bytes.extend_from_slice(&len.to_ne_bytes());
        }
        let riov_addr = i64::try_from(riov_bytes.as_ptr().expose_provenance())?;
        seek_0(
            thread.clone(),
            Parameters::new(vec![fd_val.clone(), Value::Long(0)]),
        )
        .await?;
        let vread = readv_0(
            thread,
            Parameters::new(vec![fd_val, Value::Long(riov_addr), Value::Int(2)]),
        )
        .await?;
        assert_eq!(vread, Some(Value::Long(8)));
        assert_eq!(&rpart1, part1);
        assert_eq!(&rpart2, part2);

        Ok(())
    }

    #[cfg(target_family = "unix")]
    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_unix_file_dispatcher_full_regular_file_lifecycle() -> Result<()> {
        use ristretto_types::handles::FileHandle;
        use std::os::fd::AsRawFd;

        let (vm, thread) = crate::test::thread().await?;

        // io_status + allocation_granularity_0 + set_direct_0 + force_sync_mode
        assert_eq!(
            io_status("op", &std::io::Error::from(std::io::ErrorKind::WouldBlock))?,
            -2
        );
        assert_eq!(
            io_status("op", &std::io::Error::from(std::io::ErrorKind::Interrupted))?,
            -3
        );
        assert!(io_status("op", &std::io::Error::from(std::io::ErrorKind::Other)).is_err());
        let gran = allocation_granularity_0(thread.clone(), Parameters::default())?
            .expect("gran")
            .as_i64()?;
        assert!(gran > 0);
        assert_eq!(
            set_direct_0(thread.clone(), Parameters::default())?,
            Some(Value::Int(-1))
        );

        let temp = tempfile::NamedTempFile::new()?;
        std::fs::write(temp.path(), b"0123456789abcdef")?;
        let file = tokio::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(temp.path())
            .await?;
        let fd = file.as_raw_fd();
        vm.file_handles()
            .insert(i64::from(fd), FileHandle::from((file, false)))
            .await?;
        let fd_obj = make_stdio_fd(&thread, fd).await?;

        // available_0, is_other_0, size_0, force_0 (data + metadata)
        assert_eq!(
            available_0(thread.clone(), Parameters::new(vec![fd_obj.clone()])).await?,
            Some(Value::Int(16))
        );
        assert_eq!(
            is_other_0(thread.clone(), Parameters::new(vec![fd_obj.clone()])).await?,
            Some(Value::Int(0))
        );
        assert_eq!(
            size_0(thread.clone(), Parameters::new(vec![fd_obj.clone()])).await?,
            Some(Value::Long(16))
        );
        assert_eq!(
            force_0(
                thread.clone(),
                Parameters::new(vec![fd_obj.clone(), Value::Int(0)]),
            )
            .await?,
            Some(Value::Int(0))
        );
        assert_eq!(
            force_0(
                thread.clone(),
                Parameters::new(vec![fd_obj.clone(), Value::Int(1)]),
            )
            .await?,
            Some(Value::Int(0))
        );

        // map_0 + unmap_0 + negative length/position error paths
        let mapped = map_0(
            thread.clone(),
            Parameters::new(vec![
                fd_obj.clone(),
                Value::Int(1), // READ_WRITE
                Value::Long(0),
                Value::Long(16),
                Value::Int(0),
            ]),
        )
        .await?
        .expect("mapped")
        .as_i64()?;
        assert!(mapped != 0);
        // Trigger flush_writable_mappings via force_0
        force_0(
            thread.clone(),
            Parameters::new(vec![fd_obj.clone(), Value::Int(0)]),
        )
        .await?;
        assert_eq!(
            unmap_0(
                thread.clone(),
                Parameters::new(vec![Value::Long(mapped), Value::Long(16)]),
            )
            .await?,
            Some(Value::Int(0))
        );
        assert!(
            map_0(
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

        // pread_0 & pwrite_0 (ok + EOF + negative pos)
        let buf = vm.native_memory().allocate(16).expect("buf");
        vm.native_memory().write_bytes(buf, b"WXYZ");
        assert_eq!(
            pwrite_0(
                thread.clone(),
                Parameters::new(vec![
                    fd_obj.clone(),
                    Value::Long(buf),
                    Value::Int(4),
                    Value::Long(2),
                ]),
            )
            .await?,
            Some(Value::Int(4))
        );
        assert_eq!(
            pread_0(
                thread.clone(),
                Parameters::new(vec![
                    fd_obj.clone(),
                    Value::Long(buf),
                    Value::Int(4),
                    Value::Long(2),
                ]),
            )
            .await?,
            Some(Value::Int(4))
        );
        assert_eq!(vm.native_memory().read_bytes(buf, 4), b"WXYZ");
        assert_eq!(
            pread_0(
                thread.clone(),
                Parameters::new(vec![
                    fd_obj.clone(),
                    Value::Long(buf),
                    Value::Int(4),
                    Value::Long(100),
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
                    Value::Long(-1),
                ]),
            )
            .await
            .is_err()
        );
        assert!(
            pwrite_0(
                thread.clone(),
                Parameters::new(vec![
                    fd_obj.clone(),
                    Value::Long(buf),
                    Value::Int(4),
                    Value::Long(-1),
                ]),
            )
            .await
            .is_err()
        );

        // seek_0 + read_0 + readv_0 (including EOF & empty iov) + truncate_0 + lock/release + close_int_fd
        assert_eq!(
            seek_0(
                thread.clone(),
                Parameters::new(vec![fd_obj.clone(), Value::Long(0)]),
            )
            .await?,
            Some(Value::Long(0))
        );
        assert_eq!(
            read_0(
                thread.clone(),
                Parameters::new(vec![fd_obj.clone(), Value::Long(buf), Value::Int(6)]),
            )
            .await?,
            Some(Value::Int(6))
        );
        assert_eq!(
            seek_0(
                thread.clone(),
                Parameters::new(vec![fd_obj.clone(), Value::Long(-1)]),
            )
            .await?,
            Some(Value::Long(6))
        );
        assert!(
            seek_0(
                thread.clone(),
                Parameters::new(vec![fd_obj.clone(), Value::Long(-2)]),
            )
            .await
            .is_err()
        );

        let mut iov_bytes = Vec::new();
        for w in [usize::try_from(buf)?, 4usize] {
            iov_bytes.extend_from_slice(&w.to_ne_bytes());
        }
        let iov = vm.native_memory().allocate(iov_bytes.len()).expect("iov");
        vm.native_memory().write_bytes(iov, &iov_bytes);
        assert_eq!(
            readv_0(
                thread.clone(),
                Parameters::new(vec![fd_obj.clone(), Value::Long(iov), Value::Int(0)]),
            )
            .await?,
            Some(Value::Long(0))
        );
        assert_eq!(
            readv_0(
                thread.clone(),
                Parameters::new(vec![fd_obj.clone(), Value::Long(iov), Value::Int(1)]),
            )
            .await?,
            Some(Value::Long(4))
        );
        // Seek to end -> EOF (-1) for read_0 and readv_0
        seek_0(
            thread.clone(),
            Parameters::new(vec![fd_obj.clone(), Value::Long(16)]),
        )
        .await?;
        assert_eq!(
            read_0(
                thread.clone(),
                Parameters::new(vec![fd_obj.clone(), Value::Long(buf), Value::Int(4)]),
            )
            .await?,
            Some(Value::Int(-1))
        );
        assert_eq!(
            readv_0(
                thread.clone(),
                Parameters::new(vec![fd_obj.clone(), Value::Long(iov), Value::Int(1)]),
            )
            .await?,
            Some(Value::Long(-1))
        );

        assert_eq!(
            truncate_0(
                thread.clone(),
                Parameters::new(vec![fd_obj.clone(), Value::Long(8)]),
            )
            .await?,
            Some(Value::Int(0))
        );
        assert!(
            truncate_0(
                thread.clone(),
                Parameters::new(vec![fd_obj.clone(), Value::Long(-1)]),
            )
            .await
            .is_err()
        );

        assert_eq!(
            lock_0(
                thread.clone(),
                Parameters::new(vec![
                    fd_obj.clone(),
                    Value::Int(0),
                    Value::Long(0),
                    Value::Long(8),
                    Value::Int(0),
                ]),
            )
            .await?,
            Some(Value::Int(0))
        );
        release_0(
            thread.clone(),
            Parameters::new(vec![fd_obj, Value::Long(0), Value::Long(8)]),
        )
        .await?;

        close_int_fd(thread, Parameters::new(vec![Value::Int(fd)])).await?;
        Ok(())
    }

    #[cfg(target_family = "unix")]
    #[tokio::test]
    async fn test_fast_paths_fall_back_on_zero_count_for_validation() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let fd_val = make_stdio_fd(&thread, 999_999).await?;
        let Value::Object(Some(fd_obj)) = &fd_val else {
            panic!("expected FileDescriptor object");
        };
        let borrowed_fd = BorrowedValue::Object(Some(BorrowedObject::from_gc_object(fd_obj)));

        // All four fast paths must return Ok(None) for count == 0 so closed/invalid fds and
        // addresses are still validated by the async implementations.
        assert!(
            pread_0_fast(
                &thread,
                &[
                    borrowed_fd,
                    BorrowedValue::Long(0),
                    BorrowedValue::Int(0),
                    BorrowedValue::Long(0),
                ],
            )?
            .is_none()
        );
        assert!(
            pwrite_0_fast(
                &thread,
                &[
                    borrowed_fd,
                    BorrowedValue::Long(0),
                    BorrowedValue::Int(0),
                    BorrowedValue::Long(0),
                ],
            )?
            .is_none()
        );
        assert!(
            read_0_fast(
                &thread,
                &[borrowed_fd, BorrowedValue::Long(0), BorrowedValue::Int(0)],
            )?
            .is_none()
        );
        assert!(
            write_0_fast(
                &thread,
                &[borrowed_fd, BorrowedValue::Long(0), BorrowedValue::Int(0)],
            )?
            .is_none()
        );
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn test_fast_paths_require_attached_mutator_and_unmap_barrier() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let dir = tempfile::tempdir().map_err(|e| InternalError(e.to_string()))?;
        let path = dir.path().join("fast_sync_guard.bin");
        std::fs::write(&path, b"").map_err(|e| InternalError(e.to_string()))?;
        let path_str = path.to_string_lossy().to_string();
        let fd = managed_files::open(
            vm.file_handles(),
            vm.resource_manager(),
            &path_str,
            2,
            0o600,
        )
        .await
        .map_err(|e| InternalError(e.to_string()))?;
        let fd_i32 = i32::try_from(fd)?;
        let fd_val = make_stdio_fd(&thread, fd_i32).await?;
        let Value::Object(Some(fd_obj)) = &fd_val else {
            panic!("expected FileDescriptor object");
        };
        let borrowed_fd = BorrowedValue::Object(Some(BorrowedObject::from_gc_object(fd_obj)));

        let addr = vm
            .native_memory()
            .allocate(64)
            .ok_or_else(|| InternalError("native_memory.allocate failed".into()))?;
        vm.native_memory().write_bytes(addr, b"hello123");
        let pwrite_args = [
            borrowed_fd,
            BorrowedValue::Long(addr),
            BorrowedValue::Int(8),
            BorrowedValue::Long(0),
        ];
        let pread_args = [
            borrowed_fd,
            BorrowedValue::Long(addr + 16),
            BorrowedValue::Int(8),
            BorrowedValue::Long(0),
        ];
        let write_args = [
            borrowed_fd,
            BorrowedValue::Long(addr),
            BorrowedValue::Int(8),
        ];
        let read_args = [
            borrowed_fd,
            BorrowedValue::Long(addr + 16),
            BorrowedValue::Int(8),
        ];

        // 1. Detached thread without unmap barrier -> all four fast paths must fall back (`Ok(None)`).
        assert!(!vm.garbage_collector().is_current_thread_attached());
        assert!(pwrite_0_fast(&thread, &pwrite_args)?.is_none());
        assert!(pread_0_fast(&thread, &pread_args)?.is_none());
        assert!(write_0_fast(&thread, &write_args)?.is_none());
        assert!(read_0_fast(&thread, &read_args)?.is_none());

        // 2. Attached mutator WITHOUT unmap barrier -> still must fall back (`Ok(None)`).
        let gc = vm.garbage_collector();
        let exec_ctx = gc.register_context();
        vm.native_memory().set_unmap_barrier(None);
        exec_ctx.with(|| -> Result<()> {
            assert!(gc.is_current_thread_attached());
            assert!(pwrite_0_fast(&thread, &pwrite_args)?.is_none());
            assert!(pread_0_fast(&thread, &pread_args)?.is_none());
            assert!(write_0_fast(&thread, &write_args)?.is_none());
            assert!(read_0_fast(&thread, &read_args)?.is_none());
            Ok(())
        })?;

        // 3. Detached thread WITH unmap barrier -> still must fall back (`Ok(None)`).
        let weak_gc = Arc::downgrade(gc);
        vm.native_memory().set_unmap_barrier(Some(Arc::new(move || {
            if let Some(gc) = weak_gc.upgrade() {
                gc.execute_fence_handshake();
            }
        })));
        assert!(pwrite_0_fast(&thread, &pwrite_args)?.is_none());
        assert!(pread_0_fast(&thread, &pread_args)?.is_none());

        // 4. Attached mutator WITH unmap barrier -> direct zero-copy pwrite/pread fast paths succeed.
        exec_ctx.with(|| -> Result<()> {
            assert!(matches!(
                pwrite_0_fast(&thread, &pwrite_args)?,
                Some(BorrowedReturn::Int(8))
            ));
            assert!(matches!(
                pread_0_fast(&thread, &pread_args)?,
                Some(BorrowedReturn::Int(8))
            ));
            Ok(())
        })?;
        assert_eq!(vm.native_memory().read_bytes(addr + 16, 8), b"hello123");

        vm.native_memory().free(addr);
        close_int_fd(thread, Parameters::new(vec![Value::Int(fd_i32)])).await?;
        Ok(())
    }
}
