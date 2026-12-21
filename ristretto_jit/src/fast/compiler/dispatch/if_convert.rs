//! Compare-branch fusion (`dcmp*`/`fcmp*`/`lcmp` + `if*`) and general pure bytecode if-conversion
//! (`select` / `cmov`) for branchless lowering of simple side-effect-free diamonds.

use super::super::cfg_analysis::BytecodeCfg;
use super::super::pipeline::BytecodeAnalysis;
use super::super::{EmitCtx, PendingSafepoint};
use crate::Error::{InternalError, InvalidBlockAddress};
use crate::Result;
use crate::control_flow_graph::{InstructionControlFlow, StackType};
use crate::fast::abi::FastFieldKind;
use crate::local_variables::LocalVariables;
use crate::operand_stack::OperandStack;
use ahash::{AHashMap, AHashSet};
use cranelift::prelude::*;
use ristretto_classfile::Constant;
use ristretto_classfile::attributes::Instruction;

const MAX_ARM_INSNS: usize = 14;
const MAX_TOTAL_INSNS: usize = 22;
const MAX_MODIFIED_VARS: usize = 4;

#[derive(Clone, Copy)]
enum BranchKind {
    IntZero(IntCC, i16),
    IntCmp(IntCC, i16),
    RefCmp(IntCC, i16),
    RefNull(IntCC, i16),
}

#[derive(Clone, Copy)]
enum ZeroBranchCC {
    Eq,
    Ne,
    Lt,
    Ge,
    Gt,
    Le,
}

impl ZeroBranchCC {
    const fn int_cc(self) -> IntCC {
        match self {
            Self::Eq => IntCC::Equal,
            Self::Ne => IntCC::NotEqual,
            Self::Lt => IntCC::SignedLessThan,
            Self::Ge => IntCC::SignedGreaterThanOrEqual,
            Self::Gt => IntCC::SignedGreaterThan,
            Self::Le => IntCC::SignedLessThanOrEqual,
        }
    }

    const fn float_cc(self, nan_is_greater: bool) -> FloatCC {
        match (nan_is_greater, self) {
            (_, Self::Eq) => FloatCC::Equal,
            (_, Self::Ne) => FloatCC::NotEqual,
            (true, Self::Lt) => FloatCC::LessThan,
            (true, Self::Le) => FloatCC::LessThanOrEqual,
            (true, Self::Gt) => FloatCC::UnorderedOrGreaterThan,
            (true, Self::Ge) => FloatCC::UnorderedOrGreaterThanOrEqual,
            (false, Self::Lt) => FloatCC::UnorderedOrLessThan,
            (false, Self::Le) => FloatCC::UnorderedOrLessThanOrEqual,
            (false, Self::Gt) => FloatCC::GreaterThan,
            (false, Self::Ge) => FloatCC::GreaterThanOrEqual,
        }
    }
}

fn classify_forward_branch(ins: &Instruction) -> Option<BranchKind> {
    match *ins {
        Instruction::Ifeq(off) if off > 0 => Some(BranchKind::IntZero(IntCC::Equal, off)),
        Instruction::Ifne(off) if off > 0 => Some(BranchKind::IntZero(IntCC::NotEqual, off)),
        Instruction::Iflt(off) if off > 0 => Some(BranchKind::IntZero(IntCC::SignedLessThan, off)),
        Instruction::Ifge(off) if off > 0 => {
            Some(BranchKind::IntZero(IntCC::SignedGreaterThanOrEqual, off))
        }
        Instruction::Ifgt(off) if off > 0 => {
            Some(BranchKind::IntZero(IntCC::SignedGreaterThan, off))
        }
        Instruction::Ifle(off) if off > 0 => {
            Some(BranchKind::IntZero(IntCC::SignedLessThanOrEqual, off))
        }
        Instruction::If_icmpeq(off) if off > 0 => Some(BranchKind::IntCmp(IntCC::Equal, off)),
        Instruction::If_icmpne(off) if off > 0 => Some(BranchKind::IntCmp(IntCC::NotEqual, off)),
        Instruction::If_icmplt(off) if off > 0 => {
            Some(BranchKind::IntCmp(IntCC::SignedLessThan, off))
        }
        Instruction::If_icmpge(off) if off > 0 => {
            Some(BranchKind::IntCmp(IntCC::SignedGreaterThanOrEqual, off))
        }
        Instruction::If_icmpgt(off) if off > 0 => {
            Some(BranchKind::IntCmp(IntCC::SignedGreaterThan, off))
        }
        Instruction::If_icmple(off) if off > 0 => {
            Some(BranchKind::IntCmp(IntCC::SignedLessThanOrEqual, off))
        }
        Instruction::If_acmpeq(off) if off > 0 => Some(BranchKind::RefCmp(IntCC::Equal, off)),
        Instruction::If_acmpne(off) if off > 0 => Some(BranchKind::RefCmp(IntCC::NotEqual, off)),
        Instruction::Ifnull(off) if off > 0 => Some(BranchKind::RefNull(IntCC::Equal, off)),
        Instruction::Ifnonnull(off) if off > 0 => Some(BranchKind::RefNull(IntCC::NotEqual, off)),
        _ => None,
    }
}

fn classify_zero_branch_any(ins: &Instruction) -> Option<(ZeroBranchCC, i16)> {
    match *ins {
        Instruction::Ifeq(off) => Some((ZeroBranchCC::Eq, off)),
        Instruction::Ifne(off) => Some((ZeroBranchCC::Ne, off)),
        Instruction::Iflt(off) => Some((ZeroBranchCC::Lt, off)),
        Instruction::Ifge(off) => Some((ZeroBranchCC::Ge, off)),
        Instruction::Ifgt(off) => Some((ZeroBranchCC::Gt, off)),
        Instruction::Ifle(off) => Some((ZeroBranchCC::Le, off)),
        _ => None,
    }
}

fn goto_target_pc(ins: &Instruction, bci: usize) -> Option<usize> {
    let off = match *ins {
        Instruction::Goto(o) => i64::from(o),
        Instruction::Goto_w(o) => i64::from(o),
        _ => return None,
    };
    usize::try_from(i64::try_from(bci).ok()? + off).ok()
}

struct IfConvertPlan {
    then_range: (usize, usize),
    else_range: (usize, usize),
    merge_pc: usize,
    merge_ins_idx: usize,
}

struct ArmResult {
    locals: AHashMap<(usize, StackType), Value>,
    vfields: AHashMap<((usize, usize), u32), Value>,
    stack: Vec<(SimKind, Value)>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum SimKind {
    Int,
    Long,
    Float,
    Double,
    Ref,
}

impl SimKind {
    fn from_stack_type(st: StackType) -> Option<Self> {
        match st {
            StackType::Reference => Some(Self::Ref),
            StackType::Primitive(types::I32) => Some(Self::Int),
            StackType::Primitive(types::I64) => Some(Self::Long),
            StackType::Primitive(types::F32) => Some(Self::Float),
            StackType::Primitive(types::F64) => Some(Self::Double),
            StackType::Primitive(_) => None,
        }
    }

    fn from_clif(ty: Type, is_ref: bool) -> Option<Self> {
        if is_ref {
            Some(Self::Ref)
        } else if ty == types::I32 {
            Some(Self::Int)
        } else if ty == types::I64 {
            Some(Self::Long)
        } else if ty == types::F32 {
            Some(Self::Float)
        } else if ty == types::F64 {
            Some(Self::Double)
        } else {
            None
        }
    }

