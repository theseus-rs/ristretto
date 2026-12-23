//! Configuration and statistics for garbage collection.

pub(crate) const AUTO_THREADS: usize = 0;
pub(crate) const DEFAULT_ALLOCATION_THRESHOLD_BYTES: usize = 8 * 1024 * 1024;
pub(crate) const DEFAULT_TARGET_GC_CPU_PERCENT: u8 = 8;
pub(crate) const DEFAULT_PROMOTION_AGE: usize = 2;
pub(crate) const DEFAULT_FULL_COLLECTION_INTERVAL: usize = 16;
#[cfg(not(target_family = "wasm"))]
const DEFAULT_INCREMENTAL_STEP_SIZE: usize = 1_000;
/// Smaller per-step mark work budget on single-threaded `wasm32` so individual cooperative GC
/// slices stay well below 0.25 ms and do not introduce interactive frame/timer jitter.
#[cfg(target_family = "wasm")]
const DEFAULT_INCREMENTAL_STEP_SIZE: usize = 160;

/// Configuration for the garbage collector.
#[derive(Debug, Clone)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "Configuration exposes independent boolean feature flags"
)]
pub struct Configuration {
    /// Cross-platform mutator stall telemetry recorder, preallocated before collector construction.
    #[cfg(all(feature = "pause-recorder", target_has_atomic = "64"))]
    pub pause_recorder: Option<std::sync::Arc<crate::pause_recorder::PauseRecorder>>,
    /// Enable detailed timing and diagnostic counters. Disabled to avoid diagnostic overhead.
    pub diagnostics: bool,
    /// Enable runtime heap-invariant verification at cycle boundaries (post-mark and post-sweep).
    /// Disabled by default for zero production overhead.
    pub verify_heap: bool,
    /// Opt in to sampled full-cycle headroom prediction.
    /// Ignored for an unbounded or zero-size managed heap.
    pub predictive_collection: bool,
    /// Number of native background tracing workers. Zero selects the default worker count.
    /// Wasm uses cooperative callers.
    pub threads: usize,
    /// Target allocation threshold before triggering collection (bytes).
    pub allocation_threshold: usize,
    /// Work units per incremental step, including reference slots, roots, and sweep entries.
    pub incremental_step_size: usize,
    /// Maximum live managed bytes. `usize::MAX` disables the limit.
    pub max_heap_bytes: usize,
    /// Initial heap size hint in bytes (`-Xms`). `0` disables the soft floor.
    pub initial_heap_bytes: usize,
    /// Optional soft heap ceiling below `max_heap_bytes` (ZGC `-XX:SoftMaxHeapSize` style).
    /// Adaptive pacing keeps heap occupancy below this target when possible without causing OOM.
    pub soft_max_heap_bytes: usize,
    /// Target percentage of CPU time budget for GC (`.NET DATAS` style, `1..=50`, default `8`).
    pub target_gc_cpu_percent: u8,
    /// Number of young collections an allocation survives before promotion.
    pub promotion_age: usize,
    /// Dynamically adjust effective promotion age (`1..=6`) from young survival and old-gen
    /// mortality feedback (G1/V8 adaptive tenuring). Enabled by default; disabled automatically
    /// when `ConfigurationBuilder::promotion_age` is explicitly set.
    pub adaptive_tenuring: bool,
    /// Run a full collection after this many young collections.
    pub full_collection_interval: usize,
}

impl Default for Configuration {
    /// Creates a default configuration for the garbage collector.
    /// This sets:
    /// - `threads` to `0` (automatic native worker count)
    /// - `allocation_threshold` to 8 MiB
    /// - `incremental_step_size` to 1,000 work units
    /// - `max_heap_bytes` to `usize::MAX` (unbounded)
    /// - `promotion_age` to 2 young cycles
    /// - `full_collection_interval` to 16 young cycles
    fn default() -> Self {
        Self {
            #[cfg(all(feature = "pause-recorder", target_has_atomic = "64"))]
            pause_recorder: None,
            diagnostics: false,
            verify_heap: false,
            predictive_collection: false,
            threads: AUTO_THREADS,
            allocation_threshold: DEFAULT_ALLOCATION_THRESHOLD_BYTES,
            incremental_step_size: DEFAULT_INCREMENTAL_STEP_SIZE,
            max_heap_bytes: usize::MAX,
            initial_heap_bytes: 0,
            soft_max_heap_bytes: usize::MAX,
            target_gc_cpu_percent: DEFAULT_TARGET_GC_CPU_PERCENT,
            promotion_age: DEFAULT_PROMOTION_AGE,
            adaptive_tenuring: true,
            full_collection_interval: DEFAULT_FULL_COLLECTION_INTERVAL,
        }
    }
}

