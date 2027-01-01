#[cfg(target_family = "wasm")]
use portable_atomic::AtomicI64;
#[cfg(not(target_family = "wasm"))]
use portable_atomic::AtomicU64;
use smallvec::SmallVec;
use std::collections::{BTreeMap, VecDeque};
#[cfg(not(target_family = "wasm"))]
use std::mem::offset_of;
use std::ops::Bound;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use tokio::sync::watch;

use ristretto_gc::sync::{Mutex, RwLock};

/// Granularity bit-shift of the lock-free managed-memory occupancy bitmap (`2 MiB` buckets).
pub const MANAGED_OCCUPANCY_SHIFT: u32 = 21;
/// Byte size of one managed-memory occupancy bucket (`2 MiB`).
pub const MANAGED_OCCUPANCY_BUCKET_BYTES: usize = 1 << MANAGED_OCCUPANCY_SHIFT;
/// Number of 2 MiB buckets in the pinned managed-memory occupancy bitmap (`4096` bits = `512` B).
pub const MANAGED_OCCUPANCY_BITS: usize = 4096;
/// Number of `u64` words in the pinned managed-memory occupancy bitmap.
pub const MANAGED_OCCUPANCY_WORDS: usize = MANAGED_OCCUPANCY_BITS / 64;

/// Number of pinned lock-free managed-memory region slots exposed to Fast-JIT code.
pub const FAST_NATIVE_REGION_SLOTS: usize = 128;
/// Flag bit in [`FastNativeRegionSlot::len_and_flags`] indicating direct writes/CAS are allowed.
pub const FAST_NATIVE_REGION_WRITABLE_BIT: u64 = 1u64 << 63;
/// Bitmask extracting the safe direct-access byte length from [`FastNativeRegionSlot::len_and_flags`].
pub const FAST_NATIVE_REGION_LEN_MASK: u64 = !FAST_NATIVE_REGION_WRITABLE_BIT;

/// Single lock-free managed-memory descriptor polled by Fast-JIT off-heap lowering.
///
/// Writers publish `base` before storing a non-zero `len_and_flags` with `Release`. Removal stores
/// `len_and_flags = 0` (`Release`) while leaving `base` non-zero as a draining tombstone until a
/// thread-local fence handshake completes, preventing ABA reuse and use-after-unmap races.
#[cfg(not(target_family = "wasm"))]
#[repr(C)]
#[derive(Debug)]
pub struct FastNativeRegionSlot {
    /// Base host virtual address (`0` when free; non-zero when live or draining).
    pub base: AtomicU64,
    /// Direct-access byte length (`0` when free or draining), with bit 63 set iff writable.
    pub len_and_flags: AtomicU64,
}

#[cfg(not(target_family = "wasm"))]
impl FastNativeRegionSlot {
    const fn empty() -> Self {
        Self {
            base: AtomicU64::new(0),
            len_and_flags: AtomicU64::new(0),
        }
    }
}

/// Pinned lock-free table of live VM-managed off-heap buffers and OS `mmap` views.
#[cfg(not(target_family = "wasm"))]
#[repr(C)]
#[derive(Debug)]
pub struct FastNativeRegionTable {
    /// Upper bound (`0..=FAST_NATIVE_REGION_SLOTS`) on slot indices that may hold a live region.
    pub active_slots: AtomicU64,
    /// Reserved alignment padding (places `slots` at byte offset `16`).
    pad: u64,
    /// Fixed-size array of live managed-memory descriptors.
    pub slots: [FastNativeRegionSlot; FAST_NATIVE_REGION_SLOTS],
}

#[cfg(not(target_family = "wasm"))]
const _: () = {
    assert!(size_of::<FastNativeRegionSlot>() == 16);
    assert!(offset_of!(FastNativeRegionSlot, base) == 0);
    assert!(offset_of!(FastNativeRegionSlot, len_and_flags) == 8);
    assert!(offset_of!(FastNativeRegionTable, active_slots) == 0);
    assert!(offset_of!(FastNativeRegionTable, slots) == 16);
};

#[cfg(not(target_family = "wasm"))]
impl Default for FastNativeRegionTable {
    fn default() -> Self {
        Self {
            active_slots: AtomicU64::new(0),
            pad: 0,
            slots: [const { FastNativeRegionSlot::empty() }; FAST_NATIVE_REGION_SLOTS],
        }
    }
}

#[cfg(not(target_family = "wasm"))]
impl FastNativeRegionTable {
    /// Inserts a live managed region into the first free slot (caller must hold `memory.write()`).
    fn insert(&self, address: i64, direct_len: usize, writable: bool) {
        if address <= 0 || direct_len == 0 {
            return;
        }
        let Ok(len_u64) = u64::try_from(direct_len) else {
            return;
        };
        if len_u64 > FAST_NATIVE_REGION_LEN_MASK {
            return;
        }
        let base_u64 = address.cast_unsigned();
        let len_and_flags = if writable {
            len_u64 | FAST_NATIVE_REGION_WRITABLE_BIT
        } else {
            len_u64
        };
        for (idx, slot) in self.slots.iter().enumerate() {
            if slot.base.load(Ordering::Relaxed) == 0 {
                slot.base.store(base_u64, Ordering::Relaxed);
                let next_active = (idx + 1) as u64;
                let cur_active = self.active_slots.load(Ordering::Relaxed);
                if next_active > cur_active {
                    self.active_slots.store(next_active, Ordering::Release);
                }
                slot.len_and_flags.store(len_and_flags, Ordering::Release);
                return;
            }
        }
    }

    /// Marks the slot matching `address` as draining (`len_and_flags = 0`) while keeping `base`
    /// non-zero so no concurrent `insert` can recycle the slot before the unmap barrier finishes.
    /// Caller must hold `memory.write()`.
    fn begin_remove(&self, address: i64) -> Option<usize> {
        if address <= 0 {
            return None;
        }
        let base_u64 = address.cast_unsigned();
        let limit = usize::try_from(self.active_slots.load(Ordering::Relaxed))
            .unwrap_or(FAST_NATIVE_REGION_SLOTS)
            .min(FAST_NATIVE_REGION_SLOTS);
        for (idx, slot) in self.slots.iter().take(limit).enumerate() {
            if slot.base.load(Ordering::Relaxed) == base_u64
                && slot.len_and_flags.load(Ordering::Relaxed) != 0
            {
                slot.len_and_flags.store(0, Ordering::Release);
                return Some(idx);
            }
        }
        None
    }

    /// Completes slot removal after the unmap barrier has drained all in-flight JIT readers.
    /// Caller must hold `memory.write()`.
    fn finish_remove(&self, idx: usize) {
        if let Some(slot) = self.slots.get(idx) {
            slot.base.store(0, Ordering::Release);
        }
    }

    /// Lock-free lookup checking whether `[address, address + len)` lies completely within a live
    /// fast region (and is writable when `need_write` is `true`). Updates `last_slot` on hit.
    #[inline]
    #[must_use]
    pub fn contains(
        &self,
        address: i64,
        len: usize,
        need_write: bool,
        last_slot: &mut u64,
    ) -> bool {
        if address <= 0 || len == 0 {
            return false;
        }
        let Ok(len_u64) = u64::try_from(len) else {
            return false;
        };
        if len_u64 > FAST_NATIVE_REGION_LEN_MASK {
            return false;
        }
        let active = usize::try_from(self.active_slots.load(Ordering::Acquire))
            .unwrap_or(FAST_NATIVE_REGION_SLOTS)
            .min(FAST_NATIVE_REGION_SLOTS);
        if active == 0 {
            return false;
        }
        let addr_u64 = address.cast_unsigned();
        let check_slot = |slot: &FastNativeRegionSlot| -> bool {
            let laf = slot.len_and_flags.load(Ordering::Acquire);
            if need_write && (laf & FAST_NATIVE_REGION_WRITABLE_BIT) == 0 {
                return false;
            }
            let reg_len = laf & FAST_NATIVE_REGION_LEN_MASK;
            if reg_len < len_u64 {
                return false;
            }
            let base = slot.base.load(Ordering::Relaxed);
            addr_u64.wrapping_sub(base) <= reg_len - len_u64
        };
        if let Ok(last_idx) = usize::try_from(*last_slot)
            && last_idx < active
            && let Some(slot) = self.slots.get(last_idx)
            && check_slot(slot)
        {
            return true;
        }
        for (idx, slot) in self.slots.iter().take(active).enumerate() {
            if check_slot(slot) {
                *last_slot = idx as u64;
                return true;
            }
        }
        false
    }
}

#[cfg(not(target_family = "wasm"))]
struct UnmapBarrierSlot(RwLock<Option<Arc<dyn Fn() + Send + Sync>>>);

#[cfg(not(target_family = "wasm"))]
impl Default for UnmapBarrierSlot {
    fn default() -> Self {
        Self(RwLock::new(None))
    }
}

#[cfg(not(target_family = "wasm"))]
impl std::fmt::Debug for UnmapBarrierSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UnmapBarrierSlot").finish_non_exhaustive()
    }
}

#[cfg(not(target_family = "wasm"))]
const _: () = assert!(
    size_of::<AtomicU64>() == size_of::<u64>()
        && align_of::<AtomicU64>() >= align_of::<u64>()
        && align_of::<AtomicU64>() == 8
);

const MAX_NATIVE_ALLOCATION_BYTES: usize = 512 * 1024 * 1024;
/// Maximum number of freed range tombstones retained to detect use-after-free accesses.
const MAX_FREED_TOMBSTONES: usize = 16_384;
/// Maximum total bytes of freed backing pages retained in quarantine on native targets.
///
/// Holding ownership of freed backing buffers while their tombstones exist guarantees that the
/// host allocator cannot recycle a tombstoned address for unrelated Rust/C allocations (such as
/// FFM upcall marshalling buffers or libc `malloc`), preventing false-positive use-after-free
/// errors. When a tombstone is evicted, its range is removed before the buffer is dropped.
#[cfg(not(target_family = "wasm"))]
const MAX_FREED_QUARANTINE_BYTES: usize = if cfg!(target_arch = "mips") {
    1024 * 1024
} else if cfg!(target_arch = "powerpc64") {
    4 * 1024 * 1024
} else {
    16 * 1024 * 1024
};
const MAPPING_ALIGNMENT: u16 = if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
    16_384
} else {
    4096
};
#[cfg(not(target_family = "wasm"))]
const PAGE_SIZE: usize = MAPPING_ALIGNMENT as usize;
#[cfg(not(target_family = "wasm"))]
const WORDS_PER_PAGE: usize = PAGE_SIZE / 8;

/// Outcome of attempting a memory access against [`NativeMemory`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NativeAccessResult<T> {
    /// The complete requested range fell within one live managed allocation.
    Managed(T),
    /// The requested range overlapped a live managed allocation (including trailing page slack)
    /// without being fully contained in its logical bounds.
    OutOfBounds,
    /// The requested range overlapped a previously freed managed allocation (use-after-free).
    Freed,
    /// The requested range did not overlap any live or tracked freed managed allocation.
    Unmanaged,
}

/// A single page-aligned block of host memory backed by hardware-atomic 64-bit words.
///
/// Storing allocations as `Box<[PageBlock]>` provides pinned, page-aligned real host virtual
/// addresses suitable for passing directly to native FFI code and performing lock-free hardware
/// atomic compare-and-exchange without requiring `unsafe` code.
#[cfg(not(target_family = "wasm"))]
#[cfg_attr(all(target_os = "macos", target_arch = "aarch64"), repr(align(16384)))]
#[cfg_attr(
    not(all(target_os = "macos", target_arch = "aarch64")),
    repr(align(4096))
)]
struct PageBlock([AtomicU64; WORDS_PER_PAGE]);

#[cfg(not(target_family = "wasm"))]
const _: () = assert!(align_of::<PageBlock>() == PAGE_SIZE && size_of::<PageBlock>() == PAGE_SIZE);

#[cfg(not(target_family = "wasm"))]
impl PageBlock {
    fn zeroed() -> Self {
        Self([const { AtomicU64::new(0) }; WORDS_PER_PAGE])
    }
}

#[cfg(not(target_family = "wasm"))]
impl std::fmt::Debug for PageBlock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PageBlock").finish_non_exhaustive()
    }
}

/// External host memory backing (such as an OS `mmap` / `MapViewOfFile` file mapping) managed
/// inside [`NativeMemory`].
///
/// Implementations own a live, pinned host address range `[base_address, base_address + len)`
/// for the lifetime of the value and release it on [`Drop`].
#[cfg(not(target_family = "wasm"))]
pub trait NativeBacking: std::fmt::Debug + Send + Sync {
    /// Base host virtual address of the logical view.
    fn base_address(&self) -> i64;

    /// Logical byte length of the view.
    fn len(&self) -> usize;

    /// Returns `true` when the logical view is empty.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Backing span length used for out-of-bounds classification.
    fn backing_len(&self) -> usize {
        self.len()
    }

    /// Returns `true` when direct writes/CAS to the backing host pages are permitted.
    fn is_writable(&self) -> bool {
        false
    }

