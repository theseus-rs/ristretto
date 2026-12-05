//! Root discovery structures for the garbage collector.
//!
//! Includes JIT linked [`ShadowFrame`]s, thread-local bump-allocated [`HandleStorage`] /
//! [`HandleScope`] for Rust/intrinsics, and 16-way sharded O(1) [`GlobalRoots`] for `Gc<T>`,
//! Java statics, and persistent handles.

use crate::header::{HeapRef, ObjectHeader};
use portable_atomic::AtomicU64;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Root registry occupancy statistics (preserved for public API compatibility).
#[derive(Clone, Copy, Debug, Default)]
pub struct RootStatistics {
    pub slot_roots: usize,
    pub reserved_slots: usize,
    pub compatibility_roots: usize,
    pub pages: usize,
    pub slot_capacity: usize,
    pub overflow_records: usize,
    pub overflow_record_bytes: usize,
    pub page_bytes: usize,
    pub resident_pages: usize,
    pub resident_page_bytes: usize,
    pub cached_empty_pages: usize,
    pub pages_created: u64,
    pub pages_released: u64,
    pub slot_reuses: u64,
}

/// Linked native-stack frame header emitted by the Cranelift JIT (M3) for zero-refcount
/// root discovery.
///
/// Live object references are spilled into `slots[0..count]` only across calls and on cold
/// safepoint slow-paths.
#[repr(C)]
#[derive(Debug)]
pub struct ShadowFrame {
    /// Previous frame in this thread's active chain (null at bottom).
    pub prev: *const Self,
    /// Number of valid `HeapRef` entries in `slots`.
    pub count: usize,
    /// Pointer to contiguous array of `count` `HeapRef` slots on the native stack.
    pub slots: *mut HeapRef,
}

// SAFETY: `ShadowFrame` is only walked while the owning thread is executing its
// own handshake or is detached at a safepoint.
unsafe impl Send for ShadowFrame {}
// SAFETY: read-only during root scanning.
unsafe impl Sync for ShadowFrame {}

impl ShadowFrame {
    /// Walks the linked shadow-frame chain starting at `top`, passing every non-null
    /// managed reference to `visitor`.
    ///
    /// # Safety
    /// `top` must be null or the head of a valid, non-mutating chain of `ShadowFrame`s.
    pub unsafe fn visit_chain(mut top: *const Self, mut visitor: impl FnMut(*mut ObjectHeader)) {
        while !top.is_null() {
            // SAFETY: caller guarantees `top` is a valid frame in the chain.
            let frame = unsafe { &*top };
            if !frame.slots.is_null() {
                for idx in 0..frame.count {
                    // SAFETY: `idx < frame.count` within frame's stack-allocated slot buffer.
                    let slot = unsafe { *frame.slots.add(idx) };
                    if !slot.is_null() {
                        visitor(slot.0);
                    }
                }
            }
            top = frame.prev;
        }
    }
}

/// Chunk size for per-mutator [`HandleStorage`] (512 slots = 4 KiB on 64-bit).
const HANDLE_CHUNK_SLOTS: usize = 512;
/// Maximum handle chunks per mutator (`64 * 512 = 32,768` active scoped handles per thread).
const MAX_HANDLE_CHUNKS: usize = 64;

/// One bump-allocated block of temporary handles belonging to a single mutator.
#[derive(Debug)]
struct HandleChunk {
    slots: [std::sync::atomic::AtomicPtr<ObjectHeader>; HANDLE_CHUNK_SLOTS],
}

impl HandleChunk {
    fn new_boxed() -> Box<Self> {
        Box::new(Self {
            slots: std::array::from_fn(|_| std::sync::atomic::AtomicPtr::new(std::ptr::null_mut())),
        })
    }
}

/// Lock-free per-mutator bump-allocated handle storage (V8 `HandleScope` / `HotSpot` `HandleMark`).
///
/// Pushing a handle is an O(1) lock-free atomic store; exiting a scope resets `len` in O(1).
/// Safe to re-enter during `collect_full()` inside an active [`HandleScope`] with zero deadlock.
#[derive(Debug)]
pub struct HandleStorage {
    chunks: [std::sync::atomic::AtomicPtr<HandleChunk>; MAX_HANDLE_CHUNKS],
    /// Total active handles across `chunks`.
    len: AtomicUsize,
}

