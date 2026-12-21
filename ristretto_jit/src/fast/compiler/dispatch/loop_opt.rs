//! General-purpose 128-bit SIMD auto-vectorization (`F64X2`/`F32X4`/`I32X4`/`I8X16`, 2× unrolled)
//! and 4× scalar loop unrolling for pure RCE-versioned counted loops.

use super::super::cfg_analysis::{ArraySource, LoopStep, VersionedCountedLoop};
use super::super::{EmitCtx, ImmutableFacts, PendingSafepoint};
use super::instructions::emit_instruction;
use crate::Result;
use crate::control_flow_graph::InstructionControlFlow;
use crate::local_variables::LocalVariables;
use crate::operand_stack::OperandStack;
use ahash::AHashMap;
use cranelift::codegen::ir::{BlockArg, MemFlagsData};
use cranelift::prelude::*;
use ristretto_classfile::Constant;
use ristretto_classfile::attributes::Instruction;

const MAX_UNROLL4_BODY_INSNS: usize = 36;
const MAX_UNROLL2_BODY_INSNS: usize = 72;

#[derive(Clone, Copy, Eq, PartialEq)]
enum VecElem {
    F64,
    F32,
    I32,
    I8,
}

impl VecElem {
    const fn vec_type(self) -> Type {
        match self {
            Self::F64 => types::F64X2,
            Self::F32 => types::F32X4,
            Self::I32 => types::I32X4,
            Self::I8 => types::I8X16,
        }
    }

    const fn lanes(self) -> i64 {
        match self {
            Self::F64 => 2,
            Self::F32 | Self::I32 => 4,
            Self::I8 => 16,
        }
    }

    const fn elem_shift(self) -> i64 {
        match self {
            Self::F64 => 3,
            Self::F32 | Self::I32 => 2,
            Self::I8 => 0,
        }
    }
}

#[derive(Clone, Copy)]
enum VecUnOp {
    Neg,
}

#[derive(Clone, Copy)]
enum VecBinOp {
    Add,
    Sub,
    Mul,
    Div,
    And,
    Or,
    Xor,
}

#[derive(Clone, Copy)]
enum VecNode {
    ConstF64(f64),
    ConstF32(f32),
    ConstI32(i32),
    InvLocal(usize),
    ArrLoad { arr_local: usize, off: i32 },
    Unary(VecUnOp, usize),
    Binary(VecBinOp, usize, usize),
}

#[derive(Clone, Copy)]
struct VecStore {
    arr_local: usize,
    off: i32,
    expr: usize,
    is_bastore: bool,
}

#[derive(Clone, Copy)]
enum SymItem {
    Arr(usize),
    IvPlus(i32),
    IntConst(i32),
    IntInvLocal(usize),
    Vec(VecElem, usize),
}

struct SimdPlan {
    elem: VecElem,
    nodes: Vec<VecNode>,
    stores: Vec<VecStore>,
    alias_checks: Vec<(usize, usize)>,
}

fn goto_target(ins: &Instruction, bci: usize) -> Option<usize> {
    let off = match *ins {
        Instruction::Goto(o) => i64::from(o),
        Instruction::Goto_w(o) => i64::from(o),
        _ => return None,
    };
    usize::try_from(i64::try_from(bci).ok()? + off).ok()
}

fn iload_idx(ins: &Instruction) -> Option<usize> {
    match *ins {
        Instruction::Iload_0 => Some(0),
        Instruction::Iload_1 => Some(1),
        Instruction::Iload_2 => Some(2),
        Instruction::Iload_3 => Some(3),
        Instruction::Iload(i) => Some(usize::from(i)),
        Instruction::Iload_w(i) => Some(usize::from(i)),
        _ => None,
    }
}

fn dload_idx(ins: &Instruction) -> Option<usize> {
    match *ins {
        Instruction::Dload_0 => Some(0),
        Instruction::Dload_1 => Some(1),
        Instruction::Dload_2 => Some(2),
        Instruction::Dload_3 => Some(3),
        Instruction::Dload(i) => Some(usize::from(i)),
        Instruction::Dload_w(i) => Some(usize::from(i)),
        _ => None,
    }
}

fn fload_idx(ins: &Instruction) -> Option<usize> {
    match *ins {
        Instruction::Fload_0 => Some(0),
        Instruction::Fload_1 => Some(1),
        Instruction::Fload_2 => Some(2),
        Instruction::Fload_3 => Some(3),
        Instruction::Fload(i) => Some(usize::from(i)),
        Instruction::Fload_w(i) => Some(usize::from(i)),
        _ => None,
    }
}

fn aload_idx(ins: &Instruction) -> Option<usize> {
    match *ins {
        Instruction::Aload_0 => Some(0),
        Instruction::Aload_1 => Some(1),
        Instruction::Aload_2 => Some(2),
        Instruction::Aload_3 => Some(3),
        Instruction::Aload(i) => Some(usize::from(i)),
        Instruction::Aload_w(i) => Some(usize::from(i)),
        _ => None,
    }
}

fn istore_idx(ins: &Instruction) -> Option<usize> {
    match *ins {
        Instruction::Istore_0 => Some(0),
        Instruction::Istore_1 => Some(1),
        Instruction::Istore_2 => Some(2),
        Instruction::Istore_3 => Some(3),
        Instruction::Istore(i) => Some(usize::from(i)),
        Instruction::Istore_w(i) => Some(usize::from(i)),
        _ => None,
    }
}

