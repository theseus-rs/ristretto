//! Adaptive GC pacing (ZGC/Go EWMA + variance + proportional mutator assist) and
//! .NET DATAS dynamic heap-target & worker-count sizing.
//!
//! Designed for zero contention on hot mutator paths:
//! - Hot TLAB allocation paths only read lock-free cached `AtomicUsize` thresholds published
//!   by [`PacingController`] on sample windows (~256 KiB–1 MiB) and cycle boundaries.
//! - On hosts with a monotonic clock, allocation rate (`alloc_rate_bps` + variance),
//!   Young/Full cycle durations (+ variance), and GC CPU overhead steer proactive triggers,
//!   smooth mutator assist, dynamic soft heap targets, RSS trimming, and active worker count.
//! - On clockless bare `wasm32`, deterministic allocation-per-step ratios and occupancy
//!   headroom provide smooth pacing without fabricating timing metrics.

use crate::arena::{BLOCK_SIZE, MARK_PAGE_SIZE};
use crate::collector::{CollectionKind, SchedulingStatistics};
use crate::config::{Configuration, DEFAULT_ALLOCATION_THRESHOLD_BYTES};
use std::time::Instant;

/// Maximum native background tracing workers supported by the work-stealing pool.
pub(crate) const MAX_WORKERS_CAP: usize = 8;

/// Sampling stride for allocation-rate EWMA updates (256 KiB).
pub(crate) const ALLOC_SAMPLE_STRIDE_BYTES: u64 = 256 * 1024;

/// Minimum soft heap target for unbounded DATAS heaps (8 MiB, matching legacy default floor).
const MIN_UNBOUNDED_SOFT_HEAP_BYTES: usize = DEFAULT_ALLOCATION_THRESHOLD_BYTES;

/// Minimum bounded soft heap target floor (256 KiB).
const MIN_BOUNDED_TRIGGER_BYTES: usize = 256 * 1024;

/// Default DATAS headroom multiplier (`1.0` == 2x live set, matching `GOGC=100`).
const DEFAULT_HEADROOM_MULTIPLIER: f64 = 1.0;
const MIN_HEADROOM_MULTIPLIER: f64 = 0.35;
const MAX_HEADROOM_MULTIPLIER: f64 = 4.0;

/// EWMA smoothing coefficients.
const ALPHA_ALLOC_RATE: f64 = 0.30;
const ALPHA_CYCLE_TIME: f64 = 0.25;
const ALPHA_SURVIVAL: f64 = 0.30;
const ALPHA_GC_CPU: f64 = 0.30;
const ALPHA_LIVE_DECAY: f64 = 0.20;

/// Live/marked bytes quantum per DATAS active worker (4 MiB).
const BYTES_PER_WORKER_QUANTUM: usize = 4 * 1024 * 1024;

/// Tight upper bound on mutator assist steps per TLAB refill to protect p99.99 tail latency.
const MAX_ASSIST_STEPS_PER_REFILL: usize = 4;

/// Bounds for dynamic tenuring age when `adaptive_tenuring` is enabled (G1/V8 style).
/// Never lowers below `2` automatically so newborn objects crossing a single young GC boundary
/// do not spill prematurely into the old generation.
const MIN_DYNAMIC_PROMOTION_AGE: usize = 2;
const MAX_DYNAMIC_PROMOTION_AGE: usize = 6;

/// Default initial Initiating Heap Occupancy Percent (IHOP) for old-generation collection.
const DEFAULT_IHOP_PERCENT: usize = 45;
const MIN_IHOP_PERCENT: usize = 30;
const MAX_IHOP_PERCENT: usize = 80;

/// Returns the automatic native maximum worker count (`clamp(available_parallelism / 2, 1, 8)`).
/// Returns `1` on Wasm and Miri (where no background threads are spawned).
#[must_use]
pub(crate) fn auto_max_worker_count() -> usize {
    #[cfg(all(not(target_family = "wasm"), not(miri)))]
    {
        let cpus = std::thread::available_parallelism().map_or(2, std::num::NonZeroUsize::get);
        (cpus / 2).clamp(1, MAX_WORKERS_CAP)
    }
    #[cfg(any(target_family = "wasm", miri))]
    {
        1
    }
}

/// Lock-free thresholds published by [`PacingController`] for hot TLAB allocation checks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PacingThresholds {
    /// Allocation-debt bytes since last cycle start before triggering Young GC.
    pub debt_trigger: usize,
    /// Live managed bytes threshold at which concurrent collection starts proactively.
    pub occupancy_trigger: usize,
    /// DATAS dynamic soft heap target bytes.
    pub soft_heap_target: usize,
}

/// Telemetry delivered at the end of each completed GC cycle to update pacing & DATAS sizing.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CycleCompletionInput {
    pub kind: CollectionKind,
    pub duration_ns: Option<u64>,
    pub now: Option<Instant>,
    pub used_before: usize,
    pub used_after: usize,
    pub committed_after: usize,
    pub old_gen_bytes: usize,
    pub promoted_bytes: usize,
    /// Fraction of old-generation bytes reclaimed during a Full GC (`0..=1_000_000`), if known.
    pub old_mortality_ppm: Option<u64>,
    pub pages_scanned: usize,
    pub assist_steps: u64,
    pub cycle_alloc_bytes: u64,
    pub cycle_steps: u64,
    pub active_workers: usize,
    pub max_auto_workers: usize,
    pub cumulative_allocated: u64,
}

/// Actions and updated thresholds emitted after a completed GC cycle.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CycleCompletionOutput {
    pub thresholds: PacingThresholds,
    pub should_trim_rss: bool,
    pub trim_keep_bytes: usize,
    pub active_worker_target: usize,
    /// Adaptive tenuring age (`1..=6`, or pinned `config.promotion_age` when non-adaptive).
    pub effective_promotion_age: usize,
    /// Adaptive G1-style Initiating Heap Occupancy threshold (bytes) for concurrent old/full GC.
    pub ihop_bytes: usize,
    /// `true` when post-Young old-gen occupancy reached adaptive `ihop_bytes`.
    pub should_trigger_old_gc: bool,
}

/// Computes `(value * percent) / 100` without intermediate overflow on 32-bit targets (such as
/// `wasm32`, where `256 MiB * 88` exceeds `u32::MAX`).
#[inline]
#[must_use]
pub(crate) const fn mul_percent(value: usize, percent: usize) -> usize {
    (value / 100)
        .saturating_mul(percent)
        .saturating_add(((value % 100).saturating_mul(percent)) / 100)
}