impl Configuration {
    /// Creates a new `ConfigurationBuilder` with default values.
    #[must_use]
    pub fn builder() -> ConfigurationBuilder {
        ConfigurationBuilder::new()
    }
}

/// Builder for creating a `Configuration` with a fluent interface.
///
/// # Example
///
/// ```rust
/// use ristretto_gc::ConfigurationBuilder;
///
/// let config = ConfigurationBuilder::new()
///     .threads(4)
///     .allocation_threshold(16 * 1024 * 1024)
///     .max_heap_bytes(64 * 1024 * 1024)
///     .build();
/// ```
#[derive(Debug, Clone)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "ConfigurationBuilder mirrors Configuration's independent boolean flags"
)]
pub struct ConfigurationBuilder {
    diagnostics: bool,
    verify_heap: bool,
    predictive_collection: bool,
    threads: usize,
    allocation_threshold: usize,
    incremental_step_size: usize,
    max_heap_bytes: usize,
    initial_heap_bytes: usize,
    soft_max_heap_bytes: usize,
    target_gc_cpu_percent: u8,
    promotion_age: usize,
    adaptive_tenuring: bool,
    full_collection_interval: usize,
}

impl Default for ConfigurationBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl ConfigurationBuilder {
    /// Creates a new `ConfigurationBuilder` with default values.
    ///
    /// Default values:
    /// - `threads`: `0` (automatic native worker count)
    /// - `allocation_threshold`: 8 MiB
    /// - `incremental_step_size`: 1,000 work units
    /// - `max_heap_bytes`: `usize::MAX` (unbounded)
    /// - `promotion_age`: 2 young cycles
    /// - `full_collection_interval`: 16 young cycles
    #[must_use]
    pub fn new() -> Self {
        let defaults = Configuration::default();
        Self {
            diagnostics: defaults.diagnostics,
            verify_heap: defaults.verify_heap,
            predictive_collection: defaults.predictive_collection,
            threads: defaults.threads,
            allocation_threshold: defaults.allocation_threshold,
            incremental_step_size: defaults.incremental_step_size,
            max_heap_bytes: defaults.max_heap_bytes,
            initial_heap_bytes: defaults.initial_heap_bytes,
            soft_max_heap_bytes: defaults.soft_max_heap_bytes,
            target_gc_cpu_percent: defaults.target_gc_cpu_percent,
            promotion_age: defaults.promotion_age,
            adaptive_tenuring: defaults.adaptive_tenuring,
            full_collection_interval: defaults.full_collection_interval,
        }
    }

    /// Enables optional allocation-free timing and diagnostic counters.
    #[must_use]
    pub fn diagnostics(mut self, enabled: bool) -> Self {
        self.diagnostics = enabled;
        self
    }

    /// Enables opt-in runtime heap-invariant verification at GC cycle boundaries
    /// (bitmap containment, referential integrity, generational card invariants, and accounting).
    #[must_use]
    pub fn verify_heap(mut self, enabled: bool) -> Self {
        self.verify_heap = enabled;
        self
    }

    /// Enables sampled headroom prediction for full collections. The default is false.
    /// Finite heaps use allocation rate and observed reclamation latency; clock-free
    /// hosts use a deterministic occupancy policy. Allocation recovery remains enabled.
    #[must_use]
    pub fn predictive_collection(mut self, enabled: bool) -> Self {
        self.predictive_collection = enabled;
        self
    }

    /// Sets the number of native tracing workers (zero selects the default worker count).
    #[must_use]
    pub fn threads(mut self, threads: usize) -> Self {
        self.threads = threads;
        self
    }

    /// Sets the allocation threshold in bytes before triggering collection.
    #[must_use]
    pub fn allocation_threshold(mut self, threshold: usize) -> Self {
        self.allocation_threshold = threshold;
        self
    }

    /// Sets the maximum work units per incremental step.
    #[must_use]
    pub fn incremental_step_size(mut self, step_size: usize) -> Self {
        self.incremental_step_size = step_size;
        self
    }

    /// Sets the maximum number of live managed bytes.
    #[must_use]
    pub fn max_heap_bytes(mut self, bytes: usize) -> Self {
        self.max_heap_bytes = bytes;
        self
    }

    /// Sets the initial heap size hint in bytes (`-Xms`) used as a soft allocation threshold
    /// floor without eagerly pre-touching physical RSS pages.
    #[must_use]
    pub fn initial_heap_bytes(mut self, bytes: usize) -> Self {
        self.initial_heap_bytes = bytes;
        self
    }

    /// Sets an optional soft maximum heap target below `max_heap_bytes` (ZGC `-XX:SoftMaxHeapSize`).
    ///
    /// Adaptive pacing and DATAS heap sizing steer live occupancy and RSS below this target
    /// while still permitting spikes up to `max_heap_bytes` without throwing `OutOfMemory`.
    #[must_use]
    pub fn soft_max_heap_bytes(mut self, bytes: usize) -> Self {
        self.soft_max_heap_bytes = bytes;
        self
    }

