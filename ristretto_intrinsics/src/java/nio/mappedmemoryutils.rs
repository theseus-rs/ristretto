use crate::java::nio::mapped_regions::MappedRegions;
use crate::sun::nio::fs::managed_files;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classfile::{JAVA_17, JAVA_25};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaError::IoException;
use ristretto_types::Thread;
use ristretto_types::VM;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

/// `MappedMemoryUtils.force0(FileDescriptor fd, long address, long length)` (Java >= 17).
///
/// Same semantics as `MappedByteBuffer.force0` for older Java versions.
#[intrinsic_method(
    "java/nio/MappedMemoryUtils.force0(Ljava/io/FileDescriptor;JJ)V",
    GreaterThanOrEqual(JAVA_17)
)]
pub async fn force_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let length = parameters.pop_long()?;
    let address = parameters.pop_long()?;
    let _fd_value = parameters.pop()?;

    if length <= 0 {
        return Ok(None);
    }
    let length_usize = usize::try_from(length)?;

    let vm = thread.vm()?;
    let regions = vm.resource_manager().get_or_init(MappedRegions::new)?;
    let Some((base, region)) = regions.find_containing(address, length_usize) else {
        return Ok(None);
    };
    if !region.mode.is_writable_back_to_file() {
        return Ok(None);
    }

    // JDK passes a page-aligned address that may begin before our region base. Clamp the
    // write range to the actual region extents.
    let req_start = address;
    let req_end = address.saturating_add(i64::try_from(length_usize)?);
    let region_end = base.saturating_add(i64::try_from(region.length)?);
    let clamped_start = req_start.max(base);
    let clamped_end = req_end.min(region_end);
    if clamped_end <= clamped_start {
        return Ok(None);
    }
    let clamped_len = usize::try_from(clamped_end - clamped_start)?;

    #[cfg(not(target_family = "wasm"))]
    if let Some(sync_result) = vm.native_memory().sync_external(clamped_start, clamped_len) {
        if let Err(e) = sync_result {
            return Err(IoException(format!("force0: {e}")).into());
        }
        #[cfg(target_os = "windows")]
        if regions.backing_files.get(&base).await.is_some()
            && let Err(e) = managed_files::sync_data_handle(&regions.backing_files, base).await
        {
            return Err(IoException(format!("force0: {e}")).into());
        }
        return Ok(None);
    }

    let offset_in_region = u64::try_from(clamped_start - base)?;
    let file_position = region.position + offset_in_region;
    let bytes = vm.native_memory().read_bytes(clamped_start, clamped_len);

    if let Err(e) = regions.write_back(base, &bytes, file_position).await {
        return Err(IoException(format!("force0: {e}")).into());
    }
    if let Err(e) = managed_files::sync_data_handle(&regions.backing_files, base).await {
        return Err(IoException(format!("force0: {e}")).into());
    }
    Ok(None)
}

/// Shared residency check backing `MappedMemoryUtils.isLoaded0` and `MappedByteBuffer.isLoaded0`.
#[cfg_attr(
    not(all(unix, not(target_family = "wasm"))),
    expect(
        clippy::unnecessary_wraps,
        reason = "Unix path queries VM state fallibly"
    )
)]
pub(super) fn is_loaded_range<T: Thread + 'static>(
    #[cfg_attr(not(all(unix, not(target_family = "wasm"))), expect(unused_variables))] thread: &Arc<
        T,
    >,
    #[cfg_attr(not(all(unix, not(target_family = "wasm"))), expect(unused_variables))] address: i64,
    #[cfg_attr(not(all(unix, not(target_family = "wasm"))), expect(unused_variables))] length: i64,
) -> Result<bool> {
    #[cfg(all(unix, not(target_family = "wasm")))]
    {
        let vm = thread.vm()?;
        let Some((start, len)) = clamp_mapped_range(&*vm, address, length) else {
            return Ok(false);
        };
        if let Some(loaded) = vm.native_memory().is_external_loaded(start, len) {
            return Ok(loaded);
        }
        Ok(vm.native_memory().contains_range(start, len))
    }

    #[cfg(target_os = "windows")]
    {
        Ok(false)
    }

    #[cfg(target_family = "wasm")]
    {
        Ok(true)
    }
}