fn int_const(ins: &Instruction) -> Option<i32> {
    match *ins {
        Instruction::Iconst_m1 => Some(-1),
        Instruction::Iconst_0 => Some(0),
        Instruction::Iconst_1 => Some(1),
        Instruction::Iconst_2 => Some(2),
        Instruction::Iconst_3 => Some(3),
        Instruction::Iconst_4 => Some(4),
        Instruction::Iconst_5 => Some(5),
        Instruction::Bipush(v) => Some(i32::from(v)),
        Instruction::Sipush(v) => Some(i32::from(v)),
        _ => None,
    }
}

/// Validates that `vl` is a single-body-block counted loop ending in `goto header_pc` with zero
/// internal control flow, returning `(body_start, body_end_excl_goto)`.
fn single_body_range(
    vl: &VersionedCountedLoop,
    instructions: &[Instruction],
    pc_of_ins: &[usize],
) -> Option<(usize, usize)> {
    if vl.loop_block_pcs.len() != 2
        || vl.has_inlined_calls
        || !vl.hoisted_fields.is_empty()
        || vl
            .guarded_arrays
            .iter()
            .any(|g| !matches!(g.arr_source, ArraySource::Local(_)))
    {
        return None;
    }
    let body_start = vl.header_end_ins_idx;
    let body_end = vl.end_ins_idx;
    if body_start >= body_end
        || body_end - body_start < 2
        || !vl.loop_block_pcs.contains(&pc_of_ins[body_start])
    {
        return None;
    }
    let goto_idx = body_end - 1;
    if goto_target(&instructions[goto_idx], pc_of_ins[goto_idx]) != Some(vl.header_pc) {
        return None;
    }
    if instructions[body_start..goto_idx]
        .iter()
        .any(InstructionControlFlow::changes_control_flow)
    {
        return None;
    }
    Some((body_start, goto_idx))
}

/// Strips a trailing `iv += 1` update from the end of a single-block body.
fn strip_trailing_iv_inc1(
    instructions: &[Instruction],
    body_start: usize,
    body_end: usize,
    iv_local: usize,
) -> Option<usize> {
    if body_end <= body_start {
        return None;
    }
    let last = body_end - 1;
    match instructions[last] {
        Instruction::Iinc(i, 1) if usize::from(i) == iv_local => return Some(last),
        Instruction::Iinc_w(i, 1) if usize::from(i) == iv_local => return Some(last),
        _ => {}
    }
    if body_end - body_start >= 4 && istore_idx(&instructions[last]) == Some(iv_local) {
        let s = body_end - 4;
        if matches!(instructions[s + 2], Instruction::Iadd) {
            let a = &instructions[s];
            let b = &instructions[s + 1];
            let ok = (iload_idx(a) == Some(iv_local) && int_const(b) == Some(1))
                || (iload_idx(b) == Some(iv_local) && int_const(a) == Some(1));
            if ok {
                return Some(s);
            }
        }
    }
    None
}

fn as_vec_node(item: SymItem, expected: VecElem, nodes: &mut Vec<VecNode>) -> Option<usize> {
    match (item, expected) {
        (SymItem::Vec(e, id), exp) if e == exp => Some(id),
        (SymItem::IntConst(c), VecElem::I32 | VecElem::I8) => {
            let id = nodes.len();
            nodes.push(VecNode::ConstI32(c));
            Some(id)
        }
        (SymItem::IntInvLocal(l), VecElem::I32 | VecElem::I8) => {
            let id = nodes.len();
            nodes.push(VecNode::InvLocal(l));
            Some(id)
        }
        _ => None,
    }
}

