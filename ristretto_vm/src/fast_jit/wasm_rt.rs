use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Wake, Waker};
use std::time::Instant;

#[cfg(target_feature = "atomics")]
compile_error!("Wasm Fast-JIT cooperative runtime requires single-threaded wasm (without atomics)");

const COOP_BUDGET_REFILL: u32 = 131_072;
const COOP_BUDGET_REFILL_ACTIVE_PEER: u32 = 12_288;
/// Per-thread cooperative JIT execution quantum inside a host turn so CPU-bound background
/// Java threads yield fairly to peer tasks before exhausting the host turn budget while
/// avoiding unnecessary deopt/OSR churn (`EARLIEST_TIMER` + `MIN_TIMER_SLICE = 1 ms` still
/// preempts immediately whenever a periodic display/UI timer expires).
const COOP_SLICE_QUANTUM: std::time::Duration = std::time::Duration::from_millis(12);
/// Upper bound on total wall time spent draining short interactive peer steps inside a
/// single `coop_yield_fair` call (e.g. timer -> Swing EDT repaint spanning several Tokio
/// 128-poll cooperative yields so a woken UI thread paints immediately instead of stalling
/// for another full `COOP_SLICE_QUANTUM`).
const MAX_PEER_DRAIN_WINDOW: std::time::Duration = std::time::Duration::from_micros(2_500);
/// If a single `yield_now()` turn runs at least this long, a competing peer just consumed
/// its fair micro-slice; stop draining immediately so compute-bound threads keep smooth
/// cadence without multi-millisecond bursts.
const CPU_BOUND_PEER_TURN: std::time::Duration = std::time::Duration::from_micros(2_000);
/// Minimum burst length before an expiring peer timer preempts a running JIT thread, keeping
/// sub-millisecond interactive UI events from being preempted mid-paint while delivering
/// 35-60+ fps timer-driven frame updates with minimal phase jitter.
const MIN_TIMER_SLICE: std::time::Duration = std::time::Duration::from_millis(1);
/// Minimum burst length before an explicit cross-thread `Thread::unpark` preempts the
/// unparking thread's cooperative slice (gives lock-release epilogues time to finish while
/// waking event-loop / consumer peers promptly instead of stalling for `COOP_SLICE_QUANTUM`).
const MIN_UNPARK_SLICE: std::time::Duration = std::time::Duration::from_millis(1);
/// Grace window after a peer timer registers, wakes, or drops during which standalone `wasm32`
/// keeps `COOP_SLICE_QUANTUM` active even if `EARLIEST_TIMER` momentarily drops to `None`
/// while the woken peer (or a downstream consumer such as Swing's EDT) is runnable.
const PEER_ACTIVE_WINDOW: std::time::Duration = std::time::Duration::from_millis(250);
/// Size of each 16-byte-aligned linear-memory JIT stack buffer (4 MiB = 262144 * 16 bytes),
/// safely exceeding `MAX_FAST_CALL_DEPTH` (1536) * 2 KiB per depth-cost unit.
const JIT_STACK_WORDS: usize = 262_144;

struct WasmGlobal<T>(T);
// SAFETY: `compile_error!` above guarantees single-threaded wasm32 without atomics.
unsafe impl<T> Sync for WasmGlobal<T> {}
impl<T> WasmGlobal<T> {
    const fn new(value: T) -> Self {
        Self(value)
    }
    fn with<R>(&self, f: impl FnOnce(&T) -> R) -> R {
        f(&self.0)
    }
}

static TURN_DEADLINE: WasmGlobal<Cell<Option<Instant>>> = WasmGlobal::new(Cell::new(None));
/// Active per-thread cooperative execution slice: `(thread_id, slice_start, slice_deadline)`.
static SLICE_STATE: WasmGlobal<Cell<Option<(u64, Instant, Instant)>>> =
    WasmGlobal::new(Cell::new(None));
