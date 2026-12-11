//! Own explicit monitor entries across suspension, OS-thread migration and cancellation.
//! Java bytecodes retain the existing thread-based (non-structured) exit policy.
//! Only cancelled host execution scopes release outstanding entries automatically;
//! normal Java completion still relies on its generated monitor-exit handlers.
use super::{InternalError, Result, Thread};
use portable_atomic::{AtomicU64, Ordering};
use ristretto_classloader::{GcObject, Value};
use ristretto_gc::sync::Mutex;
use ristretto_intrinsics::get_monitor_id;
use ristretto_intrinsics::java::lang::thread::{ThreadState, set_thread_status};
use ristretto_types::monitor::Monitor;
use std::sync::Arc;

#[derive(Debug)]
pub(super) struct HeldMonitor {
    serial: u64,
    monitor_id: i64,
    frame_depth: i32,
    monitor: Option<Arc<Monitor>>,
    thread_id: u64,
    // Locks keep their objects alive even if the last Java local is dead.
    object: GcObject,
}

impl Drop for HeldMonitor {
    fn drop(&mut self) {
        if let Some(monitor) = self.monitor.take() {
            let _ = monitor.release(self.thread_id);
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct ExplicitMonitors {
    next_serial: AtomicU64,
    held: Mutex<Vec<HeldMonitor>>,
}

impl ExplicitMonitors {
    pub(super) fn checkpoint(&self) -> u64 {
        self.next_serial.load(Ordering::Acquire)
    }

    pub(super) fn has_held_since(&self, checkpoint: u64) -> bool {
        self.held
            .lock()
            .iter()
            .any(|entry| entry.serial >= checkpoint && entry.monitor.is_some())
    }

    pub(super) fn detach_since(&self, checkpoint: u64) -> Vec<HeldMonitor> {
        let mut held = self.held.lock();
        let split_idx = held
            .iter()
            .position(|entry| entry.serial >= checkpoint)
            .unwrap_or(held.len());
        held.split_off(split_idx)
    }

    pub(super) fn reattach(&self, mut monitors: Vec<HeldMonitor>) {
        if monitors.is_empty() {
            return;
        }
        let mut held = self.held.lock();
        for entry in &mut monitors {
            entry.serial = self.next_serial.fetch_add(1, Ordering::AcqRel);
        }
        held.extend(monitors);
    }

    pub(super) fn snapshot_held(&self) -> Vec<(i64, Value, i32)> {
        self.held
            .lock()
            .iter()
            .filter(|entry| entry.monitor.is_some())
            .map(|entry| {
                (
                    entry.monitor_id,
                    Value::Object(Some(entry.object.rooted_clone())),
                    entry.frame_depth,
                )
            })
            .collect()
    }

    pub(super) fn cancel_since(&self, checkpoint: u64) {
        if self.checkpoint() == checkpoint {
            return;
        }
        loop {
            let entry = {
                let mut held = self.held.lock();
                if held.last().is_some_and(|entry| entry.serial >= checkpoint) {
                    held.pop()
                } else {
                    None
                }
            };
            let Some(entry) = entry else { break };
            // Waking contenders and releasing GC owners cannot run under the ledger lock.
            drop(entry);
        }
    }
}

struct BlockedStatus<'a> {
    object: Value,
    metrics: &'a ristretto_types::ThreadMetrics,
    track_time: bool,
    started_at: Option<std::time::Instant>,
}

impl<'a> BlockedStatus<'a> {
    fn new(
        object: Value,
        metrics: &'a ristretto_types::ThreadMetrics,
        track_time: bool,
        monitor_id: i64,
        lock_object: Value,
    ) -> Self {
        let _ = set_thread_status(&object, ThreadState::BLOCKED);
        metrics.set_waiting_monitor(monitor_id, lock_object, true);
        let started_at = if track_time {
            ristretto_types::metrics::monotonic_now()
        } else {
            None
        };
        Self {
            object,
            metrics,
            track_time,
            started_at,
        }
    }
}

impl Drop for BlockedStatus<'_> {
    fn drop(&mut self) {
        let _ = set_thread_status(&self.object, ThreadState::RUNNABLE);
        self.metrics.clear_waiting_monitor();
        let elapsed_ns = self.started_at.map_or(0, |s| {
            u64::try_from(s.elapsed().as_nanos()).unwrap_or(u64::MAX)
        });
        self.metrics.record_blocked(elapsed_ns, self.track_time);
    }
}

impl Thread {
    /// Returns the current monotonic checkpoint for explicit monitor acquisitions on this thread.
    #[cfg(all(
        not(target_family = "wasm"),
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    ))]
    pub(crate) fn explicit_monitors_checkpoint(&self) -> u64 {
        self.explicit_monitors.checkpoint()
    }

    /// Releases any explicit monitors acquired at or after `checkpoint` (used on host unwind).
    #[cfg(all(
        not(target_family = "wasm"),
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    ))]
    pub(crate) fn cancel_explicit_monitors_since(&self, checkpoint: u64) {
        self.explicit_monitors.cancel_since(checkpoint);
    }

    /// Synchronous uncontended fast path for monitor acquisition (`monitorenter` / `ACC_SYNCHRONIZED`).
    ///
    /// Returns `Ok(true)` if the monitor was acquired immediately (including re-entrant acquisition),
    /// or `Ok(false)` if another thread owns the monitor and the caller must fall back to async
    /// [`Self::enter_monitor`].
    #[cfg(all(
        not(target_family = "wasm"),
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    ))]
    pub(crate) fn try_enter_monitor(&self, reference: &GcObject) -> Result<bool> {
        if !reference.try_inflate_monitor_sync() {
            return Ok(false);
        }
        let vm = self.vm()?;
        let id = get_monitor_id(reference)
            .ok_or_else(|| InternalError("object has no monitor identity".to_owned()))?;
        let monitor = vm.monitor_registry().monitor(id);
        let logical_id = self.logical_thread_id();
        if !monitor.try_acquire(logical_id)? {
            return Ok(false);
        }
        let serial = self
            .explicit_monitors
            .next_serial
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |value| {
                value.checked_add(1)
            })
            .map_err(|_| InternalError("monitor acquisition serial exhausted".to_owned()))?;
        self.explicit_monitors.held.lock().push(HeldMonitor {
            serial,
            monitor_id: id,
            frame_depth: 0,
            monitor: Some(monitor),
            thread_id: logical_id,
            object: reference.rooted_clone(),
        });
        Ok(true)
    }

    /// Inflates a thin lock currently owned `depth` times by this thread into `monitor_registry`
    /// and `explicit_monitors` BEFORE publishing `INFLATED_LOCK_BIT` in `mark_word`.
    #[cfg(all(
        not(target_family = "wasm"),
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    ))]
    pub(crate) fn acquire_inflated_monitor_for_thin_lock(
        &self,
        reference: &GcObject,
        depth: u32,
    ) -> Result<()> {
        let vm = self.vm()?;
        let id = get_monitor_id(reference)
            .ok_or_else(|| InternalError("object has no monitor identity".to_owned()))?;
        let monitor = vm.monitor_registry().monitor(id);
        let logical_id = self.logical_thread_id();
        let mut entries = Vec::with_capacity(depth as usize);
        for _ in 0..depth {
            if !monitor.try_acquire(logical_id)? {
                return Err(InternalError(
                    "failed to inflate uncontended thin lock into heavy monitor".to_owned(),
                ));
            }
            let serial = self
                .explicit_monitors
                .next_serial
                .fetch_update(Ordering::AcqRel, Ordering::Acquire, |value| {
                    value.checked_add(1)
                })
                .map_err(|_| InternalError("monitor acquisition serial exhausted".to_owned()))?;
            entries.push(HeldMonitor {
                serial,
                monitor_id: id,
                frame_depth: 0,
                monitor: Some(monitor.clone()),
                thread_id: logical_id,
                object: reference.rooted_clone(),
            });
        }
        self.explicit_monitors.held.lock().extend(entries);
        Ok(())
    }

    pub(crate) async fn enter_monitor(&self, reference: &GcObject) -> Result<()> {
        #[cfg(not(target_family = "wasm"))]
        {
            let mut spin = 0u32;
            while !reference.try_inflate_monitor_sync() {
                if spin < 8 {
                    spin += 1;
                    tokio::task::yield_now().await;
                } else {
                    tokio::time::sleep(std::time::Duration::from_micros(50)).await;
                }
            }
        }
        #[cfg(target_family = "wasm")]
        {
            while !reference.try_inflate_monitor_sync() {
                tokio::task::yield_now().await;
            }
        }
        let vm = self.vm()?;
        let id = get_monitor_id(reference)
            .ok_or_else(|| InternalError("object has no monitor identity".to_owned()))?;
        let monitor = vm.monitor_registry().monitor(id);
        let object = reference.rooted_clone();
        // Reserve a non-reused cancellation identity before acquiring ownership.
        let serial = self
            .explicit_monitors
            .next_serial
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |value| {
                value.checked_add(1)
            })
            .map_err(|_| InternalError("monitor acquisition serial exhausted".to_owned()))?;
        let logical_id = self.logical_thread_id();
        if !monitor.try_acquire(logical_id)? && !self.try_preempt_for_monitor(&monitor).await? {
            let track_time = ristretto_types::VM::metrics(&*vm)
                .thread_contention_monitoring_enabled
                .load(Ordering::Relaxed);
            let _status = BlockedStatus::new(
                self.carrier_object().await,
                &self.metrics,
                track_time,
                id,
                Value::Object(Some(object.rooted_clone())),
            );
            monitor.acquire(logical_id).await?;
        }
        // Frame depth 0 corresponds to the current top Java frame where `monitorenter` ran.
        let frame_depth = 0;
        // No await separates successful acquisition from the owning record.
        self.explicit_monitors.held.lock().push(HeldMonitor {
            serial,
            monitor_id: id,
            frame_depth,
            monitor: Some(monitor),
            thread_id: logical_id,
            object,
        });
        Ok(())
    }

    /// Acquires a monitor for native/JNI `MonitorEnter` without attempting virtual-thread
    /// preemption across a C stack frame, while recording ownership in `explicit_monitors` so
    /// GC rooting, JVMTI `GetOwnedMonitorInfo`, contention metrics, and `DetachCurrentThread`
    /// cleanup stay fully synchronized with Java `synchronized` blocks.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) async fn enter_monitor_pinned(&self, reference: &GcObject) -> Result<()> {
        let id = get_monitor_id(reference)
            .ok_or_else(|| InternalError("object has no monitor identity".to_owned()))?;
        // Scope `Arc<VM>` so it is dropped BEFORE any `.await`; otherwise a daemon native thread
        // blocked on a contended monitor would pin `Arc<VM>` forever and prevent `VM::drop`.
        let (monitor, track_time) = {
            let vm = self.vm()?;
            let monitor = vm.monitor_registry().monitor(id);
            let track_time = ristretto_types::VM::metrics(&*vm)
                .thread_contention_monitoring_enabled
                .load(Ordering::Relaxed);
            (monitor, track_time)
        };
        let object = reference.rooted_clone();
        let serial = self
            .explicit_monitors
            .next_serial
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |value| {
                value.checked_add(1)
            })
            .map_err(|_| InternalError("monitor acquisition serial exhausted".to_owned()))?;
        let logical_id = self.logical_thread_id();
        if !monitor.try_acquire(logical_id)? {
            let _status = BlockedStatus::new(
                self.carrier_object().await,
                &self.metrics,
                track_time,
                id,
                Value::Object(Some(object.rooted_clone())),
            );
            monitor.acquire(logical_id).await?;
        }
        self.explicit_monitors.held.lock().push(HeldMonitor {
            serial,
            monitor_id: id,
            frame_depth: 0,
            monitor: Some(monitor),
            thread_id: logical_id,
            object,
        });
        Ok(())
    }

    /// Releases all remaining explicit monitors held by this thread (used during
    /// `DetachCurrentThread` per JNI spec).
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn release_all_explicit_monitors(&self) {
        self.explicit_monitors.cancel_since(0);
    }

    pub(crate) fn exit_monitor(&self, reference: &GcObject) -> Result<()> {
        let vm = self.vm()?;
        let id = get_monitor_id(reference)
            .ok_or_else(|| InternalError("object has no monitor identity".to_owned()))?;
        let monitor = vm.monitor_registry().monitor(id);
        monitor.release(self.logical_thread_id())?;
        let entry = {
            let mut held = self.explicit_monitors.held.lock();
            held.iter()
                .rposition(|entry| {
                    entry
                        .monitor
                        .as_ref()
                        .is_some_and(|owned| Arc::ptr_eq(owned, &monitor))
                })
                .map(|index| {
                    let mut entry = held.remove(index);
                    entry.monitor = None;
                    entry
                })
        };
        drop(entry);
        Ok(())
    }
}
