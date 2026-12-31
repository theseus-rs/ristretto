//! Project Loom continuation freeze/thaw, pinning, and JDK 25 JEP 491 virtual thread monitor
//! preemption support.

use super::{
    CallParameters, DispatchResult, Frame, InternalError, MethodCall, Result, StackEntry, Thread,
    VM, explicit_monitors::HeldMonitor,
};
use ahash::AHashMap;
use ristretto_classfile::JAVA_24;
use ristretto_classloader::{Object, Value};
use ristretto_types::JavaError;
use ristretto_types::VM as _;
use ristretto_types::monitor::Monitor;
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// Continuation is not pinned.
pub(super) const PINNED_NONE: i32 = 0;
/// Continuation is pinned by `Continuation.pin()`.
pub(super) const PINNED_CRITICAL_SECTION: i32 = 2;
/// Continuation is pinned by a native/re-entrant or JIT frame.
pub(super) const PINNED_NATIVE: i32 = 3;
/// Continuation is pinned by a held object monitor (JDK < 24).
pub(super) const PINNED_MONITOR: i32 = 4;

/// `java.lang.VirtualThread` state constants (JDK 25).
const VT_STATE_RUNNING: i32 = 2;
const VT_STATE_BLOCKING: i32 = 12;
const VT_STATE_WAITING: i32 = 15;
const VT_STATE_TIMED_WAITING: i32 = 17;

/// Pending monitor re-acquisition after a JDK 25 virtual thread unmounts in `Object.wait0`.
#[derive(Debug)]
pub(super) struct PendingWaitReacquire {
    pub(super) monitor: Arc<Monitor>,
    pub(super) saved_count: usize,
    pub(super) logical_id: u64,
    pub(super) wait_instruction_index: Option<usize>,
}

/// Active continuation mounted on a carrier `Thread`.
#[derive(Debug)]
pub(super) struct MountedContinuation {
    pub(super) cont_id: i64,
    pub(super) cont_object: Value,
    pub(super) scope_object: Value,
    pub(super) entry_depth: usize,
    pub(super) native_reentry_depth_at_entry: usize,
    pub(super) monitor_checkpoint: u64,
    pub(super) is_virtual_thread: bool,
    pub(super) pending_wait_reacquire: Option<PendingWaitReacquire>,
}

/// Frozen continuation state parked off the carrier's `JavaStack`.
#[derive(Debug)]
struct FrozenContinuation {
    entries: Vec<StackEntry>,
    held_explicit_monitors: Vec<HeldMonitor>,
    pending_wait_reacquire: Option<PendingWaitReacquire>,
}

/// Per-VM registry storing frozen continuations keyed by the `Continuation` object handle.
#[derive(Debug, Default)]
pub(super) struct ContinuationRegistry {
    frozen: parking_lot::Mutex<AHashMap<i64, FrozenContinuation>>,
}

impl ContinuationRegistry {
    fn for_vm(vm: &VM) -> Result<Arc<Self>> {
        vm.resource_manager().get_or_init(Self::default)
    }

    fn insert(&self, cont_id: i64, state: FrozenContinuation) {
        self.frozen.lock().insert(cont_id, state);
    }

    fn take(&self, cont_id: i64) -> Option<FrozenContinuation> {
        self.frozen.lock().remove(&cont_id)
    }

    fn remove(&self, cont_id: i64) {
        self.frozen.lock().remove(&cont_id);
    }

    fn frames(&self, cont_id: i64) -> Vec<Arc<Frame>> {
        let guard = self.frozen.lock();
        let Some(frozen) = guard.get(&cont_id) else {
            return Vec::new();
        };
        frozen
            .entries
            .iter()
            .map(|entry| entry.frame.clone())
            .collect()
    }

    fn clear(&self) {
        self.frozen.lock().clear();
    }
}

/// Release all GC roots held in frozen continuations during VM shutdown.
pub(crate) fn clear_registry(vm: &VM) {
    if let Ok(registry) = ContinuationRegistry::for_vm(vm) {
        registry.clear();
    }
}

fn object_handle(value: &Value) -> Option<i64> {
    match value {
        Value::Object(Some(reference)) => {
            let id = reference.as_handle_i64();
            (id != 0).then_some(id)
        }
        _ => None,
    }
}

/// RAII guard for a mounted continuation on a carrier `Thread`.
struct ContinuationBoundary<'a> {
    thread: &'a Thread,
    depth: usize,
    monitor_checkpoint: u64,
    completed: bool,
}