    fn from_field_kind(fk: FastFieldKind) -> Self {
        match fk {
            FastFieldKind::Boolean
            | FastFieldKind::Byte
            | FastFieldKind::Char
            | FastFieldKind::Short
            | FastFieldKind::Int => Self::Int,
            FastFieldKind::Long => Self::Long,
            FastFieldKind::Float => Self::Float,
            FastFieldKind::Double => Self::Double,
            FastFieldKind::Reference => Self::Ref,
        }
    }

    const fn stack_type(self) -> StackType {
        match self {
            Self::Int => StackType::Primitive(types::I32),
            Self::Long => StackType::Primitive(types::I64),
            Self::Float => StackType::Primitive(types::F32),
            Self::Double => StackType::Primitive(types::F64),
            Self::Ref => StackType::Reference,
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq, Hash)]
enum ModTarget {
    Local(usize, StackType),
    VField((usize, usize), u32),
}

fn load_local_kind(ins: &Instruction) -> Option<(usize, SimKind)> {
    match *ins {
        Instruction::Iload_0 => Some((0, SimKind::Int)),
        Instruction::Iload_1 => Some((1, SimKind::Int)),
        Instruction::Iload_2 => Some((2, SimKind::Int)),
        Instruction::Iload_3 => Some((3, SimKind::Int)),
        Instruction::Iload(i) => Some((usize::from(i), SimKind::Int)),
        Instruction::Iload_w(i) => Some((usize::from(i), SimKind::Int)),
        Instruction::Lload_0 => Some((0, SimKind::Long)),
        Instruction::Lload_1 => Some((1, SimKind::Long)),
        Instruction::Lload_2 => Some((2, SimKind::Long)),
        Instruction::Lload_3 => Some((3, SimKind::Long)),
        Instruction::Lload(i) => Some((usize::from(i), SimKind::Long)),
        Instruction::Lload_w(i) => Some((usize::from(i), SimKind::Long)),
        Instruction::Fload_0 => Some((0, SimKind::Float)),
        Instruction::Fload_1 => Some((1, SimKind::Float)),
        Instruction::Fload_2 => Some((2, SimKind::Float)),
        Instruction::Fload_3 => Some((3, SimKind::Float)),
        Instruction::Fload(i) => Some((usize::from(i), SimKind::Float)),
        Instruction::Fload_w(i) => Some((usize::from(i), SimKind::Float)),
        Instruction::Dload_0 => Some((0, SimKind::Double)),
        Instruction::Dload_1 => Some((1, SimKind::Double)),
        Instruction::Dload_2 => Some((2, SimKind::Double)),
        Instruction::Dload_3 => Some((3, SimKind::Double)),
        Instruction::Dload(i) => Some((usize::from(i), SimKind::Double)),
        Instruction::Dload_w(i) => Some((usize::from(i), SimKind::Double)),
        Instruction::Aload_0 => Some((0, SimKind::Ref)),
        Instruction::Aload_1 => Some((1, SimKind::Ref)),
        Instruction::Aload_2 => Some((2, SimKind::Ref)),
        Instruction::Aload_3 => Some((3, SimKind::Ref)),
        Instruction::Aload(i) => Some((usize::from(i), SimKind::Ref)),
        Instruction::Aload_w(i) => Some((usize::from(i), SimKind::Ref)),
        _ => None,
    }
}

fn store_local_kind(ins: &Instruction) -> Option<(usize, SimKind)> {
    match *ins {
        Instruction::Istore_0 => Some((0, SimKind::Int)),
        Instruction::Istore_1 => Some((1, SimKind::Int)),
        Instruction::Istore_2 => Some((2, SimKind::Int)),
        Instruction::Istore_3 => Some((3, SimKind::Int)),
        Instruction::Istore(i) => Some((usize::from(i), SimKind::Int)),
        Instruction::Istore_w(i) => Some((usize::from(i), SimKind::Int)),
        Instruction::Lstore_0 => Some((0, SimKind::Long)),
        Instruction::Lstore_1 => Some((1, SimKind::Long)),
        Instruction::Lstore_2 => Some((2, SimKind::Long)),
        Instruction::Lstore_3 => Some((3, SimKind::Long)),
        Instruction::Lstore(i) => Some((usize::from(i), SimKind::Long)),
        Instruction::Lstore_w(i) => Some((usize::from(i), SimKind::Long)),
        Instruction::Fstore_0 => Some((0, SimKind::Float)),
        Instruction::Fstore_1 => Some((1, SimKind::Float)),
        Instruction::Fstore_2 => Some((2, SimKind::Float)),
        Instruction::Fstore_3 => Some((3, SimKind::Float)),
        Instruction::Fstore(i) => Some((usize::from(i), SimKind::Float)),
        Instruction::Fstore_w(i) => Some((usize::from(i), SimKind::Float)),
        Instruction::Dstore_0 => Some((0, SimKind::Double)),
        Instruction::Dstore_1 => Some((1, SimKind::Double)),
        Instruction::Dstore_2 => Some((2, SimKind::Double)),
        Instruction::Dstore_3 => Some((3, SimKind::Double)),
        Instruction::Dstore(i) => Some((usize::from(i), SimKind::Double)),
        Instruction::Dstore_w(i) => Some((usize::from(i), SimKind::Double)),
        Instruction::Astore_0 => Some((0, SimKind::Ref)),
        Instruction::Astore_1 => Some((1, SimKind::Ref)),
        Instruction::Astore_2 => Some((2, SimKind::Ref)),
        Instruction::Astore_3 => Some((3, SimKind::Ref)),
        Instruction::Astore(i) => Some((usize::from(i), SimKind::Ref)),
        Instruction::Astore_w(i) => Some((usize::from(i), SimKind::Ref)),
        _ => None,
    }
}

fn pop_sim_val(sim: &mut Vec<(SimKind, Value)>) -> Result<Value> {
    sim.pop()
        .map(|(_, v)| v)
        .ok_or_else(|| InternalError("if-conversion stack underflow".to_owned()))
}

fn pop_sim_pair(sim: &mut Vec<(SimKind, Value)>) -> Result<(Value, Value)> {
    let b = pop_sim_val(sim)?;
    let a = pop_sim_val(sim)?;
    Ok((a, b))
}

fn dry_run_arm(
    emit: &EmitCtx<'_>,
    locals: &LocalVariables,
    instructions: &[Instruction],
    pc_of_ins: &[usize],
    range: (usize, usize),
    base_stack: &[SimKind],
    modified: &mut AHashSet<ModTarget>,
) -> Option<Vec<SimKind>> {
    let mut sim = base_stack.to_vec();
    let cp = emit.constant_pool;
    for ins_idx in range.0..range.1 {
        let bci = pc_of_ins[ins_idx];
        let ins = &instructions[ins_idx];
        if let Some((slot, kind)) = load_local_kind(ins) {
            if !locals.has_slot(slot, kind.stack_type()) {
                return None;
            }
            sim.push(kind);
            continue;
        }
        if let Some((slot, kind)) = store_local_kind(ins) {
            if sim.pop() != Some(kind) || !locals.has_mutable(slot, kind.stack_type()) {
                return None;
            }
            modified.insert(ModTarget::Local(slot, kind.stack_type()));
            continue;
        }
        match *ins {
            Instruction::Nop => {}
            Instruction::Aconst_null => sim.push(SimKind::Ref),
            Instruction::Iconst_m1
            | Instruction::Iconst_0
            | Instruction::Iconst_1
            | Instruction::Iconst_2
            | Instruction::Iconst_3
            | Instruction::Iconst_4
            | Instruction::Iconst_5
            | Instruction::Bipush(_)
            | Instruction::Sipush(_) => sim.push(SimKind::Int),
            Instruction::Lconst_0 | Instruction::Lconst_1 => sim.push(SimKind::Long),
            Instruction::Fconst_0 | Instruction::Fconst_1 | Instruction::Fconst_2 => {
                sim.push(SimKind::Float);
            }
            Instruction::Dconst_0 | Instruction::Dconst_1 => sim.push(SimKind::Double),
            Instruction::Ldc(idx) => match cp.get(u16::from(idx)) {
                Some(Constant::Integer(_)) => sim.push(SimKind::Int),
                Some(Constant::Float(_)) => sim.push(SimKind::Float),
                _ => return None,
            },
            Instruction::Ldc_w(idx) => match cp.get(idx) {
                Some(Constant::Integer(_)) => sim.push(SimKind::Int),
                Some(Constant::Float(_)) => sim.push(SimKind::Float),
                _ => return None,
            },
            Instruction::Ldc2_w(idx) => match cp.get(idx) {
                Some(Constant::Long(_)) => sim.push(SimKind::Long),
                Some(Constant::Double(_)) => sim.push(SimKind::Double),
                _ => return None,
            },
            Instruction::Iinc(idx, _) => {
                let slot = usize::from(idx);
                if !locals.has_mutable(slot, StackType::Primitive(types::I32)) {
                    return None;
                }
                modified.insert(ModTarget::Local(slot, StackType::Primitive(types::I32)));
            }
            Instruction::Iinc_w(idx, _) => {
                let slot = usize::from(idx);
                if !locals.has_mutable(slot, StackType::Primitive(types::I32)) {
                    return None;
                }
                modified.insert(ModTarget::Local(slot, StackType::Primitive(types::I32)));
            }
            Instruction::Pop => {
                let v = sim.pop()?;
                if matches!(v, SimKind::Long | SimKind::Double) {
                    return None;
                }
            }
            Instruction::Dup => {
                let v = *sim.last()?;
                if matches!(v, SimKind::Long | SimKind::Double) {
                    return None;
                }
                sim.push(v);
            }
            Instruction::Swap => {
                let len = sim.len();
                if len < 2 {
                    return None;
                }
                if matches!(sim[len - 1], SimKind::Long | SimKind::Double)
                    || matches!(sim[len - 2], SimKind::Long | SimKind::Double)
                {
                    return None;
                }
                sim.swap(len - 1, len - 2);
            }
            Instruction::Iadd
            | Instruction::Isub
            | Instruction::Imul
            | Instruction::Iand
            | Instruction::Ior
            | Instruction::Ixor
            | Instruction::Ishl
            | Instruction::Ishr
            | Instruction::Iushr => {
                if sim.pop() != Some(SimKind::Int) || sim.pop() != Some(SimKind::Int) {
                    return None;
                }
                sim.push(SimKind::Int);
            }
            Instruction::Ineg | Instruction::I2b | Instruction::I2c | Instruction::I2s => {
                if sim.pop() != Some(SimKind::Int) {
                    return None;
                }
                sim.push(SimKind::Int);
            }
            Instruction::Ladd
            | Instruction::Lsub
            | Instruction::Lmul
            | Instruction::Land
            | Instruction::Lor
            | Instruction::Lxor => {
                if sim.pop() != Some(SimKind::Long) || sim.pop() != Some(SimKind::Long) {
                    return None;
                }
                sim.push(SimKind::Long);
            }
            Instruction::Lshl | Instruction::Lshr | Instruction::Lushr => {
                if sim.pop() != Some(SimKind::Int) || sim.pop() != Some(SimKind::Long) {
                    return None;
                }
                sim.push(SimKind::Long);
            }
            Instruction::Lneg => {
                if sim.pop() != Some(SimKind::Long) {
                    return None;
                }
                sim.push(SimKind::Long);
            }
            Instruction::Fadd | Instruction::Fsub | Instruction::Fmul => {
                if sim.pop() != Some(SimKind::Float) || sim.pop() != Some(SimKind::Float) {
                    return None;
                }
                sim.push(SimKind::Float);
            }
            Instruction::Fneg => {
                if sim.pop() != Some(SimKind::Float) {
                    return None;
                }
                sim.push(SimKind::Float);
            }
            Instruction::Dadd | Instruction::Dsub | Instruction::Dmul => {
                if sim.pop() != Some(SimKind::Double) || sim.pop() != Some(SimKind::Double) {
                    return None;
                }
                sim.push(SimKind::Double);
            }
            Instruction::Dneg => {
                if sim.pop() != Some(SimKind::Double) {
                    return None;
                }
                sim.push(SimKind::Double);
            }
            Instruction::I2l => {
                if sim.pop() != Some(SimKind::Int) {
                    return None;
                }
                sim.push(SimKind::Long);
            }
            Instruction::I2f => {
                if sim.pop() != Some(SimKind::Int) {
                    return None;
                }
                sim.push(SimKind::Float);
            }
            Instruction::I2d => {
                if sim.pop() != Some(SimKind::Int) {
                    return None;
                }
                sim.push(SimKind::Double);
            }
            Instruction::L2i => {
                if sim.pop() != Some(SimKind::Long) {
                    return None;
                }
                sim.push(SimKind::Int);
            }
            Instruction::L2f => {
                if sim.pop() != Some(SimKind::Long) {
                    return None;
                }
                sim.push(SimKind::Float);
            }
            Instruction::L2d => {
                if sim.pop() != Some(SimKind::Long) {
                    return None;
                }
                sim.push(SimKind::Double);
            }
            Instruction::F2d => {
                if sim.pop() != Some(SimKind::Float) {
                    return None;
                }
                sim.push(SimKind::Double);
            }
            Instruction::D2f => {
                if sim.pop() != Some(SimKind::Double) {
                    return None;
                }
                sim.push(SimKind::Float);
            }
            Instruction::Getfield(_) => {
                if sim.pop() != Some(SimKind::Ref) {
                    return None;
                }
                let (alloc_key, off, _) = emit.ea_plan.scalar_field(emit.scope_id, bci)?;
                let vobj = emit.virtual_objs.get(&alloc_key)?;
                let &(_, fk) = vobj.fields.get(&off)?;
                sim.push(SimKind::from_field_kind(fk));
            }
            Instruction::Putfield(_) => {
                let (alloc_key, off, _) = emit.ea_plan.scalar_field(emit.scope_id, bci)?;
                let vobj = emit.virtual_objs.get(&alloc_key)?;
                let &(_, fk) = vobj.fields.get(&off)?;
                let expected = SimKind::from_field_kind(fk);
                if sim.pop() != Some(expected) || sim.pop() != Some(SimKind::Ref) {
                    return None;
                }
                modified.insert(ModTarget::VField(alloc_key, off));
            }
            _ => return None,
        }
    }
    Some(sim)
}

#[expect(
    clippy::too_many_arguments,
    reason = "pure bytecode diamond eligibility planner checks CFG, RCE loop boundaries, and stack types"
)]
fn plan_if_convert(
    emit: &EmitCtx<'_>,
    cfg: &BytecodeCfg,
    analysis: Option<&BytecodeAnalysis>,
    block_stack_params: &AHashMap<usize, Vec<(Type, bool)>>,
    header_guards: &AHashMap<usize, Block>,
    block_to_loop_idx: &AHashMap<usize, usize>,
    dead_after_cut_pcs: &AHashSet<usize>,
    cold_throw_cut_pcs: &AHashSet<usize>,
    working_blocks: &AHashMap<usize, Block>,
    locals: &LocalVariables,
    instructions: &[Instruction],
    pc_of_ins: &[usize],
    cur_block_pc: usize,
    branch_ins_idx: usize,
    target_pc: usize,
    post_branch_stack: &[SimKind],
) -> Option<IfConvertPlan> {
    let fall_start = branch_ins_idx + 1;
    if fall_start >= instructions.len() {
        return None;
    }
    let fall_pc = pc_of_ins[fall_start];
    if target_pc <= fall_pc {
        return None;
    }
    let &fall_bi = cfg.leader_index.get(&fall_pc)?;
    if cfg.handler_blocks.contains(&fall_bi)
        || cfg.preds[fall_bi].len() != 1
        || header_guards.contains_key(&fall_pc)
        || dead_after_cut_pcs.contains(&fall_pc)
        || cold_throw_cut_pcs.contains(&fall_pc)
        || block_to_loop_idx.get(&fall_pc) != block_to_loop_idx.get(&cur_block_pc)
    {
        return None;
    }
    let (fb_start, fb_end) = cfg.block_ranges[fall_bi];
    if fb_start != fall_start || fb_end <= fb_start || fb_end > instructions.len() {
        return None;
    }
    let fb_last = fb_end - 1;

    let (then_range, else_range, merge_pc, merge_ins_idx) = if fb_end < instructions.len()
        && pc_of_ins[fb_end] == target_pc
        && !instructions[fb_last].changes_control_flow()
    {
        // Pattern 1: one-sided `if (skip) goto merge; then_body; merge:`
        ((fb_start, fb_end), (fb_end, fb_end), target_pc, fb_end)
    } else if fb_end < instructions.len()
        && pc_of_ins[fb_end] == target_pc
        && goto_target_pc(&instructions[fb_last], pc_of_ins[fb_last]) == Some(target_pc)
    {
        // Pattern 1 variant ending in explicit `goto target_pc`.
        ((fb_start, fb_last), (fb_end, fb_end), target_pc, fb_end)
    } else if fb_end < instructions.len()
        && pc_of_ins[fb_end] == target_pc
        && let Some(merge_pc) = goto_target_pc(&instructions[fb_last], pc_of_ins[fb_last])
        && merge_pc > target_pc
    {
        // Pattern 2: two-sided `if (else_cond) goto else; then_body; goto merge; else: else_body; merge:`
        let &else_bi = cfg.leader_index.get(&target_pc)?;
        if cfg.handler_blocks.contains(&else_bi)
            || cfg.preds[else_bi].len() != 1
            || header_guards.contains_key(&target_pc)
            || dead_after_cut_pcs.contains(&target_pc)
            || cold_throw_cut_pcs.contains(&target_pc)
            || block_to_loop_idx.get(&target_pc) != block_to_loop_idx.get(&cur_block_pc)
        {
            return None;
        }
        let (eb_start, eb_end) = cfg.block_ranges[else_bi];
        if eb_start != fb_end || eb_end <= eb_start || eb_end >= instructions.len() {
            return None;
        }
        if pc_of_ins[eb_end] != merge_pc {
            return None;
        }
        let eb_last = eb_end - 1;
        let else_slice_end = if !instructions[eb_last].changes_control_flow() {
            eb_end
        } else if goto_target_pc(&instructions[eb_last], pc_of_ins[eb_last]) == Some(merge_pc) {
            eb_last
        } else {
            return None;
        };
        (
            (fb_start, fb_last),
            (eb_start, else_slice_end),
            merge_pc,
            eb_end,
        )
    } else {
        return None;
    };

    if !working_blocks.contains_key(&merge_pc) || header_guards.contains_key(&merge_pc) {
        return None;
    }
    let then_len = then_range.1 - then_range.0;
    let else_len = else_range.1 - else_range.0;
    if then_len == 0
        || then_len > MAX_ARM_INSNS
        || else_len > MAX_ARM_INSNS
        || then_len + else_len > MAX_TOTAL_INSNS
    {
        return None;
    }
    if let Some(a) = analysis
        && (fall_start..merge_ins_idx).any(|i| a.folded_branch[i].is_some() || !a.reachable[i])
    {
        return None;
    }
    if !emit.exception_table.is_empty() {
        let start_pc = pc_of_ins[fall_start];
        let end_pc = pc_of_ins[merge_ins_idx - 1];
        if emit.exception_table.iter().any(|e| {
            let rs = usize::from(e.range_pc.start);
            let re = usize::from(e.range_pc.end);
            rs <= end_pc && re > start_pc
        }) {
            return None;
        }
    }

    let mut modified: AHashSet<ModTarget> = AHashSet::default();
    let then_stack = dry_run_arm(
        emit,
        locals,
        instructions,
        pc_of_ins,
        then_range,
        post_branch_stack,
        &mut modified,
    )?;
    let else_stack = dry_run_arm(
        emit,
        locals,
        instructions,
        pc_of_ins,
        else_range,
        post_branch_stack,
        &mut modified,
    )?;
    if modified.len() > MAX_MODIFIED_VARS || then_stack != else_stack {
        return None;
    }
    let sig = block_stack_params.get(&merge_pc)?;
    if sig.len() != then_stack.len() {
        return None;
    }
    for (&(ty, is_ref), &sk) in sig.iter().zip(then_stack.iter()) {
        if SimKind::from_clif(ty, is_ref) != Some(sk) {
            return None;
        }
    }

    Some(IfConvertPlan {
        then_range,
        else_range,
        merge_pc,
        merge_ins_idx,
    })
}

