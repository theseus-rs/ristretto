//! Per-VM registry of memory-mapped file regions.
//!
//! On native targets, `MappedRegions::map_file` creates real OS memory mappings (`mmap` on Unix,
//! `CreateFileMappingW` + `MapViewOfFile` on Windows) registered directly inside
//! [`ristretto_types::NativeMemory`], giving live cross-mapping and `FileChannel` coherence,
//! copy-on-write `PRIVATE` semantics, and real `msync`/`mincore`/`madvise`/`munmap` behavior.
//! On WebAssembly targets, it falls back to a copy-emulated `NativeMemory` allocation flushed back
//! on `force0` and channel reads.

#[cfg(not(target_family = "wasm"))]
use crate::java::nio::os_mapping::OsMapping;
use crate::sun::nio::fs::managed_files;
use ahash::AHashMap;
use ristretto_gc::sync::Mutex;
use ristretto_types::JavaError::{IoException, OutOfMemoryError};
use ristretto_types::handles::FileHandleManager;
use ristretto_types::{Result, VM};
use std::io;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Maximum mapped region size accepted by `map_file` (matches `NativeMemory` limit).
const MAX_MAPPED_REGION_BYTES: usize = 512 * 1024 * 1024;

/// The protection / access mode for a memory-mapped region.
///
/// Mirrors the constants used by `sun.nio.ch.FileChannelImpl`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MapMode {
    /// Read-only mapping (`MAP_RO = 0`).
    ReadOnly,
    /// Read/write shared mapping (`MAP_RW = 1`). Changes are flushed back to the file by
    /// `force`.
    ReadWrite,
    /// Private (copy-on-write) mapping (`MAP_PV = 2`). Changes are not flushed back to the
    /// file.
    Private,
}

impl MapMode {
    /// Decodes the integer mode passed by the JDK (`MAP_RO=0`, `MAP_RW=1`, `MAP_PV=2`).
    #[must_use]
    pub fn from_int(prot: i32) -> Option<Self> {
        match prot {
            0 => Some(Self::ReadOnly),
            1 => Some(Self::ReadWrite),
            2 => Some(Self::Private),
            _ => None,
        }
    }

    /// Returns true if changes to this region should be flushed back to the underlying file by
    /// `force0`.
    #[must_use]
    pub fn is_writable_back_to_file(self) -> bool {
        matches!(self, Self::ReadWrite)
    }
}

/// Metadata describing a single memory-mapped file region.
#[derive(Clone, Debug)]
pub struct MappedRegion {
    /// Underlying file descriptor (as managed by `vm.file_handles()`).
    pub channel_fd: Option<i64>,
    /// File offset of the start of the mapping (always non-negative).
    pub position: u64,
    /// Size of the mapping in bytes.
    pub length: usize,
    /// Mode the region was mapped with.
    pub mode: MapMode,
    /// Stable host file identity for this mapping, when the platform exposes one. Unix uses
    /// `(st_dev, st_ino)`. This prevents fd-number reuse from attaching an old mapping to a new
    /// file.
    pub file_key: Option<(u64, u64)>,
    /// Canonicalized path of the underlying file, if known. Used (on Windows) to refuse
    /// `DeleteFile0` for files with active mappings.
    pub path: Option<String>,
}

/// Per-VM registry storing all currently-active memory-mapped file regions, keyed by their base
/// address in `NativeMemory`.
#[derive(Debug)]
pub struct MappedRegions {
    regions: Mutex<AHashMap<i64, MappedRegion>>,
    // Mapping addresses are unique for the life of the VM, including after a channel closes.
    pub(crate) backing_files: FileHandleManager,
    /// Reference-counted set of canonicalized file paths that currently have one or more
    /// active mappings. Used (on Windows) to refuse `DeleteFile0` for mapped files.
    mapped_paths: Mutex<AHashMap<String, usize>>,
    /// Number of active heap-emulated writable mappings requiring software flush on channel reads
    /// (always `0` on native Unix with real OS `mmap`).
    emulated_writable_count: AtomicUsize,
}

impl Default for MappedRegions {
    fn default() -> Self {
        Self::new()
    }
}

impl MappedRegions {
    #[must_use]
    pub fn new() -> Self {
        Self {
            regions: Mutex::default(),
            mapped_paths: Mutex::default(),
            backing_files: FileHandleManager::default(),
            emulated_writable_count: AtomicUsize::new(0),
        }
    }

