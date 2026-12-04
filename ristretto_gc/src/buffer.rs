//! Compatibility [`HeapBuffer<T>`] backing Java arrays/fields during Milestone 1 until
//! Milestone 2 replaces `HeapBuffer` with flat inline Immix arrays and packed instance fields.

use crate::collector::{GarbageCollector, Trace, TraceProgress};
use crate::error::{Error, Result};
use crate::region::{RegionCounters, RegionHeap};
use std::fmt;
use std::future::Future;
use std::hash::{Hash, Hasher};
use std::ops::{Deref, DerefMut};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

const COMPACT_CHUNK_TARGET_BYTES: usize = 1024;
const ASYNC_INIT_BATCH_BYTES: usize = 64 * 1024;

#[derive(Default)]
struct YieldOnce(bool);

impl Future for YieldOnce {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.0 {
            Poll::Ready(())
        } else {
            self.0 = true;
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    }
}

struct CompactProgress {
    copied_chunks: usize,
    dirty_chunks: Vec<bool>,
}

struct RegionTracking {
    counters: Arc<RegionCounters>,
    occupied_bytes: usize,
    compact: Option<CompactProgress>,
}

/// Contiguous payload storage compatible with the M1 `ristretto_classloader` API.
pub struct HeapBuffer<T> {
    data: Vec<T>,
    region: Option<Box<RegionTracking>>,
}

impl<T: Clone> Clone for HeapBuffer<T> {
    fn clone(&self) -> Self {
        Self {
            data: self.data.clone(),
            region: None,
        }
    }
}

impl<T: PartialEq> PartialEq for HeapBuffer<T> {
    fn eq(&self, other: &Self) -> bool {
        self.data == other.data
    }
}

impl<T: Eq> Eq for HeapBuffer<T> {}

impl<T: Hash> Hash for HeapBuffer<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.data.hash(state);
    }
}

impl<T> Drop for HeapBuffer<T> {
    fn drop(&mut self) {
        if let Some(region) = self.region.as_mut() {
            let bytes = std::mem::take(&mut region.occupied_bytes);
            region.counters.sub_occupied(bytes);
        }
    }
}

impl<T> HeapBuffer<T> {
    #[inline]
    const fn chunk_elems() -> usize {
        let elem = size_of::<T>();
        let elem_size = if elem == 0 { 1 } else { elem };
        let count = COMPACT_CHUNK_TARGET_BYTES / elem_size;
        if count == 0 { 1 } else { count }
    }

    #[inline]
    const fn chunk_bytes() -> usize {
        let elem = size_of::<T>();
        let elem_size = if elem == 0 { 1 } else { elem };
        Self::chunk_elems() * elem_size
    }

    #[inline]
    fn dirty_chunk_range(&mut self, start_elem: usize, end_elem: usize) {
        let Some(region) = self.region.as_deref_mut() else {
            return;
        };
        let Some(compact) = region.compact.as_mut() else {
            return;
        };
        if start_elem >= end_elem || compact.copied_chunks == 0 {
            return;
        }
        let chunk_elems = Self::chunk_elems();
        let first_chunk = start_elem / chunk_elems;
        let last_chunk = ((end_elem - 1) / chunk_elems).min(compact.copied_chunks - 1);
        if first_chunk <= last_chunk {
            for chunk in first_chunk..=last_chunk {
                if let Some(flag) = compact.dirty_chunks.get_mut(chunk) {
                    *flag = true;
                }
            }
        }
    }

    /// Initializes a `HeapBuffer<T>` of `length` elements using `initialize`.
    ///
    /// # Errors
    /// Returns [`Error::OutOfMemory`] on capacity overflow or any initializer error.
    pub fn try_with_fn(
        heap: Option<&RegionHeap>,
        length: usize,
        mut initialize: impl FnMut(usize) -> Result<T>,
    ) -> Result<Self> {
        let bytes = length
            .checked_mul(size_of::<T>())
            .ok_or(Error::OutOfMemory)?;
        let mut data = Vec::new();
        data.try_reserve_exact(length)
            .map_err(|_| Error::OutOfMemory)?;
        let region = heap.map(|h| {
            let counters = h.counters();
            counters.add_occupied(bytes);
            Box::new(RegionTracking {
                counters,
                occupied_bytes: bytes,
                compact: None,
            })
        });
        let mut buffer = Self { data, region };
        for idx in 0..length {
            buffer.data.push(initialize(idx)?);
        }
        Ok(buffer)
    }

    /// Initializes storage after ensuring managed headroom in `collector`.
    ///
    /// # Errors
    /// Returns [`Error::OutOfMemory`] if `collector` cannot make room or allocation fails.
    pub fn try_with_fn_in(
        collector: &GarbageCollector,
        length: usize,
        initialize: impl FnMut(usize) -> Result<T>,
    ) -> Result<Self> {
        let bytes = length
            .checked_mul(size_of::<T>())
            .ok_or(Error::OutOfMemory)?;
        if !crate::cell::has_guards() {
            collector.make_room(bytes)?;
        }
        Self::try_with_fn(collector.region_heap().map(Arc::as_ref), length, initialize)
    }

