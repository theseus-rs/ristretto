#[cfg(target_family = "wasm")]
use portable_atomic::AtomicI64;
use smallvec::SmallVec;
use std::collections::BTreeMap;
#[cfg(target_family = "wasm")]
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};
use tokio::sync::watch;

use ristretto_gc::sync::{Mutex, RwLock};

const MAX_NATIVE_ALLOCATION_BYTES: usize = 512 * 1024 * 1024;
#[cfg(not(target_family = "wasm"))]
const PAGE_SIZE: usize = 4096;

/// A single page-aligned block of host memory.
///
/// Storing allocations as `Box<[PageBlock]>` provides pinned, 4096-byte aligned real host virtual
/// addresses suitable for passing directly to native FFI code without requiring `unsafe` code.
#[cfg(not(target_family = "wasm"))]
#[repr(align(4096))]
#[derive(Clone, Copy)]
struct PageBlock([u8; PAGE_SIZE]);

#[cfg(not(target_family = "wasm"))]
impl std::fmt::Debug for PageBlock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PageBlock").finish_non_exhaustive()
    }
}

/// Backing storage for a single VM-managed native memory allocation.
#[cfg(not(target_family = "wasm"))]
#[derive(Debug)]
struct ManagedBuffer {
    blocks: Box<[PageBlock]>,
    len: usize,
}

#[cfg(not(target_family = "wasm"))]
impl ManagedBuffer {
    fn allocate(len: usize) -> Option<(i64, Self)> {
        let page_count = len.div_ceil(PAGE_SIZE).max(1);
        let mut blocks = Vec::new();
        blocks.try_reserve_exact(page_count).ok()?;
        blocks.resize(page_count, PageBlock([0u8; PAGE_SIZE]));
        let blocks = blocks.into_boxed_slice();
        let address = i64::try_from(blocks.as_ptr().expose_provenance()).ok()?;
        Some((address, Self { blocks, len }))
    }

    fn len(&self) -> usize {
        self.len
    }

    fn copy_to(&self, offset: usize, dst: &mut [u8]) -> Option<()> {
        let end = offset.checked_add(dst.len())?;
        if end > self.len {
            return None;
        }
        let mut pos = offset;
        let mut written = 0;
        while written < dst.len() {
            let page = pos / PAGE_SIZE;
            let page_off = pos % PAGE_SIZE;
            let chunk = (PAGE_SIZE - page_off).min(dst.len() - written);
            let block = self.blocks.get(page)?;
            let src_slice = block.0.get(page_off..page_off + chunk)?;
            let dst_slice = dst.get_mut(written..written + chunk)?;
            dst_slice.copy_from_slice(src_slice);
            pos += chunk;
            written += chunk;
        }
        Some(())
    }

    fn copy_from(&mut self, offset: usize, src: &[u8]) -> Option<()> {
        let end = offset.checked_add(src.len())?;
        if end > self.len {
            return None;
        }
        let mut pos = offset;
        let mut read = 0;
        while read < src.len() {
            let page = pos / PAGE_SIZE;
            let page_off = pos % PAGE_SIZE;
            let chunk = (PAGE_SIZE - page_off).min(src.len() - read);
            let block = self.blocks.get_mut(page)?;
            let dst_slice = block.0.get_mut(page_off..page_off + chunk)?;
            let src_slice = src.get(read..read + chunk)?;
            dst_slice.copy_from_slice(src_slice);
            pos += chunk;
            read += chunk;
        }
        Some(())
    }

    fn read_with<F, R>(&self, offset: usize, len: usize, f: F) -> Option<R>
    where
        F: FnOnce(&[u8]) -> R,
    {
        let end = offset.checked_add(len)?;
        if end > self.len {
            return None;
        }
        if len == 0 {
            return Some(f(&[]));
        }
        let start_page = offset / PAGE_SIZE;
        let end_page = (end - 1) / PAGE_SIZE;
        if start_page == end_page {
            let page_off = offset % PAGE_SIZE;
            let slice = self
                .blocks
                .get(start_page)?
                .0
                .get(page_off..page_off + len)?;
            return Some(f(slice));
        }
        if len <= 16 {
            let mut stack_buf = [0u8; 16];
            let slice = stack_buf.get_mut(..len)?;
            self.copy_to(offset, slice)?;
            return Some(f(slice));
        }
        let mut buf = Vec::new();
        buf.try_reserve_exact(len).ok()?;
        buf.resize(len, 0);
        self.copy_to(offset, &mut buf)?;
        Some(f(&buf))
    }

