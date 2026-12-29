//! Runtime telemetry counters for VM-wide and per-thread management metrics.

use portable_atomic::AtomicU64;
use ristretto_classloader::Value;
use ristretto_gc::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Instant;
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
use std::time::{SystemTime, UNIX_EPOCH};

/// Returns the current monotonic `Instant`, or `None` on bare `wasm32-unknown-unknown`.
#[must_use]
pub fn monotonic_now() -> Option<Instant> {
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    {
        None
    }
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    {
        Some(Instant::now())
    }
}

/// Returns current wall-clock milliseconds since UNIX epoch (or `0` on bare wasm).
#[must_use]
fn wall_epoch_ms() -> i64 {
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    {
        0
    }
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
    }
}

/// VM-wide performance, class loading, thread, compilation, and monitoring counters.
#[derive(Debug)]
pub struct VmMetrics {
    startup_epoch_ms: i64,
    started_at: Option<Instant>,
    /// Cumulative number of classes loaded since VM start.
    pub total_loaded_classes: AtomicU64,
    /// Cumulative number of classes unloaded since VM start.
    pub unloaded_classes: AtomicU64,
    /// Cumulative number of classes initialized (`<clinit>` completed).
    pub initialized_classes: AtomicU64,
    /// Estimated total bytes occupied by loaded class metadata.
    pub loaded_class_bytes: AtomicU64,
    /// Estimated total bytes reclaimed by unloaded class metadata.
    pub unloaded_class_bytes: AtomicU64,
    /// Estimated total bytes occupied by method bytecode/metadata.
    pub method_data_bytes: AtomicU64,
    /// Cumulative time spent loading classes in nanoseconds.
    pub class_load_time_ns: AtomicU64,
    /// Cumulative time spent verifying classes in nanoseconds.
    pub class_verify_time_ns: AtomicU64,
    /// Cumulative time spent running class initializers in nanoseconds.
    pub class_init_time_ns: AtomicU64,
    /// Whether `-verbose:class` / `ClassLoadingMXBean.setVerbose` is enabled.
    pub verbose_class: AtomicBool,
    /// Cumulative number of platform threads started (including primordial thread).
    pub total_started_threads: AtomicU64,
    /// Peak live platform thread count since start or last `resetPeakThreadCount`.
    pub peak_thread_count: AtomicUsize,
    /// Cumulative JIT compilation time in nanoseconds.
    pub total_compile_time_ns: AtomicU64,
    /// Cumulative successful JIT compilations.
    pub total_compiles: AtomicU64,
    /// Cumulative failed/bailed-out JIT compilations.
    pub total_bailouts: AtomicU64,
    /// Cumulative JIT-emitted native code bytes.
    pub compiled_code_bytes: AtomicU64,
    /// Whether `ThreadMXBean` contention time monitoring is enabled (default: `false`).
    pub thread_contention_monitoring_enabled: AtomicBool,
    /// Whether `ThreadMXBean` CPU time measurement is enabled (default: `true` on native).
    pub thread_cpu_time_enabled: AtomicBool,
    /// Whether `ThreadMXBean` allocated memory measurement is enabled (default: `true`).
    pub thread_allocated_memory_enabled: AtomicBool,
}

impl Default for VmMetrics {
    fn default() -> Self {
        Self::new()
    }
}

impl VmMetrics {
    /// Creates a new `VmMetrics` anchored at the current wall-clock and monotonic instant.
    #[must_use]
    pub fn new() -> Self {
        Self {
            startup_epoch_ms: wall_epoch_ms(),
            started_at: monotonic_now(),
            total_loaded_classes: AtomicU64::new(0),
            unloaded_classes: AtomicU64::new(0),
            initialized_classes: AtomicU64::new(0),
            loaded_class_bytes: AtomicU64::new(0),
            unloaded_class_bytes: AtomicU64::new(0),
            method_data_bytes: AtomicU64::new(0),
            class_load_time_ns: AtomicU64::new(0),
            class_verify_time_ns: AtomicU64::new(0),
            class_init_time_ns: AtomicU64::new(0),
            verbose_class: AtomicBool::new(false),
            total_started_threads: AtomicU64::new(1),
            peak_thread_count: AtomicUsize::new(1),
            total_compile_time_ns: AtomicU64::new(0),
            total_compiles: AtomicU64::new(0),
            total_bailouts: AtomicU64::new(0),
            compiled_code_bytes: AtomicU64::new(0),
            thread_contention_monitoring_enabled: AtomicBool::new(false),
            thread_cpu_time_enabled: AtomicBool::new(!cfg!(target_family = "wasm")),
            thread_allocated_memory_enabled: AtomicBool::new(true),
        }
    }