// SAFETY: `HandleChunk` allocations are owned by `HandleStorage` and freed in `Drop`.
unsafe impl Send for HandleStorage {}
// SAFETY: all slot and chunk accesses are atomic.
unsafe impl Sync for HandleStorage {}

impl Drop for HandleStorage {
    fn drop(&mut self) {
        for slot in &mut self.chunks {
            let ptr = *slot.get_mut();
            if !ptr.is_null() {
                // SAFETY: `ptr` was allocated via `Box::into_raw(HandleChunk::new_boxed())`.
                unsafe {
                    drop(Box::from_raw(ptr));
                }
            }
        }
    }
}

impl Default for HandleStorage {
    fn default() -> Self {
        Self::new()
    }
}

impl HandleStorage {
    /// Creates an empty handle storage with zero initial heap chunks (allocated lazily on first push).
    #[must_use]
    pub fn new() -> Self {
        Self {
            chunks: std::array::from_fn(
                |_| std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()),
            ),
            len: AtomicUsize::new(0),
        }
    }

    /// Current active handle depth (checkpoint for a [`HandleScope`]).
    #[inline]
    #[must_use]
    pub fn mark(&self) -> usize {
        self.len.load(Ordering::Relaxed)
    }

    fn ensure_chunk(&self, chunk_idx: usize) -> Option<&HandleChunk> {
        let slot = self.chunks.get(chunk_idx)?;
        let mut ptr = slot.load(Ordering::Acquire);
        if ptr.is_null() {
            let fresh = Box::into_raw(HandleChunk::new_boxed());
            match slot.compare_exchange(
                std::ptr::null_mut(),
                fresh,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => ptr = fresh,
                Err(existing) => {
                    // SAFETY: `fresh` was never published.
                    unsafe {
                        drop(Box::from_raw(fresh));
                    }
                    ptr = existing;
                }
            }
        }
        // SAFETY: `ptr` remains live until `HandleStorage::drop`.
        Some(unsafe { &*ptr })
    }

    /// Pushes a managed reference into the current handle scope and returns its handle index.
    #[inline]
    pub fn push(&self, reference: HeapRef) -> usize {
        let index = self.len.load(Ordering::Relaxed);
        let chunk_idx = index / HANDLE_CHUNK_SLOTS;
        let slot_idx = index % HANDLE_CHUNK_SLOTS;
        if let Some(chunk) = self.ensure_chunk(chunk_idx)
            && let Some(slot) = chunk.slots.get(slot_idx)
        {
            slot.store(reference.0, Ordering::Release);
            self.len.store(index + 1, Ordering::Release);
        }
        index
    }

    /// Reads the `HeapRef` stored at handle `index`.
    #[inline]
    #[must_use]
    pub fn get(&self, index: usize) -> HeapRef {
        let chunk_idx = index / HANDLE_CHUNK_SLOTS;
        let slot_idx = index % HANDLE_CHUNK_SLOTS;
        let ptr = self
            .chunks
            .get(chunk_idx)
            .map(|c| c.load(Ordering::Acquire))
            .filter(|p| !p.is_null())
            .and_then(|p| {
                // SAFETY: non-null published chunk lives until `HandleStorage::drop`.
                let chunk = unsafe { &*p };
                chunk.slots.get(slot_idx).map(|s| s.load(Ordering::Acquire))
            })
            .unwrap_or(std::ptr::null_mut());
        HeapRef(ptr)
    }

    /// Truncates active handles back to `saved_mark` when a [`HandleScope`] exits.
    #[inline]
    pub fn rewind(&self, saved_mark: usize) {
        let current = self.len.load(Ordering::Relaxed);
        if saved_mark < current {
            self.len.store(saved_mark, Ordering::Release);
        }
    }

    /// Visits every active non-null handle stored in `0..len` without taking any lock.
    pub fn visit_roots(&self, mut visitor: impl FnMut(*mut ObjectHeader)) {
        let count = self.len.load(Ordering::Acquire);
        let mut remaining = count;
        for chunk_ptr in &self.chunks {
            if remaining == 0 {
                break;
            }
            let ptr = chunk_ptr.load(Ordering::Acquire);
            if ptr.is_null() {
                break;
            }
            // SAFETY: non-null published chunk lives until `HandleStorage::drop`.
            let chunk = unsafe { &*ptr };
            let take = remaining.min(HANDLE_CHUNK_SLOTS);
            for slot in chunk.slots.iter().take(take) {
                let obj = slot.load(Ordering::Acquire);
                if !obj.is_null() {
                    visitor(obj);
                }
            }
            remaining -= take;
        }
    }
}