    fn compare_exchange<const N: usize>(
        &mut self,
        offset: usize,
        expected: [u8; N],
        replacement: [u8; N],
    ) -> Option<[u8; N]> {
        let mut old = [0u8; N];
        self.copy_to(offset, &mut old)?;
        if old == expected {
            self.copy_from(offset, &replacement)?;
        }
        Some(old)
    }

    fn read_cstring(&self, offset: usize) -> Option<Vec<u8>> {
        if offset > self.len {
            return None;
        }
        let mut result = Vec::new();
        let mut pos = offset;
        while pos < self.len {
            let page = pos / PAGE_SIZE;
            let page_off = pos % PAGE_SIZE;
            let remaining = self.len - pos;
            let chunk_len = (PAGE_SIZE - page_off).min(remaining);
            let slice = self
                .blocks
                .get(page)?
                .0
                .get(page_off..page_off + chunk_len)?;
            if let Some(nul_pos) = slice.iter().position(|&b| b == 0) {
                let tail = slice.get(..nul_pos)?;
                result.try_reserve_exact(tail.len()).ok()?;
                result.extend_from_slice(tail);
                return Some(result);
            }
            result.try_reserve(slice.len()).ok()?;
            result.extend_from_slice(slice);
            pos += chunk_len;
        }
        Some(result)
    }
}

/// Backing storage for a single VM-managed native memory allocation on WebAssembly.
#[cfg(target_family = "wasm")]
#[derive(Debug)]
struct ManagedBuffer(Vec<u8>);

#[cfg(target_family = "wasm")]
impl ManagedBuffer {
    fn len(&self) -> usize {
        self.0.len()
    }

    fn copy_to(&self, offset: usize, dst: &mut [u8]) -> Option<()> {
        let end = offset.checked_add(dst.len())?;
        let source = self.0.get(offset..end)?;
        dst.copy_from_slice(source);
        Some(())
    }

    fn copy_from(&mut self, offset: usize, src: &[u8]) -> Option<()> {
        let end = offset.checked_add(src.len())?;
        let destination = self.0.get_mut(offset..end)?;
        destination.copy_from_slice(src);
        Some(())
    }

    fn read_with<F, R>(&self, offset: usize, len: usize, f: F) -> Option<R>
    where
        F: FnOnce(&[u8]) -> R,
    {
        let end = offset.checked_add(len)?;
        self.0.get(offset..end).map(f)
    }

    fn compare_exchange<const N: usize>(
        &mut self,
        offset: usize,
        expected: [u8; N],
        replacement: [u8; N],
    ) -> Option<[u8; N]> {
        let word = self.0.get_mut(offset..offset.checked_add(N)?)?;
        let old = <[u8; N]>::try_from(&*word).ok()?;
        if old == expected {
            word.copy_from_slice(&replacement);
        }
        Some(old)
    }

    fn read_cstring(&self, offset: usize) -> Option<Vec<u8>> {
        let bytes = self.0.get(offset..)?;
        let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
        let source = bytes.get(..end)?;
        let mut result = Vec::new();
        result.try_reserve_exact(end).ok()?;
        result.extend_from_slice(source);
        Some(result)
    }
}

/// Held by a Java frame from before its session checks through its final memory operation.
#[derive(Debug)]
pub struct ScopedAccess {
    sessions: SmallVec<[i64; 2]>,
    finished: watch::Sender<()>,
}

/// Per-VM native memory manager.
#[derive(Debug)]
pub struct NativeMemory {
    #[cfg(target_family = "wasm")]
    next_address: AtomicI64,
    memory: RwLock<BTreeMap<i64, RwLock<ManagedBuffer>>>,
    scoped_accesses: Mutex<Vec<Weak<ScopedAccess>>>,
}

impl Default for NativeMemory {
    fn default() -> Self {
        Self::new()
    }
}

impl NativeMemory {
    /// Byte alignment of virtual memory mappings.
    pub const PAGE_ALIGNMENT: i64 = 4096;

    /// Creates a new `NativeMemory` instance.
    #[must_use]
    pub fn new() -> Self {
        Self {
            #[cfg(target_family = "wasm")]
            next_address: AtomicI64::new(0x1000_0000),
            memory: RwLock::new(BTreeMap::new()),
            scoped_accesses: Mutex::new(Vec::new()),
        }
    }