    /// Lock-free check for whether any heap-emulated writable mapping currently exists.
    #[inline]
    #[must_use]
    pub fn has_emulated_writable_mappings(&self) -> bool {
        self.emulated_writable_count.load(Ordering::Acquire) != 0
    }

    /// Creates and registers a memory mapping for `[position, position + length)` of `fd`.
    ///
    /// On native targets this creates a real OS memory mapping (`mmap` / `MapViewOfFile`).
    /// On WebAssembly it falls back to a copy-emulated `NativeMemory` allocation.
    #[expect(clippy::too_many_arguments)]
    pub(crate) async fn map_file<V: VM>(
        &self,
        vm: &V,
        fd: i64,
        mode: MapMode,
        position: u64,
        length: usize,
        file_key: Option<(u64, u64)>,
        path: Option<String>,
    ) -> Result<i64> {
        if length > MAX_MAPPED_REGION_BYTES {
            return Err(OutOfMemoryError(format!("Unable to map {length} bytes")).into());
        }

        #[cfg(not(target_family = "wasm"))]
        let address = if length == 0 {
            vm.native_memory()
                .allocate(1)
                .ok_or_else(|| OutOfMemoryError("Unable to map 0 bytes".to_string()))?
        } else {
            // Closing even a temporary dup releases all POSIX record locks
            // held by this process for the file. mmap needs only a borrow.
            #[cfg(unix)]
            let mapping = managed_files::with_file(vm, fd, |file| {
                OsMapping::map_file(file, mode, position, length)
            })
            .await;
            #[cfg(windows)]
            let mapping = {
                let cloned = managed_files::clone_file_handle(vm, fd)
                    .await
                    .map_err(|error| IoException(format!("map0: {error}")))?;
                let std_file = cloned.file.into_std().await;
                OsMapping::map_file(&std_file, mode, position, length)
            };
            let mapping = mapping.map_err(|error| match error.kind() {
                io::ErrorKind::OutOfMemory => ristretto_types::Error::from(OutOfMemoryError(
                    format!("Unable to map {length} bytes: {error}"),
                )),
                _ => ristretto_types::Error::from(IoException(format!("map0: {error}"))),
            })?;
            vm.native_memory()
                .register_backing(Box::new(mapping))
                .ok_or_else(|| OutOfMemoryError(format!("Unable to map {length} bytes")))?
        };

        #[cfg(target_family = "wasm")]
        let address = {
            let address = vm
                .native_memory()
                .allocate(length.max(1))
                .ok_or_else(|| OutOfMemoryError(format!("Unable to map {length} bytes")))?;
            if length > 0 {
                // Read in bounded 256 KiB chunks directly into `native_memory` so we never
                // double peak allocation or exceed WASI single-hostcall `fd_pread` fuel limits,
                // and loop until EOF so partial reads don't silently truncate mapped regions.
                const CHUNK_BYTES: usize = 256 * 1024;
                let mut chunk = vec![0u8; length.min(CHUNK_BYTES)];
                let mut offset: usize = 0;
                while offset < length {
                    let want = (length - offset).min(chunk.len());
                    let file_pos = position.saturating_add(offset as u64);
                    let Some(buf) = chunk.get_mut(..want) else {
                        break;
                    };
                    let n = match managed_files::read_at(vm, fd, buf, file_pos).await {
                        Ok(n) => n,
                        Err(error) => {
                            vm.native_memory().free(address);
                            return Err(IoException(format!("map0: {error}")).into());
                        }
                    };
                    if n == 0 {
                        break;
                    }
                    let dst = address.saturating_add(i64::try_from(offset).unwrap_or(i64::MAX));
                    if let Some(read_bytes) = chunk.get(..n) {
                        vm.native_memory().write_bytes(dst, read_bytes);
                    }
                    offset += n;
                }
            }
            address
        };

        self.register(
            vm,
            address,
            MappedRegion {
                channel_fd: Some(fd),
                position,
                length,
                mode,
                file_key,
                path,
            },
        )
        .await?;
        Ok(address)
    }

