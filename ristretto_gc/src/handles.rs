//! Root discovery structures for the garbage collector.
//!
//! Includes JIT linked [`ShadowFrame`]s, thread-local bump-allocated [`HandleStorage`] /
//! [`HandleScope`] for Rust/intrinsics, and 16-way sharded O(1) [`GlobalRoots`] for `Gc<T>`,
//! Java statics, and persistent handles.

use crate::header::{HeapRef, ObjectHeader};
use portable_atomic::AtomicU64;
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicPtr, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};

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
    slots: [AtomicPtr<ObjectHeader>; HANDLE_CHUNK_SLOTS],
}

impl HandleChunk {
    fn new_boxed() -> Box<Self> {
        Box::new(Self {
            slots: std::array::from_fn(|_| AtomicPtr::new(std::ptr::null_mut())),
        })
    }
}

/// Lock-free per-mutator bump-allocated handle storage (V8 `HandleScope` / `HotSpot` `HandleMark`).
///
/// Pushing a handle is an O(1) lock-free atomic store; exiting a scope resets `len` in O(1).
/// Safe to re-enter during `collect_full()` inside an active [`HandleScope`] with zero deadlock.
#[derive(Debug)]
pub struct HandleStorage {
    chunks: [AtomicPtr<HandleChunk>; MAX_HANDLE_CHUNKS],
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
            chunks: std::array::from_fn(|_| AtomicPtr::new(std::ptr::null_mut())),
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

#[cfg(not(miri))]
const GLOBAL_CHUNK_SLOTS: usize = 512;
#[cfg(not(miri))]
const GLOBAL_CHUNK_SHIFT: u32 = 9;
#[cfg(not(miri))]
const MAX_GLOBAL_CHUNKS: usize = 512;
#[cfg(miri)]
const GLOBAL_CHUNK_SLOTS: usize = 64;
#[cfg(miri)]
const GLOBAL_CHUNK_SHIFT: u32 = 6;
#[cfg(miri)]
const MAX_GLOBAL_CHUNKS: usize = 64;
const GLOBAL_CHUNK_MASK: usize = GLOBAL_CHUNK_SLOTS - 1;
const LOCAL_ROOT_CACHE_CAP: usize = 32;

struct GlobalChunk {
    dirty: AtomicBool,
    has_young: AtomicBool,
    slots: [AtomicPtr<ObjectHeader>; GLOBAL_CHUNK_SLOTS],
}

impl GlobalChunk {
    fn new_boxed() -> Box<Self> {
        Box::new(Self {
            dirty: AtomicBool::new(true),
            has_young: AtomicBool::new(true),
            slots: [const { AtomicPtr::new(std::ptr::null_mut()) }; GLOBAL_CHUNK_SLOTS],
        })
    }
}

#[derive(Debug, Default)]
struct GlobalShardFree {
    next_fresh: usize,
    free: Vec<usize>,
}

/// One shard of lock-free chunked atomic root slots with a cold mutex guarding only chunk
/// growth, global free-list overflow, and legacy `remove_by_header` scans.
#[repr(align(64))]
struct GlobalShard {
    chunks: [AtomicPtr<GlobalChunk>; MAX_GLOBAL_CHUNKS],
    allocated_chunks: AtomicUsize,
    free_list: Mutex<GlobalShardFree>,
}

// SAFETY: `GlobalChunk` allocations are owned by `GlobalShard` and freed in `Drop`; slot pointers
// belong to the collector heap and are accessed through `AtomicPtr`.
unsafe impl Send for GlobalShard {}
// SAFETY: all fields are atomic or guarded by `Mutex`.
unsafe impl Sync for GlobalShard {}

impl Drop for GlobalShard {
    fn drop(&mut self) {
        let allocated = *self.allocated_chunks.get_mut();
        for slot in self.chunks.iter_mut().take(allocated) {
            let ptr = *slot.get_mut();
            if !ptr.is_null() {
                // SAFETY: `ptr` was allocated via `Box::into_raw(GlobalChunk::new_boxed())`.
                unsafe {
                    drop(Box::from_raw(ptr));
                }
            }
        }
    }
}

impl std::fmt::Debug for GlobalShard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GlobalShard")
            .field(
                "allocated_chunks",
                &self.allocated_chunks.load(Ordering::Relaxed),
            )
            .finish_non_exhaustive()
    }
}

impl GlobalShard {
    fn new() -> Self {
        Self {
            chunks: [const { AtomicPtr::new(std::ptr::null_mut()) }; MAX_GLOBAL_CHUNKS],
            allocated_chunks: AtomicUsize::new(0),
            free_list: Mutex::new(GlobalShardFree::default()),
        }
    }