    /// Wall-clock VM startup timestamp in milliseconds since UNIX epoch.
    #[must_use]
    pub fn startup_ms(&self) -> i64 {
        self.startup_epoch_ms
    }

    /// Monotonic VM startup instant (unavailable on bare wasm).
    #[must_use]
    pub fn started_at(&self) -> Option<Instant> {
        self.started_at
    }

    /// Monotonic VM uptime in milliseconds.
    #[must_use]
    pub fn uptime_ms(&self) -> i64 {
        self.started_at.map_or(0, |s| {
            i64::try_from(s.elapsed().as_millis()).unwrap_or(i64::MAX)
        })
    }

    /// Monotonic VM uptime in nanoseconds.
    #[must_use]
    pub fn uptime_ns(&self) -> u64 {
        self.started_at.map_or(0, |s| {
            u64::try_from(s.elapsed().as_nanos()).unwrap_or(u64::MAX)
        })
    }

    /// Records a newly loaded class with estimated metadata and method bytes and load latency.
    pub fn record_class_loaded(&self, total_bytes: u64, method_bytes: u64, elapsed_ns: u64) {
        self.total_loaded_classes.fetch_add(1, Ordering::Relaxed);
        self.loaded_class_bytes
            .fetch_add(total_bytes, Ordering::Relaxed);
        self.method_data_bytes
            .fetch_add(method_bytes, Ordering::Relaxed);
        self.class_load_time_ns
            .fetch_add(elapsed_ns, Ordering::Relaxed);
    }

    /// Atomically reserves `total_bytes` of class metadata against `max_metaspace_bytes`
    /// (`None` for unlimited), recording the class load metrics on success and returning `false`
    /// without mutating counters if the reservation would exceed the limit.
    #[must_use]
    pub fn try_reserve_class_loaded(
        &self,
        total_bytes: u64,
        method_bytes: u64,
        elapsed_ns: u64,
        max_metaspace_bytes: Option<u64>,
    ) -> bool {
        let Some(limit) = max_metaspace_bytes else {
            self.record_class_loaded(total_bytes, method_bytes, elapsed_ns);
            return true;
        };
        let mut current = self.loaded_class_bytes.load(Ordering::Acquire);
        loop {
            let unloaded = self.unloaded_class_bytes.load(Ordering::Acquire);
            let active = current.saturating_sub(unloaded);
            let Some(active_next) = active.checked_add(total_bytes) else {
                return false;
            };
            if active_next > limit {
                return false;
            }
            let Some(next) = current.checked_add(total_bytes) else {
                return false;
            };
            match self.loaded_class_bytes.compare_exchange_weak(
                current,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(observed) => current = observed,
            }
        }
        self.total_loaded_classes.fetch_add(1, Ordering::Relaxed);
        self.method_data_bytes
            .fetch_add(method_bytes, Ordering::Relaxed);
        self.class_load_time_ns
            .fetch_add(elapsed_ns, Ordering::Relaxed);
        true
    }

    /// Records an unloaded class and credits its estimated metadata bytes back to metaspace.
    pub fn record_class_unloaded(&self, total_bytes: u64) {
        self.unloaded_classes.fetch_add(1, Ordering::Relaxed);
        self.unloaded_class_bytes
            .fetch_add(total_bytes, Ordering::Relaxed);
    }

    /// Records class bytecode verification duration.
    pub fn record_class_verified(&self, elapsed_ns: u64) {
        self.class_verify_time_ns
            .fetch_add(elapsed_ns, Ordering::Relaxed);
    }

    /// Records completion of class `<clinit>` initialization.
    pub fn record_class_initialized(&self, elapsed_ns: u64) {
        self.initialized_classes.fetch_add(1, Ordering::Relaxed);
        self.class_init_time_ns
            .fetch_add(elapsed_ns, Ordering::Relaxed);
    }

    /// Records a newly started platform thread and updates peak live thread count.
    pub fn record_thread_started(&self, live_count: usize) {
        self.total_started_threads.fetch_add(1, Ordering::Relaxed);
        self.peak_thread_count
            .fetch_max(live_count.max(1), Ordering::Relaxed);
    }

    /// Resets peak live thread count to `live_count`.
    pub fn reset_peak_thread_count(&self, live_count: usize) {
        self.peak_thread_count
            .store(live_count.max(1), Ordering::Relaxed);
    }