struct CoopTimerEntry {
    id: u64,
    deadline: Instant,
    notify: Arc<tokio::sync::Notify>,
    woken: bool,
}

static NEXT_TIMER_ID: WasmGlobal<Cell<u64>> = WasmGlobal::new(Cell::new(1));
static ACTIVE_TIMERS: WasmGlobal<RefCell<Vec<CoopTimerEntry>>> =
    WasmGlobal::new(RefCell::new(Vec::new()));
static EARLIEST_TIMER: WasmGlobal<Cell<Option<Instant>>> = WasmGlobal::new(Cell::new(None));
static PEER_ACTIVE_UNTIL: WasmGlobal<Cell<Option<Instant>>> = WasmGlobal::new(Cell::new(None));
static WOKEN_TIMERS_PENDING: WasmGlobal<Cell<u32>> = WasmGlobal::new(Cell::new(0));
static PEER_UNPARKED: WasmGlobal<Cell<bool>> = WasmGlobal::new(Cell::new(false));
static PEER_WOKEN_GEN: WasmGlobal<Cell<u64>> = WasmGlobal::new(Cell::new(0));
static LAST_ACTIVE_THREAD_ID: WasmGlobal<Cell<u64>> = WasmGlobal::new(Cell::new(0));
static RETURN_TICKS: WasmGlobal<Cell<u32>> = WasmGlobal::new(Cell::new(0));
static NO_DEADLINE_POLLS: WasmGlobal<Cell<u32>> = WasmGlobal::new(Cell::new(0));
static GC_COOP_TICK: WasmGlobal<Cell<u32>> = WasmGlobal::new(Cell::new(0));
static DEFERRED_REOPT_POLLS: WasmGlobal<Cell<u32>> = WasmGlobal::new(Cell::new(0));
static COMPILE_COOLDOWN_UNTIL: WasmGlobal<Cell<Option<Instant>>> = WasmGlobal::new(Cell::new(None));
static SUPPRESS_COOP_YIELD: WasmGlobal<Cell<u32>> = WasmGlobal::new(Cell::new(0));
static LIVE_VMS: WasmGlobal<Cell<usize>> = WasmGlobal::new(Cell::new(0));
static STACK_POOL: WasmGlobal<RefCell<Vec<Vec<u128>>>> = WasmGlobal::new(RefCell::new(Vec::new()));
type RewakeEntry = (Arc<RewakeFlag>, Waker);
static REWAKE_POOL: WasmGlobal<RefCell<Vec<RewakeEntry>>> =
    WasmGlobal::new(RefCell::new(Vec::new()));

/// Tracks live [`crate::VM`] instances on single-threaded `wasm32` so transient cooperative
/// scheduler state (peer-active grace windows, unpark flags, active slice deadlines, and compile
/// cooldowns) is cleared once the last VM drops and cannot leak into a subsequent VM or standalone
/// interpreter execution.
#[derive(Debug)]
pub(crate) struct VmLifetimeGuard;

impl VmLifetimeGuard {
    pub(crate) fn enter() -> Self {
        LIVE_VMS.with(|c| c.set(c.get().saturating_add(1)));
        Self
    }
}

impl Drop for VmLifetimeGuard {
    fn drop(&mut self) {
        let remaining = LIVE_VMS.with(|c| {
            let next = c.get().saturating_sub(1);
            c.set(next);
            next
        });
        if remaining == 0 {
            SLICE_STATE.with(|c| c.set(None));
            PEER_ACTIVE_UNTIL.with(|c| c.set(None));
            PEER_UNPARKED.with(|c| c.set(false));
            LAST_ACTIVE_THREAD_ID.with(|c| c.set(0));
            RETURN_TICKS.with(|c| c.set(0));
            NO_DEADLINE_POLLS.with(|c| c.set(0));
            DEFERRED_REOPT_POLLS.with(|c| c.set(0));
            COMPILE_COOLDOWN_UNTIL.with(|c| c.set(None));
        }
    }
}