fn plan_simd_loop(
    emit: &EmitCtx<'_>,
    vl: &VersionedCountedLoop,
    instructions: &[Instruction],
    pc_of_ins: &[usize],
) -> Option<SimdPlan> {
    if !matches!(vl.step, LoopStep::Const(1)) {
        return None;
    }
    if vl.modified_locals.len() != 1 || !vl.modified_locals.contains(&vl.iv_local) {
        return None;
    }
    let (body_start, body_end) = single_body_range(vl, instructions, pc_of_ins)?;
    let expr_end = strip_trailing_iv_inc1(instructions, body_start, body_end, vl.iv_local)?;
    if expr_end <= body_start {
        return None;
    }

    let cp = emit.constant_pool;
    let mut nodes: Vec<VecNode> = Vec::new();
    let mut stores: Vec<VecStore> = Vec::new();
    let mut loads: Vec<(usize, i32)> = Vec::new();
    let mut stack: Vec<SymItem> = Vec::new();
    let mut active_elem: Option<VecElem> = None;

    let mut set_elem = |e: VecElem| -> Option<()> {
        match active_elem {
            None => {
                active_elem = Some(e);
                Some(())
            }
            Some(prev) if prev == e => Some(()),
            Some(_) => None,
        }
    };

    for ins_idx in body_start..expr_end {
        let ins = &instructions[ins_idx];
        let bci = pc_of_ins[ins_idx];
        if let Some(slot) = aload_idx(ins) {
            if vl.modified_locals.contains(&slot) {
                return None;
            }
            stack.push(SymItem::Arr(slot));
            continue;
        }
        if let Some(slot) = iload_idx(ins) {
            if slot == vl.iv_local {
                stack.push(SymItem::IvPlus(0));
            } else if !vl.modified_locals.contains(&slot) {
                stack.push(SymItem::IntInvLocal(slot));
            } else {
                return None;
            }
            continue;
        }
        if let Some(slot) = dload_idx(ins) {
            if vl.modified_locals.contains(&slot) {
                return None;
            }
            set_elem(VecElem::F64)?;
            let id = nodes.len();
            nodes.push(VecNode::InvLocal(slot));
            stack.push(SymItem::Vec(VecElem::F64, id));
            continue;
        }
        if let Some(slot) = fload_idx(ins) {
            if vl.modified_locals.contains(&slot) {
                return None;
            }
            set_elem(VecElem::F32)?;
            let id = nodes.len();
            nodes.push(VecNode::InvLocal(slot));
            stack.push(SymItem::Vec(VecElem::F32, id));
            continue;
        }
        if let Some(c) = int_const(ins) {
            stack.push(SymItem::IntConst(c));
            continue;
        }
        match *ins {
            Instruction::Nop => {}
            Instruction::Dconst_0 => {
                set_elem(VecElem::F64)?;
                let id = nodes.len();
                nodes.push(VecNode::ConstF64(0.0));
                stack.push(SymItem::Vec(VecElem::F64, id));
            }
            Instruction::Dconst_1 => {
                set_elem(VecElem::F64)?;
                let id = nodes.len();
                nodes.push(VecNode::ConstF64(1.0));
                stack.push(SymItem::Vec(VecElem::F64, id));
            }
            Instruction::Fconst_0 => {
                set_elem(VecElem::F32)?;
                let id = nodes.len();
                nodes.push(VecNode::ConstF32(0.0));
                stack.push(SymItem::Vec(VecElem::F32, id));
            }
            Instruction::Fconst_1 => {
                set_elem(VecElem::F32)?;
                let id = nodes.len();
                nodes.push(VecNode::ConstF32(1.0));
                stack.push(SymItem::Vec(VecElem::F32, id));
            }
            Instruction::Fconst_2 => {
                set_elem(VecElem::F32)?;
                let id = nodes.len();
                nodes.push(VecNode::ConstF32(2.0));
                stack.push(SymItem::Vec(VecElem::F32, id));
            }
            Instruction::Ldc(idx) => match cp.get(u16::from(idx)) {
                Some(Constant::Integer(v)) => stack.push(SymItem::IntConst(*v)),
                Some(Constant::Float(v)) => {
                    set_elem(VecElem::F32)?;
                    let id = nodes.len();
                    nodes.push(VecNode::ConstF32(*v));
                    stack.push(SymItem::Vec(VecElem::F32, id));
                }
                _ => return None,
            },
            Instruction::Ldc_w(idx) => match cp.get(idx) {
                Some(Constant::Integer(v)) => stack.push(SymItem::IntConst(*v)),
                Some(Constant::Float(v)) => {
                    set_elem(VecElem::F32)?;
                    let id = nodes.len();
                    nodes.push(VecNode::ConstF32(*v));
                    stack.push(SymItem::Vec(VecElem::F32, id));
                }
                _ => return None,
            },
            Instruction::Ldc2_w(idx) => match cp.get(idx) {
                Some(Constant::Double(v)) => {
                    set_elem(VecElem::F64)?;
                    let id = nodes.len();
                    nodes.push(VecNode::ConstF64(*v));
                    stack.push(SymItem::Vec(VecElem::F64, id));
                }
                _ => return None,
            },
            Instruction::Dup => {
                let top = *stack.last()?;
                if matches!(top, SymItem::Vec(VecElem::F64, _)) {
                    return None;
                }
                stack.push(top);
            }
            Instruction::Dup2 => {
                let top = *stack.last()?;
                if matches!(top, SymItem::Vec(VecElem::F64, _)) {
                    stack.push(top);
                } else {
                    let len = stack.len();
                    if len < 2 || matches!(stack[len - 2], SymItem::Vec(VecElem::F64, _)) {
                        return None;
                    }
                    let a = stack[len - 2];
                    let b = stack[len - 1];
                    stack.push(a);
                    stack.push(b);
                }
            }
            Instruction::Swap => {
                let len = stack.len();
                if len < 2
                    || matches!(stack[len - 1], SymItem::Vec(VecElem::F64, _))
                    || matches!(stack[len - 2], SymItem::Vec(VecElem::F64, _))
                {
                    return None;
                }
                stack.swap(len - 1, len - 2);
            }
            Instruction::Pop => {
                let v = stack.pop()?;
                if matches!(v, SymItem::Vec(VecElem::F64, _)) {
                    return None;
                }
            }
            Instruction::Daload
            | Instruction::Faload
            | Instruction::Iaload
            | Instruction::Baload => {
                if !vl.elided_bcis.contains(&bci) {
                    return None;
                }
                let idx_item = stack.pop()?;
                let arr_item = stack.pop()?;
                let (SymItem::Arr(arr_local), SymItem::IvPlus(off)) = (arr_item, idx_item) else {
                    return None;
                };
                let elem = match *ins {
                    Instruction::Daload => VecElem::F64,
                    Instruction::Faload => VecElem::F32,
                    Instruction::Iaload => VecElem::I32,
                    Instruction::Baload => VecElem::I8,
                    _ => return None,
                };
                set_elem(elem)?;
                let id = nodes.len();
                nodes.push(VecNode::ArrLoad { arr_local, off });
                loads.push((arr_local, off));
                stack.push(SymItem::Vec(elem, id));
            }
            Instruction::Dastore
            | Instruction::Fastore
            | Instruction::Iastore
            | Instruction::Bastore => {
                if !vl.elided_bcis.contains(&bci) {
                    return None;
                }
                let val_item = stack.pop()?;
                let idx_item = stack.pop()?;
                let arr_item = stack.pop()?;
                let (SymItem::Arr(arr_local), SymItem::IvPlus(off)) = (arr_item, idx_item) else {
                    return None;
                };
                let (elem, is_bastore) = match *ins {
                    Instruction::Dastore => (VecElem::F64, false),
                    Instruction::Fastore => (VecElem::F32, false),
                    Instruction::Iastore => (VecElem::I32, false),
                    Instruction::Bastore => (VecElem::I8, true),
                    _ => return None,
                };
                set_elem(elem)?;
                let expr = as_vec_node(val_item, elem, &mut nodes)?;
                stores.push(VecStore {
                    arr_local,
                    off,
                    expr,
                    is_bastore,
                });
            }
            Instruction::Dadd | Instruction::Dsub | Instruction::Dmul | Instruction::Ddiv => {
                set_elem(VecElem::F64)?;
                let rhs = as_vec_node(stack.pop()?, VecElem::F64, &mut nodes)?;
                let lhs = as_vec_node(stack.pop()?, VecElem::F64, &mut nodes)?;
                let op = match *ins {
                    Instruction::Dadd => VecBinOp::Add,
                    Instruction::Dsub => VecBinOp::Sub,
                    Instruction::Dmul => VecBinOp::Mul,
                    Instruction::Ddiv => VecBinOp::Div,
                    _ => return None,
                };
                let id = nodes.len();
                nodes.push(VecNode::Binary(op, lhs, rhs));
                stack.push(SymItem::Vec(VecElem::F64, id));
            }
            Instruction::Dneg => {
                set_elem(VecElem::F64)?;
                let a = as_vec_node(stack.pop()?, VecElem::F64, &mut nodes)?;
                let id = nodes.len();
                nodes.push(VecNode::Unary(VecUnOp::Neg, a));
                stack.push(SymItem::Vec(VecElem::F64, id));
            }
            Instruction::Fadd | Instruction::Fsub | Instruction::Fmul | Instruction::Fdiv => {
                set_elem(VecElem::F32)?;
                let rhs = as_vec_node(stack.pop()?, VecElem::F32, &mut nodes)?;
                let lhs = as_vec_node(stack.pop()?, VecElem::F32, &mut nodes)?;
                let op = match *ins {
                    Instruction::Fadd => VecBinOp::Add,
                    Instruction::Fsub => VecBinOp::Sub,
                    Instruction::Fmul => VecBinOp::Mul,
                    Instruction::Fdiv => VecBinOp::Div,
                    _ => return None,
                };
                let id = nodes.len();
                nodes.push(VecNode::Binary(op, lhs, rhs));
                stack.push(SymItem::Vec(VecElem::F32, id));
            }
            Instruction::Fneg => {
                set_elem(VecElem::F32)?;
                let a = as_vec_node(stack.pop()?, VecElem::F32, &mut nodes)?;
                let id = nodes.len();
                nodes.push(VecNode::Unary(VecUnOp::Neg, a));
                stack.push(SymItem::Vec(VecElem::F32, id));
            }
            Instruction::Iadd => {
                let rhs = stack.pop()?;
                let lhs = stack.pop()?;
                match (lhs, rhs) {
                    (SymItem::IvPlus(o), SymItem::IntConst(c))
                    | (SymItem::IntConst(c), SymItem::IvPlus(o)) => {
                        let sum = o.checked_add(c)?;
                        stack.push(SymItem::IvPlus(sum));
                    }
                    _ => {
                        set_elem(VecElem::I32)?;
                        let l = as_vec_node(lhs, VecElem::I32, &mut nodes)?;
                        let r = as_vec_node(rhs, VecElem::I32, &mut nodes)?;
                        let id = nodes.len();
                        nodes.push(VecNode::Binary(VecBinOp::Add, l, r));
                        stack.push(SymItem::Vec(VecElem::I32, id));
                    }
                }
            }
            Instruction::Isub => {
                let rhs = stack.pop()?;
                let lhs = stack.pop()?;
                if let (SymItem::IvPlus(o), SymItem::IntConst(c)) = (lhs, rhs) {
                    let diff = o.checked_sub(c)?;
                    stack.push(SymItem::IvPlus(diff));
                } else {
                    set_elem(VecElem::I32)?;
                    let l = as_vec_node(lhs, VecElem::I32, &mut nodes)?;
                    let r = as_vec_node(rhs, VecElem::I32, &mut nodes)?;
                    let id = nodes.len();
                    nodes.push(VecNode::Binary(VecBinOp::Sub, l, r));
                    stack.push(SymItem::Vec(VecElem::I32, id));
                }
            }
            Instruction::Imul | Instruction::Iand | Instruction::Ior | Instruction::Ixor => {
                set_elem(VecElem::I32)?;
                let rhs = as_vec_node(stack.pop()?, VecElem::I32, &mut nodes)?;
                let lhs = as_vec_node(stack.pop()?, VecElem::I32, &mut nodes)?;
                let op = match *ins {
                    Instruction::Imul => VecBinOp::Mul,
                    Instruction::Iand => VecBinOp::And,
                    Instruction::Ior => VecBinOp::Or,
                    Instruction::Ixor => VecBinOp::Xor,
                    _ => return None,
                };
                let id = nodes.len();
                nodes.push(VecNode::Binary(op, lhs, rhs));
                stack.push(SymItem::Vec(VecElem::I32, id));
            }
            Instruction::Ineg => {
                set_elem(VecElem::I32)?;
                let a = as_vec_node(stack.pop()?, VecElem::I32, &mut nodes)?;
                let id = nodes.len();
                nodes.push(VecNode::Unary(VecUnOp::Neg, a));
                stack.push(SymItem::Vec(VecElem::I32, id));
            }
            _ => return None,
        }
    }

    if !stack.is_empty() || stores.is_empty() || stores.len() > 2 {
        return None;
    }
    let elem = active_elem?;

    // Check aliasing / loop-carried dependencies across all loads and stores.
    let mut alias_checks: Vec<(usize, usize)> = Vec::new();
    let mut add_alias = |a: usize, b: usize| {
        let pair = if a < b { (a, b) } else { (b, a) };
        if !alias_checks.contains(&pair) {
            alias_checks.push(pair);
        }
    };
    for st in &stores {
        for &(ld_arr, ld_off) in &loads {
            if st.arr_local == ld_arr {
                if st.off != ld_off {
                    return None;
                }
            } else if stores.len() > 1 || st.off != ld_off {
                add_alias(st.arr_local, ld_arr);
            }
        }
    }
    if stores.len() == 2 {
        let s0 = stores[0];
        let s1 = stores[1];
        if s0.arr_local == s1.arr_local {
            if s0.off != s1.off {
                return None;
            }
        } else {
            add_alias(s0.arr_local, s1.arr_local);
        }
    }

    Some(SimdPlan {
        elem,
        nodes,
        stores,
        alias_checks,
    })
}