    /// Byte length safely backed for direct hardware load/store without risking `SIGBUS`.
    fn fast_direct_len(&self) -> usize {
        self.len()
    }

    /// Raw host pointer to the start of the logical view.
    fn host_ptr(&self) -> *const u8;

    /// Copies `dst.len()` bytes starting at `offset` into `dst`.
    fn copy_to(&self, offset: usize, dst: &mut [u8]) -> Option<()>;

    /// Copies `src` into the backing starting at `offset`, returning `None` if out of bounds or
    /// read-only.
    fn copy_from(&self, offset: usize, src: &[u8]) -> Option<()>;

    /// Fills `len` bytes starting at `offset` with `value`, returning `None` if out of bounds or
    /// read-only.
    fn fill(&self, offset: usize, len: usize, value: u8) -> Option<()>;

    /// Performs a hardware-atomic compare-and-exchange for naturally aligned 1/2/4/8-byte values,
    /// writing the previous bytes into `previous`.
    fn compare_exchange_atomic(
        &self,
        offset: usize,
        expected: &[u8],
        replacement: &[u8],
        previous: &mut [u8],
    ) -> Option<()>;

    /// Reads a NUL-terminated C string starting at `offset`.
    fn read_cstring(&self, offset: usize) -> Option<Vec<u8>>;

    /// Flushes dirty pages covering `[offset, offset + len)` to durable storage (`msync` /
    /// `FlushViewOfFile`).
    ///
    /// # Errors
    /// Returns an I/O error if the operating system fails to flush the mapping.
    fn sync(&self, offset: usize, len: usize) -> std::io::Result<()>;

    /// Reports whether the pages covering `[offset, offset + len)` are resident in physical memory.
    fn is_loaded(&self, offset: usize, len: usize) -> bool;

    /// Advises the operating system about expected access to `[offset, offset + len)`.
    fn advise(&self, offset: usize, len: usize, will_need: bool);
}

/// Backing storage for a single VM-managed native memory allocation.
#[cfg(not(target_family = "wasm"))]
#[derive(Debug)]
enum ManagedBuffer {
    Heap {
        blocks: Box<[PageBlock]>,
        len: usize,
    },
    External(Box<dyn NativeBacking>),
}

#[cfg(not(target_family = "wasm"))]
impl ManagedBuffer {
    fn allocate(len: usize) -> Option<(i64, Self)> {
        let page_count = len.div_ceil(PAGE_SIZE).max(1);
        let mut blocks = Vec::new();
        blocks.try_reserve_exact(page_count).ok()?;
        blocks.resize_with(page_count, PageBlock::zeroed);
        let blocks = blocks.into_boxed_slice();
        let address = i64::try_from(blocks.as_ptr().expose_provenance()).ok()?;
        Some((address, Self::Heap { blocks, len }))
    }

    fn is_external(&self) -> bool {
        matches!(self, Self::External(_))
    }

    fn external(&self) -> Option<&dyn NativeBacking> {
        match self {
            Self::External(backing) => Some(backing.as_ref()),
            Self::Heap { .. } => None,
        }
    }

    fn len(&self) -> usize {
        match self {
            Self::Heap { len, .. } => *len,
            Self::External(backing) => backing.len(),
        }
    }

    fn backing_len(&self) -> usize {
        match self {
            Self::Heap { blocks, .. } => blocks.len().saturating_mul(PAGE_SIZE),
            Self::External(backing) => backing.backing_len(),
        }
    }

    fn host_ptr(&self) -> *const u8 {
        match self {
            Self::Heap { blocks, .. } => blocks.as_ptr().cast::<u8>(),
            Self::External(backing) => backing.host_ptr(),
        }
    }

    fn copy_to(&self, offset: usize, dst: &mut [u8]) -> Option<()> {
        self.copy_to_ordered(offset, dst, Ordering::Relaxed)
    }

    fn copy_to_ordered(&self, offset: usize, dst: &mut [u8], ordering: Ordering) -> Option<()> {
        match self {
            Self::External(backing) => {
                backing.copy_to(offset, dst)?;
                match ordering {
                    Ordering::Acquire | Ordering::AcqRel | Ordering::SeqCst => {
                        std::sync::atomic::fence(ordering);
                    }
                    _ => {}
                }
            }
            Self::Heap { blocks, len } => {
                let end = offset.checked_add(dst.len())?;
                if end > *len {
                    return None;
                }
                let load_ord = match ordering {
                    Ordering::SeqCst => Ordering::SeqCst,
                    Ordering::Acquire | Ordering::AcqRel => Ordering::Acquire,
                    _ => Ordering::Relaxed,
                };
                let mut pos = offset;
                let mut written = 0;
                while written < dst.len() {
                    let page = pos / PAGE_SIZE;
                    let page_off = pos % PAGE_SIZE;
                    let word_idx = page_off / 8;
                    let lane = page_off % 8;
                    let chunk = (8 - lane).min(dst.len() - written);
                    let word = blocks.get(page)?.0.get(word_idx)?.load(load_ord);
                    let word_bytes = word.to_ne_bytes();
                    let src_slice = word_bytes.get(lane..lane + chunk)?;
                    let dst_slice = dst.get_mut(written..written + chunk)?;
                    dst_slice.copy_from_slice(src_slice);
                    pos += chunk;
                    written += chunk;
                }
            }
        }
        Some(())
    }

    fn copy_from(&self, offset: usize, src: &[u8]) -> Option<()> {
        self.copy_from_ordered(offset, src, Ordering::Relaxed)
    }

    fn copy_from_ordered(&self, offset: usize, src: &[u8], ordering: Ordering) -> Option<()> {
        match self {
            Self::External(backing) => {
                match ordering {
                    Ordering::Release | Ordering::AcqRel | Ordering::SeqCst => {
                        std::sync::atomic::fence(ordering);
                    }
                    _ => {}
                }
                backing.copy_from(offset, src)?;
                if matches!(ordering, Ordering::SeqCst) {
                    std::sync::atomic::fence(Ordering::SeqCst);
                }
            }
            Self::Heap { blocks, len } => {
                let end = offset.checked_add(src.len())?;
                if end > *len {
                    return None;
                }
                let store_ord = match ordering {
                    Ordering::SeqCst => Ordering::SeqCst,
                    Ordering::Release | Ordering::AcqRel => Ordering::Release,
                    _ => Ordering::Relaxed,
                };
                let mut pos = offset;
                let mut read = 0;
                while read < src.len() {
                    let page = pos / PAGE_SIZE;
                    let page_off = pos % PAGE_SIZE;
                    let word_idx = page_off / 8;
                    let lane = page_off % 8;
                    let chunk = (8 - lane).min(src.len() - read);
                    let atom = blocks.get(page)?.0.get(word_idx)?;
                    let src_slice = src.get(read..read + chunk)?;
                    if lane == 0 && chunk == 8 {
                        let word = <[u8; 8]>::try_from(src_slice).ok()?;
                        atom.store(u64::from_ne_bytes(word), store_ord);
                    } else {
                        // Use a CAS loop for partial-word updates so concurrent hardware atomic CAS
                        // on adjacent lanes in the same 64-bit word cannot be clobbered.
                        let mut cur = atom.load(Ordering::Relaxed);
                        loop {
                            let mut bytes = cur.to_ne_bytes();
                            let dst_slice = bytes.get_mut(lane..lane + chunk)?;
                            dst_slice.copy_from_slice(src_slice);
                            let next = u64::from_ne_bytes(bytes);
                            match atom.compare_exchange_weak(
                                cur,
                                next,
                                store_ord,
                                Ordering::Relaxed,
                            ) {
                                Ok(_) => break,
                                Err(observed) => cur = observed,
                            }
                        }
                    }
                    pos += chunk;
                    read += chunk;
                }
            }
        }
        Some(())
    }

    fn fill(&self, offset: usize, len: usize, value: u8) -> Option<()> {
        match self {
            Self::External(backing) => backing.fill(offset, len, value),
            Self::Heap {
                blocks,
                len: total_len,
            } => {
                let end = offset.checked_add(len)?;
                if end > *total_len {
                    return None;
                }
                let fill_word = u64::from_ne_bytes([value; 8]);
                let mut pos = offset;
                let mut remaining = len;
                while remaining > 0 {
                    let page = pos / PAGE_SIZE;
                    let page_off = pos % PAGE_SIZE;
                    let word_idx = page_off / 8;
                    let lane = page_off % 8;
                    let chunk = (8 - lane).min(remaining);
                    let atom = blocks.get(page)?.0.get(word_idx)?;
                    if lane == 0 && chunk == 8 {
                        atom.store(fill_word, Ordering::Relaxed);
                    } else {
                        let mut cur = atom.load(Ordering::Relaxed);
                        loop {
                            let mut bytes = cur.to_ne_bytes();
                            bytes.get_mut(lane..lane + chunk)?.fill(value);
                            let next = u64::from_ne_bytes(bytes);
                            match atom.compare_exchange_weak(
                                cur,
                                next,
                                Ordering::Relaxed,
                                Ordering::Relaxed,
                            ) {
                                Ok(_) => break,
                                Err(observed) => cur = observed,
                            }
                        }
                    }
                    pos += chunk;
                    remaining -= chunk;
                }
                Some(())
            }
        }
    }

    /// Fast fixed-size read for 1, 2, 4, or 8 bytes avoiding intermediate buffers and loops on the
    /// common naturally aligned single-word path.
    #[inline]
    fn read_fixed_ordered<const N: usize>(
        &self,
        offset: usize,
        ordering: Ordering,
    ) -> Option<[u8; N]> {
        match self {
            Self::Heap { blocks, len }
                if matches!(N, 1 | 2 | 4 | 8) && offset.is_multiple_of(N) =>
            {
                let end = offset.checked_add(N)?;
                if end > *len {
                    return None;
                }
                let load_ord = match ordering {
                    Ordering::SeqCst => Ordering::SeqCst,
                    Ordering::Acquire | Ordering::AcqRel => Ordering::Acquire,
                    _ => Ordering::Relaxed,
                };
                let page = offset / PAGE_SIZE;
                let page_off = offset % PAGE_SIZE;
                let word = blocks.get(page)?.0.get(page_off / 8)?.load(load_ord);
                let lane = page_off & 7;
                let word_bytes = word.to_ne_bytes();
                let mut out = [0u8; N];
                out.copy_from_slice(word_bytes.get(lane..lane + N)?);
                Some(out)
            }
            _ => {
                let mut out = [0u8; N];
                self.copy_to_ordered(offset, &mut out, ordering)?;
                Some(out)
            }
        }
    }

    /// Fast fixed-size write for 1, 2, 4, or 8 bytes avoiding outer chunk loops on the common
    /// naturally aligned single-word path.
    #[inline]
    fn write_fixed_ordered<const N: usize>(
        &self,
        offset: usize,
        data: [u8; N],
        ordering: Ordering,
    ) -> Option<()> {
        match self {
            Self::Heap { blocks, len }
                if matches!(N, 1 | 2 | 4 | 8) && offset.is_multiple_of(N) =>
            {
                let end = offset.checked_add(N)?;
                if end > *len {
                    return None;
                }
                let store_ord = match ordering {
                    Ordering::SeqCst => Ordering::SeqCst,
                    Ordering::Release | Ordering::AcqRel => Ordering::Release,
                    _ => Ordering::Relaxed,
                };
                let page = offset / PAGE_SIZE;
                let page_off = offset % PAGE_SIZE;
                let atom = blocks.get(page)?.0.get(page_off / 8)?;
                if N == 8 {
                    let word = <[u8; 8]>::try_from(data.as_slice()).ok()?;
                    atom.store(u64::from_ne_bytes(word), store_ord);
                    return Some(());
                }
                let lane = page_off & 7;
                let mut cur = atom.load(Ordering::Relaxed);
                loop {
                    let mut bytes = cur.to_ne_bytes();
                    bytes.get_mut(lane..lane + N)?.copy_from_slice(&data);
                    let next = u64::from_ne_bytes(bytes);
                    match atom.compare_exchange_weak(cur, next, store_ord, Ordering::Relaxed) {
                        Ok(_) => return Some(()),
                        Err(observed) => cur = observed,
                    }
                }
            }
            _ => self.copy_from_ordered(offset, &data, ordering),
        }
    }

    fn read_with<F, R>(&self, offset: usize, len: usize, f: F) -> Option<R>
    where
        F: FnOnce(&[u8]) -> R,
    {
        self.read_with_ordering(offset, len, Ordering::Relaxed, f)
    }

    fn read_with_ordering<F, R>(
        &self,
        offset: usize,
        len: usize,
        ordering: Ordering,
        f: F,
    ) -> Option<R>
    where
        F: FnOnce(&[u8]) -> R,
    {
        let end = offset.checked_add(len)?;
        if end > self.len() {
            return None;
        }
        if len == 0 {
            return Some(f(&[]));
        }
        if len <= 16 {
            let mut stack_buf = [0u8; 16];
            let slice = stack_buf.get_mut(..len)?;
            self.copy_to_ordered(offset, slice, ordering)?;
            return Some(f(slice));
        }
        let mut buf = Vec::new();
        buf.try_reserve_exact(len).ok()?;
        buf.resize(len, 0);
        self.copy_to_ordered(offset, &mut buf, ordering)?;
        Some(f(&buf))
    }