/// RAII guard registering a sleeping/parked Java thread's timer deadline and notifier so
/// CPU-bound JIT loops on single-threaded `wasm32` yield promptly and directly wake expired
/// timers on the local scheduler (bypassing `LocalSet`'s 61-poll tick batch).
pub(crate) struct CoopTimerGuard {
    id: u64,
}

impl CoopTimerGuard {
    pub(crate) fn register(deadline: Instant, notify: Arc<tokio::sync::Notify>) -> Self {
        let id = NEXT_TIMER_ID.with(|c| {
            let id = c.get();
            c.set(id.wrapping_add(1));
            id
        });
        ACTIVE_TIMERS.with(|timers| {
            timers.borrow_mut().push(CoopTimerEntry {
                id,
                deadline,
                notify,
                woken: false,
            });
        });
        EARLIEST_TIMER.with(|cell| {
            let next = match cell.get() {
                Some(prev) => prev.min(deadline),
                None => deadline,
            };
            cell.set(Some(next));
        });
        PEER_ACTIVE_UNTIL.with(|cell| cell.set(Some(Instant::now() + PEER_ACTIVE_WINDOW)));
        Self { id }
    }
}

impl Drop for CoopTimerGuard {
    fn drop(&mut self) {
        let (earliest, was_woken) = ACTIVE_TIMERS.with(|timers| {
            let mut list = timers.borrow_mut();
            let woken = list
                .iter()
                .position(|e| e.id == self.id)
                .is_some_and(|pos| list.swap_remove(pos).woken);
            let earliest = list.iter().filter(|e| !e.woken).map(|e| e.deadline).min();
            (earliest, woken)
        });
        if was_woken {
            WOKEN_TIMERS_PENDING.with(|c| c.set(c.get().saturating_sub(1)));
        }
        EARLIEST_TIMER.with(|cell| cell.set(earliest));
        PEER_ACTIVE_UNTIL.with(|cell| cell.set(Some(Instant::now() + PEER_ACTIVE_WINDOW)));
    }
}

/// Directly wakes any sleeping/parked peer Java threads whose cooperative timer deadline has
/// elapsed so they run immediately on `LocalSet`'s ready queue instead of waiting up to 61
/// `LocalSet` polls for Tokio's outer timer driver to park.
fn wake_expired_timers() {
    let Some(earliest) = EARLIEST_TIMER.with(Cell::get) else {
        return;
    };
    let now = Instant::now();
    if now < earliest {
        return;
    }
    let mut to_wake: Vec<Arc<tokio::sync::Notify>> = Vec::new();
    let next_earliest = ACTIVE_TIMERS.with(|timers| {
        let mut list = timers.borrow_mut();
        for entry in list.iter_mut() {
            if !entry.woken && entry.deadline <= now {
                entry.woken = true;
                to_wake.push(Arc::clone(&entry.notify));
            }
        }
        list.iter().filter(|e| !e.woken).map(|e| e.deadline).min()
    });
    EARLIEST_TIMER.with(|cell| cell.set(next_earliest));
    if !to_wake.is_empty() {
        let count = u32::try_from(to_wake.len()).unwrap_or(u32::MAX);
        WOKEN_TIMERS_PENDING.with(|c| c.set(c.get().saturating_add(count)));
        PEER_ACTIVE_UNTIL.with(|cell| cell.set(Some(now + PEER_ACTIVE_WINDOW)));
        note_peer_woken();
        for notify in to_wake {
            notify.notify_waiters();
        }
    }
}

/// RAII guard suppressing cooperative `CoopYield` safepoints while driving a strictly
/// synchronous non-blocking helper (such as exception construction or catch-class resolution).
pub(super) struct SuppressCoopYieldGuard;

impl SuppressCoopYieldGuard {
    #[inline]
    pub(super) fn enter() -> Self {
        SUPPRESS_COOP_YIELD.with(|c| c.set(c.get().saturating_add(1)));
        Self
    }
}

