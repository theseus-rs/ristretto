//! Zero-`unsafe` flat register-window execution engine for the Stage-3 Register-Based Bytecode VM.
//!
//! Runs identically on both native (`-Xint` and Tier-0 warmup) and `wasm32-wasip3` (WASI).
//! Executes synchronous Java-to-Java calls, returns, flat fields/arrays/allocations, switches, and
//! borrowed-reference `SyncFast`/`AsyncFast` intrinsics inside a single flat register window
//! (`RegWindow`) without leaving `JavaStack` or allocating per-call `Frame`/`FrameState` objects.

mod support;
#[cfg(test)]
mod tests;

use super::ir::{InvokeOpKind, RegOp, RegProgram, ReturnNarrow};
use super::{CachedRegMethod, RegCallIcKind, RegFrameEntry};
use crate::Error::InternalError;
use crate::JavaError::{
    ArithmeticException, ArrayIndexOutOfBoundsException, NegativeArraySizeException,
    NullPointerException,
};
use crate::flat_fast;
use crate::frame::{BatchExit, ExecutionResult};
use crate::local_variables::FrameValue;
use crate::thread::{InstructionBudget, JavaStack, Thread};
use crate::{Result, VM};
use ristretto_classloader::gc_object::{flat_array_alloc_size, primitive_array_type_info};
use ristretto_classloader::{Class, FastArrayAccess, FastRefStore, Method, Value};
use ristretto_gc::{
    GarbageCollector, HeapRef, TYPE_ID_CHAR_ARRAY, TYPE_ID_DOUBLE_ARRAY, TYPE_ID_FLOAT_ARRAY,
    TYPE_ID_INT_ARRAY, TYPE_ID_LONG_ARRAY, TYPE_ID_SHORT_ARRAY,
};
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};
use support::{
    ColdInvokeOutcome, array_type_from_code, can_inline_ic_callee_in_reg_vm, dcmp, exec_fallback,
    exec_ic_hit_cold, exec_invoke_miss_cold, expect_double, expect_float, expect_int, expect_long,
    expect_obj, fcmp, init_reg_batch, materialize_to_java_stack, narrow_int, try_check_type_sync,
    try_resolve_anewarray_sync, try_resolve_field_sync, try_resolve_ldc_sync, try_resolve_new_sync,
};

/// Maximum backward-branch / call ticks executed in one synchronous Register-VM batch before
/// checking cooperative safepoints and returning control to the async trampoline.
pub(crate) const REG_VM_BATCH_TICKS: usize = 4096;

/// Backward-branch count triggering Hot-Loop On-Stack Replacement (OSR) into the native fast JIT.
/// On native hosts, `448` stays strictly above cold-startup loop counts (e.g. `StartupToFirstIter`
/// executes 400 loop backedges in `main`) while ensuring single-call benchmark/server driver loops
/// escape the interpreter during warmup instead of paying repeated interp->JIT boundary crossings.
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
const OSR_BACKEDGE_THRESHOLD: u32 = 448;
#[cfg(target_family = "wasm")]
const OSR_BACKEDGE_THRESHOLD: u32 = 4096;
/// Higher synchronous OSR threshold for JDK helper methods on native tiered mode so short-lived
/// bootstrap loops enqueue background Tier-1 at [`OSR_BACKEDGE_THRESHOLD`] without stalling the
/// mutator thread on a multi-millisecond synchronous OSR compile.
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
const OSR_JDK_BACKEDGE_THRESHOLD: u32 = 16_384;

/// Outcome of a synchronous Register-VM batch executed inside `run_sync_interpreter`.
pub(crate) enum RegBatchOutcome {
    /// Method could not use Register-VM (e.g. `jsr`/`ret` or non-canonical resume cursor);
    /// caller should fall back to the stack-based interpreter for this frame.
    UseStackInterpreter,
    /// Root frame returned cleanly with an optional unrooted [`FrameValue`] (`None` = `void`).
    RootReturn(Option<FrameValue>),
    /// Hit a cold boundary (`Async`, `Fault`, `Yield`, or `Complete(Call)` for JIT/sync/native)
    /// after materializing all active nested Register-VM frames onto `JavaStack.entries`.
    Exit(BatchExit),
    /// Execute a non-synchronized synchronous intrinsic (or `SyncFast` fallback) inside
    /// `run_sync_interpreter` after materializing `reg_window` onto `JavaStack.entries`.
    InlineSyncIntrinsic {
        func: crate::intrinsic_methods::SyncIntrinsicMethod,
        params: crate::Parameters,
        has_return_type: bool,
        class: Arc<Class>,
        method: Arc<Method>,
    },
    /// Root frame reached a hot empty-stack loop header eligible for native JIT On-Stack
    /// Replacement (OSR) at bytecode offset `osr_bci` after materializing onto `JavaStack.entries`.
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
    Osr { osr_bci: usize },
}

/// Refunds any unmaterialized nested Register-VM frame stack slots and clears `stack.reg_window`
/// so an escaping `Err` can never leak `stack.used_slots` or retain stale GC roots in
/// `stack.reg_window.regs`.
fn cleanup_reg_window_on_error(stack: &mut JavaStack) {
    for entry in stack.reg_window.frames.drain(..) {
        stack.used_slots = stack.used_slots.saturating_sub(entry.slots);
    }
    stack.reg_window.regs.clear();
}

#[cold]
#[inline(never)]
fn empty_frames_err() -> crate::Error {
    InternalError("Register VM frame stack unexpectedly empty".to_owned())
}

#[cold]
#[inline(never)]
fn exit_fault_cold(
    thread: &Thread,
    vm: &VM,
    stack: &mut JavaStack,
    pc: usize,
    err: crate::Error,
) -> Result<RegBatchOutcome> {
    materialize_to_java_stack(thread, vm, stack, pc, 0)?;
    Ok(RegBatchOutcome::Exit(BatchExit::Fault(err)))
}

#[cold]
#[inline(never)]
fn exit_oob_reg_cold(
    thread: &Thread,
    vm: &VM,
    stack: &mut JavaStack,
    pc: usize,
    reg: usize,
) -> Result<RegBatchOutcome> {
    exit_fault_cold(
        thread,
        vm,
        stack,
        pc,
        InternalError(format!("Register index out of bounds: {reg}")),
    )
}

#[cold]
#[inline(never)]
fn exit_async_cold(
    thread: &Thread,
    vm: &VM,
    stack: &mut JavaStack,
    pc: usize,
) -> Result<RegBatchOutcome> {
    let jvm_idx = stack
        .reg_window
        .frames
        .last()
        .ok_or_else(|| InternalError("Register VM frame stack unexpectedly empty".to_owned()))?
        .cached
        .program
        .jvm_idx_at(pc);
    let Some(ins) = stack
        .reg_window
        .frames
        .last()
        .and_then(|frame| frame.cached.method.code().get(jvm_idx).cloned())
    else {
        return exit_fault_cold(
            thread,
            vm,
            stack,
            pc,
            InternalError(format!("Missing JVM instruction at {jvm_idx}")),
        );
    };
    materialize_to_java_stack(thread, vm, stack, pc, 0)?;
    Ok(RegBatchOutcome::Exit(BatchExit::Async(ins)))
}

#[cold]
#[inline(never)]
fn exit_yield_cold(
    thread: &Thread,
    vm: &VM,
    stack: &mut JavaStack,
    pc: usize,
    is_yield: bool,
) -> Result<RegBatchOutcome> {
    materialize_to_java_stack(thread, vm, stack, pc, 0)?;
    Ok(RegBatchOutcome::Exit(if is_yield {
        BatchExit::Yield
    } else {
        BatchExit::Complete(ExecutionResult::Continue)
    }))
}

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
#[cold]
#[inline(never)]
fn check_osr_backedge_cold(
    thread: &Thread,
    vm: &VM,
    stack: &mut JavaStack,
    pc: usize,
    next_be: u32,
) -> Result<Option<RegBatchOutcome>> {
    let Some(compiler) = vm.compiler() else {
        return Ok(None);
    };
    if compiler.is_bootstrapping() {
        return Ok(None);
    }
    let Some(frame) = stack.reg_window.frames.last() else {
        return Ok(None);
    };
    let Some(osr_jvm_idx) = frame.cached.program.osr_header_jvm_idx(pc) else {
        return Ok(None);
    };
    if frame
        .cached
        .method
        .access_flags()
        .contains(ristretto_classfile::MethodAccessFlags::SYNCHRONIZED)
    {
        return Ok(None);
    }
    if stack.reg_window.frames.len() <= 1
        && stack
            .entries
            .last()
            .is_none_or(crate::thread::StackEntry::has_held_monitor)
    {
        return Ok(None);
    }
    let Some(osr_bci) = frame.cached.method.instruction_offset(osr_jvm_idx) else {
        return Ok(None);
    };
    let trigger_osr = {
        #[cfg(not(target_family = "wasm"))]
        let jdk_batch = vm.configuration().batch_compilation()
            && crate::jit::is_jdk_class_name(frame.cached.class.name());
        #[cfg(target_family = "wasm")]
        let jdk_batch = false;

        if jdk_batch {
            #[cfg(not(target_family = "wasm"))]
            {
                if next_be == OSR_BACKEDGE_THRESHOLD {
                    let _ = compiler.enqueue_tier1_background_prio(
                        vm,
                        &frame.cached.class,
                        &frame.cached.method,
                        true,
                    );
                }
                if next_be == OSR_JDK_BACKEDGE_THRESHOLD {
                    true
                } else {
                    compiler.osr_bci_status(&frame.cached.method, osr_bci) == Some(true)
                }
            }
            #[cfg(target_family = "wasm")]
            {
                false
            }
        } else if next_be == OSR_BACKEDGE_THRESHOLD {
            true
        } else {
            match compiler.osr_bci_status(&frame.cached.method, osr_bci) {
                // Re-enter already-compiled OSR entry immediately while Tier-1
                // compiles or after cooperative yield.
                Some(true) => true,
                // Never retry a permanently rejected OSR loop header.
                Some(false) => false,
                // Compile a second hot loop in the same method once it heats up.
                None => next_be.trailing_zeros() >= 10,
            }
        }
    };
    if trigger_osr {
        support::materialize_to_java_stack_with_osr(thread, vm, stack, pc, 0, Some(osr_jvm_idx))?;
        return Ok(Some(RegBatchOutcome::Osr { osr_bci }));
    }
    Ok(None)
}

#[inline]
fn frame_value_matches_field_kind(
    kind: ristretto_classloader::FlatFieldKind,
    value: FrameValue,
) -> bool {
    matches!(
        (kind, value),
        (
            ristretto_classloader::FlatFieldKind::Boolean
                | ristretto_classloader::FlatFieldKind::Byte
                | ristretto_classloader::FlatFieldKind::Char
                | ristretto_classloader::FlatFieldKind::Short
                | ristretto_classloader::FlatFieldKind::Int,
            FrameValue::Int(_)
        ) | (
            ristretto_classloader::FlatFieldKind::Long,
            FrameValue::Long(_)
        ) | (
            ristretto_classloader::FlatFieldKind::Float,
            FrameValue::Float(_)
        ) | (
            ristretto_classloader::FlatFieldKind::Double,
            FrameValue::Double(_)
        ) | (
            ristretto_classloader::FlatFieldKind::Reference,
            FrameValue::Object(_)
        )
    )
}