/// Adaptive ZGC/Go pacing and .NET DATAS dynamic heap & worker controller.
#[derive(Debug)]
pub(crate) struct PacingController {
    origin: Option<Instant>,
    last_sample_time_ns: u64,
    last_sample_alloc_bytes: u64,
    last_cycle_end_ns: u64,
    /// EWMA allocation rate (bytes/sec) and its variance.
    alloc_rate_bps: f64,
    alloc_rate_var: f64,
    /// EWMA Young and Full cycle durations (ns) and variances.
    young_cycle_ns: f64,
    young_cycle_var: f64,
    full_cycle_ns: f64,
    full_cycle_var: f64,
    /// Most recent / smoothed reclamation latency (ns) exposed via `SchedulingStatistics`.
    reclaim_latency_ns: u64,
    /// Clockless fallback: EWMA bytes allocated per incremental GC step.
    clockless_bytes_per_step: f64,
    /// EWMA survival ratio in parts-per-million (`0..=1_000_000`).
    survival_ppm: u64,
    /// EWMA GC CPU fraction (`0.0..=1.0`).
    gc_cpu_ratio: f64,
    /// Peak-decay EWMA live set bytes (expands immediately on growth, decays smoothly on shrink).
    smoothed_live_bytes: usize,
    /// DATAS headroom multiplier (`MIN_HEADROOM_MULTIPLIER..=MAX_HEADROOM_MULTIPLIER`).
    headroom_multiplier: f64,
    /// Current DATAS soft heap target (bytes).
    soft_heap_target: usize,
    /// Current dynamic worker target (`1..=max_workers`).
    active_worker_target: usize,
    /// Adaptive tenuring age (`1..=MAX_DYNAMIC_PROMOTION_AGE`).
    effective_promotion_age: usize,
    /// Consecutive young cycles with high survival (`> 70%`) for lowering tenuring age.
    high_survival_streak: u32,
    /// EWMA old-generation mortality observed on Full GCs (`0..=1_000_000`).
    old_mortality_ppm: u64,
    /// Completed Full GC cycles observed (for adaptive tenuring warmup).
    full_samples: u64,
    /// Surviving `GEN_OLD` occupancy recorded at the end of the most recent Full GC cycle,
    /// preventing back-to-back Full GC thrashing when a permanently-live old generation exceeds
    /// the static IHOP percentage.
    last_full_old_gen_bytes: usize,
    /// EWMA promotion rate into `GEN_OLD` (bytes/sec).
    promotion_rate_bps: f64,
    /// Adaptive G1-style IHOP threshold (bytes) for triggering old/full collection.
    ihop_bytes: usize,
    /// Most recently published lock-free thresholds.
    thresholds: PacingThresholds,
    /// Total completed cycle samples observed.
    samples: u64,
    /// Total proactive collection requests triggered by pacing.
    requests: u64,
}

impl PacingController {
    /// Creates a new [`PacingController`] initialized from `config`.
    #[must_use]
    pub(crate) fn new(config: &Configuration, max_auto_workers: usize) -> Self {
        let initial_workers = if config.threads == 0 {
            1
        } else {
            config.threads.min(MAX_WORKERS_CAP)
        };
        let initial_soft = Self::initial_soft_heap(config);
        let initial_ihop = Self::compute_ihop_bytes(config, initial_soft, 0.0, 0.0, 0.0);
        let mut controller = Self {
            origin: crate::diagnostics::now(),
            last_sample_time_ns: 0,
            last_sample_alloc_bytes: 0,
            last_cycle_end_ns: 0,
            alloc_rate_bps: 0.0,
            alloc_rate_var: 0.0,
            young_cycle_ns: 0.0,
            young_cycle_var: 0.0,
            full_cycle_ns: 0.0,
            full_cycle_var: 0.0,
            reclaim_latency_ns: 0,
            clockless_bytes_per_step: 0.0,
            survival_ppm: 0,
            gc_cpu_ratio: 0.0,
            smoothed_live_bytes: 0,
            headroom_multiplier: DEFAULT_HEADROOM_MULTIPLIER,
            soft_heap_target: initial_soft,
            active_worker_target: initial_workers.min(max_auto_workers.max(initial_workers)),
            effective_promotion_age: config.promotion_age.max(1),
            high_survival_streak: 0,
            old_mortality_ppm: 0,
            full_samples: 0,
            last_full_old_gen_bytes: 0,
            promotion_rate_bps: 0.0,
            ihop_bytes: initial_ihop,
            thresholds: PacingThresholds {
                debt_trigger: config.allocation_threshold,
                occupancy_trigger: usize::MAX,
                soft_heap_target: initial_soft,
            },
            samples: 0,
            requests: 0,
        };
        controller.thresholds = controller.recompute_thresholds(config, 0);
        controller
    }

    #[must_use]
    pub(crate) const fn initial_thresholds(&self) -> PacingThresholds {
        self.thresholds
    }

    #[must_use]
    pub(crate) const fn soft_heap_target(&self) -> usize {
        self.soft_heap_target
    }

    #[must_use]
    pub(crate) const fn active_worker_target(&self) -> usize {
        self.active_worker_target
    }

    #[must_use]
    pub(crate) const fn effective_promotion_age(&self) -> usize {
        self.effective_promotion_age
    }

    #[must_use]
    pub(crate) const fn ihop_bytes(&self) -> usize {
        self.ihop_bytes
    }

    pub(crate) const fn record_request(&mut self) {
        self.requests = self.requests.saturating_add(1);
    }