    /// Asynchronously initializes storage after making room in `collector`, yielding
    /// between bounded batches so large array construction stays cooperative.
    ///
    /// # Errors
    /// Returns [`Error::OutOfMemory`] or an initializer error.
    pub async fn try_with_fn_in_async(
        collector: &GarbageCollector,
        length: usize,
        mut initialize: impl FnMut(usize) -> Result<T>,
    ) -> Result<Self> {
        let bytes = length
            .checked_mul(size_of::<T>())
            .ok_or(Error::OutOfMemory)?;
        if !crate::cell::has_guards() {
            collector.make_room_async(bytes).await?;
        }
        let mut data = Vec::new();
        data.try_reserve_exact(length)
            .map_err(|_| Error::OutOfMemory)?;
        let region = collector.region_heap().map(|h| {
            let counters = h.counters();
            counters.add_occupied(bytes);
            Box::new(RegionTracking {
                counters,
                occupied_bytes: bytes,
                compact: None,
            })
        });
        let mut buffer = Self { data, region };
        let elem_size = size_of::<T>().max(1);
        let batch_elems = (ASYNC_INIT_BATCH_BYTES / elem_size).max(1);
        let mut idx = 0;
        while idx < length {
            let batch_end = idx.saturating_add(batch_elems).min(length);
            while idx < batch_end {
                buffer.data.push(initialize(idx)?);
                idx += 1;
            }
            if idx < length {
                YieldOnce::default().await;
            }
        }
        Ok(buffer)
    }

    /// Compatibility no-op prepare hook.
    ///
    /// # Errors
    /// Never fails on the Immix non-moving collector.
    pub fn prepare(&mut self, _heap: &RegionHeap) -> Result<()> {
        Ok(())
    }

    /// Compatibility no-op incremental prepare hook.
    ///
    /// # Errors
    /// Never fails on the Immix non-moving collector.
    pub fn prepare_step(&mut self, _heap: &RegionHeap, _bytes: usize) -> Result<TraceProgress> {
        Ok(TraceProgress::Complete)
    }

    /// Incremental compaction compatibility hook tracking dirty payload chunks.
    #[must_use]
    pub fn compact_step(&mut self, heap: &RegionHeap, bytes: usize) -> TraceProgress {
        let chunk_elems = Self::chunk_elems();
        let chunk_bytes = Self::chunk_bytes();
        let total_chunks = self.data.len().div_ceil(chunk_elems);
        if total_chunks == 0 {
            return TraceProgress::Complete;
        }
        let region = self.region.get_or_insert_with(|| {
            Box::new(RegionTracking {
                counters: heap.counters(),
                occupied_bytes: 0,
                compact: None,
            })
        });
        let compact = region.compact.get_or_insert_with(|| CompactProgress {
            copied_chunks: 0,
            dirty_chunks: vec![false; total_chunks],
        });
        if compact.dirty_chunks.len() < total_chunks {
            compact.dirty_chunks.resize(total_chunks, false);
        }
        let mut budget_chunks = (bytes / chunk_bytes).max(1);
        for dirty in compact.dirty_chunks.iter_mut().take(compact.copied_chunks) {
            if budget_chunks == 0 {
                break;
            }
            if *dirty {
                *dirty = false;
                heap.counters().add_recopied(chunk_bytes as u64);
                budget_chunks -= 1;
            }
        }
        while budget_chunks > 0 && compact.copied_chunks < total_chunks {
            compact.copied_chunks += 1;
            budget_chunks -= 1;
        }
        let has_dirty = compact
            .dirty_chunks
            .iter()
            .take(compact.copied_chunks)
            .any(|&d| d);
        if compact.copied_chunks < total_chunks || has_dirty {
            TraceProgress::Continue(compact.copied_chunks * chunk_bytes)
        } else {
            region.compact = None;
            TraceProgress::Complete
        }
    }

    /// Returns a mutable reference to element `index`.
    #[inline]
    pub fn get_mut(&mut self, index: usize) -> Option<&mut T> {
        if index < self.data.len() {
            self.dirty_chunk_range(index, index + 1);
        }
        self.data.get_mut(index)
    }

    /// Returns a mutable slice for `range`.
    #[inline]
    pub fn get_range_mut(&mut self, range: std::ops::Range<usize>) -> Option<&mut [T]> {
        if range.start <= range.end && range.end <= self.data.len() {
            self.dirty_chunk_range(range.start, range.end);
        }
        self.data.get_mut(range)
    }

    /// Truncates the buffer to `length` elements.
    #[inline]
    pub fn truncate(&mut self, length: usize) {
        self.data.truncate(length);
    }

    /// Returns the buffer's element capacity.
    #[inline]
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.data.capacity()
    }

    /// Compatibility no-op relocation region query.
    #[must_use]
    pub fn relocation_region(&self, _heap: &RegionHeap) -> Option<u64> {
        None
    }

    /// Consumes this buffer and returns its backing `Vec<T>`.
    #[inline]
    #[must_use]
    pub fn into_vec(mut self) -> Vec<T> {
        if let Some(region) = self.region.take() {
            region.counters.sub_occupied(region.occupied_bytes);
        }
        std::mem::take(&mut self.data)
    }
}

