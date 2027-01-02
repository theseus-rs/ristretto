use super::Thread;
use crate::Error::InternalError;
use crate::JavaError::StackOverflowError;
use crate::field_ref_cache::FieldRefEntry;
use crate::flat_fast::AllocRefEntry;
use crate::frame::fast_dispatch::{InlineTargetKind, resolve_inline_call_target};
use crate::frame::{BatchExit, FrameState, MethodCall};
use crate::local_variables::FrameValue;
use crate::method_ref_cache::{InvokeKind, MethodRefEntry};
use crate::reference_cache::ClassReferences;
use crate::{Frame, Result, VM};
use ristretto_classfile::MethodAccessFlags;
use ristretto_classloader::{Class, Method, Value};
use ristretto_gc::GarbageCollector;
use ristretto_types::native_memory::ScopedAccess;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use tokio::sync::Notify;

pub(super) const STACK_OVERFLOW_RESERVE_SLOTS: usize = 1_024;

/// Number of bytecodes to dispatch before yielding to the Tokio runtime.
#[cfg(target_family = "wasm")]
pub(super) const INSTRUCTION_YIELD_COUNT: u32 = 16_384;
/// Number of bytecodes to dispatch before yielding to the Tokio runtime.
#[cfg(not(target_family = "wasm"))]
pub(super) const INSTRUCTION_YIELD_COUNT: u32 = 4096;

/// Account locally while synchronous dispatch owns execution. Commit before any suspension,
/// method call, exception handling or return, so reentrant Java execution sees the current count.
#[derive(Debug)]
pub(crate) struct InstructionBudget<'a> {
    pub(super) thread: &'a Thread,
    pub(super) remaining: u32,
    pub(super) consumed: u32,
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

    pub(super) fn monitor_info(&self) -> Option<(i64, Value)> {
        self.0
            .as_ref()
            .filter(|m| !m.released)
            .map(|m| (m.monitor_id, m.object.clone()))
    }

    pub(super) fn is_held(&self) -> bool {
        self.0.is_some()
    }

    pub(super) fn release(&mut self) -> Result<()> {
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
    pub(crate) resolved_constants:
        std::sync::OnceLock<Arc<ClassReferences<crate::vm::ResolvedConstantEntry>>>,
}

impl ClassRefBundle {
    #[inline]
    pub(crate) fn is_invalidated(&self) -> bool {
        self.method_refs.is_invalidated()
            || self.field_refs.is_invalidated()
            || self.alloc_refs.is_invalidated()
            || self
                .resolved_constants
                .get()
                .is_some_and(|t| t.is_invalidated())
    }
}

#[derive(Debug)]
pub(super) struct ClassRefTable {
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
    pub(super) fn ensure(&mut self, vm: &VM, class: &Arc<Class>, method: &Arc<Method>) -> usize {
        let cf_ptr = Frame::resolve_class_file_ptr(class, method);
        let base = ptr_set_base(cf_ptr);
        if let Some(Some(bundle)) = self.slots.get(base)
            && bundle.class_file_ptr == cf_ptr
            && !bundle.is_invalidated()
        {
            return base;
        }
        let way1 = base + 1;
        if let Some(Some(bundle)) = self.slots.get(way1)
            && bundle.class_file_ptr == cf_ptr
            && !bundle.is_invalidated()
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
            resolved_constants: std::sync::OnceLock::new(),
        };
        let way1 = base + 1;
        // Prefer an empty or invalidated way; otherwise evict way1 and promote new entry into way0.
        if self
            .slots
            .get(base)
            .is_some_and(|s| s.as_ref().is_none_or(ClassRefBundle::is_invalidated))
        {
            if let Some(slot) = self.slots.get_mut(base) {
                *slot = Some(bundle);
            }
            return base;
        }
        if self
            .slots
            .get(way1)
            .is_some_and(|s| s.as_ref().is_none_or(ClassRefBundle::is_invalidated))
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
    pub(super) slots: usize,
    pub(super) has_return_type: bool,
    pub(super) is_jit: bool,
    pub(super) monitor: MonitorGuard,
    _scoped_access: Option<Arc<ScopedAccess>>,
    pub(super) pop_frame_args: Option<Vec<Value>>,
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

/// Recorded active native Fast-JIT shadow-frame segment materialized on demand when stack
/// inspection (`Thread::frames`, `current_frame`, `AccessController`, etc.) occurs.
#[cfg(all(
    not(target_family = "wasm"),
    any(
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
    )
))]
#[derive(Clone, Copy, Debug)]
pub(crate) struct LazyShadowSegment {
    pub(crate) base_entry_len: usize,
    pub(crate) shadow_frame_top: usize,
    pub(crate) entry_shadow_frame_top: usize,
    pub(crate) exclude_top_frame: bool,
}