/// RAII scope guard that automatically rewinds a mutator's [`HandleStorage`] on drop.
#[derive(Debug)]
pub struct HandleScope<'a> {
    storage: &'a HandleStorage,
    saved_mark: usize,
}

impl<'a> HandleScope<'a> {
    /// Enters a new handle scope on `storage`.
    #[inline]
    pub fn enter(storage: &'a HandleStorage) -> Self {
        let saved_mark = storage.mark();
        Self {
            storage,
            saved_mark,
        }
    }

    /// Roots `reference` for the lifetime of this scope and returns a scoped [`ScopedHandle`].
    #[inline]
    pub fn root(&mut self, reference: HeapRef) -> ScopedHandle {
        let index = self.storage.push(reference);
        ScopedHandle {
            reference,
            _index: index,
        }
    }
}

impl Drop for HandleScope<'_> {
    #[inline]
    fn drop(&mut self) {
        self.storage.rewind(self.saved_mark);
    }
}

/// Lightweight handle rooted inside an active [`HandleScope`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ScopedHandle {
    reference: HeapRef,
    _index: usize,
}

impl ScopedHandle {
    /// Returns the underlying managed [`HeapRef`].
    #[inline]
    #[must_use]
    pub const fn as_ref(self) -> HeapRef {
        self.reference
    }
}

// ---------------------------------------------------------------------------
// 16-way sharded GlobalRoots (for Gc<T>, Java statics, class mirrors, etc.)
// ---------------------------------------------------------------------------

const GLOBAL_SHARDS: usize = 16;
const GLOBAL_SHARD_MASK: usize = GLOBAL_SHARDS - 1;
const GLOBAL_SHARD_SHIFT: u32 = 4;

/// A registered global root slot token (encodes `(slot_index << 4) | shard_index`, always nonzero
/// because slot 0 of shard 0 is reserved).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct GlobalRootSlot(pub(crate) usize);

impl GlobalRootSlot {
    /// Encodes a `(shard, index)` pair into a nonzero `usize` root ID.
    #[inline]
    const fn encode(shard: usize, index: usize) -> Self {
        // Add 1 to index so slot ID is always strictly positive (1..).
        Self(((index + 1) << GLOBAL_SHARD_SHIFT) | (shard & GLOBAL_SHARD_MASK))
    }

    #[inline]
    const fn decode(self) -> Option<(usize, usize)> {
        let shard = self.0 & GLOBAL_SHARD_MASK;
        let shifted = self.0 >> GLOBAL_SHARD_SHIFT;
        match shifted.checked_sub(1) {
            Some(index) => Some((shard, index)),
            None => None,
        }
    }

    /// Raw integer ID for compatibility with `add_root` / `remove_root_by_id`.
    #[inline]
    #[must_use]
    pub const fn as_usize(self) -> usize {
        self.0
    }

    /// Reconstructs from a raw integer ID.
    #[inline]
    #[must_use]
    pub const fn from_usize(raw: usize) -> Self {
        Self(raw)
    }
}

#[derive(Debug, Default)]
struct GlobalShard {
    /// Each slot holds either null (`std::ptr::null_mut()`) or a live `*mut ObjectHeader`.
    /// Stored as raw pointers (not `usize`) to preserve strict provenance under Miri!
    slots: Vec<*mut ObjectHeader>,
    free: Vec<usize>,
    active: usize,
    reuses: u64,
}

