//! Register-resident, zero-refcount synchronous bytecode interpreter operating on compact
//! 8-byte [`FastOp`] streams with in-loop calls, returns, lock-free statics, and fast monitors.

mod cold;
mod ops;
#[cfg(test)]
mod tests;

use super::{BatchExit, ExecutionResult, Frame, FrameState, INSTRUCTION_BATCH_SIZE, MethodCall};
use crate::Error::{
    InternalError, InvalidLocalVariableIndex, InvalidOperand, InvalidProgramCounter,
    InvalidStackValue, OperandStackOverflow, OperandStackUnderflow,
};
use crate::flat_fast;
use crate::intrinsic_methods::SyncIntrinsicMethod;
use crate::local_variables::FrameValue;
use crate::method_ref_cache::InvokeKind;
use crate::thread::{ClassRefBundle, InstructionBudget, JavaStack};
use crate::{Result, Thread, VM};
use cold::{
    ColdResolveOutcome, exec_anewarray, exec_checkcast, exec_cold_op, exec_instanceof,
    exec_newarray, execute_getfield_slow, execute_putfield_slow, execute_putstatic_slow,
    fault_binary_type, fault_invalid_pc, fault_local_load, fault_npe, fault_pop_type,
    invalid_array_type_error, invalid_branch_target, invalid_operand_error, is_int, is_object,
    resolve_slow_lookupswitch, resolve_slow_tableswitch, try_resolve_cold_site_sync,
    try_sync_ldc_cached,
};
use ristretto_classfile::attributes::Instruction;
use ristretto_classloader::{
    Class, FAST_INVALID_TARGET, FastCode, FastOp, FastOpcode, Method, Value,
};
use ristretto_gc::{GarbageCollector, HeapRef};
use std::sync::{Arc, OnceLock};

/// Configuration flags invariant across an entire synchronous interpreter batch.
#[derive(Clone, Copy, Debug)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "five independent synchronous dispatch mode flags"
)]
pub(crate) struct FastDispatchConfig {
    pub(crate) allow_inline_calls: bool,
    pub(crate) allow_inline_intrinsics: bool,
    pub(crate) finalization_enabled: bool,
    /// When `true` (post-bootstrap native tiered JIT mode), execute cold JDK/loop-free frames in
    /// `FastCode` without lowering to `RegProgram`, promoting hot loops (`>= 2048` ops/frame),
    /// already-lowered/in-flight frames, and user/compiled calls to `reg_vm` / JIT dispatch.
    pub(crate) jit_cold_gate: bool,
    /// When `true` (either `jit_cold_gate` or post-bootstrap `-Xint`), promote hot frames
    /// (`>= 2048` ops/frame or already lowered in `reg_vm_cache`) into the register-based VM.
    pub(crate) promote_hot_to_reg_vm: bool,
}

/// Control-flow exit returned from [`run_fast_sync_loop`] to `Thread::run_sync_interpreter`.
#[derive(Debug)]
pub(crate) enum FastSyncLoopExit {
    /// Batch completed normally or stopped for a pending safepoint / thread-control event.
    Continue,
    /// Top frame is hot, already lowered, or in-flight for Tier-1 JIT; hand off to `reg_vm`.
    PromoteToRegVm,
    /// Root frame of `Thread::execute` completed synchronously.
    Completed(Option<Value>),
    /// Execute a synchronous intrinsic without leasing or pinning `ActiveFrame`.
    InlineSyncIntrinsic {
        func: SyncIntrinsicMethod,
        params: crate::Parameters,
        has_return_type: bool,
        class: Arc<Class>,
        method: Arc<Method>,
    },
    /// Yield to async interpreter / slow boundary.
    Boundary(BatchExit),
    /// Fatal VM error (such as `InvalidProgramCounter`) propagating directly as `Err`.
    Fatal(crate::Error),
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum InlineTargetKind {
    Static,
    Special,
    VirtualPrivate,
    ReceiverSlot(u8),
}

enum OpsExit {
    SliceDone,
    PromoteToRegVm,
    ColdOp(FastOp),
    InlineCall {
        cp_idx: u16,
        invoke_kind: InvokeKind,
        target: InlineTargetKind,
        arg_count: usize,
        has_return_type: bool,
    },
    InlineReturn(Option<FrameValue>),
    InlineSyncIntrinsic {
        func: SyncIntrinsicMethod,
        arg_count: usize,
        has_return_type: bool,
        class: Arc<Class>,
        method: Arc<Method>,
    },
    SlowCall(MethodCall),
    Async(Instruction),
    Fault(crate::Error),
    Fatal(crate::Error),
}

struct OpsOutcome {
    exit: OpsExit,
    cursor: usize,
    sp: usize,
    steps: usize,
}

/// Read-only per-frame execution context passed as a single pointer into [`execute_fast_ops`]
/// so hot loop registers (`ops`, `locals`, `stack`, `cursor`, `sp`, `steps`) stay in CPU registers.
struct FastExecCtx<'a> {
    thread: &'a Thread,
    thread_arc: Option<&'a Arc<Thread>>,
    vm: &'a VM,
    gc: &'a Arc<GarbageCollector>,
    frame: &'a Frame,
    fast_code: &'a FastCode,
    refs: &'a ClassRefBundle,
    cfg: FastDispatchConfig,
}