    /// Register each non-null session used by a scoped Java access, including both ends of a copy.
    #[must_use]
    pub fn begin_scoped_access(
        &self,
        sessions: impl Iterator<Item = i64>,
    ) -> Option<Arc<ScopedAccess>> {
        let sessions: SmallVec<_> = sessions.collect();
        if sessions.is_empty() {
            return None;
        }
        let access = Arc::new(ScopedAccess {
            sessions,
            finished: watch::Sender::new(()),
        });
        let mut active = self.scoped_accesses.lock();
        active.retain(|access| access.strong_count() != 0);
        active.push(Arc::downgrade(&access));
        Some(access)
    }

    /// Snapshot the accesses that may already have passed the Java session's validity check.
    /// Each channel closes when its frame exits, including on exceptional return.
    pub fn scope_accesses(&self, session: i64) -> Vec<watch::Receiver<()>> {
        self.scoped_accesses
            .lock()
            .iter()
            .filter_map(Weak::upgrade)
            .filter(|access| access.sessions.contains(&session))
            .map(|access| access.finished.subscribe())
            .collect()
    }

    /// Allocates a block of memory and returns the base address.
    ///
    /// On native targets the returned address is a real, pinned, 4096-byte aligned host virtual
    /// address that can be passed directly to native FFI functions. On WebAssembly a synthetic
    /// page-aligned address is returned.
    ///
    /// Returns [`None`] when the requested block cannot be represented or reserved.
    pub fn allocate(&self, size: usize) -> Option<i64> {
        if size > MAX_NATIVE_ALLOCATION_BYTES {
            return None;
        }

        #[cfg(not(target_family = "wasm"))]
        {
            let (address, buffer) = ManagedBuffer::allocate(size)?;
            self.memory.write().insert(address, RwLock::new(buffer));
            Some(address)
        }

        #[cfg(target_family = "wasm")]
        {
            let size_i64 = i64::try_from(size).ok()?;
            let allocation_size = size_i64.checked_add(Self::PAGE_ALIGNMENT)?;
            let mut bytes = Vec::new();
            if bytes.try_reserve_exact(size).is_err() {
                return None;
            }
            bytes.resize(size, 0);

            // Keep every allocation page-aligned even when the preceding allocation has an odd size.
            let address = loop {
                let current = self.next_address.load(Ordering::Relaxed);
                let aligned = current
                    .checked_add(Self::PAGE_ALIGNMENT - 1)
                    .map(|address| address & !(Self::PAGE_ALIGNMENT - 1))?;
                let next = aligned.checked_add(allocation_size)?;
                if self
                    .next_address
                    .compare_exchange_weak(current, next, Ordering::Relaxed, Ordering::Relaxed)
                    .is_ok()
                {
                    break aligned;
                }
            };
            self.memory
                .write()
                .insert(address, RwLock::new(ManagedBuffer(bytes)));
            Some(address)
        }
    }

    /// Reallocates a block of memory to `new_size`, preserving `min(old_size, new_size)` bytes.
    ///
    /// Follows `Unsafe.reallocateMemory` / C `realloc` semantics:
    /// - `new_size == 0` frees `address` (if non-zero) and returns `Some(0)`.
    /// - `address == 0` allocates a fresh block of `new_size` bytes.
    /// - On allocation failure, leaves the existing allocation untouched and returns `None`.
    pub fn reallocate(&self, address: i64, new_size: usize) -> Option<i64> {
        if new_size == 0 {
            if address != 0 {
                self.free(address);
            }
            return Some(0);
        }
        if address == 0 {
            return self.allocate(new_size);
        }

        let new_address = self.allocate(new_size)?;
        if let Some(old_len) = self.remaining_len(address) {
            let copy_len = old_len.min(new_size);
            if copy_len > 0
                && let Some(old_bytes) = self.try_read_bytes(address, copy_len)
            {
                let _ = self.try_write_bytes(new_address, &old_bytes);
            }
        }
        self.free(address);
        Some(new_address)
    }

    /// Frees the memory at the given address.
    pub fn free(&self, address: i64) {
        self.memory.write().remove(&address);
    }

    /// Reads `len` bytes starting at `address`.
    pub fn read_bytes(&self, address: i64, len: usize) -> Vec<u8> {
        self.try_read_bytes(address, len).unwrap_or_else(|| {
            if len > MAX_NATIVE_ALLOCATION_BYTES {
                return Vec::new();
            }
            let mut bytes = Vec::new();
            if bytes.try_reserve_exact(len).is_ok() {
                bytes.resize(len, 0);
            }
            bytes
        })
    }