fn emit_simd_group(
    builder: &mut FunctionBuilder<'_>,
    plan: &SimdPlan,
    hoisted_nodes: &[Option<Value>],
    hoisted_bases: &AHashMap<(usize, i32), Value>,
    bastore_masks: &[Option<Value>],
    byte_off: Value,
    extra_disp: i32,
) {
    let vec_ty = plan.elem.vec_type();
    let mut vals: Vec<Value> = Vec::with_capacity(plan.nodes.len());
    for (idx, node) in plan.nodes.iter().enumerate() {
        if let Some(hv) = hoisted_nodes[idx] {
            vals.push(hv);
            continue;
        }
        let v = match *node {
            VecNode::ArrLoad { arr_local, off } => {
                let base = hoisted_bases[&(arr_local, off)];
                let addr = builder.ins().iadd(base, byte_off);
                builder
                    .ins()
                    .load(vec_ty, MemFlagsData::trusted(), addr, extra_disp)
            }
            VecNode::Unary(VecUnOp::Neg, a) => match plan.elem {
                VecElem::F64 | VecElem::F32 => builder.ins().fneg(vals[a]),
                VecElem::I32 | VecElem::I8 => builder.ins().ineg(vals[a]),
            },
            VecNode::Binary(op, l, r) => {
                let lv = vals[l];
                let rv = vals[r];
                match (plan.elem, op) {
                    (VecElem::F64 | VecElem::F32, VecBinOp::Add) => builder.ins().fadd(lv, rv),
                    (VecElem::F64 | VecElem::F32, VecBinOp::Sub) => builder.ins().fsub(lv, rv),
                    (VecElem::F64 | VecElem::F32, VecBinOp::Mul) => builder.ins().fmul(lv, rv),
                    (_, VecBinOp::Div) => builder.ins().fdiv(lv, rv),
                    (_, VecBinOp::Add) => builder.ins().iadd(lv, rv),
                    (_, VecBinOp::Sub) => builder.ins().isub(lv, rv),
                    (_, VecBinOp::Mul) => builder.ins().imul(lv, rv),
                    (_, VecBinOp::And) => builder.ins().band(lv, rv),
                    (_, VecBinOp::Or) => builder.ins().bor(lv, rv),
                    (_, VecBinOp::Xor) => builder.ins().bxor(lv, rv),
                }
            }
            VecNode::ConstF64(_)
            | VecNode::ConstF32(_)
            | VecNode::ConstI32(_)
            | VecNode::InvLocal(_) => {
                // Always pre-hoisted in `hoisted_nodes`.
                vals[0]
            }
        };
        vals.push(v);
    }

    for (si, st) in plan.stores.iter().enumerate() {
        let mut stored = vals[st.expr];
        if let Some(mask_v) = bastore_masks[si] {
            stored = builder.ins().band(stored, mask_v);
        }
        let base = hoisted_bases[&(st.arr_local, st.off)];
        let addr = builder.ins().iadd(base, byte_off);
        builder
            .ins()
            .store(MemFlagsData::trusted(), stored, addr, extra_disp);
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "SIMD counted-loop emitter builds pre-loop hoisting, 2x vector loop, 1x tail, and safepoints"
)]
fn try_emit_simd_loop(
    emit: &EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    vl: &VersionedCountedLoop,
    fast_dom_facts: &ImmutableFacts,
    pending_safepoints: &mut Vec<PendingSafepoint>,
    instructions: &[Instruction],
    pc_of_ins: &[usize],
    entry_block: Block,
    fast_header: Block,
    max_iv64: Value,
) -> Result<bool> {
    if !vl
        .guarded_arrays
        .iter()
        .all(|g| g.iv_scale == 1 && g.inv_count == 0)
    {
        return Ok(false);
    }
    let Some(plan) = plan_simd_loop(emit, vl, instructions, pc_of_ins) else {
        return Ok(false);
    };
    builder.switch_to_block(entry_block);

    for &(a_loc, b_loc) in &plan.alias_checks {
        let a_ptr = locals.get_object(builder, a_loc)?;
        let b_ptr = locals.get_object(builder, b_loc)?;
        let neq = builder.ins().icmp(IntCC::NotEqual, a_ptr, b_ptr);
        let ok_blk = builder.create_block();
        builder.ins().brif(neq, ok_blk, &[], fast_header, &[]);
        builder.switch_to_block(ok_blk);
    }

    let vec_ty = plan.elem.vec_type();
    let lanes = plan.elem.lanes();
    let shift = plan.elem.elem_shift();
    let hdr_size = i64::from(emit.heap.header_size);

    // Pre-hoist splatted constants and invariant locals once before the loop.
    let mut hoisted_nodes: Vec<Option<Value>> = Vec::with_capacity(plan.nodes.len());
    for node in &plan.nodes {
        let hv = match *node {
            VecNode::ConstF64(c) => {
                let s = builder.ins().f64const(c);
                Some(builder.ins().splat(vec_ty, s))
            }
            VecNode::ConstF32(c) => {
                let s = builder.ins().f32const(c);
                Some(builder.ins().splat(vec_ty, s))
            }
            VecNode::ConstI32(c) => {
                let s = match plan.elem {
                    VecElem::I8 => builder.ins().iconst(types::I8, i64::from(c & 0xFF)),
                    _ => builder.ins().iconst(types::I32, i64::from(c)),
                };
                Some(builder.ins().splat(vec_ty, s))
            }
            VecNode::InvLocal(slot) => {
                let s = match plan.elem {
                    VecElem::F64 => locals.get_double(builder, slot)?,
                    VecElem::F32 => locals.get_float(builder, slot)?,
                    VecElem::I32 => locals.get_int(builder, slot)?,
                    VecElem::I8 => {
                        let v32 = locals.get_int(builder, slot)?;
                        builder.ins().ireduce(types::I8, v32)
                    }
                };
                Some(builder.ins().splat(vec_ty, s))
            }
            VecNode::ArrLoad { .. } | VecNode::Unary(_, _) | VecNode::Binary(_, _, _) => None,
        };
        hoisted_nodes.push(hv);
    }

    // Pre-hoist `arr + header_size + (off << elem_shift)` for every referenced array base.
    let mut hoisted_bases: AHashMap<(usize, i32), Value> = AHashMap::default();
    let mut register_base =
        |builder: &mut FunctionBuilder<'_>, arr_local: usize, off: i32| -> Result<()> {
            if hoisted_bases.contains_key(&(arr_local, off)) {
                return Ok(());
            }
            let arr = locals.get_object(builder, arr_local)?;
            let disp = hdr_size + (i64::from(off) << shift);
            let base = builder.ins().iadd_imm_s(arr, disp);
            hoisted_bases.insert((arr_local, off), base);
            Ok(())
        };
    for node in &plan.nodes {
        if let VecNode::ArrLoad { arr_local, off } = *node {
            register_base(builder, arr_local, off)?;
        }
    }
    for st in &plan.stores {
        register_base(builder, st.arr_local, st.off)?;
    }

    // For `bastore` stores, hoist the JVMS boolean[] `& 1` mask vector once before the loop.
    let mut bastore_masks: Vec<Option<Value>> = Vec::with_capacity(plan.stores.len());
    for st in &plan.stores {
        if !st.is_bastore {
            bastore_masks.push(None);
            continue;
        }
        if matches!(plan.nodes[st.expr], VecNode::ConstI32(0 | 1)) {
            bastore_masks.push(None);
            continue;
        }
        let arr = locals.get_object(builder, st.arr_local)?;
        let mask_v = match fast_dom_facts.known_type_id.get(&arr).copied() {
            Some(tid) if tid == emit.heap.type_id_byte_array => None,
            Some(tid) if tid == emit.heap.type_id_boolean_array => {
                let one = builder.ins().iconst(types::I8, 1);
                Some(builder.ins().splat(types::I8X16, one))
            }
            _ => {
                let tid = builder.ins().load(
                    types::I32,
                    MemFlagsData::trusted().with_readonly(true),
                    arr,
                    emit.heap.type_id_offset as i32,
                );
                let is_bool = builder.ins().icmp_imm_s(
                    IntCC::Equal,
                    tid,
                    i64::from(emit.heap.type_id_boolean_array),
                );
                let one = builder.ins().iconst(types::I8, 1);
                let all_ones = builder.ins().iconst(types::I8, -1);
                let mask_lane = builder.ins().select(is_bool, one, all_ones);
                Some(builder.ins().splat(types::I8X16, mask_lane))
            }
        };
        bastore_masks.push(mask_v);
    }

    let init_iv = locals.get_int(builder, vl.iv_local)?;
    let init_iv64 = builder.ins().sextend(types::I64, init_iv);
    let end64 = builder.ins().iadd_imm_s(max_iv64, 1);
    let vec2_end64 = builder.ins().iadd_imm_s(end64, -(2 * lanes));
    let vec1_end64 = builder.ins().iadd_imm_s(end64, -lanes);

    let vec2_body = builder.create_block();
    let vec2_sp = builder.create_block();
    let vec1_check = builder.create_block();
    let vec1_body = builder.create_block();
    let tail_handoff = builder.create_block();
    builder.append_block_param(vec2_body, types::I64);
    builder.append_block_param(vec2_sp, types::I64);
    builder.append_block_param(vec1_check, types::I64);
    builder.append_block_param(vec1_body, types::I64);
    builder.append_block_param(tail_handoff, types::I64);

    pending_safepoints.push(PendingSafepoint {
        trampoline: vec2_sp,
        target_pc: vl.header_pc,
        real_block: vec2_body,
        stack_param_count: 1,
        ref_param_indices: Vec::new(),
    });

    let can2 = builder
        .ins()
        .icmp(IntCC::SignedLessThanOrEqual, init_iv64, vec2_end64);
    builder.ins().brif(
        can2,
        vec2_body,
        &[BlockArg::Value(init_iv64)],
        vec1_check,
        &[BlockArg::Value(init_iv64)],
    );

    // 2× unrolled 128-bit SIMD main loop (32 bytes / iteration).
    builder.switch_to_block(vec2_body);
    let cur_iv64 = builder.block_params(vec2_body)[0];
    let byte_off = if shift == 0 {
        cur_iv64
    } else {
        builder.ins().ishl_imm_s(cur_iv64, shift)
    };
    emit_simd_group(
        builder,
        &plan,
        &hoisted_nodes,
        &hoisted_bases,
        &bastore_masks,
        byte_off,
        0,
    );
    emit_simd_group(
        builder,
        &plan,
        &hoisted_nodes,
        &hoisted_bases,
        &bastore_masks,
        byte_off,
        16,
    );
    let next_iv64 = builder.ins().iadd_imm_s(cur_iv64, 2 * lanes);
    let more2 = builder
        .ins()
        .icmp(IntCC::SignedLessThanOrEqual, next_iv64, vec2_end64);
    builder.ins().brif(
        more2,
        vec2_sp,
        &[BlockArg::Value(next_iv64)],
        vec1_check,
        &[BlockArg::Value(next_iv64)],
    );

    // Optional single 128-bit SIMD cleanup vector (16 bytes).
    builder.switch_to_block(vec1_check);
    let v1_iv64 = builder.block_params(vec1_check)[0];
    let has1 = builder
        .ins()
        .icmp(IntCC::SignedLessThanOrEqual, v1_iv64, vec1_end64);
    builder.ins().brif(
        has1,
        vec1_body,
        &[BlockArg::Value(v1_iv64)],
        tail_handoff,
        &[BlockArg::Value(v1_iv64)],
    );

    builder.switch_to_block(vec1_body);
    let v1_cur = builder.block_params(vec1_body)[0];
    let v1_off = if shift == 0 {
        v1_cur
    } else {
        builder.ins().ishl_imm_s(v1_cur, shift)
    };
    emit_simd_group(
        builder,
        &plan,
        &hoisted_nodes,
        &hoisted_bases,
        &bastore_masks,
        v1_off,
        0,
    );
    let v1_next = builder.ins().iadd_imm_s(v1_cur, lanes);
    builder
        .ins()
        .jump(tail_handoff, &[BlockArg::Value(v1_next)]);

    // Hand off remaining `0..(lanes - 1)` elements to the existing RCE scalar loop `fast_header`.
    builder.switch_to_block(tail_handoff);
    let final_iv64 = builder.block_params(tail_handoff)[0];
    let final_iv32 = builder.ins().ireduce(types::I32, final_iv64);
    locals.set_int(builder, vl.iv_local, final_iv32)?;
    builder.ins().jump(fast_header, &[]);

    Ok(true)
}