fn emit_arm(
    emit: &EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    instructions: &[Instruction],
    pc_of_ins: &[usize],
    range: (usize, usize),
    base_stack: &[(SimKind, Value)],
) -> Result<ArmResult> {
    let mut local_ov: AHashMap<(usize, StackType), Value> = AHashMap::default();
    let mut vfield_ov: AHashMap<((usize, usize), u32), Value> = AHashMap::default();
    let mut sim: Vec<(SimKind, Value)> = base_stack.to_vec();
    let cp = emit.constant_pool;

    let read_local = |builder: &mut FunctionBuilder<'_>,
                      local_ov: &AHashMap<(usize, StackType), Value>,
                      slot: usize,
                      kind: SimKind|
     -> Result<Value> {
        let st = kind.stack_type();
        if let Some(&v) = local_ov.get(&(slot, st)) {
            return Ok(v);
        }
        match kind {
            SimKind::Int => locals.get_int(builder, slot),
            SimKind::Long => locals.get_long(builder, slot),
            SimKind::Float => locals.get_float(builder, slot),
            SimKind::Double => locals.get_double(builder, slot),
            SimKind::Ref => locals.get_object(builder, slot),
        }
    };

    for ins_idx in range.0..range.1 {
        let bci = pc_of_ins[ins_idx];
        let ins = &instructions[ins_idx];
        if let Some((slot, kind)) = load_local_kind(ins) {
            let v = read_local(builder, &local_ov, slot, kind)?;
            sim.push((kind, v));
            continue;
        }
        if let Some((slot, kind)) = store_local_kind(ins) {
            let v = pop_sim_val(&mut sim)?;
            local_ov.insert((slot, kind.stack_type()), v);
            continue;
        }
        match *ins {
            Instruction::Nop => {}
            Instruction::Aconst_null => {
                sim.push((SimKind::Ref, builder.ins().iconst(emit.ptr_type, 0)));
            }
            Instruction::Iconst_m1 => {
                sim.push((SimKind::Int, builder.ins().iconst(types::I32, -1)));
            }
            Instruction::Iconst_0 => sim.push((SimKind::Int, builder.ins().iconst(types::I32, 0))),
            Instruction::Iconst_1 => sim.push((SimKind::Int, builder.ins().iconst(types::I32, 1))),
            Instruction::Iconst_2 => sim.push((SimKind::Int, builder.ins().iconst(types::I32, 2))),
            Instruction::Iconst_3 => sim.push((SimKind::Int, builder.ins().iconst(types::I32, 3))),
            Instruction::Iconst_4 => sim.push((SimKind::Int, builder.ins().iconst(types::I32, 4))),
            Instruction::Iconst_5 => sim.push((SimKind::Int, builder.ins().iconst(types::I32, 5))),
            Instruction::Bipush(v) => {
                sim.push((SimKind::Int, builder.ins().iconst(types::I32, i64::from(v))));
            }
            Instruction::Sipush(v) => {
                sim.push((SimKind::Int, builder.ins().iconst(types::I32, i64::from(v))));
            }
            Instruction::Lconst_0 => sim.push((SimKind::Long, builder.ins().iconst(types::I64, 0))),
            Instruction::Lconst_1 => sim.push((SimKind::Long, builder.ins().iconst(types::I64, 1))),
            Instruction::Fconst_0 => sim.push((SimKind::Float, builder.ins().f32const(0.0))),
            Instruction::Fconst_1 => sim.push((SimKind::Float, builder.ins().f32const(1.0))),
            Instruction::Fconst_2 => sim.push((SimKind::Float, builder.ins().f32const(2.0))),
            Instruction::Dconst_0 => sim.push((SimKind::Double, builder.ins().f64const(0.0))),
            Instruction::Dconst_1 => sim.push((SimKind::Double, builder.ins().f64const(1.0))),
            Instruction::Ldc(idx) => match cp.get(u16::from(idx)) {
                Some(Constant::Integer(v)) => {
                    sim.push((
                        SimKind::Int,
                        builder.ins().iconst(types::I32, i64::from(*v)),
                    ));
                }
                Some(Constant::Float(v)) => {
                    sim.push((SimKind::Float, builder.ins().f32const(*v)));
                }
                _ => return Err(InternalError("if-conversion invalid ldc".to_owned())),
            },
            Instruction::Ldc_w(idx) => match cp.get(idx) {
                Some(Constant::Integer(v)) => {
                    sim.push((
                        SimKind::Int,
                        builder.ins().iconst(types::I32, i64::from(*v)),
                    ));
                }
                Some(Constant::Float(v)) => {
                    sim.push((SimKind::Float, builder.ins().f32const(*v)));
                }
                _ => return Err(InternalError("if-conversion invalid ldc_w".to_owned())),
            },
            Instruction::Ldc2_w(idx) => match cp.get(idx) {
                Some(Constant::Long(v)) => {
                    sim.push((SimKind::Long, builder.ins().iconst(types::I64, *v)));
                }
                Some(Constant::Double(v)) => {
                    sim.push((SimKind::Double, builder.ins().f64const(*v)));
                }
                _ => return Err(InternalError("if-conversion invalid ldc2_w".to_owned())),
            },
            Instruction::Iinc(idx, delta) => {
                let slot = usize::from(idx);
                let cur = read_local(builder, &local_ov, slot, SimKind::Int)?;
                let next = builder.ins().iadd_imm_s(cur, i64::from(delta));
                local_ov.insert((slot, StackType::Primitive(types::I32)), next);
            }
            Instruction::Iinc_w(idx, delta) => {
                let slot = usize::from(idx);
                let cur = read_local(builder, &local_ov, slot, SimKind::Int)?;
                let next = builder.ins().iadd_imm_s(cur, i64::from(delta));
                local_ov.insert((slot, StackType::Primitive(types::I32)), next);
            }
            Instruction::Pop => {
                let _ = pop_sim_val(&mut sim)?;
            }
            Instruction::Dup => {
                let top = *sim
                    .last()
                    .ok_or_else(|| InternalError("if-conversion dup underflow".to_owned()))?;
                sim.push(top);
            }
            Instruction::Swap => {
                let len = sim.len();
                sim.swap(len - 1, len - 2);
            }
            Instruction::Iadd => {
                let (a, b) = pop_sim_pair(&mut sim)?;
                sim.push((SimKind::Int, builder.ins().iadd(a, b)));
            }
            Instruction::Isub => {
                let (a, b) = pop_sim_pair(&mut sim)?;
                sim.push((SimKind::Int, builder.ins().isub(a, b)));
            }
            Instruction::Imul => {
                let (a, b) = pop_sim_pair(&mut sim)?;
                sim.push((SimKind::Int, builder.ins().imul(a, b)));
            }
            Instruction::Iand => {
                let (a, b) = pop_sim_pair(&mut sim)?;
                sim.push((SimKind::Int, builder.ins().band(a, b)));
            }
            Instruction::Ior => {
                let (a, b) = pop_sim_pair(&mut sim)?;
                sim.push((SimKind::Int, builder.ins().bor(a, b)));
            }
            Instruction::Ixor => {
                let (a, b) = pop_sim_pair(&mut sim)?;
                sim.push((SimKind::Int, builder.ins().bxor(a, b)));
            }
            Instruction::Ishl => {
                let (a, b) = pop_sim_pair(&mut sim)?;
                let mask = builder.ins().band_imm_s(b, 0x1F);
                sim.push((SimKind::Int, builder.ins().ishl(a, mask)));
            }
            Instruction::Ishr => {
                let (a, b) = pop_sim_pair(&mut sim)?;
                let mask = builder.ins().band_imm_s(b, 0x1F);
                sim.push((SimKind::Int, builder.ins().sshr(a, mask)));
            }
            Instruction::Iushr => {
                let (a, b) = pop_sim_pair(&mut sim)?;
                let mask = builder.ins().band_imm_s(b, 0x1F);
                sim.push((SimKind::Int, builder.ins().ushr(a, mask)));
            }
            Instruction::Ineg => {
                let a = pop_sim_val(&mut sim)?;
                sim.push((SimKind::Int, builder.ins().ineg(a)));
            }
            Instruction::I2b => {
                let a = pop_sim_val(&mut sim)?;
                let r = builder.ins().ireduce(types::I8, a);
                sim.push((SimKind::Int, builder.ins().sextend(types::I32, r)));
            }
            Instruction::I2c => {
                let a = pop_sim_val(&mut sim)?;
                sim.push((SimKind::Int, builder.ins().band_imm_s(a, 0xFFFF)));
            }
            Instruction::I2s => {
                let a = pop_sim_val(&mut sim)?;
                let r = builder.ins().ireduce(types::I16, a);
                sim.push((SimKind::Int, builder.ins().sextend(types::I32, r)));
            }
            Instruction::Ladd => {
                let (a, b) = pop_sim_pair(&mut sim)?;
                sim.push((SimKind::Long, builder.ins().iadd(a, b)));
            }
            Instruction::Lsub => {
                let (a, b) = pop_sim_pair(&mut sim)?;
                sim.push((SimKind::Long, builder.ins().isub(a, b)));
            }
            Instruction::Lmul => {
                let (a, b) = pop_sim_pair(&mut sim)?;
                sim.push((SimKind::Long, builder.ins().imul(a, b)));
            }
            Instruction::Land => {
                let (a, b) = pop_sim_pair(&mut sim)?;
                sim.push((SimKind::Long, builder.ins().band(a, b)));
            }
            Instruction::Lor => {
                let (a, b) = pop_sim_pair(&mut sim)?;
                sim.push((SimKind::Long, builder.ins().bor(a, b)));
            }
            Instruction::Lxor => {
                let (a, b) = pop_sim_pair(&mut sim)?;
                sim.push((SimKind::Long, builder.ins().bxor(a, b)));
            }
            Instruction::Lshl => {
                let (a, b) = pop_sim_pair(&mut sim)?;
                let mask = builder.ins().band_imm_s(b, 0x3F);
                sim.push((SimKind::Long, builder.ins().ishl(a, mask)));
            }
            Instruction::Lshr => {
                let (a, b) = pop_sim_pair(&mut sim)?;
                let mask = builder.ins().band_imm_s(b, 0x3F);
                sim.push((SimKind::Long, builder.ins().sshr(a, mask)));
            }
            Instruction::Lushr => {
                let (a, b) = pop_sim_pair(&mut sim)?;
                let mask = builder.ins().band_imm_s(b, 0x3F);
                sim.push((SimKind::Long, builder.ins().ushr(a, mask)));
            }
            Instruction::Lneg => {
                let a = pop_sim_val(&mut sim)?;
                sim.push((SimKind::Long, builder.ins().ineg(a)));
            }
            Instruction::Fadd => {
                let (a, b) = pop_sim_pair(&mut sim)?;
                sim.push((SimKind::Float, builder.ins().fadd(a, b)));
            }
            Instruction::Fsub => {
                let (a, b) = pop_sim_pair(&mut sim)?;
                sim.push((SimKind::Float, builder.ins().fsub(a, b)));
            }
            Instruction::Fmul => {
                let (a, b) = pop_sim_pair(&mut sim)?;
                sim.push((SimKind::Float, builder.ins().fmul(a, b)));
            }
            Instruction::Fneg => {
                let a = pop_sim_val(&mut sim)?;
                sim.push((SimKind::Float, builder.ins().fneg(a)));
            }
            Instruction::Dadd => {
                let (a, b) = pop_sim_pair(&mut sim)?;
                sim.push((SimKind::Double, builder.ins().fadd(a, b)));
            }
            Instruction::Dsub => {
                let (a, b) = pop_sim_pair(&mut sim)?;
                sim.push((SimKind::Double, builder.ins().fsub(a, b)));
            }
            Instruction::Dmul => {
                let (a, b) = pop_sim_pair(&mut sim)?;
                sim.push((SimKind::Double, builder.ins().fmul(a, b)));
            }
            Instruction::Dneg => {
                let a = pop_sim_val(&mut sim)?;
                sim.push((SimKind::Double, builder.ins().fneg(a)));
            }
            Instruction::I2l => {
                let a = pop_sim_val(&mut sim)?;
                sim.push((SimKind::Long, builder.ins().sextend(types::I64, a)));
            }
            Instruction::I2f | Instruction::L2f => {
                let a = pop_sim_val(&mut sim)?;
                sim.push((SimKind::Float, builder.ins().fcvt_from_sint(types::F32, a)));
            }
            Instruction::I2d | Instruction::L2d => {
                let a = pop_sim_val(&mut sim)?;
                sim.push((SimKind::Double, builder.ins().fcvt_from_sint(types::F64, a)));
            }
            Instruction::L2i => {
                let a = pop_sim_val(&mut sim)?;
                sim.push((SimKind::Int, builder.ins().ireduce(types::I32, a)));
            }
            Instruction::F2d => {
                let a = pop_sim_val(&mut sim)?;
                sim.push((SimKind::Double, builder.ins().fpromote(types::F64, a)));
            }
            Instruction::D2f => {
                let a = pop_sim_val(&mut sim)?;
                sim.push((SimKind::Float, builder.ins().fdemote(types::F32, a)));
            }
            Instruction::Getfield(_) => {
                let _ = pop_sim_val(&mut sim)?;
                let (alloc_key, off, _) = emit
                    .ea_plan
                    .scalar_field(emit.scope_id, bci)
                    .ok_or_else(|| {
                        InternalError("if-conversion missing scalar field".to_owned())
                    })?;
                let &(var, fk) = emit
                    .virtual_objs
                    .get(&alloc_key)
                    .and_then(|v| v.fields.get(&off))
                    .ok_or_else(|| InternalError("if-conversion missing vobj field".to_owned()))?;
                let val = vfield_ov
                    .get(&(alloc_key, off))
                    .copied()
                    .unwrap_or_else(|| builder.use_var(var));
                sim.push((SimKind::from_field_kind(fk), val));
            }
            Instruction::Putfield(_) => {
                let val = pop_sim_val(&mut sim)?;
                let _ = pop_sim_val(&mut sim)?;
                let (alloc_key, off, _) = emit
                    .ea_plan
                    .scalar_field(emit.scope_id, bci)
                    .ok_or_else(|| {
                        InternalError("if-conversion missing scalar field".to_owned())
                    })?;
                let &(_, fk) = emit
                    .virtual_objs
                    .get(&alloc_key)
                    .and_then(|v| v.fields.get(&off))
                    .ok_or_else(|| InternalError("if-conversion missing vobj field".to_owned()))?;
                let stored = match fk {
                    FastFieldKind::Boolean => builder.ins().band_imm_s(val, 1),
                    FastFieldKind::Byte => {
                        let b = builder.ins().ireduce(types::I8, val);
                        builder.ins().sextend(types::I32, b)
                    }
                    FastFieldKind::Char => builder.ins().band_imm_s(val, 0xFFFF),
                    FastFieldKind::Short => {
                        let s = builder.ins().ireduce(types::I16, val);
                        builder.ins().sextend(types::I32, s)
                    }
                    _ => val,
                };
                vfield_ov.insert((alloc_key, off), stored);
            }
            _ => {
                return Err(InternalError(
                    "if-conversion unexpected instruction".to_owned(),
                ));
            }
        }
    }

    Ok(ArmResult {
        locals: local_ov,
        vfields: vfield_ov,
        stack: sim,
    })
}