    /// Tries to read `len` bytes starting at `address`.
    ///
    /// # Returns
    ///
    /// `None` if the address is not in any allocated region.
    pub fn try_read_bytes(&self, address: i64, len: usize) -> Option<Vec<u8>> {
        let guard = self.memory.read();
        let (&base, buf_lock) = guard.range(..=address).next_back()?;
        let offset = offset_from_base(address, base);
        let buf = buf_lock.read();
        let end = offset.checked_add(len)?;
        if end > buf.len() {
            return None;
        }
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(len).ok()?;
        bytes.resize(len, 0);
        buf.copy_to(offset, &mut bytes)?;
        Some(bytes)
    }

    /// Returns the number of bytes from `address` to the end of its allocation.
    #[must_use]
    pub fn remaining_len(&self, address: i64) -> Option<usize> {
        let guard = self.memory.read();
        let (&base, buf_lock) = guard.range(..=address).next_back()?;
        let offset = offset_from_base(address, base);
        let buf = buf_lock.read();
        buf.len().checked_sub(offset)
    }

    /// Reads a value from native memory using a closure, avoiding `Vec` allocation.
    ///
    /// # Returns
    ///
    /// `None` if the address range is not within any allocation.
    pub fn read_with<F, R>(&self, address: i64, len: usize, f: F) -> Option<R>
    where
        F: FnOnce(&[u8]) -> R,
    {
        let guard = self.memory.read();
        let (&base, buf_lock) = guard.range(..=address).next_back()?;
        let offset = offset_from_base(address, base);
        let buf = buf_lock.read();
        buf.read_with(offset, len, f)
    }

    /// Compare and exchange a native word while holding the allocation's write lock.
    pub fn compare_exchange<const N: usize>(
        &self,
        address: i64,
        expected: [u8; N],
        replacement: [u8; N],
    ) -> Option<[u8; N]> {
        let memory = self.memory.read();
        let (&base, block) = memory.range(..=address).next_back()?;
        let start = offset_from_base(address, base);
        let mut block = block.write();
        block.compare_exchange(start, expected, replacement)
    }

    /// Reads a single `i8` from `address`.
    pub fn read_i8(&self, address: i64) -> Option<i8> {
        self.read_with(address, 1, |bytes| {
            bytes.first().copied().map(u8::cast_signed)
        })
        .flatten()
    }

    /// Reads a single `i16` (native endian) from `address`.
    pub fn read_i16(&self, address: i64) -> Option<i16> {
        self.read_with(address, 2, |bytes| {
            <[u8; 2]>::try_from(bytes).map(i16::from_ne_bytes).ok()
        })
        .flatten()
    }

    /// Reads a single `i32` (native endian) from `address`.
    pub fn read_i32(&self, address: i64) -> Option<i32> {
        self.read_with(address, 4, |bytes| {
            <[u8; 4]>::try_from(bytes).map(i32::from_ne_bytes).ok()
        })
        .flatten()
    }

    /// Reads a single `i64` (native endian) from `address`.
    pub fn read_i64(&self, address: i64) -> Option<i64> {
        self.read_with(address, 8, |bytes| {
            <[u8; 8]>::try_from(bytes).map(i64::from_ne_bytes).ok()
        })
        .flatten()
    }

    /// Reads a single `f32` (native endian) from `address`.
    pub fn read_f32(&self, address: i64) -> Option<f32> {
        self.read_with(address, 4, |bytes| {
            <[u8; 4]>::try_from(bytes).map(f32::from_ne_bytes).ok()
        })
        .flatten()
    }

    /// Reads a single `f64` (native endian) from `address`.
    pub fn read_f64(&self, address: i64) -> Option<f64> {
        self.read_with(address, 8, |bytes| {
            <[u8; 8]>::try_from(bytes).map(f64::from_ne_bytes).ok()
        })
        .flatten()
    }

    /// Writes `data` starting at `address`.
    pub fn write_bytes(&self, address: i64, data: &[u8]) {
        let _written = self.try_write_bytes(address, data);
    }

    /// Tries to write `data` starting at `address`.
    ///
    /// Returns `false` when the complete destination range is not contained in a live
    /// allocation. Native intrinsics use this form so an invalid guest pointer cannot be
    /// mistaken for a successful OS operation.
    #[must_use]
    pub fn try_write_bytes(&self, address: i64, data: &[u8]) -> bool {
        let guard = self.memory.read();
        if let Some((&base, buf_lock)) = guard.range(..=address).next_back() {
            let offset = offset_from_base(address, base);
            let mut buf = buf_lock.write();
            return buf.copy_from(offset, data).is_some();
        }
        false
    }

    /// Writes a single `i8` to `address`.
    pub fn write_i8(&self, address: i64, value: i8) {
        self.write_bytes(address, &[value.cast_unsigned()]);
    }