    #[inline]
    fn cell_and_dirty_for(&self, index: usize) -> Option<(&AtomicPtr<ObjectHeader>, &AtomicBool)> {
        let chunk_idx = index >> GLOBAL_CHUNK_SHIFT;
        let slot_idx = index & GLOBAL_CHUNK_MASK;
        let ptr = self.chunks.get(chunk_idx)?.load(Ordering::Acquire);
        if ptr.is_null() {
            return None;
        }
        // SAFETY: non-null published chunk stays live until `GlobalShard::drop`.
        let chunk = unsafe { &*ptr };
        Some((chunk.slots.get(slot_idx)?, &chunk.dirty))
    }

    fn ensure_chunk(&self, chunk_idx: usize) -> Option<&GlobalChunk> {
        let slot = self.chunks.get(chunk_idx)?;
        let mut ptr = slot.load(Ordering::Acquire);
        if ptr.is_null() {
            let fresh = Box::into_raw(GlobalChunk::new_boxed());
            match slot.compare_exchange(
                std::ptr::null_mut(),
                fresh,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    ptr = fresh;
                }
                Err(existing) => {
                    // SAFETY: `fresh` was never published.
                    unsafe {
                        drop(Box::from_raw(fresh));
                    }
                    ptr = existing;
                }
            }
        }
        // Always ensure `allocated_chunks > chunk_idx` before returning so a thread that observed
        // `ptr != null` before the winning thread ran `fetch_max` can never insert a root into a
        // chunk invisible to `snapshot_chunks_for_root_scan` / `visit_dirty_chunks` / `visit_all`.
        if self.allocated_chunks.load(Ordering::Acquire) <= chunk_idx {
            self.allocated_chunks
                .fetch_max(chunk_idx + 1, Ordering::Release);
        }
        // SAFETY: non-null published chunk stays live until `GlobalShard::drop`.
        Some(unsafe { &*ptr })
    }

    fn alloc_slot(
        &self,
    ) -> Option<(
        usize,
        *const AtomicPtr<ObjectHeader>,
        *const AtomicBool,
        bool,
    )> {
        let mut free_guard = self
            .free_list
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (index, reused) = if let Some(recycled) = free_guard.free.pop() {
            (recycled, true)
        } else {
            let fresh = free_guard.next_fresh;
            let chunk_idx = fresh >> GLOBAL_CHUNK_SHIFT;
            if chunk_idx >= MAX_GLOBAL_CHUNKS {
                return None;
            }
            free_guard.next_fresh = fresh + 1;
            (fresh, false)
        };
        drop(free_guard);
        let chunk_idx = index >> GLOBAL_CHUNK_SHIFT;
        let slot_idx = index & GLOBAL_CHUNK_MASK;
        let chunk = self.ensure_chunk(chunk_idx)?;
        let cell = chunk.slots.get(slot_idx)?;
        Some((
            index,
            std::ptr::from_ref(cell),
            std::ptr::from_ref(&chunk.dirty),
            reused,
        ))
    }

    fn push_free(&self, index: usize) {
        let mut free_guard = self
            .free_list
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        free_guard.free.push(index);
    }
}

/// Single-writer per-thread statistics block avoiding cross-thread atomic RMWs on `insert`/`remove`.
#[repr(align(64))]
#[derive(Debug, Default)]
struct ThreadCounterSlot {
    active: AtomicIsize,
    registrations: AtomicU64,
    reuses: AtomicU64,
}

impl ThreadCounterSlot {
    #[inline]
    fn record_insert(&self, reused: bool) {
        let active = self.active.load(Ordering::Relaxed);
        self.active.store(active + 1, Ordering::Relaxed);
        let regs = self.registrations.load(Ordering::Relaxed);
        self.registrations
            .store(regs.wrapping_add(1), Ordering::Relaxed);
        if reused {
            let r = self.reuses.load(Ordering::Relaxed);
            self.reuses.store(r.wrapping_add(1), Ordering::Relaxed);
        }
    }

    #[inline]
    fn record_remove(&self) {
        let active = self.active.load(Ordering::Relaxed);
        self.active.store(active - 1, Ordering::Relaxed);
    }
}

static NEXT_GLOBAL_ROOTS_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug)]
struct GlobalRootsInner {
    id: u64,
    shards: [GlobalShard; GLOBAL_SHARDS],
    thread_counters: Mutex<Vec<Arc<ThreadCounterSlot>>>,
    shared_active: AtomicIsize,
    shared_registrations: AtomicU64,
    shared_reuses: AtomicU64,
}

impl GlobalRootsInner {
    fn register_thread_counter(&self) -> Arc<ThreadCounterSlot> {
        let slot = Arc::new(ThreadCounterSlot::default());
        let mut list = self
            .thread_counters
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        list.push(Arc::clone(&slot));
        slot
    }