impl Drop for ContinuationBoundary<'_> {
    fn drop(&mut self) {
        let _ = self.thread.mounted_continuations.write().pop();
        if !self.completed {
            while self.thread.stack.read().entries.len() > self.depth {
                let _ = self.thread.pop_frame();
            }
            self.thread
                .explicit_monitors
                .cancel_since(self.monitor_checkpoint);
        }
    }
}

impl Thread {
    /// Returns `true` if this carrier thread currently has any continuation mounted.
    #[inline]
    pub(crate) fn has_mounted_continuation(&self) -> bool {
        !self.mounted_continuations.read().is_empty()
    }

    /// Returns the `entry_depth` of the innermost mounted virtual-thread continuation, if any.
    pub(super) fn innermost_virtual_thread_entry_depth(&self) -> Option<usize> {
        self.mounted_continuations
            .read()
            .iter()
            .rev()
            .find(|mounted| mounted.is_virtual_thread)
            .map(|mounted| mounted.entry_depth)
    }

    /// Compute the pinned reason code for a slice of the stack bounded by `entry_depth`,
    /// `native_reentry_depth_at_entry`, and `monitor_checkpoint`.
    fn pinned_reason_for_boundary(
        &self,
        entry_depth: usize,
        native_reentry_depth_at_entry: usize,
        monitor_checkpoint: u64,
    ) -> i32 {
        if self.pin_count.load(Ordering::Acquire) > 0 {
            return PINNED_CRITICAL_SECTION;
        }
        let monitors_pin = self
            .vm()
            .map_or(true, |vm| vm.java_major_version() < JAVA_24.java());
        let stack = self.stack.read();
        if stack.native_reentry_depth > native_reentry_depth_at_entry {
            return PINNED_NATIVE;
        }
        let entries = stack.entries.get(entry_depth..).unwrap_or(&[]);
        if entries.iter().any(|entry| entry.is_jit) {
            return PINNED_NATIVE;
        }
        if monitors_pin
            && (entries.iter().any(|entry| entry.monitor.is_held())
                || self.explicit_monitors.has_held_since(monitor_checkpoint))
        {
            return PINNED_MONITOR;
        }
        PINNED_NONE
    }

    /// Returns `true` if the currently executing thread is an unpinned JDK 25+ virtual thread that
    /// may unmount on monitor contention or `Object.wait0`.
    pub(super) fn can_preempt_virtual_thread(&self) -> bool {
        let Ok(vm) = self.vm() else {
            return false;
        };
        if vm.java_major_version() < JAVA_24.java() {
            return false;
        }
        let boundary = {
            let mounted = self.mounted_continuations.read();
            let Some(innermost) = mounted.last() else {
                return false;
            };
            if !innermost.is_virtual_thread {
                return false;
            }
            (
                innermost.entry_depth,
                innermost.native_reentry_depth_at_entry,
                innermost.monitor_checkpoint,
            )
        };
        self.pinned_reason_for_boundary(boundary.0, boundary.1, boundary.2) == PINNED_NONE
    }

    /// Attempt to preempt the current JDK 25 virtual thread when a monitor acquisition contends.
    ///
    /// Returns:
    /// - `Ok(true)` if the monitor was acquired on the post-enqueue retry (caller now owns it).
    /// - `Ok(false)` if preemption is not applicable (caller should block the carrier thread).
    /// - `Err(Error::ContinuationPreempt { advance_void_call: false })` if the virtual thread was
    ///   transitioned to `BLOCKING` and registered on the monitor so the trampoline should freeze.
    pub(super) async fn try_preempt_for_monitor(&self, monitor: &Arc<Monitor>) -> Result<bool> {
        if !self.can_preempt_virtual_thread() {
            return Ok(false);
        }
        let vt = self.java_object().await;
        if let Ok(mut obj) = vt.as_object_mut() {
            let _ = obj.set_value("state", Value::Int(VT_STATE_BLOCKING));
        }
        monitor.enqueue_vt_entry_waiter(vt.clone());
        if monitor.try_acquire_after_enqueue(self.logical_thread_id())? {
            if let Ok(mut obj) = vt.as_object_mut() {
                let _ = obj.set_value("state", Value::Int(VT_STATE_RUNNING));
            }
            return Ok(true);
        }
        Err(crate::Error::ContinuationPreempt {
            advance_void_call: false,
        })
    }