impl Drop for SuppressCoopYieldGuard {
    #[inline]
    fn drop(&mut self) {
        SUPPRESS_COOP_YIELD.with(|c| c.set(c.get().saturating_sub(1)));
    }
}

/// Sets (or clears) the cooperative host turn deadline consulted by `jit_fast_safepoint_poll`
/// and synchronous slow-path helper polling on single-threaded `wasm32`.
pub fn set_coop_turn_deadline(deadline: Option<Instant>) {
    TURN_DEADLINE.with(|cell| cell.set(deadline));
    SLICE_STATE.with(|cell| cell.set(None));
    RETURN_TICKS.with(|cell| cell.set(0));
    if deadline.is_some() {
        NO_DEADLINE_POLLS.with(|cell| cell.set(0));
    }
}

#[inline]
pub(super) fn begin_thread_slice(thread_id: u64) {
    note_thread_active(thread_id);
    let turn_deadline = TURN_DEADLINE.with(Cell::get);
    let earliest_timer = EARLIEST_TIMER.with(Cell::get);
    let peer_until = PEER_ACTIVE_UNTIL.with(Cell::get);
    let woken_pending = WOKEN_TIMERS_PENDING.with(Cell::get);
    let peer_unparked = PEER_UNPARKED.with(Cell::get);
    if turn_deadline.is_none()
        && earliest_timer.is_none()
        && woken_pending == 0
        && !peer_unparked
        && peer_until.is_none()
    {
        return;
    }
    SLICE_STATE.with(|cell| match cell.get() {
        Some((tid, _, _)) if tid == thread_id => {}
        Some((0, start, end)) => cell.set(Some((thread_id, start, end))),
        _ => {
            let now = Instant::now();
            if peer_until.is_some_and(|u| now >= u) {
                PEER_ACTIVE_UNTIL.with(|c| c.set(None));
                PEER_UNPARKED.with(|c| c.set(false));
                if turn_deadline.is_none() && earliest_timer.is_none() && woken_pending == 0 {
                    return;
                }
            }
            let mut slice_end = now + COOP_SLICE_QUANTUM;
            if let Some(td) = turn_deadline {
                slice_end = slice_end.min(td);
            }
            cell.set(Some((thread_id, now, slice_end)));
        }
    });
}

#[inline]
pub(super) fn clear_slice_deadline() {
    SLICE_STATE.with(|cell| cell.set(None));
}

#[inline]
fn effective_deadline() -> Option<Instant> {
    let turn_deadline = TURN_DEADLINE.with(Cell::get);
    let earliest_timer = EARLIEST_TIMER.with(Cell::get);
    let woken_pending = WOKEN_TIMERS_PENDING.with(Cell::get);
    let mut peer_unparked = PEER_UNPARKED.with(Cell::get);
    let peer_until = PEER_ACTIVE_UNTIL.with(Cell::get);
    if turn_deadline.is_none()
        && earliest_timer.is_none()
        && woken_pending == 0
        && !peer_unparked
        && peer_until.is_none()
    {
        return None;
    }
    let (_, slice_start, slice_deadline) = if let Some(state) = SLICE_STATE.with(Cell::get) {
        state
    } else {
        // Lazily initialize a cooperative slice when a peer timer became active after
        // `execute_fast` started (or after a return-site yield cleared `SLICE_STATE` in
        // standalone WASI mode where `TURN_DEADLINE` is `None`).
        let now = Instant::now();
        if peer_until.is_some_and(|u| now >= u) {
            PEER_ACTIVE_UNTIL.with(|c| c.set(None));
            PEER_UNPARKED.with(|c| c.set(false));
            peer_unparked = false;
            if turn_deadline.is_none() && earliest_timer.is_none() && woken_pending == 0 {
                return None;
            }
        }
        let mut slice_end = now + COOP_SLICE_QUANTUM;
        if let Some(td) = turn_deadline {
            slice_end = slice_end.min(td);
        }
        let state = (0u64, now, slice_end);
        SLICE_STATE.with(|cell| cell.set(Some(state)));
        state
    };
    let mut deadline = match turn_deadline {
        Some(td) => td.min(slice_deadline),
        None => slice_deadline,
    };
    if woken_pending > 0 {
        deadline = deadline.min(slice_start + MIN_TIMER_SLICE);
    } else if peer_unparked {
        deadline = deadline.min(slice_start + MIN_UNPARK_SLICE);
    } else if let Some(timer_deadline) = earliest_timer {
        let timer_preempt = timer_deadline.max(slice_start + MIN_TIMER_SLICE);
        deadline = deadline.min(timer_preempt);
    }
    Some(deadline)
}