    /// Lock-free hardware atomic compare-and-exchange for naturally aligned 1/2/4/8-byte values
    /// inside a single `PageBlock` word or external mapping, linearizable with concurrent C/FFI
    /// hardware atomics.
    fn compare_exchange_atomic<const N: usize>(
        &self,
        offset: usize,
        expected: [u8; N],
        replacement: [u8; N],
    ) -> Option<[u8; N]> {
        match self {
            Self::External(backing) => {
                let mut previous = [0u8; N];
                backing
                    .compare_exchange_atomic(offset, &expected, &replacement, &mut previous)
                    .map(|()| previous)
            }
            Self::Heap { blocks, len } => {
                let end = offset.checked_add(N)?;
                if end > *len || !matches!(N, 1 | 2 | 4 | 8) || !offset.is_multiple_of(N) {
                    return None;
                }
                let page = offset / PAGE_SIZE;
                let page_off = offset % PAGE_SIZE;
                let word_idx = page_off / 8;
                let lane = page_off % 8;
                let atom = blocks.get(page)?.0.get(word_idx)?;
                if N == 8 {
                    let exp_bytes = <[u8; 8]>::try_from(expected.as_slice()).ok()?;
                    let rep_bytes = <[u8; 8]>::try_from(replacement.as_slice()).ok()?;
                    let exp = u64::from_ne_bytes(exp_bytes);
                    let rep = u64::from_ne_bytes(rep_bytes);
                    let prev = atom
                        .compare_exchange(exp, rep, Ordering::SeqCst, Ordering::SeqCst)
                        .unwrap_or_else(|observed| observed);
                    let mut out = [0u8; N];
                    out.copy_from_slice(&prev.to_ne_bytes());
                    return Some(out);
                }
                let mut cur = atom.load(Ordering::SeqCst);
                loop {
                    let mut bytes = cur.to_ne_bytes();
                    let mut old = [0u8; N];
                    old.copy_from_slice(bytes.get(lane..lane + N)?);
                    if old != expected {
                        return Some(old);
                    }
                    bytes.get_mut(lane..lane + N)?.copy_from_slice(&replacement);
                    let next = u64::from_ne_bytes(bytes);
                    match atom.compare_exchange_weak(cur, next, Ordering::SeqCst, Ordering::SeqCst)
                    {
                        Ok(_) => return Some(old),
                        Err(observed) => cur = observed,
                    }
                }
            }
        }
    }