#[expect(
    clippy::too_many_arguments,
    reason = "4x scalar unroller replays the RCE body block 4 times with hoisted dominator facts"
)]
fn try_emit_unrolled4_loop(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    stack_capacity: u16,
    vl: &VersionedCountedLoop,
    fast_dom_facts: &ImmutableFacts,
    fast_working_blocks: &AHashMap<usize, Block>,
    pending_safepoints: &mut Vec<PendingSafepoint>,
    instructions: &[Instruction],
    pc_of_ins: &[usize],
    entry_block: Block,
    fast_header: Block,
    max_iv64: Value,
) -> Result<bool> {
    let Some((body_start, body_end)) = single_body_range(vl, instructions, pc_of_ins) else {
        return Ok(false);
    };
    let body_len = body_end - body_start;
    if body_len == 0 || body_len > MAX_UNROLL2_BODY_INSNS {
        return Ok(false);
    }
    let unroll_factor: usize = if body_len <= MAX_UNROLL4_BODY_INSNS {
        4
    } else {
        2
    };
    if instructions[body_start..body_end].iter().any(|ins| {
        matches!(
            ins,
            Instruction::Idiv | Instruction::Irem | Instruction::Ldiv | Instruction::Lrem
        )
    }) {
        return Ok(false);
    }

    builder.switch_to_block(entry_block);
    let step_mult = (unroll_factor - 1) as i64;
    let step_span64 = match vl.step {
        LoopStep::Const(s) => builder.ins().iconst(types::I64, i64::from(s) * step_mult),
        LoopStep::Local(step_l) => {
            let s32 = locals.get_int(builder, step_l)?;
            let s64 = builder.ins().sextend(types::I64, s32);
            if step_mult == 1 {
                s64
            } else {
                builder.ins().imul_imm_s(s64, step_mult)
            }
        }
        LoopStep::ScaledLocal { scale, local } => {
            let s32 = locals.get_int(builder, local)?;
            let s64 = builder.ins().sextend(types::I64, s32);
            builder.ins().imul_imm_s(s64, i64::from(scale) * step_mult)
        }
    };
    let unroll_limit64 = builder.ins().isub(max_iv64, step_span64);
    let init_iv = locals.get_int(builder, vl.iv_local)?;
    let init_iv64 = builder.ins().sextend(types::I64, init_iv);
    let can_unroll = builder
        .ins()
        .icmp(IntCC::SignedLessThanOrEqual, init_iv64, unroll_limit64);

    let unroll_body = builder.create_block();
    let unroll_sp = builder.create_block();
    pending_safepoints.push(PendingSafepoint {
        trampoline: unroll_sp,
        target_pc: vl.header_pc,
        real_block: unroll_body,
        stack_param_count: 0,
        ref_param_indices: Vec::new(),
    });
    builder
        .ins()
        .brif(can_unroll, unroll_body, &[], fast_header, &[]);

    builder.switch_to_block(unroll_body);
    emit.barrier_elision.restore_from_dominator(fast_dom_facts);
    emit.in_cold_bytecode = false;
    emit.in_throw_only_bytecode = false;
    emit.rce_elided_bcis.clone_from(&vl.elided_bcis);

    let mut unroll_stack = OperandStack::with_capacity_and_ptr(stack_capacity, emit.ptr_type);
    for _ in 0..unroll_factor {
        for ins_idx in body_start..body_end {
            emit_instruction(
                emit,
                builder,
                fast_working_blocks,
                locals,
                &mut unroll_stack,
                pc_of_ins[ins_idx],
                &instructions[ins_idx],
            )?;
        }
    }
    emit.rce_elided_bcis.clear();

    let next_iv = locals.get_int(builder, vl.iv_local)?;
    let next_iv64 = builder.ins().sextend(types::I64, next_iv);
    let more_unroll = builder
        .ins()
        .icmp(IntCC::SignedLessThanOrEqual, next_iv64, unroll_limit64);
    builder
        .ins()
        .brif(more_unroll, unroll_sp, &[], fast_header, &[]);

    Ok(true)
}