    /// Publish a mapping after retaining its backing file when needed for writeback or flush.
    pub(crate) async fn register<V: VM>(
        &self,
        vm: &V,
        address: i64,
        region: MappedRegion,
    ) -> Result<()> {
        // On Unix, real OS `mmap` mappings keep the kernel file description alive until `munmap`
        // and `msync` does not require an open fd. Retain `backing_files` only on Windows (for
        // `FlushFileBuffers` after `FlushViewOfFile`), on WebAssembly, or for heap-emulated test
        // regions.
        #[cfg(unix)]
        let needs_backing_file = !vm.native_memory().is_external_backing(address);
        #[cfg(not(unix))]
        let needs_backing_file = true;

        if needs_backing_file
            && region.mode.is_writable_back_to_file()
            && let Some(fd) = region.channel_fd
        {
            let file = managed_files::clone_file_handle(vm, fd)
                .await
                .map_err(|error| {
                    vm.native_memory().free(address);
                    IoException(format!("map0: {error}"))
                })?;
            if let Err(error) = self.backing_files.insert(address, file).await {
                vm.native_memory().free(address);
                return Err(error);
            }
            self.emulated_writable_count.fetch_add(1, Ordering::Release);
        }
        if let Some(path) = &region.path {
            self.track_path(path.clone());
        }
        self.regions.lock().insert(address, region);
        Ok(())
    }

    pub(crate) async fn unmap<V: VM>(&self, vm: &V, address: i64, length: i64) {
        let address = self
            .find_containing(address, usize::try_from(length).unwrap_or(0))
            .map_or(address, |(base, _)| base);
        let removed = self.regions.lock().remove(&address);
        if let Some(region) = removed {
            if self.backing_files.remove(&address).await.is_some() {
                self.emulated_writable_count.fetch_sub(1, Ordering::Release);
            }
            if let Some(path) = region.path {
                self.release_path(&path);
            }
        }
        vm.native_memory().free(address);
    }

    /// Returns a copy of the region metadata for `address`, if any.
    pub fn get(&self, address: i64) -> Option<MappedRegion> {
        self.regions.lock().get(&address).cloned()
    }

    /// Detach a closed descriptor. A live buffer retains its backing file until unmap.
    pub fn detach_fd(&self, fd: i64) {
        for region in self.regions.lock().values_mut() {
            if region.channel_fd == Some(fd) {
                region.channel_fd = None;
            }
        }
    }

    /// Locate a JDK mapping request. The JDK may round its start down to an OS page
    /// boundary, including bytes of an earlier mapping. The end identifies the target.
    pub fn find_containing(&self, address: i64, length: usize) -> Option<(i64, MappedRegion)> {
        let end = address.checked_add(i64::try_from(length).ok()?)?;
        self.regions
            .lock()
            .iter()
            .filter(|(base, region)| {
                **base < end
                    && address
                        < base.saturating_add(i64::try_from(region.length).unwrap_or(i64::MAX))
            })
            .max_by_key(|(base, _)| **base)
            .map(|(&base, region)| (base, region.clone()))
    }