/// `MappedMemoryUtils.isLoaded0(long address, long length, long pageCount)` (Java >= 17).
///
/// Returns whether the entire region is resident in physical memory (`mincore` on Unix, `false`
/// on Windows, `true` on WebAssembly).
#[intrinsic_method(
    "java/nio/MappedMemoryUtils.isLoaded0(JJJ)Z",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn is_loaded_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _page_count = parameters.pop_long()?;
    let length = parameters.pop_long()?;
    let address = parameters.pop_long()?;
    let loaded = is_loaded_range(&thread, address, length)?;
    Ok(Some(Value::Int(i32::from(loaded))))
}

#[cfg(not(target_family = "wasm"))]
fn clamp_mapped_range<V: VM>(vm: &V, address: i64, length: i64) -> Option<(i64, usize)> {
    if address <= 0 || length <= 0 {
        return None;
    }
    let length_usize = usize::try_from(length).ok()?;
    if let Ok(regions) = vm.resource_manager().get_or_init(MappedRegions::new)
        && let Some((base, region)) = regions.find_containing(address, length_usize)
    {
        let req_end = address.saturating_add(i64::try_from(length_usize).unwrap_or(i64::MAX));
        let region_end = base.saturating_add(i64::try_from(region.length).unwrap_or(i64::MAX));
        let clamped_start = address.max(base);
        let clamped_end = req_end.min(region_end);
        if clamped_end <= clamped_start {
            return None;
        }
        let clamped_len = usize::try_from(clamped_end - clamped_start).ok()?;
        return Some((clamped_start, clamped_len));
    }
    if vm.native_memory().contains_range(address, length_usize) {
        return Some((address, length_usize));
    }
    None
}

/// `MappedMemoryUtils.load0(long address, long length)` (Java >= 17).
///
/// Advises the operating system that the mapped range will be accessed soon.
#[intrinsic_method("java/nio/MappedMemoryUtils.load0(JJ)V", GreaterThanOrEqual(JAVA_17))]
pub fn load_0<T: Thread + 'static>(
    #[cfg_attr(target_family = "wasm", expect(unused_variables))] thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let length = parameters.pop_long()?;
    let address = parameters.pop_long()?;

    #[cfg(unix)]
    {
        let vm = thread.vm()?;
        if let Some((start, len)) = clamp_mapped_range(&*vm, address, length)
            && !vm.native_memory().advise_external(start, len, true)
        {
            vm.native_memory().with_host_range(start, len, |ptr, len| {
                #[expect(unsafe_code)]
                // SAFETY: `ptr` points to `len` valid bytes of a pinned allocation whose read lock
                // is held for the duration of `madvise`; `MADV_WILLNEED` is a non-destructive hint.
                let _ = unsafe { libc::madvise(ptr.cast_mut().cast(), len, libc::MADV_WILLNEED) };
            });
        }
    }

    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::System::Memory::{PrefetchVirtualMemory, WIN32_MEMORY_RANGE_ENTRY};
        use windows_sys::Win32::System::Threading::GetCurrentProcess;

        let vm = thread.vm()?;
        if let Some((start, len)) = clamp_mapped_range(&*vm, address, length)
            && !vm.native_memory().advise_external(start, len, true)
        {
            vm.native_memory().with_host_range(start, len, |ptr, len| {
                let entry = WIN32_MEMORY_RANGE_ENTRY {
                    VirtualAddress: ptr.cast_mut().cast(),
                    NumberOfBytes: len,
                };
                #[expect(unsafe_code)]
                // SAFETY: `entry` describes a live pinned allocation held under a read lock.
                let _ =
                    unsafe { PrefetchVirtualMemory(GetCurrentProcess(), 1, &raw const entry, 0) };
            });
        }
    }

    #[cfg(target_family = "wasm")]
    let _ = (address, length);

    Ok(None)
}

#[intrinsic_method(
    "java/nio/MappedMemoryUtils.registerNatives()V",
    GreaterThanOrEqual(JAVA_25)
)]
pub fn register_natives<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