/// Undo action returned by `Thread::push_lazy_shadow_segment` and consumed on `Drop`.
#[cfg(all(
    not(target_family = "wasm"),
    any(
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
    )
))]
#[derive(Clone, Copy, Debug)]
pub(crate) enum LazyShadowGuardAction {
    Noop,
    Pop,
    Restore(LazyShadowSegment),
}

#[derive(Debug)]
pub(crate) struct JavaStack {
    pub(crate) entries: Vec<StackEntry>,
    #[cfg(all(
        not(target_family = "wasm"),
        any(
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
        )
    ))]
    pub(crate) lazy_shadows: Vec<LazyShadowSegment>,
    pub(super) free_frames: Vec<Arc<Frame>>,
    cached_frames: [Option<Arc<Frame>>; CACHED_FRAME_SLOTS],
    cached_frame_count: usize,
    pub(super) free_states: Vec<FrameState>,
    pub(super) pooled_slots: usize,
    pub(crate) used_slots: usize,
    pub(super) max_slots: usize,
    pub(super) overflow_reserve_depth: usize,
    pub(super) native_reentry_depth: usize,
    interpreted_targets: [Option<InterpretedTarget>; 64],
    pub(super) class_refs: ClassRefTable,
    pub(crate) reg_window: crate::reg_vm::RegWindow,
}