    /// Sets the target GC CPU overhead percentage (`1..=50`, default `8`) used by DATAS
    /// adaptive heap headroom and worker sizing.
    #[must_use]
    pub fn target_gc_cpu_percent(mut self, percent: u8) -> Self {
        self.target_gc_cpu_percent = percent.clamp(1, 50);
        self
    }

    /// Sets the number of young collections before promotion (at least one) and pins tenuring
    /// to that fixed age (disabling `adaptive_tenuring` unless re-enabled explicitly).
    #[must_use]
    pub fn promotion_age(mut self, age: usize) -> Self {
        self.promotion_age = age.max(1);
        self.adaptive_tenuring = false;
        self
    }

    /// Enables or disables dynamic tenuring-age adaptation (`1..=6`) based on young survival
    /// and old-generation mortality feedback.
    #[must_use]
    pub fn adaptive_tenuring(mut self, enabled: bool) -> Self {
        self.adaptive_tenuring = enabled;
        self
    }

    /// Sets the interval between full collections (at least one).
    #[must_use]
    pub fn full_collection_interval(mut self, interval: usize) -> Self {
        self.full_collection_interval = interval.max(1);
        self
    }

    /// Builds the `Configuration` from this builder.
    #[must_use]
    pub fn build(self) -> Configuration {
        Configuration {
            #[cfg(all(feature = "pause-recorder", target_has_atomic = "64"))]
            pause_recorder: None,
            diagnostics: self.diagnostics,
            verify_heap: self.verify_heap,
            predictive_collection: self.predictive_collection,
            threads: self.threads,
            allocation_threshold: self.allocation_threshold,
            incremental_step_size: self.incremental_step_size,
            max_heap_bytes: self.max_heap_bytes,
            initial_heap_bytes: self.initial_heap_bytes,
            soft_max_heap_bytes: self.soft_max_heap_bytes,
            target_gc_cpu_percent: self.target_gc_cpu_percent,
            promotion_age: self.promotion_age,
            adaptive_tenuring: self.adaptive_tenuring,
            full_collection_interval: self.full_collection_interval,
        }
    }
}

/// Snapshot of a single completed garbage collection cycle for management/JMX reporting.
#[derive(Clone, Copy, Debug)]
pub struct GcRecord {
    /// 1-based monotonic GC cycle identifier.
    pub id: u64,
    /// `true` if this was a full collection, `false` for a young collection.
    pub is_full: bool,
    /// Monotonic timestamp when the collection started (unavailable on bare wasm).
    pub started_at: Option<std::time::Instant>,
    /// Monotonic timestamp when the collection ended (unavailable on bare wasm).
    pub ended_at: Option<std::time::Instant>,
    /// Live managed heap bytes immediately before collection.
    pub used_before: usize,
    /// Committed heap bytes immediately before collection.
    pub committed_before: usize,
    /// Live managed heap bytes immediately after collection.
    pub used_after: usize,
    /// Committed heap bytes immediately after collection.
    pub committed_after: usize,
    /// Configured maximum heap size (`usize::MAX` if unbounded).
    pub max_bytes: usize,
}

