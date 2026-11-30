//! Compatibility `region` module preserved for downstream M1 callers until Milestone 2
//! migrates Java arrays and instances directly onto the flat Immix [`crate::arena::Arena`].

use portable_atomic::AtomicU64;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Aggregate region statistics (compatibility facade).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RegionStatistics {
    /// Number of independently locked allocation registries.
    pub registry_shards: usize,
    pub regions: usize,
    pub committed_bytes: usize,
    pub occupied_bytes: usize,
    pub live_bytes: usize,
    pub free_bytes: usize,
    pub evacuating_regions: usize,
    pub bytes_copied: u64,
    /// Bytes copied from host storage during payload preparation.
    pub bytes_staged: u64,
    /// Relocation bytes copied again after mutation invalidated an earlier copy.
    pub bytes_recopied: u64,
    pub destination_failures: u64,
    pub relocations: u64,
    pub relocated_objects: u64,
    pub relocated_bytes: u64,
    pub regions_reclaimed: u64,
    pub regions_released: u64,
    /// Shared payload/descriptor backing, including in-progress reservations.
    pub shared_committed_bytes: usize,
    pub peak_shared_committed_bytes: usize,
    pub relocation_reserve_bytes: usize,
    pub relocation_reserve_used_bytes: usize,
    pub peak_relocation_reserve_used_bytes: usize,
    pub regions_selected: u64,
    pub selected_occupied_bytes: u64,
    pub selection_skips: u64,
    /// Retained cost-index vector storage, outside the arena backing cap.
    pub selection_capacity_bytes: usize,
    pub pinned_region_skips: u64,
    pub hot_region_skips: u64,
    /// Gross source backing freed; destination backing remains in committed bytes.
    pub evacuation_regions_released: u64,
    pub evacuation_bytes_released: u64,
}

#[derive(Debug, Default)]
pub(crate) struct RegionCounters {
    pub occupied_bytes: AtomicUsize,
    pub bytes_recopied: AtomicU64,
}

impl RegionCounters {
    pub(crate) fn add_occupied(&self, bytes: usize) {
        if bytes > 0 {
            self.occupied_bytes.fetch_add(bytes, Ordering::Relaxed);
        }
    }

    pub(crate) fn sub_occupied(&self, bytes: usize) {
        if bytes > 0 {
            let _ = self
                .occupied_bytes
                .try_update(Ordering::AcqRel, Ordering::Relaxed, |cur| {
                    Some(cur.saturating_sub(bytes))
                });
        }
    }

    pub(crate) fn add_recopied(&self, bytes: u64) {
        if bytes > 0 {
            self.bytes_recopied.fetch_add(bytes, Ordering::Relaxed);
        }
    }
}

/// Compatibility region-heap handle.
#[derive(Debug)]
pub struct RegionHeap {
    region_size: usize,
    limit: usize,
    reserve: usize,
    counters: Arc<RegionCounters>,
}

impl RegionHeap {
    /// Creates a compatibility `RegionHeap`.
    #[must_use]
    pub fn new(region_size: usize, limit: usize, reserve: usize) -> Arc<Self> {
        Arc::new(Self {
            region_size,
            limit,
            reserve,
            counters: Arc::new(RegionCounters::default()),
        })
    }

    pub(crate) fn counters(&self) -> Arc<RegionCounters> {
        self.counters.clone()
    }

    /// Trims unused regions (no-op on compatibility facade).
    #[must_use]
    pub fn trim(&self, _budget: usize) -> bool {
        let _ = (self.region_size, self.limit, self.reserve);
        true
    }

    /// Returns region statistics.
    #[must_use]
    pub fn statistics(&self) -> RegionStatistics {
        let occupied = self.counters.occupied_bytes.load(Ordering::Relaxed);
        RegionStatistics {
            occupied_bytes: occupied,
            live_bytes: occupied,
            bytes_recopied: self.counters.bytes_recopied.load(Ordering::Relaxed),
            ..RegionStatistics::default()
        }
    }
}