#[inline]
fn try_exec_indy_construct_fast(
    vm: &VM,
    gc: &GarbageCollector,
    cur_cached: &CachedRegMethod,
    cur_prog: &RegProgram,
    regs: &mut [FrameValue],
    site: u16,
) -> Option<()> {
    if cfg!(feature = "execution-profile")
        || crate::jvmti::any_field_watches_active()
        || cur_cached.invalidated.load(Ordering::Acquire)
    {
        return None;
    }
    let site_usize = usize::from(site);
    let site_info = cur_prog.indy_sites.get(site_usize)?;
    let ic_cell = cur_cached.indy_ctor_ics.get(site_usize)?;
    let plan = if let Some(cached_plan) = ic_cell.get() {
        cached_plan
    } else {
        let fetched = vm.call_site_cache().get_direct_constructor_sync(
            &cur_cached.class,
            &cur_cached.method,
            site_info.bci as usize,
        )?;
        if fetched.trivial_stores.is_none()
            || !fetched.target_class.is_initialized().unwrap_or(false)
        {
            return None;
        }
        let _ = ic_cell.set(fetched);
        ic_cell.get()?
    };
    let stores = plan.trivial_stores.as_deref()?;
    if plan.target_class.redefinition_version() != 0
        || !plan.target_class.is_initialized().unwrap_or(false)
        || site_info.arg_len != plan.param_count
    {
        return None;
    }
    let arg_start = site_info.arg_start as usize;
    let arg_len = usize::from(site_info.arg_len);
    let arg_regs = cur_prog.call_arg_regs.get(arg_start..arg_start + arg_len)?;
    // Validate every source register matches its target field kind before allocating so
    // unverified bytecode falls back cleanly without side effects.
    for store in stores {
        let &arg_reg = arg_regs.get(usize::from(store.param_index))?;
        let val = *regs.get(usize::from(arg_reg))?;
        if !frame_value_matches_field_kind(store.kind, val) {
            return None;
        }
    }
    let href = gc.try_alloc_flat_fast_unrooted(plan.alloc_size as usize, plan.type_id, 0, 0)?;
    for store in stores {
        let &arg_reg = arg_regs.get(usize::from(store.param_index))?;
        let val = *regs.get(usize::from(arg_reg))?;
        flat_fast::write_field(
            gc,
            href,
            store.byte_offset,
            store.kind,
            val,
            store.is_volatile,
            false,
        )
        .ok()?;
    }
    if plan.freeze_final_fields {
        std::sync::atomic::fence(Ordering::Release);
    }
    let dst_slot = regs.get_mut(usize::from(site_info.dst))?;
    *dst_slot = FrameValue::Object(href);
    Some(())
}

/// Executes a synchronous Register-VM batch starting from the top frame of `stack.entries`.
///
/// Returns `RegBatchOutcome::UseStackInterpreter` when the top frame is not eligible for the
/// Register VM (e.g. `jsr`/`ret`, pinned standalone test stack, or non-canonical resume cursor).
#[inline(never)]
pub(crate) fn execute_reg_batch<const ACCOUNT: bool>(
    thread: &Thread,
    vm: &VM,
    stack: &mut JavaStack,
    budget: &mut InstructionBudget<'_>,
    in_continuation: bool,
) -> Result<RegBatchOutcome> {
    let result = execute_reg_batch_inner::<ACCOUNT>(thread, vm, stack, budget, in_continuation);
    if result.is_err() {
        cleanup_reg_window_on_error(stack);
    }
    result
}

/// Frame-transition action returned when the inner register-dispatch loop exits to mutate
/// `stack.reg_window.frames` or check OSR on a hot backedge.
enum FrameStep {
    Invoke {
        kind: InvokeOpKind,
        cp: u16,
        site: u16,
    },
    ReturnVoid,
    ReturnVoidFreeze,
    ReturnVal(FrameValue),
    Fallback(u32),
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
    CheckOsr(u32),
}

