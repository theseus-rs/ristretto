mod class_loading;
#[path = "continuation.rs"]
mod continuation;
mod debug;
mod execution;
#[path = "explicit_monitors.rs"]
mod explicit_monitors;
#[path = "instrumentation.rs"]
mod instrumentation;
#[cfg(all(test, any(not(target_family = "wasm"), target_os = "wasi")))]
#[path = "synchronized_method_tests.rs"]
mod synchronized_method_tests;
#[cfg(all(test, not(target_family = "wasm")))]
mod tests;
mod verification;

use crate::Error::InternalError;
use crate::JavaError::{RuntimeException, StackOverflowError};
use crate::configuration::{DEFAULT_MAX_JAVA_STACK_SIZE, JAVA_STACK_SLOT_SIZE};
use crate::field_ref_cache::FieldRefEntry;
use crate::flat_fast::AllocRefEntry;
use crate::frame::fast_dispatch::{InlineTargetKind, resolve_inline_call_target};
use crate::frame::{BatchExit, CallParameters, FrameState, MethodCall};
use crate::local_variables::FrameValue;
use crate::method_ref_cache::{InvokeKind, MethodRefEntry};
use crate::reference_cache::ClassReferences;
use crate::{Frame, Result, VM};
use continuation::MountedContinuation;
pub(crate) use continuation::clear_registry as clear_continuations;
use explicit_monitors::ExplicitMonitors;
use portable_atomic::AtomicU64;
use ristretto_classfile::{JavaStr, MethodAccessFlags};
use ristretto_classloader::{Class, Method, Value};
use ristretto_gc::GarbageCollector;
use ristretto_types::native_memory::ScopedAccess;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use tokio::sync::{Notify, RwLock};
use tokio::time::{Instant, timeout_at};

const STACK_OVERFLOW_RESERVE_SLOTS: usize = 1_024;

/// Number of bytecodes to dispatch before yielding to the Tokio runtime.
#[cfg(target_family = "wasm")]
const INSTRUCTION_YIELD_COUNT: u32 = 16_384;
/// Number of bytecodes to dispatch before yielding to the Tokio runtime.
#[cfg(not(target_family = "wasm"))]
const INSTRUCTION_YIELD_COUNT: u32 = 4096;

/// Account locally while synchronous dispatch owns execution. Commit before any suspension,
/// method call, exception handling or return, so reentrant Java execution sees the current count.
#[derive(Debug)]
pub(crate) struct InstructionBudget<'a> {
    thread: &'a Thread,
    remaining: u32,
    consumed: u32,
}

impl InstructionBudget<'_> {
    /// Remaining bytecodes before this thread must yield to the Tokio runtime.
    #[inline]
    #[must_use]
    pub(crate) const fn remaining(&self) -> usize {
        self.remaining as usize
    }

    /// Account for `count` executed bytecodes in bulk.
    #[inline]
    pub(crate) fn consume(&mut self, count: usize) {
        let count = u32::try_from(count).unwrap_or(u32::MAX);
        self.consumed = self.consumed.saturating_add(count);
        self.remaining = self.remaining.saturating_sub(count);
    }

    /// The caller must stop dispatch when this returns true, before executing that bytecode.
    #[inline]
    #[must_use]
    pub(crate) fn record(&mut self) -> bool {
        self.consumed += 1;
        self.remaining -= 1;
        self.remaining == 0
    }
}

impl Drop for InstructionBudget<'_> {
    fn drop(&mut self) {
        if self.consumed != 0 {
            self.thread
                .instruction_yield_count
                .fetch_add(self.consumed, Ordering::Relaxed);
        }
    }
}

/// Ordinary frames pay only for the optional pointer. A synchronized method
/// keeps its receiver or class mirror rooted until after monitor release.
#[derive(Debug, Default)]
pub(crate) struct MonitorGuard(Option<Box<MethodMonitor>>);

#[derive(Debug)]
struct MethodMonitor {
    monitor_id: i64,
    monitor: Arc<ristretto_types::monitor::Monitor>,
    thread_id: u64,
    released: bool,
    object: Value,
}

impl MonitorGuard {
    pub(crate) fn held(
        monitor_id: i64,
        monitor: Arc<ristretto_types::monitor::Monitor>,
        thread_id: u64,
        object: Value,
    ) -> Self {
        Self(Some(Box::new(MethodMonitor {
            monitor_id,
            monitor,
            thread_id,
            released: false,
            object,
        })))
    }

    fn monitor_info(&self) -> Option<(i64, Value)> {
        self.0
            .as_ref()
            .filter(|m| !m.released)
            .map(|m| (m.monitor_id, m.object.clone()))
    }

    fn is_held(&self) -> bool {
        self.0.is_some()
    }

    fn release(&mut self) -> Result<()> {
        if let Some(mut held) = self.0.take() {
            held.released = true;
            if let Value::Object(Some(obj)) = &held.object {
                held.monitor.release_and_try_deflate(held.thread_id, || {
                    obj.try_deflate_monitor_sync();
                })?;
            } else {
                held.monitor.release(held.thread_id)?;
            }
        }
        Ok(())
    }
}

impl Drop for MethodMonitor {
    fn drop(&mut self) {
        if !self.released {
            if let Value::Object(Some(obj)) = &self.object {
                let _ = self.monitor.release_and_try_deflate(self.thread_id, || {
                    obj.try_deflate_monitor_sync();
                });
            } else {
                let _ = self.monitor.release(self.thread_id);
            }
        }
    }
}

const CLASS_REF_SETS: usize = 64;
const CLASS_REF_SLOTS: usize = CLASS_REF_SETS * 2;
const CACHED_FRAME_SETS: usize = 64;
const CACHED_FRAME_SLOTS: usize = CACHED_FRAME_SETS * 2;

/// Result of completing an inline synchronous frame return.
#[derive(Debug)]
pub(crate) enum InlineReturnOutcome {
    /// Popped callee and pushed return value onto caller frame.
    ResumedCaller,
    /// Popped root frame of the current `Thread::execute` invocation.
    CompletedRoot(Option<Value>),
}