    /// Writes a single `i16` (native endian) to `address`.
    pub fn write_i16(&self, address: i64, value: i16) {
        self.write_bytes(address, &value.to_ne_bytes());
    }

    /// Writes a single `i32` (native endian) to `address`.
    pub fn write_i32(&self, address: i64, value: i32) {
        self.write_bytes(address, &value.to_ne_bytes());
    }

    /// Writes a single `i64` (native endian) to `address`.
    pub fn write_i64(&self, address: i64, value: i64) {
        self.write_bytes(address, &value.to_ne_bytes());
    }

    /// Writes a single `f32` (native endian) to `address`.
    pub fn write_f32(&self, address: i64, value: f32) {
        self.write_bytes(address, &value.to_ne_bytes());
    }

    /// Writes a single `f64` (native endian) to `address`.
    pub fn write_f64(&self, address: i64, value: f64) {
        self.write_bytes(address, &value.to_ne_bytes());
    }

    /// Reads a null-terminated C string starting at `address`.
    pub fn read_cstring(&self, address: i64) -> Vec<u8> {
        self.try_read_cstring(address).unwrap_or_default()
    }

    /// Tries to read a null-terminated C string starting at `address`.
    ///
    /// Unlike [`Self::read_cstring`], this distinguishes an invalid address from a valid empty
    /// string. The string is bounded by the allocation containing `address`.
    pub fn try_read_cstring(&self, address: i64) -> Option<Vec<u8>> {
        let guard = self.memory.read();
        let (&base, buf_lock) = guard.range(..=address).next_back()?;
        let offset = offset_from_base(address, base);
        let buf = buf_lock.read();
        buf.read_cstring(offset)
    }

    /// Checks if the given address falls within any managed allocation.
    pub fn contains(&self, address: i64) -> bool {
        let guard = self.memory.read();
        if let Some((&base, buf_lock)) = guard.range(..=address).next_back() {
            let offset = offset_from_base(address, base);
            let buf = buf_lock.read();
            return offset < buf.len();
        }
        false
    }

    /// Checks whether the complete address range belongs to one managed allocation.
    #[must_use]
    pub fn contains_range(&self, address: i64, len: usize) -> bool {
        self.read_with(address, len, |_| ()).is_some()
    }

    /// Invokes `f` with the raw host pointer and byte length of the live allocation slice
    /// `[address, address + len)` while holding the allocation's read lock so the backing
    /// buffer remains pinned and cannot be freed concurrently.
    #[cfg(not(target_family = "wasm"))]
    pub fn with_host_range<F, R>(&self, address: i64, len: usize, f: F) -> Option<R>
    where
        F: FnOnce(*const u8, usize) -> R,
    {
        let guard = self.memory.read();
        let (&base, buf_lock) = guard.range(..=address).next_back()?;
        let offset = offset_from_base(address, base);
        let buf = buf_lock.read();
        let end = offset.checked_add(len)?;
        if end > buf.len() {
            return None;
        }
        let ptr = buf.blocks.as_ptr().cast::<u8>().wrapping_add(offset);
        Some(f(ptr, len))
    }
}