#[inline]
pub(crate) fn is_coop_yield_suppressed() -> bool {
    SUPPRESS_COOP_YIELD.with(Cell::get) > 0
}

#[inline]
pub(crate) fn note_peer_woken() {
    PEER_WOKEN_GEN.with(|c| c.set(c.get().wrapping_add(1)));
}

/// Signals that another Java thread (`target_thread_id`) was explicitly unparked (e.g.
/// `LockSupport.unpark` / `Condition.signal` / `EventQueue.postEvent`), shortening the
/// current cooperative slice so the woken peer runs within `MIN_UNPARK_SLICE` instead of
/// waiting up to `COOP_SLICE_QUANTUM`.
#[inline]
pub(crate) fn note_peer_unparked(target_thread_id: u64) {
    note_peer_woken();
    if target_thread_id != 0 && target_thread_id != LAST_ACTIVE_THREAD_ID.with(Cell::get) {
        PEER_UNPARKED.with(|c| c.set(true));
        PEER_ACTIVE_UNTIL.with(|cell| cell.set(Some(Instant::now() + PEER_ACTIVE_WINDOW)));
    }
}

/// Records that `thread_id` executed on this single-threaded Wasm runtime, advancing
/// `PEER_WOKEN_GEN` whenever execution switched from a different Java thread.
#[inline]
pub(crate) fn note_thread_active(thread_id: u64) {
    if thread_id == 0 {
        return;
    }
    let prev = LAST_ACTIVE_THREAD_ID.with(|c| c.replace(thread_id));
    if prev != 0 && prev != thread_id {
        PEER_UNPARKED.with(|c| c.set(false));
        note_peer_woken();
    }
}

/// Yields once to peer cooperative tasks, and while short interactive/event-driven peers
/// (such as a timer thread posting to Swing's EDT, which may itself hit Tokio's 128-poll
/// cooperative budget across multiple async lock acquisitions) remain active within one
/// slice quantum, yields additional times at zero JIT deopt cost so they finish promptly
/// without starving competing CPU-bound threads.
pub(crate) async fn coop_yield_fair(thread_id: u64) -> u64 {
    clear_slice_deadline();
    PEER_UNPARKED.with(|c| c.set(false));
    let yield_start = Instant::now();
    wake_expired_timers();
    let mut drained_all = false;
    for _ in 0..8 {
        LAST_ACTIVE_THREAD_ID.with(|c| c.set(thread_id));
        let gen_before = PEER_WOKEN_GEN.with(Cell::get);
        let iter_start = Instant::now();
        tokio::task::yield_now().await;
        let iter_elapsed = iter_start.elapsed();
        if PEER_WOKEN_GEN.with(Cell::get) == gen_before {
            drained_all = true;
            break;
        }
        if iter_elapsed >= CPU_BOUND_PEER_TURN || yield_start.elapsed() >= MAX_PEER_DRAIN_WINDOW {
            break;
        }
        wake_expired_timers();
    }
    let y_us = u64::try_from(yield_start.elapsed().as_micros()).unwrap_or(u64::MAX);
    LAST_ACTIVE_THREAD_ID.with(|c| c.set(thread_id));
    if drained_all {
        PEER_UNPARKED.with(|c| c.set(false));
    }
    clear_slice_deadline();
    y_us
}