    fn compare_exchange_unaligned<const N: usize>(
        &self,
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
        match self {
            Self::External(backing) => backing.read_cstring(offset),
            Self::Heap { blocks, len } => {
                if offset > *len {
                    return None;
                }
                let mut result = Vec::new();
                let mut pos = offset;
                while pos < *len {
                    let page = pos / PAGE_SIZE;
                    let page_off = pos % PAGE_SIZE;
                    let word_idx = page_off / 8;
                    let lane = page_off % 8;
                    let remaining = *len - pos;
                    let chunk_len = (8 - lane).min(remaining);
                    let word = blocks.get(page)?.0.get(word_idx)?.load(Ordering::Relaxed);
                    let word_bytes = word.to_ne_bytes();
                    let slice = word_bytes.get(lane..lane + chunk_len)?;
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

    fn backing_len(&self) -> usize {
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

    fn copy_from_ordered(&mut self, offset: usize, src: &[u8], ordering: Ordering) -> Option<()> {
        match ordering {
            Ordering::Release | Ordering::AcqRel | Ordering::SeqCst => {
                std::sync::atomic::fence(ordering);
            }
            _ => {}
        }
        self.copy_from(offset, src)?;
        if matches!(ordering, Ordering::SeqCst) {
            std::sync::atomic::fence(Ordering::SeqCst);
        }
        Some(())
    }

    fn fill(&mut self, offset: usize, len: usize, value: u8) -> Option<()> {
        let end = offset.checked_add(len)?;
        let destination = self.0.get_mut(offset..end)?;
        destination.fill(value);
        Some(())
    }

    #[inline]
    fn read_fixed_ordered<const N: usize>(
        &self,
        offset: usize,
        ordering: Ordering,
    ) -> Option<[u8; N]> {
        let end = offset.checked_add(N)?;
        let src = self.0.get(offset..end)?;
        let mut out = [0u8; N];
        out.copy_from_slice(src);
        match ordering {
            Ordering::Acquire | Ordering::AcqRel | Ordering::SeqCst => {
                std::sync::atomic::fence(ordering);
            }
            _ => {}
        }
        Some(out)
    }

    #[inline]
    fn write_fixed_ordered<const N: usize>(
        &mut self,
        offset: usize,
        data: [u8; N],
        ordering: Ordering,
    ) -> Option<()> {
        self.copy_from_ordered(offset, &data, ordering)
    }

    fn read_with<F, R>(&self, offset: usize, len: usize, f: F) -> Option<R>
    where
        F: FnOnce(&[u8]) -> R,
    {
        let end = offset.checked_add(len)?;
        self.0.get(offset..end).map(f)
    }

    fn read_with_ordering<F, R>(
        &self,
        offset: usize,
        len: usize,
        ordering: Ordering,
        f: F,
    ) -> Option<R>
    where
        F: FnOnce(&[u8]) -> R,
    {
        let value = self.read_with(offset, len, f)?;
        match ordering {
            Ordering::Acquire | Ordering::AcqRel | Ordering::SeqCst => {
                std::sync::atomic::fence(ordering);
            }
            _ => {}
        }
        Some(value)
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

/// Bounded map of recently freed managed address ranges `[base, base + len)` used to reject
/// use-after-free accesses before any foreign host pointer fallback can be attempted.
///
/// On native targets, each tracked range keeps its freed [`ManagedBuffer`] pinned in a bounded
/// quarantine so the host allocator cannot hand out that virtual address to unrelated allocations
/// while the tombstone is active.
#[derive(Debug, Default)]
struct FreedRanges {
    ranges: BTreeMap<i64, usize>,
    order: VecDeque<i64>,
    #[cfg(not(target_family = "wasm"))]
    quarantined: BTreeMap<i64, RwLock<ManagedBuffer>>,
    #[cfg(not(target_family = "wasm"))]
    quarantined_bytes: usize,
}

impl FreedRanges {
    #[cfg(any(target_family = "wasm", test))]
    fn insert(&mut self, base: i64, len: usize) {
        if len == 0 {
            return;
        }
        self.remove_overlap(base, len);
        while self.ranges.len() >= MAX_FREED_TOMBSTONES {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.ranges.remove(&oldest);
        }
        self.ranges.insert(base, len);
        self.order.push_back(base);
    }

    /// Records a freed native allocation and retains its backing buffer in quarantine until
    /// eviction, returning `(quarantined, evicted)` where `evicted` contains any evicted
    /// `(base, len, buffer)` entries so the caller can clear occupancy bits and drop buffers
    /// after their tombstones have already been removed.
    #[cfg(not(target_family = "wasm"))]
    fn insert_quarantined(
        &mut self,
        base: i64,
        len: usize,
        buffer: RwLock<ManagedBuffer>,
    ) -> (bool, Vec<(i64, usize, RwLock<ManagedBuffer>)>) {
        if len == 0 || len > MAX_FREED_QUARANTINE_BYTES {
            return (false, vec![(base, len, buffer)]);
        }
        let mut evicted = Vec::new();
        while self.ranges.len() >= MAX_FREED_TOMBSTONES
            || self.quarantined_bytes.saturating_add(len) > MAX_FREED_QUARANTINE_BYTES
        {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(old_len) = self.ranges.remove(&oldest) {
                self.quarantined_bytes = self.quarantined_bytes.saturating_sub(old_len);
                if let Some(old_buf) = self.quarantined.remove(&oldest) {
                    evicted.push((oldest, old_len, old_buf));
                }
            }
        }
        self.ranges.insert(base, len);
        self.quarantined.insert(base, buffer);
        self.quarantined_bytes = self.quarantined_bytes.saturating_add(len);
        self.order.push_back(base);
        (true, evicted)
    }

    /// Removes or trims any tombstones overlapping `[start, start + len)` when the allocator
    /// hands out a previously freed virtual address range for a fresh managed allocation.
    #[cfg(any(target_family = "wasm", test))]
    fn remove_overlap(&mut self, start: i64, len: usize) {
        if len == 0 || self.ranges.is_empty() {
            return;
        }
        let req_start = i128::from(start);
        let req_end = req_start + i128::try_from(len).unwrap_or(i128::MAX);
        let mut overlapping = Vec::new();

        if let Some((&prev_base, &prev_len)) = self.ranges.range(..=start).next_back() {
            let prev_end = i128::from(prev_base) + i128::try_from(prev_len).unwrap_or(0);
            if prev_end > req_start {
                overlapping.push((prev_base, prev_len));
            }
        }
        for (&base, &range_len) in self
            .ranges
            .range((Bound::Excluded(start), Bound::Unbounded))
        {
            if i128::from(base) >= req_end {
                break;
            }
            overlapping.push((base, range_len));
        }

        for (t_base, t_len) in overlapping {
            self.ranges.remove(&t_base);
            let t_start = i128::from(t_base);
            let t_end = t_start + i128::try_from(t_len).unwrap_or(0);
            if t_start < req_start
                && let Ok(left_len) = usize::try_from(req_start - t_start)
                && left_len > 0
            {
                self.ranges.insert(t_base, left_len);
                self.order.push_back(t_base);
            }
            if t_end > req_end
                && let Ok(right_base) = i64::try_from(req_end)
                && let Ok(right_len) = usize::try_from(t_end - req_end)
                && right_len > 0
            {
                self.ranges.insert(right_base, right_len);
                self.order.push_back(right_base);
            }
        }
    }

    fn overlaps(&self, address: i64, len: usize) -> bool {
        if len == 0 || self.ranges.is_empty() {
            return false;
        }
        let req_start = i128::from(address);
        let req_end = req_start + i128::try_from(len).unwrap_or(i128::MAX);
        if let Some((&base, &range_len)) = self.ranges.range(..=address).next_back() {
            let end = i128::from(base) + i128::try_from(range_len).unwrap_or(0);
            if end > req_start {
                return true;
            }
        }
        if let Some((&next_base, _)) = self
            .ranges
            .range((Bound::Excluded(address), Bound::Unbounded))
            .next()
            && i128::from(next_base) < req_end
        {
            return true;
        }
        false
    }
}

/// Pinned 2 MiB-granularity occupancy bitmap covering all live and quarantined [`NativeMemory`]
/// ranges so foreign host pointer accesses skip locks and `BTreeMap` lookups whenever every
/// overlapping 2 MiB bucket is unoccupied.
#[cfg(not(target_family = "wasm"))]
struct ManagedOccupancy {
    bits: Box<[AtomicU64; MANAGED_OCCUPANCY_WORDS]>,
    counts: Mutex<Box<[u32; MANAGED_OCCUPANCY_BITS]>>,
}

#[cfg(not(target_family = "wasm"))]
impl std::fmt::Debug for ManagedOccupancy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ManagedOccupancy").finish_non_exhaustive()
    }
}

#[cfg(not(target_family = "wasm"))]
impl Default for ManagedOccupancy {
    fn default() -> Self {
        Self {
            bits: Box::new([const { AtomicU64::new(0) }; MANAGED_OCCUPANCY_WORDS]),
            counts: Mutex::new(Box::new([0u32; MANAGED_OCCUPANCY_BITS])),
        }
    }
}

#[cfg(not(target_family = "wasm"))]
impl ManagedOccupancy {
    #[inline]
    fn bucket_range(address: i64, len: usize) -> Option<(usize, usize)> {
        if len == 0 {
            return None;
        }
        let start = usize::try_from(address).ok()?;
        let end_incl = start.checked_add(len - 1)?;
        Some((
            start >> MANAGED_OCCUPANCY_SHIFT,
            end_incl >> MANAGED_OCCUPANCY_SHIFT,
        ))
    }

    #[inline]
    fn as_ptr(&self) -> *const u64 {
        self.bits.as_ptr().cast::<u64>()
    }

    fn add_range(&self, address: i64, len: usize) {
        let Some((first, last)) = Self::bucket_range(address, len) else {
            return;
        };
        let mut counts = self.counts.lock();
        let bump = |counts: &mut [u32; MANAGED_OCCUPANCY_BITS], idx: usize| {
            if let Some(slot) = counts.get_mut(idx) {
                let prev = *slot;
                *slot = prev.saturating_add(1);
                if prev == 0
                    && let Some(word) = self.bits.get(idx >> 6)
                {
                    word.fetch_or(1u64 << (idx & 63), Ordering::Release);
                }
            }
        };
        if last - first + 1 >= MANAGED_OCCUPANCY_BITS {
            for idx in 0..MANAGED_OCCUPANCY_BITS {
                bump(&mut counts, idx);
            }
            return;
        }
        for bucket in first..=last {
            bump(&mut counts, bucket & (MANAGED_OCCUPANCY_BITS - 1));
        }
    }

    fn remove_range(&self, address: i64, len: usize) {
        let Some((first, last)) = Self::bucket_range(address, len) else {
            return;
        };
        let mut counts = self.counts.lock();
        let drop_ref = |counts: &mut [u32; MANAGED_OCCUPANCY_BITS], idx: usize| {
            if let Some(slot) = counts.get_mut(idx) {
                let next = slot.saturating_sub(1);
                *slot = next;
                if next == 0
                    && let Some(word) = self.bits.get(idx >> 6)
                {
                    word.fetch_and(!(1u64 << (idx & 63)), Ordering::Release);
                }
            }
        };
        if last - first + 1 >= MANAGED_OCCUPANCY_BITS {
            for idx in 0..MANAGED_OCCUPANCY_BITS {
                drop_ref(&mut counts, idx);
            }
            return;
        }
        for bucket in first..=last {
            drop_ref(&mut counts, bucket & (MANAGED_OCCUPANCY_BITS - 1));
        }
    }

    #[inline]
    fn is_definitely_unmanaged(&self, address: i64, len: usize) -> bool {
        let Some((first, last)) = Self::bucket_range(address, len) else {
            return false;
        };
        if first == last {
            let idx = first & (MANAGED_OCCUPANCY_BITS - 1);
            let Some(word) = self.bits.get(idx >> 6) else {
                return false;
            };
            return (word.load(Ordering::Acquire) & (1u64 << (idx & 63))) == 0;
        }
        if last - first >= MANAGED_OCCUPANCY_BITS {
            return false;
        }
        for bucket in first..=last {
            let idx = bucket & (MANAGED_OCCUPANCY_BITS - 1);
            let Some(word) = self.bits.get(idx >> 6) else {
                return false;
            };
            if (word.load(Ordering::Acquire) & (1u64 << (idx & 63))) != 0 {
                return false;
            }
        }
        true
    }
}

/// Held by a Java frame from before its session checks through its final memory operation.
#[derive(Debug)]
pub struct ScopedAccess {
    sessions: SmallVec<i64, 2>,
    finished: watch::Sender<()>,
}

/// Per-VM native memory manager.
#[derive(Debug)]
pub struct NativeMemory {
    #[cfg(target_family = "wasm")]
    next_address: AtomicI64,
    memory: RwLock<BTreeMap<i64, RwLock<ManagedBuffer>>>,
    freed: RwLock<FreedRanges>,
    #[cfg(not(target_family = "wasm"))]
    occupancy: ManagedOccupancy,
    #[cfg(not(target_family = "wasm"))]
    fast_regions: Box<FastNativeRegionTable>,
    #[cfg(not(target_family = "wasm"))]
    unmap_barrier: UnmapBarrierSlot,
    #[cfg(not(target_family = "wasm"))]
    has_unmap_barrier: AtomicBool,
    allow_foreign_host_access: AtomicBool,
    /// Host pointer ranges explicitly authorized by trusted native bridges (such as JNI
    /// `NewDirectByteBuffer`), stored as sorted, merged `[start, end)` intervals (`start -> end`).
    foreign_ranges: RwLock<BTreeMap<usize, usize>>,
    scoped_accesses: Mutex<Vec<Weak<ScopedAccess>>>,
}

impl Default for NativeMemory {
    fn default() -> Self {
        Self::new()
    }
}

impl NativeMemory {
    /// Byte alignment of virtual memory mappings.
    pub const PAGE_ALIGNMENT: i64 = MAPPING_ALIGNMENT as i64;

    /// Creates a new `NativeMemory` instance with arbitrary foreign host pointer access disabled.
    #[must_use]
    pub fn new() -> Self {
        Self::with_foreign_host_access(false)
    }

    /// Creates a new `NativeMemory` instance with explicit control over foreign host pointer access.
    #[must_use]
    pub fn with_foreign_host_access(allow_foreign_host_access: bool) -> Self {
        Self {
            #[cfg(target_family = "wasm")]
            next_address: AtomicI64::new(0x1000_0000),
            memory: RwLock::new(BTreeMap::new()),
            freed: RwLock::new(FreedRanges::default()),
            #[cfg(not(target_family = "wasm"))]
            occupancy: ManagedOccupancy::default(),
            #[cfg(not(target_family = "wasm"))]
            fast_regions: Box::default(),
            #[cfg(not(target_family = "wasm"))]
            unmap_barrier: UnmapBarrierSlot::default(),
            #[cfg(not(target_family = "wasm"))]
            has_unmap_barrier: AtomicBool::new(false),
            allow_foreign_host_access: AtomicBool::new(allow_foreign_host_access),
            foreign_ranges: RwLock::new(BTreeMap::new()),
            scoped_accesses: Mutex::new(Vec::new()),
        }
    }

    /// Returns a pinned pointer to the 64-word (`4096`-bit) lock-free managed-memory occupancy
    /// bitmap, valid for the lifetime of this [`NativeMemory`].
    #[cfg(not(target_family = "wasm"))]
    #[inline]
    #[must_use]
    pub fn managed_occupancy_ptr(&self) -> *const u64 {
        self.occupancy.as_ptr()
    }

    /// Returns a pinned pointer to the lock-free [`FastNativeRegionTable`], valid for the
    /// lifetime of this [`NativeMemory`].
    #[cfg(not(target_family = "wasm"))]
    #[inline]
    #[must_use]
    pub fn fast_regions_ptr(&self) -> *const u8 {
        std::ptr::from_ref(self.fast_regions.as_ref()).cast::<u8>()
    }

    /// Returns a shared reference to the pinned lock-free [`FastNativeRegionTable`].
    #[cfg(not(target_family = "wasm"))]
    #[inline]
    #[must_use]
    pub fn fast_regions(&self) -> &FastNativeRegionTable {
        self.fast_regions.as_ref()
    }

    /// Installs a thread-local fence handshake callback invoked before unmapping or recycling a
    /// removed [`FastNativeRegionSlot`] (and on `ScopedMemoryAccess.closeScope0`).
    #[cfg(not(target_family = "wasm"))]
    pub fn set_unmap_barrier(&self, barrier: Option<Arc<dyn Fn() + Send + Sync>>) {
        let installed = barrier.is_some();
        let mut slot = self.unmap_barrier.0.write();
        if !installed {
            self.has_unmap_barrier.store(false, Ordering::Release);
        }
        *slot = barrier;
        if installed {
            self.has_unmap_barrier.store(true, Ordering::Release);
        }
    }

    /// Returns `true` if an unmap/scope fence barrier is currently installed via
    /// [`Self::set_unmap_barrier`].
    #[cfg(not(target_family = "wasm"))]
    #[inline]
    #[must_use]
    pub fn has_unmap_barrier(&self) -> bool {
        self.has_unmap_barrier.load(Ordering::Acquire)
    }

    /// Executes the installed unmap/scope fence barrier, if any, draining all in-flight lock-free
    /// JIT readers on attached mutator threads.
    pub fn run_unmap_barrier(&self) {
        #[cfg(not(target_family = "wasm"))]
        {
            let barrier = self.unmap_barrier.0.read().clone();
            if let Some(barrier) = barrier {
                barrier();
            }
        }
    }

    /// Lock-free check returning `true` only when `[address, address + len)` is guaranteed disjoint
    /// from every live and quarantined VM-managed allocation (zero false negatives).
    #[inline]
    #[must_use]
    pub fn is_definitely_unmanaged(&self, address: i64, len: usize) -> bool {
        #[cfg(not(target_family = "wasm"))]
        {
            self.occupancy.is_definitely_unmanaged(address, len)
        }
        #[cfg(target_family = "wasm")]
        {
            let _ = (address, len);
            false
        }
    }

    /// Returns `true` when dereferencing raw host pointers outside VM-managed allocations is allowed.
    #[must_use]
    pub fn allows_foreign_host_access(&self) -> bool {
        self.allow_foreign_host_access.load(Ordering::Acquire)
    }

    /// Enables or disables dereferencing raw host pointers outside VM-managed allocations.
    pub fn set_allow_foreign_host_access(&self, allow: bool) {
        self.allow_foreign_host_access
            .store(allow, Ordering::Release);
    }

    /// Authorizes a specific external host memory range `[address, address + len)` (for example,
    /// a buffer wrapped by JNI `NewDirectByteBuffer`), merging strictly overlapping intervals while
    /// preserving boundaries between distinct adjacent allocations.
    pub fn register_foreign_range(&self, address: usize, len: usize) {
        if len == 0 {
            return;
        }
        let Some(mut end) = address.checked_add(len) else {
            return;
        };
        let mut start = address;
        let mut ranges = self.foreign_ranges.write();
        // Fast path: already contained in or strictly overlapping a preceding interval.
        if let Some((&prev_start, &prev_end)) = ranges.range(..=start).next_back()
            && prev_end > start
        {
            if prev_end >= end {
                return;
            }
            start = prev_start;
        }
        // Merge only strictly overlapping subsequent intervals (preserve adjacent boundaries).
        let overlapping: Vec<(usize, usize)> =
            ranges.range(start..end).map(|(&s, &e)| (s, e)).collect();
        for (s, e) in overlapping {
            ranges.remove(&s);
            end = end.max(e);
        }
        ranges.insert(start, end);
    }

    /// Returns `true` if `[address, address + len)` is contained within an explicitly authorized
    /// foreign memory range.
    #[must_use]
    pub fn is_registered_foreign_range(&self, address: usize, len: usize) -> bool {
        let Some(end) = address.checked_add(len) else {
            return false;
        };
        let ranges = self.foreign_ranges.read();
        ranges
            .range(..=address)
            .next_back()
            .is_some_and(|(_, &range_end)| end <= range_end)
    }

    /// Register each non-null session used by a scoped Java access, including both ends of a copy.
    #[must_use]
    pub fn begin_scoped_access(
        &self,
        sessions: impl Iterator<Item = i64>,
    ) -> Option<Arc<ScopedAccess>> {
        let sessions: SmallVec<_, 2> = sessions.collect();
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
    /// On native targets the returned address is a real, pinned, page-aligned host virtual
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
            let backing_len = buffer.backing_len();
            let mut memory = self.memory.write();
            self.occupancy.add_range(address, backing_len);
            self.fast_regions.insert(address, size, true);
            memory.insert(address, RwLock::new(buffer));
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
            let buffer = ManagedBuffer(bytes);
            let backing_len = buffer.backing_len();
            let mut memory = self.memory.write();
            self.freed.write().remove_overlap(address, backing_len);
            memory.insert(address, RwLock::new(buffer));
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

    /// Registers an external host memory backing (such as an OS `mmap` / `MapViewOfFile` mapping)
    /// and returns its base address.
    #[cfg(not(target_family = "wasm"))]
    pub fn register_backing(&self, backing: Box<dyn NativeBacking>) -> Option<i64> {
        let address = backing.base_address();
        if address <= 0 {
            return None;
        }
        let backing_len = backing.backing_len();
        let direct_len = backing.fast_direct_len();
        let writable = backing.is_writable();
        let mut memory = self.memory.write();
        self.occupancy.add_range(address, backing_len);
        self.fast_regions.insert(address, direct_len, writable);
        memory.insert(address, RwLock::new(ManagedBuffer::External(backing)));
        Some(address)
    }

    /// Returns `true` if `address` is the base address of a registered external backing.
    #[cfg(not(target_family = "wasm"))]
    #[must_use]
    pub fn is_external_backing(&self, address: i64) -> bool {
        let guard = self.memory.read();
        guard
            .get(&address)
            .is_some_and(|buf_lock| buf_lock.read().is_external())
    }

    /// Flushes dirty pages in `[address, address + len)` when backed by an external OS mapping.
    ///
    /// Returns `None` if `address` does not fall within a registered external backing.
    #[cfg(not(target_family = "wasm"))]
    pub fn sync_external(&self, address: i64, len: usize) -> Option<std::io::Result<()>> {
        let guard = self.memory.read();
        let (&base, buf_lock) = guard.range(..=address).next_back()?;
        let offset = offset_from_base(address, base);
        let buf = buf_lock.read();
        let backing = buf.external()?;
        let available = backing.len().checked_sub(offset)?;
        let clamped_len = len.min(available);
        Some(backing.sync(offset, clamped_len))
    }

    /// Queries physical residency (`mincore`) for `[address, address + len)` when backed by an
    /// external OS mapping.
    ///
    /// Returns `None` if `address` does not fall within a registered external backing.
    #[cfg(not(target_family = "wasm"))]
    #[must_use]
    pub fn is_external_loaded(&self, address: i64, len: usize) -> Option<bool> {
        let guard = self.memory.read();
        let (&base, buf_lock) = guard.range(..=address).next_back()?;
        let offset = offset_from_base(address, base);
        let buf = buf_lock.read();
        let backing = buf.external()?;
        let available = backing.len().checked_sub(offset)?;
        let clamped_len = len.min(available);
        Some(backing.is_loaded(offset, clamped_len))
    }

    /// Advises the OS on upcoming access for `[address, address + len)` when backed by an external
    /// OS mapping. Returns `true` if handled by an external backing.
    #[cfg(not(target_family = "wasm"))]
    pub fn advise_external(&self, address: i64, len: usize, will_need: bool) -> bool {
        let guard = self.memory.read();
        let Some((&base, buf_lock)) = guard.range(..=address).next_back() else {
            return false;
        };
        let offset = offset_from_base(address, base);
        let buf = buf_lock.read();
        let Some(backing) = buf.external() else {
            return false;
        };
        let Some(available) = backing.len().checked_sub(offset) else {
            return false;
        };
        let clamped_len = len.min(available);
        backing.advise(offset, clamped_len, will_need);
        true
    }

    /// Frees the memory at the given address and records a tombstone range so subsequent accesses
    /// fail instead of falling through to raw host memory.
    ///
    /// On native targets, freed heap backing pages are held in a bounded quarantine while their
    /// tombstone exists so the host allocator cannot hand out those addresses to unrelated
    /// allocations. External OS mappings are released immediately on removal so OS resources and
    /// Windows file handles are not held open after `unmap0`.
    pub fn free(&self, address: i64) {
        #[cfg(not(target_family = "wasm"))]
        let (evicted, removed_slot) = {
            let mut memory = self.memory.write();
            if let Some(buf_lock) = memory.remove(&address) {
                let removed_slot = self.fast_regions.begin_remove(address);
                let (is_external, backing_len) = {
                    let buf = buf_lock.read();
                    (buf.is_external(), buf.backing_len())
                };
                let buffers = if is_external {
                    self.occupancy.remove_range(address, backing_len);
                    vec![buf_lock]
                } else {
                    let (quarantined, evicted_entries) =
                        self.freed
                            .write()
                            .insert_quarantined(address, backing_len, buf_lock);
                    if !quarantined {
                        self.occupancy.remove_range(address, backing_len);
                    }
                    let mut buffers = Vec::with_capacity(evicted_entries.len());
                    for (ev_base, ev_len, ev_buf) in evicted_entries {
                        if quarantined {
                            self.occupancy.remove_range(ev_base, ev_len);
                        }
                        buffers.push(ev_buf);
                    }
                    buffers
                };
                (buffers, removed_slot)
            } else {
                (Vec::new(), None)
            }
        };
        #[cfg(not(target_family = "wasm"))]
        {
            if removed_slot.is_some() {
                self.run_unmap_barrier();
            }
            drop(evicted);
            if let Some(slot_idx) = removed_slot {
                let _memory = self.memory.write();
                self.fast_regions.finish_remove(slot_idx);
            }
        }

        #[cfg(target_family = "wasm")]
        {
            let removed = {
                let mut memory = self.memory.write();
                let removed = memory.remove(&address);
                if let Some(buf_lock) = &removed {
                    let backing_len = buf_lock.read().backing_len();
                    self.freed.write().insert(address, backing_len);
                }
                removed
            };
            drop(removed);
        }
    }

    fn classify_miss_locked(
        &self,
        memory: &BTreeMap<i64, RwLock<ManagedBuffer>>,
        address: i64,
        len: usize,
    ) -> NativeAccessResult<()> {
        if len == 0 {
            return NativeAccessResult::Unmanaged;
        }
        let req_start = i128::from(address);
        let req_end = req_start + i128::try_from(len).unwrap_or(i128::MAX);
        if let Some((&base, buf_lock)) = memory.range(..=address).next_back() {
            let backing_len = buf_lock.read().backing_len();
            let end = i128::from(base) + i128::try_from(backing_len).unwrap_or(0);
            if end > req_start {
                return NativeAccessResult::OutOfBounds;
            }
        }
        if let Some((&next_base, _)) = memory
            .range((Bound::Excluded(address), Bound::Unbounded))
            .next()
            && i128::from(next_base) < req_end
        {
            return NativeAccessResult::OutOfBounds;
        }
        if self.freed.read().overlaps(address, len) {
            return NativeAccessResult::Freed;
        }
        NativeAccessResult::Unmanaged
    }

    /// Classifies `[address, address + len)` against live and freed managed allocations without
    /// copying bytes.
    #[must_use]
    pub fn classify_range(&self, address: i64, len: usize) -> NativeAccessResult<()> {
        if len == 0 {
            return NativeAccessResult::Managed(());
        }
        if self.is_definitely_unmanaged(address, len) {
            return NativeAccessResult::Unmanaged;
        }
        let guard = self.memory.read();
        if let Some((&base, buf_lock)) = guard.range(..=address).next_back() {
            let offset = offset_from_base(address, base);
            let buf = buf_lock.read();
            if let Some(end) = offset.checked_add(len)
                && end <= buf.len()
            {
                return NativeAccessResult::Managed(());
            }
        }
        self.classify_miss_locked(&guard, address, len)
    }

    /// Reads a fixed-size `[u8; N]` value with the requested atomic memory [`Ordering`],
    /// atomically distinguishing live managed hits, partially out-of-bounds accesses, freed
    /// managed ranges, and truly unmanaged addresses.
    #[inline]
    pub fn read_fixed_ordered<const N: usize>(
        &self,
        address: i64,
        ordering: Ordering,
    ) -> NativeAccessResult<[u8; N]> {
        if N == 0 {
            return NativeAccessResult::Managed([0u8; N]);
        }
        if self.is_definitely_unmanaged(address, N) {
            return NativeAccessResult::Unmanaged;
        }
        let guard = self.memory.read();
        if let Some((&base, buf_lock)) = guard.range(..=address).next_back() {
            let offset = offset_from_base(address, base);
            let buf = buf_lock.read();
            if let Some(value) = buf.read_fixed_ordered::<N>(offset, ordering) {
                return NativeAccessResult::Managed(value);
            }
        }
        match self.classify_miss_locked(&guard, address, N) {
            NativeAccessResult::OutOfBounds => NativeAccessResult::OutOfBounds,
            NativeAccessResult::Freed => NativeAccessResult::Freed,
            NativeAccessResult::Unmanaged | NativeAccessResult::Managed(()) => {
                NativeAccessResult::Unmanaged
            }
        }
    }

    /// Writes a fixed-size `[u8; N]` value with the requested atomic memory [`Ordering`],
    /// atomically distinguishing active, OOB, freed, and unmanaged address ranges.
    #[inline]
    pub fn write_fixed_ordered<const N: usize>(
        &self,
        address: i64,
        data: [u8; N],
        ordering: Ordering,
    ) -> NativeAccessResult<()> {
        if N == 0 {
            return NativeAccessResult::Managed(());
        }
        if self.is_definitely_unmanaged(address, N) {
            return NativeAccessResult::Unmanaged;
        }
        let guard = self.memory.read();
        if let Some((&base, buf_lock)) = guard.range(..=address).next_back() {
            let offset = offset_from_base(address, base);
            #[cfg(not(target_family = "wasm"))]
            {
                if matches!(N, 1 | 2 | 4 | 8) && offset.is_multiple_of(N) {
                    let buf = buf_lock.read();
                    if buf
                        .write_fixed_ordered::<N>(offset, data, ordering)
                        .is_some()
                    {
                        return NativeAccessResult::Managed(());
                    }
                } else {
                    let buf = buf_lock.write();
                    if buf
                        .write_fixed_ordered::<N>(offset, data, ordering)
                        .is_some()
                    {
                        return NativeAccessResult::Managed(());
                    }
                }
            }
            #[cfg(target_family = "wasm")]
            {
                let mut buf = buf_lock.write();
                if buf
                    .write_fixed_ordered::<N>(offset, data, ordering)
                    .is_some()
                {
                    return NativeAccessResult::Managed(());
                }
            }
        }
        self.classify_miss_locked(&guard, address, N)
    }

    /// Reads `len` bytes through closure `f`, atomically distinguishing live managed hits,
    /// partially out-of-bounds accesses, freed managed ranges, and truly unmanaged addresses.
    pub fn read_with_status<F, R>(&self, address: i64, len: usize, f: F) -> NativeAccessResult<R>
    where
        F: FnOnce(&[u8]) -> R,
    {
        self.read_with_ordering(address, len, Ordering::Relaxed, f)
    }

    /// Reads `len` bytes through closure `f` with the requested atomic memory [`Ordering`],
    /// atomically distinguishing live managed hits, partially out-of-bounds accesses, freed
    /// managed ranges, and truly unmanaged addresses.
    pub fn read_with_ordering<F, R>(
        &self,
        address: i64,
        len: usize,
        ordering: Ordering,
        f: F,
    ) -> NativeAccessResult<R>
    where
        F: FnOnce(&[u8]) -> R,
    {
        if len == 0 {
            return NativeAccessResult::Managed(f(&[]));
        }
        if self.is_definitely_unmanaged(address, len) {
            return NativeAccessResult::Unmanaged;
        }
        let guard = self.memory.read();
        if let Some((&base, buf_lock)) = guard.range(..=address).next_back() {
            let offset = offset_from_base(address, base);
            let buf = buf_lock.read();
            if let Some(value) = buf.read_with_ordering(offset, len, ordering, f) {
                return NativeAccessResult::Managed(value);
            }
        }
        match self.classify_miss_locked(&guard, address, len) {
            NativeAccessResult::OutOfBounds => NativeAccessResult::OutOfBounds,
            NativeAccessResult::Freed => NativeAccessResult::Freed,
            NativeAccessResult::Unmanaged | NativeAccessResult::Managed(()) => {
                NativeAccessResult::Unmanaged
            }
        }
    }

    /// Reads `len` bytes into a `Vec<u8>`, atomically classifying active, OOB, freed, and unmanaged
    /// address ranges.
    pub fn read_bytes_with_status(&self, address: i64, len: usize) -> NativeAccessResult<Vec<u8>> {
        if len == 0 {
            return NativeAccessResult::Managed(Vec::new());
        }
        if self.is_definitely_unmanaged(address, len) {
            return NativeAccessResult::Unmanaged;
        }
        let guard = self.memory.read();
        if let Some((&base, buf_lock)) = guard.range(..=address).next_back() {
            let offset = offset_from_base(address, base);
            let buf = buf_lock.read();
            if let Some(end) = offset.checked_add(len)
                && end <= buf.len()
            {
                let mut bytes = Vec::new();
                if bytes.try_reserve_exact(len).is_ok() {
                    bytes.resize(len, 0);
                    if buf.copy_to(offset, &mut bytes).is_some() {
                        return NativeAccessResult::Managed(bytes);
                    }
                }
                return NativeAccessResult::OutOfBounds;
            }
        }
        match self.classify_miss_locked(&guard, address, len) {
            NativeAccessResult::OutOfBounds => NativeAccessResult::OutOfBounds,
            NativeAccessResult::Freed => NativeAccessResult::Freed,
            NativeAccessResult::Unmanaged | NativeAccessResult::Managed(()) => {
                NativeAccessResult::Unmanaged
            }
        }
    }

    /// Writes `data` starting at `address`, atomically classifying active, OOB, freed, and
    /// unmanaged address ranges.
    pub fn write_bytes_with_status(&self, address: i64, data: &[u8]) -> NativeAccessResult<()> {
        self.write_bytes_with_ordering(address, data, Ordering::Relaxed)
    }

    /// Writes `data` starting at `address` with the requested atomic memory [`Ordering`],
    /// atomically classifying active, OOB, freed, and unmanaged address ranges.
    pub fn write_bytes_with_ordering(
        &self,
        address: i64,
        data: &[u8],
        ordering: Ordering,
    ) -> NativeAccessResult<()> {
        if data.is_empty() {
            return NativeAccessResult::Managed(());
        }
        if self.is_definitely_unmanaged(address, data.len()) {
            return NativeAccessResult::Unmanaged;
        }
        let guard = self.memory.read();
        if let Some((&base, buf_lock)) = guard.range(..=address).next_back() {
            let offset = offset_from_base(address, base);
            #[cfg(not(target_family = "wasm"))]
            {
                if matches!(data.len(), 1 | 2 | 4 | 8) && offset.is_multiple_of(data.len()) {
                    let buf = buf_lock.read();
                    if buf.copy_from_ordered(offset, data, ordering).is_some() {
                        return NativeAccessResult::Managed(());
                    }
                } else {
                    let buf = buf_lock.write();
                    if buf.copy_from_ordered(offset, data, ordering).is_some() {
                        return NativeAccessResult::Managed(());
                    }
                }
            }
            #[cfg(target_family = "wasm")]
            {
                let mut buf = buf_lock.write();
                if buf.copy_from_ordered(offset, data, ordering).is_some() {
                    return NativeAccessResult::Managed(());
                }
            }
        }
        self.classify_miss_locked(&guard, address, data.len())
    }

    /// Fills `len` bytes starting at `address` with `value`, atomically classifying active, OOB,
    /// freed, and unmanaged address ranges.
    pub fn set_bytes_with_status(
        &self,
        address: i64,
        len: usize,
        value: u8,
    ) -> NativeAccessResult<()> {
        if len == 0 {
            return NativeAccessResult::Managed(());
        }
        if self.is_definitely_unmanaged(address, len) {
            return NativeAccessResult::Unmanaged;
        }
        let guard = self.memory.read();
        if let Some((&base, buf_lock)) = guard.range(..=address).next_back() {
            let offset = offset_from_base(address, base);
            #[cfg(not(target_family = "wasm"))]
            let buf = buf_lock.write();
            #[cfg(target_family = "wasm")]
            let mut buf = buf_lock.write();
            if buf.fill(offset, len, value).is_some() {
                return NativeAccessResult::Managed(());
            }
        }
        self.classify_miss_locked(&guard, address, len)
    }

    /// Performs a compare-and-exchange of `N` bytes starting at `address`, atomically classifying
    /// active, OOB, freed, and unmanaged address ranges.
    ///
    /// On native targets, naturally aligned 1/2/4/8-byte exchanges execute lock-free hardware
    /// atomic CAS directly on the backing `PageBlock` words so they are atomic with concurrent
    /// C/FFI code.
    pub fn compare_exchange_with_status<const N: usize>(
        &self,
        address: i64,
        expected: [u8; N],
        replacement: [u8; N],
    ) -> NativeAccessResult<[u8; N]> {
        if N > 0 && self.is_definitely_unmanaged(address, N) {
            return NativeAccessResult::Unmanaged;
        }
        let guard = self.memory.read();
        if let Some((&base, buf_lock)) = guard.range(..=address).next_back() {
            let start = offset_from_base(address, base);
            #[cfg(not(target_family = "wasm"))]
            {
                let host_aligned =
                    usize::try_from(address).is_ok_and(|addr| addr.is_multiple_of(N));
                if matches!(N, 1 | 2 | 4 | 8) && host_aligned {
                    let buf = buf_lock.read();
                    if let Some(prev) = buf.compare_exchange_atomic(start, expected, replacement) {
                        return NativeAccessResult::Managed(prev);
                    }
                } else {
                    let buf = buf_lock.write();
                    if let Some(prev) = buf.compare_exchange_unaligned(start, expected, replacement)
                    {
                        return NativeAccessResult::Managed(prev);
                    }
                }
            }
            #[cfg(target_family = "wasm")]
            {
                let mut buf = buf_lock.write();
                if let Some(prev) = buf.compare_exchange(start, expected, replacement) {
                    return NativeAccessResult::Managed(prev);
                }
            }
        }
        match self.classify_miss_locked(&guard, address, N) {
            NativeAccessResult::OutOfBounds => NativeAccessResult::OutOfBounds,
            NativeAccessResult::Freed => NativeAccessResult::Freed,
            NativeAccessResult::Unmanaged | NativeAccessResult::Managed(()) => {
                NativeAccessResult::Unmanaged
            }
        }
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
        if len > 0 && self.is_definitely_unmanaged(address, len) {
            return None;
        }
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

    /// Tries to read `dst.len()` bytes starting at `address` directly into `dst` without
    /// allocating.
    ///
    /// # Returns
    ///
    /// `None` if the requested range does not fall completely within a live allocation.
    pub fn try_read_into(&self, address: i64, dst: &mut [u8]) -> Option<()> {
        if dst.is_empty() {
            return Some(());
        }
        if self.is_definitely_unmanaged(address, dst.len()) {
            return None;
        }
        let guard = self.memory.read();
        let (&base, buf_lock) = guard.range(..=address).next_back()?;
        let offset = offset_from_base(address, base);
        let buf = buf_lock.read();
        let end = offset.checked_add(dst.len())?;
        if end > buf.len() {
            return None;
        }
        buf.copy_to(offset, dst)
    }

    /// Returns the number of bytes from `address` to the end of its allocation.
    #[must_use]
    pub fn remaining_len(&self, address: i64) -> Option<usize> {
        if self.is_definitely_unmanaged(address, 1) {
            return None;
        }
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
        if len > 0 && self.is_definitely_unmanaged(address, len) {
            return None;
        }
        let guard = self.memory.read();
        let (&base, buf_lock) = guard.range(..=address).next_back()?;
        let offset = offset_from_base(address, base);
        let buf = buf_lock.read();
        buf.read_with(offset, len, f)
    }

    /// Compare and exchange a native word.
    ///
    /// On native targets, naturally aligned 1/2/4/8-byte accesses use lock-free hardware atomics
    /// directly on the pinned `PageBlock` backing so exchanges are atomic with concurrent C/FFI
    /// code. Unaligned or cross-word accesses synchronize under the allocation's write lock.
    pub fn compare_exchange<const N: usize>(
        &self,
        address: i64,
        expected: [u8; N],
        replacement: [u8; N],
    ) -> Option<[u8; N]> {
        match self.compare_exchange_with_status(address, expected, replacement) {
            NativeAccessResult::Managed(previous) => Some(previous),
            NativeAccessResult::OutOfBounds
            | NativeAccessResult::Freed
            | NativeAccessResult::Unmanaged => None,
        }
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
        if !data.is_empty() && self.is_definitely_unmanaged(address, data.len()) {
            return false;
        }
        let guard = self.memory.read();
        if let Some((&base, buf_lock)) = guard.range(..=address).next_back() {
            let offset = offset_from_base(address, base);
            #[cfg(not(target_family = "wasm"))]
            let buf = buf_lock.write();
            #[cfg(target_family = "wasm")]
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
        if self.is_definitely_unmanaged(address, 1) {
            return None;
        }
        let guard = self.memory.read();
        let (&base, buf_lock) = guard.range(..=address).next_back()?;
        let offset = offset_from_base(address, base);
        let buf = buf_lock.read();
        buf.read_cstring(offset)
    }

    /// Checks if the given address falls within any managed allocation.
    pub fn contains(&self, address: i64) -> bool {
        if self.is_definitely_unmanaged(address, 1) {
            return false;
        }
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
        if len > 0 && self.is_definitely_unmanaged(address, len) {
            return None;
        }
        let guard = self.memory.read();
        let (&base, buf_lock) = guard.range(..=address).next_back()?;
        let offset = offset_from_base(address, base);
        let buf = buf_lock.read();
        let end = offset.checked_add(len)?;
        if end > buf.len() {
            return None;
        }
        let ptr = buf.host_ptr().wrapping_add(offset);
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
        let addr = allocate(&mem, 2 * usize::from(MAPPING_ALIGNMENT));
        let boundary = addr + NativeMemory::PAGE_ALIGNMENT;
        // Write across the page boundary
        mem.write_i64(boundary - 4, 0x0102_0304_0506_0708);
        assert_eq!(mem.read_i64(boundary - 4), Some(0x0102_0304_0506_0708));
        // CAS across page boundary
        let old = mem.compare_exchange(
            boundary - 4,
            0x0102_0304_0506_0708i64.to_ne_bytes(),
            0x1122_3344_5566_7788i64.to_ne_bytes(),
        );
        assert_eq!(old, Some(0x0102_0304_0506_0708i64.to_ne_bytes()));
        assert_eq!(mem.read_i64(boundary - 4), Some(0x1122_3344_5566_7788));
        // C string crossing page boundary
        mem.write_bytes(boundary - 3, b"hello_page\0");
        assert_eq!(
            mem.try_read_cstring(boundary - 3),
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

    #[test]
    fn test_access_status_distinguishes_managed_oob_freed_and_unmanaged() {
        let mem = NativeMemory::new();
        assert!(!mem.allows_foreign_host_access());
        let addr = allocate(&mem, 8);
        assert_eq!(
            mem.write_bytes_with_status(addr, &[1, 2, 3, 4, 5, 6, 7, 8]),
            NativeAccessResult::Managed(())
        );
        assert_eq!(
            mem.read_bytes_with_status(addr, 8),
            NativeAccessResult::Managed(vec![1, 2, 3, 4, 5, 6, 7, 8])
        );
        // Partially OOB past logical end.
        assert_eq!(
            mem.read_bytes_with_status(addr + 4, 8),
            NativeAccessResult::OutOfBounds
        );
        assert_eq!(
            mem.write_bytes_with_status(addr + 4, &[9; 8]),
            NativeAccessResult::OutOfBounds
        );
        assert_eq!(
            mem.set_bytes_with_status(addr + 4, 8, 0xAA),
            NativeAccessResult::OutOfBounds
        );
        assert_eq!(
            mem.compare_exchange_with_status(addr + 4, [0; 8], [1; 8]),
            NativeAccessResult::OutOfBounds
        );
        // Starting before the allocation and spilling into it.
        assert_eq!(
            mem.read_bytes_with_status(addr - 4, 8),
            NativeAccessResult::OutOfBounds
        );
        // Trailing page slack on native targets.
        #[cfg(not(target_family = "wasm"))]
        assert_eq!(
            mem.read_bytes_with_status(addr + 16, 4),
            NativeAccessResult::OutOfBounds
        );
        // Freed range is tombstoned and never classified as Unmanaged.
        mem.free(addr);
        assert_eq!(
            mem.read_bytes_with_status(addr, 4),
            NativeAccessResult::Freed
        );
        assert_eq!(
            mem.write_bytes_with_status(addr, &[0; 4]),
            NativeAccessResult::Freed
        );
        assert_eq!(
            mem.set_bytes_with_status(addr, 4, 0xFF),
            NativeAccessResult::Freed
        );
        assert_eq!(
            mem.compare_exchange_with_status(addr, [0; 4], [1; 4]),
            NativeAccessResult::Freed
        );
        // Completely unrelated address is Unmanaged.
        assert_eq!(
            mem.read_bytes_with_status(42, 4),
            NativeAccessResult::Unmanaged
        );
    }

    #[test]
    fn test_freed_tombstone_trim_and_split_on_reuse() {
        let mut freed = FreedRanges::default();
        freed.insert(0x10_0000, 8192);
        assert!(freed.overlaps(0x10_0000, 4));
        assert!(freed.overlaps(0x10_1000, 4));
        // Middle range reused -> leaves left and right tombstones intact.
        freed.remove_overlap(0x10_0800, 4096);
        assert!(freed.overlaps(0x10_0000, 4));
        assert!(!freed.overlaps(0x10_0800, 4096));
        assert!(freed.overlaps(0x10_1800, 4));
        // Full range reused -> clears both remainders.
        freed.remove_overlap(0x10_0000, 8192);
        assert!(!freed.overlaps(0x10_0000, 8192));
    }

    #[test]
    #[cfg(not(target_family = "wasm"))]
    fn test_concurrent_hardware_atomic_compare_exchange() {
        const THREADS: usize = 8;
        const ITERS: u32 = 2_000;
        let mem = Arc::new(NativeMemory::new());
        let addr = allocate(&mem, 64);

        let handles: Vec<_> = std::iter::repeat_with(|| {
            let mem = Arc::clone(&mem);
            std::thread::spawn(move || {
                for _ in 0..ITERS {
                    // Aligned 32-bit CAS increment at offset 4.
                    let mut cur32 = mem.read_i32(addr + 4).expect("read i32").cast_unsigned();
                    loop {
                        let next = cur32.wrapping_add(1);
                        let prev = mem
                            .compare_exchange(addr + 4, cur32.to_ne_bytes(), next.to_ne_bytes())
                            .expect("cas32");
                        let obs = u32::from_ne_bytes(prev);
                        if obs == cur32 {
                            break;
                        }
                        cur32 = obs;
                    }
                    // Aligned 64-bit CAS increment at offset 8.
                    let mut cur64 = mem.read_i64(addr + 8).expect("read i64").cast_unsigned();
                    loop {
                        let next = cur64.wrapping_add(1);
                        let prev = mem
                            .compare_exchange(addr + 8, cur64.to_ne_bytes(), next.to_ne_bytes())
                            .expect("cas64");
                        let obs = u64::from_ne_bytes(prev);
                        if obs == cur64 {
                            break;
                        }
                        cur64 = obs;
                    }
                }
            })
        })
        .take(THREADS)
        .collect();
        for h in handles {
            h.join().expect("thread panicked");
        }
        let expected32 = u32::try_from(THREADS).expect("threads") * ITERS;
        let expected64 = u64::from(expected32);
        assert_eq!(
            mem.read_i32(addr + 4).map(i32::cast_unsigned),
            Some(expected32)
        );
        assert_eq!(
            mem.read_i64(addr + 8).map(i64::cast_unsigned),
            Some(expected64)
        );
        // Guard bytes around the CAS targets remained untouched.
        assert_eq!(mem.read_i32(addr), Some(0));
        assert_eq!(mem.read_i64(addr + 16), Some(0));
    }

    #[test]
    #[cfg(not(target_family = "wasm"))]
    fn test_quarantined_freed_pages_never_collide_with_host_allocations() {
        let mem = NativeMemory::with_foreign_host_access(true);
        let mut freed_addrs = Vec::new();
        let mut host_allocs: Vec<Vec<u8>> = Vec::new();

        for _ in 0..64 {
            let addr = allocate(&mem, 64);
            mem.free(addr);
            freed_addrs.push(addr);

            // Allocate host buffers of varying sizes (matching FFM upcall scratch buffers and
            // libc heap chunks) and verify none can collide with active freed tombstones.
            for size in [8usize, 16, 32, 64, 256, 4096] {
                let buf = vec![0xABu8; size];
                let host_addr = i64::try_from(buf.as_ptr().addr()).expect("host ptr fits i64");
                assert_eq!(
                    mem.read_bytes_with_status(host_addr, 8),
                    NativeAccessResult::Unmanaged,
                    "live host allocation at {host_addr:#x} falsely collided with freed tombstone"
                );
                host_allocs.push(buf);
            }
        }

        // Every freed managed allocation remains quarantined and detected as Freed.
        for addr in freed_addrs {
            assert_eq!(
                mem.read_bytes_with_status(addr, 8),
                NativeAccessResult::Freed
            );
        }
        drop(host_allocs);
    }

    #[test]
    #[cfg(not(target_family = "wasm"))]
    fn test_quarantine_eviction_clears_tombstone_before_releasing_pages() {
        let mem = NativeMemory::new();
        let chunk_size = MAX_FREED_QUARANTINE_BYTES / 8;
        let first = allocate(&mem, chunk_size);
        // Allocate all eviction chunks while `first` is live so their virtual addresses are
        // guaranteed disjoint from `first` even after `first` is evicted and unmapped.
        let others: Vec<i64> = std::iter::repeat_with(|| allocate(&mem, chunk_size))
            .take(9)
            .collect();
        mem.free(first);
        assert_eq!(
            mem.read_bytes_with_status(first, 8),
            NativeAccessResult::Freed
        );

        // Exceed MAX_FREED_QUARANTINE_BYTES so `first` is evicted and its tombstone cleared.
        let mut last = first;
        for addr in others {
            mem.free(addr);
            last = addr;
        }
        assert_eq!(
            mem.read_bytes_with_status(first, 8),
            NativeAccessResult::Unmanaged
        );
        assert_eq!(
            mem.read_bytes_with_status(last, 8),
            NativeAccessResult::Freed
        );
        assert!(mem.freed.read().quarantined_bytes <= MAX_FREED_QUARANTINE_BYTES);

        // Single allocation larger than the quarantine budget is released without a dangling
        // tombstone so host allocator reuse cannot cause false-positive UAFs.
        let huge = allocate(&mem, MAX_FREED_QUARANTINE_BYTES + PAGE_SIZE);
        mem.free(huge);
        assert_eq!(
            mem.read_bytes_with_status(huge, 8),
            NativeAccessResult::Unmanaged
        );
    }

    #[test]
    fn test_foreign_range_coalescing_and_lookup() {
        let mem = NativeMemory::new();
        // Register two disjoint ranges: [0x1000, 0x1100) and [0x1200, 0x1300).
        mem.register_foreign_range(0x1000, 0x100);
        mem.register_foreign_range(0x1200, 0x100);
        assert_eq!(mem.foreign_ranges.read().len(), 2);

        // Adjacent range [0x1100, 0x1200) must NOT coalesce across distinct allocation boundaries.
        mem.register_foreign_range(0x1100, 0x100);
        assert_eq!(mem.foreign_ranges.read().len(), 3);
        assert!(mem.is_registered_foreign_range(0x1000, 0x100));
        assert!(mem.is_registered_foreign_range(0x1100, 0x100));
        assert!(mem.is_registered_foreign_range(0x1200, 0x100));
        assert!(!mem.is_registered_foreign_range(0x10f8, 0x10)); // spans boundary
        assert!(!mem.is_registered_foreign_range(0x11f8, 0x10)); // spans boundary

        // Strictly overlapping range [0x1080, 0x1250) merges all three into [0x1000, 0x1300).
        mem.register_foreign_range(0x1080, 0x1d0);
        assert_eq!(mem.foreign_ranges.read().len(), 1);
        assert_eq!(mem.foreign_ranges.read().get(&0x1000), Some(&0x1300));

        assert!(mem.is_registered_foreign_range(0x1000, 1));
        assert!(mem.is_registered_foreign_range(0x1000, 0x300));
        assert!(mem.is_registered_foreign_range(0x12ff, 1));
        assert!(!mem.is_registered_foreign_range(0x0fff, 1));
        assert!(!mem.is_registered_foreign_range(0x1000, 0x301));
        assert!(!mem.is_registered_foreign_range(0x1300, 1));
        assert!(mem.is_registered_foreign_range(0x1000, 0));
        assert!(!mem.is_registered_foreign_range(0x1301, 0));
    }

    #[test]
    #[cfg(not(target_family = "wasm"))]
    fn test_managed_occupancy_tracks_live_quarantined_evicted_and_boundary_ranges() {
        let mem = NativeMemory::new();
        assert!(!mem.managed_occupancy_ptr().is_null());
        // Fresh instance has zero occupied buckets for any valid non-empty range.
        assert!(mem.is_definitely_unmanaged(0x0040_0000, 8));
        assert!(!mem.is_definitely_unmanaged(-4, 8));
        assert!(!mem.is_definitely_unmanaged(0x0040_0000, 0));

        // Live allocation marks its 2 MiB bucket(s) occupied (including trailing page slack).
        let addr = allocate(&mem, 64);
        assert!(!mem.is_definitely_unmanaged(addr, 8));
        assert!(!mem.is_definitely_unmanaged(addr + 64, 4));
        // A range starting before the allocation's bucket and crossing into it must never report
        // definitely unmanaged.
        let bucket_start = addr & !(i64::try_from(MANAGED_OCCUPANCY_BUCKET_BYTES).unwrap() - 1);
        if bucket_start >= 8 {
            assert!(!mem.is_definitely_unmanaged(bucket_start - 4, 8));
        }

        // Moving to quarantine on free keeps the bucket occupied so UAF detection stays exact.
        mem.free(addr);
        assert!(!mem.is_definitely_unmanaged(addr, 8));
        assert_eq!(
            mem.read_fixed_ordered::<4>(addr, Ordering::Relaxed),
            NativeAccessResult::Freed
        );

        // Oversized allocation exceeding quarantine cap clears its bucket immediately on free.
        let huge = allocate(&mem, MAX_FREED_QUARANTINE_BYTES + PAGE_SIZE);
        assert!(!mem.is_definitely_unmanaged(huge, 8));
        mem.free(huge);
        assert_eq!(
            mem.read_fixed_ordered::<4>(huge, Ordering::Relaxed),
            NativeAccessResult::Unmanaged
        );
    }

    #[cfg(not(target_family = "wasm"))]
    #[derive(Debug)]
    struct TestBacking {
        base: i64,
        data: RwLock<Vec<u8>>,
    }

    #[cfg(not(target_family = "wasm"))]
    impl NativeBacking for TestBacking {
        fn base_address(&self) -> i64 {
            self.base
        }

        fn len(&self) -> usize {
            self.data.read().len()
        }

        fn host_ptr(&self) -> *const u8 {
            self.data.read().as_ptr()
        }

        fn copy_to(&self, offset: usize, dst: &mut [u8]) -> Option<()> {
            let data = self.data.read();
            let slice = data.get(offset..offset.checked_add(dst.len())?)?;
            dst.copy_from_slice(slice);
            Some(())
        }

        fn copy_from(&self, offset: usize, src: &[u8]) -> Option<()> {
            let mut data = self.data.write();
            let slice = data.get_mut(offset..offset.checked_add(src.len())?)?;
            slice.copy_from_slice(src);
            Some(())
        }

        fn fill(&self, offset: usize, len: usize, value: u8) -> Option<()> {
            let mut data = self.data.write();
            let slice = data.get_mut(offset..offset.checked_add(len)?)?;
            slice.fill(value);
            Some(())
        }

        fn compare_exchange_atomic(
            &self,
            offset: usize,
            expected: &[u8],
            replacement: &[u8],
            previous: &mut [u8],
        ) -> Option<()> {
            let mut data = self.data.write();
            let slice = data.get_mut(offset..offset.checked_add(expected.len())?)?;
            previous.copy_from_slice(slice);
            if slice == expected {
                slice.copy_from_slice(replacement);
            }
            Some(())
        }

        fn read_cstring(&self, offset: usize) -> Option<Vec<u8>> {
            let data = self.data.read();
            let rest = data.get(offset..)?;
            let nul = rest.iter().position(|&b| b == 0)?;
            Some(rest.get(..nul)?.to_vec())
        }

        fn sync(&self, _offset: usize, _len: usize) -> std::io::Result<()> {
            Ok(())
        }

        fn is_loaded(&self, _offset: usize, _len: usize) -> bool {
            true
        }

        fn advise(&self, _offset: usize, _len: usize, _will_need: bool) {}
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn test_native_memory_external_backing_and_status() {
        let mem = NativeMemory::new();
        assert!(format!("{:?}", mem.occupancy).contains("ManagedOccupancy"));
        let page_block = PageBlock::zeroed();
        assert!(format!("{page_block:?}").contains("PageBlock"));

        // Invalid base_address <= 0 is rejected.
        let invalid = TestBacking {
            base: 0,
            data: RwLock::new(vec![0u8; 16]),
        };
        assert!(!invalid.is_empty());
        assert_eq!(invalid.backing_len(), 16);
        assert!(mem.register_backing(Box::new(invalid)).is_none());

        let base = 0x1_0000_0000i64;
        let backing = TestBacking {
            base,
            data: RwLock::new(vec![0u8; 64]),
        };
        assert_eq!(mem.register_backing(Box::new(backing)), Some(base));
        assert!(mem.is_external_backing(base));
        assert_eq!(
            mem.with_host_range(base, 4, |ptr, _len| !ptr.is_null()),
            Some(true)
        );
        assert!(mem.with_host_range(0x2_0000_0000, 8, |_, _| ()).is_none());

        assert_eq!(
            mem.write_bytes_with_ordering(base, b"hello\0", Ordering::Release),
            NativeAccessResult::Managed(())
        );
        assert_eq!(
            mem.write_bytes_with_ordering(base, b"world\0", Ordering::SeqCst),
            NativeAccessResult::Managed(())
        );
        assert_eq!(mem.read_cstring(base), b"world".to_vec());

        assert_eq!(
            mem.read_with_ordering(base, 5, Ordering::Acquire, <[u8]>::to_vec),
            NativeAccessResult::Managed(b"world".to_vec())
        );
        assert_eq!(
            mem.read_with_status(base, 5, <[u8]>::to_vec),
            NativeAccessResult::Managed(b"world".to_vec())
        );
        assert_eq!(
            mem.read_with_status(base, 0, <[u8]>::len),
            NativeAccessResult::Managed(0)
        );
        assert_eq!(
            mem.read_with_status(base + 60, 16, <[u8]>::len),
            NativeAccessResult::OutOfBounds
        );
        assert_eq!(
            mem.read_with_status(0x2_0000_0000, 8, <[u8]>::len),
            NativeAccessResult::Unmanaged
        );

        assert_eq!(
            mem.set_bytes_with_status(base + 16, 8, 0xAB),
            NativeAccessResult::Managed(())
        );
        assert_eq!(
            mem.set_bytes_with_status(base, 0, 0xAB),
            NativeAccessResult::Managed(())
        );
        assert_eq!(
            mem.read_bytes_with_status(base + 16, 4),
            NativeAccessResult::Managed(vec![0xAB; 4])
        );
        assert_eq!(
            mem.read_bytes_with_status(base, 0),
            NativeAccessResult::Managed(Vec::new())
        );
        assert_eq!(
            mem.read_bytes_with_status(base + 60, 16),
            NativeAccessResult::OutOfBounds
        );
        assert_eq!(mem.read_bytes(0x2_0000_0000, 4), vec![0u8; 4]);
        assert_eq!(
            mem.compare_exchange::<4>(0x2_0000_0000, [0; 4], [1; 4]),
            None
        );
        assert_eq!(
            mem.compare_exchange_with_status::<4>(0x2_0000_0000, [0; 4], [1; 4]),
            NativeAccessResult::Unmanaged
        );
        assert_eq!(
            mem.write_bytes_with_ordering(base, &[], Ordering::Relaxed),
            NativeAccessResult::Managed(())
        );
        assert_eq!(
            mem.read_fixed_ordered::<0>(base, Ordering::Relaxed),
            NativeAccessResult::Managed([])
        );
        assert_eq!(
            mem.write_fixed_ordered::<0>(base, [], Ordering::Relaxed),
            NativeAccessResult::Managed(())
        );
        assert_eq!(
            mem.classify_miss_locked(&mem.memory.read(), base, 0),
            NativeAccessResult::Unmanaged
        );
        mem.free(base);
        assert!(!mem.is_external_backing(base));
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn test_native_memory_external_hints_and_try_read_into() {
        let mem = NativeMemory::new();
        let base = 0x1_0000_0000i64;
        let backing = TestBacking {
            base,
            data: RwLock::new(vec![0xABu8; 64]),
        };
        assert_eq!(mem.register_backing(Box::new(backing)), Some(base));
        assert!(mem.advise_external(base, 16, true));
        assert!(!mem.advise_external(base + 128, 8, true));
        assert!(!mem.advise_external(0x0001_0000, 8, true));
        assert!(mem.sync_external(base, 16).is_some());
        assert_eq!(mem.is_external_loaded(base, 16), Some(true));

        let mut buf = [0u8; 4];
        assert_eq!(mem.try_read_into(base, &mut []), Some(()));
        assert_eq!(mem.try_read_into(0x2_0000_0000, &mut buf), None);
        assert_eq!(mem.try_read_into(base + 62, &mut buf), None);
        assert_eq!(mem.try_read_into(base + 16, &mut buf), Some(()));
        assert_eq!(buf, [0xAB; 4]);
        mem.free(base);
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn test_native_memory_occupancy_tombstones_and_realloc() {
        let mem = NativeMemory::new();

        // Zero-length and overflow foreign ranges + subsumed foreign range.
        mem.register_foreign_range(0x5000, 0);
        mem.register_foreign_range(usize::MAX, 16);
        mem.register_foreign_range(0x5000, 0x200);
        mem.register_foreign_range(0x5050, 0x50);
        assert!(!mem.is_registered_foreign_range(usize::MAX, 16));

        // Reallocate with new_size == 0 frees non-zero allocation and returns 0.
        let addr = allocate(&mem, 32);
        assert_eq!(
            mem.write_bytes_with_ordering(addr, &[1, 2, 3, 4], Ordering::Relaxed),
            NativeAccessResult::Managed(())
        );
        let moved = mem.reallocate(addr, 64).expect("realloc grow");
        assert_eq!(
            mem.read_with_status(addr, 4, <[u8]>::len),
            NativeAccessResult::Freed
        );
        assert_eq!(mem.reallocate(moved, 0), Some(0));
        assert_eq!(
            mem.read_with_status(moved, 4, <[u8]>::len),
            NativeAccessResult::Freed
        );

        // Exercise ManagedOccupancy edge paths: zero-len, huge >= MANAGED_OCCUPANCY_BITS, multi-bucket.
        let occ = ManagedOccupancy::default();
        occ.add_range(0x1000, 0);
        occ.remove_range(0x1000, 0);
        assert!(occ.is_definitely_unmanaged(0x1000, MANAGED_OCCUPANCY_BUCKET_BYTES * 2));
        let span = MANAGED_OCCUPANCY_BITS * MANAGED_OCCUPANCY_BUCKET_BYTES;
        assert!(!occ.is_definitely_unmanaged(0x1000, span));
        occ.add_range(0x1000, span);
        assert!(!occ.is_definitely_unmanaged(0x1000, 8));
        occ.remove_range(0x1000, span);
        assert!(occ.is_definitely_unmanaged(0x1000, 8));

        // Exercise FreedRanges edge paths: len == 0, overlap with prev/next, > MAX_FREED_TOMBSTONES.
        let mut tombstones = FreedRanges::default();
        tombstones.insert(0x1000, 0);
        tombstones.insert(0x1000, 0x100);
        tombstones.insert(0x1200, 0x100);
        assert!(tombstones.overlaps(0x1180, 0x100));
        tombstones.remove_overlap(0x1080, 0x100);
        for i in 0..=(MAX_FREED_TOMBSTONES + 2) {
            tombstones.insert(i64::try_from(0x10_0000 + i * 0x100).unwrap_or(0), 0x40);
        }
        assert!(tombstones.ranges.len() <= MAX_FREED_TOMBSTONES);
    }

    #[cfg(not(target_family = "wasm"))]
    #[expect(clippy::too_many_lines)]
    #[test]
    fn test_native_memory_external_ordered_cas_and_quarantine_eviction() {
        let mem = NativeMemory::new();

        // Register a TestBacking at an 8-byte aligned positive base address.
        let backing = Box::new(TestBacking {
            base: 0x0010_0000,
            data: RwLock::new(vec![0u8; 64]),
        });
        let ext_base = mem.register_backing(backing).expect("register external");
        assert!(mem.is_external_backing(ext_base));
        assert!(mem.sync_external(ext_base, 16).is_some());
        assert_eq!(mem.is_external_loaded(ext_base, 16), Some(true));
        assert!(mem.advise_external(ext_base, 16, true));
        assert!(!mem.advise_external(0x10, 16, false));
        assert!(!mem.advise_external(ext_base + 128, 16, false));

        // External write/read with Relaxed, Acquire/Release, SeqCst orderings + fill + CAS.
        for ord in [Ordering::Relaxed, Ordering::Release, Ordering::SeqCst] {
            assert_eq!(
                mem.write_fixed_ordered::<4>(ext_base, [1, 2, 3, 4], ord),
                NativeAccessResult::Managed(())
            );
            assert_eq!(
                mem.write_bytes_with_ordering(ext_base + 8, &[5, 6, 7, 8], ord),
                NativeAccessResult::Managed(())
            );
            assert_eq!(
                mem.write_bytes_with_ordering(ext_base + 13, &[9, 10, 11], ord),
                NativeAccessResult::Managed(())
            );
        }
        for ord in [Ordering::Relaxed, Ordering::Acquire, Ordering::SeqCst] {
            assert_eq!(
                mem.read_fixed_ordered::<4>(ext_base, ord),
                NativeAccessResult::Managed([1, 2, 3, 4])
            );
            assert_eq!(
                mem.read_with_ordering(ext_base + 8, 4, ord, <[u8]>::to_vec),
                NativeAccessResult::Managed(vec![5, 6, 7, 8])
            );
        }
        assert_eq!(
            mem.set_bytes_with_status(ext_base + 16, 8, 0xCC),
            NativeAccessResult::Managed(())
        );
        assert_eq!(
            mem.read_bytes_with_status(ext_base + 16, 4),
            NativeAccessResult::Managed(vec![0xCC; 4])
        );
        // External compare_exchange_atomic (match + mismatch + OOB).
        assert_eq!(
            mem.compare_exchange_with_status::<4>(ext_base, [1, 2, 3, 4], [10, 20, 30, 40]),
            NativeAccessResult::Managed([1, 2, 3, 4])
        );
        assert_eq!(
            mem.compare_exchange_with_status::<4>(ext_base, [1, 2, 3, 4], [0, 0, 0, 0]),
            NativeAccessResult::Managed([10, 20, 30, 40])
        );
        assert_eq!(
            mem.compare_exchange_with_status::<4>(ext_base + 62, [0; 4], [1; 4]),
            NativeAccessResult::OutOfBounds
        );
        // Unaligned CAS on external backing.
        assert_eq!(
            mem.compare_exchange_with_status::<4>(ext_base + 1, [20, 30, 40, 0], [21, 31, 41, 1]),
            NativeAccessResult::Managed([20, 30, 40, 0])
        );

        // Heap allocation covering read/write_fixed_ordered::<4> & <8> across orderings, unaligned, OOB, 0-size.
        let heap = allocate(&mem, 32);
        assert!(!mem.advise_external(heap, 8, true));
        assert_eq!(
            mem.read_fixed_ordered::<0>(heap, Ordering::Relaxed),
            NativeAccessResult::Managed([])
        );
        assert_eq!(
            mem.write_fixed_ordered::<0>(heap, [], Ordering::Relaxed),
            NativeAccessResult::Managed(())
        );
        assert_eq!(
            mem.read_bytes_with_status(heap, 0),
            NativeAccessResult::Managed(Vec::new())
        );
        assert_eq!(
            mem.write_bytes_with_ordering(heap, &[], Ordering::Relaxed),
            NativeAccessResult::Managed(())
        );
        assert_eq!(
            mem.set_bytes_with_status(heap, 0, 1),
            NativeAccessResult::Managed(())
        );
        for ord in [Ordering::Relaxed, Ordering::Release, Ordering::SeqCst] {
            assert_eq!(
                mem.write_fixed_ordered::<4>(heap, [1, 2, 3, 4], ord),
                NativeAccessResult::Managed(())
            );
            assert_eq!(
                mem.write_fixed_ordered::<4>(heap + 1, [5, 6, 7, 8], ord),
                NativeAccessResult::Managed(())
            );
            assert_eq!(
                mem.write_fixed_ordered::<8>(heap + 8, [9; 8], ord),
                NativeAccessResult::Managed(())
            );
            assert_eq!(
                mem.write_bytes_with_ordering(heap + 16, &[1, 2, 3, 4], ord),
                NativeAccessResult::Managed(())
            );
        }
        for ord in [Ordering::Relaxed, Ordering::Acquire, Ordering::SeqCst] {
            assert!(matches!(
                mem.read_fixed_ordered::<4>(heap, ord),
                NativeAccessResult::Managed(_)
            ));
            assert!(matches!(
                mem.read_fixed_ordered::<4>(heap + 1, ord),
                NativeAccessResult::Managed(_)
            ));
            assert!(matches!(
                mem.read_fixed_ordered::<8>(heap + 8, ord),
                NativeAccessResult::Managed(_)
            ));
        }
        // Heap aligned CAS (4-byte + 8-byte match/mismatch) and unaligned CAS + OOB.
        assert_eq!(
            mem.write_fixed_ordered::<4>(heap, [1, 2, 3, 4], Ordering::SeqCst),
            NativeAccessResult::Managed(())
        );
        assert_eq!(
            mem.compare_exchange_with_status::<4>(heap, [1, 2, 3, 4], [4, 3, 2, 1]),
            NativeAccessResult::Managed([1, 2, 3, 4])
        );
        assert_eq!(
            mem.compare_exchange_with_status::<4>(heap, [1, 2, 3, 4], [0, 0, 0, 0]),
            NativeAccessResult::Managed([4, 3, 2, 1])
        );
        assert_eq!(
            mem.compare_exchange_with_status::<8>(heap + 8, [9; 8], [7; 8]),
            NativeAccessResult::Managed([9; 8])
        );
        assert_eq!(
            mem.compare_exchange_with_status::<4>(heap + 1, [3, 2, 1, 8], [6, 6, 6, 6]),
            NativeAccessResult::Managed([3, 2, 1, 8])
        );
        assert_eq!(
            mem.read_fixed_ordered::<4>(heap + 30, Ordering::Relaxed),
            NativeAccessResult::OutOfBounds
        );
        assert_eq!(
            mem.write_fixed_ordered::<4>(heap + 30, [0; 4], Ordering::Relaxed),
            NativeAccessResult::OutOfBounds
        );
        assert_eq!(
            mem.read_bytes_with_status(heap + 30, 8),
            NativeAccessResult::OutOfBounds
        );
        assert_eq!(
            mem.set_bytes_with_status(heap + 30, 8, 1),
            NativeAccessResult::OutOfBounds
        );
        assert_eq!(
            mem.read_bytes_with_status(0x2_0000_0000, 4),
            NativeAccessResult::Unmanaged
        );
        assert_eq!(
            mem.set_bytes_with_status(0x2_0000_0000, 4, 1),
            NativeAccessResult::Unmanaged
        );
        assert_eq!(
            mem.read_bytes(0x2_0000_0000, MAX_NATIVE_ALLOCATION_BYTES + 1)
                .len(),
            0
        );

        // Reallocate edge cases: address == 0, new_size == 0 with address == 0, unmanaged address.
        assert_eq!(mem.reallocate(0, 0), Some(0));
        let fresh = mem.reallocate(0, 16).expect("realloc from 0");
        mem.free(fresh);
        assert_eq!(
            mem.read_bytes_with_status(fresh, 4),
            NativeAccessResult::Freed
        );
        assert_eq!(
            mem.compare_exchange_with_status::<4>(fresh, [0; 4], [1; 4]),
            NativeAccessResult::Freed
        );
        assert_eq!(
            mem.compare_exchange_with_status::<4>(0x2_0000_0000, [0; 4], [1; 4]),
            NativeAccessResult::Unmanaged
        );
        assert!(
            mem.reallocate(heap, MAX_NATIVE_ALLOCATION_BYTES + 1)
                .is_none()
        );

        // Quarantine eviction loop: allocate and free enough chunks to exceed MAX_FREED_QUARANTINE_BYTES.
        let chunk_size = MAX_FREED_QUARANTINE_BYTES / 3;
        let mut addrs = Vec::new();
        for _ in 0..5 {
            addrs.push(allocate(&mem, chunk_size));
        }
        for addr in addrs {
            mem.free(addr);
        }

        // FreedRanges::remove_overlap with len == 0.
        let mut fr = FreedRanges::default();
        fr.remove_overlap(0x1000, 0);

        // External free path.
        mem.free(ext_base);
        mem.free(heap);
        assert!(!mem.is_external_backing(ext_base));
    }
}