impl JavaStack {
    pub(super) fn new(max_slots: usize) -> Self {
        // Reserve modest initial Vec capacity so idle JVM/AWT/audio threads do not eagerly commit
        // ~13 MiB each for `max_slots` empty `StackEntry` slots (critical on 256 MiB PS3 Linux).
        let max_entries = max_slots.saturating_add(STACK_OVERFLOW_RESERVE_SLOTS);
        let initial_cap = if cfg!(any(target_arch = "powerpc64", target_arch = "mips")) {
            max_entries.min(64)
        } else {
            max_entries.min(4_096)
        };
        Self {
            entries: Vec::with_capacity(initial_cap),
            #[cfg(all(
                not(target_family = "wasm"),
                any(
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
                )
            ))]
            lazy_shadows: Vec::new(),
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
        reason = "Disjoint-field borrowing on JavaStack performs zero-refcount inline call push and single-pass JIT cold gating"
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
        jit_cold_gate: bool,
    ) -> Result<Option<MethodCall>> {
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
        let blocks_inline = (!class.is_verified_ok() && Thread::should_verify_class(vm, class))
            || (jit_cold_gate
                && vm
                    .compiler()
                    .is_some_and(|compiler| compiler.blocks_sync_stack_push(class, method)));
        if blocks_inline {
            return Ok(Some(MethodCall {
                class: Arc::clone(class),
                method: Arc::clone(method),
                intrinsic: crate::frame::IntrinsicBinding::Resolved(None),
                parameters: crate::frame::CallParameters::Stack(arg_count),
                has_return_type,
            }));
        }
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
        Ok(None)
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
    pub(super) fn can_push_interpreted(&mut self, vm: &VM, call: &MethodCall) -> bool {
        self.can_push_interpreted_in(vm, call, false)
    }

    pub(super) fn can_push_interpreted_in(
        &mut self,
        vm: &VM,
        call: &MethodCall,
        in_continuation: bool,
    ) -> bool {
        if vm.is_debug_active()
            || (!call.class.is_verified_ok() && Thread::should_verify_class(vm, &call.class))
            || (!in_continuation
                && vm.compiler().is_some_and(|compiler| {
                    compiler.blocks_sync_stack_push(&call.class, &call.method)
                }))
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
        if vm.method_registry().has_any_entry(
            call.class.name(),
            call.method.name(),
            call.method.descriptor(),
        ) {
            return false;
        }
        *slot = Some(InterpretedTarget {
            class: call.class.clone(),
            method: call.method.clone(),
        });
        true
    }

    pub(super) fn push_interpreted(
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

    /// Materializes the complete Java call stack, interleaving any active native lazy Fast-JIT
    /// shadow segments in exact outermost-to-innermost order.
    pub(super) fn frames_materialized(&self, thread: &Weak<Thread>) -> Vec<Arc<Frame>> {
        self.frames_materialized_from(thread, 0)
    }

    /// Materializes the Java call stack starting at `entries[start_depth..]`, interleaving any
    /// active native lazy Fast-JIT shadow segments in exact outermost-to-innermost order.
    pub(super) fn frames_materialized_from(
        &self,
        thread: &Weak<Thread>,
        start_depth: usize,
    ) -> Vec<Arc<Frame>> {
        #[cfg(all(
            not(target_family = "wasm"),
            any(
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
            )
        ))]
        if !self.lazy_shadows.is_empty() {
            debug_assert!(
                self.lazy_shadows.is_sorted_by_key(|seg| seg.base_entry_len),
                "lazy_shadows must be ordered by non-decreasing base_entry_len"
            );
            let entries = self.entries.get(start_depth..).unwrap_or(&[]);
            let mut out = Vec::with_capacity(entries.len() + self.lazy_shadows.len() * 4);
            let mut seg_idx = self
                .lazy_shadows
                .partition_point(|seg| seg.base_entry_len <= start_depth);
            for (offset, entry) in entries.iter().enumerate() {
                out.push(entry.frame.clone());
                let depth_after = start_depth + offset + 1;
                while let Some(seg) = self.lazy_shadows.get(seg_idx) {
                    if seg.base_entry_len < depth_after {
                        seg_idx += 1;
                        continue;
                    }
                    if seg.base_entry_len > depth_after {
                        break;
                    }
                    seg_idx += 1;
                    let (entry_bci, extra) = crate::fast_jit::expand_lazy_shadow_segment(seg);
                    if let Some(bci) = entry_bci {
                        entry.frame.set_program_counter(bci);
                    }
                    for (class, method, bci) in extra {
                        let frame = Arc::new(Frame::new(thread, &class, &method));
                        frame.set_program_counter(bci);
                        out.push(frame);
                    }
                }
            }
            return out;
        }
        let _ = thread;
        self.entries
            .get(start_depth..)
            .unwrap_or(&[])
            .iter()
            .map(|entry| entry.frame.clone())
            .collect()
    }

    /// Captures raw `(Class, Method, program_counter)` tuples starting at `entries[start_depth..]`,
    /// interleaving any active native lazy Fast-JIT shadow segments in exact outermost-to-innermost
    /// order without allocating [`Frame`] wrappers.
    pub(super) fn frames_raw_from(
        &self,
        start_depth: usize,
    ) -> Vec<(Arc<Class>, Arc<Method>, usize)> {
        let entries = self.entries.get(start_depth..).unwrap_or(&[]);
        #[cfg(all(
            not(target_family = "wasm"),
            any(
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
            )
        ))]
        if !self.lazy_shadows.is_empty() {
            debug_assert!(
                self.lazy_shadows.is_sorted_by_key(|seg| seg.base_entry_len),
                "lazy_shadows must be ordered by non-decreasing base_entry_len"
            );
            let mut out = Vec::with_capacity(entries.len() + self.lazy_shadows.len() * 4);
            let mut seg_idx = self
                .lazy_shadows
                .partition_point(|seg| seg.base_entry_len <= start_depth);
            for (offset, entry) in entries.iter().enumerate() {
                let base_idx = out.len();
                out.push((
                    entry.frame.class().clone(),
                    entry.frame.method().clone(),
                    entry.frame.program_counter(),
                ));
                let depth_after = start_depth + offset + 1;
                while let Some(seg) = self.lazy_shadows.get(seg_idx) {
                    if seg.base_entry_len < depth_after {
                        seg_idx += 1;
                        continue;
                    }
                    if seg.base_entry_len > depth_after {
                        break;
                    }
                    seg_idx += 1;
                    let (entry_bci, extra) = crate::fast_jit::expand_lazy_shadow_segment(seg);
                    if let Some(bci) = entry_bci
                        && let Some(base_slot) = out.get_mut(base_idx)
                    {
                        base_slot.2 = bci;
                    }
                    out.extend(extra);
                }
            }
            return out;
        }
        entries
            .iter()
            .map(|entry| {
                (
                    entry.frame.class().clone(),
                    entry.frame.method().clone(),
                    entry.frame.program_counter(),
                )
            })
            .collect()
    }

    /// Returns the logical innermost frame, materializing the top lazy shadow frame if active.
    pub(super) fn current_frame_materialized(&self, thread: &Weak<Thread>) -> Result<Arc<Frame>> {
        #[cfg(all(
            not(target_family = "wasm"),
            any(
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
            )
        ))]
        if let Some(seg) = self.lazy_shadows.last()
            && seg.base_entry_len == self.entries.len()
        {
            let (entry_bci, extra) = crate::fast_jit::expand_lazy_shadow_segment(seg);
            if let Some(bci) = entry_bci
                && let Some(entry) = self.entries.last()
            {
                entry.frame.set_program_counter(bci);
            }
            if let Some((class, method, bci)) = extra.into_iter().last() {
                let frame = Arc::new(Frame::new(thread, &class, &method));
                frame.set_program_counter(bci);
                return Ok(frame);
            }
        }
        let _ = thread;
        let entry = self
            .entries
            .last()
            .ok_or_else(|| InternalError("No frame".to_string()))?;
        Ok(entry.frame.clone())
    }

    /// Returns the logical frame count including any active lazy Fast-JIT shadow frames.
    pub(super) fn materialized_frame_count(&self) -> usize {
        #[cfg(all(
            not(target_family = "wasm"),
            any(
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
            )
        ))]
        if !self.lazy_shadows.is_empty() {
            let mut extra_total = 0usize;
            for seg in &self.lazy_shadows {
                let (_, extra) = crate::fast_jit::expand_lazy_shadow_segment(seg);
                extra_total += extra.len();
            }
            return self.entries.len() + extra_total;
        }
        self.entries.len()
    }

    pub(super) fn push(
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

    pub(super) fn check_capacity(
        &self,
        slots: usize,
        class: &Class,
        method: &Method,
    ) -> Result<()> {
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

    pub(super) fn push_jit(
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
    pub(super) fn push_native(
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

    #[cfg(target_family = "wasm")]
    pub(super) fn push_fast_shadow_frame(&mut self, frame: Arc<Frame>) {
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

    pub(super) fn pop(&mut self) -> Option<StackEntry> {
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

    pub(super) fn recycle(&mut self, frame: Arc<Frame>, state: Option<FrameState>) {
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

pub(super) enum DispatchResult {
    FramePushed,
    Completed(Option<Value>),
}

/// Reconstructed frame input passed from Tier-2 fast-JIT deoptimization into the Register VM.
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

pub(super) enum InterpreterExit {
    Boundary(BatchExit),
    Completed(Option<Value>),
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
    Osr {
        osr_bci: usize,
    },
}

pub(super) struct ExecutionBoundary<'a> {
    pub(super) thread: &'a Thread,
    pub(super) depth: usize,
    pub(super) monitor_checkpoint: u64,
    pub(super) completed: bool,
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
pub(super) struct ActiveFrame<'a> {
    pub(super) thread: &'a Thread,
    pub(super) depth: usize,
    pub(super) frame: Arc<Frame>,
    pub(super) state: FrameState,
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
pub(super) struct RestoredActiveFrameGuard<'a, 'b> {
    active: &'a mut ActiveFrame<'b>,
}

impl<'a, 'b> RestoredActiveFrameGuard<'a, 'b> {
    pub(super) fn enter(active: &'a mut ActiveFrame<'b>) -> Self {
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
    pub(super) thread: &'a Thread,
}

impl Drop for StackOverflowReserve<'_> {
    fn drop(&mut self) {
        let mut stack = self.thread.stack.write();
        stack.overflow_reserve_depth = stack.overflow_reserve_depth.saturating_sub(1);
    }
}

pub(super) struct NativeReentryGuard<'a> {
    pub(super) thread: &'a Thread,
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
pub(super) struct ParkState {
    pub(super) permit: AtomicBool,
    #[cfg(not(target_family = "wasm"))]
    pub(super) parked: AtomicBool,
    pub(super) interrupted: AtomicBool,
    pub(super) notify: Arc<Notify>,
    /// Dedicated notifier for `Thread.sleep` wakeups (interrupt / async stop / expired coop timer)
    /// so `LockSupport.unpark` never wakes a sleeping thread prematurely.
    pub(super) sleep_notify: Arc<Notify>,
}

impl ParkState {
    /// Create a new `ParkState`.
    pub(super) fn new() -> Self {
        Self {
            permit: AtomicBool::new(false),
            #[cfg(not(target_family = "wasm"))]
            parked: AtomicBool::new(false),
            interrupted: AtomicBool::new(false),
            notify: Arc::new(Notify::new()),
            sleep_notify: Arc::new(Notify::new()),
        }
    }
}

#[cfg(not(target_family = "wasm"))]
pub(super) struct ParkedFlagGuard<'a>(&'a AtomicBool);

#[cfg(not(target_family = "wasm"))]
impl<'a> ParkedFlagGuard<'a> {
    #[inline]
    pub(super) fn enter(flag: &'a AtomicBool) -> Self {
        flag.store(true, Ordering::SeqCst);
        Self(flag)
    }
}

#[cfg(not(target_family = "wasm"))]
impl Drop for ParkedFlagGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Cooperative per-thread suspension and asynchronous stop state (`Thread.suspend0`,
/// `Thread.resume0`, `Thread.stop0`).
#[derive(Debug, Default)]
pub(super) struct ThreadControlState {
    /// Fast-path indicator checked at interpreter safepoints; true whenever `suspended` or
    /// `has_pending_stop` is set.
    pub(super) pending: AtomicBool,
    pub(super) suspended: AtomicBool,
    pub(super) has_pending_stop: AtomicBool,
    pub(super) pending_stop: Mutex<Option<Value>>,
    pub(super) notify: Notify,
}

/// Active privileged boundary pushed by Java <= 11 native `AccessController.doPrivileged` or
/// VM-internal privileged operations.
#[derive(Clone, Debug)]
pub(super) struct PrivilegedFrame {
    pub(super) token: usize,
    pub(super) frame_depth: usize,
    pub(super) caller_class: Option<Arc<Class>>,
    pub(super) context: Option<Value>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ConfigurationBuilder, VM};
    use ristretto_classfile::attributes::{Attribute, Instruction};
    use ristretto_classfile::{
        ClassAccessFlags, ClassFile, ConstantPool, JAVA_8, MethodAccessFlags,
    };
    use ristretto_classloader::{ClassPath, ClassPathEntry, Memory};

    #[expect(
        clippy::too_many_lines,
        reason = "exercises all push_inline_call validation/overflow arms and frame recycling eviction"
    )]
    #[tokio::test]
    async fn push_inline_call_errors_and_frame_recycle_eviction() -> Result<()> {
        // Synthetic class with:
        // - `caller()V` (max_stack=4, max_locals=4)
        // - `needsTwo(II)V` (max_stack=1, max_locals=1 -> param_slots=2 > max_locals=1)
        // - `okOne(I)V` (max_stack=1, max_locals=2)
        let mut cp = ConstantPool::new();
        let this_cls = cp.add_class("StackEdgeTest")?;
        let super_cls = cp.add_class("java/lang/Object")?;
        let code_name = cp.add_utf8("Code")?;
        let ok_mref = cp.add_method_ref(this_cls, "okOne", "(I)V")?;
        let bad_mref = cp.add_method_ref(this_cls, "needsTwo", "(II)V")?;
        let m_caller = ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: cp.add_utf8("caller")?,
            descriptor_index: cp.add_utf8("()V")?,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 4,
                max_locals: 4,
                code: vec![Instruction::Return],
                exception_table: Vec::new(),
                attributes: Vec::new(),
            }],
        };
        let m_bad = ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: cp.add_utf8("needsTwo")?,
            descriptor_index: cp.add_utf8("(II)V")?,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 1,
                max_locals: 1,
                code: vec![Instruction::Return],
                exception_table: Vec::new(),
                attributes: Vec::new(),
            }],
        };
        let m_ok = ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: cp.add_utf8("okOne")?,
            descriptor_index: cp.add_utf8("(I)V")?,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 1,
                max_locals: 2,
                code: vec![Instruction::Return],
                exception_table: Vec::new(),
                attributes: Vec::new(),
            }],
        };
        let cf = ClassFile {
            version: JAVA_8,
            constant_pool: cp,
            access_flags: ClassAccessFlags::PUBLIC,
            this_class: this_cls,
            super_class: super_cls,
            methods: vec![m_caller, m_bad, m_ok],
            ..Default::default()
        };
        let mut bytes = Vec::new();
        cf.to_bytes(&mut bytes)?;
        let memory = Memory::new("stack-edge");
        memory.add_class(&bytes).await?;

        let vm = VM::new(
            ConfigurationBuilder::new()
                .class_path(ClassPath::new(vec![ClassPathEntry::Memory(memory)]))
                .verify_mode(crate::VerifyMode::None)
                .interpreted(true)
                .build()?,
        )
        .await?;
        let thread = vm.primordial_thread().await?;
        let gc = vm.garbage_collector();
        let cls = thread.class("StackEdgeTest").await?;
        let caller_m = cls.try_get_method("caller", "()V")?;
        let ok_m = cls.try_get_method("okOne", "(I)V")?;

        let caller_frame = Arc::new(Frame::new(&thread.thread, &cls, &caller_m));
        // Populate resolved method refs for `ok_mref` and `bad_mref`.
        let _ = crate::instruction::resolve_method_ref(&caller_frame, ok_mref, InvokeKind::Static)
            .await?;
        let _ = crate::instruction::resolve_method_ref(&caller_frame, bad_mref, InvokeKind::Static)
            .await?;

        let mut stack = JavaStack::new(16);
        // 1. Missing cached class refs -> error
        assert!(
            stack
                .push_inline_call(
                    &thread,
                    &vm,
                    gc,
                    999,
                    ok_mref,
                    InvokeKind::Static,
                    InlineTargetKind::Static,
                    1,
                    false,
                    false,
                )
                .is_err()
        );

        let refs_slot = stack.class_refs.ensure(&vm, &cls, &caller_m);
        // 2. Missing cached inline call target (invalid cp_idx) -> error
        assert!(
            stack
                .push_inline_call(
                    &thread,
                    &vm,
                    gc,
                    refs_slot,
                    0,
                    InvokeKind::Static,
                    InlineTargetKind::Static,
                    1,
                    false,
                    false,
                )
                .is_err()
        );

        // 3. Missing caller frame -> error
        assert!(
            stack
                .push_inline_call(
                    &thread,
                    &vm,
                    gc,
                    refs_slot,
                    ok_mref,
                    InvokeKind::Static,
                    InlineTargetKind::Static,
                    1,
                    false,
                    false,
                )
                .is_err()
        );

        // Push a real caller frame with empty operand stack.
        let mut caller_state = FrameState::default();
        let _ = caller_state.unpin_for_sync(gc);
        caller_state.stack.reset_unpinned(4);
        caller_state.locals.reset_from_slice_unpinned(&[], 4, false);
        stack.entries.push(StackEntry {
            frame: caller_frame,
            state: Some(caller_state),
            slots: 8,
            has_return_type: false,
            is_jit: false,
            monitor: MonitorGuard::default(),
            _scoped_access: None,
            pop_frame_args: None,
        });
        stack.used_slots = 8;

        // 4. OperandStackUnderflow when caller stack has 0 items but callee wants 1 arg.
        let err = stack
            .push_inline_call(
                &thread,
                &vm,
                gc,
                refs_slot,
                ok_mref,
                InvokeKind::Static,
                InlineTargetKind::Static,
                1,
                false,
                false,
            )
            .unwrap_err();
        assert!(matches!(err, crate::Error::OperandStackUnderflow));

        // 5. `param_slots > max_locals` error after pushing 2 int args onto caller stack.
        {
            let st = stack
                .entries
                .last_mut()
                .and_then(|e| e.state.as_mut())
                .expect("caller state");
            st.stack.push_int(1)?;
            st.stack.push_int(2)?;
        }
        assert!(
            stack
                .push_inline_call(
                    &thread,
                    &vm,
                    gc,
                    refs_slot,
                    bad_mref,
                    InvokeKind::Static,
                    InlineTargetKind::Static,
                    2,
                    false,
                    false,
                )
                .is_err()
        );

        // 6. StackOverflowError (reserve_depth == 0) and emergency reserve exhausted (reserve_depth > 0).
        stack.used_slots = stack.max_slots;
        assert!(
            stack
                .push_inline_call(
                    &thread,
                    &vm,
                    gc,
                    refs_slot,
                    ok_mref,
                    InvokeKind::Static,
                    InlineTargetKind::Static,
                    1,
                    false,
                    false,
                )
                .is_err()
        );
        stack.overflow_reserve_depth = 1;
        stack.used_slots = stack.max_slots + STACK_OVERFLOW_RESERVE_SLOTS;
        assert!(
            stack
                .push_inline_call(
                    &thread,
                    &vm,
                    gc,
                    refs_slot,
                    ok_mref,
                    InvokeKind::Static,
                    InlineTargetKind::Static,
                    1,
                    false,
                    false,
                )
                .is_err()
        );
        stack.overflow_reserve_depth = 0;
        stack.used_slots = 8;

        // 7. Successful `push_inline_call` + 3-way `recycle` eviction into `free_frames`.
        assert!(
            stack
                .push_inline_call(
                    &thread,
                    &vm,
                    gc,
                    refs_slot,
                    ok_mref,
                    InvokeKind::Static,
                    InlineTargetKind::Static,
                    1,
                    false,
                    false,
                )?
                .is_none()
        );
        let popped = stack.pop().expect("popped inline frame");
        stack.recycle(popped.frame, popped.state);
        let f1 = Arc::new(Frame::new(&thread.thread, &cls, &ok_m));
        let f2 = Arc::new(Frame::new(&thread.thread, &cls, &ok_m));
        stack.recycle(f1, Some(FrameState::default()));
        stack.recycle(f2, Some(FrameState::default()));
        assert!(!stack.free_frames.is_empty());
        Ok(())
    }

    #[test]
    fn java_stack_initial_capacity_is_bounded() {
        let max_slots = crate::configuration::DEFAULT_MAX_JAVA_STACK_SIZE
            / crate::configuration::JAVA_STACK_SLOT_SIZE;
        let max_entries = max_slots.saturating_add(STACK_OVERFLOW_RESERVE_SLOTS);
        let expected_cap = if cfg!(any(target_arch = "powerpc64", target_arch = "mips")) {
            max_entries.min(64)
        } else {
            max_entries.min(4_096)
        };
        let stack = JavaStack::new(max_slots);
        assert_eq!(stack.entries.capacity(), expected_cap);
        assert!(stack.entries.capacity() < max_entries);

        let small_stack = JavaStack::new(16);
        let small_max_entries = 16 + STACK_OVERFLOW_RESERVE_SLOTS;
        let expected_small_cap = if cfg!(any(target_arch = "powerpc64", target_arch = "mips")) {
            small_max_entries.min(64)
        } else {
            small_max_entries.min(4_096)
        };
        assert_eq!(small_stack.entries.capacity(), expected_small_cap);
    }
}