    /// Attempt to unmount the current JDK 25 virtual thread for `Object.wait0(long millis)`.
    pub(super) async fn try_unmount_for_wait(
        &self,
        monitor: Arc<Monitor>,
        millis: i64,
    ) -> Result<bool> {
        if !self.can_preempt_virtual_thread() {
            return Ok(false);
        }
        let logical_id = self.logical_thread_id();
        if !monitor.is_owned_by(logical_id) {
            return Err(JavaError::IllegalMonitorStateException(
                "Current thread does not own the monitor".into(),
            )
            .into());
        }
        let vt = self.java_object().await;
        let already_interrupted = vt
            .as_object_ref()
            .ok()
            .and_then(|obj| obj.value("interrupted").ok())
            .and_then(|v| v.as_bool().ok())
            .unwrap_or(false);
        if already_interrupted {
            let _ = self.is_interrupted(true);
            return Err(
                JavaError::InterruptedException("Thread interrupted while waiting".into()).into(),
            );
        }

        let target_state = if millis == 0 {
            VT_STATE_WAITING
        } else {
            VT_STATE_TIMED_WAITING
        };
        {
            let mut obj = vt.as_object_mut()?;
            let _ = obj.set_value("notified", Value::from(false));
            if millis > 0 {
                let _ = obj.set_value("timeout", Value::Long(millis));
            }
            let _ = obj.set_value("state", Value::Int(target_state));
        }
        let saved_count = monitor.release_for_wait_vt(logical_id, vt)?;
        let wait_instruction_index = self
            .stack
            .read()
            .entries
            .last()
            .map(|entry| entry.frame.instruction_index_raw())
            .filter(|&idx| idx != usize::MAX);
        if let Some(mounted) = self.mounted_continuations.write().last_mut() {
            mounted.pending_wait_reacquire = Some(PendingWaitReacquire {
                monitor,
                saved_count,
                logical_id,
                wait_instruction_index,
            });
        }
        Err(crate::Error::ContinuationPreempt {
            advance_void_call: true,
        })
    }

