//! Zero-`unsafe` flat register-window execution engine for the Stage-3 Register-Based Bytecode VM.
//!
//! Runs identically on both native (`-Xint` and Tier-0 warmup) and `wasm32-wasip3` (WASI).
//! Executes synchronous Java-to-Java calls, returns, flat fields/arrays/allocations, switches, and
//! borrowed-reference `SyncFast`/`AsyncFast` intrinsics inside a single flat register window
//! (`RegWindow`) without leaving `JavaStack` or allocating per-call `Frame`/`FrameState` objects.

use super::ir::{InvokeOpKind, RegOp, RegProgram, ReturnNarrow, SyncSlot};
use super::{CachedRegMethod, RegCallIcTarget, RegFrameEntry};
use crate::Error::{InternalError, InvalidOperand};
use crate::JavaError::{
    ArithmeticException, ArrayIndexOutOfBoundsException, NegativeArraySizeException,
    NullPointerException,
};
use crate::flat_fast;
use crate::frame::{BatchExit, CallParameters, ExecutionResult, IntrinsicBinding, MethodCall};
use crate::intrinsic_methods::{BoundIntrinsic, IntrinsicMethod};
use crate::local_variables::FrameValue;
use crate::method_ref_cache::InvokeKind;
use crate::thread::{InstructionBudget, JavaStack, Thread};
use crate::{Frame, Result, VM};
use ristretto_classfile::attributes::Instruction;
use ristretto_classfile::{BaseType, MethodAccessFlags};
use ristretto_classloader::gc_object::{flat_array_alloc_size, primitive_array_type_info};
use ristretto_classloader::{Class, FastArrayAccess, FastRefStore, Method};
use ristretto_gc::{
    GarbageCollector, HeapRef, TYPE_ID_CHAR_ARRAY, TYPE_ID_DOUBLE_ARRAY, TYPE_ID_FLOAT_ARRAY,
    TYPE_ID_INT_ARRAY, TYPE_ID_LONG_ARRAY, TYPE_ID_SHORT_ARRAY,
};
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// Maximum backward-branch / call ticks executed in one synchronous Register-VM batch before
/// checking cooperative safepoints and returning control to the async trampoline.
pub(crate) const REG_VM_BATCH_TICKS: usize = 4096;

/// Backward-branch count triggering Hot-Loop On-Stack Replacement (OSR) into the native fast JIT.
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
const OSR_BACKEDGE_THRESHOLD: u32 = 4096;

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
    /// Root frame reached a hot empty-stack loop header eligible for native JIT On-Stack
    /// Replacement (OSR) at bytecode offset `osr_bci` after materializing onto `JavaStack.entries`.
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
    Osr { osr_bci: usize },
}

#[inline]
fn frame_value_kind(v: FrameValue) -> &'static str {
    match v {
        FrameValue::Unused => "unused",
        FrameValue::Int(_) => "int",
        FrameValue::Long(_) => "long",
        FrameValue::Float(_) => "float",
        FrameValue::Double(_) => "double",
        FrameValue::Object(_) => "reference",
    }
}

#[inline]
fn expect_int(v: FrameValue) -> Result<i32> {
    match v {
        FrameValue::Int(i) => Ok(i),
        other => Err(InvalidOperand {
            expected: "int".to_owned(),
            actual: frame_value_kind(other).to_owned(),
        }),
    }
}

#[inline]
fn expect_long(v: FrameValue) -> Result<i64> {
    match v {
        FrameValue::Long(l) => Ok(l),
        other => Err(InvalidOperand {
            expected: "long".to_owned(),
            actual: frame_value_kind(other).to_owned(),
        }),
    }
}

#[inline]
fn expect_float(v: FrameValue) -> Result<f32> {
    match v {
        FrameValue::Float(f) => Ok(f),
        other => Err(InvalidOperand {
            expected: "float".to_owned(),
            actual: frame_value_kind(other).to_owned(),
        }),
    }
}

#[inline]
fn expect_double(v: FrameValue) -> Result<f64> {
    match v {
        FrameValue::Double(d) => Ok(d),
        other => Err(InvalidOperand {
            expected: "double".to_owned(),
            actual: frame_value_kind(other).to_owned(),
        }),
    }
}

#[inline]
fn expect_obj(v: FrameValue) -> Result<HeapRef> {
    match v {
        FrameValue::Object(href) => Ok(href),
        other => Err(InvalidOperand {
            expected: "reference".to_owned(),
            actual: frame_value_kind(other).to_owned(),
        }),
    }
}

#[inline]
fn narrow_int(val: i32, narrow: ReturnNarrow) -> i32 {
    match narrow {
        ReturnNarrow::None => val,
        ReturnNarrow::Boolean => val & 1,
        ReturnNarrow::Byte => i32::from(val.to_le_bytes()[0].cast_signed()),
        ReturnNarrow::Char => i32::from(u16::from_le_bytes([
            val.to_le_bytes()[0],
            val.to_le_bytes()[1],
        ])),
        ReturnNarrow::Short => i32::from(i16::from_le_bytes([
            val.to_le_bytes()[0],
            val.to_le_bytes()[1],
        ])),
    }
}

#[inline]
fn array_type_from_code(code: u8) -> Option<BaseType> {
    match code {
        4 => Some(BaseType::Boolean),
        5 => Some(BaseType::Char),
        6 => Some(BaseType::Float),
        7 => Some(BaseType::Double),
        8 => Some(BaseType::Byte),
        9 => Some(BaseType::Short),
        10 => Some(BaseType::Int),
        11 => Some(BaseType::Long),
        _ => None,
    }
}

#[inline]
fn fcmp(a: f32, b: f32, nan_val: i32) -> i32 {
    if a.is_nan() || b.is_nan() {
        nan_val
    } else if a > b {
        1
    } else if a < b {
        -1
    } else {
        0
    }
}

#[inline]
fn dcmp(a: f64, b: f64, nan_val: i32) -> i32 {
    if a.is_nan() || b.is_nan() {
        nan_val
    } else if a > b {
        1
    } else if a < b {
        -1
    } else {
        0
    }
}

/// Checks if `target_method` is eligible to be pushed directly onto the in-loop Register-VM stack
/// without leaving `run_sync_interpreter`.
#[inline]
fn can_inline_call_in_reg_vm(
    vm: &VM,
    class: &Arc<Class>,
    method: &Arc<Method>,
    in_continuation: bool,
    is_interpreted: bool,
    program: &RegProgram,
) -> bool {
    if method.is_native()
        || method.is_abstract()
        || method.is_scoped_memory_access()
        || method
            .access_flags()
            .contains(MethodAccessFlags::SYNCHRONIZED)
    {
        return false;
    }
    if !is_interpreted && !in_continuation {
        // In Native JIT mode, respect tiered JIT compilation triggers:
        // - If already JIT-compiled, exit so JIT executes it!
        // - If non-JDK with a loop (or `-Xbatch`), or past threshold, exit so JIT compiles it!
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
        if let Some(compiler) = vm.compiler() {
            if compiler.is_bootstrapping() {
                return true;
            }
            if compiler.lookup_fast_compiled(method).is_some() {
                return false;
            }
            if compiler.is_fast_rejected(class, method) {
                return true;
            }
            let cname = class.name();
            if cname == "jdk/internal/vm/vector/VectorSupport" {
                return false;
            }
            let is_jdk = cname.starts_with("java/")
                || cname.starts_with("javax/")
                || cname.starts_with("jdk/")
                || cname.starts_with("sun/")
                || cname.starts_with("com/sun/");
            if !is_jdk
                && method.name() != "<clinit>"
                && (!vm.configuration().batch_compilation() || program.has_loop)
            {
                return false;
            }
            let threshold = if is_jdk {
                if program.has_loop { 32 } else { 128 }
            } else {
                16
            };
            let prev = program.profile.invocations.fetch_add(1, Ordering::Relaxed);
            if prev + 1 >= threshold {
                return false;
            }
        }
        #[cfg(not(any(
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
        )))]
        {
            let _ = (vm, class, program);
        }
    }
    true
}

/// Reconstructs one frame's canonical operand stack from its `SyncSlot` slice into `out`.
fn collect_sync_stack(
    regs: &[FrameValue],
    reg_base: usize,
    sync_slots: &[SyncSlot],
    out: &mut Vec<FrameValue>,
) {
    out.clear();
    out.reserve(sync_slots.len());
    for &slot in sync_slots {
        let fv = match slot {
            SyncSlot::Reg(r) => regs
                .get(reg_base + usize::from(r))
                .copied()
                .unwrap_or(FrameValue::Unused),
            SyncSlot::ConstI32(v) => FrameValue::Int(v),
        };
        out.push(fv);
    }
}

/// Materializes all active Register-VM frames back into `stack.entries` (preserving exact JVM
/// instruction indices, locals, operand stacks, and `used_slots` accounting) and clears
/// `stack.reg_window`.
fn materialize_to_java_stack(
    thread: &Thread,
    vm: &VM,
    stack: &mut JavaStack,
    top_pc: usize,
    pop_top_stack_count: usize,
) -> Result<()> {
    materialize_to_java_stack_with_osr(thread, vm, stack, top_pc, pop_top_stack_count, None)
}

/// Like [`materialize_to_java_stack`], but when `top_osr_jvm_idx` is `Some(jvm_idx)`, materializes
/// the top frame at the exact empty-stack OSR loop header `jvm_idx` (undoing any leading pure
/// virtual loads/constants fused onto the first `RegOp` of the loop header).
fn materialize_to_java_stack_with_osr(
    thread: &Thread,
    vm: &VM,
    stack: &mut JavaStack,
    top_pc: usize,
    pop_top_stack_count: usize,
    top_osr_jvm_idx: Option<usize>,
) -> Result<()> {
    let mut frames = std::mem::take(&mut stack.reg_window.frames);
    let regs = std::mem::take(&mut stack.reg_window.regs);
    let mut tmp_stack = Vec::with_capacity(16);

    if let Some(last) = frames.last_mut() {
        last.pc = top_pc;
        last.pending_call_args = 0;
    }

    let gc = vm.garbage_collector();
    let frame_count = frames.len();
    for (idx, frame_entry) in frames.drain(..).enumerate() {
        let prog = &frame_entry.cached.program;
        let max_locals = usize::from(prog.max_locals);
        let locals_slice = regs
            .get(frame_entry.reg_base..frame_entry.reg_base + max_locals)
            .unwrap_or(&[]);
        let (jvm_idx, use_empty_osr_stack) = if idx + 1 == frame_count
            && let Some(osr_idx) = top_osr_jvm_idx
        {
            (osr_idx, true)
        } else {
            (prog.jvm_idx_at(frame_entry.pc), false)
        };
        if use_empty_osr_stack {
            tmp_stack.clear();
        } else {
            let sync_slots = prog.sync_slots_at(frame_entry.pc);
            let live_slots = if idx + 1 < frame_count {
                let trimmed = sync_slots
                    .len()
                    .saturating_sub(usize::from(frame_entry.pending_call_args));
                sync_slots.get(..trimmed).unwrap_or(&[])
            } else {
                sync_slots
            };
            collect_sync_stack(&regs, frame_entry.reg_base, live_slots, &mut tmp_stack);
        }

        if idx == 0 {
            let entry0 = stack.entries.last_mut().ok_or_else(|| {
                InternalError("Interpreter stack unexpectedly empty during reg_vm sync".to_owned())
            })?;
            let state0 = entry0.state.as_mut().ok_or_else(|| {
                InternalError("Interpreter frame state is already in use".to_owned())
            })?;
            state0.locals.overwrite_from_frame_slice(locals_slice);
            state0.stack.overwrite_from_frame_slice(&tmp_stack);
            entry0.frame.set_instruction_index(jvm_idx);
        } else {
            let mut state = stack.take_state();
            if thread.gc_context().is_some() {
                let _ = state.unpin_for_sync(gc);
            }
            state.stack.reset(frame_entry.method.max_stack());
            state.locals.overwrite_from_frame_slice(locals_slice);
            state.stack.overwrite_from_frame_slice(&tmp_stack);
            let frame =
                stack.take_frame(thread.weak_self(), &frame_entry.class, &frame_entry.method);
            frame.set_instruction_index(jvm_idx);
            stack.push_materialized_reg_frame(
                frame,
                state,
                frame_entry.slots,
                frame_entry.has_return_type,
            );
        }
    }

    if pop_top_stack_count > 0
        && let Some(top_entry) = stack.entries.last_mut()
        && let Some(top_state) = top_entry.state.as_mut()
    {
        top_state.stack.discard(pop_top_stack_count);
    }

    // Retain allocated backing buffers inside `reg_window` (empty, zero live roots) for reuse.
    let mut empty_regs = regs;
    empty_regs.clear();
    stack.reg_window.regs = empty_regs;
    stack.reg_window.frames = frames;
    Ok(())
}