#[inline]
const fn ptr_set_base(ptr: usize) -> usize {
    let set = ((ptr as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 58) as u8;
    (set as usize) * 2
}

/// Cached constant-pool reference tables for one `(class, class_file)` pair on this thread.
#[derive(Debug)]
pub(crate) struct ClassRefBundle {
    pub(crate) class_file_ptr: usize,
    pub(crate) method_refs: Arc<ClassReferences<MethodRefEntry>>,
    pub(crate) field_refs: Arc<ClassReferences<FieldRefEntry>>,
    pub(crate) alloc_refs: Arc<ClassReferences<AllocRefEntry>>,
}

#[derive(Debug)]
struct ClassRefTable {
    epoch: u64,
    slots: [Option<ClassRefBundle>; CLASS_REF_SLOTS],
}

impl ClassRefTable {
    fn new() -> Self {
        Self {
            epoch: 0,
            slots: std::array::from_fn(|_| None),
        }
    }

    #[inline]
    fn sync_epoch(&mut self, vm_epoch: u64) {
        if self.epoch != vm_epoch {
            self.epoch = vm_epoch;
            for slot in &mut self.slots {
                *slot = None;
            }
        }
    }

    #[inline]
    fn ensure(&mut self, vm: &VM, class: &Arc<Class>, method: &Arc<Method>) -> usize {
        let cf_ptr = Frame::resolve_class_file_ptr(class, method);
        let base = ptr_set_base(cf_ptr);
        if let Some(Some(bundle)) = self.slots.get(base)
            && bundle.class_file_ptr == cf_ptr
            && !bundle.method_refs.is_invalidated()
        {
            return base;
        }
        let way1 = base + 1;
        if let Some(Some(bundle)) = self.slots.get(way1)
            && bundle.class_file_ptr == cf_ptr
            && !bundle.method_refs.is_invalidated()
        {
            return way1;
        }
        self.populate(base, cf_ptr, vm, class, method)
    }

    #[cold]
    #[inline(never)]
    fn populate(
        &mut self,
        base: usize,
        cf_ptr: usize,
        vm: &VM,
        class: &Arc<Class>,
        method: &Arc<Method>,
    ) -> usize {
        let method_cf = method.class_file();
        let bundle = ClassRefBundle {
            class_file_ptr: cf_ptr,
            method_refs: vm.method_ref_cache().for_class_file(class, method_cf),
            field_refs: vm.field_ref_cache().for_class_file(class, method_cf),
            alloc_refs: vm.alloc_ref_cache().for_class_file(class, method_cf),
        };
        let way1 = base + 1;
        // Prefer an empty or invalidated way; otherwise evict way1 and promote new entry into way0.
        if self
            .slots
            .get(base)
            .is_some_and(|s| s.as_ref().is_none_or(|b| b.method_refs.is_invalidated()))
        {
            if let Some(slot) = self.slots.get_mut(base) {
                *slot = Some(bundle);
            }
            return base;
        }
        if self
            .slots
            .get(way1)
            .is_some_and(|s| s.as_ref().is_none_or(|b| b.method_refs.is_invalidated()))
        {
            if let Some(slot) = self.slots.get_mut(way1) {
                *slot = Some(bundle);
            }
            return way1;
        }
        if let Some([s0, s1]) = self.slots.get_mut(base..=way1) {
            *s1 = s0.replace(bundle);
        }
        base
    }
}

#[derive(Debug)]
pub(crate) struct StackEntry {
    pub(crate) frame: Arc<Frame>,
    pub(crate) state: Option<FrameState>,
    slots: usize,
    has_return_type: bool,
    is_jit: bool,
    monitor: MonitorGuard,
    _scoped_access: Option<Arc<ScopedAccess>>,
    pop_frame_args: Option<Vec<Value>>,
}

impl StackEntry {
    #[inline]
    pub(crate) const fn has_held_monitor(&self) -> bool {
        self.monitor.0.is_some()
    }
}

/// A small, bounded cache retains both identities, including synthetic methods and loaders.
#[derive(Debug)]
struct InterpretedTarget {
    class: Arc<Class>,
    method: Arc<Method>,
}

#[derive(Debug)]
pub(crate) struct JavaStack {
    pub(crate) entries: Vec<StackEntry>,
    free_frames: Vec<Arc<Frame>>,
    cached_frames: [Option<Arc<Frame>>; CACHED_FRAME_SLOTS],
    cached_frame_count: usize,
    free_states: Vec<FrameState>,
    pooled_slots: usize,
    pub(crate) used_slots: usize,
    max_slots: usize,
    overflow_reserve_depth: usize,
    native_reentry_depth: usize,
    interpreted_targets: [Option<InterpretedTarget>; 64],
    class_refs: ClassRefTable,
    pub(crate) reg_window: crate::reg_vm::RegWindow,
}

impl JavaStack {
    fn new(max_slots: usize) -> Self {
        let entry_capacity = max_slots.saturating_add(STACK_OVERFLOW_RESERVE_SLOTS);
        Self {
            entries: Vec::with_capacity(entry_capacity),
            free_frames: Vec::new(),
            cached_frames: std::array::from_fn(|_| None),
            cached_frame_count: 0,
            free_states: Vec::new(),
            pooled_slots: 0,
            used_slots: 0,
            max_slots,
            overflow_reserve_depth: 0,
            native_reentry_depth: 0,
            interpreted_targets: std::array::from_fn(|_| None),
            class_refs: ClassRefTable::new(),
            reg_window: crate::reg_vm::RegWindow::default(),
        }
    }

    #[inline]
    pub(crate) fn sync_class_refs_epoch(&mut self, vm_epoch: u64) {
        self.class_refs.sync_epoch(vm_epoch);
    }

    #[inline]
    pub(crate) fn ensure_top_class_refs(&mut self, vm: &VM) -> Result<Option<usize>> {
        let top = self
            .entries
            .last()
            .ok_or_else(|| InternalError("Interpreter stack unexpectedly empty".to_owned()))?;
        if top.frame.class_file_ptr() == 0
            || !top
                .state
                .as_ref()
                .is_some_and(|s| s.stack.is_unpinned_sync() && s.locals.is_unpinned_sync())
        {
            return Ok(None);
        }
        Ok(Some(self.class_refs.ensure(
            vm,
            top.frame.class(),
            top.frame.method(),
        )))
    }

    #[inline]
    pub(crate) fn top_entry(&self) -> Option<&StackEntry> {
        self.entries.last()
    }

    #[inline]
    pub(crate) fn top_entry_and_refs_mut(
        &mut self,
        refs_slot: usize,
    ) -> Result<(&mut StackEntry, &ClassRefBundle)> {
        let entry = self
            .entries
            .last_mut()
            .ok_or_else(|| InternalError("Interpreter stack unexpectedly empty".to_owned()))?;
        let refs = self
            .class_refs
            .slots
            .get(refs_slot)
            .and_then(Option::as_ref)
            .ok_or_else(|| InternalError("Missing cached class references".to_owned()))?;
        Ok((entry, refs))
    }

    #[expect(
        clippy::too_many_arguments,
        clippy::too_many_lines,
        reason = "Disjoint-field borrowing on JavaStack performs zero-refcount inline call push"
    )]
    #[inline]
    pub(crate) fn push_inline_call(
        &mut self,
        thread: &Thread,
        vm: &VM,
        gc: &Arc<GarbageCollector>,
        refs_slot: usize,
        cp_idx: u16,
        invoke_kind: InvokeKind,
        target: InlineTargetKind,
        arg_count: usize,
        has_return_type: bool,
    ) -> Result<()> {
        let Some(bundle) = self
            .class_refs
            .slots
            .get(refs_slot)
            .and_then(Option::as_ref)
        else {
            return Err(InternalError("Missing cached class references".to_owned()));
        };
        let Some((class, method)) = resolve_inline_call_target(bundle, cp_idx, invoke_kind, target)
        else {
            return Err(InternalError(
                "Missing cached inline call target".to_owned(),
            ));
        };
        let slots = Frame::stack_slots_for(method)?;
        let max_locals = method.max_locals();
        let max_stack = method.max_stack();
        let has_wide_params = method.fast_code().has_wide_params;

        let reserve = if self.overflow_reserve_depth == 0 {
            0
        } else {
            STACK_OVERFLOW_RESERVE_SLOTS
        };
        let limit = self
            .max_slots
            .checked_add(reserve)
            .ok_or_else(|| InternalError("Java stack limit overflow".to_string()))?;
        let used_slots = self
            .used_slots
            .checked_add(slots)
            .ok_or_else(|| InternalError("Java stack slot count overflow".to_string()))?;
        if used_slots > limit {
            if self.overflow_reserve_depth == 0 {
                return Err(StackOverflowError(
                    [class.name(), ".", method.name(), method.descriptor()].concat(),
                )
                .into());
            }
            return Err(InternalError(
                "StackOverflowError emergency reserve exhausted".to_string(),
            ));
        }

        let mut state = self.free_states.pop().unwrap_or_default();
        self.pooled_slots -= state.capacity();
        if !state.stack.is_unpinned_sync() || !state.locals.is_unpinned_sync() {
            let _ = state.unpin_for_sync(gc);
        }
        state.stack.reset_unpinned(max_stack);

        let caller = self
            .entries
            .last_mut()
            .and_then(|e| e.state.as_mut())
            .ok_or_else(|| InternalError("Missing caller for inline stack arguments".to_owned()))?;
        let caller_sp = caller.stack.sp();
        let Some(arg_start) = caller_sp.checked_sub(arg_count) else {
            state.clear();
            let cap = state.capacity();
            self.pooled_slots += cap;
            self.free_states.push(state);
            return Err(crate::Error::OperandStackUnderflow);
        };
        let Some(args_slice) = caller.stack.raw_live_slice().get(arg_start..caller_sp) else {
            state.clear();
            let cap = state.capacity();
            self.pooled_slots += cap;
            self.free_states.push(state);
            return Err(crate::Error::OperandStackUnderflow);
        };
        let param_slots =
            state
                .locals
                .reset_from_slice_unpinned(args_slice, max_locals, has_wide_params);
        if param_slots > max_locals {
            state.clear();
            let cap = state.capacity();
            self.pooled_slots += cap;
            self.free_states.push(state);
            return Err(InternalError(format!(
                "Method parameters require {param_slots} local-variable slots, but {}.{}{} declares {max_locals}",
                class.name(),
                method.name(),
                method.descriptor(),
            )));
        }
        caller.stack.set_sp(arg_start);

        let frame = Self::take_frame_from_pools(
            &mut self.cached_frames,
            &mut self.cached_frame_count,
            &mut self.free_frames,
            &thread.thread,
            class,
            method,
        );
        #[cfg(feature = "execution-profile")]
        vm.execution_recorder.interpreted(class, method);
        #[cfg(not(feature = "execution-profile"))]
        let _ = vm;

        self.used_slots = used_slots;
        self.entries.push(StackEntry {
            frame,
            state: Some(state),
            slots,
            has_return_type,
            is_jit: false,
            monitor: MonitorGuard::default(),
            _scoped_access: None,
            pop_frame_args: None,
        });
        Ok(())
    }

    #[inline]
    pub(crate) fn complete_inline_return(
        &mut self,
        gc: &Arc<GarbageCollector>,
        base_depth: usize,
        ret_val: Option<FrameValue>,
    ) -> Result<InlineReturnOutcome> {
        let entry = self
            .pop()
            .ok_or_else(|| InternalError("Interpreter stack unexpectedly empty".to_owned()))?;
        let has_return_type = entry.has_return_type;
        if self.entries.len() == base_depth {
            let rooted = ret_val.map(|fv| fv.into_value(Some(gc), None));
            self.recycle(entry.frame, entry.state);
            return Ok(InlineReturnOutcome::CompletedRoot(rooted));
        }
        self.recycle(entry.frame, entry.state);
        let caller = self
            .entries
            .last_mut()
            .ok_or_else(|| InternalError("Interpreter caller unexpectedly missing".to_owned()))?;
        let state = caller.state.as_mut().ok_or_else(|| {
            InternalError("Interpreter caller state is already in use".to_owned())
        })?;
        if has_return_type {
            let fv = ret_val.unwrap_or(FrameValue::Object(ristretto_gc::HeapRef::NULL));
            state.stack.push_frame_value(fv)?;
        }
        caller
            .frame
            .set_instruction_index(caller.frame.instruction_index_raw() + 1);
        Ok(InlineReturnOutcome::ResumedCaller)
    }

    /// Intrinsics, synchronization and JIT decisions must use the full dispatch boundary.
    /// The registry and compiler configuration are immutable for the lifetime of this VM.
    #[cfg(test)]
    fn can_push_interpreted(&mut self, vm: &VM, call: &MethodCall) -> bool {
        self.can_push_interpreted_in(vm, call, false)
    }

    fn can_push_interpreted_in(
        &mut self,
        vm: &VM,
        call: &MethodCall,
        in_continuation: bool,
    ) -> bool {
        if vm.is_debug_active()
            || (!in_continuation
                && vm
                    .compiler()
                    .is_some_and(|compiler| !compiler.is_interpreted()))
            || call.method.is_native()
            || call.method.is_scoped_memory_access()
            || call
                .method
                .access_flags()
                .contains(MethodAccessFlags::SYNCHRONIZED)
        {
            return false;
        }
        if let crate::frame::IntrinsicBinding::Resolved(intrinsic) = call.intrinsic {
            return intrinsic.is_none();
        }
        let identity = Arc::as_ptr(&call.method) as usize;
        let index = (identity >> 4) % self.interpreted_targets.len();
        let Some(slot) = self.interpreted_targets.get_mut(index) else {
            return false;
        };
        if let Some(target) = slot
            && Arc::ptr_eq(&target.class, &call.class)
            && Arc::ptr_eq(&target.method, &call.method)
        {
            return true;
        }
        if vm
            .method_registry()
            .method(
                call.class.name(),
                call.method.name(),
                call.method.descriptor(),
            )
            .is_some()
        {
            return false;
        }
        *slot = Some(InterpretedTarget {
            class: call.class.clone(),
            method: call.method.clone(),
        });
        true
    }

    fn push_interpreted(
        &mut self,
        thread: &Thread,
        vm: &VM,
        call: MethodCall,
    ) -> Result<Option<Vec<Value>>> {
        let MethodCall {
            class,
            method,
            parameters,
            has_return_type,
            ..
        } = call;
        let slots = Frame::stack_slots_for(&method)?;
        let used_slots = self.checked_used_slots(slots, &class, &method)?;
        let mut state = self.take_state();
        if thread.gc_context.is_some() {
            // Fresh or recycled states are always empty, so unpinning drops no live roots.
            let _ = state.unpin_for_sync(vm.garbage_collector());
        }
        let caller = self
            .entries
            .last_mut()
            .and_then(|entry| entry.state.as_mut());
        let deferred = parameters.initialize(&mut state, &class, &method, caller)?;
        let frame = self.take_frame(&thread.thread, &class, &method);
        self.used_slots = used_slots;
        self.entries.push(StackEntry {
            frame,
            state: Some(state),
            slots,
            has_return_type,
            is_jit: false,
            monitor: MonitorGuard::default(),
            _scoped_access: None,
            pop_frame_args: None,
        });
        #[cfg(feature = "execution-profile")]
        vm.execution_recorder.interpreted(&class, &method);
        Ok(deferred)
    }

    fn frames(&self) -> Vec<Arc<Frame>> {
        self.entries
            .iter()
            .map(|entry| entry.frame.clone())
            .collect()
    }

    fn push(
        &mut self,
        frame: Arc<Frame>,
        state: FrameState,
        has_return_type: bool,
        monitor: MonitorGuard,
        scoped_access: Option<Arc<ScopedAccess>>,
        pop_frame_args: Option<Vec<Value>>,
    ) -> Result<()> {
        let slots = frame.stack_slots()?;
        let used_slots = self.checked_used_slots(slots, frame.class(), frame.method())?;
        self.used_slots = used_slots;
        self.entries.push(StackEntry {
            frame,
            state: Some(state),
            slots,
            has_return_type,
            is_jit: false,
            monitor,
            _scoped_access: scoped_access,
            pop_frame_args,
        });
        Ok(())
    }

    fn check_capacity(&self, slots: usize, class: &Class, method: &Method) -> Result<()> {
        self.checked_used_slots(slots, class, method).map(drop)
    }

    pub(crate) fn checked_used_slots(
        &self,
        slots: usize,
        class: &Class,
        method: &Method,
    ) -> Result<usize> {
        let reserve = if self.overflow_reserve_depth == 0 {
            0
        } else {
            STACK_OVERFLOW_RESERVE_SLOTS
        };
        let limit = self
            .max_slots
            .checked_add(reserve)
            .ok_or_else(|| InternalError("Java stack limit overflow".to_string()))?;
        let used_slots = self
            .used_slots
            .checked_add(slots)
            .ok_or_else(|| InternalError("Java stack slot count overflow".to_string()))?;
        if used_slots > limit {
            if self.overflow_reserve_depth == 0 {
                return Err(StackOverflowError(
                    [class.name(), ".", method.name(), method.descriptor()].concat(),
                )
                .into());
            }
            return Err(InternalError(
                "StackOverflowError emergency reserve exhausted".to_string(),
            ));
        }
        Ok(used_slots)
    }

    fn push_jit(
        &mut self,
        frame: Arc<Frame>,
        has_return_type: bool,
        monitor: MonitorGuard,
    ) -> Result<()> {
        let slots = frame.stack_slots()?;
        let used_slots = self.checked_used_slots(slots, frame.class(), frame.method())?;
        self.used_slots = used_slots;
        self.entries.push(StackEntry {
            frame,
            state: None,
            slots,
            has_return_type,
            is_jit: true,
            monitor,
            _scoped_access: None,
            pop_frame_args: None,
        });
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    fn push_native(
        &mut self,
        frame: Arc<Frame>,
        has_return_type: bool,
        monitor: MonitorGuard,
    ) -> Result<()> {
        let slots = frame.stack_slots()?;
        let used_slots = self.checked_used_slots(slots, frame.class(), frame.method())?;
        self.used_slots = used_slots;
        self.entries.push(StackEntry {
            frame,
            state: None,
            slots,
            has_return_type,
            is_jit: false,
            monitor,
            _scoped_access: None,
            pop_frame_args: None,
        });
        Ok(())
    }

    #[cfg(any(
        target_family = "wasm",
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
    fn push_fast_shadow_frame(&mut self, frame: Arc<Frame>) {
        // Mirror an already-active native Fast-JIT shadow frame without charging Java stack slots,
        // so stack-trace synchronization still succeeds during StackOverflowError construction.
        self.entries.push(StackEntry {
            frame,
            state: None,
            slots: 0,
            has_return_type: false,
            is_jit: true,
            monitor: MonitorGuard(None),
            _scoped_access: None,
            pop_frame_args: None,
        });
    }

    fn pop(&mut self) -> Option<StackEntry> {
        let entry = self.entries.pop()?;
        self.used_slots = self.used_slots.saturating_sub(entry.slots);
        Some(entry)
    }

    #[inline]
    fn take_frame_from_pools(
        cached_frames: &mut [Option<Arc<Frame>>; CACHED_FRAME_SLOTS],
        cached_frame_count: &mut usize,
        free_frames: &mut Vec<Arc<Frame>>,
        thread: &Weak<Thread>,
        class: &Arc<Class>,
        method: &Arc<Method>,
    ) -> Arc<Frame> {
        let method_ptr = Arc::as_ptr(method) as usize;
        let base = ptr_set_base(method_ptr);
        for idx in [base, base + 1] {
            if let Some(slot) = cached_frames.get_mut(idx)
                && let Some(cached) = slot.as_ref()
                && Arc::ptr_eq(cached.method(), method)
                && Arc::ptr_eq(cached.class(), class)
                && let Some(mut frame) = slot.take()
            {
                *cached_frame_count = cached_frame_count.saturating_sub(1);
                if let Some(metadata) = Arc::get_mut(&mut frame) {
                    metadata.reset_same_method();
                    return frame;
                }
            }
        }
        while let Some(mut frame) = free_frames.pop() {
            if let Some(metadata) = Arc::get_mut(&mut frame) {
                metadata.reset(class, method);
                return frame;
            }
        }
        if *cached_frame_count > 0 {
            for slot in cached_frames.iter_mut() {
                if let Some(mut frame) = slot.take() {
                    *cached_frame_count = cached_frame_count.saturating_sub(1);
                    if let Some(metadata) = Arc::get_mut(&mut frame) {
                        metadata.reset(class, method);
                        return frame;
                    }
                }
            }
        }
        Arc::new(Frame::new(thread, class, method))
    }

    pub(crate) fn push_materialized_reg_frame(
        &mut self,
        frame: Arc<Frame>,
        state: FrameState,
        slots: usize,
        has_return_type: bool,
    ) {
        // `used_slots` was already charged when this nested frame was pushed in-loop by `reg_vm`.
        self.entries.push(StackEntry {
            frame,
            state: Some(state),
            slots,
            has_return_type,
            is_jit: false,
            monitor: MonitorGuard::default(),
            _scoped_access: None,
            pop_frame_args: None,
        });
    }

    pub(crate) fn take_frame(
        &mut self,
        thread: &Weak<Thread>,
        class: &Arc<Class>,
        method: &Arc<Method>,
    ) -> Arc<Frame> {
        Self::take_frame_from_pools(
            &mut self.cached_frames,
            &mut self.cached_frame_count,
            &mut self.free_frames,
            thread,
            class,
            method,
        )
    }

    pub(crate) fn take_state(&mut self) -> FrameState {
        let state = self.free_states.pop().unwrap_or_default();
        self.pooled_slots -= state.capacity();
        state
    }

    fn recycle(&mut self, frame: Arc<Frame>, state: Option<FrameState>) {
        let limit = self.max_slots.saturating_add(STACK_OVERFLOW_RESERVE_SLOTS);
        if let Some(mut state) = state {
            state.clear();
            let capacity = state.capacity();
            if capacity <= limit.saturating_sub(self.pooled_slots) && self.free_states.len() < limit
            {
                self.pooled_slots += capacity;
                self.free_states.push(state);
            }
        }
        // Retained Arc/Weak snapshots must continue to describe the original invocation.
        if Arc::strong_count(&frame) == 1 && Arc::weak_count(&frame) == 0 {
            let method_ptr = Arc::as_ptr(frame.method()) as usize;
            let base = ptr_set_base(method_ptr);
            let total = self
                .free_frames
                .len()
                .saturating_add(self.cached_frame_count);
            if let Some([s0, s1]) = self.cached_frames.get_mut(base..=base + 1) {
                if s0.is_none() {
                    if total < limit {
                        *s0 = Some(frame);
                        self.cached_frame_count += 1;
                    }
                } else if s1.is_none() {
                    if total < limit {
                        *s1 = s0.replace(frame);
                        self.cached_frame_count += 1;
                    }
                } else {
                    let prev0 = s0.replace(frame);
                    let evicted = std::mem::replace(s1, prev0);
                    if let Some(evicted) = evicted
                        && total < limit
                    {
                        self.free_frames.push(evicted);
                    }
                }
            }
        }
    }
}

