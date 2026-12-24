use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

/// Maximum sleep/park duration routed through the kernel high-resolution timer thread;
/// longer waits use Tokio's timer wheel where 1 ms resolution is negligible.
pub(super) const MAX_HRTIMER_DURATION: Duration = Duration::from_secs(60);

struct Entry {
    deadline: Instant,
    seq: u64,
    notify: Arc<Notify>,
    canceled: Arc<AtomicBool>,
}

impl PartialEq for Entry {
    fn eq(&self, other: &Self) -> bool {
        self.deadline == other.deadline && self.seq == other.seq
    }
}

impl Eq for Entry {}

impl PartialOrd for Entry {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Entry {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.deadline
            .cmp(&other.deadline)
            .then_with(|| self.seq.cmp(&other.seq))
    }
}

struct DriverQueue {
    heap: BinaryHeap<Reverse<Entry>>,
    immediate_wakes: Vec<Arc<Notify>>,
}

struct State {
    queue: Mutex<DriverQueue>,
    cvar: Condvar,
    next_seq: AtomicU64,
    live_entries: AtomicUsize,
}

pub(super) struct CancelGuard {
    canceled: Arc<AtomicBool>,
    state: Arc<State>,
}

impl Drop for CancelGuard {
    fn drop(&mut self) {
        if !self.canceled.swap(true, Ordering::AcqRel) {
            self.state.live_entries.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

fn driver() -> Option<&'static Arc<State>> {
    static DRIVER: OnceLock<Option<Arc<State>>> = OnceLock::new();
    DRIVER
        .get_or_init(|| {
            let state = Arc::new(State {
                queue: Mutex::new(DriverQueue {
                    heap: BinaryHeap::new(),
                    immediate_wakes: Vec::new(),
                }),
                cvar: Condvar::new(),
                next_seq: AtomicU64::new(1),
                live_entries: AtomicUsize::new(0),
            });
            let bg = Arc::clone(&state);
            std::thread::Builder::new()
                .name("ristretto-hrtimer".to_owned())
                .spawn(move || -> ! {
                    let mut pending_wakes = Vec::new();
                    let mut guard = bg
                        .queue
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    loop {
                        if !guard.immediate_wakes.is_empty() {
                            pending_wakes.append(&mut guard.immediate_wakes);
                        }
                        while let Some(Reverse(top)) = guard.heap.peek() {
                            if top.canceled.load(Ordering::Acquire) {
                                let _ = guard.heap.pop();
                                continue;
                            }
                            let now = Instant::now();
                            if now >= top.deadline {
                                if let Some(Reverse(entry)) = guard.heap.pop()
                                    && !entry.canceled.swap(true, Ordering::AcqRel)
                                {
                                    bg.live_entries.fetch_sub(1, Ordering::Relaxed);
                                    pending_wakes.push(entry.notify);
                                }
                            } else {
                                break;
                            }
                        }
                        if !pending_wakes.is_empty() {
                            drop(guard);
                            for notify in pending_wakes.drain(..) {
                                notify.notify_one();
                            }
                            guard = bg
                                .queue
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            continue;
                        }
                        let next_deadline = guard.heap.peek().map(|Reverse(top)| top.deadline);
                        let Some(deadline) = next_deadline else {
                            guard = bg
                                .cvar
                                .wait(guard)
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            continue;
                        };
                        let wait_dur = deadline.saturating_duration_since(Instant::now());
                        if wait_dur.is_zero() {
                            continue;
                        }
                        let (next_guard, _) = bg
                            .cvar
                            .wait_timeout(guard, wait_dur)
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        guard = next_guard;
                    }
                })
                .ok()
                .map(|_| state)
        })
        .as_ref()
}

/// Schedules a kernel high-resolution wakeup at `deadline`, returning `(notify, cancel_guard)`.
pub(super) fn schedule(deadline: Instant) -> Option<(Arc<Notify>, CancelGuard)> {
    let state = driver()?;
    let notify = Arc::new(Notify::new());
    let canceled = Arc::new(AtomicBool::new(false));
    let seq = state.next_seq.fetch_add(1, Ordering::Relaxed);
    let live = state.live_entries.fetch_add(1, Ordering::Relaxed) + 1;
    let mut guard = state
        .queue
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // Periodically compact tombstoned canceled entries so bursts of long-deadline canceled
    // sleeps/parks cannot grow the min-heap without bound behind a single un-canceled entry.
    if guard.heap.len() > 256 && guard.heap.len() > live.saturating_mul(2) {
        guard
            .heap
            .retain(|Reverse(entry)| !entry.canceled.load(Ordering::Relaxed));
    }
    let is_earliest = guard
        .heap
        .peek()
        .is_none_or(|Reverse(top)| deadline < top.deadline);
    guard.heap.push(Reverse(Entry {
        deadline,
        seq,
        notify: Arc::clone(&notify),
        canceled: Arc::clone(&canceled),
    }));
    if is_earliest {
        state.cvar.notify_one();
    }
    drop(guard);
    Some((
        notify,
        CancelGuard {
            canceled,
            state: Arc::clone(state),
        },
    ))
}

/// Wakes `notify` from the non-Tokio driver thread so Tokio pushes the woken task onto the
/// global injection queue and immediately dispatches it on an idle worker core rather than
/// trapping it in a CPU-bound JIT worker's unstealable LIFO slot.
pub(super) fn wake_off_worker(notify: Arc<Notify>) -> bool {
    let Some(state) = driver() else {
        return false;
    };
    let mut guard = state
        .queue
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.immediate_wakes.push(notify);
    state.cvar.notify_one();
    drop(guard);
    true
}
