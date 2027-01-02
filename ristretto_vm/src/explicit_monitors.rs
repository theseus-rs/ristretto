//! Own explicit monitor entries across suspension, OS-thread migration and cancellation.
//! Java bytecodes retain the existing thread-based (non-structured) exit policy.
//! Only cancelled host execution scopes release outstanding entries automatically;
//! normal Java completion still relies on its generated monitor-exit handlers.
use super::{InternalError, Result, Thread};
use crate::VM;
use crate::flat_fast;
use portable_atomic::{AtomicU64, Ordering};
use ristretto_classloader::{GcObject, Value};
use ristretto_gc::sync::Mutex;
use ristretto_gc::{GarbageCollector, HeapRef, ObjectHeader};
use ristretto_intrinsics::get_monitor_id;
use ristretto_intrinsics::java::lang::thread::{ThreadState, set_thread_status};
use ristretto_types::monitor::Monitor;
use std::sync::Arc;

#[derive(Debug)]
enum HeldMonitorObject {
    Rooted(GcObject),
    /// Unpinned reference owned by this thread and traced by `FrameRootScanner`.
    Unpinned(HeapRef),
}

impl HeldMonitorObject {
    fn to_value(&self, gc: Option<&Arc<GarbageCollector>>) -> Value {
        match self {
            Self::Rooted(obj) => Value::Object(Some(obj.rooted_clone())),
            Self::Unpinned(href) => Value::Object(
                gc.and_then(|collector| GcObject::from_heap_ref_rooted(collector, *href)),
            ),
        }
    }

    fn pin_in_place(&mut self, gc: &Arc<GarbageCollector>) {
        if let Self::Unpinned(href) = *self
            && let Some(obj) = GcObject::from_heap_ref_rooted(gc, href)
        {
            *self = Self::Rooted(obj);
        }
    }
}

#[derive(Debug)]
pub(super) struct HeldMonitor {
    serial: u64,
    monitor_id: i64,
    frame_depth: i32,
    monitor: Option<Arc<Monitor>>,
    thread_id: u64,
    // Locks keep their objects alive even if the last Java local is dead.
    object: HeldMonitorObject,
}

impl Drop for HeldMonitor {
    fn drop(&mut self) {
        if let Some(monitor) = self.monitor.take() {
            let _ = monitor.release(self.thread_id);
        }
    }
}

#[derive(Debug, Default)]
struct ExplicitMonitorState {
    held: Vec<HeldMonitor>,
    /// Single-entry cache avoiding `MonitorRegistry` `DashMap` lookups on repeated locks.
    last_monitor: Option<(i64, Arc<Monitor>)>,
}

#[derive(Debug, Default)]
pub(super) struct ExplicitMonitors {
    next_serial: AtomicU64,
    state: Mutex<ExplicitMonitorState>,
}

impl ExplicitMonitors {
    pub(super) fn checkpoint(&self) -> u64 {
        self.next_serial.load(Ordering::Acquire)
    }

    pub(super) fn visit_roots(&self, visitor: &mut dyn FnMut(*mut ObjectHeader)) {
        let state = self.state.lock();
        for entry in &state.held {
            if let HeldMonitorObject::Unpinned(href) = entry.object
                && !href.is_null()
            {
                visitor(href.0);
            }
        }
    }

    pub(super) fn has_held_since(&self, checkpoint: u64) -> bool {
        self.state
            .lock()
            .held
            .iter()
            .any(|entry| entry.serial >= checkpoint && entry.monitor.is_some())
    }

    pub(super) fn detach_since(
        &self,
        checkpoint: u64,
        gc: &Arc<GarbageCollector>,
    ) -> Vec<HeldMonitor> {
        let mut state = self.state.lock();
        let split_idx = state
            .held
            .iter()
            .position(|entry| entry.serial >= checkpoint)
            .unwrap_or(state.held.len());
        let mut detached = state.held.split_off(split_idx);
        for entry in &mut detached {
            entry.object.pin_in_place(gc);
        }
        detached
    }