enum DispatchResult {
    FramePushed,
    Completed(Option<Value>),
}

/// Reconstructed frame input passed from Tier-2 fast-JIT deoptimization into the Register VM.
#[cfg(any(
    target_family = "wasm",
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
pub(crate) struct DeoptFrameInput {
    pub(crate) class: Arc<Class>,
    pub(crate) method: Arc<Method>,
    pub(crate) bci: usize,
    pub(crate) locals: Vec<(u16, Value)>,
    pub(crate) stack: Vec<Value>,
    pub(crate) has_return_type: bool,
    #[cfg(target_family = "wasm")]
    pub(crate) sync_monitor: Option<MonitorGuard>,
}

enum InterpreterExit {
    Boundary(BatchExit),
    Completed(Option<Value>),
    #[cfg(any(
        target_family = "wasm",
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
    Osr {
        osr_bci: usize,
    },
}

struct ExecutionBoundary<'a> {
    thread: &'a Thread,
    depth: usize,
    monitor_checkpoint: u64,
    completed: bool,
}

impl Drop for ExecutionBoundary<'_> {
    fn drop(&mut self) {
        while self.thread.stack.read().entries.len() > self.depth {
            let _ = self.thread.pop_frame();
        }
        if !self.completed {
            self.thread
                .explicit_monitors
                .cancel_since(self.monitor_checkpoint);
        }
    }
}