fn offset_from_base(address: i64, base: i64) -> usize {
    address
        .checked_sub(base)
        .and_then(|offset| usize::try_from(offset).ok())
        .unwrap_or(usize::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn allocate(memory: &NativeMemory, size: usize) -> i64 {
        memory.allocate(size).expect("native memory allocation")
    }

    #[test]
    fn test_allocate_and_read_write() {
        let mem = NativeMemory::new();
        let addr = allocate(&mem, 16);
        mem.write_bytes(addr, &[1, 2, 3, 4]);
        let data = mem.read_bytes(addr, 4);
        assert_eq!(data, vec![1, 2, 3, 4]);
    }

    #[test]
    fn test_allocate_page_aligned() {
        let mem = NativeMemory::new();
        let first = allocate(&mem, 1);
        let second = allocate(&mem, 17);
        assert_eq!(first % NativeMemory::PAGE_ALIGNMENT, 0);
        assert_eq!(second % NativeMemory::PAGE_ALIGNMENT, 0);
    }

    #[test]
    fn test_read_write_at_offset() {
        let mem = NativeMemory::new();
        let addr = allocate(&mem, 32);
        mem.write_bytes(addr + 8, &[10, 20, 30]);
        let data = mem.read_bytes(addr + 8, 3);
        assert_eq!(data, vec![10, 20, 30]);
        // Ensure beginning is still zeroed
        let zeros = mem.read_bytes(addr, 8);
        assert_eq!(zeros, vec![0; 8]);
    }

    #[test]
    fn test_try_write_bytes_checks_full_range() {
        let mem = NativeMemory::new();
        let addr = allocate(&mem, 4);
        assert!(mem.try_write_bytes(addr + 1, &[1, 2, 3]));
        assert!(!mem.try_write_bytes(addr + 2, &[4, 5, 6]));
        assert!(!mem.try_write_bytes(addr + 8, &[7]));
        assert_eq!(mem.read_bytes(addr, 4), vec![0, 1, 2, 3]);
    }

    #[test]
    fn test_free() {
        let mem = NativeMemory::new();
        let addr = allocate(&mem, 8);
        mem.write_bytes(addr, &[42]);
        mem.free(addr);
        let data = mem.read_bytes(addr, 1);
        assert_eq!(data, vec![0]);
    }

    #[test]
    fn test_read_cstring() {
        let mem = NativeMemory::new();
        let addr = allocate(&mem, 16);
        mem.write_bytes(addr, b"hello\0world");
        let s = mem.read_cstring(addr);
        assert_eq!(s, b"hello");
    }

    #[test]
    fn test_read_cstring_at_offset() {
        let mem = NativeMemory::new();
        let addr = allocate(&mem, 32);
        mem.write_bytes(addr + 4, b"test\0");
        let s = mem.read_cstring(addr + 4);
        assert_eq!(s, b"test");
    }

    #[test]
    fn test_fallible_access_distinguishes_invalid_ranges() {
        let mem = NativeMemory::new();
        let addr = allocate(&mem, 4);
        assert!(mem.try_write_bytes(addr, b"abc\0"));
        assert_eq!(mem.try_read_cstring(addr), Some(b"abc".to_vec()));
        assert!(!mem.try_write_bytes(addr + 2, b"toolong"));
        assert_eq!(mem.try_read_cstring(addr + 100), None);
        assert_eq!(mem.try_read_bytes(addr + 2, 4), None);
    }

    #[test]
    fn test_contains() {
        let mem = NativeMemory::new();
        let addr = allocate(&mem, 8);
        assert!(mem.contains(addr));
        assert!(!mem.contains(addr + 100));
    }

    #[test]
    fn test_default() {
        let mem = NativeMemory::default();
        let addr = allocate(&mem, 4);
        assert!(mem.contains(addr));
    }

    #[test]
    fn test_isolation() {
        let mem1 = NativeMemory::new();
        let mem2 = NativeMemory::new();
        let addr1 = allocate(&mem1, 8);
        mem1.write_bytes(addr1, &[1, 2, 3]);
        let addr2 = allocate(&mem2, 8);
        mem2.write_bytes(addr2, &[4, 5, 6]);
        // Each instance is independent
        let data1 = mem1.read_bytes(addr1, 3);
        assert_eq!(data1, vec![1, 2, 3]);
        let data2 = mem2.read_bytes(addr2, 3);
        assert_eq!(data2, vec![4, 5, 6]);
    }

    #[test]
    fn test_read_write_i8() {
        let mem = NativeMemory::new();
        let addr = allocate(&mem, 8);
        mem.write_i8(addr, -42);
        assert_eq!(mem.read_i8(addr), Some(-42));
    }

    #[test]
    fn test_read_write_i16() {
        let mem = NativeMemory::new();
        let addr = allocate(&mem, 8);
        mem.write_i16(addr, -1234);
        assert_eq!(mem.read_i16(addr), Some(-1234));
    }

    #[test]
    fn test_read_write_i32() {
        let mem = NativeMemory::new();
        let addr = allocate(&mem, 8);
        mem.write_i32(addr, 0x1234_5678);
        assert_eq!(mem.read_i32(addr), Some(0x1234_5678));
    }

    #[test]
    fn test_read_write_i64() {
        let mem = NativeMemory::new();
        let addr = allocate(&mem, 16);
        mem.write_i64(addr, 0x1234_5678_9ABC_DEF0);
        assert_eq!(mem.read_i64(addr), Some(0x1234_5678_9ABC_DEF0));
    }

    #[test]
    fn test_read_write_f32() {
        let mem = NativeMemory::new();
        let addr = allocate(&mem, 8);
        mem.write_f32(addr, std::f32::consts::PI);
        let val = mem.read_f32(addr).unwrap();
        assert!((val - std::f32::consts::PI).abs() < f32::EPSILON);
    }

    #[test]
    fn test_read_write_f64() {
        let mem = NativeMemory::new();
        let addr = allocate(&mem, 16);
        mem.write_f64(addr, std::f64::consts::PI);
        let val = mem.read_f64(addr).unwrap();
        assert!((val - std::f64::consts::PI).abs() < f64::EPSILON);
    }

    #[test]
    fn test_read_with() {
        let mem = NativeMemory::new();
        let addr = allocate(&mem, 16);
        mem.write_bytes(addr, &[1, 2, 3, 4]);
        let sum = mem.read_with(addr, 4, |bytes| {
            bytes.iter().map(|&b| u32::from(b)).sum::<u32>()
        });
        assert_eq!(sum, Some(10));
    }

    #[test]
    fn test_read_with_out_of_bounds() {
        let mem = NativeMemory::new();
        let addr = allocate(&mem, 4);
        // Try to read more than allocated
        let result = mem.read_with(addr, 8, |_| 42);
        assert_eq!(result, None);
    }

    #[test]
    fn test_try_read_bytes_out_of_bounds() {
        let mem = NativeMemory::new();
        let addr = allocate(&mem, 4);
        assert_eq!(mem.try_read_bytes(addr + 2, 4), None);
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn test_with_host_range() {
        let mem = NativeMemory::new();
        let addr = allocate(&mem, 64);
        let res = mem.with_host_range(addr + 8, 16, |ptr, len| (ptr.expose_provenance(), len));
        let expected_addr = usize::try_from(addr + 8).expect("valid address");
        assert_eq!(res, Some((expected_addr, 16)));
        assert_eq!(mem.with_host_range(addr + 56, 16, |_, len| len), None);
    }

    #[test]
    fn test_large_length_reads_do_not_panic() {
        let mem = NativeMemory::new();
        let addr = allocate(&mem, 4);
        assert_eq!(mem.try_read_bytes(addr, usize::MAX), None);
        assert_eq!(mem.read_with(addr, usize::MAX, |_| 42), None);
        assert_eq!(mem.read_bytes(0x9999_0000, usize::MAX), [] as [u8; 0]);
    }

    #[test]
    fn test_extreme_addresses_do_not_panic() {
        let mem = NativeMemory::new();
        let addr = allocate(&mem, 4);
        assert_eq!(mem.try_read_bytes(i64::MIN, 1), None);
        assert_eq!(mem.try_read_bytes(i64::MAX, 1), None);
        mem.write_bytes(i64::MIN, &[1]);
        mem.write_bytes(i64::MAX, &[1]);
        assert_eq!(mem.read_bytes(addr, 4), vec![0; 4]);
    }

    #[test]
    fn test_unrepresentable_allocation_fails() {
        let mem = NativeMemory::new();
        assert_eq!(mem.allocate(usize::MAX), None);
        assert_eq!(mem.allocate(MAX_NATIVE_ALLOCATION_BYTES + 1), None);
    }

    #[test]
    fn test_write_bytes_out_of_bounds_and_unallocated() {
        let mem = NativeMemory::new();
        let addr = allocate(&mem, 4);
        mem.write_bytes(addr + 3, &[1, 2]);
        assert_eq!(mem.read_bytes(addr, 4), vec![0; 4]);
        mem.write_bytes(0x9999_0000, &[1, 2, 3]);
        assert_eq!(mem.read_bytes(0x9999_0000, 3), vec![0; 3]);
        mem.write_bytes(addr - 1, &[1]);
        assert_eq!(mem.read_bytes(addr, 4), vec![0; 4]);
    }

    #[test]
    fn test_read_cstring_invalid_addresses() {
        let mem = NativeMemory::new();
        let addr = allocate(&mem, 4);
        assert_eq!(mem.read_cstring(addr + 4), Vec::<u8>::new());
        assert_eq!(mem.read_cstring(addr - 1), Vec::<u8>::new());
        assert_eq!(mem.read_cstring(0x9999_0000), Vec::<u8>::new());
    }

    #[test]
    fn test_contains_at_allocation_end_and_unallocated() {
        let mem = NativeMemory::new();
        let addr = allocate(&mem, 4);
        assert!(mem.contains_range(addr, 4));
        assert!(!mem.contains_range(addr + 2, 4));
        assert!(!mem.contains(addr + 4));
        assert!(!mem.contains(0x9999_0000));
    }

    #[test]
    fn test_typed_read_unallocated() {
        let mem = NativeMemory::new();
        assert_eq!(mem.read_i8(0x9999_0000), None);
        assert_eq!(mem.read_i16(0x9999_0000), None);
        assert_eq!(mem.read_i32(0x9999_0000), None);
        assert_eq!(mem.read_i64(0x9999_0000), None);
        assert_eq!(mem.read_f32(0x9999_0000), None);
        assert_eq!(mem.read_f64(0x9999_0000), None);
    }

    #[test]
    fn test_typed_read_out_of_bounds() {
        let mem = NativeMemory::new();
        let addr = allocate(&mem, 1);
        assert_eq!(mem.read_i8(addr + 1), None);
        assert_eq!(mem.read_i16(addr), None);
        assert_eq!(mem.read_i32(addr), None);
        assert_eq!(mem.read_i64(addr), None);
        assert_eq!(mem.read_f32(addr), None);
        assert_eq!(mem.read_f64(addr), None);
    }

    #[test]
    fn test_multiple_allocations_lookup() {
        let mem = NativeMemory::new();
        let addr1 = allocate(&mem, 64);
        let addr2 = allocate(&mem, 64);
        let addr3 = allocate(&mem, 64);
        mem.write_i32(addr1, 111);
        mem.write_i32(addr2, 222);
        mem.write_i32(addr3, 333);
        assert_eq!(mem.read_i32(addr1), Some(111));
        assert_eq!(mem.read_i32(addr2), Some(222));
        assert_eq!(mem.read_i32(addr3), Some(333));
    }

    #[test]
    fn test_allocations_are_native_aligned() {
        let mem = NativeMemory::new();
        for size in [1, 3, 7, 15, 40, 127] {
            assert_eq!(allocate(&mem, size) % 16, 0);
        }
    }

    #[test]
    #[cfg(not(target_family = "wasm"))]
    fn test_concurrent_reads() {
        use std::sync::Arc;
        let mem = Arc::new(NativeMemory::new());
        let addr = allocate(&mem, 1024);
        mem.write_bytes(addr, &[42u8; 1024]);

        let handles: Vec<_> = std::iter::repeat_with(|| {
            let mem = Arc::clone(&mem);
            std::thread::spawn(move || {
                for _ in 0..1000 {
                    let data = mem.read_bytes(addr, 1024);
                    assert!(data.iter().all(|&b| b == 42));
                    assert!(mem.contains(addr));
                    assert_eq!(mem.read_i32(addr), Some(i32::from_ne_bytes([42; 4])));
                }
            })
        })
        .take(8)
        .collect();

        for h in handles {
            h.join().expect("thread panicked");
        }
    }

    #[test]
    fn test_multipage_crossing_reads_and_writes() {
        let mem = NativeMemory::new();
        let addr = allocate(&mem, 8192);
        // Write across the 4096-byte page boundary
        mem.write_i64(addr + 4092, 0x0102_0304_0506_0708);
        assert_eq!(mem.read_i64(addr + 4092), Some(0x0102_0304_0506_0708));
        // CAS across page boundary
        let old = mem.compare_exchange(
            addr + 4092,
            0x0102_0304_0506_0708i64.to_ne_bytes(),
            0x1122_3344_5566_7788i64.to_ne_bytes(),
        );
        assert_eq!(old, Some(0x0102_0304_0506_0708i64.to_ne_bytes()));
        assert_eq!(mem.read_i64(addr + 4092), Some(0x1122_3344_5566_7788));
        // C string crossing page boundary
        mem.write_bytes(addr + 4093, b"hello_page\0");
        assert_eq!(
            mem.try_read_cstring(addr + 4093),
            Some(b"hello_page".to_vec())
        );
    }

    #[test]
    fn test_reallocate() {
        let mem = NativeMemory::new();
        // Reallocate from 0 allocates
        let addr = mem.reallocate(0, 16).expect("realloc from 0");
        mem.write_bytes(addr, &[1, 2, 3, 4, 5, 6, 7, 8]);
        // Grow preserves bytes
        let grown = mem.reallocate(addr, 64).expect("grow");
        assert!(!mem.contains(addr) || grown == addr);
        assert_eq!(mem.read_bytes(grown, 8), vec![1, 2, 3, 4, 5, 6, 7, 8]);
        // Shrink preserves prefix
        let shrunk = mem.reallocate(grown, 4).expect("shrink");
        assert_eq!(mem.read_bytes(shrunk, 4), vec![1, 2, 3, 4]);
        assert_eq!(mem.remaining_len(shrunk), Some(4));
        // Failed realloc preserves old allocation
        assert_eq!(
            mem.reallocate(shrunk, MAX_NATIVE_ALLOCATION_BYTES + 1),
            None
        );
        assert_eq!(mem.read_bytes(shrunk, 4), vec![1, 2, 3, 4]);
        // Reallocate to 0 frees
        assert_eq!(mem.reallocate(shrunk, 0), Some(0));
        assert!(!mem.contains(shrunk));
    }
}