    /// Pin the current carrier thread (`Continuation.pin()`).
    pub(super) fn continuation_pin(&self) -> Result<()> {
        self.pin_count
            .try_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                count.checked_add(1)
            })
            .map_err(|_| InternalError("Continuation pin count overflow".to_string()))?;
        Ok(())
    }

    /// Unpin the current carrier thread (`Continuation.unpin()`).
    pub(super) fn continuation_unpin(&self) -> Result<()> {
        if self
            .pin_count
            .try_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                count.checked_sub(1)
            })
            .is_err()
        {
            if self.mounted_continuations.read().is_empty() {
                return Ok(());
            }
            return Err(JavaError::IllegalStateException("pin underflow".to_string()).into());
        }
        Ok(())
    }

    /// Query pinned status up to `scope` (`Continuation.isPinned0(ContinuationScope)`).
    pub(super) fn continuation_is_pinned(&self, scope: &Value) -> i32 {
        let scope_id = object_handle(scope);
        let boundary = {
            let mounted = self.mounted_continuations.read();
            if mounted.is_empty() {
                return PINNED_NONE;
            }
            let target = if let Some(target_scope_id) = scope_id {
                mounted
                    .iter()
                    .rev()
                    .find(|entry| object_handle(&entry.scope_object) == Some(target_scope_id))
                    .or_else(|| mounted.first())
            } else {
                mounted.last()
            };
            let Some(entry) = target else {
                return PINNED_NONE;
            };
            (
                entry.entry_depth,
                entry.native_reentry_depth_at_entry,
                entry.monitor_checkpoint,
            )
        };
        self.pinned_reason_for_boundary(boundary.0, boundary.1, boundary.2)
    }

    /// Attempt to yield the innermost mounted continuation (`Continuation.doYield()I`).
    pub(super) fn continuation_do_yield(&self) -> Result<i32> {
        let boundary = {
            let mounted = self.mounted_continuations.read();
            let Some(innermost) = mounted.last() else {
                return Err(JavaError::IllegalStateException(
                    "No continuation is mounted on the current thread".to_string(),
                )
                .into());
            };
            (
                innermost.entry_depth,
                innermost.native_reentry_depth_at_entry,
                innermost.monitor_checkpoint,
            )
        };
        let reason = self.pinned_reason_for_boundary(boundary.0, boundary.1, boundary.2);
        if reason != PINNED_NONE {
            return Ok(reason);
        }
        Err(crate::Error::ContinuationYield)
    }

    /// Freeze the innermost mounted continuation's frames off `JavaStack` into `ContinuationRegistry`
    /// and update `Continuation.tail` (`StackChunk`) so `isStarted() == true && isEmpty() == false`.
    pub(super) async fn freeze_innermost_continuation(&self) -> Result<()> {
        let vm = self.vm()?;
        let gc = vm.garbage_collector();
        let (cont_id, cont_object, entry_depth, monitor_checkpoint, pending_wait_reacquire) = {
            let mut mounted = self.mounted_continuations.write();
            let innermost = mounted.last_mut().ok_or_else(|| {
                InternalError("Cannot freeze continuation: none mounted".to_string())
            })?;
            (
                innermost.cont_id,
                innermost.cont_object.clone(),
                innermost.entry_depth,
                innermost.monitor_checkpoint,
                innermost.pending_wait_reacquire.take(),
            )
        };

        let frozen_entries: Vec<StackEntry> = {
            let mut stack = self.stack.write();
            if entry_depth > stack.entries.len() {
                return Err(InternalError(
                    "Continuation entry depth exceeds Java stack length".to_string(),
                ));
            }
            if let Some(slice) = stack.entries.get_mut(entry_depth..) {
                for entry in slice {
                    if let Some(state) = &mut entry.state {
                        state.pin(gc);
                    }
                }
            }
            let drained: Vec<StackEntry> = stack.entries.drain(entry_depth..).collect();
            let drained_slots: usize = drained.iter().map(|entry| entry.slots).sum();
            stack.used_slots = stack.used_slots.saturating_sub(drained_slots);
            drained
        };

        let held_explicit_monitors = self.explicit_monitors.detach_since(monitor_checkpoint, gc);
        let frame_count = i32::try_from(frozen_entries.len().max(1)).unwrap_or(1);

        // Ensure `cont.tail` is a non-empty `jdk.internal.vm.StackChunk` (`sp = 0`, `bottom = count`).
        let existing_tail = cont_object
            .as_object_ref()
            .ok()
            .and_then(|obj| obj.value("tail").ok())
            .filter(|v| !v.is_null());
        let chunk = if let Some(tail) = existing_tail {
            tail
        } else {
            let chunk_class = self.class("jdk/internal/vm/StackChunk").await?;
            let chunk_obj = Object::new_in_async(gc, chunk_class).await?;
            Value::try_from_object_async(gc, chunk_obj).await?
        };
        {
            let mut chunk_mut = chunk.as_object_mut()?;
            chunk_mut.set_value("size", Value::Int(frame_count))?;
            chunk_mut.set_value("sp", Value::Int(0))?;
            chunk_mut.set_value("bottom", Value::Int(frame_count))?;
        }
        {
            let mut cont_mut = cont_object.as_object_mut()?;
            cont_mut.set_value("tail", chunk)?;
        }

        let registry = ContinuationRegistry::for_vm(&vm)?;
        registry.insert(
            cont_id,
            FrozenContinuation {
                entries: frozen_entries,
                held_explicit_monitors,
                pending_wait_reacquire,
            },
        );
        Ok(())
    }

    /// Enter or resume a continuation (`Continuation.enterSpecial(Continuation, boolean, boolean)`).
    #[expect(
        clippy::too_many_lines,
        reason = "enterSpecial coordinates fresh entry, thaw/rebind, pending monitor reacquire, and yield boundaries"
    )]
    pub(super) async fn continuation_enter_special(
        &self,
        continuation: Value,
        is_continue: bool,
        is_virtual_thread: bool,
    ) -> Result<()> {
        let cont_id = object_handle(&continuation)
            .ok_or_else(|| JavaError::NullPointerException(Some("continuation is null".into())))?;
        let scope_object = continuation
            .as_object_ref()?
            .value("scope")
            .unwrap_or_else(|_| Value::null());
        let vm = self.vm()?;
        let registry = ContinuationRegistry::for_vm(&vm)?;

        let (entry_depth, native_reentry_depth_at_entry) = {
            let stack = self.stack.read();
            (stack.entries.len(), stack.native_reentry_depth)
        };
        let monitor_checkpoint = self.explicit_monitors.checkpoint();

        self.mounted_continuations
            .write()
            .push(MountedContinuation {
                cont_id,
                cont_object: continuation.clone(),
                scope_object,
                entry_depth,
                native_reentry_depth_at_entry,
                monitor_checkpoint,
                is_virtual_thread,
                pending_wait_reacquire: None,
            });
        let mut boundary = ContinuationBoundary {
            thread: self,
            depth: entry_depth,
            monitor_checkpoint,
            completed: false,
        };

        let result = if is_continue {
            let Some(mut frozen) = registry.take(cont_id) else {
                boundary.completed = true;
                return Err(JavaError::IllegalStateException(
                    "Continuation has no frozen frames".to_string(),
                )
                .into());
            };

            // Mark `cont.tail` empty (`sp = bottom`) while executing so `Continuation.finish()`
            // observes `isEmpty() == true`.
            if let Ok(tail) = continuation.as_object_ref()?.value("tail")
                && !tail.is_null()
                && let Ok(mut chunk) = tail.as_object_mut()
            {
                let bottom = chunk.value("bottom").and_then(|v| v.as_i32()).unwrap_or(0);
                let _ = chunk.set_value("sp", Value::Int(bottom));
            }

            let gc = vm.garbage_collector();
            let mut unpinned_roots = Vec::new();
            {
                let mut stack = self.stack.write();
                for entry in &mut frozen.entries {
                    Frame::rebind_thread(&mut entry.frame, &self.thread);
                    if self.gc_context.is_some()
                        && let Some(state) = &mut entry.state
                    {
                        unpinned_roots.push(state.unpin_for_sync(gc));
                    }
                    stack.used_slots = stack.used_slots.saturating_add(entry.slots);
                }
                stack.entries.extend(frozen.entries);
            }
            drop(unpinned_roots);
            self.explicit_monitors
                .reattach(frozen.held_explicit_monitors);

            // Handle pending JDK 25 `Object.wait0` monitor re-acquisition before resuming bytecode.
            if let Some(pending) = frozen.pending_wait_reacquire {
                if !pending
                    .monitor
                    .try_acquire_with_count(pending.logical_id, pending.saved_count)?
                {
                    let vt = self.java_object().await;
                    if let Ok(mut obj) = vt.as_object_mut() {
                        let _ = obj.set_value("state", Value::Int(VT_STATE_BLOCKING));
                    }
                    pending.monitor.enqueue_vt_entry_waiter(vt.clone());
                    if !pending
                        .monitor
                        .try_acquire_with_count(pending.logical_id, pending.saved_count)?
                    {
                        if let Some(mounted) = self.mounted_continuations.write().last_mut() {
                            mounted.pending_wait_reacquire = Some(pending);
                        }
                        self.freeze_innermost_continuation().await?;
                        boundary.completed = true;
                        return Ok(());
                    }
                    if let Ok(mut obj) = vt.as_object_mut() {
                        let _ = obj.set_value("state", Value::Int(VT_STATE_RUNNING));
                    }
                }

                // Monitor re-acquired; check if interrupted while waiting.
                let vt = self.java_object().await;
                let interrupted = vt
                    .as_object_ref()
                    .ok()
                    .and_then(|obj| obj.value("interrupted").ok())
                    .and_then(|v| v.as_bool().ok())
                    .unwrap_or(false);
                if interrupted {
                    let _ = self.is_interrupted(true);
                    // Rewind top frame cursor back onto the exact `invokevirtual wait0`
                    // instruction boundary (never `pc - 1` byte offset, which would point into
                    // the middle of the 3-byte instruction and set `instruction_index = usize::MAX`)
                    // so `Object.wait(long)`'s exception table catches `InterruptedException` and
                    // stack traces observe a valid BCI.
                    {
                        let stack = self.stack.read();
                        if let Some(top) = stack.entries.last() {
                            if let Some(idx) = pending.wait_instruction_index {
                                top.frame.set_instruction_index(idx);
                            } else {
                                top.frame.rewind_one_instruction();
                            }
                        }
                    }
                    if let Err(error) = Box::pin(
                        self.propagate_error(
                            entry_depth,
                            JavaError::InterruptedException(
                                "Thread interrupted while waiting".to_string(),
                            )
                            .into(),
                            false,
                        ),
                    )
                    .await
                    {
                        boundary.completed = true;
                        registry.remove(cont_id);
                        return Err(error);
                    }
                }
            }

            Box::pin(self.run_interpreter(entry_depth)).await
        } else {
            let cont_class = self.class("jdk/internal/vm/Continuation").await?;
            let enter_method =
                cont_class.try_get_method("enter", "(Ljdk/internal/vm/Continuation;Z)V")?;
            let call = MethodCall {
                intrinsic: crate::frame::IntrinsicBinding::Unresolved,
                class: cont_class,
                method: enter_method,
                parameters: CallParameters::Owned(vec![continuation, Value::from(false)]),
                has_return_type: false,
            };
            match Box::pin(self.dispatch_method(call, None)).await {
                Ok(DispatchResult::FramePushed) => {
                    Box::pin(self.run_interpreter(entry_depth)).await
                }
                Ok(DispatchResult::Completed(value)) => Ok(value),
                Err(error) => Err(error),
            }
        };

        boundary.completed = true;
        match result {
            Ok(_) => {
                registry.remove(cont_id);
                Ok(())
            }
            Err(crate::Error::ContinuationYield | crate::Error::ContinuationPreempt { .. }) => {
                Ok(())
            }
            Err(error) => {
                registry.remove(cont_id);
                Err(error)
            }
        }
    }

    /// Return the frozen frames of an unmounted `Continuation`, bottom-to-top.
    pub(super) fn continuation_frames(&self, continuation: &Value) -> Result<Vec<Arc<Frame>>> {
        let Some(cont_id) = object_handle(continuation) else {
            return Ok(Vec::new());
        };
        let vm = self.vm()?;
        let registry = ContinuationRegistry::for_vm(&vm)?;
        Ok(registry.frames(cont_id))
    }

    /// Return frames of this thread bounded by `scope` (or the innermost virtual-thread
    /// continuation when `scope` is `None`), bottom-to-top.
    pub(super) fn frames_for_current_continuation(&self, scope: Option<&Value>) -> Vec<Arc<Frame>> {
        let start_depth = {
            let mounted = self.mounted_continuations.read();
            if let Some(scope_val) = scope
                && let Some(scope_id) = object_handle(scope_val)
            {
                mounted
                    .iter()
                    .rev()
                    .find(|entry| object_handle(&entry.scope_object) == Some(scope_id))
                    .map_or(0, |entry| entry.entry_depth)
            } else {
                mounted
                    .iter()
                    .rev()
                    .find(|entry| entry.is_virtual_thread)
                    .map_or(0, |entry| entry.entry_depth)
            }
        };
        let stack = self.stack.read();
        stack.frames_materialized_from(&self.thread, start_depth)
    }

    /// Synchronously captures raw `(Class, Method, program_counter)` frames bounded by the
    /// innermost virtual-thread continuation without allocating `Arc<Frame>` wrappers.
    ///
    /// Uses `try_read()` on `self.stack` so it can never self-deadlock if invoked while the
    /// current thread already holds a write guard on `self.stack`.
    #[expect(
        clippy::type_complexity,
        reason = "compact raw (Class, Method, pc) frame tuple for zero-Arc backtrace capture"
    )]
    pub(super) fn capture_backtrace_frames_sync(
        &self,
    ) -> Option<
        Vec<(
            Arc<ristretto_classloader::Class>,
            Arc<ristretto_classloader::Method>,
            usize,
        )>,
    > {
        let start_depth = {
            let mounted = self.mounted_continuations.read();
            mounted
                .iter()
                .rev()
                .find(|entry| entry.is_virtual_thread)
                .map_or(0, |entry| entry.entry_depth)
        };
        let stack = self.stack.try_read()?;
        Some(stack.frames_raw_from(start_depth))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classloader::Reference;

    #[expect(
        clippy::too_many_lines,
        reason = "covers continuation pin, yield, freeze, preempt, wait-unmount, and registry paths"
    )]
    #[tokio::test]
    async fn test_continuation_pin_yield_freeze_preempt_and_registry() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();

        // Unmounted defaults
        assert!(!thread.has_mounted_continuation());
        assert!(thread.innermost_virtual_thread_entry_depth().is_none());
        assert!(!thread.can_preempt_virtual_thread());
        assert_eq!(
            thread.continuation_is_pinned(&Value::Object(None)),
            PINNED_NONE
        );
        assert!(thread.continuation_do_yield().is_err());
        assert!(thread.continuation_frames(&Value::Object(None))?.is_empty());
        assert!(thread.frames_for_current_continuation(None).is_empty());

        // Pin / unpin including empty underflow (returns Ok when no continuation mounted)
        thread.continuation_unpin()?;
        thread.continuation_pin()?;
        thread.continuation_unpin()?;

        // try_preempt_for_monitor & try_unmount_for_wait when not in virtual thread
        let mon = Arc::new(Monitor::new());
        assert!(!thread.try_preempt_for_monitor(&mon).await?);
        assert!(!thread.try_unmount_for_wait(Arc::clone(&mon), 0).await?);

        // Null continuation & missing frozen frames in continuation_enter_special
        assert!(
            thread
                .continuation_enter_special(Value::Object(None), false, false)
                .await
                .is_err()
        );
        let scope1 = thread
            .object("java/lang/Object", "", &[] as &[Value])
            .await?;
        let scope2 = thread
            .object("java/lang/Object", "", &[] as &[Value])
            .await?;
        let cont_cls = thread.class("jdk/internal/vm/Continuation").await?;
        let cont_obj =
            Value::try_from_object_async(gc, Object::new_in_async(gc, cont_cls).await?).await?;
        {
            let mut c = cont_obj.as_object_mut()?;
            let _ = c.set_value("scope", scope1.clone());
        }
        assert!(
            thread
                .continuation_enter_special(cont_obj.clone(), true, false)
                .await
                .is_err()
        );

        // Mount a virtual-thread continuation manually to exercise pinning, frames, preemption, wait, and freeze
        let cont_id = object_handle(&cont_obj).expect("cont handle");
        let entry_depth = thread.stack.read().entries.len();
        let monitor_checkpoint = thread.explicit_monitors.checkpoint();
        thread
            .mounted_continuations
            .write()
            .push(MountedContinuation {
                cont_id,
                cont_object: cont_obj.clone(),
                scope_object: scope1.clone(),
                entry_depth,
                native_reentry_depth_at_entry: 0,
                monitor_checkpoint,
                is_virtual_thread: true,
                pending_wait_reacquire: None,
            });
        assert!(thread.has_mounted_continuation());
        assert_eq!(
            thread.innermost_virtual_thread_entry_depth(),
            Some(entry_depth)
        );
        assert!(thread.can_preempt_virtual_thread());

        // continuation_is_pinned with matching scope, non-matching scope, and null scope
        assert_eq!(thread.continuation_is_pinned(&scope1), PINNED_NONE);
        assert_eq!(thread.continuation_is_pinned(&scope2), PINNED_NONE);
        assert_eq!(
            thread.continuation_is_pinned(&Value::Object(None)),
            PINNED_NONE
        );
        assert!(matches!(
            thread.continuation_do_yield(),
            Err(crate::Error::ContinuationYield)
        ));

        // Pin via critical section -> PINNED_CRITICAL_SECTION; unpin underflow when mounted -> Err
        thread.continuation_pin()?;
        assert_eq!(
            thread.continuation_is_pinned(&scope1),
            PINNED_CRITICAL_SECTION
        );
        assert_eq!(thread.continuation_do_yield()?, PINNED_CRITICAL_SECTION);
        thread.continuation_unpin()?;
        assert!(thread.continuation_unpin().is_err());

        // Pin via native reentry depth and via JIT frame
        {
            let mut stack = thread.stack.write();
            stack.native_reentry_depth = 1;
        }
        assert_eq!(thread.continuation_is_pinned(&scope1), PINNED_NATIVE);
        {
            let mut stack = thread.stack.write();
            stack.native_reentry_depth = 0;
        }

        // Push a synthetic frame so freeze_innermost_continuation & frames_for_current_continuation observe frames
        let obj_cls = thread.class("java/lang/Object").await?;
        let to_str = obj_cls.try_get_method("toString", "()Ljava/lang/String;")?;
        let synth_frame = Arc::new(Frame::new(&Arc::downgrade(&thread), &obj_cls, &to_str));
        {
            let mut stack = thread.stack.write();
            stack.push_jit(
                synth_frame.clone(),
                false,
                crate::thread::MonitorGuard::default(),
            )?;
        }
        assert_eq!(thread.continuation_is_pinned(&scope1), PINNED_NATIVE);
        assert!(
            !thread
                .frames_for_current_continuation(Some(&scope1))
                .is_empty()
        );
        assert!(!thread.frames_for_current_continuation(None).is_empty());
        {
            let mut stack = thread.stack.write();
            if let Some(last) = stack.entries.last_mut() {
                last.is_jit = false;
            }
        }

        // Attach a synthetic VirtualThread-like object with state/interrupted/notified/timeout fields
        // so try_preempt_for_monitor & try_unmount_for_wait mutate all fields without running VT.<clinit>.
        let mut vt_cp = ristretto_classfile::ConstantPool::default();
        let vt_this = vt_cp.add_class("SyntheticVt")?;
        let vt_super = vt_cp.add_class("java/lang/Object")?;
        let mk_field = |cp: &mut ristretto_classfile::ConstantPool<'_>,
                        name: &str,
                        desc: &str,
                        ft: ristretto_classfile::FieldType|
         -> Result<ristretto_classfile::Field> {
            Ok(ristretto_classfile::Field {
                access_flags: ristretto_classfile::FieldAccessFlags::PUBLIC,
                name_index: cp.add_utf8(name)?,
                descriptor_index: cp.add_utf8(desc)?,
                field_type: ft,
                attributes: Vec::new(),
            })
        };
        let vt_fields = vec![
            mk_field(
                &mut vt_cp,
                "state",
                "I",
                ristretto_classfile::FieldType::Base(ristretto_classfile::BaseType::Int),
            )?,
            mk_field(
                &mut vt_cp,
                "interrupted",
                "Z",
                ristretto_classfile::FieldType::Base(ristretto_classfile::BaseType::Boolean),
            )?,
            mk_field(
                &mut vt_cp,
                "notified",
                "Z",
                ristretto_classfile::FieldType::Base(ristretto_classfile::BaseType::Boolean),
            )?,
            mk_field(
                &mut vt_cp,
                "timeout",
                "J",
                ristretto_classfile::FieldType::Base(ristretto_classfile::BaseType::Long),
            )?,
        ];
        let vt_cls = ristretto_classloader::Class::from(
            None,
            ristretto_classfile::ClassFile {
                constant_pool: vt_cp,
                this_class: vt_this,
                super_class: vt_super,
                fields: vt_fields,
                ..Default::default()
            },
        )?;
        vt_cls.set_parent(Some(obj_cls.clone()))?;
        vt_cls.finalize_field_layout()?;
        let vt_obj =
            Value::try_from_object_async(gc, Object::new_in_async(gc, vt_cls).await?).await?;
        thread.set_java_object(vt_obj.clone()).await;

        // try_preempt_for_monitor: uncontended acquire retry (returns Ok(true)) & contended (returns ContinuationPreempt)
        let vt_mon = Arc::new(Monitor::new());
        assert!(thread.try_preempt_for_monitor(&vt_mon).await?);
        let _ = vt_mon.release(thread.logical_thread_id());
        assert!(vt_mon.try_acquire(999_999)?);
        assert!(matches!(
            thread.try_preempt_for_monitor(&vt_mon).await,
            Err(crate::Error::ContinuationPreempt {
                advance_void_call: false
            })
        ));
        let _ = vt_mon.release(999_999);

        // try_unmount_for_wait: not owned -> IllegalMonitorStateException, interrupted -> InterruptedException,
        // owned untimed & timed -> ContinuationPreempt
        let wait_mon = Arc::new(Monitor::new());
        assert!(
            thread
                .try_unmount_for_wait(Arc::clone(&wait_mon), 0)
                .await
                .is_err()
        );
        assert!(wait_mon.try_acquire(thread.logical_thread_id())?);
        if let Ok(mut o) = vt_obj.as_object_mut() {
            let _ = o.set_value("interrupted", Value::from(true));
        }
        assert!(
            thread
                .try_unmount_for_wait(Arc::clone(&wait_mon), 0)
                .await
                .is_err()
        );
        if let Ok(mut o) = vt_obj.as_object_mut() {
            let _ = o.set_value("interrupted", Value::from(false));
        }
        assert!(matches!(
            thread.try_unmount_for_wait(Arc::clone(&wait_mon), 0).await,
            Err(crate::Error::ContinuationPreempt {
                advance_void_call: true
            })
        ));
        assert!(wait_mon.try_acquire(thread.logical_thread_id())?);
        assert!(matches!(
            thread.try_unmount_for_wait(Arc::clone(&wait_mon), 10).await,
            Err(crate::Error::ContinuationPreempt {
                advance_void_call: true
            })
        ));

        // Freeze innermost continuation and inspect frozen frames via ContinuationRegistry
        thread.freeze_innermost_continuation().await?;
        let frozen_frames = thread.continuation_frames(&cont_obj)?;
        assert_eq!(frozen_frames.len(), 1);
        let _ = thread.mounted_continuations.write().pop();

        // Clear registry
        clear_registry(&vm);
        assert!(thread.continuation_frames(&cont_obj)?.is_empty());
        // `freeze_innermost_continuation` when no continuation is mounted returns InternalError.
        assert!(thread.freeze_innermost_continuation().await.is_err());

        // Exercise ContinuationBoundary drop rollback when completed == false
        {
            let _ref_keep = Value::new_object(gc, Reference::from(vec![1i8]));
            thread
                .mounted_continuations
                .write()
                .push(MountedContinuation {
                    cont_id: 123,
                    cont_object: cont_obj,
                    scope_object: scope1,
                    entry_depth,
                    native_reentry_depth_at_entry: 0,
                    monitor_checkpoint,
                    is_virtual_thread: false,
                    pending_wait_reacquire: None,
                });
            let _boundary = ContinuationBoundary {
                thread: &thread,
                depth: entry_depth,
                monitor_checkpoint,
                completed: false,
            };
        }
        assert!(!thread.has_mounted_continuation());
        Ok(())
    }
}