/// Mutable interpreter storage is leased without holding a lock across Java execution.
/// Dropping a suspended future restores the lease before `ExecutionBoundary` unwinds its frames.
struct ActiveFrame<'a> {
    thread: &'a Thread,
    depth: usize,
    frame: Arc<Frame>,
    state: FrameState,
}

impl Drop for ActiveFrame<'_> {
    fn drop(&mut self) {
        let mut unpinned = (None, None);
        {
            let mut stack = self.thread.stack.write();
            if let Some(entry) = stack.entries.get_mut(self.depth)
                && Arc::ptr_eq(&entry.frame, &self.frame)
            {
                debug_assert!(entry.state.is_none());
                let mut state = std::mem::take(&mut self.state);
                if self.thread.gc_context.is_some() {
                    unpinned = state.take_pinned();
                }
                entry.state = Some(state);
            }
        }
        // Release pinned GlobalRoots strictly after `entry.state` is visible to `FrameRootScanner`
        // and after `self.thread.stack` is unlocked.
        drop(unpinned);
    }
}

/// Temporarily returns a leased `ActiveFrame`'s `FrameState` to `Thread.stack` while a nested
/// Fast-JIT call or intrinsic executes so stack-local inspectors (such as
/// `AccessController.executePrivileged` and `ScopedValue.runWith`) can observe this frame's
/// locals across nested calls.
struct RestoredActiveFrameGuard<'a, 'b> {
    active: &'a mut ActiveFrame<'b>,
}

impl<'a, 'b> RestoredActiveFrameGuard<'a, 'b> {
    fn enter(active: &'a mut ActiveFrame<'b>) -> Self {
        let mut unpinned = (None, None);
        {
            let mut stack = active.thread.stack.write();
            if let Some(entry) = stack.entries.get_mut(active.depth)
                && Arc::ptr_eq(&entry.frame, &active.frame)
            {
                debug_assert!(entry.state.is_none());
                let mut state = std::mem::take(&mut active.state);
                if active.thread.gc_context.is_some() {
                    unpinned = state.take_pinned();
                }
                entry.state = Some(state);
            }
        }
        drop(unpinned);
        Self { active }
    }
}

impl Drop for RestoredActiveFrameGuard<'_, '_> {
    fn drop(&mut self) {
        let gc = self
            .active
            .thread
            .vm()
            .ok()
            .map(|vm| vm.garbage_collector().clone());
        let mut stack = self.active.thread.stack.write();
        if let Some(entry) = stack.entries.get_mut(self.active.depth)
            && Arc::ptr_eq(&entry.frame, &self.active.frame)
            && let Some(mut state) = entry.state.take()
        {
            if self.active.thread.gc_context.is_some()
                && let Some(gc) = &gc
            {
                state.pin(gc);
            }
            self.active.state = state;
        }
    }
}

pub(crate) struct StackOverflowReserve<'a> {
    thread: &'a Thread,
}

impl Drop for StackOverflowReserve<'_> {
    fn drop(&mut self) {
        let mut stack = self.thread.stack.write();
        stack.overflow_reserve_depth = stack.overflow_reserve_depth.saturating_sub(1);
    }
}

struct NativeReentryGuard<'a> {
    thread: &'a Thread,
}

impl Drop for NativeReentryGuard<'_> {
    fn drop(&mut self) {
        let mut stack = self.thread.stack.write();
        stack.native_reentry_depth = stack.native_reentry_depth.saturating_sub(1);
    }
}

/// A state that is used to park a thread.  The thread will be parked until it is unparked by
/// another thread or interrupted.
#[derive(Debug)]
struct ParkState {
    permit: AtomicBool,
    interrupted: AtomicBool,
    notify: Notify,
    /// Dedicated notifier for `Thread.sleep` wakeups (interrupt / async stop) so
    /// `LockSupport.unpark` never wakes a sleeping thread prematurely.
    sleep_notify: Notify,
}

impl ParkState {
    /// Create a new `ParkState`.
    fn new() -> Self {
        Self {
            permit: AtomicBool::new(false),
            interrupted: AtomicBool::new(false),
            notify: Notify::new(),
            sleep_notify: Notify::new(),
        }
    }
}

/// Cooperative per-thread suspension and asynchronous stop state (`Thread.suspend0`,
/// `Thread.resume0`, `Thread.stop0`).
#[derive(Debug, Default)]
struct ThreadControlState {
    /// Fast-path indicator checked at interpreter safepoints; true whenever `suspended` or
    /// `has_pending_stop` is set.
    pending: AtomicBool,
    suspended: AtomicBool,
    has_pending_stop: AtomicBool,
    pending_stop: Mutex<Option<Value>>,
    notify: Notify,
}

/// Active privileged boundary pushed by Java <= 11 native `AccessController.doPrivileged` or
/// VM-internal privileged operations.
#[derive(Clone, Debug)]
struct PrivilegedFrame {
    token: usize,
    frame_depth: usize,
    caller_class: Option<Arc<Class>>,
    context: Option<Value>,
}

/// A thread is a single sequential flow of control within a program. It has its own call stack
/// and program counter.
///
/// # References
/// - [JVMS §2.5.2](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-2.html#jvms-2.5.2)
#[expect(clippy::struct_field_names)]
#[derive(Debug)]
pub struct Thread {
    id: u64,
    logical_thread_id: AtomicU64,
    vm: Weak<VM>,
    thread: Weak<Self>,
    name: Arc<RwLock<String>>,
    carrier_object: Arc<RwLock<Value>>,
    current_thread: Arc<RwLock<Value>>,
    scoped_value_cache: Arc<RwLock<Value>>,
    mounted_continuations: parking_lot::RwLock<Vec<MountedContinuation>>,
    privileged_frames: parking_lot::RwLock<Vec<PrivilegedFrame>>,
    next_privileged_token: AtomicUsize,
    pin_count: AtomicU32,
    stack: parking_lot::RwLock<JavaStack>,
    instruction_yield_count: AtomicU32,
    explicit_monitors: ExplicitMonitors,
    gc_context: Option<ristretto_gc::ExecutionContext>,
    /// Tracks (loader, name) pairs currently being loaded on this thread, preventing infinite
    /// recursion when `loadClass()` internally triggers further class resolution.
    /// Uses `std::sync::Mutex` (not tokio) so it can be accessed from `Drop`.
    java_cl_loading: Mutex<HashSet<(ristretto_gc::ObjectId, String)>>,
    transforming_classes: Mutex<HashSet<(Option<ristretto_gc::ObjectId>, String)>>,
    verifying_classes: Mutex<HashSet<usize>>,
    signed_jar_verifying: Mutex<HashSet<usize>>,
    checking_package_access: Mutex<HashSet<String>>,
    park_state: ParkState,
    thread_control: ThreadControlState,
    debug_exempt: bool,
    pub(crate) metrics: ristretto_types::ThreadMetrics,
}