/// Returns the cooperative backedge budget refill without making a clock syscall on
/// every JIT entry: full `131_072` in single-threaded headless mode and `12_288` when a
/// peer timer or host turn deadline is active.
#[inline]
pub(super) fn coop_budget_refill() -> u32 {
    if has_active_coop_deadline() {
        COOP_BUDGET_REFILL_ACTIVE_PEER
    } else {
        COOP_BUDGET_REFILL
    }
}

/// Checks whether the current cooperative safepoint should yield and returns the adaptive
/// backedge budget for the next interval. Trims the refill once (`4_096`) when `<= 2 ms`
/// remain before an active deadline so a hot loop never overshoots a scheduled wakeup by an
/// entire `12_288` quantum while keeping steady-state safepoint overhead minimal.
#[inline]
pub(super) fn safepoint_yield_and_refill() -> (bool, u32) {
    if SUPPRESS_COOP_YIELD.with(Cell::get) > 0 {
        return (false, coop_budget_refill());
    }
    if let Some(deadline) = effective_deadline() {
        let now = Instant::now();
        if now >= deadline {
            return (true, COOP_BUDGET_REFILL_ACTIVE_PEER);
        }
        let refill =
            if deadline.saturating_duration_since(now) <= std::time::Duration::from_millis(2) {
                4_096
            } else {
                COOP_BUDGET_REFILL_ACTIVE_PEER
            };
        (false, refill)
    } else {
        // Single-threaded headless CLI mode without a host turn deadline or active peer
        // timers: yield every ~4.2M backedges so GC incremental marking and daemon threads
        // progress cleanly without per-safepoint clock overhead.
        let polls = NO_DEADLINE_POLLS.with(|c| {
            let next = c.get().wrapping_add(1);
            c.set(next);
            next
        });
        (polls.is_multiple_of(32), COOP_BUDGET_REFILL)
    }
}

#[inline]
pub(crate) fn has_active_coop_deadline() -> bool {
    TURN_DEADLINE.with(Cell::get).is_some() || has_active_peer_threads()
}

/// Returns `true` when peer Java threads or timers are actively collaborating on the
/// cooperative runtime (excluding standalone host turn deadlines during single-threaded boot).
#[inline]
pub(crate) fn has_active_peer_threads() -> bool {
    EARLIEST_TIMER.with(Cell::get).is_some()
        || WOKEN_TIMERS_PENDING.with(Cell::get) > 0
        || PEER_UNPARKED.with(Cell::get)
        || PEER_ACTIVE_UNTIL.with(Cell::get).is_some()
}

/// Records the completion of a synchronous Wasm JIT compilation. When cooperative peer
/// threads/timers are active and the compilation took `>= 2 ms`, enforces a short 24 ms
/// pacing cooldown before the next loop-free Tier-1 compile or Tier-2 re-optimization so
/// multiple multi-millisecond compiles do not stack inside a single interactive frame.
#[inline]
pub(crate) fn note_wasm_compile_elapsed(elapsed_ns: u64) {
    if elapsed_ns >= 2_000_000 && has_active_coop_deadline() {
        COMPILE_COOLDOWN_UNTIL.with(|c| {
            c.set(Some(Instant::now() + std::time::Duration::from_millis(24)));
        });
    }
}

/// Returns `true` when interactive peer-thread compile pacing is cooling down after a recent
/// heavy synchronous Wasm compilation. Always returns `false` in headless/single-thread mode.
#[inline]
pub(crate) fn wasm_compile_cooldown_active() -> bool {
    if !has_active_coop_deadline() {
        return false;
    }
    let Some(until) = COMPILE_COOLDOWN_UNTIL.with(Cell::get) else {
        return false;
    };
    if Instant::now() < until {
        true
    } else {
        COMPILE_COOLDOWN_UNTIL.with(|c| c.set(None));
        false
    }
}