/// Attempts to emit a SIMD-vectorized (2× 128-bit) or 4× scalar-unrolled fast counted loop
/// starting at `entry_block` and handing off tail elements to `fast_header`. Returns `true` if
/// `entry_block` was populated and terminated; returns `false` if `entry_block` was untouched.
#[expect(
    clippy::too_many_arguments,
    reason = "loop optimizer coordinates SIMD/unrolled lowering with guard bounds and safepoints"
)]
pub(super) fn try_emit_optimized_counted_loop(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    stack_capacity: u16,
    vl: &VersionedCountedLoop,
    fast_dom_facts: &ImmutableFacts,
    fast_working_blocks: &AHashMap<usize, Block>,
    pending_safepoints: &mut Vec<PendingSafepoint>,
    instructions: &[Instruction],
    pc_of_ins: &[usize],
    entry_block: Block,
    fast_header: Block,
    max_iv64: Value,
) -> Result<bool> {
    if emit.abi.is_wasm32 || !(emit.isa.name() == "x64" || emit.isa.name() == "aarch64") {
        return Ok(false);
    }
    if try_emit_simd_loop(
        emit,
        builder,
        locals,
        vl,
        fast_dom_facts,
        pending_safepoints,
        instructions,
        pc_of_ins,
        entry_block,
        fast_header,
        max_iv64,
    )? {
        return Ok(true);
    }
    try_emit_unrolled4_loop(
        emit,
        builder,
        locals,
        stack_capacity,
        vl,
        fast_dom_facts,
        fast_working_blocks,
        pending_safepoints,
        instructions,
        pc_of_ins,
        entry_block,
        fast_header,
        max_iv64,
    )
}