    fn retire_thread_counter(&self, slot: &Arc<ThreadCounterSlot>) {
        let mut list = self
            .thread_counters
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(pos) = list.iter().position(|entry| Arc::ptr_eq(entry, slot)) {
            list.swap_remove(pos);
        }
        drop(list);
        let active = slot.active.load(Ordering::Relaxed);
        if active != 0 {
            self.shared_active.fetch_add(active, Ordering::Relaxed);
        }
        let regs = slot.registrations.load(Ordering::Relaxed);
        if regs != 0 {
            self.shared_registrations.fetch_add(regs, Ordering::Relaxed);
        }
        let reuses = slot.reuses.load(Ordering::Relaxed);
        if reuses != 0 {
            self.shared_reuses.fetch_add(reuses, Ordering::Relaxed);
        }
    }
}

#[derive(Clone, Copy)]
struct CachedRootSlot {
    slot: GlobalRootSlot,
    cell: *const AtomicPtr<ObjectHeader>,
    dirty: *const AtomicBool,
}

struct ThreadRootCache {
    roots_id: u64,
    owner: Weak<GlobalRootsInner>,
    counters: Option<Arc<ThreadCounterSlot>>,
    slots: Vec<CachedRootSlot>,
}

impl ThreadRootCache {
    const fn empty() -> Self {
        Self {
            roots_id: 0,
            owner: Weak::new(),
            counters: None,
            slots: Vec::new(),
        }
    }

    fn flush_to_owner(&mut self) {
        if let Some(inner) = self.owner.upgrade() {
            for cached in self.slots.drain(..) {
                if let Some((shard_idx, index)) = cached.slot.decode()
                    && let Some(shard) = inner.shards.get(shard_idx)
                {
                    shard.push_free(index);
                }
            }
            if let Some(counters) = self.counters.take() {
                inner.retire_thread_counter(&counters);
            }
        } else {
            self.slots.clear();
            self.counters = None;
        }
        self.roots_id = 0;
        self.owner = Weak::new();
    }

    #[inline]
    fn ensure_bound(&mut self, inner: &Arc<GlobalRootsInner>) {
        if self.roots_id != inner.id {
            if self.roots_id != 0 {
                self.flush_to_owner();
            }
            self.roots_id = inner.id;
            self.owner = Arc::downgrade(inner);
            self.counters = Some(inner.register_thread_counter());
        }
    }
}

impl Drop for ThreadRootCache {
    fn drop(&mut self) {
        if self.roots_id != 0 {
            self.flush_to_owner();
        }
    }
}

/// 16-way sharded lock-free global root registry backing owning `Gc<T>` / `GcObject` handles,
/// `GcRootGuard<T>`, `add_root`/`remove_root_by_id`, Java static references, and persistent VM
/// roots.
#[derive(Debug)]
pub struct GlobalRoots {
    inner: Arc<GlobalRootsInner>,
}

impl Default for GlobalRoots {
    fn default() -> Self {
        Self::new()
    }
}