    /// Updates allocation-rate EWMA & variance on a sampling window and recomputes thresholds.
    pub(crate) fn sample_allocation(
        &mut self,
        config: &Configuration,
        cumulative_allocated: u64,
        live_bytes: usize,
        now: Option<Instant>,
    ) -> PacingThresholds {
        if let (Some(origin), Some(ts)) = (self.origin, now) {
            let now_ns =
                u64::try_from(ts.saturating_duration_since(origin).as_nanos()).unwrap_or(u64::MAX);
            let dt_ns = now_ns.saturating_sub(self.last_sample_time_ns);
            let dbytes = cumulative_allocated.saturating_sub(self.last_sample_alloc_bytes);
            if dt_ns >= 100_000 && dbytes > 0 {
                #[expect(
                    clippy::cast_precision_loss,
                    reason = "EWMA allocation-rate estimation uses f64 bytes/sec"
                )]
                let inst_rate = (dbytes as f64) * 1e9 / (dt_ns as f64);
                self.update_alloc_rate(inst_rate);
                self.last_sample_time_ns = now_ns;
                self.last_sample_alloc_bytes = cumulative_allocated;
            }
        }
        // Track rapid live-set expansion before the next Full GC completes so unbounded heaps
        // do not thrash at 8 MiB while building a large working set.
        if live_bytes > self.smoothed_live_bytes {
            self.smoothed_live_bytes = live_bytes;
            self.soft_heap_target = self.compute_soft_heap_target(config, live_bytes);
        }
        self.thresholds = self.recompute_thresholds(config, live_bytes);
        self.thresholds
    }

    /// Incorporates completed cycle telemetry into EWMA estimators, DATAS heap target,
    /// RSS trim decision, and dynamic worker count.
    #[expect(
        clippy::too_many_lines,
        reason = "updates all coupled EWMA, DATAS heap, RSS trim, and worker estimators atomically"
    )]
    pub(crate) fn on_cycle_complete(
        &mut self,
        config: &Configuration,
        input: CycleCompletionInput,
    ) -> CycleCompletionOutput {
        self.samples = self.samples.saturating_add(1);

        // 1. Update survival ratio EWMA (ppm).
        if input.used_before > 0 {
            let survived = input.used_after.min(input.used_before);
            let inst_ppm = u64::try_from(
                (survived as u128)
                    .saturating_mul(1_000_000)
                    .checked_div(input.used_before as u128)
                    .unwrap_or(0),
            )
            .unwrap_or(1_000_000);
            if self.samples == 1 {
                self.survival_ppm = inst_ppm;
            } else {
                #[expect(
                    clippy::cast_precision_loss,
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    reason = "survival_ppm is bounded in 0..=1_000_000"
                )]
                let next = (inst_ppm as f64)
                    .mul_add(
                        ALPHA_SURVIVAL,
                        (self.survival_ppm as f64) * (1.0 - ALPHA_SURVIVAL),
                    )
                    .clamp(0.0, 1_000_000.0) as u64;
                self.survival_ppm = next;
            }
        }

        // 2. Update clockless allocation-per-step estimator.
        if input.cycle_alloc_bytes > 0 {
            #[expect(
                clippy::cast_precision_loss,
                reason = "clockless pacing ratio uses f64 bytes/step"
            )]
            let inst_bps = (input.cycle_alloc_bytes as f64) / (input.cycle_steps.max(1) as f64);
            if self.clockless_bytes_per_step == 0.0 {
                self.clockless_bytes_per_step = inst_bps;
            } else {
                self.clockless_bytes_per_step = inst_bps.mul_add(
                    ALPHA_CYCLE_TIME,
                    self.clockless_bytes_per_step * (1.0 - ALPHA_CYCLE_TIME),
                );
            }
        }

        // 3. Update clock-based cycle duration, allocation rate, and GC CPU overhead.
        if let Some(ns) = input.duration_ns
            && ns > 0
        {
            #[expect(
                clippy::cast_precision_loss,
                reason = "EWMA cycle duration estimation uses f64 nanoseconds"
            )]
            let ns_f = ns as f64;
            match input.kind {
                CollectionKind::Young => {
                    Self::update_ewma_var(
                        &mut self.young_cycle_ns,
                        &mut self.young_cycle_var,
                        ns_f,
                        ALPHA_CYCLE_TIME,
                    );
                    if self.full_cycle_ns == 0.0 {
                        self.reclaim_latency_ns = ns;
                    }
                }
                CollectionKind::Full => {
                    Self::update_ewma_var(
                        &mut self.full_cycle_ns,
                        &mut self.full_cycle_var,
                        ns_f,
                        ALPHA_CYCLE_TIME,
                    );
                    #[expect(
                        clippy::cast_possible_truncation,
                        clippy::cast_sign_loss,
                        reason = "full_cycle_ns is positive and finite"
                    )]
                    let smoothed = self.full_cycle_ns.max(1.0) as u64;
                    self.reclaim_latency_ns = smoothed;
                }
            }

            if let (Some(origin), Some(ts)) = (self.origin, input.now) {
                let now_ns = u64::try_from(ts.saturating_duration_since(origin).as_nanos())
                    .unwrap_or(u64::MAX);
                // Refresh allocation rate at cycle end if enough time elapsed.
                let elapsed_ns = now_ns.saturating_sub(self.last_sample_time_ns);
                let delta_bytes = input
                    .cumulative_allocated
                    .saturating_sub(self.last_sample_alloc_bytes);
                if elapsed_ns >= 100_000 && delta_bytes > 0 {
                    #[expect(
                        clippy::cast_precision_loss,
                        reason = "EWMA allocation-rate estimation uses f64 bytes/sec"
                    )]
                    let inst_rate = (delta_bytes as f64) * 1e9 / (elapsed_ns as f64);
                    self.update_alloc_rate(inst_rate);
                    self.last_sample_time_ns = now_ns;
                    self.last_sample_alloc_bytes = input.cumulative_allocated;
                }

                // Estimate wall GC CPU fraction and promotion rate between cycle completions.
                let wall_interval = now_ns.saturating_sub(self.last_cycle_end_ns).max(ns).max(1);
                if input.kind == CollectionKind::Young && input.promoted_bytes > 0 {
                    #[expect(
                        clippy::cast_precision_loss,
                        reason = "EWMA promotion rate uses f64 bytes/sec"
                    )]
                    let inst_prom_rate =
                        (input.promoted_bytes as f64) * 1e9 / (wall_interval as f64);
                    if self.promotion_rate_bps == 0.0 {
                        self.promotion_rate_bps = inst_prom_rate;
                    } else {
                        self.promotion_rate_bps = inst_prom_rate.mul_add(
                            ALPHA_ALLOC_RATE,
                            self.promotion_rate_bps * (1.0 - ALPHA_ALLOC_RATE),
                        );
                    }
                }
                #[expect(clippy::cast_precision_loss, reason = "GC CPU ratio uses f64 fraction")]
                let inst_cpu = (ns_f / (wall_interval as f64)).clamp(0.0, 1.0);
                if self.last_cycle_end_ns == 0 {
                    self.gc_cpu_ratio = inst_cpu;
                } else {
                    self.gc_cpu_ratio =
                        inst_cpu.mul_add(ALPHA_GC_CPU, self.gc_cpu_ratio * (1.0 - ALPHA_GC_CPU));
                }
                self.last_cycle_end_ns = now_ns;
            }
        }

        // 4. DATAS headroom-multiplier feedback controller steering GC CPU toward target band.
        let target_cpu = f64::from(config.target_gc_cpu_percent.clamp(1, 50)) / 100.0;
        if input.assist_steps > 0 || self.gc_cpu_ratio > target_cpu * 1.50 {
            self.headroom_multiplier = (self.headroom_multiplier + 0.40)
                .clamp(MIN_HEADROOM_MULTIPLIER, MAX_HEADROOM_MULTIPLIER);
        } else if self.gc_cpu_ratio > target_cpu * 1.25 {
            self.headroom_multiplier = (self.headroom_multiplier + 0.15)
                .clamp(MIN_HEADROOM_MULTIPLIER, MAX_HEADROOM_MULTIPLIER);
        } else if self.gc_cpu_ratio < target_cpu * 0.50 && input.assist_steps == 0 {
            self.headroom_multiplier = (self.headroom_multiplier - 0.08)
                .clamp(MIN_HEADROOM_MULTIPLIER, MAX_HEADROOM_MULTIPLIER);
        }

        // 5. DATAS peak-decay live-set tracking: instant rise on growth, smooth decay on Full GC.
        if input.used_after >= self.smoothed_live_bytes {
            self.smoothed_live_bytes = input.used_after;
        } else if input.kind == CollectionKind::Full {
            #[expect(
                clippy::cast_precision_loss,
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "smoothed live set stays within 0..=usize::MAX"
            )]
            let decayed = (input.used_after as f64)
                .mul_add(
                    ALPHA_LIVE_DECAY,
                    (self.smoothed_live_bytes as f64) * (1.0 - ALPHA_LIVE_DECAY),
                )
                .max(input.used_after as f64) as usize;
            self.smoothed_live_bytes = decayed;
        }

        self.soft_heap_target = self.compute_soft_heap_target(config, input.used_after);
        self.thresholds = self.recompute_thresholds(config, input.used_after);

        // 6. DATAS RSS trim signal when live set shrinks well below committed blocks on Full GC.
        let trim_margin = 4 * BLOCK_SIZE;
        let should_trim_rss = input.kind == CollectionKind::Full
            && input.committed_after > self.soft_heap_target.saturating_add(trim_margin);
        let trim_keep_bytes = self
            .soft_heap_target
            .max(input.used_after.saturating_mul(2));

        // 7. DATAS dynamic worker target (only auto-scaled when `config.threads == 0`).
        let max_workers = input.max_auto_workers.max(1);
        if config.threads == 0 {
            let work_bytes = input
                .used_before
                .max(input.used_after)
                .max(input.pages_scanned.saturating_mul(MARK_PAGE_SIZE));
            let mut desired = work_bytes
                .div_ceil(BYTES_PER_WORKER_QUANTUM)
                .clamp(1, max_workers);
            if input.assist_steps > 0
                || (work_bytes >= BYTES_PER_WORKER_QUANTUM / 2
                    && self.gc_cpu_ratio > target_cpu * 1.25)
            {
                desired = desired.saturating_add(1).min(max_workers);
            }
            if desired < self.active_worker_target
                && work_bytes < BYTES_PER_WORKER_QUANTUM / 2
                && input.assist_steps == 0
            {
                self.active_worker_target = self.active_worker_target.saturating_sub(1).max(1);
            } else {
                self.active_worker_target = desired;
            }
        } else {
            self.active_worker_target = config.threads.clamp(1, MAX_WORKERS_CAP);
        }

        // 8. G1/V8 dynamic tenuring age & adaptive IHOP old-gen occupancy trigger (P2A).
        if input.kind == CollectionKind::Full {
            self.full_samples = self.full_samples.saturating_add(1);
            self.last_full_old_gen_bytes = input.old_gen_bytes;
            if let Some(mort_ppm) = input.old_mortality_ppm {
                if self.full_samples == 1 {
                    self.old_mortality_ppm = mort_ppm;
                } else {
                    #[expect(
                        clippy::cast_precision_loss,
                        clippy::cast_possible_truncation,
                        clippy::cast_sign_loss,
                        reason = "old_mortality_ppm is bounded in 0..=1_000_000"
                    )]
                    let next = (mort_ppm as f64)
                        .mul_add(
                            ALPHA_SURVIVAL,
                            (self.old_mortality_ppm as f64) * (1.0 - ALPHA_SURVIVAL),
                        )
                        .clamp(0.0, 1_000_000.0) as u64;
                    self.old_mortality_ppm = next;
                }
            }
            if config.adaptive_tenuring && self.full_samples >= 2 {
                // High old-gen death rate means medium-lived objects are prematurely promoted:
                // raise tenuring age to keep them in the young generation longer.
                if self.old_mortality_ppm > 350_000 {
                    self.effective_promotion_age = self
                        .effective_promotion_age
                        .saturating_add(1)
                        .min(MAX_DYNAMIC_PROMOTION_AGE);
                    self.high_survival_streak = 0;
                } else if self.old_mortality_ppm < 150_000 && self.high_survival_streak >= 3 {
                    self.effective_promotion_age = self
                        .effective_promotion_age
                        .saturating_sub(1)
                        .max(MIN_DYNAMIC_PROMOTION_AGE);
                    self.high_survival_streak = 0;
                }
            }
        } else if config.adaptive_tenuring {
            if self.survival_ppm >= 700_000 {
                self.high_survival_streak = self.high_survival_streak.saturating_add(1);
                if self.high_survival_streak >= 4 && self.old_mortality_ppm <= 150_000 {
                    self.effective_promotion_age = self
                        .effective_promotion_age
                        .saturating_sub(1)
                        .max(MIN_DYNAMIC_PROMOTION_AGE);
                    self.high_survival_streak = 0;
                }
            } else {
                self.high_survival_streak = 0;
            }
        }
        if !config.adaptive_tenuring {
            self.effective_promotion_age = config.promotion_age.max(1);
        }

        self.ihop_bytes = Self::compute_ihop_bytes(
            config,
            self.soft_heap_target,
            self.promotion_rate_bps,
            self.full_cycle_ns,
            self.full_cycle_var,
        );
        let old_gen_growth_floor = if self.full_samples == 0 {
            0
        } else {
            let min_growth = (self.last_full_old_gen_bytes / 8).max(BLOCK_SIZE * 16);
            self.last_full_old_gen_bytes.saturating_add(min_growth)
        };
        let should_trigger_old_gc = input.kind == CollectionKind::Young
            && config.allocation_threshold != usize::MAX
            && input.old_gen_bytes >= self.ihop_bytes.max(old_gen_growth_floor);

        CycleCompletionOutput {
            thresholds: self.thresholds,
            should_trim_rss,
            trim_keep_bytes,
            active_worker_target: self.active_worker_target,
            effective_promotion_age: self.effective_promotion_age,
            ihop_bytes: self.ihop_bytes,
            should_trigger_old_gc,
        }
    }

    fn compute_ihop_bytes(
        config: &Configuration,
        soft_heap_target: usize,
        promotion_rate_bps: f64,
        full_cycle_ns: f64,
        full_cycle_var: f64,
    ) -> usize {
        let cap = config.soft_max_heap_bytes.min(config.max_heap_bytes);
        let basis = if cap < usize::MAX {
            cap.min(soft_heap_target.max(mul_percent(cap, 60)))
        } else {
            soft_heap_target
        };
        let min_ihop = mul_percent(basis, MIN_IHOP_PERCENT).max(BLOCK_SIZE * 4);
        let max_ihop = mul_percent(basis, MAX_IHOP_PERCENT).max(min_ihop);
        let default_ihop = mul_percent(basis, DEFAULT_IHOP_PERCENT).clamp(min_ihop, max_ihop);

        if promotion_rate_bps <= 0.0 || full_cycle_ns <= 0.0 {
            return default_ihop;
        }
        let worst_old_secs = 2.0f64.mul_add(full_cycle_var.max(0.0).sqrt(), full_cycle_ns) / 1e9;
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss,
            reason = "clamped non-negative predicted promotion bytes during concurrent old mark"
        )]
        let predicted_promo =
            (promotion_rate_bps * worst_old_secs).clamp(0.0, (basis / 2) as f64) as usize;
        let reserve = (basis / 10).max(BLOCK_SIZE * 2);
        basis
            .saturating_sub(predicted_promo.saturating_add(reserve))
            .clamp(min_ihop, max_ihop)
    }

    /// Computes smooth Go-style proportional mutator assist steps for a single TLAB refill
    /// while a concurrent collection cycle is active (100% lock-free).
    #[inline]
    #[must_use]
    pub(crate) fn assist_steps_for_refill(
        config: &Configuration,
        live_bytes: usize,
        min_bytes: usize,
        occupancy_trigger: usize,
        soft_heap_target: usize,
        has_background_workers: bool,
    ) -> usize {
        let hard_limit = config.max_heap_bytes;
        let soft_limit = config.soft_max_heap_bytes.min(hard_limit);
        let effective_ceiling = if soft_limit < usize::MAX {
            soft_limit.max(live_bytes.min(hard_limit))
        } else if !has_background_workers {
            // Cooperative / Wasm mode with no background threads: gently assist past soft target.
            soft_heap_target
        } else {
            // Completely unbounded native heap with background workers: only assist if heap
            // races far past 2x soft target.
            soft_heap_target.saturating_mul(2)
        };
        if effective_ceiling == usize::MAX || effective_ceiling == 0 {
            return 0;
        }
        let trigger = occupancy_trigger.min(effective_ceiling);
        let projected = live_bytes.saturating_add(min_bytes);
        if projected <= trigger {
            return 0;
        }
        let zone = effective_ceiling.saturating_sub(trigger).max(1);
        let excess = projected.saturating_sub(trigger);
        // Integer pressure ratio scaled 0..=1000 (`1000 == at/past ceiling`).
        let pressure_milli = ((excess as u128)
            .saturating_mul(1000)
            .checked_div(zone as u128)
            .unwrap_or(1000))
        .min(1000) as usize;

        let base_steps = if pressure_milli < 500 {
            0
        } else if pressure_milli < 750 {
            1
        } else if pressure_milli < 900 {
            2
        } else if pressure_milli < 970 {
            3
        } else {
            MAX_ASSIST_STEPS_PER_REFILL
        };

        // Small hole refills (< 4 KiB) or cooperative single-threaded mutators (`!has_background_workers`)
        // perform at most 1 incremental step per refill until critically close to the hard ceiling,
        // keeping per-allocation pause latency well under a single display frame budget.
        if (!has_background_workers && pressure_milli < 970)
            || (min_bytes < 4096 && pressure_milli < 950)
        {
            base_steps.min(1)
        } else {
            base_steps
        }
    }

    /// Builds a snapshot of [`SchedulingStatistics`] for public inspection & diagnostics.
    #[must_use]
    pub(crate) fn scheduling_statistics(
        &self,
        config: &Configuration,
        live_bytes: usize,
        fragmented_free_bytes: usize,
    ) -> SchedulingStatistics {
        let limit = config.max_heap_bytes;
        let enabled = config.allocation_threshold != usize::MAX
            || (config.predictive_collection && limit > 0 && limit < usize::MAX);
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "alloc_rate_bps is strictly positive when converted"
        )]
        let allocation_bytes_per_second = (self.origin.is_some() && self.alloc_rate_bps > 0.0)
            .then_some(self.alloc_rate_bps as u64);
        let reclamation_latency_ns = (self.origin.is_some() && self.reclaim_latency_ns > 0)
            .then_some(self.reclaim_latency_ns);
        SchedulingStatistics {
            enabled,
            clock_available: self.origin.is_some(),
            samples: self.samples,
            requests: self.requests,
            allocation_bytes_per_second,
            reclamation_latency_ns,
            headroom_bytes: limit.saturating_sub(live_bytes),
            trigger_bytes: self.thresholds.debt_trigger,
            survival_ppm: self.survival_ppm,
            live_bytes,
            fragmented_free_bytes,
        }
    }

    fn initial_soft_heap(config: &Configuration) -> usize {
        let ceiling = config.soft_max_heap_bytes.min(config.max_heap_bytes);
        if ceiling == usize::MAX {
            let base = if config.allocation_threshold == usize::MAX {
                MIN_UNBOUNDED_SOFT_HEAP_BYTES
            } else {
                config
                    .allocation_threshold
                    .max(MIN_UNBOUNDED_SOFT_HEAP_BYTES)
            };
            base.max(config.initial_heap_bytes)
        } else {
            mul_percent(ceiling, 60)
                .max(config.initial_heap_bytes.min(ceiling))
                .max(MIN_BOUNDED_TRIGGER_BYTES.min(ceiling))
        }
    }

    fn compute_soft_heap_target(&self, config: &Configuration, live_bytes: usize) -> usize {
        let live_basis = self.smoothed_live_bytes.max(live_bytes);
        #[expect(
            clippy::cast_precision_loss,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "DATAS headroom multiplier is bounded in 0.35..=3.0"
        )]
        let desired = ((live_basis as f64) * (1.0 + self.headroom_multiplier))
            .min(usize::MAX as f64) as usize;

        let hard_limit = config.max_heap_bytes;
        let soft_cap = config.soft_max_heap_bytes.min(hard_limit);

        if hard_limit == usize::MAX && soft_cap == usize::MAX {
            let floor = if config.allocation_threshold == usize::MAX
                || config.allocation_threshold == DEFAULT_ALLOCATION_THRESHOLD_BYTES
            {
                MIN_UNBOUNDED_SOFT_HEAP_BYTES
            } else {
                config.allocation_threshold.max(BLOCK_SIZE * 4)
            }
            .max(config.initial_heap_bytes);
            desired.max(floor)
        } else {
            // Respect `soft_max_heap_bytes` as the target ceiling unless actual live bytes
            // already exceed it, in which case allow growth up to `hard_limit`.
            let effective_cap = if live_bytes > soft_cap && hard_limit > soft_cap {
                hard_limit
            } else {
                soft_cap
            };
            // When GC CPU overhead pushes `headroom_multiplier` above default (high temporary
            // allocation rate with a small live set, e.g. ForkJoin/stream workloads in `-Xmx1024m`),
            // expand the bounded young nursery floor smoothly from 25% up toward 65% of
            // `effective_cap` (like OpenJDK G1's `G1MaxNewSizePercent=60%`) so the collector uses
            // available heap headroom instead of thrashing Young GCs every ~130 MiB.
            let base_floor = effective_cap / 4;
            let adaptive_floor = if self.headroom_multiplier > DEFAULT_HEADROOM_MULTIPLIER {
                let frac = ((self.headroom_multiplier - DEFAULT_HEADROOM_MULTIPLIER)
                    / (MAX_HEADROOM_MULTIPLIER - DEFAULT_HEADROOM_MULTIPLIER))
                    .clamp(0.0, 1.0);
                let high_floor = mul_percent(effective_cap, 65);
                #[expect(
                    clippy::cast_precision_loss,
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    reason = "interpolates bounded floor between 25% and 65% of effective_cap"
                )]
                let extra = ((high_floor.saturating_sub(base_floor) as f64) * frac) as usize;
                base_floor.saturating_add(extra)
            } else {
                base_floor
            };
            let min_target = adaptive_floor
                .max(config.initial_heap_bytes.min(effective_cap))
                .max(MIN_BOUNDED_TRIGGER_BYTES)
                .min(effective_cap);
            desired.clamp(min_target, effective_cap)
        }
    }

    fn recompute_thresholds(&self, config: &Configuration, live_bytes: usize) -> PacingThresholds {
        if config.allocation_threshold == usize::MAX {
            return PacingThresholds {
                debt_trigger: usize::MAX,
                occupancy_trigger: usize::MAX,
                soft_heap_target: self.soft_heap_target,
            };
        }

        let target = self.soft_heap_target;
        let is_default_threshold =
            config.allocation_threshold == DEFAULT_ALLOCATION_THRESHOLD_BYTES;
        let hard_limit = config.max_heap_bytes;
        let soft_cap = config.soft_max_heap_bytes.min(hard_limit);

        // Compute predicted allocation during a concurrent cycle (+ 2 sigma safety band).
        let safety_reserve = (target / 10).max(MIN_BOUNDED_TRIGGER_BYTES.min(target / 4));
        let predicted_alloc = if self.origin.is_some() && self.alloc_rate_bps > 0.0 {
            let (mean_ns, var_ns) = if self.full_cycle_ns > 0.0 {
                (self.full_cycle_ns, self.full_cycle_var)
            } else {
                (self.young_cycle_ns, self.young_cycle_var)
            };
            if mean_ns > 0.0 {
                let worst_secs = 2.0f64.mul_add(var_ns.max(0.0).sqrt(), mean_ns) / 1e9;
                #[expect(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    clippy::cast_precision_loss,
                    reason = "clamped non-negative predicted allocation bytes"
                )]
                let bytes =
                    (self.alloc_rate_bps * worst_secs).clamp(0.0, (target / 2) as f64) as usize;
                bytes
            } else {
                target / 6
            }
        } else if self.clockless_bytes_per_step > 0.0 {
            let est_steps = (live_bytes / (config.incremental_step_size.max(1) * 64)).max(4);
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                clippy::cast_precision_loss,
                reason = "clamped clockless predicted allocation bytes"
            )]
            let bytes = (self.clockless_bytes_per_step * (est_steps as f64))
                .clamp(0.0, (target / 2) as f64) as usize;
            bytes
        } else {
            // Cold start before first cycle sample: reserve ~25% headroom below target.
            target / 4
        };

        let proactive_headroom = predicted_alloc
            .saturating_add(safety_reserve)
            .min(mul_percent(target, 55));
        // Never set `occupancy_trigger` below current `live_bytes` (plus minimum post-GC headroom),
        // or a steady-state live set will re-trigger proactive collection on every single TLAB refill.
        let min_post_gc_headroom = (target / 8).max(MIN_BOUNDED_TRIGGER_BYTES);
        let floor_above_live = live_bytes.saturating_add(min_post_gc_headroom);
        let mut occupancy_trigger = target
            .saturating_sub(proactive_headroom)
            .max(target / 3)
            .max(floor_above_live);
        if soft_cap < usize::MAX {
            // In bounded high-throughput heaps, allow young allocations to fill at least half
            // of the current soft target headroom before triggering a new young cycle, while
            // never delaying proactive trigger past 88% of the effective cap.
            let half_headroom_floor =
                live_bytes.saturating_add(target.saturating_sub(live_bytes) / 2);
            occupancy_trigger = occupancy_trigger
                .max(half_headroom_floor)
                .min(mul_percent(soft_cap, 88));
        }

        // Adaptive young debt trigger scales with DATAS headroom (`target - live`) so large
        // unbounded heaps don't thrash every 8 MiB, while explicit non-default thresholds remain honored.
        let headroom = target.saturating_sub(live_bytes);
        let adaptive_debt = if soft_cap < usize::MAX {
            headroom.max(target / 4).clamp(
                MIN_BOUNDED_TRIGGER_BYTES.min(soft_cap),
                (soft_cap / 2).max(MIN_BOUNDED_TRIGGER_BYTES),
            )
        } else {
            headroom.max(target / 3).max(MIN_UNBOUNDED_SOFT_HEAP_BYTES)
        };

        let debt_trigger = if is_default_threshold {
            adaptive_debt
        } else if soft_cap < usize::MAX {
            config
                .allocation_threshold
                .min((soft_cap / 2).max(MIN_BOUNDED_TRIGGER_BYTES.min(soft_cap)))
        } else {
            config.allocation_threshold
        };

        PacingThresholds {
            debt_trigger: debt_trigger.max(1),
            occupancy_trigger: occupancy_trigger.max(1),
            soft_heap_target: target,
        }
    }

    fn update_alloc_rate(&mut self, inst_rate: f64) {
        if !inst_rate.is_finite() || inst_rate <= 0.0 {
            return;
        }
        Self::update_ewma_var(
            &mut self.alloc_rate_bps,
            &mut self.alloc_rate_var,
            inst_rate,
            ALPHA_ALLOC_RATE,
        );
    }

    fn update_ewma_var(mean: &mut f64, var: &mut f64, sample: f64, alpha: f64) {
        if *mean == 0.0 {
            *mean = sample;
            *var = 0.0;
        } else {
            let diff = sample - *mean;
            *mean = alpha.mul_add(diff, *mean);
            *var = (1.0 - alpha) * (alpha * diff).mul_add(diff, *var);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unbounded_heap_scales_soft_target_and_debt_trigger_above_8mib() {
        let config = Configuration::default();
        let mut pacing = PacingController::new(&config, 4);

        // Simulate a 128 MiB live working set after a Full GC.
        let live = 128 * 1024 * 1024;
        let out = pacing.on_cycle_complete(
            &config,
            CycleCompletionInput {
                kind: CollectionKind::Full,
                duration_ns: Some(8_000_000),
                now: crate::diagnostics::now(),
                used_before: 160 * 1024 * 1024,
                used_after: live,
                committed_after: 180 * 1024 * 1024,
                old_gen_bytes: live,
                promoted_bytes: 0,
                old_mortality_ppm: Some(100_000),
                pages_scanned: 4096,
                assist_steps: 0,
                cycle_alloc_bytes: 8 * 1024 * 1024,
                cycle_steps: 64,
                active_workers: 1,
                max_auto_workers: 4,
                cumulative_allocated: 200 * 1024 * 1024,
            },
        );

        assert!(
            out.thresholds.soft_heap_target > live,
            "soft target {} should exceed live set {live}",
            out.thresholds.soft_heap_target
        );
        assert!(
            out.thresholds.debt_trigger > 32 * 1024 * 1024,
            "unbounded debt trigger {} should scale far past legacy 8 MiB cliff",
            out.thresholds.debt_trigger
        );
        assert!(
            out.active_worker_target >= 2,
            "DATAS should scale up active workers for 128 MiB live set, got {}",
            out.active_worker_target
        );
    }

    #[test]
    fn shrinking_live_set_decays_target_triggers_rss_trim_and_scales_down_workers() {
        let config = Configuration::default();
        let mut pacing = PacingController::new(&config, 4);

        // First grow to 64 MiB.
        let _ = pacing.on_cycle_complete(
            &config,
            CycleCompletionInput {
                kind: CollectionKind::Full,
                duration_ns: Some(5_000_000),
                now: crate::diagnostics::now(),
                used_before: 64 * 1024 * 1024,
                used_after: 64 * 1024 * 1024,
                committed_after: 80 * 1024 * 1024,
                old_gen_bytes: 64 * 1024 * 1024,
                promoted_bytes: 0,
                old_mortality_ppm: Some(0),
                pages_scanned: 2048,
                assist_steps: 0,
                cycle_alloc_bytes: 4 * 1024 * 1024,
                cycle_steps: 32,
                active_workers: 1,
                max_auto_workers: 4,
                cumulative_allocated: 80 * 1024 * 1024,
            },
        );
        let peak_target = pacing.soft_heap_target();
        assert!(pacing.active_worker_target() >= 2);

        // Now drop live set to 512 KiB across several Full GCs while committed blocks stay high.
        let mut trimmed = false;
        for _ in 0..8 {
            let out = pacing.on_cycle_complete(
                &config,
                CycleCompletionInput {
                    kind: CollectionKind::Full,
                    duration_ns: Some(200_000),
                    now: crate::diagnostics::now(),
                    used_before: 1024 * 1024,
                    used_after: 512 * 1024,
                    committed_after: 80 * 1024 * 1024,
                    old_gen_bytes: 512 * 1024,
                    promoted_bytes: 0,
                    old_mortality_ppm: Some(0),
                    pages_scanned: 16,
                    assist_steps: 0,
                    cycle_alloc_bytes: 64 * 1024,
                    cycle_steps: 4,
                    active_workers: pacing.active_worker_target(),
                    max_auto_workers: 4,
                    cumulative_allocated: 81 * 1024 * 1024,
                },
            );
            trimmed |= out.should_trim_rss;
        }
        assert!(
            pacing.soft_heap_target() < peak_target,
            "soft target should shrink when live set drops"
        );
        assert!(trimmed, "expected DATAS to request RSS trim");
        assert_eq!(
            pacing.active_worker_target(),
            1,
            "DATAS should scale workers back down to 1 on tiny idle heap"
        );
    }

    #[test]
    fn proportional_assist_ramps_smoothly_across_pacing_zone() {
        let config = Configuration::builder()
            .max_heap_bytes(10 * 1024 * 1024)
            .build();
        let trigger = 6 * 1024 * 1024;
        let target = 10 * 1024 * 1024;

        let zone = target - trigger;
        // Below trigger or early in pacing zone (<50%): 0 assist steps.
        assert_eq!(
            PacingController::assist_steps_for_refill(
                &config,
                trigger - 1024 * 1024,
                65536,
                trigger,
                target,
                true
            ),
            0
        );
        assert_eq!(
            PacingController::assist_steps_for_refill(
                &config,
                trigger + (zone * 25) / 100,
                65536,
                trigger,
                target,
                true
            ),
            0
        );
        // Mid pacing zone (~60%): 1 assist step.
        assert_eq!(
            PacingController::assist_steps_for_refill(
                &config,
                trigger + (zone * 60) / 100,
                65536,
                trigger,
                target,
                true
            ),
            1
        );
        // High pressure (~82%): 2 assist steps.
        assert_eq!(
            PacingController::assist_steps_for_refill(
                &config,
                trigger + (zone * 82) / 100,
                65536,
                trigger,
                target,
                true
            ),
            2
        );
        // Near hard ceiling (~98%): capped at MAX_ASSIST_STEPS_PER_REFILL.
        assert_eq!(
            PacingController::assist_steps_for_refill(
                &config,
                trigger + (zone * 98) / 100,
                65536,
                trigger,
                target,
                true
            ),
            MAX_ASSIST_STEPS_PER_REFILL
        );
    }

    #[test]
    fn explicit_non_default_allocation_threshold_is_honored() {
        let config = Configuration::builder()
            .allocation_threshold(256 * 1024)
            .build();
        let pacing = PacingController::new(&config, 4);
        assert_eq!(pacing.initial_thresholds().debt_trigger, 256 * 1024);
    }

    #[test]
    fn clockless_pacing_never_fabricates_clock_rates() {
        let config = Configuration::builder()
            .max_heap_bytes(4 * 1024 * 1024)
            .build();
        let mut pacing = PacingController::new(&config, 1);
        pacing.origin = None;

        let out = pacing.on_cycle_complete(
            &config,
            CycleCompletionInput {
                kind: CollectionKind::Full,
                duration_ns: None,
                now: None,
                used_before: 2 * 1024 * 1024,
                used_after: 1024 * 1024,
                committed_after: 2 * 1024 * 1024,
                old_gen_bytes: 1024 * 1024,
                promoted_bytes: 0,
                old_mortality_ppm: Some(250_000),
                pages_scanned: 64,
                assist_steps: 0,
                cycle_alloc_bytes: 512 * 1024,
                cycle_steps: 16,
                active_workers: 1,
                max_auto_workers: 1,
                cumulative_allocated: 3 * 1024 * 1024,
            },
        );
        assert!(out.thresholds.debt_trigger > 0);
        let sched = pacing.scheduling_statistics(&config, 1024 * 1024, 0);
        assert!(sched.enabled);
        assert!(!sched.clock_available);
        assert_eq!(sched.samples, 1);
        assert_eq!(sched.allocation_bytes_per_second, None);
        assert_eq!(sched.reclamation_latency_ns, None);
        assert_eq!(sched.survival_ppm, 500_000);
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "exercises both upward and downward adaptive tenuring transitions"
    )]
    fn dynamic_tenuring_raises_age_on_high_old_mortality_and_lowers_on_high_young_survival() {
        let config = Configuration::default();
        assert!(config.adaptive_tenuring);
        let mut pacing = PacingController::new(&config, 2);
        assert_eq!(pacing.effective_promotion_age(), 2);

        // Two Full GCs showing 60% premature old-gen mortality -> raise tenuring age above 2.
        for _ in 0..3 {
            let _ = pacing.on_cycle_complete(
                &config,
                CycleCompletionInput {
                    kind: CollectionKind::Full,
                    duration_ns: Some(2_000_000),
                    now: crate::diagnostics::now(),
                    used_before: 10 * 1024 * 1024,
                    used_after: 4 * 1024 * 1024,
                    committed_after: 12 * 1024 * 1024,
                    old_gen_bytes: 4 * 1024 * 1024,
                    promoted_bytes: 0,
                    old_mortality_ppm: Some(600_000),
                    pages_scanned: 128,
                    assist_steps: 0,
                    cycle_alloc_bytes: 1024 * 1024,
                    cycle_steps: 16,
                    active_workers: 1,
                    max_auto_workers: 2,
                    cumulative_allocated: 16 * 1024 * 1024,
                },
            );
        }
        let raised = pacing.effective_promotion_age();
        assert!(
            raised > 2 && raised <= MAX_DYNAMIC_PROMOTION_AGE,
            "expected adaptive tenuring age > 2 under high old mortality, got {raised}"
        );

        // Sustained high young survival + low old mortality -> lower tenuring age back down.
        let _ = pacing.on_cycle_complete(
            &config,
            CycleCompletionInput {
                kind: CollectionKind::Full,
                duration_ns: Some(1_000_000),
                now: crate::diagnostics::now(),
                used_before: 8 * 1024 * 1024,
                used_after: 8 * 1024 * 1024,
                committed_after: 10 * 1024 * 1024,
                old_gen_bytes: 8 * 1024 * 1024,
                promoted_bytes: 0,
                old_mortality_ppm: Some(0),
                pages_scanned: 128,
                assist_steps: 0,
                cycle_alloc_bytes: 512 * 1024,
                cycle_steps: 8,
                active_workers: 1,
                max_auto_workers: 2,
                cumulative_allocated: 20 * 1024 * 1024,
            },
        );
        for _ in 0..8 {
            let _ = pacing.on_cycle_complete(
                &config,
                CycleCompletionInput {
                    kind: CollectionKind::Full,
                    duration_ns: Some(1_000_000),
                    now: crate::diagnostics::now(),
                    used_before: 8 * 1024 * 1024,
                    used_after: 8 * 1024 * 1024,
                    committed_after: 10 * 1024 * 1024,
                    old_gen_bytes: 8 * 1024 * 1024,
                    promoted_bytes: 0,
                    old_mortality_ppm: Some(0),
                    pages_scanned: 128,
                    assist_steps: 0,
                    cycle_alloc_bytes: 512 * 1024,
                    cycle_steps: 8,
                    active_workers: 1,
                    max_auto_workers: 2,
                    cumulative_allocated: 24 * 1024 * 1024,
                },
            );
            for _ in 0..4 {
                let _ = pacing.on_cycle_complete(
                    &config,
                    CycleCompletionInput {
                        kind: CollectionKind::Young,
                        duration_ns: Some(500_000),
                        now: crate::diagnostics::now(),
                        used_before: 10 * 1024 * 1024,
                        used_after: 9 * 1024 * 1024,
                        committed_after: 12 * 1024 * 1024,
                        old_gen_bytes: 8 * 1024 * 1024,
                        promoted_bytes: 1024 * 1024,
                        old_mortality_ppm: None,
                        pages_scanned: 64,
                        assist_steps: 0,
                        cycle_alloc_bytes: 1024 * 1024,
                        cycle_steps: 8,
                        active_workers: 1,
                        max_auto_workers: 2,
                        cumulative_allocated: 25 * 1024 * 1024,
                    },
                );
            }
        }
        assert!(
            pacing.effective_promotion_age() < raised,
            "expected tenuring age to decrease from {raised} under sustained high survival, got {}",
            pacing.effective_promotion_age()
        );
    }

    #[test]
    fn ihop_triggers_old_gc_when_old_bytes_cross_threshold() {
        let config = Configuration::builder()
            .max_heap_bytes(32 * 1024 * 1024)
            .build();
        let mut pacing = PacingController::new(&config, 2);
        let initial_ihop = pacing.ihop_bytes();
        assert!(initial_ihop > 0 && initial_ihop < 32 * 1024 * 1024);

        let low = pacing.on_cycle_complete(
            &config,
            CycleCompletionInput {
                kind: CollectionKind::Young,
                duration_ns: Some(500_000),
                now: crate::diagnostics::now(),
                used_before: 4 * 1024 * 1024,
                used_after: 2 * 1024 * 1024,
                committed_after: 6 * 1024 * 1024,
                old_gen_bytes: 1024 * 1024,
                promoted_bytes: 256 * 1024,
                old_mortality_ppm: None,
                pages_scanned: 32,
                assist_steps: 0,
                cycle_alloc_bytes: 2 * 1024 * 1024,
                cycle_steps: 8,
                active_workers: 1,
                max_auto_workers: 2,
                cumulative_allocated: 4 * 1024 * 1024,
            },
        );
        assert!(!low.should_trigger_old_gc);

        let high = pacing.on_cycle_complete(
            &config,
            CycleCompletionInput {
                kind: CollectionKind::Young,
                duration_ns: Some(500_000),
                now: crate::diagnostics::now(),
                used_before: 24 * 1024 * 1024,
                used_after: 22 * 1024 * 1024,
                committed_after: 26 * 1024 * 1024,
                old_gen_bytes: 20 * 1024 * 1024,
                promoted_bytes: 4 * 1024 * 1024,
                old_mortality_ppm: None,
                pages_scanned: 128,
                assist_steps: 0,
                cycle_alloc_bytes: 4 * 1024 * 1024,
                cycle_steps: 16,
                active_workers: 1,
                max_auto_workers: 2,
                cumulative_allocated: 24 * 1024 * 1024,
            },
        );
        assert!(high.should_trigger_old_gc);
    }
}