// SAFETY: pointers in `GlobalShard` belong to the collector heap and are synchronized by `Mutex`.
unsafe impl Send for GlobalShard {}
// SAFETY: guarded by `Mutex`.
unsafe impl Sync for GlobalShard {}

/// 16-way sharded global root registry backing owning `Gc<T>` handles, `GcRootGuard<T>`,
/// `add_root`/`remove_root_by_id`, Java static references, and persistent VM roots.
#[derive(Debug)]
pub struct GlobalRoots {
    shards: [Mutex<GlobalShard>; GLOBAL_SHARDS],
    total_active: AtomicUsize,
    total_registrations: AtomicU64,
}

impl Default for GlobalRoots {
    fn default() -> Self {
        Self::new()
    }
}

thread_local! {
    static SHARD_HINT: std::cell::Cell<usize> = const { std::cell::Cell::new(usize::MAX) };
}

static NEXT_THREAD_SHARD: AtomicUsize = AtomicUsize::new(0);

#[inline]
fn current_shard_index() -> usize {
    SHARD_HINT
        .try_with(|cell| {
            let mut idx = cell.get();
            if idx == usize::MAX {
                idx = NEXT_THREAD_SHARD.fetch_add(1, Ordering::Relaxed) & GLOBAL_SHARD_MASK;
                cell.set(idx);
            }
            idx
        })
        .unwrap_or(0)
}

impl GlobalRoots {
    /// Creates an empty 16-way sharded global root table.
    #[must_use]
    pub fn new() -> Self {
        Self {
            shards: std::array::from_fn(|_| Mutex::new(GlobalShard::default())),
            total_active: AtomicUsize::new(0),
            total_registrations: AtomicU64::new(0),
        }
    }

    /// Registers `header` as a global root and returns its [`GlobalRootSlot`].
    #[inline]
    pub fn insert(&self, header: *mut ObjectHeader) -> GlobalRootSlot {
        let shard_idx = current_shard_index();
        let Some(shard_lock) = self.shards.get(shard_idx) else {
            return GlobalRootSlot(0);
        };
        let mut shard = shard_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let index = if let Some(reused) = shard.free.pop() {
            if let Some(slot) = shard.slots.get_mut(reused) {
                *slot = header;
            }
            shard.reuses += 1;
            reused
        } else {
            let idx = shard.slots.len();
            shard.slots.push(header);
            idx
        };
        shard.active += 1;
        drop(shard);
        self.total_active.fetch_add(1, Ordering::Relaxed);
        self.total_registrations.fetch_add(1, Ordering::Relaxed);
        GlobalRootSlot::encode(shard_idx, index)
    }

    /// Removes a previously registered `slot` and returns the header it held (if any).
    #[inline]
    pub fn remove(&self, slot: GlobalRootSlot) -> Option<*mut ObjectHeader> {
        let (shard_idx, index) = slot.decode()?;
        let shard_lock = self.shards.get(shard_idx)?;
        let mut shard = shard_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = shard.slots.get_mut(index)?;
        let prev = *entry;
        if prev.is_null() {
            return None;
        }
        *entry = std::ptr::null_mut();
        shard.free.push(index);
        shard.active = shard.active.saturating_sub(1);
        drop(shard);
        self.total_active.fetch_sub(1, Ordering::Relaxed);
        Some(prev)
    }

    /// Removes one global root matching `header` (compatibility for `remove_root(&T)`).
    pub fn remove_by_header(&self, header: *mut ObjectHeader) -> bool {
        for shard_lock in &self.shards {
            let mut shard = shard_lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(index) = shard.slots.iter().position(|&ptr| ptr == header) {
                if let Some(slot) = shard.slots.get_mut(index) {
                    *slot = std::ptr::null_mut();
                }
                shard.free.push(index);
                shard.active = shard.active.saturating_sub(1);
                drop(shard);
                self.total_active.fetch_sub(1, Ordering::Relaxed);
                return true;
            }
        }
        false
    }