/// `MappedMemoryUtils.unload0(long address, long length)` (Java >= 17).
///
/// Advises the operating system that the mapped pages are not needed immediately without
/// discarding anonymous heap contents (`POSIX_MADV_DONTNEED`, never Linux `MADV_DONTNEED`).
#[intrinsic_method("java/nio/MappedMemoryUtils.unload0(JJ)V", GreaterThanOrEqual(JAVA_17))]
pub fn unload_0<T: Thread + 'static>(
    #[cfg_attr(not(all(unix, not(target_os = "android"))), expect(unused_variables))] thread: Arc<
        T,
    >,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let length = parameters.pop_long()?;
    let address = parameters.pop_long()?;

    // Bionic lacks posix_madvise. MADV_DONTNEED would discard anonymous backing data.
    #[cfg(all(unix, not(target_os = "android")))]
    {
        let vm = thread.vm()?;
        if let Some((start, len)) = clamp_mapped_range(&*vm, address, length)
            && !vm.native_memory().advise_external(start, len, false)
        {
            vm.native_memory().with_host_range(start, len, |ptr, len| {
                #[expect(unsafe_code)]
                // SAFETY: `ptr` points to `len` valid bytes of a pinned allocation whose read lock
                // is held; `POSIX_MADV_DONTNEED` is strictly advisory and never zeroes memory.
                let _ = unsafe {
                    libc::posix_madvise(ptr.cast_mut().cast(), len, libc::POSIX_MADV_DONTNEED)
                };
            });
        }
    }

    #[cfg(not(all(unix, not(target_os = "android"))))]
    let _ = (address, length);

    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_force_0_no_region() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let mut params = Parameters::default();
        params.push(Value::Object(None));
        params.push_long(0xdead_beef);
        params.push_long(16);
        let result = force_0(thread, params).await?;
        assert!(result.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn test_force_0_zero_length() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let mut params = Parameters::default();
        params.push(Value::Object(None));
        params.push_long(0);
        params.push_long(0);
        let result = force_0(thread, params).await?;
        assert!(result.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn test_is_loaded_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let mut params = Parameters::default();
        params.push_long(0);
        params.push_long(16);
        params.push_long(1);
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
        let (_vm, thread) = crate::test::thread().await?;
        let mut params = Parameters::default();
        params.push_long(0);
        params.push_long(16);
        let result = load_0(thread, params)?;
        assert!(result.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn test_unload_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let mut params = Parameters::default();
        params.push_long(0);
        params.push_long(16);
        let result = unload_0(thread, params)?;
        assert!(result.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn test_load_and_unload_preserves_native_memory_contents() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let address = vm
            .native_memory()
            .allocate(4096)
            .expect("native memory allocation");
        vm.native_memory().write_bytes(address, b"hello mapped");

        let mut load_params = Parameters::default();
        load_params.push_long(address);
        load_params.push_long(4096);
        assert_eq!(load_0(thread.clone(), load_params)?, None);

        let mut unload_params = Parameters::default();
        unload_params.push_long(address);
        unload_params.push_long(4096);
        assert_eq!(unload_0(thread, unload_params)?, None);

        assert_eq!(vm.native_memory().read_bytes(address, 12), b"hello mapped");
        vm.native_memory().free(address);
        Ok(())
    }

    #[tokio::test]
    async fn test_register_natives() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = register_natives(thread, Parameters::default())?;
        assert!(result.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn test_is_loaded_plain_and_missing_range() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let plain_addr = vm.native_memory().allocate(4096).expect("alloc");
        let loaded_plain = is_loaded_0(
            thread.clone(),
            Parameters::new(vec![
                Value::Long(plain_addr),
                Value::Long(4096),
                Value::Long(1),
            ]),
        )?;
        #[cfg(target_os = "windows")]
        assert_eq!(loaded_plain, Some(Value::Int(0)));
        #[cfg(not(target_os = "windows"))]
        assert_eq!(loaded_plain, Some(Value::Int(1)));
        let loaded_missing = is_loaded_0(
            thread,
            Parameters::new(vec![
                Value::Long(0x0012_3456),
                Value::Long(16),
                Value::Long(1),
            ]),
        )?;
        #[cfg(target_family = "wasm")]
        assert_eq!(loaded_missing, Some(Value::Int(1)));
        #[cfg(not(target_family = "wasm"))]
        assert_eq!(loaded_missing, Some(Value::Int(0)));
        vm.native_memory().free(plain_addr);
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    async fn setup_rw_temp_handle<V: VM>(
        vm: &V,
        fd: i64,
        size: usize,
    ) -> Result<tempfile::NamedTempFile> {
        use ristretto_types::handles::{FileHandle, FileModeFlags};

        let temp =
            tempfile::NamedTempFile::new().map_err(|e| IoException(format!("tempfile: {e}")))?;
        std::fs::write(temp.path(), vec![b'A'; size])
            .map_err(|e| IoException(format!("write: {e}")))?;
        let rw_file = tokio::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(temp.path())
            .await
            .map_err(|e| IoException(format!("open: {e}")))?;
        vm.file_handles()
            .insert(
                fd,
                FileHandle {
                    file: rw_file,
                    append: false,
                    mode: FileModeFlags::empty(),
                },
            )
            .await?;
        Ok(temp)
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn test_force_and_advisory_ops_on_os_mappings() -> Result<()> {
        use crate::java::nio::mapped_regions::MapMode;

        let (vm, thread) = crate::test::thread().await?;
        let regions = vm.resource_manager().get_or_init(MappedRegions::new)?;
        let fd = 666_666i64;
        let _temp = setup_rw_temp_handle(&*vm, fd, 4096).await?;

        let ro_addr = regions
            .map_file(&*vm, fd, MapMode::ReadOnly, 0, 4096, None, None)
            .await?;
        assert_eq!(
            force_0(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Long(ro_addr),
                    Value::Long(4096),
                ]),
            )
            .await?,
            None
        );
        let _ = is_loaded_0(
            thread.clone(),
            Parameters::new(vec![
                Value::Long(ro_addr - 8),
                Value::Long(4104),
                Value::Long(1),
            ]),
        )?;
        let _ = load_0(
            thread.clone(),
            Parameters::new(vec![Value::Long(ro_addr), Value::Long(4096)]),
        )?;
        let _ = unload_0(
            thread.clone(),
            Parameters::new(vec![Value::Long(ro_addr), Value::Long(4096)]),
        )?;
        regions.unmap(&*vm, ro_addr, 4096).await;

        let writable_addr = regions
            .map_file(&*vm, fd, MapMode::ReadWrite, 0, 4096, None, None)
            .await?;
        assert_eq!(
            force_0(
                thread,
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Long(writable_addr),
                    Value::Long(4096),
                ]),
            )
            .await?,
            None
        );
        regions.unmap(&*vm, writable_addr, 4096).await;
        vm.file_handles().remove(&fd).await;
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn test_force_on_heap_emulated_region() -> Result<()> {
        use crate::java::nio::mapped_regions::{MapMode, MappedRegion};

        let (vm, thread) = crate::test::thread().await?;
        let regions = vm.resource_manager().get_or_init(MappedRegions::new)?;
        let fd = 666_667i64;
        let _temp = setup_rw_temp_handle(&*vm, fd, 64).await?;

        let heap_addr = vm.native_memory().allocate(32).expect("heap alloc");
        vm.native_memory().write_bytes(heap_addr, b"hello");
        regions
            .register(
                &*vm,
                heap_addr,
                MappedRegion {
                    channel_fd: Some(fd),
                    position: 0,
                    length: 32,
                    mode: MapMode::ReadWrite,
                    file_key: None,
                    path: None,
                },
            )
            .await?;
        assert_eq!(
            force_0(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Long(heap_addr),
                    Value::Long(32),
                ]),
            )
            .await?,
            None
        );

        regions.backing_files.remove(&heap_addr).await;
        assert!(
            force_0(
                thread,
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Long(heap_addr),
                    Value::Long(32),
                ]),
            )
            .await
            .is_err()
        );
        regions.unmap(&*vm, heap_addr, 32).await;
        vm.file_handles().remove(&fd).await;
        Ok(())
    }
}