impl Thread {
    /// Returns this thread's registered GC execution context, if enabled.
    #[inline]
    pub(crate) fn gc_context(&self) -> Option<&ristretto_gc::ExecutionContext> {
        self.gc_context.as_ref()
    }

    /// Returns a weak self-reference to this thread.
    #[inline]
    pub(crate) fn weak_self(&self) -> &Weak<Self> {
        &self.thread
    }

    /// Synchronizes active direct-JIT and inlined `FastShadowFrame`s onto this thread's Java call
    /// stack across a slow-path or exception boundary so `Throwable.fillInStackTrace()`,
    /// `StackWalker`, and `@CallerSensitive` lookups observe exact classes, methods, and BCIs.
    ///
    /// Updates the existing entry frame's PC to `entry_bci` (if provided) and pushes `extra_frames`
    /// in outermost-to-innermost order, returning the number of frames pushed.
    #[cfg(any(
        target_family = "wasm",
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
    pub(crate) fn sync_fast_shadow_frames(
        &self,
        entry_bci: Option<usize>,
        extra_frames: &[(Arc<Class>, Arc<Method>, usize)],
    ) -> usize {
        let mut stack = self.stack.write();
        if let Some(bci) = entry_bci
            && let Some(top) = stack.entries.last()
        {
            top.frame.set_program_counter(bci);
        }
        for (class, method, bci) in extra_frames {
            let frame = stack.take_frame(&self.thread, class, method);
            frame.set_program_counter(*bci);
            stack.push_fast_shadow_frame(frame);
        }
        extra_frames.len()
    }

    /// Pops `pushed` mirrored frames previously added by [`Self::sync_fast_shadow_frames`].
    #[cfg(any(
        target_family = "wasm",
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
    pub(crate) fn unsync_fast_shadow_frames(&self, pushed: usize) {
        if pushed == 0 {
            return;
        }
        let mut stack = self.stack.write();
        for _ in 0..pushed {
            if let Some(entry) = stack.pop() {
                stack.recycle(entry.frame, entry.state);
            }
        }
    }

    /// Create a new thread.
    #[must_use]
    pub fn new(vm: &Weak<VM>, id: u64) -> Arc<Self> {
        Self::new_inner(vm, id, false)
    }

    /// Creates an internal debugger helper thread exempt from JVMTI/JDWP events and suspension.
    #[must_use]
    pub(crate) fn new_debug_exempt(vm: &Weak<VM>, id: u64) -> Arc<Self> {
        Self::new_inner(vm, id, true)
    }

    /// Returns `true` if this thread is an internal debugger helper exempt from debug hooks.
    #[inline]
    pub(crate) const fn is_debug_exempt(&self) -> bool {
        self.debug_exempt
    }

    fn new_inner(vm: &Weak<VM>, id: u64, debug_exempt: bool) -> Arc<Self> {
        let vm_ref = vm.clone();
        let max_stack_size = vm.upgrade().map_or(DEFAULT_MAX_JAVA_STACK_SIZE, |vm| {
            vm.configuration().max_java_stack_size()
        });
        let gc_context = vm.upgrade().and_then(|vm| {
            let gc = vm.garbage_collector();
            gc.execution_contexts_enabled()
                .then(|| gc.register_context())
        });
        let max_stack_slots = max_stack_size / JAVA_STACK_SLOT_SIZE;
        let name = format!("Thread-{id}");
        let java_object = Value::Object(None);
        let thread = Arc::new_cyclic(|thread| Self {
            id,
            logical_thread_id: AtomicU64::new(id),
            vm: vm_ref,
            thread: thread.clone(),
            name: Arc::new(RwLock::new(name)),
            carrier_object: Arc::new(RwLock::new(java_object.clone())),
            current_thread: Arc::new(RwLock::new(java_object)),
            scoped_value_cache: Arc::new(RwLock::new(Value::Object(None))),
            mounted_continuations: parking_lot::RwLock::new(Vec::new()),
            privileged_frames: parking_lot::RwLock::new(Vec::new()),
            next_privileged_token: AtomicUsize::new(0),
            pin_count: AtomicU32::new(0),
            stack: parking_lot::RwLock::new(JavaStack::new(max_stack_slots)),
            instruction_yield_count: AtomicU32::new(0),
            explicit_monitors: ExplicitMonitors::default(),
            gc_context,
            java_cl_loading: Mutex::new(HashSet::new()),
            transforming_classes: Mutex::new(HashSet::new()),
            verifying_classes: Mutex::new(HashSet::new()),
            signed_jar_verifying: Mutex::new(HashSet::new()),
            checking_package_access: Mutex::new(HashSet::new()),
            park_state: ParkState::new(),
            thread_control: ThreadControlState::default(),
            debug_exempt,
            metrics: ristretto_types::ThreadMetrics::new(),
        });
        if let Some(context) = &thread.gc_context {
            let weak_thread = Arc::downgrade(&thread);
            #[cfg(any(
                target_family = "wasm",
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
            let weak_slot = Arc::downgrade(context.slot());
            let scanner: ristretto_gc::handshake::FrameRootScanner = Box::new(move |visitor| {
                if let Some(thread) = weak_thread.upgrade() {
                    let stack = thread.stack.read();
                    for entry in &stack.entries {
                        Self::visit_unloadable_frame_class(entry.frame.class(), visitor);
                        if let Some(state) = &entry.state {
                            state.visit_roots(visitor);
                        }
                    }
                    thread.explicit_monitors.visit_roots(visitor);
                    stack.reg_window.visit_roots(visitor);
                }
                #[cfg(any(
                    target_family = "wasm",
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
                if let Some(slot) = weak_slot.upgrade() {
                    let top = slot.shadow_frame_top.load(Ordering::Acquire);
                    if !top.is_null() {
                        crate::fast_jit::visit_fast_shadow_frame_class_mirrors(top, visitor);
                    }
                }
            });
            if let Ok(mut guard) = context.slot().frame_root_scanner.lock() {
                *guard = Some(scanner);
            }
        }
        thread
    }

    /// Visits the defining `Class` mirror (and non-weak-hidden custom `ClassLoader`) of an
    /// active unloadable frame so executing methods cannot have their class unloaded mid-frame.
    fn visit_unloadable_frame_class(
        frame_class: &Class,
        visitor: &mut dyn FnMut(*mut ristretto_gc::ObjectHeader),
    ) {
        if !frame_class.is_unloadable() {
            return;
        }
        let mirror = frame_class.mirror_header_raw();
        if !mirror.is_null() {
            visitor(mirror);
        }
        if !frame_class.is_weak_hidden()
            && let Ok(Some(loader)) = frame_class.class_loader()
        {
            let lhdr = loader.object_header_raw();
            if !lhdr.is_null() {
                visitor(lhdr);
            }
        }
    }

    /// Get the identifier of the carrier thread.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Get the logical thread identifier used for monitor ownership and locking.
    #[inline]
    pub fn logical_thread_id(&self) -> u64 {
        self.logical_thread_id.load(Ordering::Acquire)
    }

    /// Record a bytecode and return whether the executor should yield.
    ///
    /// Async handlers also consume budget because awaiting a ready future does not yield.
    #[cfg(test)]
    pub(crate) fn record_instruction(&self) -> bool {
        let count = self
            .instruction_yield_count
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        count.is_multiple_of(INSTRUCTION_YIELD_COUNT)
    }

    #[cfg(test)]
    pub(crate) fn instruction_count(&self) -> u32 {
        self.instruction_yield_count.load(Ordering::Relaxed)
    }