/// Dedicated register-resident inner bytecode dispatch loop.
///
/// Kept isolated from frame push/pop/budget accounting so `ops`, `locals_slots`, `stack_slots`,
/// `cursor`, `sp`, and `steps` remain live in CPU registers without spilling across hot opcodes.
#[expect(
    clippy::too_many_lines,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    reason = "Tight single-loop JVM bytecode dispatch with register-resident cursor/sp/steps"
)]
#[inline(never)]
fn execute_fast_ops(
    ops: &[FastOp],
    locals_slots: &mut [FrameValue],
    stack_slots: &mut [FrameValue],
    mut cursor: usize,
    mut sp: usize,
    mut steps: usize,
    ctx: &FastExecCtx<'_>,
) -> OpsOutcome {
    let exit = loop {
        if steps == 0 {
            break OpsExit::SliceDone;
        }
        let Some(&op) = ops.get(cursor) else {
            break fault_invalid_pc(ctx.frame, cursor);
        };
        steps -= 1;

        match op.op {
            FastOpcode::Nop => {
                cursor += 1;
            }
            FastOpcode::AconstNull => {
                let Some(slot) = stack_slots.get_mut(sp) else {
                    break OpsExit::Fault(OperandStackOverflow);
                };
                *slot = FrameValue::Object(HeapRef::NULL);
                sp += 1;
                cursor += 1;
            }
            FastOpcode::PushInt => {
                let Some(slot) = stack_slots.get_mut(sp) else {
                    break OpsExit::Fault(OperandStackOverflow);
                };
                *slot = FrameValue::Int(op.imm);
                sp += 1;
                cursor += 1;
            }
            FastOpcode::PushFloat => {
                let Some(slot) = stack_slots.get_mut(sp) else {
                    break OpsExit::Fault(OperandStackOverflow);
                };
                *slot = FrameValue::Float(f32::from_bits(op.imm as u32));
                sp += 1;
                cursor += 1;
            }
            FastOpcode::PushLong => {
                let Some(&bits) = ctx.fast_code.consts64.get(usize::from(op.u16_arg)) else {
                    break OpsExit::Fault(InternalError("Invalid long constant slot".to_owned()));
                };
                let Some(slot) = stack_slots.get_mut(sp) else {
                    break OpsExit::Fault(OperandStackOverflow);
                };
                *slot = FrameValue::Long(bits as i64);
                sp += 1;
                cursor += 1;
            }
            FastOpcode::PushDouble => {
                let Some(&bits) = ctx.fast_code.consts64.get(usize::from(op.u16_arg)) else {
                    break OpsExit::Fault(InternalError("Invalid double constant slot".to_owned()));
                };
                let Some(slot) = stack_slots.get_mut(sp) else {
                    break OpsExit::Fault(OperandStackOverflow);
                };
                *slot = FrameValue::Double(f64::from_bits(bits));
                sp += 1;
                cursor += 1;
            }
            FastOpcode::LdcSlow => {
                if op.aux != 0
                    && let Some(table) = ctx.refs.resolved_constants.get()
                    && !table.is_invalidated()
                    && let Some(entry) = table.get(op.u16_arg)
                    && let Some(cached) = entry.get()
                    && let Ok(ristretto_classloader::ClassHeapValue::Strong(Value::Object(Some(
                        obj,
                    )))) = cached.as_ref()
                {
                    let Some(slot) = stack_slots.get_mut(sp) else {
                        break OpsExit::Fault(OperandStackOverflow);
                    };
                    *slot = FrameValue::Object(obj.heap_ref());
                    sp += 1;
                    cursor += 1;
                } else {
                    break OpsExit::ColdOp(op);
                }
            }
            FastOpcode::Ldc2Slow
            | FastOpcode::DupX2
            | FastOpcode::Dup2
            | FastOpcode::Dup2X1
            | FastOpcode::Dup2X2
            | FastOpcode::Jsr
            | FastOpcode::Ret
            | FastOpcode::Athrow => {
                break OpsExit::ColdOp(op);
            }
            FastOpcode::Iload => {
                let idx = usize::from(op.u16_arg);
                if let Some(&FrameValue::Int(v)) = locals_slots.get(idx) {
                    let Some(slot) = stack_slots.get_mut(sp) else {
                        break OpsExit::Fault(OperandStackOverflow);
                    };
                    *slot = FrameValue::Int(v);
                    sp += 1;
                    cursor += 1;
                } else {
                    break fault_local_load(locals_slots, idx, "int", ctx.gc);
                }
            }
            FastOpcode::Lload => {
                let idx = usize::from(op.u16_arg);
                if let Some(&FrameValue::Long(v)) = locals_slots.get(idx) {
                    let Some(slot) = stack_slots.get_mut(sp) else {
                        break OpsExit::Fault(OperandStackOverflow);
                    };
                    *slot = FrameValue::Long(v);
                    sp += 1;
                    cursor += 1;
                } else {
                    break fault_local_load(locals_slots, idx, "long", ctx.gc);
                }
            }
            FastOpcode::Fload => {
                let idx = usize::from(op.u16_arg);
                if let Some(&FrameValue::Float(v)) = locals_slots.get(idx) {
                    let Some(slot) = stack_slots.get_mut(sp) else {
                        break OpsExit::Fault(OperandStackOverflow);
                    };
                    *slot = FrameValue::Float(v);
                    sp += 1;
                    cursor += 1;
                } else {
                    break fault_local_load(locals_slots, idx, "float", ctx.gc);
                }
            }
            FastOpcode::Dload => {
                let idx = usize::from(op.u16_arg);
                if let Some(&FrameValue::Double(v)) = locals_slots.get(idx) {
                    let Some(slot) = stack_slots.get_mut(sp) else {
                        break OpsExit::Fault(OperandStackOverflow);
                    };
                    *slot = FrameValue::Double(v);
                    sp += 1;
                    cursor += 1;
                } else {
                    break fault_local_load(locals_slots, idx, "double", ctx.gc);
                }
            }
            FastOpcode::Aload => {
                let idx = usize::from(op.u16_arg);
                if let Some(&FrameValue::Object(href)) = locals_slots.get(idx) {
                    let Some(slot) = stack_slots.get_mut(sp) else {
                        break OpsExit::Fault(OperandStackOverflow);
                    };
                    *slot = FrameValue::Object(href);
                    sp += 1;
                    cursor += 1;
                } else {
                    break fault_local_load(locals_slots, idx, "object", ctx.gc);
                }
            }
            FastOpcode::Istore => {
                let Some(new_sp) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(&FrameValue::Int(v)) = stack_slots.get(new_sp) else {
                    sp = new_sp;
                    break fault_pop_type(stack_slots, new_sp, "int", ctx.gc);
                };
                sp = new_sp;
                let idx = usize::from(op.u16_arg);
                let Some(local) = locals_slots.get_mut(idx) else {
                    break OpsExit::Fault(InvalidLocalVariableIndex(idx));
                };
                *local = FrameValue::Int(v);
                cursor += 1;
            }
            FastOpcode::Lstore => {
                let Some(new_sp) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(&FrameValue::Long(v)) = stack_slots.get(new_sp) else {
                    sp = new_sp;
                    break fault_pop_type(stack_slots, new_sp, "long", ctx.gc);
                };
                sp = new_sp;
                let idx = usize::from(op.u16_arg);
                let Some(local) = locals_slots.get_mut(idx) else {
                    break OpsExit::Fault(InvalidLocalVariableIndex(idx));
                };
                *local = FrameValue::Long(v);
                cursor += 1;
            }
            FastOpcode::Fstore => {
                let Some(new_sp) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(&FrameValue::Float(v)) = stack_slots.get(new_sp) else {
                    sp = new_sp;
                    break fault_pop_type(stack_slots, new_sp, "float", ctx.gc);
                };
                sp = new_sp;
                let idx = usize::from(op.u16_arg);
                let Some(local) = locals_slots.get_mut(idx) else {
                    break OpsExit::Fault(InvalidLocalVariableIndex(idx));
                };
                *local = FrameValue::Float(v);
                cursor += 1;
            }
            FastOpcode::Dstore => {
                let Some(new_sp) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(&FrameValue::Double(v)) = stack_slots.get(new_sp) else {
                    sp = new_sp;
                    break fault_pop_type(stack_slots, new_sp, "double", ctx.gc);
                };
                sp = new_sp;
                let idx = usize::from(op.u16_arg);
                let Some(local) = locals_slots.get_mut(idx) else {
                    break OpsExit::Fault(InvalidLocalVariableIndex(idx));
                };
                *local = FrameValue::Double(v);
                cursor += 1;
            }
            FastOpcode::Astore => {
                let Some(new_sp) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(val) = stack_slots.get(new_sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                sp = new_sp;
                let stored = match *val {
                    FrameValue::Object(href) => FrameValue::Object(href),
                    FrameValue::Int(addr) => FrameValue::Int(addr),
                    other => {
                        break OpsExit::Fault(InvalidStackValue {
                            expected: "reference or returnAddress".to_owned(),
                            actual: other.format_for_error(Some(ctx.gc), None),
                        });
                    }
                };
                let idx = usize::from(op.u16_arg);
                let Some(local) = locals_slots.get_mut(idx) else {
                    break OpsExit::Fault(InvalidLocalVariableIndex(idx));
                };
                *local = stored;
                cursor += 1;
            }
            FastOpcode::Iinc => {
                let idx = usize::from(op.u16_arg);
                if let Some(FrameValue::Int(v)) = locals_slots.get_mut(idx) {
                    *v = v.wrapping_add(op.imm);
                    cursor += 1;
                } else {
                    break fault_local_load(locals_slots, idx, "int", ctx.gc);
                }
            }
            FastOpcode::Iaload
            | FastOpcode::Laload
            | FastOpcode::Faload
            | FastOpcode::Daload
            | FastOpcode::Aaload
            | FastOpcode::Baload
            | FastOpcode::Caload
            | FastOpcode::Saload
            | FastOpcode::Iastore
            | FastOpcode::Lastore
            | FastOpcode::Fastore
            | FastOpcode::Dastore
            | FastOpcode::Aastore
            | FastOpcode::Bastore
            | FastOpcode::Castore
            | FastOpcode::Sastore => {
                if let Some(exit) = ops::exec_array_op(op.op, stack_slots, &mut sp, ctx) {
                    break exit;
                }
                cursor += 1;
            }
            FastOpcode::Pop => {
                let Some(new_sp) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                sp = new_sp;
                cursor += 1;
            }
            FastOpcode::Pop2 => {
                let Some(top_idx) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(v1) = stack_slots.get(top_idx) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if v1.is_category_1() {
                    let Some(new_sp) = top_idx.checked_sub(1) else {
                        sp = top_idx;
                        break OpsExit::Fault(OperandStackUnderflow);
                    };
                    sp = new_sp;
                } else {
                    sp = top_idx;
                }
                cursor += 1;
            }
            FastOpcode::Dup => {
                let Some(top_idx) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([src, dst]) = stack_slots.get_mut(top_idx..=sp) else {
                    break OpsExit::Fault(if sp >= stack_slots.len() {
                        OperandStackOverflow
                    } else {
                        OperandStackUnderflow
                    });
                };
                *dst = *src;
                sp += 1;
                cursor += 1;
            }
            FastOpcode::DupX1 => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([a, b, c]) = stack_slots.get_mut(base..=sp) else {
                    break OpsExit::Fault(if sp >= stack_slots.len() {
                        OperandStackOverflow
                    } else {
                        OperandStackUnderflow
                    });
                };
                let v2 = *a;
                let v1 = *b;
                *a = v1;
                *b = v2;
                *c = v1;
                sp += 1;
                cursor += 1;
            }
            FastOpcode::Swap => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([a, b]) = stack_slots.get_mut(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                std::mem::swap(a, b);
                cursor += 1;
            }
            FastOpcode::Iadd
            | FastOpcode::Ladd
            | FastOpcode::Fadd
            | FastOpcode::Dadd
            | FastOpcode::Isub
            | FastOpcode::Lsub
            | FastOpcode::Fsub
            | FastOpcode::Dsub
            | FastOpcode::Imul
            | FastOpcode::Lmul
            | FastOpcode::Fmul
            | FastOpcode::Dmul
            | FastOpcode::Idiv
            | FastOpcode::Ldiv
            | FastOpcode::Fdiv
            | FastOpcode::Ddiv
            | FastOpcode::Irem
            | FastOpcode::Lrem
            | FastOpcode::Frem
            | FastOpcode::Drem
            | FastOpcode::Ineg
            | FastOpcode::Lneg
            | FastOpcode::Fneg
            | FastOpcode::Dneg
            | FastOpcode::Ishl
            | FastOpcode::Lshl
            | FastOpcode::Ishr
            | FastOpcode::Lshr
            | FastOpcode::Iushr
            | FastOpcode::Lushr
            | FastOpcode::Iand
            | FastOpcode::Land
            | FastOpcode::Ior
            | FastOpcode::Lor
            | FastOpcode::Ixor
            | FastOpcode::Lxor => {
                if let Some(exit) = ops::exec_arith_op(op.op, stack_slots, &mut sp, ctx) {
                    break exit;
                }
                cursor += 1;
            }
            FastOpcode::I2l
            | FastOpcode::I2f
            | FastOpcode::I2d
            | FastOpcode::L2i
            | FastOpcode::L2f
            | FastOpcode::L2d
            | FastOpcode::F2i
            | FastOpcode::F2l
            | FastOpcode::F2d
            | FastOpcode::D2i
            | FastOpcode::D2l
            | FastOpcode::D2f
            | FastOpcode::I2b
            | FastOpcode::I2c
            | FastOpcode::I2s
            | FastOpcode::Lcmp
            | FastOpcode::Fcmpl
            | FastOpcode::Fcmpg
            | FastOpcode::Dcmpl
            | FastOpcode::Dcmpg => {
                if let Some(exit) = ops::exec_conv_cmp_op(op.op, stack_slots, &mut sp, ctx) {
                    break exit;
                }
                cursor += 1;
            }
            FastOpcode::Ifeq => {
                let Some(new_sp) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(&FrameValue::Int(v)) = stack_slots.get(new_sp) else {
                    sp = new_sp;
                    break fault_pop_type(stack_slots, new_sp, "int", ctx.gc);
                };
                sp = new_sp;
                if v == 0 {
                    let target = op.imm as u32;
                    if target == FAST_INVALID_TARGET {
                        break OpsExit::Fault(invalid_branch_target(ctx.frame, cursor));
                    }
                    cursor = target as usize;
                } else {
                    cursor += 1;
                }
            }
            FastOpcode::Ifne => {
                let Some(new_sp) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(&FrameValue::Int(v)) = stack_slots.get(new_sp) else {
                    sp = new_sp;
                    break fault_pop_type(stack_slots, new_sp, "int", ctx.gc);
                };
                sp = new_sp;
                if v != 0 {
                    let target = op.imm as u32;
                    if target == FAST_INVALID_TARGET {
                        break OpsExit::Fault(invalid_branch_target(ctx.frame, cursor));
                    }
                    cursor = target as usize;
                } else {
                    cursor += 1;
                }
            }
            FastOpcode::Iflt => {
                let Some(new_sp) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(&FrameValue::Int(v)) = stack_slots.get(new_sp) else {
                    sp = new_sp;
                    break fault_pop_type(stack_slots, new_sp, "int", ctx.gc);
                };
                sp = new_sp;
                if v < 0 {
                    let target = op.imm as u32;
                    if target == FAST_INVALID_TARGET {
                        break OpsExit::Fault(invalid_branch_target(ctx.frame, cursor));
                    }
                    cursor = target as usize;
                } else {
                    cursor += 1;
                }
            }
            FastOpcode::Ifge => {
                let Some(new_sp) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(&FrameValue::Int(v)) = stack_slots.get(new_sp) else {
                    sp = new_sp;
                    break fault_pop_type(stack_slots, new_sp, "int", ctx.gc);
                };
                sp = new_sp;
                if v >= 0 {
                    let target = op.imm as u32;
                    if target == FAST_INVALID_TARGET {
                        break OpsExit::Fault(invalid_branch_target(ctx.frame, cursor));
                    }
                    cursor = target as usize;
                } else {
                    cursor += 1;
                }
            }
            FastOpcode::Ifgt => {
                let Some(new_sp) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(&FrameValue::Int(v)) = stack_slots.get(new_sp) else {
                    sp = new_sp;
                    break fault_pop_type(stack_slots, new_sp, "int", ctx.gc);
                };
                sp = new_sp;
                if v > 0 {
                    let target = op.imm as u32;
                    if target == FAST_INVALID_TARGET {
                        break OpsExit::Fault(invalid_branch_target(ctx.frame, cursor));
                    }
                    cursor = target as usize;
                } else {
                    cursor += 1;
                }
            }
            FastOpcode::Ifle => {
                let Some(new_sp) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(&FrameValue::Int(v)) = stack_slots.get(new_sp) else {
                    sp = new_sp;
                    break fault_pop_type(stack_slots, new_sp, "int", ctx.gc);
                };
                sp = new_sp;
                if v <= 0 {
                    let target = op.imm as u32;
                    if target == FAST_INVALID_TARGET {
                        break OpsExit::Fault(invalid_branch_target(ctx.frame, cursor));
                    }
                    cursor = target as usize;
                } else {
                    cursor += 1;
                }
            }
            FastOpcode::IfIcmpeq => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&FrameValue::Int(a), &FrameValue::Int(b)) = (sa, sb) {
                    sp = base;
                    if a == b {
                        let target = op.imm as u32;
                        if target == FAST_INVALID_TARGET {
                            break OpsExit::Fault(invalid_branch_target(ctx.frame, cursor));
                        }
                        cursor = target as usize;
                    } else {
                        cursor += 1;
                    }
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "int", is_int, ctx.gc);
                }
            }
            FastOpcode::IfIcmpne => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&FrameValue::Int(a), &FrameValue::Int(b)) = (sa, sb) {
                    sp = base;
                    if a == b {
                        cursor += 1;
                    } else {
                        let target = op.imm as u32;
                        if target == FAST_INVALID_TARGET {
                            break OpsExit::Fault(invalid_branch_target(ctx.frame, cursor));
                        }
                        cursor = target as usize;
                    }
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "int", is_int, ctx.gc);
                }
            }
            FastOpcode::IfIcmplt => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&FrameValue::Int(a), &FrameValue::Int(b)) = (sa, sb) {
                    sp = base;
                    if a < b {
                        let target = op.imm as u32;
                        if target == FAST_INVALID_TARGET {
                            break OpsExit::Fault(invalid_branch_target(ctx.frame, cursor));
                        }
                        cursor = target as usize;
                    } else {
                        cursor += 1;
                    }
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "int", is_int, ctx.gc);
                }
            }
            FastOpcode::IfIcmpge => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&FrameValue::Int(a), &FrameValue::Int(b)) = (sa, sb) {
                    sp = base;
                    if a >= b {
                        let target = op.imm as u32;
                        if target == FAST_INVALID_TARGET {
                            break OpsExit::Fault(invalid_branch_target(ctx.frame, cursor));
                        }
                        cursor = target as usize;
                    } else {
                        cursor += 1;
                    }
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "int", is_int, ctx.gc);
                }
            }
            FastOpcode::IfIcmpgt => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&FrameValue::Int(a), &FrameValue::Int(b)) = (sa, sb) {
                    sp = base;
                    if a > b {
                        let target = op.imm as u32;
                        if target == FAST_INVALID_TARGET {
                            break OpsExit::Fault(invalid_branch_target(ctx.frame, cursor));
                        }
                        cursor = target as usize;
                    } else {
                        cursor += 1;
                    }
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "int", is_int, ctx.gc);
                }
            }
            FastOpcode::IfIcmple => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&FrameValue::Int(a), &FrameValue::Int(b)) = (sa, sb) {
                    sp = base;
                    if a <= b {
                        let target = op.imm as u32;
                        if target == FAST_INVALID_TARGET {
                            break OpsExit::Fault(invalid_branch_target(ctx.frame, cursor));
                        }
                        cursor = target as usize;
                    } else {
                        cursor += 1;
                    }
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "int", is_int, ctx.gc);
                }
            }
            FastOpcode::IfAcmpeq => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&FrameValue::Object(a), &FrameValue::Object(b)) = (sa, sb) {
                    sp = base;
                    if a == b {
                        let target = op.imm as u32;
                        if target == FAST_INVALID_TARGET {
                            break OpsExit::Fault(invalid_branch_target(ctx.frame, cursor));
                        }
                        cursor = target as usize;
                    } else {
                        cursor += 1;
                    }
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "object", is_object, ctx.gc);
                }
            }
            FastOpcode::IfAcmpne => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&FrameValue::Object(a), &FrameValue::Object(b)) = (sa, sb) {
                    sp = base;
                    if a == b {
                        cursor += 1;
                    } else {
                        let target = op.imm as u32;
                        if target == FAST_INVALID_TARGET {
                            break OpsExit::Fault(invalid_branch_target(ctx.frame, cursor));
                        }
                        cursor = target as usize;
                    }
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "object", is_object, ctx.gc);
                }
            }
            FastOpcode::Ifnull => {
                let Some(new_sp) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(&FrameValue::Object(href)) = stack_slots.get(new_sp) else {
                    sp = new_sp;
                    break fault_pop_type(stack_slots, new_sp, "object", ctx.gc);
                };
                sp = new_sp;
                if href.is_null() {
                    let target = op.imm as u32;
                    if target == FAST_INVALID_TARGET {
                        break OpsExit::Fault(invalid_branch_target(ctx.frame, cursor));
                    }
                    cursor = target as usize;
                } else {
                    cursor += 1;
                }
            }
            FastOpcode::Ifnonnull => {
                let Some(new_sp) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(&FrameValue::Object(href)) = stack_slots.get(new_sp) else {
                    sp = new_sp;
                    break fault_pop_type(stack_slots, new_sp, "object", ctx.gc);
                };
                sp = new_sp;
                if href.is_null() {
                    cursor += 1;
                } else {
                    let target = op.imm as u32;
                    if target == FAST_INVALID_TARGET {
                        break OpsExit::Fault(invalid_branch_target(ctx.frame, cursor));
                    }
                    cursor = target as usize;
                }
            }
            FastOpcode::Goto => {
                let target = op.imm as u32;
                if target == FAST_INVALID_TARGET {
                    break OpsExit::Fault(invalid_branch_target(ctx.frame, cursor));
                }
                cursor = target as usize;
            }
            FastOpcode::Tableswitch => {
                let Some(new_sp) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(&FrameValue::Int(key)) = stack_slots.get(new_sp) else {
                    sp = new_sp;
                    break fault_pop_type(stack_slots, new_sp, "int", ctx.gc);
                };
                sp = new_sp;
                let target =
                    if let Some(ts) = ctx.fast_code.table_switches.get(usize::from(op.u16_arg)) {
                        if key < ts.low || key > ts.high {
                            ts.default
                        } else {
                            let idx = (key.wrapping_sub(ts.low)) as u32 as usize;
                            ts.targets.get(idx).copied().unwrap_or(FAST_INVALID_TARGET)
                        }
                    } else {
                        FAST_INVALID_TARGET
                    };
                if target == FAST_INVALID_TARGET {
                    match resolve_slow_tableswitch(ctx.frame, cursor, key) {
                        Ok(next) => cursor = next,
                        Err(err) => break OpsExit::Fault(err),
                    }
                } else {
                    cursor = target as usize;
                }
            }
            FastOpcode::Lookupswitch => {
                let Some(new_sp) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(&FrameValue::Int(key)) = stack_slots.get(new_sp) else {
                    sp = new_sp;
                    break fault_pop_type(stack_slots, new_sp, "int", ctx.gc);
                };
                sp = new_sp;
                let target = if let Some(ls) =
                    ctx.fast_code.lookup_switches.get(usize::from(op.u16_arg))
                {
                    let found = if ls.sorted {
                        ls.keys.binary_search(&key).ok()
                    } else {
                        ls.keys.iter().position(|&k| k == key)
                    };
                    match found {
                        Some(idx) => ls.targets.get(idx).copied().unwrap_or(FAST_INVALID_TARGET),
                        None => ls.default,
                    }
                } else {
                    FAST_INVALID_TARGET
                };
                if target == FAST_INVALID_TARGET {
                    match resolve_slow_lookupswitch(ctx.frame, cursor, key) {
                        Ok(next) => cursor = next,
                        Err(err) => break OpsExit::Fault(err),
                    }
                } else {
                    cursor = target as usize;
                }
            }
            FastOpcode::Ireturn => {
                let Some(new_sp) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(&FrameValue::Int(v)) = stack_slots.get(new_sp) else {
                    sp = new_sp;
                    break fault_pop_type(stack_slots, new_sp, "int", ctx.gc);
                };
                sp = new_sp;
                let ret = if ctx.fast_code.is_boolean_return {
                    v & 1
                } else {
                    v
                };
                break OpsExit::InlineReturn(Some(FrameValue::Int(ret)));
            }
            FastOpcode::Lreturn => {
                let Some(new_sp) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(&FrameValue::Long(v)) = stack_slots.get(new_sp) else {
                    sp = new_sp;
                    break fault_pop_type(stack_slots, new_sp, "long", ctx.gc);
                };
                sp = new_sp;
                break OpsExit::InlineReturn(Some(FrameValue::Long(v)));
            }
            FastOpcode::Freturn => {
                let Some(new_sp) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(&FrameValue::Float(v)) = stack_slots.get(new_sp) else {
                    sp = new_sp;
                    break fault_pop_type(stack_slots, new_sp, "float", ctx.gc);
                };
                sp = new_sp;
                break OpsExit::InlineReturn(Some(FrameValue::Float(v)));
            }
            FastOpcode::Dreturn => {
                let Some(new_sp) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(&FrameValue::Double(v)) = stack_slots.get(new_sp) else {
                    sp = new_sp;
                    break fault_pop_type(stack_slots, new_sp, "double", ctx.gc);
                };
                sp = new_sp;
                break OpsExit::InlineReturn(Some(FrameValue::Double(v)));
            }
            FastOpcode::Areturn => {
                let Some(new_sp) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(&FrameValue::Object(href)) = stack_slots.get(new_sp) else {
                    sp = new_sp;
                    break fault_pop_type(stack_slots, new_sp, "object", ctx.gc);
                };
                sp = new_sp;
                break OpsExit::InlineReturn(Some(FrameValue::Object(href)));
            }
            FastOpcode::Return => {
                if ctx.frame.freeze_final_fields() {
                    // JLS §17.5 freeze fence for normal `<init>` exit so `final` instance
                    // field stores are ordered before publication of `this` on weak memory
                    // models (AArch64, RISC-V).
                    std::sync::atomic::fence(std::sync::atomic::Ordering::Release);
                }
                break OpsExit::InlineReturn(None);
            }
            FastOpcode::Getstatic => {
                if crate::jvmti::any_field_watches_active() || ctx.refs.field_refs.is_invalidated()
                {
                    break OpsExit::Async(Instruction::Getstatic(op.u16_arg));
                }
                let Some(resolved) = ctx.refs.field_refs.get(op.u16_arg).and_then(OnceLock::get)
                else {
                    break OpsExit::Async(Instruction::Getstatic(op.u16_arg));
                };
                if let Err(err) = resolved.check_kind(true) {
                    break OpsExit::Fault(err);
                }
                match resolved.declaring_class.is_initialized() {
                    Ok(true) => {}
                    Ok(false) => break OpsExit::Async(Instruction::Getstatic(op.u16_arg)),
                    Err(err) => break OpsExit::Fault(err.into()),
                }
                let Some(fv) = resolved.try_get_static_frame(true) else {
                    break OpsExit::Async(Instruction::Getstatic(op.u16_arg));
                };
                let Some(slot) = stack_slots.get_mut(sp) else {
                    break OpsExit::Fault(OperandStackOverflow);
                };
                *slot = fv;
                sp += 1;
                cursor += 1;
            }
            FastOpcode::Putstatic => {
                if crate::jvmti::any_field_watches_active() || ctx.refs.field_refs.is_invalidated()
                {
                    break OpsExit::Async(Instruction::Putstatic(op.u16_arg));
                }
                let Some(resolved) = ctx.refs.field_refs.get(op.u16_arg).and_then(OnceLock::get)
                else {
                    break OpsExit::Async(Instruction::Putstatic(op.u16_arg));
                };
                if let Err(err) = resolved.check_kind(true) {
                    break OpsExit::Fault(err);
                }
                if let Err(err) = resolved.check_write(ctx.frame) {
                    break OpsExit::Fault(err);
                }
                match resolved.declaring_class.is_initialized() {
                    Ok(true) => {}
                    Ok(false) => break OpsExit::Async(Instruction::Putstatic(op.u16_arg)),
                    Err(err) => break OpsExit::Fault(err.into()),
                }
                let Some(new_sp) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(&fv) = stack_slots.get(new_sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                sp = new_sp;
                if resolved.try_put_static_primitive(fv) {
                    cursor += 1;
                } else {
                    match execute_putstatic_slow(resolved, ctx.gc, fv) {
                        Ok(()) => cursor += 1,
                        Err(err) => break OpsExit::Fault(err),
                    }
                }
            }
            FastOpcode::Getfield => {
                if crate::jvmti::any_field_watches_active() || ctx.refs.field_refs.is_invalidated()
                {
                    break OpsExit::Async(Instruction::Getfield(op.u16_arg));
                }
                let Some(resolved) = ctx.refs.field_refs.get(op.u16_arg).and_then(OnceLock::get)
                else {
                    break OpsExit::Async(Instruction::Getfield(op.u16_arg));
                };
                if let Err(err) = resolved.check_kind(false) {
                    break OpsExit::Fault(err);
                }
                let Some(top) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(slot) = stack_slots.get_mut(top) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let &mut FrameValue::Object(href) = slot else {
                    sp = top;
                    break fault_pop_type(stack_slots, top, "object", ctx.gc);
                };
                if href.is_null() {
                    sp = top;
                    break fault_npe();
                }
                if let Some(fv) = resolved.try_get_raw(ctx.gc, href) {
                    *slot = fv;
                    cursor += 1;
                } else {
                    match execute_getfield_slow(resolved, ctx.gc, href) {
                        Ok(v) => {
                            *slot = FrameValue::from_value(&v);
                            drop(v);
                            cursor += 1;
                        }
                        Err(err) => {
                            sp = top;
                            break OpsExit::Fault(err);
                        }
                    }
                }
            }
            FastOpcode::Putfield => {
                if crate::jvmti::any_field_watches_active() || ctx.refs.field_refs.is_invalidated()
                {
                    break OpsExit::Async(Instruction::Putfield(op.u16_arg));
                }
                let Some(resolved) = ctx.refs.field_refs.get(op.u16_arg).and_then(OnceLock::get)
                else {
                    break OpsExit::Async(Instruction::Putfield(op.u16_arg));
                };
                if let Err(err) = resolved.check_kind(false) {
                    break OpsExit::Fault(err);
                }
                if let Err(err) = resolved.check_write(ctx.frame) {
                    break OpsExit::Fault(err);
                }
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([recv_slot, val_slot]) = stack_slots.get(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let &FrameValue::Object(href) = recv_slot else {
                    sp = base;
                    break OpsExit::Fault(invalid_operand_error("object", *recv_slot, ctx.gc));
                };
                let val = *val_slot;
                sp = base;
                if href.is_null() {
                    break fault_npe();
                }
                match resolved.try_put_raw(ctx.gc, href, val) {
                    Ok(true) => cursor += 1,
                    Ok(false) => match execute_putfield_slow(resolved, ctx.gc, href, val) {
                        Ok(()) => cursor += 1,
                        Err(err) => break OpsExit::Fault(err),
                    },
                    Err(err) => break OpsExit::Fault(err),
                }
            }
            FastOpcode::Invokestatic
            | FastOpcode::Invokespecial
            | FastOpcode::Invokevirtual
            | FastOpcode::Invokeinterface
            | FastOpcode::Invokedynamic => match ops::exec_invoke_op(op, stack_slots, &mut sp, ctx)
            {
                #[cfg(not(feature = "execution-profile"))]
                ops::InvokeStep::ElidedObjectInit => {
                    sp -= 1;
                    cursor += 1;
                }
                ops::InvokeStep::FastIntrinsicOk => {
                    cursor += 1;
                }
                ops::InvokeStep::Exit(exit) => break exit,
            },
            FastOpcode::New => {
                if !ctx.refs.alloc_refs.is_invalidated()
                    && let Some(entry) = ctx.refs.alloc_refs.get(op.u16_arg)
                    && let Some(&(type_id, size, extra_flags, _)) = entry.instance()
                    && extra_flags == 0
                    && let Some(href) = ctx.gc.try_alloc_flat_fast_unrooted(size, type_id, 0, 0)
                {
                    let Some(slot) = stack_slots.get_mut(sp) else {
                        break OpsExit::Fault(OperandStackOverflow);
                    };
                    *slot = FrameValue::Object(href);
                    sp += 1;
                    cursor += 1;
                } else {
                    break OpsExit::Async(Instruction::New(op.u16_arg));
                }
            }
            FastOpcode::Newarray => {
                if let Some(exit) = exec_newarray(ctx, stack_slots, &mut sp, op.aux) {
                    break exit;
                }
                cursor += 1;
            }
            FastOpcode::Anewarray => {
                if let Some(exit) = exec_anewarray(ctx, stack_slots, &mut sp, op.u16_arg) {
                    break exit;
                }
                cursor += 1;
            }
            FastOpcode::Arraylength => {
                let Some(top) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(slot) = stack_slots.get_mut(top) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let &mut FrameValue::Object(href) = slot else {
                    sp = top;
                    break fault_pop_type(stack_slots, top, "object", ctx.gc);
                };
                if href.is_null() {
                    sp = top;
                    break fault_npe();
                }
                let Some(length) = flat_fast::array_length(ctx.gc, href) else {
                    sp = top;
                    break OpsExit::Fault(invalid_array_type_error("array", href, ctx.gc));
                };
                *slot = FrameValue::Int(i32::try_from(length).unwrap_or(i32::MAX));
                cursor += 1;
            }
            FastOpcode::Checkcast => {
                if let Some(exit) = exec_checkcast(ctx, stack_slots, sp, op.u16_arg) {
                    break exit;
                }
                cursor += 1;
            }
            FastOpcode::Instanceof => {
                if let Some(exit) = exec_instanceof(ctx, stack_slots, sp, op.u16_arg) {
                    break exit;
                }
                cursor += 1;
            }
            FastOpcode::Monitorenter => {
                let Some(top) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(&FrameValue::Object(href)) = stack_slots.get(top) else {
                    sp = top;
                    break fault_pop_type(stack_slots, top, "object", ctx.gc);
                };
                if href.is_null() {
                    sp = top;
                    break fault_npe();
                }
                match ctx.thread.try_enter_monitor_raw(ctx.vm, ctx.gc, href) {
                    Ok(true) => {
                        sp = top;
                        cursor += 1;
                    }
                    Ok(false) => break OpsExit::Async(Instruction::Monitorenter),
                    Err(err) => {
                        sp = top;
                        break OpsExit::Fault(err);
                    }
                }
            }
            FastOpcode::Monitorexit => {
                let Some(top) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(&FrameValue::Object(href)) = stack_slots.get(top) else {
                    sp = top;
                    break fault_pop_type(stack_slots, top, "object", ctx.gc);
                };
                sp = top;
                if href.is_null() {
                    break fault_npe();
                }
                match ctx.thread.exit_monitor_raw(ctx.vm, ctx.gc, href) {
                    Ok(()) => cursor += 1,
                    Err(err) => break OpsExit::Fault(err),
                }
            }
            FastOpcode::Wide => {
                break OpsExit::Fault(InvalidOperand {
                    expected: "*_w instruction".to_owned(),
                    actual: "Wide".to_owned(),
                });
            }
            FastOpcode::Multianewarray => {
                break OpsExit::Async(Instruction::Multianewarray(op.u16_arg, op.aux));
            }
        }
    };

    OpsOutcome {
        exit,
        cursor,
        sp,
        steps,
    }
}