#[expect(
    clippy::too_many_lines,
    reason = "Tight single-loop register bytecode VM covers all JVM opcodes without indirection"
)]
fn execute_reg_batch_inner<const ACCOUNT: bool>(
    thread: &Thread,
    vm: &VM,
    stack: &mut JavaStack,
    budget: &mut InstructionBudget<'_>,
    in_continuation: bool,
) -> Result<RegBatchOutcome> {
    let gc: &Arc<GarbageCollector> = vm.garbage_collector();
    let is_interpreted = vm
        .compiler()
        .is_none_or(crate::jit::Compiler::is_interpreted);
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
    let track_jit = !is_interpreted
        && !vm
            .compiler()
            .is_some_and(crate::jit::Compiler::is_bootstrapping);
    #[cfg(not(any(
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
    )))]
    let track_jit = !is_interpreted;
    let finalization_enabled = vm.configuration().finalization_enabled();

    let Some(mut pc) = init_reg_batch(vm, stack) else {
        return Ok(RegBatchOutcome::UseStackInterpreter);
    };
    let mut cur_base: usize = 0;
    let mut ticks_remaining = REG_VM_BATCH_TICKS;
    let mut cached_thread_arc: Option<Arc<Thread>> = None;
    let reg_vm_epoch = vm.reg_vm_cache().invalidation_epoch();
    let method_ref_epoch = vm.method_ref_cache().epoch();

    macro_rules! exit_fault {
        ($err:expr) => {{
            return exit_fault_cold(thread, vm, stack, pc, $err);
        }};
    }

    macro_rules! try_fault {
        ($expr:expr) => {
            match $expr {
                Ok(val) => val,
                Err(err) => return exit_fault_cold(thread, vm, stack, pc, err),
            }
        };
    }

    macro_rules! exit_async_cur {
        () => {{
            return exit_async_cold(thread, vm, stack, pc);
        }};
    }

    macro_rules! exit_yield {
        ($is_yield:expr) => {{
            return exit_yield_cold(thread, vm, stack, pc, $is_yield);
        }};
    }

    'frame: loop {
        let (next_pc, step): (usize, FrameStep) = {
            let mut pc = pc;
            let cur_cached: &CachedRegMethod = &stack
                .reg_window
                .frames
                .last()
                .ok_or_else(empty_frames_err)?
                .cached;
            let cur_prog = &cur_cached.program;
            let ops: &[RegOp] = &cur_prog.ops;
            let Some(regs) = stack.reg_window.regs.get_mut(cur_base..) else {
                return exit_oob_reg_cold(thread, vm, stack, pc, 0);
            };

            macro_rules! exit_fault {
                ($err:expr) => {{
                    return exit_fault_cold(thread, vm, stack, pc, $err);
                }};
            }
            macro_rules! try_fault {
                ($res:expr) => {
                    match $res {
                        Ok(val) => val,
                        Err(err) => exit_fault!(err),
                    }
                };
            }
            macro_rules! exit_async_cur {
                () => {{
                    return exit_async_cold(thread, vm, stack, pc);
                }};
            }
            macro_rules! exit_yield {
                ($is_yield:expr) => {{
                    return exit_yield_cold(thread, vm, stack, pc, $is_yield);
                }};
            }
            macro_rules! handle_backedge {
                ($profile:expr, $prog:expr) => {{
                    let prog: &RegProgram = $prog;
                    if $profile && track_jit {
                        let prev_be = prog.profile.backedges.load(Ordering::Relaxed);
                        let next_be = prev_be.wrapping_add(1);
                        prog.profile.backedges.store(next_be, Ordering::Relaxed);
                        #[cfg(any(
                            target_family = "wasm",
                            all(
                                target_arch = "powerpc64",
                                target_endian = "big",
                                target_os = "linux"
                            ),
                            all(
                                target_arch = "mips",
                                target_endian = "little",
                                target_os = "linux"
                            ),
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
                        if !ACCOUNT && next_be >= OSR_BACKEDGE_THRESHOLD {
                            break (pc, FrameStep::CheckOsr(next_be));
                        }
                        let _ = next_be;
                    }
                    ticks_remaining = ticks_remaining.saturating_sub(1);
                    if ticks_remaining == 0 {
                        exit_yield!(true);
                    }
                    if thread.has_thread_control_event()
                        || thread
                            .gc_context()
                            .is_some_and(ristretto_gc::ExecutionContext::safepoint_requested)
                    {
                        exit_yield!(false);
                    }
                }};
            }

            macro_rules! rget {
                ($r:expr) => {
                    match regs.get(usize::from($r)) {
                        Some(&v) => v,
                        None => return exit_oob_reg_cold(thread, vm, stack, pc, usize::from($r)),
                    }
                };
            }
            macro_rules! rset {
                ($r:expr, $v:expr) => {{
                    let val = $v;
                    match regs.get_mut(usize::from($r)) {
                        Some(slot) => *slot = val,
                        None => return exit_oob_reg_cold(thread, vm, stack, pc, usize::from($r)),
                    }
                }};
            }

            'dispatch: loop {
                let Some(op) = ops.get(pc) else {
                    exit_fault!(InternalError(format!("Invalid Register-VM PC {pc}")));
                };
                if ACCOUNT
                    && !matches!(*op, RegOp::Mov { .. } | RegOp::LoadI32 { .. })
                    && budget.record()
                {
                    exit_yield!(true);
                }

                match *op {
                    // --- Moves & constants ---
                    RegOp::Mov { dst, src } => {
                        let v = rget!(src);
                        rset!(dst, v);
                        pc += 1;
                    }
                    RegOp::LoadI32 { dst, val } => {
                        rset!(dst, FrameValue::Int(val));
                        pc += 1;
                    }
                    RegOp::LoadI64 { dst, idx } => {
                        let val = *try_fault!(cur_prog.const_i64.get(usize::from(idx)).ok_or_else(
                            || { InternalError("Invalid i64 constant pool index".to_owned()) }
                        ));
                        rset!(dst, FrameValue::Long(val));
                        pc += 1;
                    }
                    RegOp::LoadF32 { dst, bits } => {
                        rset!(dst, FrameValue::Float(f32::from_bits(bits)));
                        pc += 1;
                    }
                    RegOp::LoadF64 { dst, idx } => {
                        let val = *try_fault!(cur_prog.const_f64.get(usize::from(idx)).ok_or_else(
                            || { InternalError("Invalid f64 constant pool index".to_owned()) }
                        ));
                        rset!(dst, FrameValue::Double(val));
                        pc += 1;
                    }
                    RegOp::LoadNull { dst } => {
                        rset!(dst, FrameValue::Object(HeapRef::NULL));
                        pc += 1;
                    }
                    RegOp::Ldc { dst, cp, wide } => {
                        if !wide {
                            let is_dynamic = {
                                let cf_owned;
                                let cf = if let Some(shared) = cur_cached.method.class_file() {
                                    shared.as_ref()
                                } else {
                                    cf_owned = cur_cached.class.current_class_file();
                                    cf_owned.as_ref()
                                };
                                matches!(
                                    cf.constant_pool.get(cp),
                                    Some(ristretto_classfile::Constant::Dynamic { .. })
                                )
                            };
                            if !is_dynamic {
                                if let Some(table) = cur_cached.resolved_constants.get()
                                    && !table.is_invalidated()
                                    && let Some(entry) = table.get(cp).and_then(OnceLock::get)
                                    && let Ok(ristretto_classloader::ClassHeapValue::Strong(
                                        Value::Object(Some(obj)),
                                    )) = entry.as_ref()
                                {
                                    rset!(dst, FrameValue::Object(obj.heap_ref()));
                                    pc += 1;
                                    continue;
                                }
                                if !cur_cached.alloc_refs.is_invalidated()
                                    && let Some(obj) = cur_cached
                                        .alloc_refs
                                        .get(cp)
                                        .and_then(|e| e.ldc_ref())
                                        .and_then(ristretto_classloader::GcObjectWeak::upgrade)
                                {
                                    let href = obj.heap_ref();
                                    rset!(dst, FrameValue::Object(href));
                                    drop(obj);
                                    pc += 1;
                                    continue;
                                }
                                if !cur_cached.invalidated.load(Ordering::Acquire)
                                    && let Some((fv, keep_alive)) = try_resolve_ldc_sync(
                                        vm,
                                        &cur_cached.class,
                                        &cur_cached.method,
                                        cur_cached,
                                        cp,
                                    )
                                {
                                    rset!(dst, fv);
                                    drop(keep_alive);
                                    pc += 1;
                                    continue;
                                }
                            }
                        }
                        exit_async_cur!();
                    }

                    // --- Integer ALU ---
                    RegOp::Iadd { dst, lhs, rhs } => {
                        let a = try_fault!(expect_int(rget!(lhs)));
                        let b = try_fault!(expect_int(rget!(rhs)));
                        rset!(dst, FrameValue::Int(a.wrapping_add(b)));
                        pc += 1;
                    }
                    RegOp::Isub { dst, lhs, rhs } => {
                        let a = try_fault!(expect_int(rget!(lhs)));
                        let b = try_fault!(expect_int(rget!(rhs)));
                        rset!(dst, FrameValue::Int(a.wrapping_sub(b)));
                        pc += 1;
                    }
                    RegOp::Imul { dst, lhs, rhs } => {
                        let a = try_fault!(expect_int(rget!(lhs)));
                        let b = try_fault!(expect_int(rget!(rhs)));
                        rset!(dst, FrameValue::Int(a.wrapping_mul(b)));
                        pc += 1;
                    }
                    RegOp::Idiv { dst, lhs, rhs } => {
                        let a = try_fault!(expect_int(rget!(lhs)));
                        let b = try_fault!(expect_int(rget!(rhs)));
                        if b == 0 {
                            exit_fault!(ArithmeticException("/ by zero".to_owned()).into());
                        }
                        rset!(dst, FrameValue::Int(a.wrapping_div(b)));
                        pc += 1;
                    }
                    RegOp::Irem { dst, lhs, rhs } => {
                        let a = try_fault!(expect_int(rget!(lhs)));
                        let b = try_fault!(expect_int(rget!(rhs)));
                        if b == 0 {
                            exit_fault!(ArithmeticException("/ by zero".to_owned()).into());
                        }
                        rset!(dst, FrameValue::Int(a.wrapping_rem(b)));
                        pc += 1;
                    }
                    RegOp::Iand { dst, lhs, rhs } => {
                        let a = try_fault!(expect_int(rget!(lhs)));
                        let b = try_fault!(expect_int(rget!(rhs)));
                        rset!(dst, FrameValue::Int(a & b));
                        pc += 1;
                    }
                    RegOp::Ior { dst, lhs, rhs } => {
                        let a = try_fault!(expect_int(rget!(lhs)));
                        let b = try_fault!(expect_int(rget!(rhs)));
                        rset!(dst, FrameValue::Int(a | b));
                        pc += 1;
                    }
                    RegOp::Ixor { dst, lhs, rhs } => {
                        let a = try_fault!(expect_int(rget!(lhs)));
                        let b = try_fault!(expect_int(rget!(rhs)));
                        rset!(dst, FrameValue::Int(a ^ b));
                        pc += 1;
                    }
                    RegOp::Ishl { dst, lhs, rhs } => {
                        let a = try_fault!(expect_int(rget!(lhs)));
                        let b = try_fault!(expect_int(rget!(rhs)));
                        let shift = u32::from_ne_bytes(b.to_ne_bytes()) & 0x1f;
                        rset!(dst, FrameValue::Int(a.wrapping_shl(shift)));
                        pc += 1;
                    }
                    RegOp::Ishr { dst, lhs, rhs } => {
                        let a = try_fault!(expect_int(rget!(lhs)));
                        let b = try_fault!(expect_int(rget!(rhs)));
                        let shift = u32::from_ne_bytes(b.to_ne_bytes()) & 0x1f;
                        rset!(dst, FrameValue::Int(a.wrapping_shr(shift)));
                        pc += 1;
                    }
                    RegOp::Iushr { dst, lhs, rhs } => {
                        let a = try_fault!(expect_int(rget!(lhs)));
                        let b = try_fault!(expect_int(rget!(rhs)));
                        let shift = u32::from_ne_bytes(b.to_ne_bytes()) & 0x1f;
                        let ua = u32::from_ne_bytes(a.to_ne_bytes()).wrapping_shr(shift);
                        rset!(dst, FrameValue::Int(i32::from_ne_bytes(ua.to_ne_bytes())));
                        pc += 1;
                    }
                    RegOp::Ineg { dst, src } => {
                        let a = try_fault!(expect_int(rget!(src)));
                        rset!(dst, FrameValue::Int(a.wrapping_neg()));
                        pc += 1;
                    }
                    RegOp::IaddConst { dst, src, imm } => {
                        let a = try_fault!(expect_int(rget!(src)));
                        rset!(dst, FrameValue::Int(a.wrapping_add(imm)));
                        pc += 1;
                    }
                    RegOp::IsubConst { dst, src, imm } => {
                        let a = try_fault!(expect_int(rget!(src)));
                        rset!(dst, FrameValue::Int(a.wrapping_sub(imm)));
                        pc += 1;
                    }
                    RegOp::Iinc { reg, delta } => {
                        let a = try_fault!(expect_int(rget!(reg)));
                        rset!(reg, FrameValue::Int(a.wrapping_add(delta)));
                        pc += 1;
                    }

                    // --- Long ALU ---
                    RegOp::Ladd { dst, lhs, rhs } => {
                        let a = try_fault!(expect_long(rget!(lhs)));
                        let b = try_fault!(expect_long(rget!(rhs)));
                        rset!(dst, FrameValue::Long(a.wrapping_add(b)));
                        pc += 1;
                    }
                    RegOp::Lsub { dst, lhs, rhs } => {
                        let a = try_fault!(expect_long(rget!(lhs)));
                        let b = try_fault!(expect_long(rget!(rhs)));
                        rset!(dst, FrameValue::Long(a.wrapping_sub(b)));
                        pc += 1;
                    }
                    RegOp::Lmul { dst, lhs, rhs } => {
                        let a = try_fault!(expect_long(rget!(lhs)));
                        let b = try_fault!(expect_long(rget!(rhs)));
                        rset!(dst, FrameValue::Long(a.wrapping_mul(b)));
                        pc += 1;
                    }
                    RegOp::Ldiv { dst, lhs, rhs } => {
                        let a = try_fault!(expect_long(rget!(lhs)));
                        let b = try_fault!(expect_long(rget!(rhs)));
                        if b == 0 {
                            exit_fault!(ArithmeticException("/ by zero".to_owned()).into());
                        }
                        rset!(dst, FrameValue::Long(a.wrapping_div(b)));
                        pc += 1;
                    }
                    RegOp::Lrem { dst, lhs, rhs } => {
                        let a = try_fault!(expect_long(rget!(lhs)));
                        let b = try_fault!(expect_long(rget!(rhs)));
                        if b == 0 {
                            exit_fault!(ArithmeticException("/ by zero".to_owned()).into());
                        }
                        rset!(dst, FrameValue::Long(a.wrapping_rem(b)));
                        pc += 1;
                    }
                    RegOp::Land { dst, lhs, rhs } => {
                        let a = try_fault!(expect_long(rget!(lhs)));
                        let b = try_fault!(expect_long(rget!(rhs)));
                        rset!(dst, FrameValue::Long(a & b));
                        pc += 1;
                    }
                    RegOp::Lor { dst, lhs, rhs } => {
                        let a = try_fault!(expect_long(rget!(lhs)));
                        let b = try_fault!(expect_long(rget!(rhs)));
                        rset!(dst, FrameValue::Long(a | b));
                        pc += 1;
                    }
                    RegOp::Lxor { dst, lhs, rhs } => {
                        let a = try_fault!(expect_long(rget!(lhs)));
                        let b = try_fault!(expect_long(rget!(rhs)));
                        rset!(dst, FrameValue::Long(a ^ b));
                        pc += 1;
                    }
                    RegOp::Lshl { dst, lhs, rhs } => {
                        let a = try_fault!(expect_long(rget!(lhs)));
                        let b = try_fault!(expect_int(rget!(rhs)));
                        let shift = u32::from_ne_bytes(b.to_ne_bytes()) & 0x3f;
                        rset!(dst, FrameValue::Long(a.wrapping_shl(shift)));
                        pc += 1;
                    }
                    RegOp::Lshr { dst, lhs, rhs } => {
                        let a = try_fault!(expect_long(rget!(lhs)));
                        let b = try_fault!(expect_int(rget!(rhs)));
                        let shift = u32::from_ne_bytes(b.to_ne_bytes()) & 0x3f;
                        rset!(dst, FrameValue::Long(a.wrapping_shr(shift)));
                        pc += 1;
                    }
                    RegOp::Lushr { dst, lhs, rhs } => {
                        let a = try_fault!(expect_long(rget!(lhs)));
                        let b = try_fault!(expect_int(rget!(rhs)));
                        let shift = u32::from_ne_bytes(b.to_ne_bytes()) & 0x3f;
                        let ua = u64::from_ne_bytes(a.to_ne_bytes()).wrapping_shr(shift);
                        rset!(dst, FrameValue::Long(i64::from_ne_bytes(ua.to_ne_bytes())));
                        pc += 1;
                    }
                    RegOp::Lneg { dst, src } => {
                        let a = try_fault!(expect_long(rget!(src)));
                        rset!(dst, FrameValue::Long(a.wrapping_neg()));
                        pc += 1;
                    }
                    RegOp::Lcmp { dst, lhs, rhs } => {
                        let a = try_fault!(expect_long(rget!(lhs)));
                        let b = try_fault!(expect_long(rget!(rhs)));
                        let cmp_out = match a.cmp(&b) {
                            std::cmp::Ordering::Less => -1,
                            std::cmp::Ordering::Equal => 0,
                            std::cmp::Ordering::Greater => 1,
                        };
                        rset!(dst, FrameValue::Int(cmp_out));
                        pc += 1;
                    }

                    // --- Float ALU ---
                    RegOp::Fadd { dst, lhs, rhs } => {
                        let a = try_fault!(expect_float(rget!(lhs)));
                        let b = try_fault!(expect_float(rget!(rhs)));
                        rset!(dst, FrameValue::Float(a + b));
                        pc += 1;
                    }
                    RegOp::Fsub { dst, lhs, rhs } => {
                        let a = try_fault!(expect_float(rget!(lhs)));
                        let b = try_fault!(expect_float(rget!(rhs)));
                        rset!(dst, FrameValue::Float(a - b));
                        pc += 1;
                    }
                    RegOp::Fmul { dst, lhs, rhs } => {
                        let a = try_fault!(expect_float(rget!(lhs)));
                        let b = try_fault!(expect_float(rget!(rhs)));
                        rset!(dst, FrameValue::Float(a * b));
                        pc += 1;
                    }
                    RegOp::Fdiv { dst, lhs, rhs } => {
                        let a = try_fault!(expect_float(rget!(lhs)));
                        let b = try_fault!(expect_float(rget!(rhs)));
                        rset!(dst, FrameValue::Float(a / b));
                        pc += 1;
                    }
                    RegOp::Frem { dst, lhs, rhs } => {
                        let a = try_fault!(expect_float(rget!(lhs)));
                        let b = try_fault!(expect_float(rget!(rhs)));
                        rset!(dst, FrameValue::Float(a % b));
                        pc += 1;
                    }
                    RegOp::Fneg { dst, src } => {
                        let a = try_fault!(expect_float(rget!(src)));
                        rset!(dst, FrameValue::Float(-a));
                        pc += 1;
                    }
                    RegOp::Fcmpl { dst, lhs, rhs } => {
                        let a = try_fault!(expect_float(rget!(lhs)));
                        let b = try_fault!(expect_float(rget!(rhs)));
                        rset!(dst, FrameValue::Int(fcmp(a, b, -1)));
                        pc += 1;
                    }
                    RegOp::Fcmpg { dst, lhs, rhs } => {
                        let a = try_fault!(expect_float(rget!(lhs)));
                        let b = try_fault!(expect_float(rget!(rhs)));
                        rset!(dst, FrameValue::Int(fcmp(a, b, 1)));
                        pc += 1;
                    }

                    // --- Double ALU ---
                    RegOp::Dadd { dst, lhs, rhs } => {
                        let a = try_fault!(expect_double(rget!(lhs)));
                        let b = try_fault!(expect_double(rget!(rhs)));
                        rset!(dst, FrameValue::Double(a + b));
                        pc += 1;
                    }
                    RegOp::Dsub { dst, lhs, rhs } => {
                        let a = try_fault!(expect_double(rget!(lhs)));
                        let b = try_fault!(expect_double(rget!(rhs)));
                        rset!(dst, FrameValue::Double(a - b));
                        pc += 1;
                    }
                    RegOp::Dmul { dst, lhs, rhs } => {
                        let a = try_fault!(expect_double(rget!(lhs)));
                        let b = try_fault!(expect_double(rget!(rhs)));
                        rset!(dst, FrameValue::Double(a * b));
                        pc += 1;
                    }
                    RegOp::Ddiv { dst, lhs, rhs } => {
                        let a = try_fault!(expect_double(rget!(lhs)));
                        let b = try_fault!(expect_double(rget!(rhs)));
                        rset!(dst, FrameValue::Double(a / b));
                        pc += 1;
                    }
                    RegOp::Drem { dst, lhs, rhs } => {
                        let a = try_fault!(expect_double(rget!(lhs)));
                        let b = try_fault!(expect_double(rget!(rhs)));
                        rset!(dst, FrameValue::Double(a % b));
                        pc += 1;
                    }
                    RegOp::Dneg { dst, src } => {
                        let a = try_fault!(expect_double(rget!(src)));
                        rset!(dst, FrameValue::Double(-a));
                        pc += 1;
                    }
                    RegOp::Dcmpl { dst, lhs, rhs } => {
                        let a = try_fault!(expect_double(rget!(lhs)));
                        let b = try_fault!(expect_double(rget!(rhs)));
                        rset!(dst, FrameValue::Int(dcmp(a, b, -1)));
                        pc += 1;
                    }
                    RegOp::Dcmpg { dst, lhs, rhs } => {
                        let a = try_fault!(expect_double(rget!(lhs)));
                        let b = try_fault!(expect_double(rget!(rhs)));
                        rset!(dst, FrameValue::Int(dcmp(a, b, 1)));
                        pc += 1;
                    }

                    // --- Conversions ---
                    RegOp::I2l { dst, src } => {
                        rset!(
                            dst,
                            FrameValue::Long(i64::from(try_fault!(expect_int(rget!(src)))))
                        );
                        pc += 1;
                    }
                    RegOp::I2f { dst, src } => {
                        #[expect(clippy::cast_precision_loss)]
                        let f = try_fault!(expect_int(rget!(src))) as f32;
                        rset!(dst, FrameValue::Float(f));
                        pc += 1;
                    }
                    RegOp::I2d { dst, src } => {
                        rset!(
                            dst,
                            FrameValue::Double(f64::from(try_fault!(expect_int(rget!(src)))))
                        );
                        pc += 1;
                    }
                    RegOp::L2i { dst, src } => {
                        #[expect(clippy::cast_possible_truncation)]
                        let i = try_fault!(expect_long(rget!(src))) as i32;
                        rset!(dst, FrameValue::Int(i));
                        pc += 1;
                    }
                    RegOp::L2f { dst, src } => {
                        #[expect(clippy::cast_precision_loss)]
                        let f = try_fault!(expect_long(rget!(src))) as f32;
                        rset!(dst, FrameValue::Float(f));
                        pc += 1;
                    }
                    RegOp::L2d { dst, src } => {
                        #[expect(clippy::cast_precision_loss)]
                        let d = try_fault!(expect_long(rget!(src))) as f64;
                        rset!(dst, FrameValue::Double(d));
                        pc += 1;
                    }
                    RegOp::F2i { dst, src } => {
                        #[expect(clippy::cast_possible_truncation)]
                        let i = try_fault!(expect_float(rget!(src))) as i32;
                        rset!(dst, FrameValue::Int(i));
                        pc += 1;
                    }
                    RegOp::F2l { dst, src } => {
                        #[expect(clippy::cast_possible_truncation)]
                        let l = try_fault!(expect_float(rget!(src))) as i64;
                        rset!(dst, FrameValue::Long(l));
                        pc += 1;
                    }
                    RegOp::F2d { dst, src } => {
                        rset!(
                            dst,
                            FrameValue::Double(f64::from(try_fault!(expect_float(rget!(src)))))
                        );
                        pc += 1;
                    }
                    RegOp::D2i { dst, src } => {
                        #[expect(clippy::cast_possible_truncation)]
                        let i = try_fault!(expect_double(rget!(src))) as i32;
                        rset!(dst, FrameValue::Int(i));
                        pc += 1;
                    }
                    RegOp::D2l { dst, src } => {
                        #[expect(clippy::cast_possible_truncation)]
                        let l = try_fault!(expect_double(rget!(src))) as i64;
                        rset!(dst, FrameValue::Long(l));
                        pc += 1;
                    }
                    RegOp::D2f { dst, src } => {
                        #[expect(clippy::cast_possible_truncation)]
                        let f = try_fault!(expect_double(rget!(src))) as f32;
                        rset!(dst, FrameValue::Float(f));
                        pc += 1;
                    }
                    RegOp::I2b { dst, src } => {
                        let v = try_fault!(expect_int(rget!(src)));
                        rset!(
                            dst,
                            FrameValue::Int(i32::from(v.to_le_bytes()[0].cast_signed()))
                        );
                        pc += 1;
                    }
                    RegOp::I2c { dst, src } => {
                        let v = try_fault!(expect_int(rget!(src)));
                        let bytes = v.to_le_bytes();
                        rset!(
                            dst,
                            FrameValue::Int(i32::from(u16::from_le_bytes([bytes[0], bytes[1]])))
                        );
                        pc += 1;
                    }
                    RegOp::I2s { dst, src } => {
                        let v = try_fault!(expect_int(rget!(src)));
                        let bytes = v.to_le_bytes();
                        rset!(
                            dst,
                            FrameValue::Int(i32::from(i16::from_le_bytes([bytes[0], bytes[1]])))
                        );
                        pc += 1;
                    }

                    // --- Branches & fused loop superinstructions ---
                    RegOp::Goto { target } => {
                        let next_pc = target as usize;
                        let backward = next_pc <= pc;
                        pc = next_pc;
                        if backward {
                            handle_backedge!(true, cur_prog);
                        }
                    }
                    RegOp::IincGoto { reg, delta, target } => {
                        let v = try_fault!(expect_int(rget!(reg))).wrapping_add(i32::from(delta));
                        rset!(reg, FrameValue::Int(v));
                        let next_pc = target as usize;
                        let backward = next_pc <= pc;
                        pc = next_pc;
                        if backward {
                            handle_backedge!(true, cur_prog);
                        }
                    }
                    RegOp::IfEq { src, target }
                    | RegOp::IfNe { src, target }
                    | RegOp::IfLt { src, target }
                    | RegOp::IfGe { src, target }
                    | RegOp::IfGt { src, target }
                    | RegOp::IfLe { src, target } => {
                        let v = try_fault!(expect_int(rget!(src)));
                        let taken = match op {
                            RegOp::IfEq { .. } => v == 0,
                            RegOp::IfNe { .. } => v != 0,
                            RegOp::IfLt { .. } => v < 0,
                            RegOp::IfGe { .. } => v >= 0,
                            RegOp::IfGt { .. } => v > 0,
                            _ => v <= 0,
                        };
                        if taken {
                            let next_pc = target as usize;
                            let backward = next_pc <= pc;
                            pc = next_pc;
                            if backward {
                                handle_backedge!(true, cur_prog);
                            }
                        } else {
                            pc += 1;
                        }
                    }
                    RegOp::IfNull { src, target } | RegOp::IfNonNull { src, target } => {
                        let href = try_fault!(expect_obj(rget!(src)));
                        let taken = if matches!(op, RegOp::IfNull { .. }) {
                            href.is_null()
                        } else {
                            !href.is_null()
                        };
                        if taken {
                            let next_pc = target as usize;
                            let backward = next_pc <= pc;
                            pc = next_pc;
                            if backward {
                                handle_backedge!(true, cur_prog);
                            }
                        } else {
                            pc += 1;
                        }
                    }
                    RegOp::IfIcmpeq { lhs, rhs, target }
                    | RegOp::IfIcmpne { lhs, rhs, target }
                    | RegOp::IfIcmplt { lhs, rhs, target }
                    | RegOp::IfIcmpge { lhs, rhs, target }
                    | RegOp::IfIcmpgt { lhs, rhs, target }
                    | RegOp::IfIcmple { lhs, rhs, target } => {
                        let a = try_fault!(expect_int(rget!(lhs)));
                        let b = try_fault!(expect_int(rget!(rhs)));
                        let taken = match op {
                            RegOp::IfIcmpeq { .. } => a == b,
                            RegOp::IfIcmpne { .. } => a != b,
                            RegOp::IfIcmplt { .. } => a < b,
                            RegOp::IfIcmpge { .. } => a >= b,
                            RegOp::IfIcmpgt { .. } => a > b,
                            _ => a <= b,
                        };
                        if taken {
                            let next_pc = target as usize;
                            let backward = next_pc <= pc;
                            pc = next_pc;
                            if backward {
                                handle_backedge!(true, cur_prog);
                            }
                        } else {
                            pc += 1;
                        }
                    }
                    RegOp::IfIcmpeqConst { lhs, imm, target }
                    | RegOp::IfIcmpneConst { lhs, imm, target }
                    | RegOp::IfIcmpltConst { lhs, imm, target }
                    | RegOp::IfIcmpgeConst { lhs, imm, target }
                    | RegOp::IfIcmpgtConst { lhs, imm, target }
                    | RegOp::IfIcmpleConst { lhs, imm, target } => {
                        let a = try_fault!(expect_int(rget!(lhs)));
                        let taken = match op {
                            RegOp::IfIcmpeqConst { .. } => a == imm,
                            RegOp::IfIcmpneConst { .. } => a != imm,
                            RegOp::IfIcmpltConst { .. } => a < imm,
                            RegOp::IfIcmpgeConst { .. } => a >= imm,
                            RegOp::IfIcmpgtConst { .. } => a > imm,
                            _ => a <= imm,
                        };
                        if taken {
                            let next_pc = target as usize;
                            let backward = next_pc <= pc;
                            pc = next_pc;
                            if backward {
                                handle_backedge!(true, cur_prog);
                            }
                        } else {
                            pc += 1;
                        }
                    }
                    RegOp::IfAcmpeq { lhs, rhs, target } | RegOp::IfAcmpne { lhs, rhs, target } => {
                        let a = try_fault!(expect_obj(rget!(lhs)));
                        let b = try_fault!(expect_obj(rget!(rhs)));
                        let taken = if matches!(op, RegOp::IfAcmpeq { .. }) {
                            a == b
                        } else {
                            a != b
                        };
                        if taken {
                            let next_pc = target as usize;
                            let backward = next_pc <= pc;
                            pc = next_pc;
                            if backward {
                                handle_backedge!(true, cur_prog);
                            }
                        } else {
                            pc += 1;
                        }
                    }
                    RegOp::IincIfIcmplt {
                        reg,
                        delta,
                        rhs,
                        target,
                    }
                    | RegOp::IincIfIcmple {
                        reg,
                        delta,
                        rhs,
                        target,
                    }
                    | RegOp::IincIfIcmpgt {
                        reg,
                        delta,
                        rhs,
                        target,
                    }
                    | RegOp::IincIfIcmpge {
                        reg,
                        delta,
                        rhs,
                        target,
                    }
                    | RegOp::IincIfIcmpne {
                        reg,
                        delta,
                        rhs,
                        target,
                    } => {
                        let next_v =
                            try_fault!(expect_int(rget!(reg))).wrapping_add(i32::from(delta));
                        let bound = try_fault!(expect_int(rget!(rhs)));
                        rset!(reg, FrameValue::Int(next_v));
                        let taken = match op {
                            RegOp::IincIfIcmplt { .. } => next_v < bound,
                            RegOp::IincIfIcmple { .. } => next_v <= bound,
                            RegOp::IincIfIcmpgt { .. } => next_v > bound,
                            RegOp::IincIfIcmpge { .. } => next_v >= bound,
                            _ => next_v != bound,
                        };
                        if taken {
                            let next_pc = target as usize;
                            let backward = next_pc <= pc;
                            pc = next_pc;
                            if backward {
                                handle_backedge!(true, cur_prog);
                            }
                        } else {
                            pc += 1;
                        }
                    }
                    RegOp::TableSwitch { src, table_idx } => {
                        let key = try_fault!(expect_int(rget!(src)));
                        let ts = try_fault!(
                            cur_prog
                                .table_switches
                                .get(usize::from(table_idx))
                                .ok_or_else(|| InternalError(
                                    "Invalid tableswitch index".to_owned()
                                ))
                        );
                        let next_pc = if key >= ts.low && key <= ts.high {
                            let offset = usize::try_from(i64::from(key) - i64::from(ts.low))
                                .unwrap_or(usize::MAX);
                            ts.targets.get(offset).copied().unwrap_or(ts.default_target) as usize
                        } else {
                            ts.default_target as usize
                        };
                        let backward = next_pc <= pc;
                        pc = next_pc;
                        if backward {
                            ticks_remaining = ticks_remaining.saturating_sub(1);
                            if ticks_remaining == 0 {
                                exit_yield!(true);
                            }
                            if thread.has_thread_control_event()
                                || thread.gc_context().is_some_and(
                                    ristretto_gc::ExecutionContext::safepoint_requested,
                                )
                            {
                                exit_yield!(false);
                            }
                        }
                    }
                    RegOp::LookupSwitch { src, table_idx } => {
                        let key = try_fault!(expect_int(rget!(src)));
                        let ls = try_fault!(
                            cur_prog
                                .lookup_switches
                                .get(usize::from(table_idx))
                                .ok_or_else(|| InternalError(
                                    "Invalid lookupswitch index".to_owned()
                                ))
                        );
                        let next_pc =
                            ls.pairs
                                .binary_search_by_key(&key, |&(k, _)| k)
                                .ok()
                                .and_then(|i| ls.pairs.get(i).map(|&(_, t)| t))
                                .unwrap_or(ls.default_target) as usize;
                        let backward = next_pc <= pc;
                        pc = next_pc;
                        if backward {
                            ticks_remaining = ticks_remaining.saturating_sub(1);
                            if ticks_remaining == 0 {
                                exit_yield!(true);
                            }
                            if thread.has_thread_control_event()
                                || thread.gc_context().is_some_and(
                                    ristretto_gc::ExecutionContext::safepoint_requested,
                                )
                            {
                                exit_yield!(false);
                            }
                        }
                    }

                    // --- Flat array ops ---
                    RegOp::ArrayLength { dst, arr } => {
                        let href = try_fault!(expect_obj(rget!(arr)));
                        if href.is_null() {
                            exit_fault!(NullPointerException(None).into());
                        }
                        let Some(len) = flat_fast::array_length(gc, href) else {
                            exit_async_cur!();
                        };
                        let len_i32 = i32::try_from(len).unwrap_or(i32::MAX);
                        rset!(dst, FrameValue::Int(len_i32));
                        pc += 1;
                    }
                    RegOp::Baload { dst, arr, idx } => {
                        let href = try_fault!(expect_obj(rget!(arr)));
                        let index = try_fault!(expect_int(rget!(idx)));
                        if href.is_null() {
                            exit_fault!(NullPointerException(None).into());
                        }
                        match flat_fast::read_byte_elem(href, index) {
                            FastArrayAccess::Ok(v) => {
                                rset!(dst, FrameValue::Int(i32::from(v)));
                                pc += 1;
                            }
                            FastArrayAccess::OutOfBounds { index, length } => {
                                exit_fault!(
                                    ArrayIndexOutOfBoundsException { index, length }.into()
                                );
                            }
                            FastArrayAccess::WrongType => exit_async_cur!(),
                        }
                    }
                    RegOp::Caload { dst, arr, idx } => {
                        let href = try_fault!(expect_obj(rget!(arr)));
                        let index = try_fault!(expect_int(rget!(idx)));
                        if href.is_null() {
                            exit_fault!(NullPointerException(None).into());
                        }
                        match flat_fast::read_prim_elem::<u16>(href, TYPE_ID_CHAR_ARRAY, index) {
                            FastArrayAccess::Ok(v) => {
                                rset!(dst, FrameValue::Int(i32::from(v)));
                                pc += 1;
                            }
                            FastArrayAccess::OutOfBounds { index, length } => {
                                exit_fault!(
                                    ArrayIndexOutOfBoundsException { index, length }.into()
                                );
                            }
                            FastArrayAccess::WrongType => exit_async_cur!(),
                        }
                    }
                    RegOp::Saload { dst, arr, idx } => {
                        let href = try_fault!(expect_obj(rget!(arr)));
                        let index = try_fault!(expect_int(rget!(idx)));
                        if href.is_null() {
                            exit_fault!(NullPointerException(None).into());
                        }
                        match flat_fast::read_prim_elem::<i16>(href, TYPE_ID_SHORT_ARRAY, index) {
                            FastArrayAccess::Ok(v) => {
                                rset!(dst, FrameValue::Int(i32::from(v)));
                                pc += 1;
                            }
                            FastArrayAccess::OutOfBounds { index, length } => {
                                exit_fault!(
                                    ArrayIndexOutOfBoundsException { index, length }.into()
                                );
                            }
                            FastArrayAccess::WrongType => exit_async_cur!(),
                        }
                    }
                    RegOp::Iaload { dst, arr, idx } => {
                        let href = try_fault!(expect_obj(rget!(arr)));
                        let index = try_fault!(expect_int(rget!(idx)));
                        if href.is_null() {
                            exit_fault!(NullPointerException(None).into());
                        }
                        match flat_fast::read_prim_elem::<i32>(href, TYPE_ID_INT_ARRAY, index) {
                            FastArrayAccess::Ok(v) => {
                                rset!(dst, FrameValue::Int(v));
                                pc += 1;
                            }
                            FastArrayAccess::OutOfBounds { index, length } => {
                                exit_fault!(
                                    ArrayIndexOutOfBoundsException { index, length }.into()
                                );
                            }
                            FastArrayAccess::WrongType => exit_async_cur!(),
                        }
                    }
                    RegOp::Laload { dst, arr, idx } => {
                        let href = try_fault!(expect_obj(rget!(arr)));
                        let index = try_fault!(expect_int(rget!(idx)));
                        if href.is_null() {
                            exit_fault!(NullPointerException(None).into());
                        }
                        match flat_fast::read_prim_elem::<i64>(href, TYPE_ID_LONG_ARRAY, index) {
                            FastArrayAccess::Ok(v) => {
                                rset!(dst, FrameValue::Long(v));
                                pc += 1;
                            }
                            FastArrayAccess::OutOfBounds { index, length } => {
                                exit_fault!(
                                    ArrayIndexOutOfBoundsException { index, length }.into()
                                );
                            }
                            FastArrayAccess::WrongType => exit_async_cur!(),
                        }
                    }
                    RegOp::Faload { dst, arr, idx } => {
                        let href = try_fault!(expect_obj(rget!(arr)));
                        let index = try_fault!(expect_int(rget!(idx)));
                        if href.is_null() {
                            exit_fault!(NullPointerException(None).into());
                        }
                        match flat_fast::read_prim_elem::<f32>(href, TYPE_ID_FLOAT_ARRAY, index) {
                            FastArrayAccess::Ok(v) => {
                                rset!(dst, FrameValue::Float(v));
                                pc += 1;
                            }
                            FastArrayAccess::OutOfBounds { index, length } => {
                                exit_fault!(
                                    ArrayIndexOutOfBoundsException { index, length }.into()
                                );
                            }
                            FastArrayAccess::WrongType => exit_async_cur!(),
                        }
                    }
                    RegOp::Daload { dst, arr, idx } => {
                        let href = try_fault!(expect_obj(rget!(arr)));
                        let index = try_fault!(expect_int(rget!(idx)));
                        if href.is_null() {
                            exit_fault!(NullPointerException(None).into());
                        }
                        match flat_fast::read_prim_elem::<f64>(href, TYPE_ID_DOUBLE_ARRAY, index) {
                            FastArrayAccess::Ok(v) => {
                                rset!(dst, FrameValue::Double(v));
                                pc += 1;
                            }
                            FastArrayAccess::OutOfBounds { index, length } => {
                                exit_fault!(
                                    ArrayIndexOutOfBoundsException { index, length }.into()
                                );
                            }
                            FastArrayAccess::WrongType => exit_async_cur!(),
                        }
                    }
                    RegOp::Aaload { dst, arr, idx } => {
                        let href = try_fault!(expect_obj(rget!(arr)));
                        let index = try_fault!(expect_int(rget!(idx)));
                        if href.is_null() {
                            exit_fault!(NullPointerException(None).into());
                        }
                        match flat_fast::read_ref_elem(gc, href, index) {
                            FastArrayAccess::Ok(v) => {
                                rset!(dst, FrameValue::Object(v));
                                pc += 1;
                            }
                            FastArrayAccess::OutOfBounds { index, length } => {
                                exit_fault!(
                                    ArrayIndexOutOfBoundsException { index, length }.into()
                                );
                            }
                            FastArrayAccess::WrongType => exit_async_cur!(),
                        }
                    }
                    RegOp::Bastore { arr, idx, val } => {
                        let href = try_fault!(expect_obj(rget!(arr)));
                        let index = try_fault!(expect_int(rget!(idx)));
                        let value = try_fault!(expect_int(rget!(val)));
                        if href.is_null() {
                            exit_fault!(NullPointerException(None).into());
                        }
                        match flat_fast::write_byte_elem(href, index, value) {
                            FastArrayAccess::Ok(()) => pc += 1,
                            FastArrayAccess::OutOfBounds { index, length } => {
                                exit_fault!(
                                    ArrayIndexOutOfBoundsException { index, length }.into()
                                );
                            }
                            FastArrayAccess::WrongType => exit_async_cur!(),
                        }
                    }
                    RegOp::Castore { arr, idx, val } => {
                        let href = try_fault!(expect_obj(rget!(arr)));
                        let index = try_fault!(expect_int(rget!(idx)));
                        let bytes = try_fault!(expect_int(rget!(val))).to_le_bytes();
                        let value = u16::from_le_bytes([bytes[0], bytes[1]]);
                        if href.is_null() {
                            exit_fault!(NullPointerException(None).into());
                        }
                        match flat_fast::write_prim_elem::<u16>(
                            href,
                            TYPE_ID_CHAR_ARRAY,
                            index,
                            value,
                        ) {
                            FastArrayAccess::Ok(()) => pc += 1,
                            FastArrayAccess::OutOfBounds { index, length } => {
                                exit_fault!(
                                    ArrayIndexOutOfBoundsException { index, length }.into()
                                );
                            }
                            FastArrayAccess::WrongType => exit_async_cur!(),
                        }
                    }
                    RegOp::Sastore { arr, idx, val } => {
                        let href = try_fault!(expect_obj(rget!(arr)));
                        let index = try_fault!(expect_int(rget!(idx)));
                        let bytes = try_fault!(expect_int(rget!(val))).to_le_bytes();
                        let value = i16::from_le_bytes([bytes[0], bytes[1]]);
                        if href.is_null() {
                            exit_fault!(NullPointerException(None).into());
                        }
                        match flat_fast::write_prim_elem::<i16>(
                            href,
                            TYPE_ID_SHORT_ARRAY,
                            index,
                            value,
                        ) {
                            FastArrayAccess::Ok(()) => pc += 1,
                            FastArrayAccess::OutOfBounds { index, length } => {
                                exit_fault!(
                                    ArrayIndexOutOfBoundsException { index, length }.into()
                                );
                            }
                            FastArrayAccess::WrongType => exit_async_cur!(),
                        }
                    }
                    RegOp::Iastore { arr, idx, val } => {
                        let href = try_fault!(expect_obj(rget!(arr)));
                        let index = try_fault!(expect_int(rget!(idx)));
                        let value = try_fault!(expect_int(rget!(val)));
                        if href.is_null() {
                            exit_fault!(NullPointerException(None).into());
                        }
                        match flat_fast::write_prim_elem::<i32>(
                            href,
                            TYPE_ID_INT_ARRAY,
                            index,
                            value,
                        ) {
                            FastArrayAccess::Ok(()) => pc += 1,
                            FastArrayAccess::OutOfBounds { index, length } => {
                                exit_fault!(
                                    ArrayIndexOutOfBoundsException { index, length }.into()
                                );
                            }
                            FastArrayAccess::WrongType => exit_async_cur!(),
                        }
                    }
                    RegOp::Lastore { arr, idx, val } => {
                        let href = try_fault!(expect_obj(rget!(arr)));
                        let index = try_fault!(expect_int(rget!(idx)));
                        let value = try_fault!(expect_long(rget!(val)));
                        if href.is_null() {
                            exit_fault!(NullPointerException(None).into());
                        }
                        match flat_fast::write_prim_elem::<i64>(
                            href,
                            TYPE_ID_LONG_ARRAY,
                            index,
                            value,
                        ) {
                            FastArrayAccess::Ok(()) => pc += 1,
                            FastArrayAccess::OutOfBounds { index, length } => {
                                exit_fault!(
                                    ArrayIndexOutOfBoundsException { index, length }.into()
                                );
                            }
                            FastArrayAccess::WrongType => exit_async_cur!(),
                        }
                    }
                    RegOp::Fastore { arr, idx, val } => {
                        let href = try_fault!(expect_obj(rget!(arr)));
                        let index = try_fault!(expect_int(rget!(idx)));
                        let value = try_fault!(expect_float(rget!(val)));
                        if href.is_null() {
                            exit_fault!(NullPointerException(None).into());
                        }
                        match flat_fast::write_prim_elem::<f32>(
                            href,
                            TYPE_ID_FLOAT_ARRAY,
                            index,
                            value,
                        ) {
                            FastArrayAccess::Ok(()) => pc += 1,
                            FastArrayAccess::OutOfBounds { index, length } => {
                                exit_fault!(
                                    ArrayIndexOutOfBoundsException { index, length }.into()
                                );
                            }
                            FastArrayAccess::WrongType => exit_async_cur!(),
                        }
                    }
                    RegOp::Dastore { arr, idx, val } => {
                        let href = try_fault!(expect_obj(rget!(arr)));
                        let index = try_fault!(expect_int(rget!(idx)));
                        let value = try_fault!(expect_double(rget!(val)));
                        if href.is_null() {
                            exit_fault!(NullPointerException(None).into());
                        }
                        match flat_fast::write_prim_elem::<f64>(
                            href,
                            TYPE_ID_DOUBLE_ARRAY,
                            index,
                            value,
                        ) {
                            FastArrayAccess::Ok(()) => pc += 1,
                            FastArrayAccess::OutOfBounds { index, length } => {
                                exit_fault!(
                                    ArrayIndexOutOfBoundsException { index, length }.into()
                                );
                            }
                            FastArrayAccess::WrongType => exit_async_cur!(),
                        }
                    }
                    RegOp::Aastore { arr, idx, val } => {
                        let arr_href = try_fault!(expect_obj(rget!(arr)));
                        let index = try_fault!(expect_int(rget!(idx)));
                        let val_href = try_fault!(expect_obj(rget!(val)));
                        if arr_href.is_null() {
                            exit_fault!(NullPointerException(None).into());
                        }
                        match flat_fast::try_write_ref_elem(gc, arr_href, index, val_href) {
                            FastRefStore::Stored => pc += 1,
                            FastRefStore::OutOfBounds { index, length } => {
                                exit_fault!(
                                    ArrayIndexOutOfBoundsException { index, length }.into()
                                );
                            }
                            FastRefStore::SlowPath => {
                                if flat_fast::try_write_ref_elem_subtype(
                                    gc, arr_href, index, val_href,
                                ) {
                                    pc += 1;
                                } else {
                                    exit_async_cur!();
                                }
                            }
                        }
                    }

                    // --- Flat fields, allocations, and type checks ---
                    RegOp::GetField { dst, obj, cp } => {
                        if crate::jvmti::any_field_watches_active()
                            || cur_cached.field_refs.is_invalidated()
                        {
                            exit_async_cur!();
                        }
                        let href = try_fault!(expect_obj(rget!(obj)));
                        let resolved_opt = cur_cached
                            .field_refs
                            .get(cp)
                            .and_then(|e| e.get())
                            .or_else(|| {
                                try_resolve_field_sync(
                                    vm,
                                    &cur_cached.class,
                                    &cur_cached.method,
                                    &cur_cached.field_refs,
                                    cp,
                                    false,
                                )
                            });
                        if let Some(resolved) = resolved_opt {
                            if let Err(err) = resolved.check_kind(false) {
                                exit_fault!(err);
                            }
                            if href.is_null() {
                                exit_fault!(NullPointerException(None).into());
                            }
                            if let Some(fv) = resolved.try_get_raw(gc, href) {
                                rset!(dst, fv);
                                pc += 1;
                            } else {
                                exit_async_cur!();
                            }
                        } else {
                            exit_async_cur!();
                        }
                    }
                    RegOp::PutField { obj, val, cp } => {
                        if crate::jvmti::any_field_watches_active()
                            || cur_cached.field_refs.is_invalidated()
                        {
                            exit_async_cur!();
                        }
                        let href = try_fault!(expect_obj(rget!(obj)));
                        let value = rget!(val);
                        let resolved_opt = cur_cached
                            .field_refs
                            .get(cp)
                            .and_then(|e| e.get())
                            .or_else(|| {
                                try_resolve_field_sync(
                                    vm,
                                    &cur_cached.class,
                                    &cur_cached.method,
                                    &cur_cached.field_refs,
                                    cp,
                                    false,
                                )
                            });
                        if let Some(resolved) = resolved_opt {
                            if let Err(err) = resolved.check_kind(false) {
                                exit_fault!(err);
                            }
                            if let Err(err) = resolved
                                .check_write_from(&cur_cached.class, Some(cur_cached.method.name()))
                            {
                                exit_fault!(err);
                            }
                            if href.is_null() {
                                exit_fault!(NullPointerException(None).into());
                            }
                            match resolved.try_put_raw(gc, href, value) {
                                Ok(true) => pc += 1,
                                Ok(false) => exit_async_cur!(),
                                Err(err) => exit_fault!(err),
                            }
                        } else {
                            exit_async_cur!();
                        }
                    }
                    RegOp::GetStatic { dst, cp } => {
                        if crate::jvmti::any_field_watches_active()
                            || cur_cached.field_refs.is_invalidated()
                        {
                            exit_async_cur!();
                        }
                        let resolved_opt = cur_cached
                            .field_refs
                            .get(cp)
                            .and_then(|e| e.get())
                            .or_else(|| {
                                try_resolve_field_sync(
                                    vm,
                                    &cur_cached.class,
                                    &cur_cached.method,
                                    &cur_cached.field_refs,
                                    cp,
                                    true,
                                )
                            });
                        if let Some(resolved) = resolved_opt {
                            if let Err(err) = resolved.check_kind(true) {
                                exit_fault!(err);
                            }
                            match resolved.declaring_class.is_initialized() {
                                Ok(true) => {}
                                Ok(false) => exit_async_cur!(),
                                Err(err) => exit_fault!(err.into()),
                            }
                            if let Some(fv) = resolved.try_get_static_frame(true) {
                                rset!(dst, fv);
                                pc += 1;
                            } else {
                                exit_async_cur!();
                            }
                        } else {
                            exit_async_cur!();
                        }
                    }
                    RegOp::PutStatic { val, cp } => {
                        if crate::jvmti::any_field_watches_active()
                            || cur_cached.field_refs.is_invalidated()
                        {
                            exit_async_cur!();
                        }
                        let value = rget!(val);
                        let resolved_opt = cur_cached
                            .field_refs
                            .get(cp)
                            .and_then(|e| e.get())
                            .or_else(|| {
                                try_resolve_field_sync(
                                    vm,
                                    &cur_cached.class,
                                    &cur_cached.method,
                                    &cur_cached.field_refs,
                                    cp,
                                    true,
                                )
                            });
                        if let Some(resolved) = resolved_opt {
                            if let Err(err) = resolved.check_kind(true) {
                                exit_fault!(err);
                            }
                            if let Err(err) = resolved
                                .check_write_from(&cur_cached.class, Some(cur_cached.method.name()))
                            {
                                exit_fault!(err);
                            }
                            match resolved.try_put_static_raw(gc, value) {
                                Ok(true) => pc += 1,
                                Ok(false) => exit_async_cur!(),
                                Err(err) => exit_fault!(err),
                            }
                        } else {
                            exit_async_cur!();
                        }
                    }
                    RegOp::New { dst, cp } => {
                        if cur_cached.alloc_refs.is_invalidated() {
                            exit_async_cur!();
                        }
                        let alloc_opt = cur_cached
                            .alloc_refs
                            .get(cp)
                            .and_then(|e| e.instance())
                            .map(|&(tid, size, extra, _)| (tid, size, extra))
                            .or_else(|| {
                                try_resolve_new_sync(
                                    vm,
                                    gc,
                                    &cur_cached.class,
                                    &cur_cached.method,
                                    &cur_cached.alloc_refs,
                                    cp,
                                )
                            });
                        if let Some((type_id, size, extra_flags)) = alloc_opt
                            && extra_flags == 0
                            && let Some(href) = gc.try_alloc_flat_fast_unrooted(size, type_id, 0, 0)
                        {
                            rset!(dst, FrameValue::Object(href));
                            pc += 1;
                        } else {
                            exit_async_cur!();
                        }
                    }
                    RegOp::NewArray { dst, count, elem } => {
                        let count_val = try_fault!(expect_int(rget!(count)));
                        if count_val < 0 {
                            exit_fault!(NegativeArraySizeException(count_val.to_string()).into());
                        }
                        if let Some(base_type) = array_type_from_code(elem)
                            && let Ok(len) = usize::try_from(count_val)
                        {
                            let (type_id, elem_size) = primitive_array_type_info(&base_type);
                            if let Ok((total_size, aux)) = flat_array_alloc_size(len, elem_size)
                                && total_size <= ristretto_gc::arena::MAX_IMMIX_OBJECT_SIZE
                                && let Some(href) =
                                    gc.try_alloc_flat_fast_unrooted(total_size, type_id, aux, 0)
                            {
                                rset!(dst, FrameValue::Object(href));
                                pc += 1;
                                continue;
                            }
                        }
                        exit_async_cur!();
                    }
                    RegOp::ANewArray { dst, count, cp } => {
                        if cur_cached.alloc_refs.is_invalidated() {
                            exit_async_cur!();
                        }
                        let count_val = try_fault!(expect_int(rget!(count)));
                        let tid_opt = cur_cached
                            .alloc_refs
                            .get(cp)
                            .and_then(|e| e.ref_array())
                            .map(|&(tid, _)| tid)
                            .or_else(|| {
                                try_resolve_anewarray_sync(
                                    vm,
                                    gc,
                                    &cur_cached.class,
                                    &cur_cached.method,
                                    &cur_cached.alloc_refs,
                                    cp,
                                )
                            });
                        if let Some(type_id) = tid_opt {
                            if count_val < 0 {
                                exit_fault!(
                                    NegativeArraySizeException(count_val.to_string()).into()
                                );
                            }
                            if let Ok(len) = usize::try_from(count_val)
                                && let Ok((total_size, aux)) =
                                    flat_array_alloc_size(len, size_of::<HeapRef>())
                                && total_size <= ristretto_gc::arena::MAX_IMMIX_OBJECT_SIZE
                                && let Some(href) =
                                    gc.try_alloc_flat_fast_unrooted(total_size, type_id, aux, 0)
                            {
                                rset!(dst, FrameValue::Object(href));
                                pc += 1;
                                continue;
                            }
                        }
                        exit_async_cur!();
                    }
                    RegOp::CheckCast { obj, cp } => {
                        let href = try_fault!(expect_obj(rget!(obj)));
                        if href.is_null() {
                            pc += 1;
                        } else if cur_cached.alloc_refs.is_invalidated() {
                            exit_async_cur!();
                        } else if let Some(check) =
                            cur_cached.alloc_refs.get(cp).and_then(|e| e.type_check())
                            && flat_fast::matches_type_check_sync(gc, check, href) == Some(true)
                        {
                            pc += 1;
                        } else if try_check_type_sync(
                            vm,
                            gc,
                            &cur_cached.class,
                            &cur_cached.method,
                            &cur_cached.alloc_refs,
                            cp,
                            href,
                        ) == Some(true)
                        {
                            pc += 1;
                        } else {
                            exit_async_cur!();
                        }
                    }
                    RegOp::InstanceOf { dst, obj, cp } => {
                        let href = try_fault!(expect_obj(rget!(obj)));
                        if href.is_null() {
                            rset!(dst, FrameValue::Int(0));
                            pc += 1;
                        } else if cur_cached.alloc_refs.is_invalidated() {
                            exit_async_cur!();
                        } else if let Some(check) =
                            cur_cached.alloc_refs.get(cp).and_then(|e| e.type_check())
                            && let Some(matched) =
                                flat_fast::matches_type_check_sync(gc, check, href)
                        {
                            rset!(dst, FrameValue::Int(i32::from(matched)));
                            pc += 1;
                        } else if let Some(matched) = try_check_type_sync(
                            vm,
                            gc,
                            &cur_cached.class,
                            &cur_cached.method,
                            &cur_cached.alloc_refs,
                            cp,
                            href,
                        ) {
                            rset!(dst, FrameValue::Int(i32::from(matched)));
                            pc += 1;
                        } else {
                            exit_async_cur!();
                        }
                    }

                    // --- Synchronous Register-Window Calls & Returns (handled outside inner dispatch loop
                    //     so `ops`, `regs`, and `pc` stay in CPU registers on every non-call op) ---
                    RegOp::Invoke { kind, cp, site } => {
                        break 'dispatch (pc, FrameStep::Invoke { kind, cp, site });
                    }
                    RegOp::ReturnVoid => break 'dispatch (pc, FrameStep::ReturnVoid),
                    RegOp::ReturnVoidFreeze => break 'dispatch (pc, FrameStep::ReturnVoidFreeze),
                    RegOp::ReturnVal { src, narrow } => {
                        let mut ret_fv = rget!(src);
                        if narrow != ReturnNarrow::None
                            && let FrameValue::Int(i) = ret_fv
                        {
                            ret_fv = FrameValue::Int(narrow_int(i, narrow));
                        }
                        break 'dispatch (pc, FrameStep::ReturnVal(ret_fv));
                    }

                    // --- Rare / Async Opcode Fallback ---
                    RegOp::MonitorEnter { obj } => {
                        let href = try_fault!(expect_obj(rget!(obj)));
                        if href.is_null() {
                            exit_fault!(NullPointerException(None).into());
                        }
                        match thread.try_enter_monitor_raw(vm, gc, href) {
                            Ok(true) => pc += 1,
                            Ok(false) => exit_async_cur!(),
                            Err(err) => exit_fault!(err),
                        }
                    }
                    RegOp::MonitorExit { obj } => {
                        let href = try_fault!(expect_obj(rget!(obj)));
                        if href.is_null() {
                            exit_fault!(NullPointerException(None).into());
                        }
                        match thread.exit_monitor_raw(vm, gc, href) {
                            Ok(()) => pc += 1,
                            Err(err) => exit_fault!(err),
                        }
                    }
                    RegOp::IndyConstFast { dst, jvm_idx } => {
                        if !cur_cached.invalidated.load(Ordering::Acquire)
                            && let Some(bci) =
                                cur_cached.method.instruction_offset(jvm_idx as usize)
                            && let Some(fv) = vm.call_site_cache().get_constant_frame_value_sync(
                                gc,
                                &cur_cached.class,
                                &cur_cached.method,
                                bci,
                            )
                        {
                            if let Some(slot) = regs.get_mut(usize::from(dst)) {
                                *slot = fv;
                            }
                            pc += 1;
                        } else {
                            break 'dispatch (pc, FrameStep::Fallback(jvm_idx));
                        }
                    }
                    RegOp::IndyConstructFast { site } => {
                        if try_exec_indy_construct_fast(vm, gc, cur_cached, cur_prog, regs, site)
                            .is_some()
                        {
                            pc += 1;
                        } else {
                            let jvm_idx = cur_prog
                                .indy_sites
                                .get(usize::from(site))
                                .map_or(0, |s| s.jvm_idx);
                            break 'dispatch (pc, FrameStep::Fallback(jvm_idx));
                        }
                    }
                    RegOp::Fallback { jvm_idx } => {
                        break 'dispatch (pc, FrameStep::Fallback(jvm_idx));
                    }
                }
            }
        };
        pc = next_pc;

        match step {
            FrameStep::Invoke { kind, cp, site } => {
                let cur_cached_arc = &stack
                    .reg_window
                    .frames
                    .last()
                    .ok_or_else(empty_frames_err)?
                    .cached;
                let cur_cached: &CachedRegMethod = cur_cached_arc;
                let cur_prog = &cur_cached.program;
                let regs = stack.reg_window.regs.as_mut_slice();

                let epochs_changed = vm.reg_vm_cache().invalidation_epoch_relaxed() != reg_vm_epoch
                    || vm.method_ref_cache().epoch_relaxed() != method_ref_epoch;
                if epochs_changed
                    && (cur_cached.method_refs.is_invalidated()
                        || cur_cached.invalidated.load(Ordering::Acquire))
                {
                    exit_async_cur!();
                }
                let site_usize = usize::from(site);
                let site_info = try_fault!(
                    cur_prog
                        .call_sites
                        .get(site_usize)
                        .ok_or_else(|| InternalError("Invalid Register-VM call site".to_owned()))
                );
                let arg_start = site_info.arg_start as usize;
                let arg_len = usize::from(site_info.arg_len);
                let caller_arg_len = site_info.arg_len;
                let caller_dst = site_info.dst;
                let caller_has_return = site_info.has_return;
                let arg_regs = try_fault!(
                    cur_prog
                        .call_arg_regs
                        .get(arg_start..arg_start + arg_len)
                        .ok_or_else(|| InternalError("Invalid call argument slice".to_owned()))
                );

                // Check monomorphic per-site inline cache first using a direct 1-load `type_id`
                // check (zero DashMap, zero TypeTable lookup, and zero `Arc` clones on hit!).
                let ic_cell = cur_cached.call_ics.get(site_usize);
                let (recv_tid, recv_href_opt) = match kind {
                    InvokeOpKind::Static => (0u32, None),
                    InvokeOpKind::Special => {
                        let recv_reg = *try_fault!(arg_regs.first().ok_or_else(|| {
                            InternalError("Missing receiver for invokespecial".to_owned())
                        }));
                        let Some(&recv_fv) = regs.get(cur_base + usize::from(recv_reg)) else {
                            return exit_oob_reg_cold(thread, vm, stack, pc, usize::from(recv_reg));
                        };
                        let recv_href = try_fault!(expect_obj(recv_fv));
                        if recv_href.is_null() {
                            if ic_cell.and_then(OnceLock::get).is_some() {
                                exit_fault!(NullPointerException(None).into());
                            }
                            exit_async_cur!();
                        }
                        (0u32, Some(recv_href))
                    }
                    InvokeOpKind::Virtual | InvokeOpKind::Interface => {
                        let recv_reg = *try_fault!(arg_regs.first().ok_or_else(|| {
                            InternalError(
                                "Missing receiver for virtual/interface invoke".to_owned(),
                            )
                        }));
                        let Some(&recv_fv) = regs.get(cur_base + usize::from(recv_reg)) else {
                            return exit_oob_reg_cold(thread, vm, stack, pc, usize::from(recv_reg));
                        };
                        let recv_href = try_fault!(expect_obj(recv_fv));
                        if recv_href.is_null() {
                            if ic_cell.and_then(OnceLock::get).is_some() {
                                exit_fault!(NullPointerException(None).into());
                            }
                            exit_async_cur!();
                        }
                        let tid = flat_fast::header_type_id(recv_href);
                        if track_jit
                            && let Some(cs_prof) = cur_prog
                                .profile
                                .call_sites
                                .get(usize::from(site_info.profile_idx))
                        {
                            cs_prof.record_receiver(tid);
                        }
                        (tid, Some(recv_href))
                    }
                };

                if let Some(ic) = ic_cell.and_then(OnceLock::get)
                    && ic.receiver_type_id == recv_tid
                {
                    match &ic.kind {
                        RegCallIcKind::JavaStrong(_)
                        | RegCallIcKind::JavaSelf
                        | RegCallIcKind::JavaWeak(_) => {
                            let callee_opt = match &ic.kind {
                                RegCallIcKind::JavaStrong(arc) => ((!epochs_changed
                                    || !arc.invalidated.load(Ordering::Acquire))
                                    && can_inline_ic_callee_in_reg_vm(
                                        vm,
                                        arc,
                                        in_continuation,
                                        track_jit,
                                    )
                                    && arc.program.param_local_slots.len() == arg_len)
                                    .then(|| Arc::clone(arc)),
                                RegCallIcKind::JavaSelf => ((!epochs_changed
                                    || !cur_cached.invalidated.load(Ordering::Acquire))
                                    && can_inline_ic_callee_in_reg_vm(
                                        vm,
                                        cur_cached,
                                        in_continuation,
                                        track_jit,
                                    )
                                    && cur_cached.program.param_local_slots.len() == arg_len)
                                    .then(|| Arc::clone(cur_cached_arc)),
                                RegCallIcKind::JavaWeak(weak) => weak.upgrade().filter(|c| {
                                    (!epochs_changed || !c.invalidated.load(Ordering::Acquire))
                                        && can_inline_ic_callee_in_reg_vm(
                                            vm,
                                            c,
                                            in_continuation,
                                            track_jit,
                                        )
                                        && c.program.param_local_slots.len() == arg_len
                                }),
                                _ => None,
                            };
                            if let Some(callee_cached) = callee_opt {
                                ticks_remaining = ticks_remaining.saturating_sub(1);
                                if ticks_remaining == 0 {
                                    exit_yield!(true);
                                }
                                if ticks_remaining.is_multiple_of(8)
                                    && (thread.has_thread_control_event()
                                        || thread.gc_context().is_some_and(
                                            ristretto_gc::ExecutionContext::safepoint_requested,
                                        ))
                                {
                                    exit_yield!(false);
                                }

                                let callee_slots = callee_cached.stack_slots;
                                let new_used = match stack.checked_used_slots(
                                    callee_slots,
                                    &ic.target_class,
                                    &ic.target_method,
                                ) {
                                    Ok(u) => u,
                                    Err(err) => exit_fault!(err),
                                };
                                stack.used_slots = new_used;

                                let callee_base = stack.reg_window.regs.len();
                                let callee_num_regs = usize::from(callee_cached.program.num_regs);
                                stack
                                    .reg_window
                                    .regs
                                    .resize(callee_base + callee_num_regs, FrameValue::Unused);
                                let regs_slice = stack.reg_window.regs.as_mut_slice();
                                for (&src_r, &dst_local) in arg_regs
                                    .iter()
                                    .zip(callee_cached.program.param_local_slots.iter())
                                {
                                    let v = regs_slice
                                        .get(cur_base + usize::from(src_r))
                                        .copied()
                                        .unwrap_or(FrameValue::Unused);
                                    if let Some(dst_slot) =
                                        regs_slice.get_mut(callee_base + usize::from(dst_local))
                                    {
                                        *dst_slot = v;
                                    }
                                }

                                if let Some(caller) = stack.reg_window.frames.last_mut() {
                                    caller.pc = pc;
                                    caller.pending_call_args = caller_arg_len;
                                }
                                stack.reg_window.frames.push(RegFrameEntry {
                                    cached: callee_cached,
                                    reg_base: callee_base,
                                    pc: 0,
                                    pending_call_args: 0,
                                    caller_ret_dst: caller_dst,
                                    has_return_type: caller_has_return,
                                    slots: callee_slots,
                                });
                                cur_base = callee_base;
                                pc = 0;
                                continue 'frame;
                            }
                        }
                        &RegCallIcKind::FastIntrinsic(try_fast) => {
                            if let Some(thread_arc) = {
                                if cached_thread_arc.is_none() {
                                    cached_thread_arc = thread.weak_self().upgrade();
                                }
                                cached_thread_arc.as_ref()
                            } {
                                let mut arg_vals = [FrameValue::Unused; 8];
                                for (slot, &r) in arg_vals.iter_mut().zip(arg_regs.iter()) {
                                    *slot = *regs
                                        .get(cur_base + usize::from(r))
                                        .unwrap_or(&FrameValue::Unused);
                                }
                                let slice = arg_vals.get(..arg_len).unwrap_or(&[]);
                                match flat_fast::try_call_fast_intrinsic_raw(
                                    gc, thread_arc, try_fast, slice,
                                ) {
                                    Ok(Some(ret_fv)) => {
                                        #[cfg(feature = "execution-profile")]
                                        vm.execution_recorder
                                            .intrinsic(&ic.target_class, &ic.target_method);
                                        if let Some(dst) = caller_dst
                                            && let Some(slot) =
                                                regs.get_mut(cur_base + usize::from(dst))
                                        {
                                            *slot = ret_fv;
                                        }
                                        pc += 1;
                                        continue 'frame;
                                    }
                                    Ok(None) => {}
                                    Err(err) => {
                                        exit_fault!(err);
                                    }
                                }
                            }
                        }
                        RegCallIcKind::ObjectInit => {
                            #[cfg(not(feature = "execution-profile"))]
                            if !in_continuation
                                && let Some(recv_href) = recv_href_opt
                                && (!finalization_enabled
                                    || flat_fast::header_class_ref(gc, recv_href)
                                        .and_then(Class::has_finalizer_fast)
                                        == Some(false))
                            {
                                pc += 1;
                                continue 'frame;
                            }
                        }
                        RegCallIcKind::Cold => {}
                    }

                    let target_class = ic.target_class.clone();
                    let target_method = ic.target_method.clone();
                    let intrinsic = ic.intrinsic;
                    return exec_ic_hit_cold(
                        thread,
                        vm,
                        stack,
                        pc,
                        arg_len,
                        caller_has_return,
                        in_continuation,
                        target_class,
                        target_method,
                        intrinsic,
                    );
                }

                match exec_invoke_miss_cold(
                    thread,
                    vm,
                    gc,
                    stack,
                    pc,
                    cur_base,
                    kind,
                    cp,
                    site_usize,
                    recv_tid,
                    recv_href_opt,
                    &mut ticks_remaining,
                    &mut cached_thread_arc,
                    in_continuation,
                    is_interpreted,
                    track_jit,
                    finalization_enabled,
                )? {
                    ColdInvokeOutcome::NextPc => pc += 1,
                    ColdInvokeOutcome::PushedFrame { callee_base } => {
                        cur_base = callee_base;
                        pc = 0;
                    }
                    ColdInvokeOutcome::Exit(outcome) => return Ok(*outcome),
                }
            }
            FrameStep::ReturnVoid => {
                let Some(popped) = stack.reg_window.frames.pop() else {
                    return Err(empty_frames_err());
                };
                let Some(caller) = stack.reg_window.frames.last_mut() else {
                    stack.reg_window.regs.clear();
                    return Ok(RegBatchOutcome::RootReturn(None));
                };
                stack.used_slots = stack.used_slots.saturating_sub(popped.slots);
                stack.reg_window.regs.truncate(cur_base);
                caller.pending_call_args = 0;
                cur_base = caller.reg_base;
                pc = caller.pc + 1;
            }
            FrameStep::ReturnVoidFreeze => {
                // JLS §17.5: ensure writes to final instance fields in `<init>` are visible
                // before the constructed reference can be observed by other threads on weakly
                // ordered architectures (AArch64, RISC-V).
                std::sync::atomic::fence(Ordering::Release);
                let Some(popped) = stack.reg_window.frames.pop() else {
                    return Err(empty_frames_err());
                };
                let Some(caller) = stack.reg_window.frames.last_mut() else {
                    stack.reg_window.regs.clear();
                    return Ok(RegBatchOutcome::RootReturn(None));
                };
                stack.used_slots = stack.used_slots.saturating_sub(popped.slots);
                stack.reg_window.regs.truncate(cur_base);
                caller.pending_call_args = 0;
                cur_base = caller.reg_base;
                pc = caller.pc + 1;
            }
            FrameStep::ReturnVal(ret_fv) => {
                let Some(popped) = stack.reg_window.frames.pop() else {
                    return Err(empty_frames_err());
                };
                let Some(caller) = stack.reg_window.frames.last_mut() else {
                    stack.reg_window.regs.clear();
                    return Ok(RegBatchOutcome::RootReturn(Some(ret_fv)));
                };
                stack.used_slots = stack.used_slots.saturating_sub(popped.slots);
                stack.reg_window.regs.truncate(cur_base);
                let ret_dst = popped.caller_ret_dst;
                caller.pending_call_args = 0;
                cur_base = caller.reg_base;
                pc = caller.pc + 1;
                if let Some(dst) = ret_dst
                    && let Some(slot) = stack.reg_window.regs.get_mut(cur_base + usize::from(dst))
                {
                    *slot = ret_fv;
                }
            }
            FrameStep::Fallback(jvm_idx) => {
                return exec_fallback(thread, vm, stack, pc, cur_base, jvm_idx);
            }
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
            FrameStep::CheckOsr(next_be) => {
                if let Some(outcome) = check_osr_backedge_cold(thread, vm, stack, pc, next_be)? {
                    return Ok(outcome);
                }
                ticks_remaining = ticks_remaining.saturating_sub(1);
                if ticks_remaining == 0 {
                    exit_yield!(true);
                }
                if thread.has_thread_control_event()
                    || thread
                        .gc_context()
                        .is_some_and(ristretto_gc::ExecutionContext::safepoint_requested)
                {
                    exit_yield!(false);
                }
            }
        }
    }
}