thread_local! {
    static SHARD_HINT: std::cell::Cell<usize> = const { std::cell::Cell::new(usize::MAX) };
    static THREAD_ROOT_CACHE: RefCell<ThreadRootCache> = const { RefCell::new(ThreadRootCache::empty()) };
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
        let id = NEXT_GLOBAL_ROOTS_ID.fetch_add(1, Ordering::Relaxed);
        Self {
            inner: Arc::new(GlobalRootsInner {
                id,
                shards: std::array::from_fn(|_| GlobalShard::new()),
                thread_counters: Mutex::new(Vec::new()),
                shared_active: AtomicIsize::new(0),
                shared_registrations: AtomicU64::new(0),
                shared_reuses: AtomicU64::new(0),
            }),
        }
    }

    /// Registers `header` as a global root and returns its [`GlobalRootSlot`].
    #[inline]
    pub fn insert(&self, header: *mut ObjectHeader) -> GlobalRootSlot {
        let cached = THREAD_ROOT_CACHE
            .try_with(|cell| {
                let Ok(mut cache) = cell.try_borrow_mut() else {
                    return None;
                };
                cache.ensure_bound(&self.inner);
                if let Some(entry) = cache.slots.pop() {
                    // SAFETY: `cache.roots_id == self.inner.id` guarantees `entry.cell` and
                    // `entry.dirty` belong to `self.inner`, which is borrowed live for `insert`.
                    unsafe {
                        (*entry.cell).store(header, Ordering::Release);
                        (*entry.dirty).store(true, Ordering::Release);
                    }
                    if let Some(counters) = cache.counters.as_ref() {
                        counters.record_insert(true);
                    }
                    return Some(Some(entry.slot));
                }
                let shard_idx = current_shard_index();
                let Some(shard) = self.inner.shards.get(shard_idx) else {
                    return Some(Some(GlobalRootSlot(0)));
                };
                let Some((index, slot_ptr, dirty_ptr, reused)) = shard.alloc_slot() else {
                    return Some(Some(GlobalRootSlot(0)));
                };
                // SAFETY: `slot_ptr` and `dirty_ptr` point into a published chunk owned by `self.inner`.
                unsafe {
                    (*slot_ptr).store(header, Ordering::Release);
                    (*dirty_ptr).store(true, Ordering::Release);
                }
                if let Some(counters) = cache.counters.as_ref() {
                    counters.record_insert(reused);
                }
                Some(Some(GlobalRootSlot::encode(shard_idx, index)))
            })
            .ok()
            .flatten()
            .flatten();
        if let Some(slot) = cached {
            return slot;
        }

        // Fallback during thread-local destruction or unexpected re-entrancy.
        let shard_idx = current_shard_index();
        let Some(shard) = self.inner.shards.get(shard_idx) else {
            return GlobalRootSlot(0);
        };
        let Some((index, slot_ptr, dirty_ptr, reused)) = shard.alloc_slot() else {
            return GlobalRootSlot(0);
        };
        // SAFETY: `slot_ptr` and `dirty_ptr` point into a chunk owned by `self.inner`.
        unsafe {
            (*slot_ptr).store(header, Ordering::Release);
            (*dirty_ptr).store(true, Ordering::Release);
        }
        self.inner.shared_active.fetch_add(1, Ordering::Relaxed);
        self.inner
            .shared_registrations
            .fetch_add(1, Ordering::Relaxed);
        if reused {
            self.inner.shared_reuses.fetch_add(1, Ordering::Relaxed);
        }
        GlobalRootSlot::encode(shard_idx, index)
    }

    #[inline]
    fn recycle_slot(
        &self,
        shard: &GlobalShard,
        index: usize,
        slot: GlobalRootSlot,
        cell_ptr: *const AtomicPtr<ObjectHeader>,
        dirty_ptr: *const AtomicBool,
    ) {
        let handled = THREAD_ROOT_CACHE
            .try_with(|tls| {
                let Ok(mut cache) = tls.try_borrow_mut() else {
                    return false;
                };
                if cache.roots_id != self.inner.id {
                    return false;
                }
                if let Some(counters) = cache.counters.as_ref() {
                    counters.record_remove();
                }
                if cache.slots.len() < LOCAL_ROOT_CACHE_CAP {
                    cache.slots.push(CachedRootSlot {
                        slot,
                        cell: cell_ptr,
                        dirty: dirty_ptr,
                    });
                } else {
                    shard.push_free(index);
                }
                true
            })
            .unwrap_or(false);
        if !handled {
            self.inner.shared_active.fetch_sub(1, Ordering::Relaxed);
            shard.push_free(index);
        }
    }

    /// Reads the header currently stored in `slot` without removing it.
    #[inline]
    #[must_use]
    pub fn peek(&self, slot: GlobalRootSlot) -> Option<*mut ObjectHeader> {
        let (shard_idx, index) = slot.decode()?;
        let shard = self.inner.shards.get(shard_idx)?;
        let (cell, _) = shard.cell_and_dirty_for(index)?;
        let current = cell.load(Ordering::Acquire);
        (!current.is_null()).then_some(current)
    }

    /// Removes a previously registered `slot` and returns the header it held (if any).
    #[inline]
    #[must_use]
    pub fn remove(&self, slot: GlobalRootSlot) -> Option<*mut ObjectHeader> {
        let (shard_idx, index) = slot.decode()?;
        let shard = self.inner.shards.get(shard_idx)?;
        let (cell, dirty) = shard.cell_and_dirty_for(index)?;
        let prev = cell.swap(std::ptr::null_mut(), Ordering::AcqRel);
        if prev.is_null() {
            return None;
        }
        self.recycle_slot(
            shard,
            index,
            slot,
            std::ptr::from_ref(cell),
            std::ptr::from_ref(dirty),
        );
        Some(prev)
    }

    /// Removes one global root matching `header` (compatibility for `remove_root(&T)`).
    pub fn remove_by_header(&self, header: *mut ObjectHeader) -> bool {
        if header.is_null() {
            return false;
        }
        for (shard_idx, shard) in self.inner.shards.iter().enumerate() {
            let chunk_count = shard.allocated_chunks.load(Ordering::Acquire);
            for (chunk_idx, chunk_slot) in shard.chunks.iter().take(chunk_count).enumerate() {
                let chunk_ptr = chunk_slot.load(Ordering::Acquire);
                if chunk_ptr.is_null() {
                    continue;
                }
                // SAFETY: non-null published chunk stays live until `GlobalShard::drop`.
                let chunk = unsafe { &*chunk_ptr };
                for (slot_idx, cell) in chunk.slots.iter().enumerate() {
                    if cell.load(Ordering::Acquire) == header
                        && cell
                            .compare_exchange(
                                header,
                                std::ptr::null_mut(),
                                Ordering::AcqRel,
                                Ordering::Acquire,
                            )
                            .is_ok()
                    {
                        let index = (chunk_idx << GLOBAL_CHUNK_SHIFT) | slot_idx;
                        let encoded = GlobalRootSlot::encode(shard_idx, index);
                        self.recycle_slot(
                            shard,
                            index,
                            encoded,
                            std::ptr::from_ref(cell),
                            std::ptr::from_ref(&chunk.dirty),
                        );
                        return true;
                    }
                }
            }
        }
        false
    }

    /// Snapshots allocated chunk indices that need scanning in this collection cycle and clears
    /// each chunk's `dirty` flag (called before the `RootScan` handshake so concurrent inserts
    /// racing the clear either precede the handshake or re-dirty the chunk for `Remark`).
    pub(crate) fn snapshot_chunks_for_root_scan(&self, full: bool) -> Vec<(u8, u16)> {
        let mut chunks = Vec::new();
        for (shard_idx, shard) in self.inner.shards.iter().enumerate() {
            let chunk_count = shard.allocated_chunks.load(Ordering::Acquire);
            for (chunk_idx, chunk_slot) in shard.chunks.iter().take(chunk_count).enumerate() {
                let chunk_ptr = chunk_slot.load(Ordering::Acquire);
                if chunk_ptr.is_null() {
                    continue;
                }
                // SAFETY: non-null published chunk stays live until `GlobalShard::drop`.
                let chunk = unsafe { &*chunk_ptr };
                let was_dirty = chunk.dirty.swap(false, Ordering::SeqCst);
                if full || was_dirty || chunk.has_young.load(Ordering::Acquire) {
                    chunks.push((
                        u8::try_from(shard_idx).unwrap_or(0),
                        u16::try_from(chunk_idx).unwrap_or(0),
                    ));
                }
            }
        }
        chunks
    }

    /// Refresh `has_young` even on full collections. The snapshot cleared `dirty`, and
    /// surviving roots may still be young when the next minor collection starts.
    pub(crate) fn visit_chunk(
        &self,
        shard_idx: usize,
        chunk_idx: usize,
        mut visitor: impl FnMut(*mut ObjectHeader),
    ) -> usize {
        let Some(shard) = self.inner.shards.get(shard_idx) else {
            return 0;
        };
        let Some(chunk_slot) = shard.chunks.get(chunk_idx) else {
            return 0;
        };
        let chunk_ptr = chunk_slot.load(Ordering::Acquire);
        if chunk_ptr.is_null() {
            return 0;
        }
        // SAFETY: non-null published chunk stays live until `GlobalShard::drop`.
        let chunk = unsafe { &*chunk_ptr };
        let mut saw_young = false;
        let mut visited = 0usize;
        for cell in &chunk.slots {
            let obj = cell.load(Ordering::Acquire);
            if !obj.is_null() {
                // SAFETY: `obj` points to a live header (Sweep cannot run before Remark).
                saw_young = saw_young || !unsafe { &*obj }.is_old();
                visitor(obj);
                visited += 1;
            }
        }
        chunk.has_young.store(saw_young, Ordering::Release);
        visited
    }

    /// Scans only chunks dirtied since `snapshot_chunks_for_root_scan` (plus any chunks allocated
    /// during `Marking`, which start `dirty = true`) for `execute_remark`.
    pub(crate) fn visit_dirty_chunks(&self, mut visitor: impl FnMut(*mut ObjectHeader)) {
        for shard in &self.inner.shards {
            let chunk_count = shard.allocated_chunks.load(Ordering::Acquire);
            for chunk_slot in shard.chunks.iter().take(chunk_count) {
                let chunk_ptr = chunk_slot.load(Ordering::Acquire);
                if chunk_ptr.is_null() {
                    continue;
                }
                // SAFETY: non-null published chunk stays live until `GlobalShard::drop`.
                let chunk = unsafe { &*chunk_ptr };
                if !chunk.dirty.load(Ordering::Acquire) {
                    continue;
                }
                let mut saw_young = false;
                for cell in &chunk.slots {
                    let obj = cell.load(Ordering::Acquire);
                    if !obj.is_null() {
                        // SAFETY: `obj` points to a live header (Sweep cannot run before Remark).
                        saw_young = saw_young || !unsafe { &*obj }.is_old();
                        visitor(obj);
                    }
                }
                if saw_young {
                    chunk.has_young.store(true, Ordering::Release);
                }
            }
        }
    }

    /// Visits every currently registered global root across all 16 shards without taking any lock.
    pub fn visit_all(&self, mut visitor: impl FnMut(*mut ObjectHeader)) {
        for shard in &self.inner.shards {
            let chunk_count = shard.allocated_chunks.load(Ordering::Acquire);
            for chunk_slot in shard.chunks.iter().take(chunk_count) {
                let chunk_ptr = chunk_slot.load(Ordering::Acquire);
                if chunk_ptr.is_null() {
                    continue;
                }
                // SAFETY: non-null published chunk stays live until `GlobalShard::drop`.
                let chunk = unsafe { &*chunk_ptr };
                for cell in &chunk.slots {
                    let obj = cell.load(Ordering::Acquire);
                    if !obj.is_null() {
                        visitor(obj);
                    }
                }
            }
        }
    }

    /// Current number of active global roots.
    #[inline]
    #[must_use]
    pub fn active_count(&self) -> usize {
        let mut sum = self.inner.shared_active.load(Ordering::Relaxed);
        let list = self
            .inner
            .thread_counters
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for slot in list.iter() {
            sum += slot.active.load(Ordering::Relaxed);
        }
        usize::try_from(sum).unwrap_or(0)
    }

    /// Cumulative root registrations since collector creation.
    #[inline]
    #[must_use]
    pub fn total_registrations(&self) -> u64 {
        let mut sum = self.inner.shared_registrations.load(Ordering::Relaxed);
        let list = self
            .inner
            .thread_counters
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for slot in list.iter() {
            sum = sum.wrapping_add(slot.registrations.load(Ordering::Relaxed));
        }
        sum
    }

    /// Snapshots root occupancy statistics.
    #[must_use]
    pub fn statistics(&self) -> RootStatistics {
        let mut stats = RootStatistics::default();
        for shard in &self.inner.shards {
            let cap = shard.allocated_chunks.load(Ordering::Acquire) * GLOBAL_CHUNK_SLOTS;
            stats.slot_capacity += cap;
            stats.page_bytes += cap * size_of::<AtomicPtr<ObjectHeader>>();
        }
        stats.slot_roots = self.active_count();
        let mut reuses = self.inner.shared_reuses.load(Ordering::Relaxed);
        let list = self
            .inner
            .thread_counters
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for slot in list.iter() {
            reuses = reuses.wrapping_add(slot.reuses.load(Ordering::Relaxed));
        }
        stats.slot_reuses = reuses;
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

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn global_roots_multithreaded_cache_flush_chunk_growth_and_rebind() {
        let table = Arc::new(GlobalRoots::default());
        let other = Arc::new(GlobalRoots::default());
        assert!(format!("{table:?}").contains("GlobalRoots"));

        // Exercise thread-local cache creation, multi-chunk growth, cross-thread removal,
        // and cache flush on thread exit + rebind to a second GlobalRoots instance.
        let total = GLOBAL_CHUNK_SLOTS + 32;
        let remove_count = LOCAL_ROOT_CACHE_CAP + 40;
        let reuse_count = LOCAL_ROOT_CACHE_CAP + 8;
        let t1 = Arc::clone(&table);
        let t2 = Arc::clone(&other);
        let handle = std::thread::spawn(move || {
            let mut hdrs: Vec<Box<ObjectHeader>> = std::iter::repeat_with(|| Box::new(header()))
                .take(total)
                .collect();
            let slots: Vec<GlobalRootSlot> = hdrs
                .iter_mut()
                .map(|h| t1.insert(std::ptr::from_mut(&mut **h)))
                .collect();
            assert_eq!(t1.active_count(), total);
            // Remove enough slots to fill the thread-local free list and trigger overflow flush.
            for slot in slots.iter().take(remove_count) {
                assert!(t1.remove(*slot).is_some());
            }
            // Re-insert from thread-local free list and global shard free list, then rebind TLS
            // cache to `other`.
            let reused: Vec<GlobalRootSlot> = hdrs
                .iter_mut()
                .take(reuse_count)
                .map(|h| t1.insert(std::ptr::from_mut(&mut **h)))
                .collect();
            if let Some(first) = hdrs.first_mut() {
                let other_slot = t2.insert(std::ptr::from_mut(&mut **first));
                assert!(t2.remove(other_slot).is_some());
            }
            for slot in slots.iter().skip(remove_count).chain(reused.iter()) {
                assert!(t1.remove(*slot).is_some());
            }
        });
        handle.join().expect("worker thread completed");

        assert_eq!(table.active_count(), 0);
        assert_eq!(other.active_count(), 0);
        let stats = table.statistics();
        assert!(stats.slot_capacity >= GLOBAL_CHUNK_SLOTS);
        assert!(stats.slot_reuses >= reuse_count as u64);
        assert!(table.total_registrations() >= (total + reuse_count) as u64);
    }

    #[test]
    fn global_roots_tls_fallback_dropped_owner_and_null_header_paths() {
        let mut empty_cache = ThreadRootCache::empty();
        assert_eq!(empty_cache.roots_id, 0);
        empty_cache.flush_to_owner();

        let table = GlobalRoots::default();
        assert!(!table.remove_by_header(std::ptr::null_mut()));

        // Force the TLS fallback paths in `insert` and `recycle_slot` by holding a mutable borrow
        // of `THREAD_ROOT_CACHE` across insert/remove/reuse operations.
        let mut h1 = header();
        let mut h2 = header();
        let p1 = &raw mut h1;
        let p2 = &raw mut h2;
        THREAD_ROOT_CACHE.with(|cell| {
            let _borrow = cell.borrow_mut();
            let s1 = table.insert(p1);
            assert_eq!(table.active_count(), 1);
            assert_eq!(table.remove(s1), Some(p1));
            assert_eq!(table.active_count(), 0);
            // Second insert reuses the freed shard slot via the fallback path (`reused == true`).
            let s2 = table.insert(p2);
            assert_eq!(table.active_count(), 1);
            assert!(table.statistics().slot_reuses >= 1);
            assert_eq!(table.remove(s2), Some(p2));
            assert_eq!(table.active_count(), 0);
        });

        // Populate TLS cache on a temporary GlobalRoots, drop the owner, then flush/rebind so
        // `flush_to_owner` exercises the dead-owner (`Weak::upgrade() == None`) cleanup path.
        {
            let ephemeral = GlobalRoots::default();
            let s = ephemeral.insert(p1);
            assert_eq!(ephemeral.remove(s), Some(p1));
        }
        let s3 = table.insert(p1);
        assert_eq!(table.remove(s3), Some(p1));
        assert_eq!(table.active_count(), 0);
    }

    #[test]
    fn global_roots_incremental_chunk_scan_dirty_and_young_skipping() {
        let table = GlobalRoots::default();
        let mut old_hdr = ObjectHeader {
            mark_word: AtomicU64::new(crate::header::OLD_BIT),
            type_id: 1,
            aux: 0,
        };
        let mut young_hdr = header();
        let old_ptr = &raw mut old_hdr;
        let young_ptr = &raw mut young_hdr;

        let old_slot = table.insert(old_ptr);
        assert_eq!(table.peek(old_slot), Some(old_ptr));

        // Initial Young snapshot includes the newly dirtied chunk; visiting
        // sees only old-gen objects and clears `has_young`.
        let first_chunks = table.snapshot_chunks_for_root_scan(false);
        assert_eq!(first_chunks.len(), 1);
        let mut visited = Vec::new();
        for (s, c) in first_chunks {
            table.visit_chunk(usize::from(s), usize::from(c), |p| visited.push(p));
        }
        assert_eq!(visited, [old_ptr]);

        // With no mutations since snapshot, Remark's `visit_dirty_chunks` scans zero roots,
        // and the next Young cycle skips the pure-old chunk completely in O(1).
        let mut dirty_visited = Vec::new();
        table.visit_dirty_chunks(|p| dirty_visited.push(p));
        assert_eq!(dirty_visited, [] as [*mut ObjectHeader; 0]);
        assert_eq!(
            table.snapshot_chunks_for_root_scan(false),
            [] as [(u8, u16); 0]
        );

        // Full GC still scans pure-old chunks.
        let full_chunks = table.snapshot_chunks_for_root_scan(true);
        assert_eq!(full_chunks.len(), 1);

        // Inserting a young root re-dirties its chunk so Remark catches it and sets `has_young`.
        let young_slot = table.insert(young_ptr);
        assert_eq!(table.peek(young_slot), Some(young_ptr));
        let mut remark_visited = Vec::new();
        table.visit_dirty_chunks(|p| remark_visited.push(p));
        assert!(remark_visited.contains(&young_ptr));

        // Subsequent Young snapshot includes the chunk because `has_young` is now true.
        let young_chunks = table.snapshot_chunks_for_root_scan(false);
        assert_ne!(young_chunks, [] as [(u8, u16); 0]);

        assert_eq!(table.remove(young_slot), Some(young_ptr));
        assert_eq!(table.peek(young_slot), None);
        assert_eq!(table.remove(old_slot), Some(old_ptr));
        assert_eq!(table.active_count(), 0);
    }

    #[test]
    fn global_roots_multi_chunk_growth_is_immediately_visible() {
        let table = GlobalRoots::default();
        let mut hdr = header();
        let ptr = &raw mut hdr;
        // Insert enough roots to cross at least 2 chunks in a shard.
        let mut slots = Vec::with_capacity(GLOBAL_CHUNK_SLOTS + 64);
        for _ in 0..(GLOBAL_CHUNK_SLOTS + 64) {
            slots.push(table.insert(ptr));
        }
        let chunks = table.snapshot_chunks_for_root_scan(true);
        let mut seen = 0usize;
        for (s, c) in chunks {
            table.visit_chunk(usize::from(s), usize::from(c), |p| {
                if p == ptr {
                    seen += 1;
                }
            });
        }
        assert_eq!(seen, slots.len());
        for s in slots {
            assert_eq!(table.remove(s), Some(ptr));
        }
        assert_eq!(table.active_count(), 0);
    }

    #[test]
    fn handles_shadow_frame_null_slots_and_invalid_chunk_bounds() {
        #[cfg(not(target_family = "wasm"))]
        struct SendHeader(*mut ObjectHeader);
        // SAFETY: `ptr` points to a live header owned by this test until after the thread joins.
        #[cfg(not(target_family = "wasm"))]
        unsafe impl Send for SendHeader {}

        // ShadowFrame with null and non-null slots.
        let mut hdr = header();
        let ptr = &raw mut hdr;
        let mut slots = [HeapRef::NULL, HeapRef(ptr)];
        let frame = ShadowFrame {
            prev: std::ptr::null(),
            count: slots.len(),
            slots: slots.as_mut_ptr(),
        };
        let mut visited = Vec::new();
        // SAFETY: `frame` and `slots` are valid stack allocations.
        unsafe {
            ShadowFrame::visit_chain(&raw const frame, |p| visited.push(p));
        }
        assert_eq!(visited, vec![ptr]);

        // GlobalRoots bounds and remove_by_header paths.
        let table = Arc::new(GlobalRoots::default());
        assert_eq!(table.peek(GlobalRootSlot(0)), None);
        assert_eq!(table.remove(GlobalRootSlot(0)), None);
        // Out-of-bounds shard and unallocated chunk return 0.
        let mut visit_count = 0usize;
        let mut count_fn = |_: *mut ObjectHeader| {
            visit_count += 1;
        };
        assert_eq!(table.visit_chunk(GLOBAL_SHARDS + 1, 0, &mut count_fn), 0);
        assert_eq!(
            table.visit_chunk(0, MAX_GLOBAL_CHUNKS + 1, &mut count_fn),
            0
        );
        assert_eq!(table.visit_chunk(0, 5, &mut count_fn), 0);

        let slot = table.insert(ptr);
        let (shard_idx, _) = slot.decode().expect("decoded slot");
        assert!(table.visit_chunk(shard_idx, 0, &mut count_fn) >= 1);
        assert!(visit_count >= 1);
        let mut dirty_seen = 0usize;
        table.visit_dirty_chunks(|_| dirty_seen += 1);
        assert!(dirty_seen >= 1);
        let mut all_seen = 0usize;
        table.visit_all(|_| all_seen += 1);
        assert!(all_seen >= 1);
        let chunks_young = table.snapshot_chunks_for_root_scan(false);
        assert_ne!(chunks_young.len(), 0);
        let chunks_full = table.snapshot_chunks_for_root_scan(true);
        assert_ne!(chunks_full.len(), 0);
        assert!(!table.remove_by_header(std::ptr::null_mut()));
        assert!(table.remove_by_header(ptr));
        assert!(!table.remove_by_header(ptr));
        assert_eq!(table.remove(slot), None);

        // Overflow `LOCAL_ROOT_CACHE_CAP` so `recycle_slot` pushes overflow slots back to shard free list.
        let overflow_slots: Vec<GlobalRootSlot> = std::iter::repeat_with(|| table.insert(ptr))
            .take(LOCAL_ROOT_CACHE_CAP + 8)
            .collect();
        for s in overflow_slots {
            assert_eq!(table.remove(s), Some(ptr));
        }

        // Rebind thread root cache to a second GlobalRoots (exercises `flush_to_owner` with live owner)
        // and drop the second table while bound on a worker thread (exercises `owner.upgrade() == None`).
        let table2 = Arc::new(GlobalRoots::new());
        let s_t2 = table2.insert(ptr);
        assert_eq!(table2.remove(s_t2), Some(ptr));

        // Spawn a short-lived thread inserting/removing roots so thread-exit drops LocalRootCache
        // and exercises `retire_thread_counter` & free slot return.
        #[cfg(not(target_family = "wasm"))]
        {
            let t_table = Arc::clone(&table);
            let send_ptr = SendHeader(ptr);
            std::thread::spawn(move || {
                let send_ptr = send_ptr;
                let p = send_ptr.0;
                let s1 = t_table.insert(p);
                assert_eq!(t_table.remove(s1), Some(p));
                let s2 = t_table.insert(p);
                assert_eq!(t_table.remove(s2), Some(p));
                // Also bind to a temporary table that is dropped before thread exit.
                let temp = GlobalRoots::new();
                let st = temp.insert(p);
                assert_eq!(temp.remove(st), Some(p));
                drop(temp);
            })
            .join()
            .expect("worker thread");
            assert!(table.statistics().slot_reuses >= 1);
        }

        // Exercise HandleStorage multi-chunk allocation, get(), & rewind() across chunk boundary.
        let storage = HandleStorage::new();
        let mark = storage.mark();
        for _ in 0..(HANDLE_CHUNK_SLOTS + 8) {
            storage.push(HeapRef(ptr));
        }
        assert_eq!(storage.get(HANDLE_CHUNK_SLOTS + 2), HeapRef(ptr));
        let mut h_count = 0usize;
        storage.visit_roots(|_| h_count += 1);
        assert_eq!(h_count, HANDLE_CHUNK_SLOTS + 8);
        storage.rewind(mark);
        storage.rewind(mark + 5);
        let mut h_after = 0usize;
        storage.visit_roots(|_| h_after += 1);
        assert_eq!(h_after, 0);
    }
}