    pub(crate) fn instruction_budget(&self) -> InstructionBudget<'_> {
        let count = self.instruction_yield_count.load(Ordering::Relaxed);
        InstructionBudget {
            thread: self,
            remaining: INSTRUCTION_YIELD_COUNT - count % INSTRUCTION_YIELD_COUNT,
            consumed: 0,
        }
    }

    /// Returns true if a GC handshake safepoint or thread-control event is pending.
    #[inline]
    pub(crate) fn has_pending_safepoint_or_control(&self) -> bool {
        self.has_thread_control_event()
            || self
                .gc_context
                .as_ref()
                .is_some_and(ristretto_gc::ExecutionContext::safepoint_requested)
    }

    /// Get the virtual machine that owns the thread.
    ///
    /// # Errors
    ///
    /// if the virtual machine cannot be accessed.
    pub fn vm(&self) -> Result<Arc<VM>> {
        match self.vm.upgrade() {
            Some(vm) => Ok(vm),
            None => Err(InternalError("VM is not available".to_string())),
        }
    }

    /// Get the name of the thread.
    pub async fn name(&self) -> String {
        let name = self.name.read().await;
        name.clone()
    }

    /// Set the name of the thread.
    pub async fn set_name<S: AsRef<str>>(&self, name: S) {
        let new_name = name.as_ref();
        let mut name = self.name.write().await;
        *name = new_name.to_string();
    }

    /// Get the Java object for the currently mounted logical thread (`Thread.currentThread()`).
    pub async fn java_object(&self) -> Value {
        let object = self.current_thread.read().await;
        object.clone()
    }

    /// Synchronously reads the Java thread object if the lock is uncontended.
    pub(crate) fn try_java_object_sync(&self) -> Option<Value> {
        self.current_thread.try_read().ok().map(|obj| obj.clone())
    }

    /// Set the carrier Java thread object for this platform thread.
    pub async fn set_java_object(&self, new_java_object: Value) {
        {
            let mut carrier = self.carrier_object.write().await;
            *carrier = new_java_object.clone();
        }
        {
            let mut current = self.current_thread.write().await;
            *current = new_java_object;
        }
        self.logical_thread_id.store(self.id, Ordering::Release);
    }

    /// Get the underlying platform carrier Java thread object (`Thread.currentCarrierThread()`).
    pub async fn carrier_object(&self) -> Value {
        let object = self.carrier_object.read().await;
        object.clone()
    }

    /// Set the currently mounted logical Java thread (`Thread.setCurrentThread(Thread)`).
    pub async fn set_current_thread(&self, new_current_thread: Value) {
        let is_carrier = {
            let carrier = self.carrier_object.read().await;
            match (&*carrier, &new_current_thread) {
                (Value::Object(Some(a)), Value::Object(Some(b))) => {
                    a.as_handle_i64() == b.as_handle_i64()
                }
                (_, Value::Object(None)) => true,
                _ => false,
            }
        };
        let logical_id = if is_carrier {
            self.id
        } else {
            let vt_tid = new_current_thread
                .as_object_ref()
                .ok()
                .and_then(|obj| obj.value("tid").ok())
                .and_then(|v| v.as_i64().ok())
                .filter(|&tid| tid > 0)
                .map(i64::cast_unsigned)
                .or_else(|| {
                    if let Value::Object(Some(reference)) = &new_current_thread {
                        Some(reference.as_handle_i64().cast_unsigned())
                    } else {
                        None
                    }
                })
                .unwrap_or(self.id);
            (1u64 << 63) | (vt_tid & !(1u64 << 63))
        };
        {
            let mut current = self.current_thread.write().await;
            *current = new_current_thread;
        }
        self.logical_thread_id.store(logical_id, Ordering::Release);
    }

    /// Get the carrier thread's `ScopedValue` cache array (`Thread.scopedValueCache()`).
    pub async fn scoped_value_cache(&self) -> Value {
        let cache = self.scoped_value_cache.read().await;
        cache.clone()
    }

    /// Set the carrier thread's `ScopedValue` cache array (`Thread.setScopedValueCache(Object[])`).
    pub async fn set_scoped_value_cache(&self, new_cache: Value) {
        let mut cache = self.scoped_value_cache.write().await;
        *cache = new_cache;
    }

    /// Walk the current thread's call stack top-to-bottom to locate the innermost `ScopedValue`
    /// bindings snapshot (`Thread.findScopedValueBindings()`).
    ///
    /// # Errors
    ///
    /// if the stack cannot be inspected.
    pub fn find_scoped_value_bindings(&self) -> Result<Value> {
        let start_depth = self.innermost_virtual_thread_entry_depth().unwrap_or(0);
        let stack = self.stack.read();
        let entries = stack.entries.get(start_depth..).unwrap_or(&[]);
        for entry in entries.iter().rev() {
            let class_name = entry.frame.class().name();
            let method_name = entry.frame.method().name();
            if method_name == "runWith"
                && matches!(
                    class_name,
                    "java/lang/ScopedValue$Carrier" | "java/lang/Thread"
                )
                && let Some(state) = &entry.state
                && let Ok(snapshot) = state.locals.get_object(1)
            {
                return Ok(Value::Object(snapshot));
            }
        }
        Ok(Value::Object(None))
    }

    /// Get the frames in the thread.
    ///
    /// # Errors
    ///
    /// if the frames cannot be accessed.
    pub fn frames(&self) -> Result<Vec<Arc<Frame>>> {
        Ok(self.stack.read().frames())
    }

    /// Push a native privileged frame boundary (Java <= 11 `AccessController.doPrivileged` or
    /// VM-internal privileged operations) onto this thread's privileged stack.
    pub fn push_privileged_frame(
        &self,
        caller_class: Option<Arc<Class>>,
        context: Option<Value>,
    ) -> usize {
        let frame_depth = self.stack.read().entries.len();
        let token = self.next_privileged_token.fetch_add(1, Ordering::Relaxed) + 1;
        self.privileged_frames.write().push(PrivilegedFrame {
            token,
            frame_depth,
            caller_class,
            context,
        });
        token
    }

    /// Pop the privileged frame boundary identified by `token`.
    pub fn pop_privileged_frame(&self, token: usize) {
        let mut frames = self.privileged_frames.write();
        if let Some(pos) = frames.iter().rposition(|frame| frame.token == token) {
            frames.remove(pos);
        }
    }

    /// Return the frame index of the innermost active privileged boundary (`doPrivileged` or
    /// `executePrivileged`) within the current continuation/thread stack, if any.
    pub fn innermost_privileged_frame_depth(&self) -> Option<usize> {
        let start_depth = self.innermost_virtual_thread_entry_depth().unwrap_or(0);
        let stack = self.stack.read();
        let total = stack.entries.len();
        let native_depth = self
            .privileged_frames
            .read()
            .iter()
            .rev()
            .find(|pf| pf.frame_depth >= start_depth && pf.frame_depth <= total)
            .map(|pf| pf.frame_depth);
        let java_depth = stack
            .entries
            .get(start_depth..total)
            .and_then(|slice| {
                slice.iter().rposition(|entry| {
                    entry.frame.class().name() == "java/security/AccessController"
                        && entry.frame.method().name() == "executePrivileged"
                })
            })
            .map(|offset| start_depth + offset);
        match (native_depth, java_depth) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    /// Capture the current thread's access-control stack snapshot for
    /// `AccessController.getStackAccessControlContext()`.
    ///
    /// # Errors
    ///
    /// if the stack cannot be inspected.
    pub fn access_control_stack(&self) -> Result<ristretto_types::AccessControlStack> {
        let start_depth = self.innermost_virtual_thread_entry_depth().unwrap_or(0);
        let stack = self.stack.read();
        let privileged = self.privileged_frames.read();
        let total_entries = stack.entries.len();
        let active_pf = privileged
            .iter()
            .rev()
            .find(|pf| pf.frame_depth >= start_depth && pf.frame_depth <= total_entries);

        let mut result = ristretto_types::AccessControlStack::default();

        if let Some(pf) = active_pf
            && pf.frame_depth == total_entries
        {
            result.is_privileged = true;
            result.privileged_context.clone_from(&pf.context);
            if let Some(caller) = &pf.caller_class {
                result.classes.push(caller.clone());
            }
            return Ok(result);
        }

        let stop_depth = active_pf.map_or(start_depth, |pf| pf.frame_depth);
        for entry in stack
            .entries
            .get(stop_depth..total_entries)
            .unwrap_or(&[])
            .iter()
            .rev()
        {
            let class = entry.frame.class();
            let class_name = class.name();
            let method_name = entry.frame.method().name();

            if class_name == "java/security/AccessController" {
                if method_name == "executePrivileged" {
                    result.is_privileged = true;
                    if let Some(state) = &entry.state {
                        if let Ok(Some(ctx)) = state.locals.get_object(1) {
                            result.privileged_context = Some(Value::Object(Some(ctx)));
                        }
                        if let Ok(Some(caller_mirror)) = state.locals.get_object(2) {
                            result.privileged_caller_mirror =
                                Some(Value::Object(Some(caller_mirror)));
                        }
                    }
                    return Ok(result);
                }
                continue;
            }
            if class_name.starts_with("jdk/internal/reflect/")
                || class_name.starts_with("sun/reflect/")
            {
                continue;
            }
            result.classes.push(class.clone());
        }

        if let Some(pf) = active_pf {
            result.is_privileged = true;
            result.privileged_context.clone_from(&pf.context);
            if let Some(caller) = &pf.caller_class {
                result.classes.push(caller.clone());
            }
        }

        Ok(result)
    }

    /// Get the current frame in the thread.
    ///
    /// # Errors
    ///
    /// if the current frame cannot be accessed.
    pub fn current_frame(&self) -> Result<Arc<Frame>> {
        let stack = self.stack.read();
        let entry = stack
            .entries
            .last()
            .ok_or_else(|| InternalError("No frame".to_string()))?;
        Ok(entry.frame.clone())
    }

    pub(crate) fn stack_overflow_reserve(&self) -> StackOverflowReserve<'_> {
        self.stack.write().overflow_reserve_depth += 1;
        StackOverflowReserve { thread: self }
    }

    /// Request asynchronous delivery of `throwable` on this thread (`Thread.stop0`).
    pub fn request_stop(&self, throwable: Value) {
        if let Ok(mut slot) = self.thread_control.pending_stop.lock() {
            *slot = Some(throwable);
        }
        self.thread_control
            .has_pending_stop
            .store(true, Ordering::Release);
        self.thread_control
            .suspended
            .store(false, Ordering::Release);
        self.thread_control.pending.store(true, Ordering::Release);
        self.thread_control.notify.notify_waiters();
        self.park_state.sleep_notify.notify_waiters();
        self.unpark();
    }

    /// Return `true` if a stop throwable is pending delivery on this thread.
    #[inline]
    pub fn has_pending_stop(&self) -> bool {
        self.thread_control.has_pending_stop.load(Ordering::Acquire)
    }

    #[inline]
    pub(super) fn has_thread_control_event(&self) -> bool {
        self.thread_control.pending.load(Ordering::Relaxed)
    }

    fn take_pending_stop(&self) -> Option<Value> {
        if !self.has_pending_stop() {
            return None;
        }
        let taken = self
            .thread_control
            .pending_stop
            .lock()
            .ok()
            .and_then(|mut slot| slot.take());
        self.thread_control
            .has_pending_stop
            .store(false, Ordering::Release);
        let still_pending = self.thread_control.suspended.load(Ordering::Acquire);
        self.thread_control
            .pending
            .store(still_pending, Ordering::Release);
        taken
    }

    /// Suspend execution of this thread until resumed (`Thread.suspend0`).
    pub fn suspend_thread(&self) {
        self.thread_control.suspended.store(true, Ordering::Release);
        self.thread_control.pending.store(true, Ordering::Release);
    }

    /// Resume execution of a suspended thread (`Thread.resume0`).
    pub fn resume_thread(&self) {
        self.thread_control
            .suspended
            .store(false, Ordering::Release);
        let still_pending = self.thread_control.has_pending_stop.load(Ordering::Acquire);
        self.thread_control
            .pending
            .store(still_pending, Ordering::Release);
        self.thread_control.notify.notify_waiters();
    }

    /// Wait while suspended and deliver any pending asynchronous stop throwable.
    ///
    /// # Errors
    /// Returns `Error::Throwable` when a pending `Thread.stop0` throwable is delivered.
    pub async fn poll_thread_control(&self) -> Result<()> {
        loop {
            if let Some(throwable) = self.take_pending_stop() {
                return Err(crate::Error::Throwable(throwable));
            }
            if !self.thread_control.suspended.load(Ordering::Acquire) {
                break;
            }
            let notified = self.thread_control.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.has_pending_stop() || !self.thread_control.suspended.load(Ordering::Acquire) {
                continue;
            }
            notified.await;
        }
        if let Some(throwable) = self.take_pending_stop() {
            return Err(crate::Error::Throwable(throwable));
        }
        Ok(())
    }

    /// Set the thread as interrupted.
    pub fn interrupt(&self) {
        self.park_state.interrupted.store(true, Ordering::SeqCst);
        self.park_state.sleep_notify.notify_waiters();
        self.park_state.notify.notify_waiters();
    }

    /// Check if the thread is interrupted and clear the interrupt if specified.
    pub fn is_interrupted(&self, clear_interrupt: bool) -> bool {
        if clear_interrupt {
            self.park_state.interrupted.swap(false, Ordering::SeqCst)
        } else {
            self.park_state.interrupted.load(Ordering::SeqCst)
        }
    }

    /// Sleep the thread for the specified duration.  The sleep is interruptible; if another
    /// thread calls `interrupt()`, this method will return `true` to indicate the thread was
    /// interrupted, clearing the interrupt flag.
    ///
    /// # Arguments
    ///
    /// * `duration` - The duration to sleep.
    ///
    /// # Returns
    ///
    /// Returns `true` if the sleep was interrupted, `false` if it completed normally.
    pub async fn sleep(&self, duration: Duration) -> bool {
        // Check if already interrupted; return immediately if so
        if self.is_interrupted(true) {
            return true;
        }
        if self.has_pending_stop() {
            return false;
        }

        if duration.is_zero() {
            return false;
        }

        let deadline = Instant::now() + duration;
        loop {
            // Register waiter before re-checking interrupt/stop flags to avoid lost wakeups.
            let notified = self.park_state.sleep_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            if self.is_interrupted(true) {
                return true;
            }
            if self.has_pending_stop() {
                return false;
            }
            if Instant::now() >= deadline {
                return false;
            }

            tokio::select! {
                biased;  // Prefer checking sleep completion first

                () = tokio::time::sleep_until(deadline) => {
                    // Sleep completed normally
                    return false;
                }
                () = notified => {
                    // Woken by interrupt or async stop; ignore any spurious wakeups.
                    if self.has_pending_stop() {
                        return false;
                    }
                    if self.is_interrupted(true) {
                        return true;
                    }
                }
            }
        }
    }

    /// Park the thread.  If the permit is available, it will be consumed and the thread will return
    /// immediately. If the permit is not available, the thread will be parked until it is unparked
    /// or the specified time has elapsed.
    ///
    /// # Arguments
    ///
    /// * `is_absolute` - If true, the `time` parameter is treated as an absolute timestamp
    ///   (milliseconds since epoch).
    /// * `time` - The time to park the thread. If `is_absolute` is true, this is the absolute
    ///   timestamp in milliseconds since epoch. If `is_absolute` is false, this is the relative
    ///   duration in nanoseconds.
    ///
    /// # Errors
    ///
    /// If the parking operation fails, an error will be returned.
    pub async fn park(&self, is_absolute: bool, time: u64) -> Result<()> {
        if self.is_interrupted(false) || self.has_pending_stop() {
            return Ok(());
        }

        // Fast-path: if permit is available, consume it and return
        if self.park_state.permit.swap(false, Ordering::Acquire) {
            return Ok(());
        }

        // Calculate target time or duration
        if time == 0 {
            // Infinite park: register before rechecking permit/interrupt to avoid lost wakeups.
            loop {
                if self.is_interrupted(false)
                    || self.has_pending_stop()
                    || self.park_state.permit.swap(false, Ordering::Acquire)
                {
                    break;
                }
                let notified = self.park_state.notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if self.is_interrupted(false)
                    || self.has_pending_stop()
                    || self.park_state.permit.swap(false, Ordering::Acquire)
                {
                    break;
                }
                notified.await;
            }
        } else if is_absolute {
            // Absolute timestamp (milliseconds since epoch)
            let now = u64::try_from(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_err(|error| RuntimeException(format!("Time went backwards: {error}")))?
                    .as_millis(),
            )?;
            let duration = if time > now {
                time.saturating_sub(now)
            } else {
                0
            };
            let deadline = Instant::now() + Duration::from_millis(duration);

            let notified = self.park_state.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if !self.is_interrupted(false)
                && !self.has_pending_stop()
                && !self.park_state.permit.swap(false, Ordering::Acquire)
            {
                let _ = timeout_at(deadline, notified).await;
                self.park_state.permit.swap(false, Ordering::Acquire);
            }
        } else {
            // Relative duration in nanoseconds
            let duration = Duration::from_nanos(time);
            let deadline = Instant::now() + duration;

            let notified = self.park_state.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if !self.is_interrupted(false)
                && !self.has_pending_stop()
                && !self.park_state.permit.swap(false, Ordering::Acquire)
            {
                let _ = timeout_at(deadline, notified).await;
                self.park_state.permit.swap(false, Ordering::Acquire);
            }
        }
        Ok(())
    }

    /// Unpark the thread if it is parked.
    pub fn unpark(&self) {
        self.park_state.permit.store(true, Ordering::Release);
        self.park_state.notify.notify_one();
    }

    /// Print the stack trace. Used for debugging.
    #[expect(
        clippy::print_stderr,
        reason = "diagnostic stack trace printer writes to stderr"
    )]
    pub(crate) async fn print_stack_trace(&self) {
        let name = self.name().await;
        eprintln!("Thread: {name}");
        let stack = self.stack.read();
        for entry in stack.entries.iter().rev() {
            let frame = &entry.frame;
            let class = frame.class();
            let class_name = class.name();
            let mut source = class.source_file().unwrap_or_default().to_string();
            let method = frame.method();
            let method_name = method.name();
            let program_counter = frame.program_counter();
            let line_number = method.line_number(program_counter);
            if line_number > 0 {
                if source.is_empty() {
                    source = line_number.to_string();
                } else {
                    source = format!("{source}:{line_number}");
                }
            }
            if source.is_empty() {
                eprintln!("    at {class_name}.{method_name}");
            } else {
                eprintln!("    at {class_name}.{method_name}({source})");
            }
        }
    }
}