impl<T> Default for HeapBuffer<T> {
    fn default() -> Self {
        Self {
            data: Vec::new(),
            region: None,
        }
    }
}

impl<T> From<Vec<T>> for HeapBuffer<T> {
    fn from(data: Vec<T>) -> Self {
        Self { data, region: None }
    }
}

impl<T> From<Box<[T]>> for HeapBuffer<T> {
    fn from(data: Box<[T]>) -> Self {
        Self {
            data: data.into_vec(),
            region: None,
        }
    }
}

impl<T> FromIterator<T> for HeapBuffer<T> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        Self {
            data: iter.into_iter().collect(),
            region: None,
        }
    }
}

impl<T: Clone> From<&[T]> for HeapBuffer<T> {
    fn from(slice: &[T]) -> Self {
        Self {
            data: slice.to_vec(),
            region: None,
        }
    }
}

impl<T> Deref for HeapBuffer<T> {
    type Target = [T];
    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.data
    }
}

impl<T> DerefMut for HeapBuffer<T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        let len = self.data.len();
        self.dirty_chunk_range(0, len);
        &mut self.data
    }
}

impl<T> AsRef<[T]> for HeapBuffer<T> {
    #[inline]
    fn as_ref(&self) -> &[T] {
        &self.data
    }
}

impl<T> AsMut<[T]> for HeapBuffer<T> {
    #[inline]
    fn as_mut(&mut self) -> &mut [T] {
        let len = self.data.len();
        self.dirty_chunk_range(0, len);
        &mut self.data
    }
}

impl<T> IntoIterator for HeapBuffer<T> {
    type Item = T;
    type IntoIter = std::vec::IntoIter<T>;
    fn into_iter(self) -> Self::IntoIter {
        self.into_vec().into_iter()
    }
}

impl<'a, T> IntoIterator for &'a HeapBuffer<T> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;
    fn into_iter(self) -> Self::IntoIter {
        self.data.iter()
    }
}

impl<'a, T> IntoIterator for &'a mut HeapBuffer<T> {
    type Item = &'a mut T;
    type IntoIter = std::slice::IterMut<'a, T>;
    fn into_iter(self) -> Self::IntoIter {
        self.data.iter_mut()
    }
}

impl<T: fmt::Debug> fmt::Debug for HeapBuffer<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.data.fmt(f)
    }
}

// SAFETY: forwards all tracing, ownership, and external-size accounting to backing elements.
unsafe impl<T: Trace> Trace for HeapBuffer<T> {
    fn may_contain_gc_references() -> bool {
        T::may_contain_gc_references()
    }

    fn trace_work(&self) -> usize {
        if !T::may_contain_gc_references() && !std::mem::needs_drop::<T>() {
            1
        } else {
            32
        }
    }

    fn has_bounded_cleanup() -> bool {
        T::has_bounded_drop()
    }

    fn has_bounded_drop() -> bool {
        false
    }

    fn clear_step(&mut self, _offset: usize, budget: usize) -> TraceProgress {
        if !std::mem::needs_drop::<T>() {
            self.data.clear();
            return TraceProgress::Complete;
        }
        self.data
            .truncate(self.data.len().saturating_sub(budget.max(1)));
        if self.data.is_empty() {
            TraceProgress::Complete
        } else {
            TraceProgress::Continue(0)
        }
    }

    fn external_size(&self) -> usize {
        self.data
            .capacity()
            .saturating_mul(size_of::<T>())
            .saturating_add(T::slice_external_size(&self.data))
    }

    fn trace(&self, collector: &GarbageCollector) {
        if T::may_contain_gc_references() {
            T::trace_slice(&self.data, collector);
        }
    }

    fn trace_step(
        &self,
        collector: &GarbageCollector,
        offset: usize,
        budget: usize,
    ) -> TraceProgress {
        if !T::may_contain_gc_references() {
            return TraceProgress::Complete;
        }
        let end = offset.saturating_add(budget.max(1)).min(self.data.len());
        if let Some(items) = self.data.get(offset..end) {
            T::trace_slice(items, collector);
        }
        if end == self.data.len() {
            TraceProgress::Complete
        } else {
            TraceProgress::Continue(end)
        }
    }

    fn root(&mut self) {
        for item in &mut self.data {
            item.root();
        }
    }

    unsafe fn unroot(&mut self, owner: crate::TraceOwner<'_>) {
        for item in &mut self.data {
            // SAFETY: elements belong to `owner`.
            unsafe {
                item.unroot(owner);
            }
        }
    }

    unsafe fn attach(&mut self, owner: crate::TraceOwner<'_>) {
        for item in &mut self.data {
            // SAFETY: elements belong to `owner`.
            unsafe {
                item.attach(owner);
            }
        }
    }
}