/// Returns `true` if a synchronous Wasm JIT re-optimization should be deferred so it does not
/// stack onto the tail of an active cooperative slice (`>= 4 ms` elapsed) or run across an
/// imminent peer timer expiry (`<= lead`). Strictly bounded to at most 2 consecutive deferrals
/// so hot Tier-2 promotions can never starve during warmup or short periodic timer loops.
#[inline]
pub(crate) fn should_defer_wasm_reopt(lead: std::time::Duration) -> bool {
    let now = Instant::now();
    let late_in_slice = SLICE_STATE.with(Cell::get).is_some_and(|(_, start, end)| {
        now < end && now.saturating_duration_since(start) >= std::time::Duration::from_millis(1)
    });
    let imminent_timer = WOKEN_TIMERS_PENDING.with(Cell::get) > 0
        || EARLIEST_TIMER
            .with(Cell::get)
            .is_some_and(|deadline| now + lead >= deadline);
    if !late_in_slice && !imminent_timer {
        DEFERRED_REOPT_POLLS.with(|c| c.set(0));
        return false;
    }
    let deferred = DEFERRED_REOPT_POLLS.with(|c| {
        let v = c.get();
        if v >= 2 {
            c.set(0);
        } else {
            c.set(v + 1);
        }
        v
    });
    deferred < 2
}

#[inline]
pub(super) fn should_yield_on_return(used_budget: u32) -> bool {
    if SUPPRESS_COOP_YIELD.with(Cell::get) > 0 {
        return false;
    }
    let Some(deadline) = effective_deadline() else {
        return false;
    };
    let next = RETURN_TICKS.with(|cell| {
        let v = cell.get().saturating_add(used_budget.max(256));
        if v >= 4_096 {
            cell.set(0);
        } else {
            cell.set(v);
        }
        v
    });
    next >= 4_096 && Instant::now() >= deadline
}

/// Advances one bounded incremental GC step on cooperative Wasm yields.
///
/// With `COOP_SLICE_QUANTUM = 12 ms` (~83 yields/sec driven by peer timers) and small `wasm32`
/// GC slice budgets (`PREP=32`, `SWEEP=8`, `MARK=320`), stepping 1-in-1 yields (~12 ms cadence,
/// ~1.5-2% CPU) spreads background Young GCs smoothly over ~1.0-1.2s with zero multi-ms stalls.
#[inline]
pub(crate) fn step_gc_coop_slice(gc: &ristretto_gc::GarbageCollector) {
    step_gc_coop_slice_with_peer_us(gc, 0);
}

/// Advances one bounded incremental GC step on cooperative Wasm yields, preferring quiet
/// yields (`peer_yield_us < 200`) so GC work does not stack onto active UI/frame bursts
/// while bounding consecutive skips to guarantee smooth collection progress.
#[inline]
pub(crate) fn step_gc_coop_slice_with_peer_us(
    gc: &ristretto_gc::GarbageCollector,
    peer_yield_us: u64,
) {
    if has_active_coop_deadline() {
        let max_heap = gc.max_heap_bytes();
        let high_pressure = gc.is_cycle_active()
            && max_heap != usize::MAX
            && gc.live_bytes() >= max_heap.saturating_mul(3) / 4;
        if !high_pressure {
            let tick = GC_COOP_TICK.with(|c| {
                let next = c.get().wrapping_add(1);
                c.set(next);
                next
            });
            if !gc.is_cycle_active() {
                if peer_yield_us >= 200 || !tick.is_multiple_of(2) {
                    return;
                }
            } else if peer_yield_us >= 200 && !tick.is_multiple_of(4) {
                return;
            }
        }
    }
    let _ = gc.step();
}