impl ristretto_types::Thread for Thread {
    type Vm = VM;
    type Frame = Frame;

    fn id(&self) -> u64 {
        self.id
    }

    fn logical_thread_id(&self) -> u64 {
        Self::logical_thread_id(self)
    }

    fn vm(&self) -> Result<Arc<VM>> {
        Self::vm(self)
    }

    fn name(&self) -> ristretto_types::BoxFuture<'_, String> {
        Box::pin(async move { Self::name(self).await })
    }

    fn set_name<'a>(&'a self, name: &'a str) -> ristretto_types::BoxFuture<'a, ()> {
        Box::pin(async move { Self::set_name(self, name).await })
    }

    fn java_object(&self) -> ristretto_types::BoxFuture<'_, Value> {
        Box::pin(async move { Self::java_object(self).await })
    }

    fn set_java_object(&self, value: Value) -> ristretto_types::BoxFuture<'_, ()> {
        Box::pin(async move { Self::set_java_object(self, value).await })
    }

    fn carrier_object(&self) -> ristretto_types::BoxFuture<'_, Value> {
        Box::pin(async move { Self::carrier_object(self).await })
    }

    fn set_current_thread(&self, value: Value) -> ristretto_types::BoxFuture<'_, ()> {
        Box::pin(async move { Self::set_current_thread(self, value).await })
    }

    fn scoped_value_cache(&self) -> ristretto_types::BoxFuture<'_, Value> {
        Box::pin(async move { Self::scoped_value_cache(self).await })
    }

    fn set_scoped_value_cache(&self, value: Value) -> ristretto_types::BoxFuture<'_, ()> {
        Box::pin(async move { Self::set_scoped_value_cache(self, value).await })
    }

    fn find_scoped_value_bindings(&self) -> ristretto_types::BoxFuture<'_, Result<Value>> {
        Box::pin(std::future::ready(Self::find_scoped_value_bindings(self)))
    }

    fn continuation_enter_special(
        &self,
        continuation: Value,
        is_continue: bool,
        is_virtual_thread: bool,
    ) -> ristretto_types::BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            Self::continuation_enter_special(self, continuation, is_continue, is_virtual_thread)
                .await
        })
    }

    fn continuation_do_yield(&self) -> Result<i32> {
        Self::continuation_do_yield(self)
    }

    fn continuation_pin(&self) -> Result<()> {
        Self::continuation_pin(self)
    }

    fn continuation_unpin(&self) -> Result<()> {
        Self::continuation_unpin(self)
    }

    fn continuation_is_pinned(&self, scope: &Value) -> i32 {
        Self::continuation_is_pinned(self, scope)
    }

    fn continuation_frames(
        &self,
        continuation: &Value,
    ) -> ristretto_types::BoxFuture<'_, Result<Vec<Arc<Frame>>>> {
        Box::pin(std::future::ready(Self::continuation_frames(
            self,
            continuation,
        )))
    }

    fn frames_for_current_continuation<'a>(
        &'a self,
        scope: Option<&'a Value>,
    ) -> ristretto_types::BoxFuture<'a, Result<Vec<Arc<Frame>>>> {
        Box::pin(std::future::ready(Ok(
            Self::frames_for_current_continuation(self, scope),
        )))
    }

    fn try_unmount_for_wait(
        &self,
        monitor: Arc<ristretto_types::monitor::Monitor>,
        millis: i64,
    ) -> ristretto_types::BoxFuture<'_, Result<bool>> {
        Box::pin(async move { Self::try_unmount_for_wait(self, monitor, millis).await })
    }

    fn frames(&self) -> ristretto_types::BoxFuture<'_, Result<Vec<Arc<Frame>>>> {
        Box::pin(std::future::ready(Self::frames(self)))
    }

    fn access_control_stack(&self) -> Result<ristretto_types::AccessControlStack> {
        Self::access_control_stack(self)
    }

    fn push_privileged_frame(
        &self,
        caller_class: Option<Arc<Class>>,
        context: Option<Value>,
    ) -> usize {
        Self::push_privileged_frame(self, caller_class, context)
    }

    fn pop_privileged_frame(&self, token: usize) {
        Self::pop_privileged_frame(self, token);
    }

    fn innermost_privileged_frame_depth(&self) -> Option<usize> {
        Self::innermost_privileged_frame_depth(self)
    }

    fn interrupt(&self) {
        Self::interrupt(self);
    }

    fn is_interrupted(&self, clear_interrupt: bool) -> bool {
        Self::is_interrupted(self, clear_interrupt)
    }

    fn sleep(&self, duration: Duration) -> ristretto_types::BoxFuture<'_, bool> {
        Box::pin(async move { Self::sleep(self, duration).await })
    }

    fn park(&self, is_absolute: bool, time: u64) -> ristretto_types::BoxFuture<'_, Result<()>> {
        Box::pin(async move { Self::park(self, is_absolute, time).await })
    }

    fn unpark(&self) {
        Self::unpark(self);
    }

    fn request_stop(&self, throwable: Value) {
        Self::request_stop(self, throwable);
    }

    fn has_pending_stop(&self) -> bool {
        Self::has_pending_stop(self)
    }

    fn suspend_thread(&self) {
        Self::suspend_thread(self);
    }

    fn resume_thread(&self) {
        Self::resume_thread(self);
    }

    fn poll_thread_control(&self) -> ristretto_types::BoxFuture<'_, Result<()>> {
        Box::pin(async move { Self::poll_thread_control(self).await })
    }

    fn class<'a>(
        &'a self,
        class_name: &'a str,
    ) -> ristretto_types::BoxFuture<'a, Result<Arc<Class>>> {
        Box::pin(async move { Self::class(self, class_name).await })
    }

    fn class_java_str<'a>(
        &'a self,
        class_name: &'a JavaStr,
    ) -> ristretto_types::BoxFuture<'a, Result<Arc<Class>>> {
        Box::pin(async move { Self::class_java_str(self, class_name).await })
    }

    fn load_and_link_class<'a>(
        &'a self,
        class_name: &'a JavaStr,
    ) -> ristretto_types::BoxFuture<'a, Result<Arc<Class>>> {
        Box::pin(async move { Self::load_and_link_class(self, class_name).await })
    }

    fn register_class(&self, class: Arc<Class>) -> ristretto_types::BoxFuture<'_, Result<()>> {
        Box::pin(async move { Self::register_class(self, class).await })
    }

    fn load_referenced_class<'a>(
        &'a self,
        caller: &'a Arc<Class>,
        name: &'a JavaStr,
    ) -> ristretto_types::BoxFuture<'a, Result<Arc<Class>>> {
        Box::pin(async move { Self::load_referenced_class(self, caller, name).await })
    }

    fn resolve_class<'a>(
        &'a self,
        class: &'a Arc<Class>,
        initialize: bool,
    ) -> ristretto_types::BoxFuture<'a, Result<Arc<Class>>> {
        Box::pin(async move {
            let class = self.link_class(class.clone()).await?;
            if initialize {
                self.initialize_class(&class).await?;
            }
            Ok(class)
        })
    }

    fn verify_class<'a>(
        &'a self,
        class: &'a Arc<Class>,
    ) -> ristretto_types::BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let vm = self.vm()?;
            self.verify_class_if_needed(&vm, class).await
        })
    }

    fn invoke<'a>(
        &'a self,
        class: &'a str,
        method: &'a str,
        parameters: &'a [Value],
    ) -> ristretto_types::BoxFuture<'a, Result<Option<Value>>> {
        Box::pin(async move { Self::invoke(self, class, method, parameters).await })
    }

    fn try_invoke<'a>(
        &'a self,
        class: &'a str,
        method: &'a str,
        parameters: &'a [Value],
    ) -> ristretto_types::BoxFuture<'a, Result<Value>> {
        Box::pin(async move { Self::try_invoke(self, class, method, parameters).await })
    }

    fn execute<'a>(
        &'a self,
        class: &'a Arc<Class>,
        method: &'a Arc<Method>,
        parameters: &'a [Value],
    ) -> ristretto_types::BoxFuture<'a, Result<Option<Value>>> {
        Box::pin(async move { Self::execute(self, class, method, parameters).await })
    }

    fn try_execute<'a>(
        &'a self,
        class: &'a Arc<Class>,
        method: &'a Arc<Method>,
        parameters: &'a [Value],
    ) -> ristretto_types::BoxFuture<'a, Result<Value>> {
        Box::pin(async move { Self::try_execute(self, class, method, parameters).await })
    }

    fn object<'a>(
        &'a self,
        class_name: &'a str,
        descriptor: &'a str,
        parameters: &'a [Value],
    ) -> ristretto_types::BoxFuture<'a, Result<Value>> {
        Box::pin(async move { Self::object(self, class_name, descriptor, parameters).await })
    }

    fn intern_string<'a>(
        &'a self,
        string: &'a str,
    ) -> ristretto_types::BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            let vm = Self::vm(self)?;
            vm.string_pool().intern(self, string).await
        })
    }

    fn transform_class_file_bytes<'a>(
        &'a self,
        request: ristretto_types::ClassTransformRequest<'a>,
    ) -> ristretto_types::BoxFuture<'a, Result<(Vec<u8>, Vec<u8>)>> {
        Box::pin(async move { Self::transform_class_file_bytes(self, request).await })
    }

    fn redefine_classes(
        &self,
        agent_handle: i64,
        definitions: Vec<(Arc<Class>, Vec<u8>)>,
    ) -> ristretto_types::BoxFuture<'_, Result<()>> {
        Box::pin(async move { Self::redefine_classes(self, agent_handle, definitions).await })
    }

    fn retransform_classes(
        &self,
        agent_handle: i64,
        classes: Vec<Arc<Class>>,
    ) -> ristretto_types::BoxFuture<'_, Result<()>> {
        Box::pin(async move { Self::retransform_classes(self, agent_handle, classes).await })
    }

    fn load_agent<'a>(
        &'a self,
        jar_path: &'a str,
        options: Option<&'a str>,
        is_dynamic: bool,
    ) -> ristretto_types::BoxFuture<'a, Result<()>> {
        Box::pin(async move { Self::load_agent(self, jar_path, options, is_dynamic).await })
    }

    fn invalidate_method_caches(&self) -> Result<()> {
        self.vm()?.invalidate_method_caches();
        Ok(())
    }

    fn detach_gc_scope(&self, f: &mut dyn FnMut()) {
        if let Some(gc_ctx) = &self.gc_context {
            gc_ctx.detach_while(f);
        } else {
            f();
        }
    }

    fn metrics(&self) -> &ristretto_types::ThreadMetrics {
        &self.metrics
    }

    fn allocated_bytes(&self) -> u64 {
        self.gc_context
            .as_ref()
            .map_or(0, ristretto_gc::ExecutionContext::allocated_bytes)
    }

    fn held_monitors(&self) -> Vec<(i64, Value, i32)> {
        let mut result = Vec::new();
        {
            let stack = self.stack.read();
            let total = stack.entries.len();
            for (idx, entry) in stack.entries.iter().enumerate() {
                if let Some((monitor_id, obj)) = entry.monitor.monitor_info() {
                    let depth =
                        i32::try_from(total.saturating_sub(1).saturating_sub(idx)).unwrap_or(-1);
                    result.push((monitor_id, obj, depth));
                }
            }
        }
        let gc = self.vm().ok().map(|vm| vm.garbage_collector().clone());
        result.extend(self.explicit_monitors.snapshot_held(gc.as_ref()));
        result
    }
}