fn finish_if_convert_with_cond(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    working_blocks: &AHashMap<usize, Block>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    instructions: &[Instruction],
    pc_of_ins: &[usize],
    plan: &IfConvertPlan,
    taken_cond: Value,
) -> Result<usize> {
    let mut base_stack = Vec::with_capacity(stack.len());
    for &v in stack.as_slice() {
        let ty = builder.func.dfg.value_type(v);
        let is_ref = stack.is_reference(v);
        let sk = SimKind::from_clif(ty, is_ref)
            .ok_or_else(|| InternalError("if-conversion invalid stack value type".to_owned()))?;
        base_stack.push((sk, v));
    }

    let then_res = emit_arm(
        emit,
        builder,
        locals,
        instructions,
        pc_of_ins,
        plan.then_range,
        &base_stack,
    )?;
    let else_res = emit_arm(
        emit,
        builder,
        locals,
        instructions,
        pc_of_ins,
        plan.else_range,
        &base_stack,
    )?;

    // Merge modified locals deterministically (sort by (slot, kind) for reproducible IR).
    let mut mod_locals: Vec<(usize, StackType)> = then_res
        .locals
        .keys()
        .chain(else_res.locals.keys())
        .copied()
        .collect();
    mod_locals.sort_unstable_by_key(|&(slot, st)| (slot, format!("{st:?}")));
    mod_locals.dedup();
    for (slot, st) in mod_locals {
        let sk = SimKind::from_stack_type(st)
            .ok_or_else(|| InternalError("if-conversion invalid local type".to_owned()))?;
        let then_v = match then_res.locals.get(&(slot, st)).copied() {
            Some(v) => v,
            None => match sk {
                SimKind::Int => locals.get_int(builder, slot)?,
                SimKind::Long => locals.get_long(builder, slot)?,
                SimKind::Float => locals.get_float(builder, slot)?,
                SimKind::Double => locals.get_double(builder, slot)?,
                SimKind::Ref => locals.get_object(builder, slot)?,
            },
        };
        let else_v = match else_res.locals.get(&(slot, st)).copied() {
            Some(v) => v,
            None => match sk {
                SimKind::Int => locals.get_int(builder, slot)?,
                SimKind::Long => locals.get_long(builder, slot)?,
                SimKind::Float => locals.get_float(builder, slot)?,
                SimKind::Double => locals.get_double(builder, slot)?,
                SimKind::Ref => locals.get_object(builder, slot)?,
            },
        };
        let merged = if then_v == else_v {
            then_v
        } else {
            builder.ins().select(taken_cond, else_v, then_v)
        };
        match sk {
            SimKind::Int => locals.set_int(builder, slot, merged)?,
            SimKind::Long => locals.set_long(builder, slot, merged)?,
            SimKind::Float => locals.set_float(builder, slot, merged)?,
            SimKind::Double => locals.set_double(builder, slot, merged)?,
            SimKind::Ref => {
                locals.set_object(builder, slot, merged)?;
                emit.barrier_elision.record_astore(slot, merged);
            }
        }
    }

    // Merge modified scalar-replaced virtual object fields deterministically.
    let mut mod_vfields: Vec<((usize, usize), u32)> = then_res
        .vfields
        .keys()
        .chain(else_res.vfields.keys())
        .copied()
        .collect();
    mod_vfields.sort_unstable();
    mod_vfields.dedup();
    for (alloc_key, off) in mod_vfields {
        let &(var, _) = emit
            .virtual_objs
            .get(&alloc_key)
            .and_then(|v| v.fields.get(&off))
            .ok_or_else(|| InternalError("if-conversion missing vobj field".to_owned()))?;
        let then_v = then_res
            .vfields
            .get(&(alloc_key, off))
            .copied()
            .unwrap_or_else(|| builder.use_var(var));
        let else_v = else_res
            .vfields
            .get(&(alloc_key, off))
            .copied()
            .unwrap_or_else(|| builder.use_var(var));
        let merged = if then_v == else_v {
            then_v
        } else {
            builder.ins().select(taken_cond, else_v, then_v)
        };
        builder.def_var(var, merged);
    }

    // Rebuild operand stack with merged values and jump directly to `merge_pc`.
    while !stack.is_empty() {
        let _ = stack.pop()?;
    }
    for (&(sk, tv), &(_, ev)) in then_res.stack.iter().zip(else_res.stack.iter()) {
        let merged = if tv == ev {
            tv
        } else {
            builder.ins().select(taken_cond, ev, tv)
        };
        match sk {
            SimKind::Int => stack.push_int(builder, merged)?,
            SimKind::Long => stack.push_long(builder, merged)?,
            SimKind::Float => stack.push_float(builder, merged)?,
            SimKind::Double => stack.push_double(builder, merged)?,
            SimKind::Ref => stack.push_object(builder, merged)?,
        }
    }

    let &merge_blk = working_blocks
        .get(&plan.merge_pc)
        .ok_or(InvalidBlockAddress(plan.merge_pc))?;
    let args = stack.as_block_arguments();
    builder.ins().jump(merge_blk, &args);
    Ok(plan.merge_ins_idx)
}