/// Statistics about garbage collection performance.
/// Worker counters are merged at step boundaries and before cycle completion.
/// Mark counts also include reference-free objects traced at allocation.
#[derive(Clone, Debug, Default)]
pub struct Statistics {
    pub collections_started: usize,
    pub collections_completed: usize,
    pub objects_marked: usize,
    pub objects_swept: usize,
    /// Published logical payload bytes allocated since the most recent cycle start.
    pub bytes_allocated: usize,
    /// Published logical payload bytes whose storage remains live.
    pub bytes_live: usize,
    /// Total managed/private reservation charge, including allocator wrapper storage.
    pub bytes_managed: usize,
    /// Cumulative logical payload bytes reclaimed by ordinary collection.
    pub bytes_freed: usize,
    /// Cumulative physical managed charge reclaimed by ordinary collection.
    pub managed_bytes_freed: usize,
    /// Legacy name: elapsed caller assistance time, including synchronous recovery.
    /// This is not a measurement of global application pauses.
    pub total_pause_time_us: u64,
    /// Time spent in background-worker collection steps.
    pub concurrent_time_us: u64,
    pub last_collection_start: Option<std::time::Instant>,
    pub last_collection_duration: Option<std::time::Duration>,
    pub total_collection_time: std::time::Duration,
    /// Ordinary physical allocation charge since the most recent cycle start.
    /// This is the local scheduling debt, distinct from logical `bytes_allocated`
    /// and from live managed/private reservations.
    pub allocation_debt: usize,
    /// Number of allocations still owned by the heap.
    pub live_objects: usize,
    /// Completed young collections.
    pub young_collections: usize,
    /// Completed full collections.
    pub full_collections: usize,
    /// Completed conservative old-only passes, excluding precise full collections.
    pub old_collections: usize,
    /// Number of objects promoted to the old generation.
    pub objects_promoted: usize,
    /// Conditional-reference slots examined, including each ordered processing phase.
    pub references_examined: usize,
    /// Number of incremental steps performed.
    pub collection_steps: usize,
    /// Longest measured collection step. Unavailable on hosts without a clock.
    pub max_step_duration: Option<std::time::Duration>,
    /// Configured maximum heap size in bytes (`usize::MAX` when unbounded).
    pub max_heap_bytes: usize,
    /// Currently committed arena heap bytes (clamped to at least `bytes_live`).
    pub committed_heap_bytes: usize,
    /// High-water mark of live managed heap bytes since VM start or last peak reset.
    pub peak_heap_bytes: usize,
    /// Cumulative bytes allocated across all threads over the collector lifetime.
    pub total_allocated_bytes: u64,
    /// Total number of completed thread-local safepoint handshakes.
    pub safepoint_count: u64,
    /// Cumulative time spent synchronizing mutators at safepoints (nanoseconds).
    pub safepoint_sync_time_ns: u64,
    /// Cumulative total time spent in safepoint handshakes (nanoseconds).
    pub total_safepoint_time_ns: u64,
    /// Timestamp when the most recent full collection finished (if any).
    pub last_full_collection_end: Option<std::time::Instant>,
    /// Summary record of the most recently completed GC cycle (if any).
    pub last_gc_info: Option<GcRecord>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_configuration() {
        let config = Configuration::default();
        assert_eq!(config.threads, 0);
        assert_eq!(config.allocation_threshold, 8 * 1024 * 1024);
        assert_eq!(config.incremental_step_size, DEFAULT_INCREMENTAL_STEP_SIZE);
        assert_eq!(config.max_heap_bytes, usize::MAX);
        assert_eq!(config.initial_heap_bytes, 0);
        assert_eq!(config.promotion_age, 2);
        assert_eq!(config.full_collection_interval, 16);
    }

    #[test]
    fn default_statistics() {
        let stats = Statistics::default();
        assert_eq!(stats.collections_started, 0);
        assert_eq!(stats.collections_completed, 0);
        assert_eq!(stats.objects_marked, 0);
        assert_eq!(stats.objects_swept, 0);
        assert_eq!(stats.bytes_allocated, 0);
        assert_eq!(stats.bytes_freed, 0);
        assert_eq!(stats.total_pause_time_us, 0);
        assert_eq!(stats.concurrent_time_us, 0);
        assert!(stats.last_collection_start.is_none());
        assert!(stats.last_collection_duration.is_none());
        assert_eq!(stats.total_collection_time, std::time::Duration::new(0, 0));
    }

    #[test]
    fn configuration_builder_defaults() {
        let config = ConfigurationBuilder::new().build();
        assert_eq!(config.threads, 0);
        assert_eq!(config.allocation_threshold, 8 * 1024 * 1024);
        assert_eq!(config.incremental_step_size, DEFAULT_INCREMENTAL_STEP_SIZE);
        assert_eq!(config.max_heap_bytes, usize::MAX);
    }

    #[test]
    fn configuration_builder_fluent_chain() {
        let config = ConfigurationBuilder::new()
            .threads(2)
            .allocation_threshold(4 * 1024 * 1024)
            .incremental_step_size(500)
            .max_heap_bytes(64 * 1024 * 1024)
            .initial_heap_bytes(16 * 1024 * 1024)
            .promotion_age(3)
            .full_collection_interval(8)
            .diagnostics(true)
            .predictive_collection(true)
            .build();

        assert_eq!(config.threads, 2);
        assert_eq!(config.allocation_threshold, 4 * 1024 * 1024);
        assert_eq!(config.incremental_step_size, 500);
        assert_eq!(config.max_heap_bytes, 64 * 1024 * 1024);
        assert_eq!(config.initial_heap_bytes, 16 * 1024 * 1024);
        assert_eq!(config.promotion_age, 3);
        assert_eq!(config.full_collection_interval, 8);
        assert!(config.diagnostics);
        assert!(config.predictive_collection);
    }

    #[test]
    fn configuration_builder_from_configuration() {
        let config = Configuration::builder().threads(1).build();
        assert_eq!(config.threads, 1);
    }

    #[test]
    fn configuration_builder_default_impl() {
        let builder = ConfigurationBuilder::default();
        let config = builder.build();
        assert_eq!(config.threads, 0);
        assert_eq!(config.allocation_threshold, 8 * 1024 * 1024);
    }
}