/// Executes a synchronous Register-VM batch starting from the top frame of `stack.entries`.
///
/// Returns `RegBatchOutcome::UseStackInterpreter` when the top frame is not eligible for the
/// Register VM (e.g. `jsr`/`ret`, pinned standalone test stack, or non-canonical resume cursor).
#[expect(
    clippy::too_many_lines,
    reason = "Tight single-loop register bytecode VM covers all JVM opcodes without indirection"
)]
#[inline(never)]
pub(crate) fn execute_reg_batch<const ACCOUNT: bool>(
    thread: &Thread,
    vm: &VM,
    stack: &mut JavaStack,
    budget: &mut InstructionBudget<'_>,
    in_continuation: bool,
) -> Result<RegBatchOutcome> {
    let reg_cache = vm.reg_vm_cache();
    let gc: &Arc<GarbageCollector> = vm.garbage_collector();
    let is_interpreted = vm
        .compiler()
        .is_none_or(crate::jit::Compiler::is_interpreted);

    // Inspect top `StackEntry` and validate Register-VM eligibility.
    let (root_class, root_method, root_cached, start_pc) = {
        let Some(entry) = stack.entries.last() else {
            return Ok(RegBatchOutcome::UseStackInterpreter);
        };
        let Some(state) = entry.state.as_ref() else {
            return Ok(RegBatchOutcome::UseStackInterpreter);
        };
        if !state.stack.is_unpinned_sync() {
            return Ok(RegBatchOutcome::UseStackInterpreter);
        }
        let Some(cached) = reg_cache.get_or_lower(vm, entry.frame.class(), entry.frame.method())
        else {
            return Ok(RegBatchOutcome::UseStackInterpreter);
        };
        let cur_jvm_idx = entry.frame.instruction_index_raw();
        let cur_sp = state.stack.as_frame_slice().len();
        let Some(start_pc) = cached.program.entry_pc(cur_jvm_idx, cur_sp) else {
            return Ok(RegBatchOutcome::UseStackInterpreter);
        };
        (
            entry.frame.class().clone(),
            entry.frame.method().clone(),
            cached,
            start_pc,
        )
    };

    // Load root frame's locals and operand stack into `stack.reg_window.regs[0..num_regs]`.
    {
        let num_regs = usize::from(root_cached.program.num_regs);
        let max_locals = usize::from(root_cached.program.max_locals);
        stack.reg_window.regs.clear();
        stack.reg_window.regs.resize(num_regs, FrameValue::Unused);
        if let Some(entry) = stack.entries.last()
            && let Some(state) = entry.state.as_ref()
        {
            let locals_in = state.locals.as_frame_slice();
            let copy_l = locals_in.len().min(max_locals);
            if let (Some(dst), Some(src)) = (
                stack.reg_window.regs.get_mut(..copy_l),
                locals_in.get(..copy_l),
            ) {
                dst.copy_from_slice(src);
            }
            let stack_in = state.stack.as_frame_slice();
            let copy_s = stack_in.len().min(num_regs.saturating_sub(max_locals));
            if let (Some(dst), Some(src)) = (
                stack
                    .reg_window
                    .regs
                    .get_mut(max_locals..max_locals + copy_s),
                stack_in.get(..copy_s),
            ) {
                dst.copy_from_slice(src);
            }
        }
        stack.reg_window.frames.clear();
        stack.reg_window.frames.push(RegFrameEntry {
            class: root_class,
            method: root_method,
            cached: root_cached,
            reg_base: 0,
            pc: start_pc,
            pending_call_args: 0,
            caller_ret_dst: None,
            has_return_type: false,
            slots: 0,
        });
    }

    let mut ticks_remaining = REG_VM_BATCH_TICKS;
    let mut pc = start_pc;

    macro_rules! cur_frame {
        () => {
            stack.reg_window.frames.last().ok_or_else(|| {
                InternalError("Register VM frame stack unexpectedly empty".to_owned())
            })?
        };
    }

    macro_rules! exit_fault {
        ($err:expr) => {{
            let err = $err;
            materialize_to_java_stack(thread, vm, stack, pc, 0)?;
            return Ok(RegBatchOutcome::Exit(BatchExit::Fault(err)));
        }};
    }

    macro_rules! exit_async_cur {
        () => {{
            let jvm_idx = cur_frame!().cached.program.jvm_idx_at(pc);
            let ins = cur_frame!()
                .method
                .code()
                .get(jvm_idx)
                .cloned()
                .ok_or_else(|| InternalError(format!("Missing JVM instruction at {jvm_idx}")))?;
            materialize_to_java_stack(thread, vm, stack, pc, 0)?;
            return Ok(RegBatchOutcome::Exit(BatchExit::Async(ins)));
        }};
    }

    macro_rules! handle_backedge {
        ($profile:expr, $prog:expr) => {{
            let prog: &RegProgram = $prog;
            if $profile && !is_interpreted {
                let prev_be = prog.profile.backedges.fetch_add(1, Ordering::Relaxed);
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
                if !ACCOUNT
                    && prev_be.wrapping_add(1) >= OSR_BACKEDGE_THRESHOLD
                    && let Some(compiler) = vm.compiler()
                    && !compiler.is_bootstrapping()
                    && let Some(osr_jvm_idx) = prog.osr_header_jvm_idx(pc)
                    && !cur_frame!()
                        .method
                        .access_flags()
                        .contains(MethodAccessFlags::SYNCHRONIZED)
                    && (stack.reg_window.frames.len() > 1
                        || stack.entries.last().is_some_and(|e| !e.has_held_monitor()))
                    && let Some(osr_bci) = cur_frame!().method.instruction_offset(osr_jvm_idx)
                {
                    let next_be = prev_be.wrapping_add(1);
                    let trigger_osr = if next_be == OSR_BACKEDGE_THRESHOLD {
                        true
                    } else if cfg!(target_family = "wasm") {
                        match compiler.osr_bci_status(&cur_frame!().method, osr_bci) {
                            // Re-enter already-compiled OSR entry immediately after cooperative yield.
                            Some(true) => true,
                            // Never retry a permanently rejected OSR loop header.
                            Some(false) => false,
                            // Compile a second hot loop in the same method once it heats up.
                            None => next_be.trailing_zeros() >= 10,
                        }
                    } else {
                        false
                    };
                    if trigger_osr {
                        materialize_to_java_stack_with_osr(
                            thread,
                            vm,
                            stack,
                            pc,
                            0,
                            Some(osr_jvm_idx),
                        )?;
                        return Ok(RegBatchOutcome::Osr { osr_bci });
                    }
                }
                let _ = prev_be;
            }
            ticks_remaining = ticks_remaining.saturating_sub(1);
            if ticks_remaining == 0 {
                materialize_to_java_stack(thread, vm, stack, pc, 0)?;
                return Ok(RegBatchOutcome::Exit(BatchExit::Yield));
            }
            if thread.has_thread_control_event()
                || thread
                    .gc_context()
                    .is_some_and(ristretto_gc::ExecutionContext::safepoint_requested)
            {
                materialize_to_java_stack(thread, vm, stack, pc, 0)?;
                return Ok(RegBatchOutcome::Exit(BatchExit::Complete(
                    ExecutionResult::Continue,
                )));
            }
        }};
    }

    let mut cur_cached: Arc<CachedRegMethod> = Arc::clone(&cur_frame!().cached);
    let mut cur_base: usize = 0;

    loop {
        let cur_prog = &cur_cached.program;
        let Some(&op) = cur_prog.ops.get(pc) else {
            exit_fault!(InternalError(format!("Invalid Register-VM PC {pc}")));
        };
        if ACCOUNT && !matches!(op, RegOp::Mov { .. } | RegOp::LoadI32 { .. }) && budget.record() {
            materialize_to_java_stack(thread, vm, stack, pc, 0)?;
            return Ok(RegBatchOutcome::Exit(BatchExit::Yield));
        }

        let regs = stack.reg_window.regs.as_mut_slice();

        macro_rules! rget {
            ($r:expr) => {
                *regs
                    .get(cur_base + usize::from($r))
                    .ok_or_else(|| InternalError(format!("Register index out of bounds: {}", $r)))?
            };
        }
        macro_rules! rset {
            ($r:expr, $v:expr) => {
                *regs.get_mut(cur_base + usize::from($r)).ok_or_else(|| {
                    InternalError(format!("Register index out of bounds: {}", $r))
                })? = $v;
            };
        }

        match op {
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
                let val = *cur_prog
                    .const_i64
                    .get(usize::from(idx))
                    .ok_or_else(|| InternalError("Invalid i64 constant pool index".to_owned()))?;
                rset!(dst, FrameValue::Long(val));
                pc += 1;
            }
            RegOp::LoadF32 { dst, bits } => {
                rset!(dst, FrameValue::Float(f32::from_bits(bits)));
                pc += 1;
            }
            RegOp::LoadF64 { dst, idx } => {
                let val = *cur_prog
                    .const_f64
                    .get(usize::from(idx))
                    .ok_or_else(|| InternalError("Invalid f64 constant pool index".to_owned()))?;
                rset!(dst, FrameValue::Double(val));
                pc += 1;
            }
            RegOp::LoadNull { dst } => {
                rset!(dst, FrameValue::Object(HeapRef::NULL));
                pc += 1;
            }
            RegOp::Ldc { .. } => {
                exit_async_cur!();
            }

            // --- Integer ALU ---
            RegOp::Iadd { dst, lhs, rhs } => {
                let a = expect_int(rget!(lhs))?;
                let b = expect_int(rget!(rhs))?;
                rset!(dst, FrameValue::Int(a.wrapping_add(b)));
                pc += 1;
            }
            RegOp::Isub { dst, lhs, rhs } => {
                let a = expect_int(rget!(lhs))?;
                let b = expect_int(rget!(rhs))?;
                rset!(dst, FrameValue::Int(a.wrapping_sub(b)));
                pc += 1;
            }
            RegOp::Imul { dst, lhs, rhs } => {
                let a = expect_int(rget!(lhs))?;
                let b = expect_int(rget!(rhs))?;
                rset!(dst, FrameValue::Int(a.wrapping_mul(b)));
                pc += 1;
            }
            RegOp::Idiv { dst, lhs, rhs } => {
                let a = expect_int(rget!(lhs))?;
                let b = expect_int(rget!(rhs))?;
                if b == 0 {
                    exit_fault!(ArithmeticException("/ by zero".to_owned()).into());
                }
                rset!(dst, FrameValue::Int(a.wrapping_div(b)));
                pc += 1;
            }
            RegOp::Irem { dst, lhs, rhs } => {
                let a = expect_int(rget!(lhs))?;
                let b = expect_int(rget!(rhs))?;
                if b == 0 {
                    exit_fault!(ArithmeticException("/ by zero".to_owned()).into());
                }
                rset!(dst, FrameValue::Int(a.wrapping_rem(b)));
                pc += 1;
            }
            RegOp::Iand { dst, lhs, rhs } => {
                let a = expect_int(rget!(lhs))?;
                let b = expect_int(rget!(rhs))?;
                rset!(dst, FrameValue::Int(a & b));
                pc += 1;
            }
            RegOp::Ior { dst, lhs, rhs } => {
                let a = expect_int(rget!(lhs))?;
                let b = expect_int(rget!(rhs))?;
                rset!(dst, FrameValue::Int(a | b));
                pc += 1;
            }
            RegOp::Ixor { dst, lhs, rhs } => {
                let a = expect_int(rget!(lhs))?;
                let b = expect_int(rget!(rhs))?;
                rset!(dst, FrameValue::Int(a ^ b));
                pc += 1;
            }
            RegOp::Ishl { dst, lhs, rhs } => {
                let a = expect_int(rget!(lhs))?;
                let b = expect_int(rget!(rhs))?;
                let shift = u32::from_ne_bytes(b.to_ne_bytes()) & 0x1f;
                rset!(dst, FrameValue::Int(a.wrapping_shl(shift)));
                pc += 1;
            }
            RegOp::Ishr { dst, lhs, rhs } => {
                let a = expect_int(rget!(lhs))?;
                let b = expect_int(rget!(rhs))?;
                let shift = u32::from_ne_bytes(b.to_ne_bytes()) & 0x1f;
                rset!(dst, FrameValue::Int(a.wrapping_shr(shift)));
                pc += 1;
            }
            RegOp::Iushr { dst, lhs, rhs } => {
                let a = expect_int(rget!(lhs))?;
                let b = expect_int(rget!(rhs))?;
                let shift = u32::from_ne_bytes(b.to_ne_bytes()) & 0x1f;
                let ua = u32::from_ne_bytes(a.to_ne_bytes()).wrapping_shr(shift);
                rset!(dst, FrameValue::Int(i32::from_ne_bytes(ua.to_ne_bytes())));
                pc += 1;
            }
            RegOp::Ineg { dst, src } => {
                let a = expect_int(rget!(src))?;
                rset!(dst, FrameValue::Int(a.wrapping_neg()));
                pc += 1;
            }
            RegOp::IaddConst { dst, src, imm } => {
                let a = expect_int(rget!(src))?;
                rset!(dst, FrameValue::Int(a.wrapping_add(imm)));
                pc += 1;
            }
            RegOp::IsubConst { dst, src, imm } => {
                let a = expect_int(rget!(src))?;
                rset!(dst, FrameValue::Int(a.wrapping_sub(imm)));
                pc += 1;
            }
            RegOp::Iinc { reg, delta } => {
                let a = expect_int(rget!(reg))?;
                rset!(reg, FrameValue::Int(a.wrapping_add(delta)));
                pc += 1;
            }

            // --- Long ALU ---
            RegOp::Ladd { dst, lhs, rhs } => {
                let a = expect_long(rget!(lhs))?;
                let b = expect_long(rget!(rhs))?;
                rset!(dst, FrameValue::Long(a.wrapping_add(b)));
                pc += 1;
            }
            RegOp::Lsub { dst, lhs, rhs } => {
                let a = expect_long(rget!(lhs))?;
                let b = expect_long(rget!(rhs))?;
                rset!(dst, FrameValue::Long(a.wrapping_sub(b)));
                pc += 1;
            }
            RegOp::Lmul { dst, lhs, rhs } => {
                let a = expect_long(rget!(lhs))?;
                let b = expect_long(rget!(rhs))?;
                rset!(dst, FrameValue::Long(a.wrapping_mul(b)));
                pc += 1;
            }
            RegOp::Ldiv { dst, lhs, rhs } => {
                let a = expect_long(rget!(lhs))?;
                let b = expect_long(rget!(rhs))?;
                if b == 0 {
                    exit_fault!(ArithmeticException("/ by zero".to_owned()).into());
                }
                rset!(dst, FrameValue::Long(a.wrapping_div(b)));
                pc += 1;
            }
            RegOp::Lrem { dst, lhs, rhs } => {
                let a = expect_long(rget!(lhs))?;
                let b = expect_long(rget!(rhs))?;
                if b == 0 {
                    exit_fault!(ArithmeticException("/ by zero".to_owned()).into());
                }
                rset!(dst, FrameValue::Long(a.wrapping_rem(b)));
                pc += 1;
            }
            RegOp::Land { dst, lhs, rhs } => {
                let a = expect_long(rget!(lhs))?;
                let b = expect_long(rget!(rhs))?;
                rset!(dst, FrameValue::Long(a & b));
                pc += 1;
            }
            RegOp::Lor { dst, lhs, rhs } => {
                let a = expect_long(rget!(lhs))?;
                let b = expect_long(rget!(rhs))?;
                rset!(dst, FrameValue::Long(a | b));
                pc += 1;
            }
            RegOp::Lxor { dst, lhs, rhs } => {
                let a = expect_long(rget!(lhs))?;
                let b = expect_long(rget!(rhs))?;
                rset!(dst, FrameValue::Long(a ^ b));
                pc += 1;
            }
            RegOp::Lshl { dst, lhs, rhs } => {
                let a = expect_long(rget!(lhs))?;
                let b = expect_int(rget!(rhs))?;
                let shift = u32::from_ne_bytes(b.to_ne_bytes()) & 0x3f;
                rset!(dst, FrameValue::Long(a.wrapping_shl(shift)));
                pc += 1;
            }
            RegOp::Lshr { dst, lhs, rhs } => {
                let a = expect_long(rget!(lhs))?;
                let b = expect_int(rget!(rhs))?;
                let shift = u32::from_ne_bytes(b.to_ne_bytes()) & 0x3f;
                rset!(dst, FrameValue::Long(a.wrapping_shr(shift)));
                pc += 1;
            }
            RegOp::Lushr { dst, lhs, rhs } => {
                let a = expect_long(rget!(lhs))?;
                let b = expect_int(rget!(rhs))?;
                let shift = u32::from_ne_bytes(b.to_ne_bytes()) & 0x3f;
                let ua = u64::from_ne_bytes(a.to_ne_bytes()).wrapping_shr(shift);
                rset!(dst, FrameValue::Long(i64::from_ne_bytes(ua.to_ne_bytes())));
                pc += 1;
            }
            RegOp::Lneg { dst, src } => {
                let a = expect_long(rget!(src))?;
                rset!(dst, FrameValue::Long(a.wrapping_neg()));
                pc += 1;
            }
            RegOp::Lcmp { dst, lhs, rhs } => {
                let a = expect_long(rget!(lhs))?;
                let b = expect_long(rget!(rhs))?;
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
                let a = expect_float(rget!(lhs))?;
                let b = expect_float(rget!(rhs))?;
                rset!(dst, FrameValue::Float(a + b));
                pc += 1;
            }
            RegOp::Fsub { dst, lhs, rhs } => {
                let a = expect_float(rget!(lhs))?;
                let b = expect_float(rget!(rhs))?;
                rset!(dst, FrameValue::Float(a - b));
                pc += 1;
            }
            RegOp::Fmul { dst, lhs, rhs } => {
                let a = expect_float(rget!(lhs))?;
                let b = expect_float(rget!(rhs))?;
                rset!(dst, FrameValue::Float(a * b));
                pc += 1;
            }
            RegOp::Fdiv { dst, lhs, rhs } => {
                let a = expect_float(rget!(lhs))?;
                let b = expect_float(rget!(rhs))?;
                rset!(dst, FrameValue::Float(a / b));
                pc += 1;
            }
            RegOp::Frem { dst, lhs, rhs } => {
                let a = expect_float(rget!(lhs))?;
                let b = expect_float(rget!(rhs))?;
                rset!(dst, FrameValue::Float(a % b));
                pc += 1;
            }
            RegOp::Fneg { dst, src } => {
                let a = expect_float(rget!(src))?;
                rset!(dst, FrameValue::Float(-a));
                pc += 1;
            }
            RegOp::Fcmpl { dst, lhs, rhs } => {
                let a = expect_float(rget!(lhs))?;
                let b = expect_float(rget!(rhs))?;
                rset!(dst, FrameValue::Int(fcmp(a, b, -1)));
                pc += 1;
            }
            RegOp::Fcmpg { dst, lhs, rhs } => {
                let a = expect_float(rget!(lhs))?;
                let b = expect_float(rget!(rhs))?;
                rset!(dst, FrameValue::Int(fcmp(a, b, 1)));
                pc += 1;
            }

            // --- Double ALU ---
            RegOp::Dadd { dst, lhs, rhs } => {
                let a = expect_double(rget!(lhs))?;
                let b = expect_double(rget!(rhs))?;
                rset!(dst, FrameValue::Double(a + b));
                pc += 1;
            }
            RegOp::Dsub { dst, lhs, rhs } => {
                let a = expect_double(rget!(lhs))?;
                let b = expect_double(rget!(rhs))?;
                rset!(dst, FrameValue::Double(a - b));
                pc += 1;
            }
            RegOp::Dmul { dst, lhs, rhs } => {
                let a = expect_double(rget!(lhs))?;
                let b = expect_double(rget!(rhs))?;
                rset!(dst, FrameValue::Double(a * b));
                pc += 1;
            }
            RegOp::Ddiv { dst, lhs, rhs } => {
                let a = expect_double(rget!(lhs))?;
                let b = expect_double(rget!(rhs))?;
                rset!(dst, FrameValue::Double(a / b));
                pc += 1;
            }
            RegOp::Drem { dst, lhs, rhs } => {
                let a = expect_double(rget!(lhs))?;
                let b = expect_double(rget!(rhs))?;
                rset!(dst, FrameValue::Double(a % b));
                pc += 1;
            }
            RegOp::Dneg { dst, src } => {
                let a = expect_double(rget!(src))?;
                rset!(dst, FrameValue::Double(-a));
                pc += 1;
            }
            RegOp::Dcmpl { dst, lhs, rhs } => {
                let a = expect_double(rget!(lhs))?;
                let b = expect_double(rget!(rhs))?;
                rset!(dst, FrameValue::Int(dcmp(a, b, -1)));
                pc += 1;
            }
            RegOp::Dcmpg { dst, lhs, rhs } => {
                let a = expect_double(rget!(lhs))?;
                let b = expect_double(rget!(rhs))?;
                rset!(dst, FrameValue::Int(dcmp(a, b, 1)));
                pc += 1;
            }

            // --- Conversions ---
            RegOp::I2l { dst, src } => {
                rset!(dst, FrameValue::Long(i64::from(expect_int(rget!(src))?)));
                pc += 1;
            }
            RegOp::I2f { dst, src } => {
                #[expect(clippy::cast_precision_loss)]
                let f = expect_int(rget!(src))? as f32;
                rset!(dst, FrameValue::Float(f));
                pc += 1;
            }
            RegOp::I2d { dst, src } => {
                rset!(dst, FrameValue::Double(f64::from(expect_int(rget!(src))?)));
                pc += 1;
            }
            RegOp::L2i { dst, src } => {
                #[expect(clippy::cast_possible_truncation)]
                let i = expect_long(rget!(src))? as i32;
                rset!(dst, FrameValue::Int(i));
                pc += 1;
            }
            RegOp::L2f { dst, src } => {
                #[expect(clippy::cast_precision_loss)]
                let f = expect_long(rget!(src))? as f32;
                rset!(dst, FrameValue::Float(f));
                pc += 1;
            }
            RegOp::L2d { dst, src } => {
                #[expect(clippy::cast_precision_loss)]
                let d = expect_long(rget!(src))? as f64;
                rset!(dst, FrameValue::Double(d));
                pc += 1;
            }
            RegOp::F2i { dst, src } => {
                #[expect(clippy::cast_possible_truncation)]
                let i = expect_float(rget!(src))? as i32;
                rset!(dst, FrameValue::Int(i));
                pc += 1;
            }
            RegOp::F2l { dst, src } => {
                #[expect(clippy::cast_possible_truncation)]
                let l = expect_float(rget!(src))? as i64;
                rset!(dst, FrameValue::Long(l));
                pc += 1;
            }
            RegOp::F2d { dst, src } => {
                rset!(
                    dst,
                    FrameValue::Double(f64::from(expect_float(rget!(src))?))
                );
                pc += 1;
            }
            RegOp::D2i { dst, src } => {
                #[expect(clippy::cast_possible_truncation)]
                let i = expect_double(rget!(src))? as i32;
                rset!(dst, FrameValue::Int(i));
                pc += 1;
            }
            RegOp::D2l { dst, src } => {
                #[expect(clippy::cast_possible_truncation)]
                let l = expect_double(rget!(src))? as i64;
                rset!(dst, FrameValue::Long(l));
                pc += 1;
            }
            RegOp::D2f { dst, src } => {
                #[expect(clippy::cast_possible_truncation)]
                let f = expect_double(rget!(src))? as f32;
                rset!(dst, FrameValue::Float(f));
                pc += 1;
            }
            RegOp::I2b { dst, src } => {
                let v = expect_int(rget!(src))?;
                rset!(
                    dst,
                    FrameValue::Int(i32::from(v.to_le_bytes()[0].cast_signed()))
                );
                pc += 1;
            }
            RegOp::I2c { dst, src } => {
                let v = expect_int(rget!(src))?;
                let bytes = v.to_le_bytes();
                rset!(
                    dst,
                    FrameValue::Int(i32::from(u16::from_le_bytes([bytes[0], bytes[1]])))
                );
                pc += 1;
            }
            RegOp::I2s { dst, src } => {
                let v = expect_int(rget!(src))?;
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
                let v = expect_int(rget!(reg))?.wrapping_add(i32::from(delta));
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
                let v = expect_int(rget!(src))?;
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
                let href = expect_obj(rget!(src))?;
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
                let a = expect_int(rget!(lhs))?;
                let b = expect_int(rget!(rhs))?;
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
                let a = expect_int(rget!(lhs))?;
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
                let a = expect_obj(rget!(lhs))?;
                let b = expect_obj(rget!(rhs))?;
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
                let next_v = expect_int(rget!(reg))?.wrapping_add(i32::from(delta));
                rset!(reg, FrameValue::Int(next_v));
                let bound = expect_int(rget!(rhs))?;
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
                let key = expect_int(rget!(src))?;
                let ts = cur_prog
                    .table_switches
                    .get(usize::from(table_idx))
                    .ok_or_else(|| InternalError("Invalid tableswitch index".to_owned()))?;
                let next_pc = if key >= ts.low && key <= ts.high {
                    let offset =
                        usize::try_from(i64::from(key) - i64::from(ts.low)).unwrap_or(usize::MAX);
                    ts.targets.get(offset).copied().unwrap_or(ts.default_target) as usize
                } else {
                    ts.default_target as usize
                };
                let backward = next_pc <= pc;
                pc = next_pc;
                if backward {
                    ticks_remaining = ticks_remaining.saturating_sub(1);
                    if ticks_remaining == 0 {
                        materialize_to_java_stack(thread, vm, stack, pc, 0)?;
                        return Ok(RegBatchOutcome::Exit(BatchExit::Yield));
                    }
                    if thread.has_thread_control_event()
                        || thread
                            .gc_context()
                            .is_some_and(ristretto_gc::ExecutionContext::safepoint_requested)
                    {
                        materialize_to_java_stack(thread, vm, stack, pc, 0)?;
                        return Ok(RegBatchOutcome::Exit(BatchExit::Complete(
                            ExecutionResult::Continue,
                        )));
                    }
                }
            }
            RegOp::LookupSwitch { src, table_idx } => {
                let key = expect_int(rget!(src))?;
                let ls = cur_prog
                    .lookup_switches
                    .get(usize::from(table_idx))
                    .ok_or_else(|| InternalError("Invalid lookupswitch index".to_owned()))?;
                let next_pc = ls
                    .pairs
                    .binary_search_by_key(&key, |&(k, _)| k)
                    .ok()
                    .and_then(|i| ls.pairs.get(i).map(|&(_, t)| t))
                    .unwrap_or(ls.default_target) as usize;
                let backward = next_pc <= pc;
                pc = next_pc;
                if backward {
                    ticks_remaining = ticks_remaining.saturating_sub(1);
                    if ticks_remaining == 0 {
                        materialize_to_java_stack(thread, vm, stack, pc, 0)?;
                        return Ok(RegBatchOutcome::Exit(BatchExit::Yield));
                    }
                    if thread.has_thread_control_event()
                        || thread
                            .gc_context()
                            .is_some_and(ristretto_gc::ExecutionContext::safepoint_requested)
                    {
                        materialize_to_java_stack(thread, vm, stack, pc, 0)?;
                        return Ok(RegBatchOutcome::Exit(BatchExit::Complete(
                            ExecutionResult::Continue,
                        )));
                    }
                }
            }

            // --- Flat array ops ---
            RegOp::ArrayLength { dst, arr } => {
                let href = expect_obj(rget!(arr))?;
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
                let href = expect_obj(rget!(arr))?;
                let index = expect_int(rget!(idx))?;
                if href.is_null() {
                    exit_fault!(NullPointerException(None).into());
                }
                match flat_fast::read_byte_elem(href, index) {
                    FastArrayAccess::Ok(v) => {
                        rset!(dst, FrameValue::Int(i32::from(v)));
                        pc += 1;
                    }
                    FastArrayAccess::OutOfBounds { index, length } => {
                        exit_fault!(ArrayIndexOutOfBoundsException { index, length }.into());
                    }
                    FastArrayAccess::WrongType => exit_async_cur!(),
                }
            }
            RegOp::Caload { dst, arr, idx } => {
                let href = expect_obj(rget!(arr))?;
                let index = expect_int(rget!(idx))?;
                if href.is_null() {
                    exit_fault!(NullPointerException(None).into());
                }
                match flat_fast::read_prim_elem::<u16>(href, TYPE_ID_CHAR_ARRAY, index) {
                    FastArrayAccess::Ok(v) => {
                        rset!(dst, FrameValue::Int(i32::from(v)));
                        pc += 1;
                    }
                    FastArrayAccess::OutOfBounds { index, length } => {
                        exit_fault!(ArrayIndexOutOfBoundsException { index, length }.into());
                    }
                    FastArrayAccess::WrongType => exit_async_cur!(),
                }
            }
            RegOp::Saload { dst, arr, idx } => {
                let href = expect_obj(rget!(arr))?;
                let index = expect_int(rget!(idx))?;
                if href.is_null() {
                    exit_fault!(NullPointerException(None).into());
                }
                match flat_fast::read_prim_elem::<i16>(href, TYPE_ID_SHORT_ARRAY, index) {
                    FastArrayAccess::Ok(v) => {
                        rset!(dst, FrameValue::Int(i32::from(v)));
                        pc += 1;
                    }
                    FastArrayAccess::OutOfBounds { index, length } => {
                        exit_fault!(ArrayIndexOutOfBoundsException { index, length }.into());
                    }
                    FastArrayAccess::WrongType => exit_async_cur!(),
                }
            }
            RegOp::Iaload { dst, arr, idx } => {
                let href = expect_obj(rget!(arr))?;
                let index = expect_int(rget!(idx))?;
                if href.is_null() {
                    exit_fault!(NullPointerException(None).into());
                }
                match flat_fast::read_prim_elem::<i32>(href, TYPE_ID_INT_ARRAY, index) {
                    FastArrayAccess::Ok(v) => {
                        rset!(dst, FrameValue::Int(v));
                        pc += 1;
                    }
                    FastArrayAccess::OutOfBounds { index, length } => {
                        exit_fault!(ArrayIndexOutOfBoundsException { index, length }.into());
                    }
                    FastArrayAccess::WrongType => exit_async_cur!(),
                }
            }
            RegOp::Laload { dst, arr, idx } => {
                let href = expect_obj(rget!(arr))?;
                let index = expect_int(rget!(idx))?;
                if href.is_null() {
                    exit_fault!(NullPointerException(None).into());
                }
                match flat_fast::read_prim_elem::<i64>(href, TYPE_ID_LONG_ARRAY, index) {
                    FastArrayAccess::Ok(v) => {
                        rset!(dst, FrameValue::Long(v));
                        pc += 1;
                    }
                    FastArrayAccess::OutOfBounds { index, length } => {
                        exit_fault!(ArrayIndexOutOfBoundsException { index, length }.into());
                    }
                    FastArrayAccess::WrongType => exit_async_cur!(),
                }
            }
            RegOp::Faload { dst, arr, idx } => {
                let href = expect_obj(rget!(arr))?;
                let index = expect_int(rget!(idx))?;
                if href.is_null() {
                    exit_fault!(NullPointerException(None).into());
                }
                match flat_fast::read_prim_elem::<f32>(href, TYPE_ID_FLOAT_ARRAY, index) {
                    FastArrayAccess::Ok(v) => {
                        rset!(dst, FrameValue::Float(v));
                        pc += 1;
                    }
                    FastArrayAccess::OutOfBounds { index, length } => {
                        exit_fault!(ArrayIndexOutOfBoundsException { index, length }.into());
                    }
                    FastArrayAccess::WrongType => exit_async_cur!(),
                }
            }
            RegOp::Daload { dst, arr, idx } => {
                let href = expect_obj(rget!(arr))?;
                let index = expect_int(rget!(idx))?;
                if href.is_null() {
                    exit_fault!(NullPointerException(None).into());
                }
                match flat_fast::read_prim_elem::<f64>(href, TYPE_ID_DOUBLE_ARRAY, index) {
                    FastArrayAccess::Ok(v) => {
                        rset!(dst, FrameValue::Double(v));
                        pc += 1;
                    }
                    FastArrayAccess::OutOfBounds { index, length } => {
                        exit_fault!(ArrayIndexOutOfBoundsException { index, length }.into());
                    }
                    FastArrayAccess::WrongType => exit_async_cur!(),
                }
            }
            RegOp::Aaload { dst, arr, idx } => {
                let href = expect_obj(rget!(arr))?;
                let index = expect_int(rget!(idx))?;
                if href.is_null() {
                    exit_fault!(NullPointerException(None).into());
                }
                match flat_fast::read_ref_elem(gc, href, index) {
                    FastArrayAccess::Ok(v) => {
                        rset!(dst, FrameValue::Object(v));
                        pc += 1;
                    }
                    FastArrayAccess::OutOfBounds { index, length } => {
                        exit_fault!(ArrayIndexOutOfBoundsException { index, length }.into());
                    }
                    FastArrayAccess::WrongType => exit_async_cur!(),
                }
            }
            RegOp::Bastore { arr, idx, val } => {
                let href = expect_obj(rget!(arr))?;
                let index = expect_int(rget!(idx))?;
                let value = expect_int(rget!(val))?;
                if href.is_null() {
                    exit_fault!(NullPointerException(None).into());
                }
                match flat_fast::write_byte_elem(href, index, value) {
                    FastArrayAccess::Ok(()) => pc += 1,
                    FastArrayAccess::OutOfBounds { index, length } => {
                        exit_fault!(ArrayIndexOutOfBoundsException { index, length }.into());
                    }
                    FastArrayAccess::WrongType => exit_async_cur!(),
                }
            }
            RegOp::Castore { arr, idx, val } => {
                let href = expect_obj(rget!(arr))?;
                let index = expect_int(rget!(idx))?;
                let bytes = expect_int(rget!(val))?.to_le_bytes();
                let value = u16::from_le_bytes([bytes[0], bytes[1]]);
                if href.is_null() {
                    exit_fault!(NullPointerException(None).into());
                }
                match flat_fast::write_prim_elem::<u16>(href, TYPE_ID_CHAR_ARRAY, index, value) {
                    FastArrayAccess::Ok(()) => pc += 1,
                    FastArrayAccess::OutOfBounds { index, length } => {
                        exit_fault!(ArrayIndexOutOfBoundsException { index, length }.into());
                    }
                    FastArrayAccess::WrongType => exit_async_cur!(),
                }
            }
            RegOp::Sastore { arr, idx, val } => {
                let href = expect_obj(rget!(arr))?;
                let index = expect_int(rget!(idx))?;
                let bytes = expect_int(rget!(val))?.to_le_bytes();
                let value = i16::from_le_bytes([bytes[0], bytes[1]]);
                if href.is_null() {
                    exit_fault!(NullPointerException(None).into());
                }
                match flat_fast::write_prim_elem::<i16>(href, TYPE_ID_SHORT_ARRAY, index, value) {
                    FastArrayAccess::Ok(()) => pc += 1,
                    FastArrayAccess::OutOfBounds { index, length } => {
                        exit_fault!(ArrayIndexOutOfBoundsException { index, length }.into());
                    }
                    FastArrayAccess::WrongType => exit_async_cur!(),
                }
            }
            RegOp::Iastore { arr, idx, val } => {
                let href = expect_obj(rget!(arr))?;
                let index = expect_int(rget!(idx))?;
                let value = expect_int(rget!(val))?;
                if href.is_null() {
                    exit_fault!(NullPointerException(None).into());
                }
                match flat_fast::write_prim_elem::<i32>(href, TYPE_ID_INT_ARRAY, index, value) {
                    FastArrayAccess::Ok(()) => pc += 1,
                    FastArrayAccess::OutOfBounds { index, length } => {
                        exit_fault!(ArrayIndexOutOfBoundsException { index, length }.into());
                    }
                    FastArrayAccess::WrongType => exit_async_cur!(),
                }
            }
            RegOp::Lastore { arr, idx, val } => {
                let href = expect_obj(rget!(arr))?;
                let index = expect_int(rget!(idx))?;
                let value = expect_long(rget!(val))?;
                if href.is_null() {
                    exit_fault!(NullPointerException(None).into());
                }
                match flat_fast::write_prim_elem::<i64>(href, TYPE_ID_LONG_ARRAY, index, value) {
                    FastArrayAccess::Ok(()) => pc += 1,
                    FastArrayAccess::OutOfBounds { index, length } => {
                        exit_fault!(ArrayIndexOutOfBoundsException { index, length }.into());
                    }
                    FastArrayAccess::WrongType => exit_async_cur!(),
                }
            }
            RegOp::Fastore { arr, idx, val } => {
                let href = expect_obj(rget!(arr))?;
                let index = expect_int(rget!(idx))?;
                let value = expect_float(rget!(val))?;
                if href.is_null() {
                    exit_fault!(NullPointerException(None).into());
                }
                match flat_fast::write_prim_elem::<f32>(href, TYPE_ID_FLOAT_ARRAY, index, value) {
                    FastArrayAccess::Ok(()) => pc += 1,
                    FastArrayAccess::OutOfBounds { index, length } => {
                        exit_fault!(ArrayIndexOutOfBoundsException { index, length }.into());
                    }
                    FastArrayAccess::WrongType => exit_async_cur!(),
                }
            }
            RegOp::Dastore { arr, idx, val } => {
                let href = expect_obj(rget!(arr))?;
                let index = expect_int(rget!(idx))?;
                let value = expect_double(rget!(val))?;
                if href.is_null() {
                    exit_fault!(NullPointerException(None).into());
                }
                match flat_fast::write_prim_elem::<f64>(href, TYPE_ID_DOUBLE_ARRAY, index, value) {
                    FastArrayAccess::Ok(()) => pc += 1,
                    FastArrayAccess::OutOfBounds { index, length } => {
                        exit_fault!(ArrayIndexOutOfBoundsException { index, length }.into());
                    }
                    FastArrayAccess::WrongType => exit_async_cur!(),
                }
            }
            RegOp::Aastore { arr, idx, val } => {
                let arr_href = expect_obj(rget!(arr))?;
                let index = expect_int(rget!(idx))?;
                let val_href = expect_obj(rget!(val))?;
                if arr_href.is_null() {
                    exit_fault!(NullPointerException(None).into());
                }
                match flat_fast::try_write_ref_elem(gc, arr_href, index, val_href) {
                    FastRefStore::Stored => pc += 1,
                    FastRefStore::OutOfBounds { index, length } => {
                        exit_fault!(ArrayIndexOutOfBoundsException { index, length }.into());
                    }
                    FastRefStore::SlowPath => exit_async_cur!(),
                }
            }

            // --- Flat fields, allocations, and type checks ---
            RegOp::GetField { dst, obj, cp } => {
                let href = expect_obj(rget!(obj))?;
                let resolved_opt = cur_cached.field_refs.get(cp).and_then(|e| e.get());
                if let Some(resolved) = resolved_opt {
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
                let href = expect_obj(rget!(obj))?;
                let value = rget!(val);
                let frame = cur_frame!();
                let resolved_opt = cur_cached.field_refs.get(cp).and_then(|e| e.get());
                if let Some(resolved) = resolved_opt {
                    if let Err(err) =
                        resolved.check_write_from(&frame.class, Some(frame.method.name()))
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
                let resolved_opt = cur_cached.field_refs.get(cp).and_then(|e| e.get());
                if let Some(resolved) = resolved_opt
                    && let Some(fv) = resolved.try_get_static_raw()
                {
                    rset!(dst, fv);
                    pc += 1;
                } else {
                    exit_async_cur!();
                }
            }
            RegOp::PutStatic { val, cp } => {
                let value = rget!(val);
                let frame = cur_frame!();
                let resolved_opt = cur_cached.field_refs.get(cp).and_then(|e| e.get());
                if let Some(resolved) = resolved_opt {
                    if let Err(err) =
                        resolved.check_write_from(&frame.class, Some(frame.method.name()))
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
                let alloc_opt = cur_cached
                    .alloc_refs
                    .get(cp)
                    .and_then(|e| e.instance.get())
                    .map(|&(tid, size, extra, _)| (tid, size, extra));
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
                let count_val = expect_int(rget!(count))?;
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
                let count_val = expect_int(rget!(count))?;
                let tid_opt = cur_cached
                    .alloc_refs
                    .get(cp)
                    .and_then(|e| e.ref_array.get())
                    .map(|&(tid, _)| tid);
                if let Some(type_id) = tid_opt {
                    if count_val < 0 {
                        exit_fault!(NegativeArraySizeException(count_val.to_string()).into());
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
                let href = expect_obj(rget!(obj))?;
                if href.is_null() {
                    pc += 1;
                } else if let Some(&check) = cur_cached
                    .alloc_refs
                    .get(cp)
                    .and_then(|e| e.type_check.get())
                {
                    let matched = match check {
                        flat_fast::CachedTypeCheck::AnyObject => true,
                        flat_fast::CachedTypeCheck::PrimitiveArray(tid)
                        | flat_fast::CachedTypeCheck::ExactClass { type_id: tid, .. } => {
                            flat_fast::header_type_id(href) == tid
                        }
                    };
                    if matched {
                        pc += 1;
                    } else {
                        exit_async_cur!();
                    }
                } else {
                    exit_async_cur!();
                }
            }
            RegOp::InstanceOf { dst, obj, cp } => {
                let href = expect_obj(rget!(obj))?;
                if href.is_null() {
                    rset!(dst, FrameValue::Int(0));
                    pc += 1;
                } else if let Some(&check) = cur_cached
                    .alloc_refs
                    .get(cp)
                    .and_then(|e| e.type_check.get())
                {
                    let result = match check {
                        flat_fast::CachedTypeCheck::AnyObject => Some(1),
                        flat_fast::CachedTypeCheck::PrimitiveArray(tid) => {
                            Some(i32::from(flat_fast::header_type_id(href) == tid))
                        }
                        flat_fast::CachedTypeCheck::ExactClass {
                            type_id: tid,
                            is_final_non_array,
                        } => {
                            if flat_fast::header_type_id(href) == tid {
                                Some(1)
                            } else if is_final_non_array {
                                Some(0)
                            } else {
                                None
                            }
                        }
                    };
                    if let Some(flag) = result {
                        rset!(dst, FrameValue::Int(flag));
                        pc += 1;
                    } else {
                        exit_async_cur!();
                    }
                } else {
                    exit_async_cur!();
                }
            }

            // --- Synchronous Register-Window Calls & Borrowed Fast Intrinsics ---
            RegOp::Invoke { kind, cp, site } => {
                let site_usize = usize::from(site);
                let site_info = cur_prog
                    .call_sites
                    .get(site_usize)
                    .ok_or_else(|| InternalError("Invalid Register-VM call site".to_owned()))?;
                let arg_start = site_info.arg_start as usize;
                let arg_len = usize::from(site_info.arg_len);
                let arg_regs = cur_prog
                    .call_arg_regs
                    .get(arg_start..arg_start + arg_len)
                    .ok_or_else(|| InternalError("Invalid call argument slice".to_owned()))?;

                // Check monomorphic per-site inline cache first (zero DashMap lookups on hit!).
                let ic_cell = cur_cached.call_ics.get(site_usize);
                let (recv_cls_ptr, recv_cls_opt) = match kind {
                    InvokeOpKind::Static => (0usize, None),
                    InvokeOpKind::Special => {
                        let recv_reg = *arg_regs.first().ok_or_else(|| {
                            InternalError("Missing receiver for invokespecial".to_owned())
                        })?;
                        let recv_href = expect_obj(rget!(recv_reg))?;
                        if recv_href.is_null() {
                            if ic_cell.and_then(std::sync::OnceLock::get).is_some() {
                                exit_fault!(NullPointerException(None).into());
                            }
                            exit_async_cur!();
                        }
                        (0usize, None)
                    }
                    InvokeOpKind::Virtual | InvokeOpKind::Interface => {
                        let recv_reg = *arg_regs.first().ok_or_else(|| {
                            InternalError(
                                "Missing receiver for virtual/interface invoke".to_owned(),
                            )
                        })?;
                        let recv_href = expect_obj(rget!(recv_reg))?;
                        if recv_href.is_null() {
                            if ic_cell.and_then(std::sync::OnceLock::get).is_some() {
                                exit_fault!(NullPointerException(None).into());
                            }
                            exit_async_cur!();
                        }
                        if !is_interpreted
                            && let Some(cs_prof) = cur_prog
                                .profile
                                .call_sites
                                .get(usize::from(site_info.profile_idx))
                        {
                            cs_prof.record_receiver(flat_fast::header_type_id(recv_href));
                        }
                        let Some(recv_cls) = flat_fast::header_class_ref(gc, recv_href) else {
                            exit_async_cur!();
                        };
                        (std::ptr::from_ref(recv_cls) as usize, Some(recv_cls))
                    }
                };

                let (target_class, target_method, intrinsic, prelowered_callee) =
                    if let Some(ic) = ic_cell.and_then(std::sync::OnceLock::get)
                        && ic.receiver_class_ptr == recv_cls_ptr
                    {
                        (
                            ic.target_class.clone(),
                            ic.target_method.clone(),
                            ic.intrinsic,
                            ic.callee.clone(),
                        )
                    } else {
                        let invoke_kind = match kind {
                            InvokeOpKind::Static => InvokeKind::Static,
                            InvokeOpKind::Special => InvokeKind::Special,
                            InvokeOpKind::Virtual => InvokeKind::Virtual,
                            InvokeOpKind::Interface => InvokeKind::Interface,
                        };
                        let resolved_opt = cur_cached
                            .method_refs
                            .get(cp)
                            .and_then(|e| e.get(invoke_kind))
                            .cloned();
                        let Some(resolved) = resolved_opt else {
                            exit_async_cur!();
                        };
                        if resolved.is_polymorphic {
                            exit_async_cur!();
                        }
                        let target_opt: Option<(Arc<Class>, Arc<Method>, Option<BoundIntrinsic>)> =
                            match kind {
                                InvokeOpKind::Static => {
                                    matches!(resolved.declaring_class.is_initialized(), Ok(true))
                                        .then(|| {
                                            (
                                                resolved.declaring_class.clone(),
                                                resolved.method.clone(),
                                                resolved.intrinsic,
                                            )
                                        })
                                }
                                InvokeOpKind::Special => resolved
                                    .special_target_fast()
                                    .map(|t| (t.class.clone(), t.method.clone(), t.intrinsic)),
                                InvokeOpKind::Virtual | InvokeOpKind::Interface => recv_cls_opt
                                    .and_then(|recv_cls| resolved.dispatch.get_by_ref(recv_cls))
                                    .map(|t| (t.class.clone(), t.method.clone(), t.intrinsic)),
                            };
                        let Some((tc, tm, intr)) = target_opt else {
                            exit_async_cur!();
                        };
                        let callee = if intr.is_none()
                            && !tm.is_native()
                            && !tm.is_abstract()
                            && !tm.is_scoped_memory_access()
                            && !tm.access_flags().contains(MethodAccessFlags::SYNCHRONIZED)
                        {
                            reg_cache.get_or_lower(vm, &tc, &tm)
                        } else {
                            None
                        };
                        if let Some(cell) = ic_cell {
                            let _ = cell.set(RegCallIcTarget {
                                receiver_class_ptr: recv_cls_ptr,
                                target_class: tc.clone(),
                                target_method: tm.clone(),
                                intrinsic: intr,
                                callee: callee.clone(),
                            });
                        }
                        (tc, tm, intr, callee)
                    };

                // Fast Path 1: Zero-refcount borrowed `SyncFast` / `AsyncFast` intrinsic directly
                // inside the Register-VM loop!
                if let Some(BoundIntrinsic::Builtin(
                    IntrinsicMethod::SyncFast { try_fast, .. }
                    | IntrinsicMethod::AsyncFast { try_fast, .. },
                )) = intrinsic
                    && !target_method
                        .access_flags()
                        .contains(MethodAccessFlags::SYNCHRONIZED)
                    && !target_method.is_scoped_memory_access()
                    && arg_len <= 8
                    && let Some(thread_arc) = thread.weak_self().upgrade()
                {
                    let mut arg_vals = [FrameValue::Unused; 8];
                    for (slot, &r) in arg_vals.iter_mut().zip(arg_regs.iter()) {
                        *slot = *stack
                            .reg_window
                            .regs
                            .get(cur_base + usize::from(r))
                            .unwrap_or(&FrameValue::Unused);
                    }
                    let slice = arg_vals.get(..arg_len).unwrap_or(&[]);
                    match flat_fast::try_call_fast_intrinsic_raw(gc, &thread_arc, try_fast, slice) {
                        Ok(Some(ret_fv)) => {
                            if let Some(dst) = site_info.dst
                                && let Some(slot) =
                                    stack.reg_window.regs.get_mut(cur_base + usize::from(dst))
                            {
                                *slot = ret_fv;
                            }
                            pc += 1;
                            continue;
                        }
                        Ok(None) => {}
                        Err(err) => {
                            exit_fault!(err);
                        }
                    }
                }

                // Fast Path 2: Synchronous in-loop Java-to-Java Register-VM frame push!
                if intrinsic.is_none()
                    && let Some(callee_cached) = prelowered_callee
                    && can_inline_call_in_reg_vm(
                        vm,
                        &target_class,
                        &target_method,
                        in_continuation,
                        is_interpreted,
                        &callee_cached.program,
                    )
                    && callee_cached.program.param_local_slots.len() == arg_len
                {
                    ticks_remaining = ticks_remaining.saturating_sub(1);
                    if ticks_remaining == 0 {
                        materialize_to_java_stack(thread, vm, stack, pc, 0)?;
                        return Ok(RegBatchOutcome::Exit(BatchExit::Yield));
                    }
                    if thread.has_thread_control_event()
                        || thread
                            .gc_context()
                            .is_some_and(ristretto_gc::ExecutionContext::safepoint_requested)
                    {
                        materialize_to_java_stack(thread, vm, stack, pc, 0)?;
                        return Ok(RegBatchOutcome::Exit(BatchExit::Complete(
                            ExecutionResult::Continue,
                        )));
                    }

                    let callee_slots = Frame::stack_slots_for(&target_method)?;
                    let new_used =
                        match stack.checked_used_slots(callee_slots, &target_class, &target_method)
                        {
                            Ok(u) => u,
                            Err(err) => exit_fault!(err),
                        };
                    stack.used_slots = new_used;

                    // Record exact invoke PC & consumed argument count on caller frame so
                    // exceptions / async exits / StackWalker observe exact JVMS state!
                    if let Some(caller_entry) = stack.reg_window.frames.last_mut() {
                        caller_entry.pc = pc;
                        caller_entry.pending_call_args = site_info.arg_len;
                    }
                    let callee_base = stack.reg_window.regs.len();
                    let callee_num_regs = usize::from(callee_cached.program.num_regs);
                    stack
                        .reg_window
                        .regs
                        .resize(callee_base + callee_num_regs, FrameValue::Unused);
                    for (&src_r, &dst_local) in arg_regs
                        .iter()
                        .zip(callee_cached.program.param_local_slots.iter())
                    {
                        let v = stack
                            .reg_window
                            .regs
                            .get(cur_base + usize::from(src_r))
                            .copied()
                            .unwrap_or(FrameValue::Unused);
                        if let Some(dst_slot) = stack
                            .reg_window
                            .regs
                            .get_mut(callee_base + usize::from(dst_local))
                        {
                            *dst_slot = v;
                        }
                    }

                    stack.reg_window.frames.push(RegFrameEntry {
                        class: target_class,
                        method: target_method,
                        cached: Arc::clone(&callee_cached),
                        reg_base: callee_base,
                        pc: 0,
                        pending_call_args: 0,
                        caller_ret_dst: site_info.dst,
                        has_return_type: site_info.has_return,
                        slots: callee_slots,
                    });
                    cur_cached = callee_cached;
                    cur_base = callee_base;
                    pc = 0;
                    continue;
                }

                // Cold call boundary: materialize Register-VM frames onto `JavaStack.entries` and
                // delegate to `dispatch_method`.
                let has_return_type = site_info.has_return;
                materialize_to_java_stack(thread, vm, stack, pc, 0)?;
                return Ok(RegBatchOutcome::Exit(BatchExit::Complete(
                    ExecutionResult::Call(MethodCall {
                        class: target_class,
                        method: target_method,
                        intrinsic: IntrinsicBinding::Resolved(intrinsic),
                        parameters: CallParameters::Stack(arg_len),
                        has_return_type,
                    }),
                )));
            }

            // --- Returns ---
            RegOp::ReturnVoid => {
                if stack.reg_window.frames.len() == 1 {
                    stack.reg_window.frames.clear();
                    stack.reg_window.regs.clear();
                    return Ok(RegBatchOutcome::RootReturn(None));
                }
                let popped =
                    stack.reg_window.frames.pop().ok_or_else(|| {
                        InternalError("Register VM frame stack underflow".to_owned())
                    })?;
                stack.used_slots = stack.used_slots.saturating_sub(popped.slots);
                stack.reg_window.regs.truncate(popped.reg_base);
                let caller = stack.reg_window.frames.last_mut().ok_or_else(|| {
                    InternalError("Register VM caller unexpectedly missing".to_owned())
                })?;
                caller.pending_call_args = 0;
                cur_cached = Arc::clone(&caller.cached);
                cur_base = caller.reg_base;
                pc = caller.pc + 1;
            }
            RegOp::ReturnVal { src, narrow } => {
                let mut ret_fv = rget!(src);
                if narrow != ReturnNarrow::None
                    && let FrameValue::Int(i) = ret_fv
                {
                    ret_fv = FrameValue::Int(narrow_int(i, narrow));
                }
                if stack.reg_window.frames.len() == 1 {
                    stack.reg_window.frames.clear();
                    stack.reg_window.regs.clear();
                    return Ok(RegBatchOutcome::RootReturn(Some(ret_fv)));
                }
                let popped =
                    stack.reg_window.frames.pop().ok_or_else(|| {
                        InternalError("Register VM frame stack underflow".to_owned())
                    })?;
                stack.used_slots = stack.used_slots.saturating_sub(popped.slots);
                stack.reg_window.regs.truncate(popped.reg_base);
                let caller = stack.reg_window.frames.last_mut().ok_or_else(|| {
                    InternalError("Register VM caller unexpectedly missing".to_owned())
                })?;
                caller.pending_call_args = 0;
                cur_cached = Arc::clone(&caller.cached);
                cur_base = caller.reg_base;
                pc = caller.pc + 1;
                if let Some(dst) = popped.caller_ret_dst
                    && let Some(slot) = stack.reg_window.regs.get_mut(cur_base + usize::from(dst))
                {
                    *slot = ret_fv;
                }
            }

            // --- Rare / Async Opcode Fallback ---
            RegOp::Fallback { jvm_idx } => {
                let ins = cur_frame!()
                    .method
                    .code()
                    .get(jvm_idx as usize)
                    .cloned()
                    .ok_or_else(|| {
                        InternalError(format!("Missing fallback JVM op at {jvm_idx}"))
                    })?;
                if matches!(ins, Instruction::Athrow) {
                    // `athrow` pops the throwable from the operand stack before throwing!
                    let top_reg =
                        cur_prog
                            .sync_slots_at(pc)
                            .last()
                            .copied()
                            .and_then(|s| match s {
                                SyncSlot::Reg(r) => Some(r),
                                SyncSlot::ConstI32(_) => None,
                            });
                    let exc_href = match top_reg {
                        Some(r) => expect_obj(rget!(r))?,
                        None => HeapRef::NULL,
                    };
                    materialize_to_java_stack(thread, vm, stack, pc, 1)?;
                    if exc_href.is_null() {
                        return Ok(RegBatchOutcome::Exit(BatchExit::Fault(
                            NullPointerException(None).into(),
                        )));
                    }
                    let Some(obj) =
                        ristretto_classloader::GcObject::from_heap_ref_rooted(gc, exc_href)
                    else {
                        return Ok(RegBatchOutcome::Exit(BatchExit::Fault(
                            NullPointerException(None).into(),
                        )));
                    };
                    return Ok(RegBatchOutcome::Exit(BatchExit::Fault(
                        crate::Error::Throwable(ristretto_classloader::Value::Object(Some(obj))),
                    )));
                }
                materialize_to_java_stack(thread, vm, stack, pc, 0)?;
                return Ok(RegBatchOutcome::Exit(BatchExit::Async(ins)));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::RegWindow;
    use super::super::ir::CallSiteProfile;
    use super::*;
    use ristretto_classloader::GcObject;

    #[cfg(not(target_family = "wasm"))]
    fn make_static_class(
        class_name: &str,
        descriptor: &str,
        max_stack: u16,
        max_locals: u16,
        code: Vec<Instruction>,
    ) -> Result<(Arc<Class>, Arc<Method>)> {
        use ristretto_classfile::attributes::Attribute;
        use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool};

        let mut cp = ConstantPool::default();
        let this_class = cp.add_class(class_name)?;
        let super_class = cp.add_class("java/lang/Object")?;
        let name_index = cp.add_utf8("run")?;
        let descriptor_index = cp.add_utf8(descriptor)?;
        let code_index = cp.add_utf8("Code")?;
        let class = Class::from(
            None,
            ClassFile {
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                constant_pool: cp,
                this_class,
                super_class,
                methods: vec![ristretto_classfile::Method {
                    access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                    name_index,
                    descriptor_index,
                    attributes: vec![Attribute::Code {
                        name_index: code_index,
                        max_stack,
                        max_locals,
                        code,
                        exception_table: Vec::new(),
                        attributes: Vec::new(),
                    }],
                }],
                ..Default::default()
            },
        )?;
        let method = class.try_get_method("run", descriptor)?;
        Ok((class, method))
    }

    #[cfg(not(target_family = "wasm"))]
    async fn run_reg(
        thread: &Arc<Thread>,
        class_name: &str,
        descriptor: &str,
        max_stack: u16,
        max_locals: u16,
        code: Vec<Instruction>,
        args: &[ristretto_classloader::Value],
    ) -> Result<Option<ristretto_classloader::Value>> {
        let (class, method) =
            make_static_class(class_name, descriptor, max_stack, max_locals, code)?;
        thread.execute(&class, &method, args).await
    }

    #[test]
    fn reg_vm_helpers_profiles_and_root_visiting() -> Result<()> {
        assert_eq!(frame_value_kind(FrameValue::Unused), "unused");
        assert_eq!(frame_value_kind(FrameValue::Int(1)), "int");
        assert_eq!(frame_value_kind(FrameValue::Long(2)), "long");
        assert_eq!(frame_value_kind(FrameValue::Float(3.0)), "float");
        assert_eq!(frame_value_kind(FrameValue::Double(4.0)), "double");
        assert_eq!(
            frame_value_kind(FrameValue::Object(HeapRef::NULL)),
            "reference"
        );

        assert_eq!(expect_int(FrameValue::Int(7))?, 7);
        assert!(expect_int(FrameValue::Long(7)).is_err());
        assert_eq!(expect_long(FrameValue::Long(8))?, 8);
        assert!(expect_long(FrameValue::Int(8)).is_err());
        assert_eq!(expect_float(FrameValue::Float(1.5))?, 1.5);
        assert!(expect_float(FrameValue::Int(1)).is_err());
        assert_eq!(expect_double(FrameValue::Double(2.5))?, 2.5);
        assert!(expect_double(FrameValue::Float(2.5)).is_err());
        assert_eq!(
            expect_obj(FrameValue::Object(HeapRef::NULL))?,
            HeapRef::NULL
        );
        assert!(expect_obj(FrameValue::Unused).is_err());

        assert_eq!(narrow_int(0x1_00FF, ReturnNarrow::None), 0x1_00FF);
        assert_eq!(narrow_int(3, ReturnNarrow::Boolean), 1);
        assert_eq!(narrow_int(0x1FF, ReturnNarrow::Byte), -1);
        assert_eq!(narrow_int(-1, ReturnNarrow::Char), 0xFFFF);
        assert_eq!(narrow_int(0x1_FFFF, ReturnNarrow::Short), -1);

        assert_eq!(array_type_from_code(4), Some(BaseType::Boolean));
        assert_eq!(array_type_from_code(5), Some(BaseType::Char));
        assert_eq!(array_type_from_code(6), Some(BaseType::Float));
        assert_eq!(array_type_from_code(7), Some(BaseType::Double));
        assert_eq!(array_type_from_code(8), Some(BaseType::Byte));
        assert_eq!(array_type_from_code(9), Some(BaseType::Short));
        assert_eq!(array_type_from_code(10), Some(BaseType::Int));
        assert_eq!(array_type_from_code(11), Some(BaseType::Long));
        assert_eq!(array_type_from_code(0), None);
        assert_eq!(array_type_from_code(99), None);

        assert_eq!(fcmp(1.0, 2.0, 1), -1);
        assert_eq!(fcmp(2.0, 1.0, -1), 1);
        assert_eq!(fcmp(1.0, 1.0, 1), 0);
        assert_eq!(fcmp(f32::NAN, 1.0, -1), -1);
        assert_eq!(fcmp(1.0, f32::NAN, 1), 1);

        assert_eq!(dcmp(1.0, 2.0, 1), -1);
        assert_eq!(dcmp(2.0, 1.0, -1), 1);
        assert_eq!(dcmp(1.0, 1.0, 1), 0);
        assert_eq!(dcmp(f64::NAN, 1.0, -1), -1);
        assert_eq!(dcmp(1.0, f64::NAN, 1), 1);

        // CallSiteProfile monomorphic -> bimorphic -> megamorphic overflow.
        let prof = CallSiteProfile::default();
        prof.record_receiver(0);
        prof.record_receiver(10);
        prof.record_receiver(10);
        prof.record_receiver(20);
        prof.record_receiver(20);
        prof.record_receiver(30);
        assert_eq!(prof.type_id_0.load(Ordering::Relaxed), 10);
        assert_eq!(prof.count_0.load(Ordering::Relaxed), 2);
        assert_eq!(prof.type_id_1.load(Ordering::Relaxed), 20);
        assert_eq!(prof.count_1.load(Ordering::Relaxed), 2);
        assert_eq!(prof.overflow.load(Ordering::Relaxed), 1);

        // RegWindow::visit_roots visits only non-null object slots.
        let gc = GarbageCollector::new();
        let arr = GcObject::try_new_primitive_array(&gc, &BaseType::Int, 2)?;
        let win = RegWindow {
            regs: vec![
                FrameValue::Int(1),
                FrameValue::Object(HeapRef::NULL),
                FrameValue::Object(arr.heap_ref()),
            ],
            frames: Vec::new(),
        };
        let mut visited = Vec::new();
        win.visit_roots(&mut |ptr| visited.push(ptr));
        assert_eq!(visited, vec![arr.header_ptr()]);
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[expect(
        clippy::too_many_lines,
        reason = "single VM integration test covers full Register-VM opcode matrix"
    )]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reg_vm_executes_alu_branches_arrays_fields_calls_and_exceptions() -> Result<()> {
        use crate::ConfigurationBuilder;
        use ristretto_classfile::attributes::{Attribute, LookupSwitch, TableSwitch};
        use ristretto_classfile::{
            ClassAccessFlags, ClassFile, ConstantPool, Field, FieldAccessFlags, FieldType,
        };
        use ristretto_classloader::Value;

        let vm = VM::new(ConfigurationBuilder::default().build()?).await?;
        assert!(
            vm.is_jit_enabled(),
            "multi-thread VM must have JIT enabled so Tier-0 executes in reg_vm"
        );
        // Force 100% Tier-0 Register-VM execution for every synthetic method below.
        if let Some(compiler) = vm.compiler() {
            compiler.set_bootstrapping(true);
        }
        let thread = vm.primordial_thread().await?;
        let gc = vm.garbage_collector();

        // 1. Int ALU, const-folding, iinc, INT_MIN/-1, and div/rem-by-zero exceptions.
        let int_res = run_reg(
            &thread,
            "RegIntAlu",
            "(II)I",
            4,
            4,
            vec![
                Instruction::Iload_0,
                Instruction::Iload_1,
                Instruction::Iadd,
                Instruction::Iload_1,
                Instruction::Isub,
                Instruction::Iload_1,
                Instruction::Imul,
                Instruction::Iload_1,
                Instruction::Idiv,
                Instruction::Iload_1,
                Instruction::Irem,
                Instruction::Iconst_5,
                Instruction::Ior,
                Instruction::Bipush(15),
                Instruction::Iand,
                Instruction::Iconst_3,
                Instruction::Ixor,
                Instruction::Iconst_2,
                Instruction::Ishl,
                Instruction::Iconst_1,
                Instruction::Ishr,
                Instruction::Iconst_1,
                Instruction::Iushr,
                Instruction::Ineg,
                Instruction::Iconst_4,
                Instruction::Iadd,
                Instruction::Iconst_2,
                Instruction::Isub,
                Instruction::Istore_2,
                Instruction::Iinc(2, 10),
                Instruction::Iload_2,
                Instruction::Ireturn,
            ],
            &[Value::Int(17), Value::Int(5)],
        )
        .await?;
        assert!(matches!(int_res, Some(Value::Int(_))));

        // INT_MIN / -1 and INT_MIN % -1.
        let int_min_div = run_reg(
            &thread,
            "RegIntMinDiv",
            "(II)I",
            4,
            2,
            vec![
                Instruction::Iload_0,
                Instruction::Iload_1,
                Instruction::Idiv,
                Instruction::Iload_0,
                Instruction::Iload_1,
                Instruction::Irem,
                Instruction::Iadd,
                Instruction::Ireturn,
            ],
            &[Value::Int(i32::MIN), Value::Int(-1)],
        )
        .await?;
        assert_eq!(int_min_div, Some(Value::Int(i32::MIN)));

        // Int div/rem by zero faults.
        assert!(
            run_reg(
                &thread,
                "RegIntDiv0",
                "(II)I",
                2,
                2,
                vec![
                    Instruction::Iload_0,
                    Instruction::Iload_1,
                    Instruction::Idiv,
                    Instruction::Ireturn
                ],
                &[Value::Int(10), Value::Int(0)],
            )
            .await
            .is_err()
        );
        assert!(
            run_reg(
                &thread,
                "RegIntRem0",
                "(II)I",
                2,
                2,
                vec![
                    Instruction::Iload_0,
                    Instruction::Iload_1,
                    Instruction::Irem,
                    Instruction::Ireturn
                ],
                &[Value::Int(10), Value::Int(0)],
            )
            .await
            .is_err()
        );

        // 2. Long ALU + Lcmp (<, ==, >) + LONG_MIN/-1 + div/rem by zero.
        let long_res = run_reg(
            &thread,
            "RegLongAlu",
            "(JJ)J",
            8,
            6,
            vec![
                Instruction::Lload_0,
                Instruction::Lload_2,
                Instruction::Ladd,
                Instruction::Lload_2,
                Instruction::Lsub,
                Instruction::Lload_2,
                Instruction::Lmul,
                Instruction::Lload_2,
                Instruction::Ldiv,
                Instruction::Lload_2,
                Instruction::Lrem,
                Instruction::Lconst_1,
                Instruction::Lor,
                Instruction::Lconst_1,
                Instruction::Land,
                Instruction::Lconst_1,
                Instruction::Lxor,
                Instruction::Iconst_2,
                Instruction::Lshl,
                Instruction::Iconst_1,
                Instruction::Lshr,
                Instruction::Iconst_1,
                Instruction::Lushr,
                Instruction::Lneg,
                Instruction::Lload_0,
                Instruction::Lload_2,
                Instruction::Lcmp,
                Instruction::I2l,
                Instruction::Ladd,
                Instruction::Lload_2,
                Instruction::Lload_0,
                Instruction::Lcmp,
                Instruction::I2l,
                Instruction::Ladd,
                Instruction::Lload_0,
                Instruction::Lload_0,
                Instruction::Lcmp,
                Instruction::I2l,
                Instruction::Ladd,
                Instruction::Lreturn,
            ],
            &[Value::Long(23), Value::Long(7)],
        )
        .await?;
        assert!(matches!(long_res, Some(Value::Long(_))));

        let long_min_div = run_reg(
            &thread,
            "RegLongMinDiv",
            "(JJ)J",
            6,
            4,
            vec![
                Instruction::Lload_0,
                Instruction::Lload_2,
                Instruction::Ldiv,
                Instruction::Lload_0,
                Instruction::Lload_2,
                Instruction::Lrem,
                Instruction::Ladd,
                Instruction::Lreturn,
            ],
            &[Value::Long(i64::MIN), Value::Long(-1)],
        )
        .await?;
        assert_eq!(long_min_div, Some(Value::Long(i64::MIN)));

        assert!(
            run_reg(
                &thread,
                "RegLongDiv0",
                "(JJ)J",
                4,
                4,
                vec![
                    Instruction::Lload_0,
                    Instruction::Lload_2,
                    Instruction::Ldiv,
                    Instruction::Lreturn
                ],
                &[Value::Long(10), Value::Long(0)],
            )
            .await
            .is_err()
        );
        assert!(
            run_reg(
                &thread,
                "RegLongRem0",
                "(JJ)J",
                4,
                4,
                vec![
                    Instruction::Lload_0,
                    Instruction::Lload_2,
                    Instruction::Lrem,
                    Instruction::Lreturn
                ],
                &[Value::Long(10), Value::Long(0)],
            )
            .await
            .is_err()
        );

        // 3. Float + Double ALU, Fcmpl/Fcmpg, Dcmpl/Dcmpg (including NaN), and all 15 conversions.
        let fd_res = run_reg(
            &thread,
            "RegFloatDoubleConv",
            "(FFDD)D",
            8,
            8,
            vec![
                Instruction::Fload_0,
                Instruction::Fload_1,
                Instruction::Fadd,
                Instruction::Fload_1,
                Instruction::Fsub,
                Instruction::Fload_1,
                Instruction::Fmul,
                Instruction::Fload_1,
                Instruction::Fdiv,
                Instruction::Fload_1,
                Instruction::Frem,
                Instruction::Fneg,
                Instruction::Fconst_1,
                Instruction::Fcmpl,
                Instruction::I2f,
                Instruction::Fconst_2,
                Instruction::Fcmpg,
                Instruction::I2b,
                Instruction::I2c,
                Instruction::I2s,
                Instruction::I2l,
                Instruction::L2f,
                Instruction::F2i,
                Instruction::I2d,
                Instruction::Dload_2,
                Instruction::Dadd,
                Instruction::Dload(4),
                Instruction::Dsub,
                Instruction::Dload(4),
                Instruction::Dmul,
                Instruction::Dload(4),
                Instruction::Ddiv,
                Instruction::Dload(4),
                Instruction::Drem,
                Instruction::Dneg,
                Instruction::Dconst_1,
                Instruction::Dcmpl,
                Instruction::I2l,
                Instruction::L2d,
                Instruction::Dconst_0,
                Instruction::Dcmpg,
                Instruction::I2f,
                Instruction::F2l,
                Instruction::L2i,
                Instruction::I2f,
                Instruction::F2d,
                Instruction::D2i,
                Instruction::I2d,
                Instruction::D2l,
                Instruction::L2d,
                Instruction::D2f,
                Instruction::F2d,
                Instruction::Dreturn,
            ],
            &[
                Value::Float(5.5),
                Value::Float(2.0),
                Value::Double(9.5),
                Value::Double(3.0),
            ],
        )
        .await?;
        assert!(matches!(fd_res, Some(Value::Double(_))));

        // 4. All unary, binary, const-fused, and loop-fused branches.
        let unary_ops = [
            (Instruction::Ifeq(5), 0, 1),
            (Instruction::Ifne(5), 1, 0),
            (Instruction::Iflt(5), -1, 0),
            (Instruction::Ifge(5), 0, -1),
            (Instruction::Ifgt(5), 1, 0),
            (Instruction::Ifle(5), 0, 1),
        ];
        for (idx, (op, t_val, f_val)) in unary_ops.into_iter().enumerate() {
            let cname = format!("RegUnary{idx}");
            let code = vec![
                Instruction::Iload_0,
                op,
                Instruction::Iconst_0,
                Instruction::Ireturn,
                Instruction::Iconst_1,
                Instruction::Ireturn,
            ];
            let (cls, meth) = make_static_class(&cname, "(I)I", 2, 1, code)?;
            assert_eq!(
                thread.execute(&cls, &meth, &[Value::Int(t_val)]).await?,
                Some(Value::Int(1))
            );
            assert_eq!(
                thread.execute(&cls, &meth, &[Value::Int(f_val)]).await?,
                Some(Value::Int(0))
            );
        }

        let obj_a = GcObject::try_new_primitive_array(gc, &BaseType::Int, 1)?;
        let obj_b = GcObject::try_new_primitive_array(gc, &BaseType::Int, 1)?;
        for (idx, op, expect_null) in [
            (0, Instruction::Ifnull(5), 1),
            (1, Instruction::Ifnonnull(5), 0),
        ] {
            let (cls, meth) = make_static_class(
                &format!("RegNullBr{idx}"),
                "(Ljava/lang/Object;)I",
                2,
                1,
                vec![
                    Instruction::Aload_0,
                    op,
                    Instruction::Iconst_0,
                    Instruction::Ireturn,
                    Instruction::Iconst_1,
                    Instruction::Ireturn,
                ],
            )?;
            assert_eq!(
                thread.execute(&cls, &meth, &[Value::Object(None)]).await?,
                Some(Value::Int(expect_null))
            );
            assert_eq!(
                thread
                    .execute(&cls, &meth, &[Value::Object(Some(obj_a.clone()))])
                    .await?,
                Some(Value::Int(1 - expect_null))
            );
        }

        for (idx, (op, a1, b1, a2, b2)) in [
            (Instruction::If_icmpeq(5), 5, 5, 6, 5),
            (Instruction::If_icmpne(5), 6, 5, 5, 5),
            (Instruction::If_icmplt(5), 4, 5, 5, 5),
            (Instruction::If_icmpge(5), 5, 5, 4, 5),
            (Instruction::If_icmpgt(5), 6, 5, 5, 5),
            (Instruction::If_icmple(5), 5, 5, 6, 5),
        ]
        .into_iter()
        .enumerate()
        {
            let (cls, meth) = make_static_class(
                &format!("RegBinIcmp{idx}"),
                "(II)I",
                2,
                2,
                vec![
                    Instruction::Iload_0,
                    Instruction::Iload_1,
                    op.clone(),
                    Instruction::Iconst_0,
                    Instruction::Ireturn,
                    Instruction::Iconst_1,
                    Instruction::Ireturn,
                ],
            )?;
            assert_eq!(
                thread
                    .execute(&cls, &meth, &[Value::Int(a1), Value::Int(b1)])
                    .await?,
                Some(Value::Int(1))
            );
            assert_eq!(
                thread
                    .execute(&cls, &meth, &[Value::Int(a2), Value::Int(b2)])
                    .await?,
                Some(Value::Int(0))
            );

            // Same comparison with const operand exercises IfIcmp*Const fusion.
            let (c_cls, c_meth) = make_static_class(
                &format!("RegConstIcmp{idx}"),
                "(I)I",
                2,
                1,
                vec![
                    Instruction::Iload_0,
                    Instruction::Bipush(5),
                    op,
                    Instruction::Iconst_0,
                    Instruction::Ireturn,
                    Instruction::Iconst_1,
                    Instruction::Ireturn,
                ],
            )?;
            assert_eq!(
                thread.execute(&c_cls, &c_meth, &[Value::Int(a1)]).await?,
                Some(Value::Int(1))
            );
            assert_eq!(
                thread.execute(&c_cls, &c_meth, &[Value::Int(a2)]).await?,
                Some(Value::Int(0))
            );
        }

        for (idx, op, eq_res) in [
            (0, Instruction::If_acmpeq(5), 1),
            (1, Instruction::If_acmpne(5), 0),
        ] {
            let (cls, meth) = make_static_class(
                &format!("RegAcmp{idx}"),
                "(Ljava/lang/Object;Ljava/lang/Object;)I",
                2,
                2,
                vec![
                    Instruction::Aload_0,
                    Instruction::Aload_1,
                    op,
                    Instruction::Iconst_0,
                    Instruction::Ireturn,
                    Instruction::Iconst_1,
                    Instruction::Ireturn,
                ],
            )?;
            assert_eq!(
                thread
                    .execute(
                        &cls,
                        &meth,
                        &[
                            Value::Object(Some(obj_a.clone())),
                            Value::Object(Some(obj_a.clone()))
                        ]
                    )
                    .await?,
                Some(Value::Int(eq_res))
            );
            assert_eq!(
                thread
                    .execute(
                        &cls,
                        &meth,
                        &[
                            Value::Object(Some(obj_a.clone())),
                            Value::Object(Some(obj_b.clone()))
                        ]
                    )
                    .await?,
                Some(Value::Int(1 - eq_res))
            );
        }

        // All 5 IincIfIcmp* fused loops + IincGoto.
        for (idx, (op, start, delta, limit, expected)) in [
            (Instruction::If_icmplt(-5), 0, 1, 5, 5),
            (Instruction::If_icmple(-5), 0, 1, 5, 6),
            (Instruction::If_icmpgt(-5), 5, -1, 0, 0),
            (Instruction::If_icmpge(-5), 5, -1, 0, -1),
            (Instruction::If_icmpne(-5), 0, 1, 4, 4),
        ]
        .into_iter()
        .enumerate()
        {
            let res = run_reg(
                &thread,
                &format!("RegFusedLoop{idx}"),
                "(II)I",
                2,
                2,
                vec![
                    Instruction::Iinc(0, delta),
                    Instruction::Iload_0,
                    Instruction::Iload_1,
                    op,
                    Instruction::Iload_0,
                    Instruction::Ireturn,
                ],
                &[Value::Int(start), Value::Int(limit)],
            )
            .await?;
            assert_eq!(res, Some(Value::Int(expected)));
        }

        let iinc_goto = run_reg(
            &thread,
            "RegIincGoto",
            "(I)I",
            2,
            2,
            vec![
                Instruction::Iconst_0,
                Instruction::Istore_1,
                Instruction::Iload_1,
                Instruction::Iload_0,
                Instruction::If_icmpge(9),
                Instruction::Iinc(1, 1),
                Instruction::Goto(-8),
                Instruction::Iload_1,
                Instruction::Ireturn,
            ],
            &[Value::Int(7)],
        )
        .await?;
        assert_eq!(iinc_goto, Some(Value::Int(7)));

        // 5. TableSwitch & LookupSwitch (hit + default).
        let (ts_cls, ts_m) = make_static_class(
            "RegTableSw",
            "(I)I",
            2,
            1,
            vec![
                Instruction::Iload_0,
                Instruction::Tableswitch(Box::new(TableSwitch {
                    default: 25,
                    low: 0,
                    high: 1,
                    offsets: vec![23, 25],
                })),
                Instruction::Iconst_1,
                Instruction::Ireturn,
                Instruction::Iconst_2,
                Instruction::Ireturn,
            ],
        )?;
        assert_eq!(
            thread.execute(&ts_cls, &ts_m, &[Value::Int(0)]).await?,
            Some(Value::Int(1))
        );
        assert_eq!(
            thread.execute(&ts_cls, &ts_m, &[Value::Int(9)]).await?,
            Some(Value::Int(2))
        );

        let pairs = [(10, 27), (20, 29)].into_iter().collect();
        let (ls_cls, ls_m) = make_static_class(
            "RegLookupSw",
            "(I)I",
            2,
            1,
            vec![
                Instruction::Iload_0,
                Instruction::Lookupswitch(Box::new(LookupSwitch { default: 29, pairs })),
                Instruction::Iconst_1,
                Instruction::Ireturn,
                Instruction::Iconst_2,
                Instruction::Ireturn,
            ],
        )?;
        assert_eq!(
            thread.execute(&ls_cls, &ls_m, &[Value::Int(10)]).await?,
            Some(Value::Int(1))
        );
        assert_eq!(
            thread.execute(&ls_cls, &ls_m, &[Value::Int(99)]).await?,
            Some(Value::Int(2))
        );

        // 6. All 8 primitive arrays + ANewArray + ArrayLength + load/store + negative/null/OOB errors.
        let mut arr_cp = ConstantPool::default();
        let arr_this = arr_cp.add_class("RegAllArrays")?;
        let arr_super = arr_cp.add_class("java/lang/Object")?;
        let obj_cp = arr_cp.add_class("java/lang/Object")?;
        let arr_obj_init = arr_cp.add_method_ref(obj_cp, "<init>", "()V")?;
        let int_arr_cp = arr_cp.add_class("[I")?;
        let arr_name = arr_cp.add_utf8("run")?;
        let arr_desc = arr_cp.add_utf8("()I")?;
        let arr_code_idx = arr_cp.add_utf8("Code")?;
        let arr_class = Class::from(
            None,
            ClassFile {
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                constant_pool: arr_cp,
                this_class: arr_this,
                super_class: arr_super,
                methods: vec![ristretto_classfile::Method {
                    access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                    name_index: arr_name,
                    descriptor_index: arr_desc,
                    attributes: vec![Attribute::Code {
                        name_index: arr_code_idx,
                        max_stack: 8,
                        max_locals: 4,
                        code: vec![
                            // boolean[] (4) + byte[] (8)
                            Instruction::Iconst_2,
                            Instruction::Newarray(
                                ristretto_classfile::attributes::ArrayType::Boolean,
                            ),
                            Instruction::Dup,
                            Instruction::Iconst_0,
                            Instruction::Iconst_1,
                            Instruction::Bastore,
                            Instruction::Iconst_0,
                            Instruction::Baload,
                            Instruction::Istore_0,
                            Instruction::Iconst_2,
                            Instruction::Newarray(ristretto_classfile::attributes::ArrayType::Byte),
                            Instruction::Dup,
                            Instruction::Iconst_0,
                            Instruction::Bipush(7),
                            Instruction::Bastore,
                            Instruction::Iconst_0,
                            Instruction::Baload,
                            Instruction::Iload_0,
                            Instruction::Iadd,
                            Instruction::Istore_0,
                            // char[] (5) + short[] (9) + int[] (10)
                            Instruction::Iconst_2,
                            Instruction::Newarray(ristretto_classfile::attributes::ArrayType::Char),
                            Instruction::Dup,
                            Instruction::Iconst_0,
                            Instruction::Bipush(65),
                            Instruction::Castore,
                            Instruction::Iconst_0,
                            Instruction::Caload,
                            Instruction::Iload_0,
                            Instruction::Iadd,
                            Instruction::Istore_0,
                            Instruction::Iconst_2,
                            Instruction::Newarray(
                                ristretto_classfile::attributes::ArrayType::Short,
                            ),
                            Instruction::Dup,
                            Instruction::Iconst_0,
                            Instruction::Bipush(11),
                            Instruction::Sastore,
                            Instruction::Iconst_0,
                            Instruction::Saload,
                            Instruction::Iload_0,
                            Instruction::Iadd,
                            Instruction::Istore_0,
                            Instruction::Iconst_2,
                            Instruction::Newarray(ristretto_classfile::attributes::ArrayType::Int),
                            Instruction::Checkcast(int_arr_cp),
                            Instruction::Dup,
                            Instruction::Instanceof(int_arr_cp),
                            Instruction::Pop,
                            Instruction::Dup,
                            Instruction::Instanceof(obj_cp),
                            Instruction::Pop,
                            Instruction::Dup,
                            Instruction::Checkcast(obj_cp),
                            Instruction::Pop,
                            Instruction::Dup,
                            Instruction::Iconst_0,
                            Instruction::Bipush(13),
                            Instruction::Iastore,
                            Instruction::Dup,
                            Instruction::Iconst_0,
                            Instruction::Iaload,
                            Instruction::Iload_0,
                            Instruction::Iadd,
                            Instruction::Istore_0,
                            Instruction::Arraylength,
                            Instruction::Iload_0,
                            Instruction::Iadd,
                            Instruction::Istore_0,
                            // long[] (11) + float[] (6) + double[] (7)
                            Instruction::Iconst_2,
                            Instruction::Newarray(ristretto_classfile::attributes::ArrayType::Long),
                            Instruction::Dup,
                            Instruction::Iconst_0,
                            Instruction::Lconst_1,
                            Instruction::Lastore,
                            Instruction::Iconst_0,
                            Instruction::Laload,
                            Instruction::L2i,
                            Instruction::Iload_0,
                            Instruction::Iadd,
                            Instruction::Istore_0,
                            Instruction::Iconst_2,
                            Instruction::Newarray(
                                ristretto_classfile::attributes::ArrayType::Float,
                            ),
                            Instruction::Dup,
                            Instruction::Iconst_0,
                            Instruction::Fconst_2,
                            Instruction::Fastore,
                            Instruction::Iconst_0,
                            Instruction::Faload,
                            Instruction::F2i,
                            Instruction::Iload_0,
                            Instruction::Iadd,
                            Instruction::Istore_0,
                            Instruction::Iconst_2,
                            Instruction::Newarray(
                                ristretto_classfile::attributes::ArrayType::Double,
                            ),
                            Instruction::Dup,
                            Instruction::Iconst_0,
                            Instruction::Dconst_1,
                            Instruction::Dastore,
                            Instruction::Iconst_0,
                            Instruction::Daload,
                            Instruction::D2i,
                            Instruction::Iload_0,
                            Instruction::Iadd,
                            Instruction::Istore_0,
                            // Object[] via anewarray + aastore/aaload + null checkcast/instanceof
                            Instruction::Iconst_2,
                            Instruction::Anewarray(obj_cp),
                            Instruction::Dup,
                            Instruction::Iconst_0,
                            Instruction::Aconst_null,
                            Instruction::Aastore,
                            Instruction::Dup,
                            Instruction::Iconst_1,
                            Instruction::New(obj_cp),
                            Instruction::Dup,
                            Instruction::Invokespecial(arr_obj_init),
                            Instruction::Aastore,
                            Instruction::Iconst_1,
                            Instruction::Aaload,
                            Instruction::Instanceof(obj_cp),
                            Instruction::Iload_0,
                            Instruction::Iadd,
                            Instruction::Istore_0,
                            Instruction::Aconst_null,
                            Instruction::Checkcast(obj_cp),
                            Instruction::Instanceof(obj_cp),
                            Instruction::Iload_0,
                            Instruction::Iadd,
                            Instruction::Ireturn,
                        ],
                        exception_table: Vec::new(),
                        attributes: Vec::new(),
                    }],
                }],
                ..Default::default()
            },
        )?;
        let arr_m = arr_class.try_get_method("run", "()I")?;
        // 1 + 7 + 65 + 11 + 13 + 2 + 1 + 2 + 1 + 1 + 0 = 104
        assert_eq!(
            thread.execute(&arr_class, &arr_m, &[] as &[Value]).await?,
            Some(Value::Int(104))
        );

        // Negative array size & null arraylength & OOB array access faults.
        assert!(
            run_reg(
                &thread,
                "RegNegArr",
                "()V",
                2,
                1,
                vec![
                    Instruction::Iconst_m1,
                    Instruction::Newarray(ristretto_classfile::attributes::ArrayType::Int),
                    Instruction::Pop,
                    Instruction::Return,
                ],
                &[],
            )
            .await
            .is_err()
        );
        assert!(
            run_reg(
                &thread,
                "RegNullLen",
                "()I",
                2,
                1,
                vec![
                    Instruction::Aconst_null,
                    Instruction::Arraylength,
                    Instruction::Ireturn
                ],
                &[],
            )
            .await
            .is_err()
        );
        assert!(
            run_reg(
                &thread,
                "RegOobArr",
                "()I",
                3,
                1,
                vec![
                    Instruction::Iconst_1,
                    Instruction::Newarray(ristretto_classfile::attributes::ArrayType::Int),
                    Instruction::Iconst_5,
                    Instruction::Iaload,
                    Instruction::Ireturn,
                ],
                &[],
            )
            .await
            .is_err()
        );

        // 7. Static & instance fields (all types), nested calls, ReturnNarrow, LDC, fast intrinsic,
        //    and Athrow (null & non-null) on a single registered synthetic class.
        let mut fcp = ConstantPool::default();
        let f_this = fcp.add_class("RegFieldCall")?;
        let f_super = fcp.add_class("java/lang/Object")?;
        let sys_cls = fcp.add_class("java/lang/System")?;
        let cs_cls = fcp.add_class("java/lang/CharSequence")?;
        let str_cls = fcp.add_class("java/lang/String")?;
        let obj_init = fcp.add_method_ref(f_super, "<init>", "()V")?;
        let f_init = fcp.add_method_ref(f_this, "<init>", "()V")?;
        let s_int = fcp.add_field_ref(f_this, "si", "I")?;
        let s_long = fcp.add_field_ref(f_this, "sl", "J")?;
        let s_flt = fcp.add_field_ref(f_this, "sf", "F")?;
        let s_dbl = fcp.add_field_ref(f_this, "sd", "D")?;
        let s_obj = fcp.add_field_ref(f_this, "so", "Ljava/lang/Object;")?;
        let i_int = fcp.add_field_ref(f_this, "fi", "I")?;
        let str_const = fcp.add_string("hello-reg-vm")?;
        let int_const = fcp.add_integer(100_000)?;
        let flt_const = fcp.add_float(1.5)?;
        let lng_const = fcp.add_long(1_000_000_000_000)?;
        let dbl_const = fcp.add_double(2.25)?;
        let narrow_z = fcp.add_method_ref(f_this, "retZ", "(I)Z")?;
        let narrow_b = fcp.add_method_ref(f_this, "retB", "(I)B")?;
        let narrow_c = fcp.add_method_ref(f_this, "retC", "(I)C")?;
        let narrow_s = fcp.add_method_ref(f_this, "retS", "(I)S")?;
        let void_m = fcp.add_method_ref(f_this, "retV", "()V")?;
        let id_hash = fcp.add_method_ref(sys_cls, "identityHashCode", "(Ljava/lang/Object;)I")?;
        let cs_len = fcp.add_interface_method_ref(cs_cls, "length", "()I")?;
        let str_len = fcp.add_method_ref(str_cls, "length", "()I")?;

        let code_u8 = fcp.add_utf8("Code")?;
        let make_field = |cp: &mut ConstantPool<'_>,
                          flags: FieldAccessFlags,
                          name: &str,
                          desc: &str,
                          ft: FieldType|
         -> Result<Field> {
            Ok(Field {
                access_flags: flags,
                name_index: cp.add_utf8(name)?,
                descriptor_index: cp.add_utf8(desc)?,
                field_type: ft,
                attributes: Vec::new(),
            })
        };
        let fields = vec![
            make_field(
                &mut fcp,
                FieldAccessFlags::PUBLIC | FieldAccessFlags::STATIC,
                "si",
                "I",
                FieldType::Base(BaseType::Int),
            )?,
            make_field(
                &mut fcp,
                FieldAccessFlags::PUBLIC | FieldAccessFlags::STATIC,
                "sl",
                "J",
                FieldType::Base(BaseType::Long),
            )?,
            make_field(
                &mut fcp,
                FieldAccessFlags::PUBLIC | FieldAccessFlags::STATIC,
                "sf",
                "F",
                FieldType::Base(BaseType::Float),
            )?,
            make_field(
                &mut fcp,
                FieldAccessFlags::PUBLIC | FieldAccessFlags::STATIC,
                "sd",
                "D",
                FieldType::Base(BaseType::Double),
            )?,
            make_field(
                &mut fcp,
                FieldAccessFlags::PUBLIC | FieldAccessFlags::STATIC,
                "so",
                "Ljava/lang/Object;",
                FieldType::Object("java/lang/Object".into()),
            )?,
            make_field(
                &mut fcp,
                FieldAccessFlags::PUBLIC,
                "fi",
                "I",
                FieldType::Base(BaseType::Int),
            )?,
        ];
        let make_method = |cp: &mut ConstantPool<'_>,
                           flags: MethodAccessFlags,
                           name: &str,
                           desc: &str,
                           max_stack: u16,
                           max_locals: u16,
                           code: Vec<Instruction>|
         -> Result<ristretto_classfile::Method> {
            Ok(ristretto_classfile::Method {
                access_flags: flags,
                name_index: cp.add_utf8(name)?,
                descriptor_index: cp.add_utf8(desc)?,
                attributes: vec![Attribute::Code {
                    name_index: code_u8,
                    max_stack,
                    max_locals,
                    code,
                    exception_table: Vec::new(),
                    attributes: Vec::new(),
                }],
            })
        };
        let methods = vec![
            make_method(
                &mut fcp,
                MethodAccessFlags::PUBLIC,
                "<init>",
                "()V",
                2,
                1,
                vec![
                    Instruction::Aload_0,
                    Instruction::Invokespecial(obj_init),
                    Instruction::Return,
                ],
            )?,
            make_method(
                &mut fcp,
                MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                "retZ",
                "(I)Z",
                1,
                1,
                vec![Instruction::Iload_0, Instruction::Ireturn],
            )?,
            make_method(
                &mut fcp,
                MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                "retB",
                "(I)B",
                1,
                1,
                vec![Instruction::Iload_0, Instruction::Ireturn],
            )?,
            make_method(
                &mut fcp,
                MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                "retC",
                "(I)C",
                1,
                1,
                vec![Instruction::Iload_0, Instruction::Ireturn],
            )?,
            make_method(
                &mut fcp,
                MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                "retS",
                "(I)S",
                1,
                1,
                vec![Instruction::Iload_0, Instruction::Ireturn],
            )?,
            make_method(
                &mut fcp,
                MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                "retV",
                "()V",
                1,
                0,
                vec![Instruction::Return],
            )?,
            make_method(
                &mut fcp,
                MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                "throwNull",
                "()V",
                1,
                0,
                vec![Instruction::Aconst_null, Instruction::Athrow],
            )?,
            make_method(
                &mut fcp,
                MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                "driver",
                "()I",
                8,
                4,
                vec![
                    // PutStatic / GetStatic across all 5 types + null (hits try_put_static_raw & try_get_static_raw).
                    Instruction::Ldc_w(int_const),
                    Instruction::Putstatic(s_int),
                    Instruction::Ldc2_w(lng_const),
                    Instruction::Putstatic(s_long),
                    Instruction::Ldc_w(flt_const),
                    Instruction::Putstatic(s_flt),
                    Instruction::Ldc2_w(dbl_const),
                    Instruction::Putstatic(s_dbl),
                    Instruction::Aconst_null,
                    Instruction::Putstatic(s_obj),
                    Instruction::Ldc_w(str_const),
                    Instruction::Putstatic(s_obj),
                    Instruction::Getstatic(s_int),
                    Instruction::Getstatic(s_long),
                    Instruction::L2i,
                    Instruction::Iadd,
                    Instruction::Getstatic(s_flt),
                    Instruction::F2i,
                    Instruction::Iadd,
                    Instruction::Getstatic(s_dbl),
                    Instruction::D2i,
                    Instruction::Iadd,
                    Instruction::Istore_0,
                    // Repeat PutStatic/GetStatic once class is initialized & cached in FieldRefCache.
                    Instruction::Iconst_3,
                    Instruction::Putstatic(s_int),
                    Instruction::Getstatic(s_int),
                    Instruction::Iload_0,
                    Instruction::Iadd,
                    Instruction::Istore_0,
                    // Instance alloc, <init>, PutField/GetField, monitor enter/exit fallback.
                    Instruction::New(f_this),
                    Instruction::Dup,
                    Instruction::Invokespecial(f_init),
                    Instruction::Dup,
                    Instruction::Bipush(9),
                    Instruction::Putfield(i_int),
                    Instruction::Dup,
                    Instruction::Monitorenter,
                    Instruction::Dup,
                    Instruction::Monitorexit,
                    Instruction::Getfield(i_int),
                    Instruction::Iload_0,
                    Instruction::Iadd,
                    Instruction::Istore_0,
                    // Narrowing static calls + void call.
                    Instruction::Invokestatic(void_m),
                    Instruction::Iconst_3,
                    Instruction::Invokestatic(narrow_z),
                    Instruction::Bipush(-5),
                    Instruction::Invokestatic(narrow_b),
                    Instruction::Iadd,
                    Instruction::Bipush(66),
                    Instruction::Invokestatic(narrow_c),
                    Instruction::Iadd,
                    Instruction::Bipush(12),
                    Instruction::Invokestatic(narrow_s),
                    Instruction::Iadd,
                    Instruction::Iload_0,
                    Instruction::Iadd,
                    Instruction::Istore_0,
                    // Virtual + Interface + fast borrowed intrinsic calls (twice to hit monomorphic IC!).
                    Instruction::Getstatic(s_obj),
                    Instruction::Invokestatic(id_hash),
                    Instruction::Pop,
                    Instruction::Getstatic(s_obj),
                    Instruction::Invokestatic(id_hash),
                    Instruction::Pop,
                    Instruction::Ldc_w(str_const),
                    Instruction::Invokevirtual(str_len),
                    Instruction::Ldc_w(str_const),
                    Instruction::Invokeinterface(cs_len, 1),
                    Instruction::Iadd,
                    Instruction::Iload_0,
                    Instruction::Iadd,
                    Instruction::Ireturn,
                ],
            )?,
        ];
        let f_class = Class::from(
            None,
            ClassFile {
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                constant_pool: fcp,
                this_class: f_this,
                super_class: f_super,
                fields,
                methods,
                ..Default::default()
            },
        )?;
        let object_class = thread.class("java/lang/Object").await?;
        f_class.set_parent(Some(object_class))?;
        vm.class_loader()
            .read()
            .await
            .register(Arc::clone(&f_class))
            .await?;
        let driver = f_class.try_get_method("driver", "()I")?;
        let driver_res = thread.execute(&f_class, &driver, &[] as &[Value]).await?;
        assert!(matches!(driver_res, Some(Value::Int(_))));

        // Second call exercises all populated inline caches & static/instance field caches!
        let driver_res2 = thread.execute(&f_class, &driver, &[] as &[Value]).await?;
        assert_eq!(driver_res, driver_res2);

        // Null athrow hits RegOp::Fallback Athrow null branch.
        let throw_null = f_class.try_get_method("throwNull", "()V")?;
        assert!(
            thread
                .execute(&f_class, &throw_null, &[] as &[Value])
                .await
                .is_err()
        );

        // Exercise observed_call_receivers and invalidate_all on RegVmCache.
        let _ = vm.reg_vm_cache().observed_call_receivers(&driver, 0);
        vm.reg_vm_cache().invalidate_all();
        assert_eq!(
            vm.reg_vm_cache().observed_call_receivers(&driver, 0),
            Vec::<u32>::new()
        );

        // 8. Stack manipulation forms (dup_x1/x2, dup2/x1/x2, pop2, swap), wide locals, goto_w,
        //    non-null athrow, CheckCast failure, ArrayStoreException, GetField NPE, and multianewarray.
        let (sw_cls, sw_m) = make_static_class(
            "RegStackAndWide",
            "()I",
            12,
            8,
            vec![
                Instruction::Iconst_1,
                Instruction::Iconst_2,
                Instruction::Swap,
                Instruction::Pop2,
                Instruction::Lconst_1,
                Instruction::Pop2,
                Instruction::Iconst_1,
                Instruction::Iconst_2,
                Instruction::Dup_x1,
                Instruction::Pop,
                Instruction::Pop2,
                Instruction::Iconst_1,
                Instruction::Iconst_2,
                Instruction::Iconst_3,
                Instruction::Dup_x2,
                Instruction::Pop2,
                Instruction::Pop2,
                Instruction::Lconst_1,
                Instruction::Iconst_2,
                Instruction::Dup_x2,
                Instruction::Pop,
                Instruction::Pop2,
                Instruction::Pop,
                Instruction::Iconst_1,
                Instruction::Iconst_2,
                Instruction::Dup2,
                Instruction::Pop2,
                Instruction::Pop2,
                Instruction::Lconst_1,
                Instruction::Dup2,
                Instruction::Pop2,
                Instruction::Pop2,
                Instruction::Iconst_1,
                Instruction::Iconst_2,
                Instruction::Iconst_3,
                Instruction::Dup2_x1,
                Instruction::Pop2,
                Instruction::Pop,
                Instruction::Pop2,
                Instruction::Iconst_1,
                Instruction::Lconst_1,
                Instruction::Dup2_x1,
                Instruction::Pop2,
                Instruction::Pop,
                Instruction::Pop2,
                Instruction::Iconst_1,
                Instruction::Iconst_2,
                Instruction::Iconst_3,
                Instruction::Iconst_4,
                Instruction::Dup2_x2,
                Instruction::Pop2,
                Instruction::Pop2,
                Instruction::Pop2,
                Instruction::Iconst_1,
                Instruction::Iconst_2,
                Instruction::Lconst_1,
                Instruction::Dup2_x2,
                Instruction::Pop2,
                Instruction::Pop2,
                Instruction::Pop2,
                Instruction::Lconst_1,
                Instruction::Iconst_1,
                Instruction::Iconst_2,
                Instruction::Dup2_x2,
                Instruction::Pop2,
                Instruction::Pop2,
                Instruction::Pop2,
                Instruction::Lconst_1,
                Instruction::Lconst_0,
                Instruction::Dup2_x2,
                Instruction::Pop2,
                Instruction::Pop2,
                Instruction::Pop2,
                Instruction::Iconst_5,
                Instruction::Istore_w(0),
                Instruction::Iinc_w(0, 2),
                Instruction::Lconst_1,
                Instruction::Lstore_w(1),
                Instruction::Lload_w(1),
                Instruction::Pop2,
                Instruction::Fconst_1,
                Instruction::Fstore_w(3),
                Instruction::Fload_w(3),
                Instruction::Pop,
                Instruction::Dconst_1,
                Instruction::Dstore_w(4),
                Instruction::Dload_w(4),
                Instruction::Pop2,
                Instruction::Aconst_null,
                Instruction::Astore_w(6),
                Instruction::Aload_w(6),
                Instruction::Pop,
                Instruction::Iload_w(0),
                Instruction::Goto_w(5),
                Instruction::Ireturn,
            ],
        )?;
        assert!(
            super::super::lower::lower_method(sw_cls.class_file(), &sw_m).is_some(),
            "RegStackAndWide must lower in reg_vm"
        );
        let stack_wide = thread
            .execute(&sw_cls, &sw_m, &[] as &[Value])
            .await
            .expect("RegStackAndWide execution failed");
        assert_eq!(stack_wide, Some(Value::Int(7)));

        // Non-null Athrow, CheckCast ClassCastException, Aastore ArrayStoreException,
        // GetField/PutField NPE, and Multianewarray fallback.
        let mut ecp = ConstantPool::default();
        let e_this = ecp.add_class("RegFaults")?;
        let e_super = ecp.add_class("java/lang/Object")?;
        let e_str = ecp.add_class("java/lang/String")?;
        let e_rte = ecp.add_class("java/lang/RuntimeException")?;
        let e_arr2d = ecp.add_class("[[I")?;
        let e_obj_init = ecp.add_method_ref(e_super, "<init>", "()V")?;
        let e_rte_init = ecp.add_method_ref(e_rte, "<init>", "()V")?;
        let e_field = ecp.add_field_ref(e_this, "x", "I")?;
        let e_code = ecp.add_utf8("Code")?;
        let mk_e = |cp: &mut ConstantPool<'_>,
                    name: &str,
                    desc: &str,
                    code: Vec<Instruction>|
         -> Result<ristretto_classfile::Method> {
            Ok(ristretto_classfile::Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: cp.add_utf8(name)?,
                descriptor_index: cp.add_utf8(desc)?,
                attributes: vec![Attribute::Code {
                    name_index: e_code,
                    max_stack: 6,
                    max_locals: 2,
                    code,
                    exception_table: Vec::new(),
                    attributes: Vec::new(),
                }],
            })
        };
        let e_fields = vec![Field {
            access_flags: FieldAccessFlags::PUBLIC,
            name_index: ecp.add_utf8("x")?,
            descriptor_index: ecp.add_utf8("I")?,
            field_type: FieldType::Base(BaseType::Int),
            attributes: Vec::new(),
        }];
        let e_methods = vec![
            mk_e(
                &mut ecp,
                "throwRte",
                "()V",
                vec![
                    Instruction::New(e_rte),
                    Instruction::Dup,
                    Instruction::Invokespecial(e_rte_init),
                    Instruction::Athrow,
                ],
            )?,
            mk_e(
                &mut ecp,
                "badCast",
                "()V",
                vec![
                    Instruction::New(e_super),
                    Instruction::Dup,
                    Instruction::Invokespecial(e_obj_init),
                    Instruction::Checkcast(e_str),
                    Instruction::Pop,
                    Instruction::Return,
                ],
            )?,
            mk_e(
                &mut ecp,
                "badStore",
                "()V",
                vec![
                    Instruction::Iconst_1,
                    Instruction::Anewarray(e_str),
                    Instruction::Iconst_0,
                    Instruction::New(e_super),
                    Instruction::Dup,
                    Instruction::Invokespecial(e_obj_init),
                    Instruction::Aastore,
                    Instruction::Return,
                ],
            )?,
            mk_e(
                &mut ecp,
                "nullGet",
                "()I",
                vec![
                    Instruction::Aconst_null,
                    Instruction::Getfield(e_field),
                    Instruction::Ireturn,
                ],
            )?,
            mk_e(
                &mut ecp,
                "multi",
                "()I",
                vec![
                    Instruction::Iconst_2,
                    Instruction::Iconst_3,
                    Instruction::Multianewarray(e_arr2d, 2),
                    Instruction::Arraylength,
                    Instruction::Ireturn,
                ],
            )?,
        ];
        let e_class = Class::from(
            None,
            ClassFile {
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                constant_pool: ecp,
                this_class: e_this,
                super_class: e_super,
                fields: e_fields,
                methods: e_methods,
                ..Default::default()
            },
        )?;
        e_class.set_parent(Some(thread.class("java/lang/Object").await?))?;
        vm.class_loader()
            .read()
            .await
            .register(Arc::clone(&e_class))
            .await?;
        for fname in ["throwRte", "badCast", "badStore"] {
            let m = e_class.try_get_method(fname, "()V")?;
            assert!(thread.execute(&e_class, &m, &[] as &[Value]).await.is_err());
        }
        let m_null_get = e_class.try_get_method("nullGet", "()I")?;
        assert!(
            thread
                .execute(&e_class, &m_null_get, &[] as &[Value])
                .await
                .is_err()
        );
        let m_multi = e_class.try_get_method("multi", "()I")?;
        assert!(
            super::super::lower::lower_method(e_class.class_file(), &m_multi).is_some(),
            "RegFaults::multi must lower in reg_vm"
        );
        let multi_res = thread
            .execute(&e_class, &m_multi, &[] as &[Value])
            .await
            .expect("RegFaults::multi execution failed");
        assert_eq!(multi_res, Some(Value::Int(2)));

        Ok(())
    }

    #[test]
    fn osr_headers_capture_virtual_load_loop_headers() -> Result<()> {
        use ristretto_classfile::attributes::{Attribute, Instruction, MaxLocals, MaxStack};
        use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, MethodAccessFlags};
        use ristretto_classloader::Class;

        let mut cp = ConstantPool::default();
        let this_cls = cp.add_class("OsrLoopHeader")?;
        let super_cls = cp.add_class("java/lang/Object")?;
        let code_idx = cp.add_utf8("Code")?;
        let name_idx = cp.add_utf8("loopSum")?;
        let desc_idx = cp.add_utf8("(I)I")?;
        // Standard Java loop whose header starts with a virtual local load (`iload_0`):
        //  idx 0 (bci 0): iconst_0
        //  idx 1 (bci 1): istore_1
        //  idx 2 (bci 2): iload_0      <-- empty-stack loop header! (zero RegOps emitted!)
        //  idx 3 (bci 3): ifle -> 16
        //  idx 4 (bci 6): iload_1
        //  idx 5 (bci 7): iload_0
        //  idx 6 (bci 8): iadd
        //  idx 7 (bci 9): istore_1
        //  idx 8 (bci 10): iinc 0 -1
        //  idx 9 (bci 13): goto -> 2
        //  idx 10 (bci 16): iload_1
        //  idx 11 (bci 17): ireturn
        let code = vec![
            Instruction::Iconst_0,
            Instruction::Istore_1,
            Instruction::Iload_0,
            Instruction::Ifle(13),
            Instruction::Iload_1,
            Instruction::Iload_0,
            Instruction::Iadd,
            Instruction::Istore_1,
            Instruction::Iinc(0, -1),
            Instruction::Goto(-11),
            Instruction::Iload_1,
            Instruction::Ireturn,
        ];
        let max_stack = code.max_stack(&cp)?;
        let mut method_def = ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: name_idx,
            descriptor_index: desc_idx,
            attributes: Vec::new(),
        };
        let max_locals = code.max_locals(&cp, &method_def)?;
        method_def.attributes.push(Attribute::Code {
            name_index: code_idx,
            max_stack,
            max_locals,
            code,
            exception_table: Vec::new(),
            attributes: Vec::new(),
        });
        let class = Class::from(
            None,
            ClassFile {
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                constant_pool: cp,
                this_class: this_cls,
                super_class: super_cls,
                methods: vec![method_def],
                ..Default::default()
            },
        )?;
        let method = class.try_get_method("loopSum", "(I)I")?;
        let prog = super::super::lower::lower_method(class.class_file(), &method)
            .expect("loopSum must lower to RegProgram");
        let header_pc = prog
            .entry_pc(2, 0)
            .expect("empty-stack loop header at jvm_idx=2 must have a canonical reg_pc");
        assert!(
            !prog.sync_slots_at(header_pc).is_empty(),
            "virtual iload_0 leaves a non-empty sync stack on the first lowered RegOp"
        );
        assert_eq!(
            prog.osr_header_jvm_idx(header_pc),
            Some(2),
            "osr_headers must still expose exact empty-stack jvm_idx=2 for OSR"
        );
        Ok(())
    }
}