/// Fuses `(dcmpg | dcmpl | fcmpg | fcmpl | lcmp)` immediately followed by `(ifeq..ifle)` into a
/// single Cranelift `fcmp`/`icmp` condition, and further if-converts forward pure diamonds into
/// branchless `select` (`cmov`) when eligible.
#[expect(
    clippy::too_many_arguments,
    reason = "compare-branch fusion needs CFG, block tables, safepoint list, and stack state"
)]
pub(super) fn try_emit_fused_cmp_branch(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    cfg: &BytecodeCfg,
    analysis: Option<&BytecodeAnalysis>,
    blocks: &AHashMap<usize, Block>,
    block_stack_params: &AHashMap<usize, Vec<(Type, bool)>>,
    header_guards: &AHashMap<usize, Block>,
    block_to_loop_idx: &AHashMap<usize, usize>,
    dead_after_cut_pcs: &AHashSet<usize>,
    cold_throw_cut_pcs: &AHashSet<usize>,
    working_blocks: &AHashMap<usize, Block>,
    pending_safepoints: &mut Vec<PendingSafepoint>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    instructions: &[Instruction],
    pc_of_ins: &[usize],
    cur_block_pc: usize,
    ins_idx: usize,
) -> Result<Option<usize>> {
    let branch_ins_idx = ins_idx + 1;
    if branch_ins_idx >= instructions.len() {
        return Ok(None);
    }
    let cmp_ins = &instructions[ins_idx];
    if !matches!(
        cmp_ins,
        Instruction::Dcmpg
            | Instruction::Dcmpl
            | Instruction::Fcmpg
            | Instruction::Fcmpl
            | Instruction::Lcmp
    ) {
        return Ok(None);
    }
    let branch_bci = pc_of_ins[branch_ins_idx];
    if blocks.contains_key(&branch_bci) {
        return Ok(None);
    }
    if analysis.is_some_and(|a| a.folded_branch[branch_ins_idx].is_some()) {
        return Ok(None);
    }
    let Some((cc, off)) = classify_zero_branch_any(&instructions[branch_ins_idx]) else {
        return Ok(None);
    };
    let target_pc = usize::try_from(i64::try_from(branch_bci)? + i64::from(off))?;
    let fall_ins_idx = branch_ins_idx + 1;
    if fall_ins_idx >= instructions.len() {
        return Ok(None);
    }
    let fall_pc = pc_of_ins[fall_ins_idx];

    let taken_cond = match cmp_ins {
        Instruction::Dcmpg => {
            let rhs = stack.pop_double(builder)?;
            let lhs = stack.pop_double(builder)?;
            builder.ins().fcmp(cc.float_cc(true), lhs, rhs)
        }
        Instruction::Dcmpl => {
            let rhs = stack.pop_double(builder)?;
            let lhs = stack.pop_double(builder)?;
            builder.ins().fcmp(cc.float_cc(false), lhs, rhs)
        }
        Instruction::Fcmpg => {
            let rhs = stack.pop_float(builder)?;
            let lhs = stack.pop_float(builder)?;
            builder.ins().fcmp(cc.float_cc(true), lhs, rhs)
        }
        Instruction::Fcmpl => {
            let rhs = stack.pop_float(builder)?;
            let lhs = stack.pop_float(builder)?;
            builder.ins().fcmp(cc.float_cc(false), lhs, rhs)
        }
        Instruction::Lcmp => {
            let rhs = stack.pop_long(builder)?;
            let lhs = stack.pop_long(builder)?;
            builder.ins().icmp(cc.int_cc(), lhs, rhs)
        }
        _ => return Ok(None),
    };

    if off > 0 {
        let post_stack: Option<Vec<SimKind>> = stack
            .as_slice()
            .iter()
            .map(|&v| SimKind::from_clif(builder.func.dfg.value_type(v), stack.is_reference(v)))
            .collect();
        if let Some(post_s) = post_stack
            && let Some(plan) = plan_if_convert(
                emit,
                cfg,
                analysis,
                block_stack_params,
                header_guards,
                block_to_loop_idx,
                dead_after_cut_pcs,
                cold_throw_cut_pcs,
                working_blocks,
                locals,
                instructions,
                pc_of_ins,
                cur_block_pc,
                branch_ins_idx,
                target_pc,
                &post_s,
            )
        {
            let next_idx = finish_if_convert_with_cond(
                emit,
                builder,
                working_blocks,
                locals,
                stack,
                instructions,
                pc_of_ins,
                &plan,
                taken_cond,
            )?;
            return Ok(Some(next_idx));
        }
    }

    // Standard fused conditional branch (redirect backedges through strip-mined safepoint).
    let target_blk = if off <= 0 {
        let &real_block = working_blocks
            .get(&target_pc)
            .ok_or(InvalidBlockAddress(target_pc))?;
        let trampoline = builder.create_block();
        let stack_sig = block_stack_params
            .get(&target_pc)
            .ok_or(InvalidBlockAddress(target_pc))?;
        let mut ref_param_indices = Vec::new();
        for (idx, &(ty, is_ref)) in stack_sig.iter().enumerate() {
            builder.append_block_param(trampoline, ty);
            if is_ref {
                ref_param_indices.push(idx);
            }
        }
        pending_safepoints.push(PendingSafepoint {
            trampoline,
            target_pc,
            real_block,
            stack_param_count: stack_sig.len(),
            ref_param_indices,
        });
        trampoline
    } else {
        *working_blocks
            .get(&target_pc)
            .ok_or(InvalidBlockAddress(target_pc))?
    };
    let &fall_blk = working_blocks
        .get(&fall_pc)
        .ok_or(InvalidBlockAddress(fall_pc))?;
    let args = stack.as_block_arguments();
    builder
        .ins()
        .brif(taken_cond, target_blk, &args, fall_blk, &args);
    Ok(Some(fall_ins_idx))
}