    /// Write the whole range to the file retained at mapping time, including after channel close.
    pub(crate) async fn write_back(
        &self,
        base: i64,
        mut bytes: &[u8],
        mut position: u64,
    ) -> io::Result<()> {
        while !bytes.is_empty() {
            let count =
                managed_files::write_at_handle(&self.backing_files, base, bytes, position).await?;
            if count == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            bytes = bytes
                .get(count..)
                .ok_or_else(|| io::Error::other("Invalid mapped write count"))?;
            position += u64::try_from(count).map_err(io::Error::other)?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.regions.lock().len()
    }

    /// Returns all registered (address, region) pairs whose `fd` equals `fd` and whose mode
    /// is writable back to the underlying file.
    pub fn writable_entries_for_fd(&self, fd: i64) -> Vec<(i64, MappedRegion)> {
        self.regions
            .lock()
            .iter()
            .filter(|(_, r)| r.channel_fd == Some(fd) && r.mode.is_writable_back_to_file())
            .map(|(addr, region)| (*addr, region.clone()))
            .collect()
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.regions.lock().is_empty()
    }

    /// Records that `path` (a canonicalized file path) currently has an active mapping. Each
    /// call must be balanced by a corresponding `release_path`.
    pub fn track_path(&self, path: String) {
        *self.mapped_paths.lock().entry(path).or_insert(0) += 1;
    }

    /// Releases a previously tracked path. Returns true if the path was tracked.
    pub fn release_path(&self, path: &str) -> bool {
        let mut paths = self.mapped_paths.lock();
        if let Some(count) = paths.get_mut(path) {
            *count -= 1;
            if *count == 0 {
                paths.remove(path);
            }
            true
        } else {
            false
        }
    }

    /// Returns true if `path` currently has any active mapping.
    #[must_use]
    pub fn is_path_mapped(&self, path: &str) -> bool {
        self.mapped_paths.lock().contains_key(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_map_mode_from_int() {
        assert_eq!(MapMode::from_int(0), Some(MapMode::ReadOnly));
        assert_eq!(MapMode::from_int(1), Some(MapMode::ReadWrite));
        assert_eq!(MapMode::from_int(2), Some(MapMode::Private));
        assert_eq!(MapMode::from_int(7), None);
    }

    #[test]
    fn test_writable_back() {
        assert!(!MapMode::ReadOnly.is_writable_back_to_file());
        assert!(MapMode::ReadWrite.is_writable_back_to_file());
        assert!(!MapMode::Private.is_writable_back_to_file());
    }

    #[test]
    fn test_insert_get_remove() {
        let regions = MappedRegions::new();
        regions.regions.lock().insert(
            0x1000,
            MappedRegion {
                channel_fd: Some(5),
                position: 0,
                length: 64,
                mode: MapMode::ReadWrite,
                file_key: None,
                path: None,
            },
        );
        assert_eq!(regions.len(), 1);
        let r = regions.get(0x1000).expect("present");
        assert_eq!(r.channel_fd, Some(5));
        regions.detach_fd(5);
        let r2 = regions.regions.lock().remove(&0x1000).expect("present");
        assert_eq!(r2.channel_fd, None);
        assert_eq!(regions.len(), 0);
    }

    #[test]
    fn test_find_containing() {
        let regions = MappedRegions::new();
        regions.regions.lock().insert(
            0x1000,
            MappedRegion {
                channel_fd: Some(1),
                position: 0,
                length: 100,
                mode: MapMode::ReadWrite,
                file_key: None,
                path: None,
            },
        );
        let (base, _) = regions.find_containing(0x1010, 16).expect("found");
        assert_eq!(base, 0x1000);
        // Region is [0x1000, 0x1064); queries that touch the region (even partially)
        // succeed under overlap semantics, while non-overlapping queries return None.
        let (base, _) = regions.find_containing(0x1050, 100).expect("overlap");
        assert_eq!(base, 0x1000);
        let (base, _) = regions
            .find_containing(0x0F00, 0x200)
            .expect("overlap-left");
        assert_eq!(base, 0x1000);
        let adjacent = regions.get(0x1000).expect("first region");
        regions.regions.lock().insert(0x10100, adjacent);
        assert_eq!(
            regions
                .find_containing(0x1000, 0xf104)
                .map(|(base, _)| base),
            Some(0x10100)
        );
        assert!(regions.find_containing(0x2000, 1).is_none());
        assert!(regions.find_containing(0x0F00, 0x100).is_none());
    }

    #[test]
    fn test_track_release_path() {
        let regions = MappedRegions::new();
        assert!(!regions.is_path_mapped("/x"));
        regions.track_path("/x".to_string());
        regions.track_path("/x".to_string());
        assert!(regions.is_path_mapped("/x"));
        assert!(regions.release_path("/x"));
        assert!(regions.is_path_mapped("/x"));
        assert!(regions.release_path("/x"));
        assert!(!regions.is_path_mapped("/x"));
        assert!(!regions.release_path("/x"));
    }

    #[tokio::test]
    async fn test_map_file_zero_length_and_error_paths() -> Result<()> {
        let (vm, _thread) = crate::test::thread().await?;
        let regions = MappedRegions::new();

        // Zero-length mapping allocates a 1-byte sentinel and unmaps cleanly.
        let zero_addr = regions
            .map_file(&*vm, 999_999, MapMode::ReadOnly, 0, 0, None, None)
            .await?;
        assert!(zero_addr != 0);
        assert_eq!(regions.get(zero_addr).map(|r| r.length), Some(0));
        regions.unmap(&*vm, zero_addr, 0).await;
        assert!(regions.get(zero_addr).is_none());

        // Non-zero length with invalid fd fails cleanly.
        assert!(
            regions
                .map_file(&*vm, 999_999, MapMode::ReadOnly, 0, 64, None, None)
                .await
                .is_err()
        );

        // Registering a writable heap-emulated region with an invalid fd frees the address and errors.
        let heap_addr = vm
            .native_memory()
            .allocate(16)
            .ok_or_else(|| OutOfMemoryError("alloc".to_string()))?;
        assert!(
            regions
                .register(
                    &*vm,
                    heap_addr,
                    MappedRegion {
                        channel_fd: Some(999_999),
                        position: 0,
                        length: 16,
                        mode: MapMode::ReadWrite,
                        file_key: None,
                        path: None,
                    },
                )
                .await
                .is_err()
        );

        // Mapping a read-only file descriptor with `MapMode::ReadWrite` exercises OS map error mapping.
        #[cfg(not(target_family = "wasm"))]
        {
            use ristretto_types::handles::{FileHandle, FileModeFlags};
            let temp = tempfile::NamedTempFile::new()
                .map_err(|e| IoException(format!("tempfile: {e}")))?;
            std::fs::write(temp.path(), b"hello world")
                .map_err(|e| IoException(format!("write: {e}")))?;
            let ro_file = tokio::fs::File::open(temp.path())
                .await
                .map_err(|e| IoException(format!("open: {e}")))?;
            let ro_fd = 888_888i64;
            vm.file_handles()
                .insert(
                    ro_fd,
                    FileHandle::new(ro_file, false, FileModeFlags::empty()),
                )
                .await?;
            assert!(
                regions
                    .map_file(&*vm, ro_fd, MapMode::ReadWrite, 0, 11, None, None)
                    .await
                    .is_err()
            );
            vm.file_handles().remove(&ro_fd).await;
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_mapped_regions_default_and_size_limit() -> Result<()> {
        let regions = MappedRegions::default();
        assert!(regions.is_empty());

        let (vm, _thread) = crate::test::thread().await?;
        assert!(
            regions
                .map_file(
                    &*vm,
                    1,
                    MapMode::ReadOnly,
                    0,
                    MAX_MAPPED_REGION_BYTES + 1,
                    None,
                    None,
                )
                .await
                .is_err()
        );
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    async fn insert_rw_temp_file<V: VM>(
        vm: &V,
        fd: i64,
    ) -> Result<(tempfile::NamedTempFile, String)> {
        use ristretto_types::handles::{FileHandle, FileModeFlags};

        let temp =
            tempfile::NamedTempFile::new().map_err(|e| IoException(format!("tempfile: {e}")))?;
        std::fs::write(temp.path(), b"0123456789abcdef")
            .map_err(|e| IoException(format!("write: {e}")))?;
        let path_str = temp.path().to_string_lossy().into_owned();
        let rw_file = tokio::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(temp.path())
            .await
            .map_err(|e| IoException(format!("open: {e}")))?;
        vm.file_handles()
            .insert(fd, FileHandle::new(rw_file, false, FileModeFlags::empty()))
            .await?;
        Ok((temp, path_str))
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn test_mapped_regions_writable_and_write_back() -> Result<()> {
        let regions = MappedRegions::new();
        let (vm, _thread) = crate::test::thread().await?;
        let fd = 777_777i64;
        let (_temp, path_str) = insert_rw_temp_file(&*vm, fd).await?;

        let addr = regions
            .map_file(
                &*vm,
                fd,
                MapMode::ReadWrite,
                0,
                16,
                None,
                Some(path_str.clone()),
            )
            .await?;
        assert!(!regions.is_empty());
        assert!(regions.is_path_mapped(&path_str));
        assert_eq!(regions.writable_entries_for_fd(fd).len(), 1);
        assert!(regions.writable_entries_for_fd(fd + 1).is_empty());

        let heap_addr = vm
            .native_memory()
            .allocate(16)
            .ok_or_else(|| OutOfMemoryError("alloc".to_string()))?;
        regions
            .register(
                &*vm,
                heap_addr,
                MappedRegion {
                    channel_fd: Some(fd),
                    position: 0,
                    length: 16,
                    mode: MapMode::ReadWrite,
                    file_key: None,
                    path: Some(path_str.clone()),
                },
            )
            .await?;
        regions
            .write_back(heap_addr, b"ABCD", 4)
            .await
            .map_err(|e| IoException(format!("write_back: {e}")))?;
        assert!(regions.write_back(0xDEAD, b"X", 0).await.is_err());

        regions.detach_fd(fd + 99);
        regions.detach_fd(fd);
        regions.unmap(&*vm, heap_addr, 16).await;
        regions.unmap(&*vm, addr, 16).await;
        assert!(!regions.is_path_mapped(&path_str));
        vm.file_handles().remove(&fd).await;
        Ok(())
    }
}
