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
use crate::intrinsic_methods::IntrinsicMethod;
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
        if let Some(compiler) = vm.compiler() {
            if compiler.lookup_fast_compiled(method).is_some() {
                return false;
            }
            let cname = class.name();
            let is_jdk = cname.starts_with("java/")
                || cname.starts_with("javax/")
                || cname.starts_with("jdk/")
                || cname.starts_with("sun/")
                || cname.starts_with("com/sun/");
            if !is_jdk && method.name() != "<clinit>" && program.has_loop {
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
        #[cfg(not(all(
            not(target_family = "wasm"),
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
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
        let jvm_idx = prog.jvm_idx_at(frame_entry.pc);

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
            RegOp::Ldc { dst, cp, .. } => {
                let frame = cur_frame!();
                let cf_opt = frame.method.class_file();
                let resolved_table = vm.resolved_constants.for_class_file(&frame.class, cf_opt);
                if let Some(cell) = resolved_table.get(cp)
                    && let Some(Ok(slot)) = cell.get()
                    && let Some(val) = slot.to_value()
                {
                    let fv = FrameValue::from_value(&val);
                    rset!(dst, fv);
                    pc += 1;
                } else {
                    exit_async_cur!();
                }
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
                    if !is_interpreted {
                        cur_prog.profile.backedges.fetch_add(1, Ordering::Relaxed);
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
                }
            }
            RegOp::IincGoto { reg, delta, target } => {
                let v = expect_int(rget!(reg))?.wrapping_add(i32::from(delta));
                rset!(reg, FrameValue::Int(v));
                let next_pc = target as usize;
                let backward = next_pc <= pc;
                pc = next_pc;
                if backward {
                    if !is_interpreted {
                        cur_prog.profile.backedges.fetch_add(1, Ordering::Relaxed);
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
                        if !is_interpreted {
                            cur_prog.profile.backedges.fetch_add(1, Ordering::Relaxed);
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
                        if !is_interpreted {
                            cur_prog.profile.backedges.fetch_add(1, Ordering::Relaxed);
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
                        if !is_interpreted {
                            cur_prog.profile.backedges.fetch_add(1, Ordering::Relaxed);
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
                        if !is_interpreted {
                            cur_prog.profile.backedges.fetch_add(1, Ordering::Relaxed);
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
                            exit_fault!(NullPointerException(None).into());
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
                            exit_fault!(NullPointerException(None).into());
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
                        let target_opt: Option<(Arc<Class>, Arc<Method>, Option<IntrinsicMethod>)> =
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
                                InvokeOpKind::Special => {
                                    resolved.cached_special_target().map(|(rm, intr)| {
                                        (rm.declaring_class.clone(), rm.method.clone(), *intr)
                                    })
                                }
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
                if let Some(
                    IntrinsicMethod::SyncFast { try_fast, .. }
                    | IntrinsicMethod::AsyncFast { try_fast, .. },
                ) = intrinsic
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