/// Attempts branchless if-conversion (`select` / `cmov`) of a standalone forward conditional branch
/// (`ifeq..ifle`, `if_icmp*`, `if_acmp*`, `ifnull`, `ifnonnull`) over a pure side-effect-free
/// 1-sided or 2-sided diamond.
#[expect(
    clippy::too_many_arguments,
    reason = "standalone branch if-converter validates CFG, stack types, and emits merged select IR"
)]
pub(super) fn try_emit_standalone_if_convert(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    cfg: &BytecodeCfg,
    analysis: Option<&BytecodeAnalysis>,
    block_stack_params: &AHashMap<usize, Vec<(Type, bool)>>,
    header_guards: &AHashMap<usize, Block>,
    block_to_loop_idx: &AHashMap<usize, usize>,
    dead_after_cut_pcs: &AHashSet<usize>,
    cold_throw_cut_pcs: &AHashSet<usize>,
    working_blocks: &AHashMap<usize, Block>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    instructions: &[Instruction],
    pc_of_ins: &[usize],
    cur_block_pc: usize,
    ins_idx: usize,
) -> Result<Option<usize>> {
    let bci = pc_of_ins[ins_idx];
    let ins = &instructions[ins_idx];
    let Some(bkind) = classify_forward_branch(ins) else {
        return Ok(None);
    };
    if matches!(bkind, BranchKind::RefNull(_, _))
        && emit
            .ea_plan
            .scalar_non_null_branches
            .contains(&(emit.scope_id, bci))
    {
        return Ok(None);
    }
    let (pop_cnt, off) = match bkind {
        BranchKind::IntZero(_, o) | BranchKind::RefNull(_, o) => (1usize, o),
        BranchKind::IntCmp(_, o) | BranchKind::RefCmp(_, o) => (2usize, o),
    };
    if stack.len() < pop_cnt {
        return Ok(None);
    }
    let target_pc = usize::try_from(i64::try_from(bci)? + i64::from(off))?;
    let remain = stack.len() - pop_cnt;
    let Some(post_s): Option<Vec<SimKind>> = stack.as_slice()[..remain]
        .iter()
        .map(|&v| SimKind::from_clif(builder.func.dfg.value_type(v), stack.is_reference(v)))
        .collect()
    else {
        return Ok(None);
    };
    let Some(plan) = plan_if_convert(
        emit,
        cfg,
        analysis,
        block_stack_params,
        header_guards,
        block_to_loop_idx,
        dead_after_cut_pcs,
        cold_throw_cut_pcs,
        working_blocks,
        locals,
        instructions,
        pc_of_ins,
        cur_block_pc,
        ins_idx,
        target_pc,
        &post_s,
    ) else {
        return Ok(None);
    };

    let taken_cond = match bkind {
        BranchKind::IntZero(cc, _) => {
            let v = stack.pop_int(builder)?;
            builder.ins().icmp_imm_s(cc, v, 0)
        }
        BranchKind::IntCmp(cc, _) => {
            let rhs = stack.pop_int(builder)?;
            let lhs = stack.pop_int(builder)?;
            builder.ins().icmp(cc, lhs, rhs)
        }
        BranchKind::RefCmp(cc, _) => {
            let rhs = stack.pop_object(builder)?;
            let lhs = stack.pop_object(builder)?;
            builder.ins().icmp(cc, lhs, rhs)
        }
        BranchKind::RefNull(cc, _) => {
            let v = stack.pop_object(builder)?;
            builder.ins().icmp_imm_u(cc, v, 0)
        }
    };

    let next_idx = finish_if_convert_with_cond(
        emit,
        builder,
        working_blocks,
        locals,
        stack,
        instructions,
        pc_of_ins,
        &plan,
        taken_cond,
    )?;
    Ok(Some(next_idx))
}