    /// Visits every currently registered global root across all 16 shards.
    ///
    /// Snapshots each shard briefly under its per-shard lock, releasing the lock before
    /// invoking `visitor` so mutators on other shards never contend.
    pub fn visit_all(&self, mut visitor: impl FnMut(*mut ObjectHeader)) {
        let mut batch = Vec::with_capacity(256);
        for shard_lock in &self.shards {
            {
                let shard = shard_lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if shard.active == 0 {
                    continue;
                }
                for &ptr in &shard.slots {
                    if !ptr.is_null() {
                        batch.push(ptr);
                    }
                }
            }
            for ptr in batch.drain(..) {
                visitor(ptr);
            }
        }
    }

    /// Current number of active global roots.
    #[inline]
    #[must_use]
    pub fn active_count(&self) -> usize {
        self.total_active.load(Ordering::Relaxed)
    }

    /// Cumulative root registrations since collector creation.
    #[inline]
    #[must_use]
    pub fn total_registrations(&self) -> u64 {
        self.total_registrations.load(Ordering::Relaxed)
    }

    /// Snapshots root occupancy statistics.
    #[must_use]
    pub fn statistics(&self) -> RootStatistics {
        let mut stats = RootStatistics::default();
        for shard_lock in &self.shards {
            let shard = shard_lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            stats.slot_roots += shard.active;
            stats.slot_capacity += shard.slots.capacity();
            stats.slot_reuses += shard.reuses;
            stats.page_bytes += shard.slots.capacity() * size_of::<*mut ObjectHeader>();
        }
        stats.pages = GLOBAL_SHARDS;
        stats.resident_pages = GLOBAL_SHARDS;
        stats.resident_page_bytes = stats.page_bytes;
        stats
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header() -> ObjectHeader {
        ObjectHeader {
            mark_word: AtomicU64::new(0),
            type_id: 1,
            aux: 0,
        }
    }

    #[test]
    fn local_scopes_visit_only_active_non_null_handles_across_chunks() {
        let mut first = header();
        let mut second = header();
        let outer = HeapRef::from_header(&raw mut first);
        let inner = HeapRef::from_header(&raw mut second);
        let storage = HandleStorage::default();
        let mut scope = HandleScope::enter(&storage);
        assert_eq!(scope.root(outer).as_ref(), outer);
        {
            let mut nested = HandleScope::enter(&storage);
            for _ in 1..HANDLE_CHUNK_SLOTS {
                nested.root(HeapRef::NULL);
            }
            nested.root(inner);
            assert_eq!(storage.get(0), outer);
            assert_eq!(storage.get(HANDLE_CHUNK_SLOTS), inner);
            assert!(storage.get(usize::MAX).is_null());
            let mut visited = Vec::new();
            storage.visit_roots(|ptr| visited.push(HeapRef::from_header(ptr)));
            assert_eq!(visited, [outer, inner]);
        }
        assert_eq!(storage.mark(), 1);
        let mut visited = Vec::new();
        storage.visit_roots(|ptr| visited.push(HeapRef::from_header(ptr)));
        assert_eq!(visited, [outer]);
        drop(scope);
        assert_eq!(storage.mark(), 0);
    }

    #[test]
    fn duplicate_global_roots_release_independently_and_reuse_the_slot() {
        let table = GlobalRoots::default();
        let mut first = header();
        let mut second = header();
        let first = &raw mut first;
        let second = &raw mut second;
        table.insert(first);
        let duplicate = table.insert(first);
        assert!(table.remove_by_header(first));
        assert_eq!(table.active_count(), 1);
        let reused = table.insert(second);
        assert_eq!(table.statistics().slot_reuses, 1);
        assert_eq!(table.total_registrations(), 3);
        assert_eq!(
            table.remove(GlobalRootSlot::from_usize(duplicate.as_usize())),
            Some(first)
        );
        assert!(!table.remove_by_header(first));
        let mut visited = Vec::new();
        table.visit_all(|ptr| visited.push(ptr));
        assert_eq!(visited, [second]);
        assert_eq!(table.remove(reused), Some(second));
        assert_eq!(table.remove(reused), None);
        assert_eq!(table.active_count(), 0);
    }
}