    pub(super) fn reattach(&self, mut monitors: Vec<HeldMonitor>) {
        if monitors.is_empty() {
            return;
        }
        let mut state = self.state.lock();
        for entry in &mut monitors {
            entry.serial = self.next_serial.fetch_add(1, Ordering::AcqRel);
        }
        state.held.extend(monitors);
    }

    pub(super) fn snapshot_held(
        &self,
        gc: Option<&Arc<GarbageCollector>>,
    ) -> Vec<(i64, Value, i32)> {
        self.state
            .lock()
            .held
            .iter()
            .filter(|entry| entry.monitor.is_some())
            .map(|entry| {
                (
                    entry.monitor_id,
                    entry.object.to_value(gc),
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
                let mut state = self.state.lock();
                if state
                    .held
                    .last()
                    .is_some_and(|entry| entry.serial >= checkpoint)
                {
                    state.held.pop()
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
    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    pub(crate) fn explicit_monitors_checkpoint(&self) -> u64 {
        self.explicit_monitors.checkpoint()
    }

    /// Releases any explicit monitors acquired at or after `checkpoint` (used on host unwind).
    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    pub(crate) fn cancel_explicit_monitors_since(&self, checkpoint: u64) {
        self.explicit_monitors.cancel_since(checkpoint);
    }

    /// Transfers the most recently acquired explicit monitor on `obj` from `explicit_monitors`
    /// into a `MonitorGuard` (used on `wasm32` when a suspended `ACC_SYNCHRONIZED` JIT frame
    /// resumes in the async interpreter).
    #[cfg(target_family = "wasm")]
    pub(crate) fn take_explicit_monitor_as_guard(
        &self,
        obj: &GcObject,
        gc: &Arc<GarbageCollector>,
    ) -> Option<super::MonitorGuard> {
        let target_id = get_monitor_id(obj)?;
        let mut state = self.explicit_monitors.state.lock();
        let pos = state
            .held
            .iter()
            .rposition(|entry| entry.monitor_id == target_id && entry.monitor.is_some())?;
        let mut entry = state.held.remove(pos);
        let monitor = entry.monitor.take()?;
        let val = entry.object.to_value(Some(gc));
        Some(super::MonitorGuard::held(
            entry.monitor_id,
            monitor,
            entry.thread_id,
            val,
        ))
    }

    /// Zero-refcount synchronous uncontended fast path for interpreted `monitorenter`.
    ///
    /// Returns `Ok(true)` if acquired immediately (including re-entrant acquisition), or
    /// `Ok(false)` if another thread owns the monitor and the caller must use async [`Self::enter_monitor`].
    #[inline(never)]
    pub(crate) fn try_enter_monitor_raw(
        &self,
        vm: &VM,
        gc: &Arc<GarbageCollector>,
        href: HeapRef,
    ) -> Result<bool> {
        if !flat_fast::try_inflate_monitor_sync(href) {
            return Ok(false);
        }
        let id = flat_fast::object_handle_i64(gc, href);
        if id == 0 {
            return Err(InternalError("object has no monitor identity".to_owned()));
        }
        let logical_id = self.logical_thread_id();
        let mut state = self.explicit_monitors.state.lock();
        let monitor = if let Some((cached_id, cached_mon)) = &state.last_monitor
            && *cached_id == id
        {
            cached_mon.clone()
        } else {
            let fetched = vm.monitor_registry().monitor(id);
            state.last_monitor = Some((id, fetched.clone()));
            fetched
        };
        if !monitor.try_acquire(logical_id)? {
            return Ok(false);
        }
        // Re-verify inflated header after acquiring heavy monitor in case a concurrent uncontended
        // exit deflated `10 -> 00` and another thread grabbed a thin lock (`00 -> 01`) in between.
        if !flat_fast::try_inflate_monitor_sync(href) {
            let _ = monitor.release(logical_id);
            return Ok(false);
        }
        let serial = self
            .explicit_monitors
            .next_serial
            .fetch_add(1, Ordering::AcqRel);
        let object = if self.gc_context.is_some() {
            HeldMonitorObject::Unpinned(href)
        } else {
            let rooted = GcObject::from_heap_ref_rooted(gc, href)
                .ok_or_else(|| InternalError("object has no monitor identity".to_owned()))?;
            HeldMonitorObject::Rooted(rooted)
        };
        state.held.push(HeldMonitor {
            serial,
            monitor_id: id,
            frame_depth: 0,
            monitor: Some(monitor),
            thread_id: logical_id,
            object,
        });
        Ok(true)
    }

    /// Zero-refcount synchronous fast path for interpreted `monitorexit`.
    #[inline(never)]
    pub(crate) fn exit_monitor_raw(
        &self,
        vm: &VM,
        gc: &Arc<GarbageCollector>,
        href: HeapRef,
    ) -> Result<()> {
        let id = flat_fast::object_handle_i64(gc, href);
        if id == 0 {
            return Err(InternalError("object has no monitor identity".to_owned()));
        }
        let logical_id = self.logical_thread_id();
        let removed = {
            let mut state = self.explicit_monitors.state.lock();
            if state.held.last().is_some_and(|entry| {
                entry.monitor_id == id && entry.thread_id == logical_id && entry.monitor.is_some()
            }) {
                state.held.pop()
            } else {
                state
                    .held
                    .iter()
                    .rposition(|entry| {
                        entry.monitor_id == id
                            && entry.thread_id == logical_id
                            && entry.monitor.is_some()
                    })
                    .map(|index| state.held.remove(index))
            }
        };
        if let Some(mut entry) = removed {
            let result = if let Some(monitor) = entry.monitor.take() {
                monitor
                    .release_and_try_deflate(logical_id, || {
                        flat_fast::try_deflate_monitor_sync(href);
                    })
                    .map(|_| ())
            } else {
                Ok(())
            };
            drop(entry);
            return result;
        }
        // Not held in this thread's explicit ledger; release through registry to preserve exact
        // `IllegalMonitorStateException` or re-entrant synchronized-method monitor semantics.
        let monitor = vm.monitor_registry().monitor(id);
        monitor
            .release_and_try_deflate(logical_id, || {
                flat_fast::try_deflate_monitor_sync(href);
            })
            .map(|_| ())
    }

    /// Synchronous uncontended fast path for monitor acquisition (`monitorenter` / `ACC_SYNCHRONIZED`).
    ///
    /// Returns `Ok(true)` if the monitor was acquired immediately (including re-entrant acquisition),
    /// or `Ok(false)` if another thread owns the monitor and the caller must fall back to async
    /// [`Self::enter_monitor`].
    pub(crate) fn try_enter_monitor(&self, reference: &GcObject) -> Result<bool> {
        let (inflated, mut bias_revoked) = reference.try_inflate_monitor_sync_with_revocation();
        if !inflated {
            return Ok(false);
        }
        let vm = self.vm()?;
        let id = get_monitor_id(reference)
            .ok_or_else(|| InternalError("object has no monitor identity".to_owned()))?;
        let monitor = vm.monitor_registry().monitor(id);
        if bias_revoked {
            monitor.disable_deflation();
        }
        let logical_id = self.logical_thread_id();
        if !monitor.try_acquire(logical_id)? {
            return Ok(false);
        }
        let (still_inflated, revoked_again) = reference.try_inflate_monitor_sync_with_revocation();
        bias_revoked |= revoked_again;
        if bias_revoked {
            monitor.disable_deflation();
        }
        if !still_inflated {
            let _ = monitor.release(logical_id);
            return Ok(false);
        }
        let serial = self
            .explicit_monitors
            .next_serial
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |value| {
                value.checked_add(1)
            })
            .map_err(|_| InternalError("monitor acquisition serial exhausted".to_owned()))?;
        self.explicit_monitors.state.lock().held.push(HeldMonitor {
            serial,
            monitor_id: id,
            frame_depth: 0,
            monitor: Some(monitor),
            thread_id: logical_id,
            object: HeldMonitorObject::Rooted(reference.rooted_clone()),
        });
        Ok(true)
    }

    /// Inflates a thin lock currently owned `depth` times by this thread into `monitor_registry`
    /// and `explicit_monitors` BEFORE publishing `INFLATED_LOCK_BIT` in `mark_word`.
    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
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
        for entry_idx in 0..depth {
            let mut spins = 0u32;
            while !monitor.try_acquire(logical_id)? {
                if entry_idx > 0 {
                    return Err(InternalError(
                        "failed to inflate uncontended thin lock into heavy monitor".to_owned(),
                    ));
                }
                // A previous releaser may still be between `try_deflate_monitor_sync()` and
                // `add_permits(1)`, or a concurrent heavy acquirer may transiently hold the
                // semaphore before observing our `01`/`11` thin-lock header in
                // `try_inflate_monitor_sync()` and releasing it. Because our header remains
                // `01`/`11` until after this loop succeeds, those transient holders never block
                // and must release promptly.
                spins = spins.saturating_add(1);
                #[cfg(not(target_family = "wasm"))]
                if spins >= 64 {
                    std::thread::yield_now();
                    continue;
                }
                std::hint::spin_loop();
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
                object: HeldMonitorObject::Rooted(reference.rooted_clone()),
            });
        }
        self.explicit_monitors.state.lock().held.extend(entries);
        Ok(())
    }

    pub(crate) async fn enter_monitor(&self, reference: &GcObject) -> Result<()> {
        let initial_revoked = reference.inflate_monitor_async_with_revocation().await;
        let vm = self.vm()?;
        let id = get_monitor_id(reference)
            .ok_or_else(|| InternalError("object has no monitor identity".to_owned()))?;
        let monitor = vm.monitor_registry().monitor(id);
        if initial_revoked {
            monitor.disable_deflation();
        }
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
        loop {
            if reference.inflate_monitor_async_with_revocation().await {
                monitor.disable_deflation();
            }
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
            let (inflated, revoked) = reference.try_inflate_monitor_sync_with_revocation();
            if revoked {
                monitor.disable_deflation();
            }
            if inflated {
                break;
            }
            let _ = monitor.release(logical_id);
        }
        // Frame depth 0 corresponds to the current top Java frame where `monitorenter` ran.
        let frame_depth = 0;
        // No await separates successful acquisition from the owning record.
        self.explicit_monitors.state.lock().held.push(HeldMonitor {
            serial,
            monitor_id: id,
            frame_depth,
            monitor: Some(monitor),
            thread_id: logical_id,
            object: HeldMonitorObject::Rooted(object),
        });
        Ok(())
    }

    /// Acquires a monitor for native/JNI `MonitorEnter` without attempting virtual-thread
    /// preemption across a C stack frame, while recording ownership in `explicit_monitors` so
    /// GC rooting, JVMTI `GetOwnedMonitorInfo`, contention metrics, and `DetachCurrentThread`
    /// cleanup stay fully synchronized with Java `synchronized` blocks.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) async fn enter_monitor_pinned(&self, reference: &GcObject) -> Result<()> {
        let initial_revoked = reference.inflate_monitor_async_with_revocation().await;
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
        if initial_revoked {
            monitor.disable_deflation();
        }
        let object = reference.rooted_clone();
        let serial = self
            .explicit_monitors
            .next_serial
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |value| {
                value.checked_add(1)
            })
            .map_err(|_| InternalError("monitor acquisition serial exhausted".to_owned()))?;
        let logical_id = self.logical_thread_id();
        loop {
            if reference.inflate_monitor_async_with_revocation().await {
                monitor.disable_deflation();
            }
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
            let (inflated, revoked) = reference.try_inflate_monitor_sync_with_revocation();
            if revoked {
                monitor.disable_deflation();
            }
            if inflated {
                break;
            }
            let _ = monitor.release(logical_id);
        }
        self.explicit_monitors.state.lock().held.push(HeldMonitor {
            serial,
            monitor_id: id,
            frame_depth: 0,
            monitor: Some(monitor),
            thread_id: logical_id,
            object: HeldMonitorObject::Rooted(object),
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
        monitor.release_and_try_deflate(self.logical_thread_id(), || {
            reference.try_deflate_monitor_sync();
        })?;
        let entry = {
            let mut state = self.explicit_monitors.state.lock();
            state
                .held
                .iter()
                .rposition(|entry| {
                    entry
                        .monitor
                        .as_ref()
                        .is_some_and(|owned| Arc::ptr_eq(owned, &monitor))
                })
                .map(|index| {
                    let mut entry = state.held.remove(index);
                    entry.monitor = None;
                    entry
                })
        };
        drop(entry);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classloader::Value;
    #[cfg(not(target_family = "wasm"))]
    use std::sync::Arc;

    #[tokio::test]
    async fn test_explicit_monitors_pinned_raw_try_enter_exit_and_release_all() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let obj1 = thread
            .object("java/lang/Object", "", &[] as &[Value])
            .await?;
        let obj2 = thread
            .object("java/lang/Object", "", &[] as &[Value])
            .await?;
        let Value::Object(Some(gc1)) = obj1 else {
            panic!("expected obj1");
        };
        let Value::Object(Some(gc2)) = obj2 else {
            panic!("expected obj2");
        };

        let cp0 = thread.explicit_monitors.checkpoint();
        assert!(!thread.explicit_monitors.has_held_since(cp0));

        // 1. try_enter_monitor_raw + exit_monitor_raw (fast uncontended + cache hit + non-LIFO + deflation)
        assert!(thread.try_enter_monitor_raw(&vm, gc, gc1.heap_ref())?);
        assert!(thread.try_enter_monitor_raw(&vm, gc, gc1.heap_ref())?);
        assert!(thread.try_enter_monitor_raw(&vm, gc, gc2.heap_ref())?);
        assert!(thread.explicit_monitors.has_held_since(cp0));
        let mut rooted_count = 0usize;
        thread
            .explicit_monitors
            .visit_roots(&mut |_| rooted_count += 1);
        assert_eq!(rooted_count, 3);
        // Non-LIFO exit of `gc1` while `gc2` is on top, then LIFO exits for `gc2` and `gc1`.
        thread.exit_monitor_raw(&vm, gc, gc1.heap_ref())?;
        thread.exit_monitor_raw(&vm, gc, gc2.heap_ref())?;
        thread.exit_monitor_raw(&vm, gc, gc1.heap_ref())?;
        assert!(!thread.explicit_monitors.has_held_since(cp0));
        // Unheld `exit_monitor_raw` fails cleanly with IllegalMonitorStateException.
        assert!(thread.exit_monitor_raw(&vm, gc, gc1.heap_ref()).is_err());

        // 2. try_enter_monitor + exit_monitor + acquire_inflated_monitor_for_thin_lock (depth 2)
        assert!(thread.try_enter_monitor(&gc1)?);
        thread.exit_monitor(&gc1)?;
        thread.acquire_inflated_monitor_for_thin_lock(&gc1, 2)?;
        thread.exit_monitor(&gc1)?;
        thread.exit_monitor(&gc1)?;

        // 3. enter_monitor_pinned (uncontended & contended across two threads) + release_all_explicit_monitors
        #[cfg(not(target_family = "wasm"))]
        {
            thread.enter_monitor_pinned(&gc2).await?;
            assert!(thread.explicit_monitors.has_held_since(cp0));

            // Contended try_enter & try_enter_monitor_raw from a second thread fail cleanly, then
            // enter_monitor_pinned blocks until released.
            let thread2 = Arc::new(Thread::new(&Arc::downgrade(&vm), 99));
            assert!(!thread2.try_enter_monitor(&gc2)?);
            assert!(!thread2.try_enter_monitor_raw(&vm, gc, gc2.heap_ref())?);
            let gc2_clone = gc2.clone();
            let t2 = thread2.clone();
            let waiter = tokio::spawn(async move {
                t2.enter_monitor_pinned(&gc2_clone).await?;
                t2.release_all_explicit_monitors();
                Ok::<_, crate::Error>(())
            });
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            thread.release_all_explicit_monitors();
            waiter.await.expect("waiter join")?;
            assert!(!thread.explicit_monitors.has_held_since(cp0));
        }
        Ok(())
    }
}