    /// Records a JIT compilation attempt.
    pub fn record_compile(&self, elapsed_ns: u64, code_bytes: u64, succeeded: bool) {
        self.total_compile_time_ns
            .fetch_add(elapsed_ns, Ordering::Relaxed);
        if succeeded {
            self.total_compiles.fetch_add(1, Ordering::Relaxed);
            self.compiled_code_bytes
                .fetch_add(code_bytes, Ordering::Relaxed);
        } else {
            self.total_bailouts.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Cumulative class loading time in milliseconds.
    #[must_use]
    pub fn class_load_time_ms(&self) -> i64 {
        i64::try_from(self.class_load_time_ns.load(Ordering::Relaxed) / 1_000_000)
            .unwrap_or(i64::MAX)
    }

    /// Cumulative class verification time in milliseconds.
    #[must_use]
    pub fn class_verify_time_ms(&self) -> i64 {
        i64::try_from(self.class_verify_time_ns.load(Ordering::Relaxed) / 1_000_000)
            .unwrap_or(i64::MAX)
    }

    /// Cumulative class initialization time in milliseconds.
    #[must_use]
    pub fn class_init_time_ms(&self) -> i64 {
        i64::try_from(self.class_init_time_ns.load(Ordering::Relaxed) / 1_000_000)
            .unwrap_or(i64::MAX)
    }

    /// Cumulative JIT compilation time in milliseconds.
    #[must_use]
    pub fn total_compile_time_ms(&self) -> i64 {
        i64::try_from(self.total_compile_time_ns.load(Ordering::Relaxed) / 1_000_000)
            .unwrap_or(i64::MAX)
    }
}

/// Information about a monitor a thread is currently blocked on or waiting in `Object.wait`.
#[derive(Clone, Debug)]
pub struct WaitingLockInfo {
    /// Monitor identifier in [`crate::monitor::MonitorRegistry`].
    pub monitor_id: i64,
    /// Java object associated with the monitor.
    pub lock_object: Value,
    /// `true` if blocked trying to enter the monitor, `false` if waiting in `Object.wait`.
    pub is_blocked: bool,
}

/// Per-thread contention, lock wait, and CPU telemetry counters.
#[derive(Debug, Default)]
pub struct ThreadMetrics {
    /// Number of times this thread blocked trying to enter a monitor.
    pub blocked_count: AtomicU64,
    /// Cumulative time spent blocked on monitors (nanoseconds) when monitoring enabled.
    pub blocked_time_ns: AtomicU64,
    /// Number of times this thread waited (`Object.wait`, `LockSupport.park`, `Thread.sleep`).
    pub waited_count: AtomicU64,
    /// Cumulative time spent waiting (nanoseconds) when monitoring enabled.
    pub waited_time_ns: AtomicU64,
    /// Monitor currently being waited on (either blocked on entry or in `Object.wait`).
    waiting_monitor: Mutex<Option<WaitingLockInfo>>,
    /// Accumulated total CPU time in nanoseconds for cross-thread queries.
    pub cpu_time_ns: AtomicU64,
    /// Accumulated user-mode CPU time in nanoseconds for cross-thread queries.
    pub user_cpu_time_ns: AtomicU64,
}

impl ThreadMetrics {
    /// Creates a zeroed `ThreadMetrics` instance.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records the monitor this thread is currently blocked on or waiting in.
    pub fn set_waiting_monitor(&self, monitor_id: i64, lock_object: Value, is_blocked: bool) {
        *self.waiting_monitor.lock() = Some(WaitingLockInfo {
            monitor_id,
            lock_object,
            is_blocked,
        });
    }

    /// Clears the monitor this thread was waiting on.
    pub fn clear_waiting_monitor(&self) {
        *self.waiting_monitor.lock() = None;
    }

    /// Returns a snapshot of the monitor this thread is currently waiting on, if any.
    #[must_use]
    pub fn waiting_monitor(&self) -> Option<WaitingLockInfo> {
        self.waiting_monitor.lock().clone()
    }

    /// Increments `blocked_count` and optionally adds `elapsed_ns` to `blocked_time_ns`.
    pub fn record_blocked(&self, elapsed_ns: u64, track_time: bool) {
        self.blocked_count.fetch_add(1, Ordering::Relaxed);
        if track_time {
            self.blocked_time_ns
                .fetch_add(elapsed_ns, Ordering::Relaxed);
        }
    }

    /// Increments `waited_count` and optionally adds `elapsed_ns` to `waited_time_ns`.
    pub fn record_waited(&self, elapsed_ns: u64, track_time: bool) {
        self.waited_count.fetch_add(1, Ordering::Relaxed);
        if track_time {
            self.waited_time_ns.fetch_add(elapsed_ns, Ordering::Relaxed);
        }
    }

    /// Resets accumulated contention times (`blocked_time_ns` and `waited_time_ns`) to zero.
    pub fn reset_contention_times(&self) {
        self.blocked_time_ns.store(0, Ordering::Relaxed);
        self.waited_time_ns.store(0, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_vm_metrics_counters_and_metaspace_reservation() {
        let metrics = VmMetrics::default();
        assert!(metrics.startup_ms() >= 0);
        assert!(metrics.started_at().is_some());
        assert!(metrics.uptime_ms() >= 0);
        let _ = metrics.uptime_ns();

        // Unlimited metaspace reservation.
        assert!(metrics.try_reserve_class_loaded(100, 40, 2_000_000, None));
        assert_eq!(metrics.total_loaded_classes.load(Ordering::Relaxed), 1);
        assert_eq!(metrics.loaded_class_bytes.load(Ordering::Relaxed), 100);
        assert_eq!(metrics.class_load_time_ms(), 2);

        // Bounded reservation: fits, exceeds, overflows, and reclaims after unload.
        assert!(metrics.try_reserve_class_loaded(50, 10, 1_000_000, Some(150)));
        assert!(!metrics.try_reserve_class_loaded(1, 0, 0, Some(150)));
        assert!(!metrics.try_reserve_class_loaded(u64::MAX, 0, 0, Some(u64::MAX)));

        metrics.record_class_unloaded(50);
        assert_eq!(metrics.unloaded_classes.load(Ordering::Relaxed), 1);
        assert!(metrics.try_reserve_class_loaded(50, 5, 0, Some(150)));

        // Force `current.checked_add(total_bytes)` overflow branch while active_next <= limit.
        metrics
            .loaded_class_bytes
            .store(u64::MAX - 5, Ordering::Release);
        metrics
            .unloaded_class_bytes
            .store(u64::MAX - 10, Ordering::Release);
        assert!(!metrics.try_reserve_class_loaded(10, 0, 0, Some(100)));

        metrics.record_class_verified(3_000_000);
        assert_eq!(metrics.class_verify_time_ms(), 3);
        metrics.record_class_initialized(4_000_000);
        assert_eq!(metrics.initialized_classes.load(Ordering::Relaxed), 1);
        assert_eq!(metrics.class_init_time_ms(), 4);

        metrics.record_thread_started(5);
        assert_eq!(metrics.peak_thread_count.load(Ordering::Relaxed), 5);
        metrics.reset_peak_thread_count(0);
        assert_eq!(metrics.peak_thread_count.load(Ordering::Relaxed), 1);

        metrics.record_compile(5_000_000, 1024, true);
        metrics.record_compile(2_000_000, 0, false);
        assert_eq!(metrics.total_compiles.load(Ordering::Relaxed), 1);
        assert_eq!(metrics.total_bailouts.load(Ordering::Relaxed), 1);
        assert_eq!(metrics.compiled_code_bytes.load(Ordering::Relaxed), 1024);
        assert_eq!(metrics.total_compile_time_ms(), 7);

        // Overflow guard on `loaded_class_bytes.checked_add(total_bytes)`.
        metrics.record_class_loaded(10, 0, 0);
        metrics.record_class_unloaded(10);
        assert!(!metrics.try_reserve_class_loaded(u64::MAX, 0, 0, Some(u64::MAX)));
    }

    #[test]
    fn test_thread_metrics_tracking_and_reset() {
        let tm = ThreadMetrics::new();
        assert!(tm.waiting_monitor().is_none());

        tm.set_waiting_monitor(7, Value::Object(None), true);
        let info = tm.waiting_monitor().expect("waiting monitor");
        assert_eq!(info.monitor_id, 7);
        assert!(info.is_blocked);
        tm.clear_waiting_monitor();
        assert!(tm.waiting_monitor().is_none());

        tm.record_blocked(100, false);
        assert_eq!(tm.blocked_count.load(Ordering::Relaxed), 1);
        assert_eq!(tm.blocked_time_ns.load(Ordering::Relaxed), 0);
        tm.record_blocked(250, true);
        assert_eq!(tm.blocked_count.load(Ordering::Relaxed), 2);
        assert_eq!(tm.blocked_time_ns.load(Ordering::Relaxed), 250);

        tm.record_waited(100, false);
        assert_eq!(tm.waited_count.load(Ordering::Relaxed), 1);
        assert_eq!(tm.waited_time_ns.load(Ordering::Relaxed), 0);
        tm.record_waited(400, true);
        assert_eq!(tm.waited_count.load(Ordering::Relaxed), 2);
        assert_eq!(tm.waited_time_ns.load(Ordering::Relaxed), 400);

        tm.reset_contention_times();
        assert_eq!(tm.blocked_time_ns.load(Ordering::Relaxed), 0);
        assert_eq!(tm.waited_time_ns.load(Ordering::Relaxed), 0);
    }
}