/// Execute ordinary interpreted bytecodes, inline calls, inline returns, lock-free statics,
/// fast monitors, and non-finalizable `Object.<init>()` inside a single lock acquisition.
#[expect(
    clippy::too_many_lines,
    reason = "Coordinates outer frame loop, inline call/return transitions, and batch exits"
)]
#[inline(never)]
pub(crate) fn run_fast_sync_loop(
    thread: &Thread,
    vm: &VM,
    stack: &mut JavaStack,
    budget: &mut InstructionBudget<'_>,
    base_depth: usize,
    cfg: FastDispatchConfig,
    batch_executed: &mut usize,
) -> Result<FastSyncLoopExit> {
    let gc = vm.garbage_collector();
    // Sync per-thread ClassRefTable with VM redefinition/unload epoch once per batch.
    // Summing the four monotonic epochs with `wrapping_add` avoids XOR self-cancellation
    // when an even number of caches advance in the same GC pass.
    let vm_epoch = vm
        .method_ref_cache()
        .epoch()
        .wrapping_add(vm.field_ref_cache().epoch())
        .wrapping_add(vm.alloc_ref_cache().epoch())
        .wrapping_add(vm.resolved_constants.epoch());
    stack.sync_class_refs_epoch(vm_epoch);

    let batch_limit = INSTRUCTION_BATCH_SIZE;
    let mut slice_steps = batch_limit.min(budget.remaining().saturating_sub(1));
    let mut steps = slice_steps;
    let thread_arc = thread.weak_self().upgrade();

    loop {
        // Resolve the per-thread cached constant-pool reference bundle for the top frame.
        let Some(refs_slot) = stack.ensure_top_class_refs(vm)? else {
            let executed = slice_steps - steps;
            if executed != 0 {
                budget.consume(executed);
            }
            return Ok(FastSyncLoopExit::Continue);
        };

        // Split-borrow top entry state and cached class references cleanly.
        let (top_entry, refs) = stack.top_entry_and_refs_mut(refs_slot)?;
        let frame = &top_entry.frame;
        if cfg.promote_hot_to_reg_vm {
            let method = frame.method();
            let flags = method.jit_gate_flags();
            let promote = (cfg.jit_cold_gate && frame.class().is_vector_support())
                || (flags != 0
                    && (((flags & Method::JIT_GATE_REG_VM) != 0
                        && vm.reg_vm_cache().contains_method(method))
                        || (cfg.jit_cold_gate
                            && (flags
                                & (Method::JIT_GATE_TIER1_IN_FLIGHT
                                    | Method::JIT_GATE_FAST_COMPILED))
                                != 0
                            && {
                                #[cfg(all(
                                    not(target_family = "wasm"),
                                    any(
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
                                    )
                                ))]
                                {
                                    vm.compiler().is_some_and(|compiler| {
                                        compiler.is_tier1_in_flight(method)
                                            || compiler.is_fast_compiled_entry(method)
                                    })
                                }
                                #[cfg(not(all(
                                    not(target_family = "wasm"),
                                    any(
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
                                    )
                                )))]
                                {
                                    false
                                }
                            })));
            if promote {
                let executed = slice_steps - steps;
                if executed != 0 {
                    budget.consume(executed);
                }
                return Ok(FastSyncLoopExit::PromoteToRegVm);
            }
        }
        let state = top_entry
            .state
            .as_mut()
            .ok_or_else(|| InternalError("Interpreter frame state is already in use".to_owned()))?;
        let fast_code = frame.method().fast_code();
        let ops = &fast_code.ops;

        let mut cursor = frame.instruction_index_raw();
        let mut sp = state.stack.sp();

        let ctx = FastExecCtx {
            thread,
            thread_arc: thread_arc.as_ref(),
            vm,
            gc,
            frame,
            fast_code,
            refs,
            cfg,
        };

        let ops_exit = loop {
            let FrameState {
                locals,
                stack: op_stack,
            } = state;
            let before_steps = steps;
            let outcome = execute_fast_ops(
                ops,
                locals.raw_slots_mut(),
                op_stack.raw_slots_mut(),
                cursor,
                sp,
                steps,
                &ctx,
            );
            cursor = outcome.cursor;
            sp = outcome.sp;
            steps = outcome.steps;
            if cfg.promote_hot_to_reg_vm {
                *batch_executed = batch_executed.saturating_add(before_steps - steps);
            }
            if matches!(outcome.exit, OpsExit::SliceDone) {
                if slice_steps != 0 {
                    budget.consume(slice_steps);
                    slice_steps = 0;
                }
                if cfg.promote_hot_to_reg_vm && *batch_executed >= 2048 {
                    break OpsExit::PromoteToRegVm;
                }
                if budget.remaining() > 1 && !thread.has_pending_safepoint_or_control() {
                    slice_steps = batch_limit.min(budget.remaining().saturating_sub(1));
                    steps = slice_steps;
                    continue;
                }
            }
            break outcome.exit;
        };

        // Publish exact `sp` and `cursor` back to the top frame before leaving this frame.
        state.stack.set_sp(sp);
        frame.set_instruction_index(cursor);

        match ops_exit {
            OpsExit::ColdOp(op) => {
                if op.op == FastOpcode::LdcSlow && op.aux != 0 {
                    match try_sync_ldc_cached(vm, frame, refs, state, cursor, op.u16_arg) {
                        Ok(true) => continue,
                        Ok(false) => {}
                        Err(err) => {
                            let executed = slice_steps - steps;
                            if executed != 0 {
                                budget.consume(executed);
                            }
                            return Ok(FastSyncLoopExit::Boundary(BatchExit::Fault(err)));
                        }
                    }
                }
                match exec_cold_op(frame, state, cursor, op) {
                    Ok(None) => {}
                    Ok(Some(inst)) => {
                        let executed = slice_steps - steps;
                        if executed != 0 {
                            budget.consume(executed);
                        }
                        return Ok(FastSyncLoopExit::Boundary(BatchExit::Async(inst)));
                    }
                    Err(err) => {
                        let executed = slice_steps - steps;
                        if executed != 0 {
                            budget.consume(executed);
                        }
                        return Ok(FastSyncLoopExit::Boundary(BatchExit::Fault(err)));
                    }
                }
            }
            OpsExit::PromoteToRegVm => {
                if slice_steps != 0 {
                    budget.consume(slice_steps - steps);
                }
                return Ok(FastSyncLoopExit::PromoteToRegVm);
            }
            OpsExit::SliceDone => {
                if slice_steps != 0 {
                    budget.consume(slice_steps);
                }
                if budget.remaining() <= 1 {
                    if cursor >= ops.len() {
                        let pc = frame
                            .method()
                            .instruction_offset(cursor)
                            .unwrap_or_else(|| frame.invalid_program_counter_raw());
                        return Ok(FastSyncLoopExit::Fatal(InvalidProgramCounter(pc)));
                    }
                    budget.consume(1);
                    return Ok(FastSyncLoopExit::Boundary(BatchExit::Yield));
                }
                return Ok(FastSyncLoopExit::Continue);
            }
            OpsExit::InlineCall {
                cp_idx,
                invoke_kind,
                target,
                arg_count,
                has_return_type,
            } => match stack.push_inline_call(
                thread,
                vm,
                gc,
                refs_slot,
                cp_idx,
                invoke_kind,
                target,
                arg_count,
                has_return_type,
                cfg.jit_cold_gate,
            ) {
                Ok(None) => {}
                Ok(Some(call)) => {
                    let executed = slice_steps - steps;
                    if executed != 0 {
                        budget.consume(executed);
                    }
                    return Ok(FastSyncLoopExit::Boundary(BatchExit::Complete(
                        ExecutionResult::Call(call),
                    )));
                }
                Err(err) => {
                    let executed = slice_steps - steps;
                    if executed != 0 {
                        budget.consume(executed);
                    }
                    return Ok(FastSyncLoopExit::Boundary(BatchExit::Fault(err)));
                }
            },
            OpsExit::InlineReturn(ret_val) => {
                if top_entry.has_held_monitor() {
                    let executed = slice_steps - steps;
                    if executed != 0 {
                        budget.consume(executed);
                    }
                    let rooted = ret_val.map(|fv| fv.into_value(Some(gc), None));
                    return Ok(FastSyncLoopExit::Boundary(BatchExit::Complete(
                        ExecutionResult::Return(rooted),
                    )));
                }
                match stack.complete_inline_return(gc, base_depth, ret_val) {
                    Ok(crate::thread::InlineReturnOutcome::CompletedRoot(final_val)) => {
                        let executed = slice_steps - steps;
                        if executed != 0 {
                            budget.consume(executed);
                        }
                        return Ok(FastSyncLoopExit::Completed(final_val));
                    }
                    Ok(crate::thread::InlineReturnOutcome::ResumedCaller) => {}
                    Err(err) => {
                        let executed = slice_steps - steps;
                        if executed != 0 {
                            budget.consume(executed);
                        }
                        return Ok(FastSyncLoopExit::Boundary(BatchExit::Fault(err)));
                    }
                }
            }
            OpsExit::InlineSyncIntrinsic {
                func,
                arg_count,
                has_return_type,
                class,
                method,
            } => {
                let executed = (slice_steps - steps).max(1);
                budget.consume(executed);
                let params = if arg_count == 0 {
                    crate::Parameters::default()
                } else {
                    match state.stack.drain_values(arg_count) {
                        Ok(drained) => drained.collect(),
                        Err(err) => {
                            return Ok(FastSyncLoopExit::Boundary(BatchExit::Fault(err)));
                        }
                    }
                };
                return Ok(FastSyncLoopExit::InlineSyncIntrinsic {
                    func,
                    params,
                    has_return_type,
                    class,
                    method,
                });
            }
            OpsExit::SlowCall(call) => {
                let executed = slice_steps - steps;
                if executed != 0 {
                    budget.consume(executed);
                }
                return Ok(FastSyncLoopExit::Boundary(BatchExit::Complete(
                    ExecutionResult::Call(call),
                )));
            }
            OpsExit::Async(inst) => {
                match try_resolve_cold_site_sync(vm, gc, frame, refs, state, cursor, &inst) {
                    ColdResolveOutcome::Retry => {
                        steps += 1;
                        continue;
                    }
                    ColdResolveOutcome::Completed => {
                        continue;
                    }
                    ColdResolveOutcome::Fallback => {}
                }
                let executed = slice_steps - steps;
                if executed != 0 {
                    budget.consume(executed);
                }
                return Ok(FastSyncLoopExit::Boundary(BatchExit::Async(inst)));
            }
            OpsExit::Fault(err) => {
                let executed = slice_steps - steps;
                if executed != 0 {
                    budget.consume(executed);
                }
                return Ok(FastSyncLoopExit::Boundary(BatchExit::Fault(err)));
            }
            OpsExit::Fatal(err) => {
                let executed = slice_steps - steps;
                if executed != 0 {
                    budget.consume(executed);
                }
                return Ok(FastSyncLoopExit::Fatal(err));
            }
        }
    }
}

/// Resolves the inline target `(class, method)` from `refs` without cloning any `Arc`!
#[inline]
pub(crate) fn resolve_inline_call_target(
    refs: &ClassRefBundle,
    cp_idx: u16,
    invoke_kind: InvokeKind,
    target: InlineTargetKind,
) -> Option<(&Arc<Class>, &Arc<Method>)> {
    let resolution = refs.method_refs.get(cp_idx)?.get(invoke_kind)?;
    match target {
        InlineTargetKind::Static | InlineTargetKind::VirtualPrivate => {
            Some((&resolution.declaring_class, &resolution.method))
        }
        InlineTargetKind::Special => {
            let sp = resolution.special_target_fast()?;
            Some((&sp.class, &sp.method))
        }
        InlineTargetKind::ReceiverSlot(slot) => {
            let rt = resolution.dispatch.get_slot(slot)?;
            Some((&rt.class, &rt.method))
        }
    }
}