/// Returns `true` if an interpreted instruction-batch yield boundary on `wasm32` should
/// actually suspend to Tokio. When an active cooperative slice deadline exists (GUI/browser
/// or active peer timers), yields only once the current slice expires so interpreted callees
/// invoked from JIT frames do not spuriously deopt their callers after ~100 µs; when no
/// cooperative deadline is active (standalone tests/CLI), preserves immediate batch yielding.
#[inline]
pub(crate) fn should_yield_on_interpreter_batch() -> bool {
    if SUPPRESS_COOP_YIELD.with(Cell::get) > 0 {
        return false;
    }
    match effective_deadline() {
        Some(deadline) => Instant::now() >= deadline,
        None => true,
    }
}

#[inline]
pub(crate) fn coop_turn_expired() -> bool {
    if SUPPRESS_COOP_YIELD.with(Cell::get) > 0 {
        return false;
    }
    effective_deadline().is_some_and(|d| Instant::now() >= d)
}

/// RAII handle owning a 16-byte-aligned 4 MiB linear-memory JIT stack buffer recycled across
/// `execute_fast` / `execute_fast_osr` calls.
pub(super) struct WasmJitStackGuard {
    buf: Vec<u128>,
}

impl WasmJitStackGuard {
    pub(super) fn acquire() -> Self {
        let buf = STACK_POOL
            .with(|pool| pool.borrow_mut().pop())
            .unwrap_or_else(|| vec![0u128; JIT_STACK_WORDS]);
        Self { buf }
    }

    pub(super) fn as_mut_ptr(&mut self) -> *mut u8 {
        self.buf.as_mut_ptr().cast::<u8>()
    }
}

impl Drop for WasmJitStackGuard {
    fn drop(&mut self) {
        let buf = std::mem::take(&mut self.buf);
        if !buf.is_empty() {
            STACK_POOL.with(|pool| {
                let mut p = pool.borrow_mut();
                if p.len() < 4 {
                    p.push(buf);
                }
            });
        }
    }
}

pub(super) struct RewakeWakerGuard {
    flag: Arc<RewakeFlag>,
    waker: Waker,
}

impl RewakeWakerGuard {
    pub(super) fn acquire() -> Self {
        let (flag, waker) = REWAKE_POOL
            .with(|pool| pool.borrow_mut().pop())
            .unwrap_or_else(|| {
                let flag = RewakeFlag::new();
                let waker = flag.into_waker();
                (flag, waker)
            });
        let _ = flag.take();
        Self { flag, waker }
    }

    #[inline]
    pub(super) fn flag(&self) -> &RewakeFlag {
        &self.flag
    }

    #[inline]
    pub(super) fn waker(&self) -> &Waker {
        &self.waker
    }
}

impl Drop for RewakeWakerGuard {
    fn drop(&mut self) {
        REWAKE_POOL.with(|pool| {
            let mut p = pool.borrow_mut();
            if p.len() < 16 {
                p.push((Arc::clone(&self.flag), self.waker.clone()));
            }
        });
    }
}

pub(super) struct RewakeFlag {
    woken: AtomicBool,
}

impl RewakeFlag {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self {
            woken: AtomicBool::new(false),
        })
    }

    pub(super) fn take(&self) -> bool {
        self.woken.swap(false, Ordering::AcqRel)
    }

    pub(super) fn into_waker(self: &Arc<Self>) -> Waker {
        Waker::from(Arc::clone(self))
    }
}

impl Wake for RewakeFlag {
    fn wake(self: Arc<Self>) {
        self.woken.store(true, Ordering::Release);
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.woken.store(true, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vm_lifetime_guard_resets_transient_coop_state_when_last_vm_drops() {
        let outer = VmLifetimeGuard::enter();
        let inner = VmLifetimeGuard::enter();
        note_peer_unparked(42);
        assert!(has_active_peer_threads());
        assert!(!should_yield_on_interpreter_batch());

        // Dropping one VM while another remains alive preserves cooperative peer state.
        drop(inner);
        assert!(has_active_peer_threads());

        // Dropping the last live VM clears transient peer/slice state cleanly.
        drop(outer);
        assert!(!has_active_peer_threads());
        assert!(should_yield_on_interpreter_batch());
    }
}
