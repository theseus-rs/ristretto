//! Cranelift CLIF-to-[`Ppc64VCode`] lowering pass.
//!
//! Lowers post-`egraph_pass` + `optimize_shared_clif` Cranelift IR into virtual-register
//! `PowerPC64` instructions with:
//! - Automatic critical-edge splitting for [`regalloc2`] compliance
//! - Hardware little-endian byte-reversed load/store fusion (`lhbrx`, `lwbrx`, `sthbrx`, `stwbrx`)
//! - Fused compare-and-branch (`cmp*` + `bc` with Cell PPE static branch prediction hints)
//! - Native Power ISA 2.02 + VMX/`AltiVec` 128-bit SIMD lowering

#![expect(
    clippy::cast_possible_truncation,
    clippy::indexing_slicing,
    clippy::too_many_lines,
    reason = "CLIF-to-PPC64 lowering manipulates dense indexed IR tables and exact integer bit widths"
)]

use super::regs::{FLOAT_ARG_REGS, Fpr, Gpr, INT_ARG_REGS, VEC_ARG_REGS, Vr};
use super::vcode::{
    AluBinOp, AluImmOp, AluUnOp, AtomicOrdering, AtomicRmwKind, BlockInfo, CallTargetKind,
    FloatCmpKind, FpBinOp, FpUnOp, IntCmpKind, LoadKind, Ppc64Inst, Ppc64VCode, StackSlotInfo,
    StoreKind, VecBinOp, VecLane, VecShiftOp, VecUnOp,
};
use crate::Error::InternalError;
use crate::Result;
use crate::fast::arena::SELF_CALL_NAMESPACE;
use ahash::{AHashMap, AHashSet};
use cranelift::codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift::codegen::ir::{
    self, AbiParam, ArgumentExtension, AtomicRmwOp, BlockArg, BlockCall, ExternalName, Function,
    InstructionData, Opcode, Type, ValueDef, types,
};
use regalloc2::{Block as RaBlock, Operand, PReg, RegClass, VReg};

/// Maps a CLIF type to its [`regalloc2::RegClass`].
fn type_reg_class(ty: Type) -> RegClass {
    if ty.is_vector() {
        RegClass::Vector
    } else if ty.is_float() {
        RegClass::Float
    } else {
        RegClass::Int
    }
}

/// Maps a 128-bit vector CLIF type to [`VecLane`].
fn type_vec_lane(ty: Type) -> Result<VecLane> {
    match ty {
        types::I8X16 => Ok(VecLane::I8x16),
        types::I16X8 => Ok(VecLane::I16x8),
        types::I32X4 => Ok(VecLane::I32x4),
        types::I64X2 => Ok(VecLane::I64x2),
        types::F32X4 => Ok(VecLane::F32x4),
        types::F64X2 => Ok(VecLane::F64x2),
        _ => Err(InternalError(format!(
            "ppc64 backend: unsupported vector type {ty}"
        ))),
    }
}

/// Maps Cranelift [`IntCC`] to [`IntCmpKind`].
const fn map_int_cc(cc: IntCC) -> IntCmpKind {
    match cc {
        IntCC::Equal => IntCmpKind::Eq,
        IntCC::NotEqual => IntCmpKind::Ne,
        IntCC::SignedLessThan => IntCmpKind::Slt,
        IntCC::SignedLessThanOrEqual => IntCmpKind::Sle,
        IntCC::SignedGreaterThan => IntCmpKind::Sgt,
        IntCC::SignedGreaterThanOrEqual => IntCmpKind::Sge,
        IntCC::UnsignedLessThan => IntCmpKind::Ult,
        IntCC::UnsignedLessThanOrEqual => IntCmpKind::Ule,
        IntCC::UnsignedGreaterThan => IntCmpKind::Ugt,
        IntCC::UnsignedGreaterThanOrEqual => IntCmpKind::Uge,
    }
}

/// Maps Cranelift [`FloatCC`] to [`FloatCmpKind`].
const fn map_float_cc(cc: FloatCC) -> FloatCmpKind {
    match cc {
        FloatCC::Equal => FloatCmpKind::Equal,
        FloatCC::NotEqual => FloatCmpKind::NotEqual,
        FloatCC::LessThan => FloatCmpKind::LessThan,
        FloatCC::LessThanOrEqual => FloatCmpKind::LessThanOrEqual,
        FloatCC::GreaterThan => FloatCmpKind::GreaterThan,
        FloatCC::GreaterThanOrEqual => FloatCmpKind::GreaterThanOrEqual,
        FloatCC::Ordered => FloatCmpKind::Ordered,
        FloatCC::Unordered => FloatCmpKind::Unordered,
        FloatCC::UnorderedOrEqual => FloatCmpKind::UnorderedOrEqual,
        FloatCC::UnorderedOrLessThan => FloatCmpKind::UnorderedOrLessThan,
        FloatCC::UnorderedOrLessThanOrEqual => FloatCmpKind::UnorderedOrLessThanOrEqual,
        FloatCC::UnorderedOrGreaterThan => FloatCmpKind::UnorderedOrGreaterThan,
        FloatCC::UnorderedOrGreaterThanOrEqual => FloatCmpKind::UnorderedOrGreaterThanOrEqual,
        FloatCC::OrderedNotEqual => FloatCmpKind::OrderedNotEqual,
    }
}

/// Extracts concrete [`ir::Value`]s passed to a [`BlockCall`].
fn block_call_values(func: &Function, bc: BlockCall) -> Vec<ir::Value> {
    bc.args(&func.dfg.value_lists)
        .filter_map(|arg| match arg {
            BlockArg::Value(v) => Some(v),
            BlockArg::TryCallRet(_) | BlockArg::TryCallExn(_) => None,
        })
        .collect()
}

/// Counts value uses across reachable CLIF blocks to drive single-use fusion (`bswap`+load/store,
/// `icmp`+`brif`).
fn count_value_uses(func: &Function, reachable: &[ir::Block]) -> AHashMap<ir::Value, u32> {
    let mut counts: AHashMap<ir::Value, u32> = AHashMap::with_capacity(func.dfg.num_values());
    let mut bump = |v: ir::Value| {
        let v = func.dfg.resolve_aliases(v);
        *counts.entry(v).or_insert(0) += 1;
    };
    for &blk in reachable {
        for inst in func.layout.block_insts(blk) {
            for &arg in func.dfg.inst_args(inst) {
                bump(arg);
            }
            match func.dfg.insts[inst] {
                InstructionData::Jump { destination, .. } => {
                    for v in block_call_values(func, destination) {
                        bump(v);
                    }
                }
                InstructionData::Brif { blocks, .. } => {
                    for bc in blocks {
                        for v in block_call_values(func, bc) {
                            bump(v);
                        }
                    }
                }
                InstructionData::BranchTable { table, .. } => {
                    let jt = &func.stencil.dfg.jump_tables[table];
                    for v in block_call_values(func, jt.default_block()) {
                        bump(v);
                    }
                    for &bc in jt.as_slice() {
                        for v in block_call_values(func, bc) {
                            bump(v);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    counts
}

/// Collects reachable CLIF blocks starting from `entry_block` in layout order.
fn collect_reachable_blocks(func: &Function) -> Vec<ir::Block> {
    let Some(entry) = func.layout.entry_block() else {
        return Vec::new();
    };
    let mut visited = AHashSet::new();
    let mut worklist = vec![entry];
    visited.insert(entry);
    while let Some(blk) = worklist.pop() {
        if let Some(term) = func.layout.last_inst(blk) {
            let mut visit_succ = |bc: BlockCall| {
                let target = bc.block(&func.dfg.value_lists);
                if visited.insert(target) {
                    worklist.push(target);
                }
            };
            match func.dfg.insts[term] {
                InstructionData::Jump { destination, .. } => visit_succ(destination),
                InstructionData::Brif { blocks, .. } => {
                    visit_succ(blocks[0]);
                    visit_succ(blocks[1]);
                }
                InstructionData::BranchTable { table, .. } => {
                    let jt = &func.stencil.dfg.jump_tables[table];
                    visit_succ(jt.default_block());
                    for &bc in jt.as_slice() {
                        visit_succ(bc);
                    }
                }
                _ => {}
            }
        }
    }
    // Keep layout order (entry block guaranteed first).
    let mut out = Vec::with_capacity(visited.len());
    out.push(entry);
    for blk in func.layout.blocks() {
        if blk != entry && visited.contains(&blk) {
            out.push(blk);
        }
    }
    out
}

/// Stateful CLIF-to-[`Ppc64VCode`] lowerer.
struct Lowerer<'a> {
    func: &'a Function,
    vcode: Ppc64VCode,
    val_vreg: AHashMap<ir::Value, VReg>,
    blk_map: AHashMap<ir::Block, RaBlock>,
    slot_map: AHashMap<ir::StackSlot, u32>,
    use_counts: AHashMap<ir::Value, u32>,
    /// Instructions skipped because their result was fused into a consumer (`bswap` or `brif`).
    fused_insts: AHashSet<ir::Inst>,
    /// Pending trampoline blocks created to split critical edges.
    trampolines: Vec<(RaBlock, RaBlock, Vec<VReg>, bool)>,
    /// Pre-counted CLIF predecessor counts per target CLIF block.
    clif_pred_counts: AHashMap<ir::Block, usize>,
    /// Block layout index for backward-edge branch prediction heuristics.
    blk_order: AHashMap<ir::Block, usize>,
}

impl<'a> Lowerer<'a> {
    fn new(func: &'a Function, reachable: &[ir::Block]) -> Self {
        let mut stack_slots = Vec::with_capacity(func.sized_stack_slots.len());
        let mut slot_map = AHashMap::with_capacity(func.sized_stack_slots.len());
        for (slot, data) in &func.sized_stack_slots {
            let idx = u32::try_from(stack_slots.len()).unwrap_or(u32::MAX);
            slot_map.insert(slot, idx);
            stack_slots.push(StackSlotInfo {
                size: data.size,
                align_shift: data.align_shift,
            });
        }

        let mut vcode = Ppc64VCode::new(stack_slots);
        let mut blk_map = AHashMap::with_capacity(reachable.len());
        let mut blk_order = AHashMap::with_capacity(reachable.len());
        for (idx, &blk) in reachable.iter().enumerate() {
            let ra_blk = RaBlock::new(idx);
            blk_map.insert(blk, ra_blk);
            blk_order.insert(blk, idx);
            vcode.blocks.push(BlockInfo {
                is_cold: func.layout.is_cold(blk),
                ..BlockInfo::default()
            });
        }

        // Count total outgoing edges targeting each CLIF block so we know which edges are critical.
        let mut clif_pred_counts: AHashMap<ir::Block, usize> =
            AHashMap::with_capacity(reachable.len());
        for &blk in reachable {
            if let Some(term) = func.layout.last_inst(blk) {
                match func.dfg.insts[term] {
                    InstructionData::Jump { destination, .. } => {
                        *clif_pred_counts
                            .entry(destination.block(&func.dfg.value_lists))
                            .or_insert(0) += 1;
                    }
                    InstructionData::Brif { blocks, .. } => {
                        for bc in blocks {
                            *clif_pred_counts
                                .entry(bc.block(&func.dfg.value_lists))
                                .or_insert(0) += 1;
                        }
                    }
                    InstructionData::BranchTable { table, .. } => {
                        let jt = &func.stencil.dfg.jump_tables[table];
                        let mut uniq = AHashSet::new();
                        uniq.insert(jt.default_block().block(&func.dfg.value_lists));
                        for &bc in jt.as_slice() {
                            uniq.insert(bc.block(&func.dfg.value_lists));
                        }
                        for target in uniq {
                            *clif_pred_counts.entry(target).or_insert(0) += 1;
                        }
                    }
                    _ => {}
                }
            }
        }

        let use_counts = count_value_uses(func, reachable);
        let mut lowerer = Self {
            func,
            vcode,
            val_vreg: AHashMap::with_capacity(func.dfg.num_values()),
            blk_map,
            slot_map,
            use_counts,
            fused_insts: AHashSet::new(),
            trampolines: Vec::new(),
            clif_pred_counts,
            blk_order,
        };

        // Pre-allocate VRegs for all block parameters (non-entry blocks expose them to regalloc2).
        for (idx, &blk) in reachable.iter().enumerate() {
            let params = func.dfg.block_params(blk);
            let mut ra_params = Vec::with_capacity(params.len());
            for &val in params {
                let ty = func.dfg.value_type(val);
                let vreg = lowerer.vcode.alloc_vreg(type_reg_class(ty));
                lowerer.val_vreg.insert(val, vreg);
                ra_params.push(vreg);
            }
            if idx != 0 {
                lowerer.vcode.blocks[idx].params = ra_params;
            }
        }

        lowerer
    }

    #[inline]
    fn resolve(&self, v: ir::Value) -> ir::Value {
        self.func.dfg.resolve_aliases(v)
    }

    #[inline]
    fn val_type(&self, v: ir::Value) -> Type {
        self.func.dfg.value_type(self.resolve(v))
    }

    #[inline]
    fn vreg_of(&mut self, v: ir::Value) -> VReg {
        let v = self.resolve(v);
        if let Some(&vr) = self.val_vreg.get(&v) {
            return vr;
        }
        let ty = self.func.dfg.value_type(v);
        let vr = self.vcode.alloc_vreg(type_reg_class(ty));
        self.val_vreg.insert(v, vr);
        vr
    }

    #[inline]
    fn single_use(&self, v: ir::Value) -> bool {
        let v = self.resolve(v);
        self.use_counts.get(&v).copied().unwrap_or(0) == 1
    }

    /// Returns `(def_inst, imm)` when `v` is produced by an `iconst` instruction.
    fn const_int_def(&self, v: ir::Value) -> Option<(ir::Inst, i64)> {
        let v = self.resolve(v);
        if let ValueDef::Result(def_inst, 0) = self.func.dfg.value_def(v)
            && let InstructionData::UnaryImm {
                opcode: Opcode::Iconst,
                imm,
            } = self.func.dfg.insts[def_inst]
        {
            return Some((def_inst, imm.bits()));
        }
        None
    }

    /// Returns `(def_inst, slot_index, slot_offset)` when `v` is a `stack_addr` instruction.
    fn stack_addr_def(&self, v: ir::Value) -> Option<(ir::Inst, u32, i32)> {
        let v = self.resolve(v);
        if let ValueDef::Result(def_inst, 0) = self.func.dfg.value_def(v)
            && let InstructionData::StackAddr {
                stack_slot, offset, ..
            } = self.func.dfg.insts[def_inst]
            && let Some(&slot_index) = self.slot_map.get(&stack_slot)
        {
            return Some((def_inst, slot_index, i32::from(offset)));
        }
        None
    }

    /// Returns `(def_inst, base, index)` when `v` is a 64-bit `iadd(base, index)` instruction
    /// whose RHS is not an `iconst` (so fusing into PowerPC indexed memory ops eliminates `add`).
    fn iadd_reg_def(&self, v: ir::Value) -> Option<(ir::Inst, ir::Value, ir::Value)> {
        let v = self.resolve(v);
        if let ValueDef::Result(def_inst, 0) = self.func.dfg.value_def(v)
            && let InstructionData::Binary {
                opcode: Opcode::Iadd,
                args,
            } = self.func.dfg.insts[def_inst]
            && self.val_type(args[0]) == types::I64
            && self.const_int_def(args[1]).is_none()
        {
            return Some((def_inst, args[0], args[1]));
        }
        None
    }

    /// Returns `true` when `kind` has a native 1-instruction Power ISA 2.02 indexed load (`*x`).
    const fn supports_indexed_load(kind: LoadKind) -> bool {
        matches!(
            kind,
            LoadKind::U8
                | LoadKind::S8
                | LoadKind::U16
                | LoadKind::S16
                | LoadKind::U32
                | LoadKind::S32
                | LoadKind::I64
                | LoadKind::LeU16
                | LoadKind::LeS16
                | LoadKind::LeU32
                | LoadKind::LeS32
        )
    }

    /// Returns `true` when `kind` has a native 1-instruction Power ISA 2.02 indexed store (`*x`).
    const fn supports_indexed_store(kind: StoreKind) -> bool {
        matches!(
            kind,
            StoreKind::I8
                | StoreKind::I16
                | StoreKind::I32
                | StoreKind::I64
                | StoreKind::Le16
                | StoreKind::Le32
        )
    }

    /// Maps a scalar integer binary `Opcode` to its immediate form if supported by `Ppc64Inst::AluImm`.
    fn binary_imm_op(opcode: Opcode, ty: Type) -> Option<AluImmOp> {
        match opcode {
            Opcode::Iadd => Some(AluImmOp::Add),
            Opcode::Band => Some(AluImmOp::And),
            Opcode::Bor => Some(AluImmOp::Or),
            Opcode::Bxor => Some(AluImmOp::Xor),
            Opcode::Imul => Some(AluImmOp::Mul),
            Opcode::Ishl if ty == types::I64 => Some(AluImmOp::Shl64),
            Opcode::Ishl if ty == types::I32 => Some(AluImmOp::Shl32),
            Opcode::Ushr if ty == types::I64 => Some(AluImmOp::Ushr64),
            Opcode::Ushr if ty == types::I32 => Some(AluImmOp::Ushr32),
            Opcode::Sshr if ty == types::I64 => Some(AluImmOp::Sshr64),
            Opcode::Sshr if ty == types::I32 => Some(AluImmOp::Sshr32),
            _ => None,
        }
    }

    /// Allocates a trampoline block for splitting a critical edge `(src -> target)` carrying `args`.
    fn alloc_trampoline(&mut self, target: RaBlock, args: Vec<VReg>, is_cold: bool) -> RaBlock {
        let id = RaBlock::new(self.vcode.blocks.len());
        self.vcode.blocks.push(BlockInfo {
            is_cold,
            ..BlockInfo::default()
        });
        self.trampolines.push((id, target, args, is_cold));
        id
    }

    /// Resolves a branch target edge from a multi-successor block, inserting a trampoline if
    /// `target_clif` has multiple predecessors (guaranteeing zero critical edges for `regalloc2`)
    /// or if the branch carries block arguments (`DisallowedBranchArg` prevention).
    fn resolve_multi_succ_edge(
        &mut self,
        target_clif: ir::Block,
        args: Vec<VReg>,
        force_split: bool,
    ) -> Result<RaBlock> {
        let target_ra = *self
            .blk_map
            .get(&target_clif)
            .ok_or_else(|| InternalError("missing lowered target block".to_owned()))?;
        let preds = self
            .clif_pred_counts
            .get(&target_clif)
            .copied()
            .unwrap_or(0);
        if force_split || preds > 1 || !args.is_empty() {
            let is_cold = self.func.layout.is_cold(target_clif);
            Ok(self.alloc_trampoline(target_ra, args, is_cold))
        } else {
            Ok(target_ra)
        }
    }

    /// Scans a block to identify single-use `bswap` + load/store pairs and `icmp` + `brif` pairs
    /// so we can fuse them into `lwbrx`/`lhbrx`/`stwbrx`/`sthbrx` and direct `cmp`+`bc`.
    fn plan_block_fusions(&mut self, blk: ir::Block) {
        let insts: Vec<ir::Inst> = self.func.layout.block_insts(blk).collect();
        let in_block: AHashSet<ir::Inst> = insts.iter().copied().collect();

        // 1. Fuse `bswap(load_i16/i32/i64)` -> hardware LE load (`lhbrx`/`lwbrx`).
        //    Only fuse when no memory write/barrier intervenes between load and bswap!
        for (pos, &inst) in insts.iter().enumerate() {
            match self.func.dfg.insts[inst] {
                InstructionData::Unary {
                    opcode: Opcode::Bswap,
                    arg,
                } => {
                    let arg = self.resolve(arg);
                    if self.single_use(arg)
                        && let ValueDef::Result(def_inst, 0) = self.func.dfg.value_def(arg)
                        && in_block.contains(&def_inst)
                        && self.is_fusable_load_for_bswap(def_inst)
                        && self.no_mem_write_between(&insts, def_inst, pos)
                    {
                        self.fused_insts.insert(def_inst);
                    }
                }
                InstructionData::Store {
                    opcode: Opcode::Store,
                    args,
                    ..
                } => {
                    let val = self.resolve(args[0]);
                    let val_ty = self.val_type(val);
                    if matches!(val_ty, types::I16 | types::I32 | types::I64)
                        && self.single_use(val)
                        && let ValueDef::Result(def_inst, 0) = self.func.dfg.value_def(val)
                        && in_block.contains(&def_inst)
                        && let InstructionData::Unary {
                            opcode: Opcode::Bswap,
                            arg: bswap_src,
                        } = self.func.dfg.insts[def_inst]
                    {
                        // Do not fuse `bswap` into `store` if `bswap` already fused its own input
                        // `load` (`store(bswap(load(p)), q)`): skipping both would drop the load.
                        let bswap_src = self.resolve(bswap_src);
                        let bswap_fused_load = matches!(
                            self.func.dfg.value_def(bswap_src),
                            ValueDef::Result(load_inst, 0) if self.fused_insts.contains(&load_inst)
                        );
                        if !bswap_fused_load {
                            self.fused_insts.insert(def_inst);
                        }
                    }
                }
                _ => {}
            }
        }

        // 2. Fuse `icmp(a, b)` -> `brif(cond)` when `icmp` is single-use in the same block, and
        //    also fuse its single-use 16-bit immediate `iconst` RHS so no dead `li` is emitted.
        if let Some(&term) = insts.last()
            && let InstructionData::Brif { arg, blocks, .. } = self.func.dfg.insts[term]
        {
            let b0 = blocks[0].block(&self.func.dfg.value_lists);
            let b1 = blocks[1].block(&self.func.dfg.value_lists);
            if b0 != b1 {
                let cond = self.resolve(arg);
                if self.single_use(cond)
                    && let ValueDef::Result(def_inst, 0) = self.func.dfg.value_def(cond)
                    && in_block.contains(&def_inst)
                    && let InstructionData::IntCompare {
                        cond: cc,
                        args: cmp_args,
                        ..
                    } = self.func.dfg.insts[def_inst]
                {
                    let ty = self.val_type(cmp_args[0]);
                    if ty == types::I32 || ty == types::I64 {
                        self.fused_insts.insert(def_inst);
                        let kind = map_int_cc(cc);
                        if self.single_use(cmp_args[1])
                            && let Some((c_inst, imm)) = self.const_int_def(cmp_args[1])
                            && in_block.contains(&c_inst)
                        {
                            let fits = if kind.is_unsigned() {
                                u16::try_from(imm).is_ok()
                            } else {
                                i16::try_from(imm).is_ok()
                            };
                            if fits {
                                self.fused_insts.insert(c_inst);
                            }
                        }
                    }
                }
            }
        }

        // 3. Fuse single-use `stack_addr` into `load`/`store` (`StackLoad`/`StackStore`),
        //    single-use `iadd(base, idx)` into zero-offset integer/LE `load`/`store`
        //    (`LoadIndexed`/`StoreIndexed`), and single-use `iconst` into `Binary`/`IntCompare`.
        for &inst in &insts {
            if self.fused_insts.contains(&inst) {
                continue;
            }
            match self.func.dfg.insts[inst] {
                InstructionData::Load {
                    opcode,
                    arg,
                    offset,
                    ..
                } if matches!(
                    opcode,
                    Opcode::Load
                        | Opcode::Uload8
                        | Opcode::Sload8
                        | Opcode::Uload16
                        | Opcode::Sload16
                        | Opcode::Uload32
                        | Opcode::Sload32
                ) =>
                {
                    if self.single_use(arg) {
                        if let Some((sa_inst, _, _)) = self.stack_addr_def(arg)
                            && in_block.contains(&sa_inst)
                        {
                            self.fused_insts.insert(sa_inst);
                        } else if i32::from(offset) == 0
                            && let Some(&rv) = self.func.dfg.inst_results(inst).first()
                            && let Ok(kind) = Self::load_kind_for(opcode, self.val_type(rv))
                            && Self::supports_indexed_load(kind)
                            && let Some((add_inst, _, _)) = self.iadd_reg_def(arg)
                            && in_block.contains(&add_inst)
                        {
                            self.fused_insts.insert(add_inst);
                        }
                    }
                }
                InstructionData::Unary {
                    opcode: Opcode::Bswap,
                    arg,
                } => {
                    let arg = self.resolve(arg);
                    if let ValueDef::Result(load_inst, 0) = self.func.dfg.value_def(arg)
                        && self.fused_insts.contains(&load_inst)
                        && let InstructionData::Load {
                            arg: addr_val,
                            offset,
                            ..
                        } = self.func.dfg.insts[load_inst]
                        && i32::from(offset) == 0
                        && self.val_type(arg) != types::I64
                        && self.single_use(addr_val)
                        && let Some((add_inst, _, _)) = self.iadd_reg_def(addr_val)
                        && in_block.contains(&add_inst)
                    {
                        self.fused_insts.insert(add_inst);
                    }
                }
                InstructionData::Store {
                    opcode,
                    args,
                    offset,
                    ..
                } => {
                    let base = args[1];
                    let raw_val = self.resolve(args[0]);
                    let is_bswap_store = matches!(
                        self.func.dfg.value_def(raw_val),
                        ValueDef::Result(di, 0)
                            if self.fused_insts.contains(&di)
                                && matches!(
                                    self.func.dfg.insts[di],
                                    InstructionData::Unary {
                                        opcode: Opcode::Bswap,
                                        ..
                                    }
                                )
                    );
                    if self.single_use(base) {
                        if !is_bswap_store
                            && let Some((sa_inst, _, _)) = self.stack_addr_def(base)
                            && in_block.contains(&sa_inst)
                        {
                            self.fused_insts.insert(sa_inst);
                        } else if i32::from(offset) == 0
                            && let Some((add_inst, _, _)) = self.iadd_reg_def(base)
                            && in_block.contains(&add_inst)
                        {
                            let ok = if is_bswap_store {
                                self.val_type(raw_val) != types::I64
                            } else {
                                Self::store_kind_for(opcode, self.val_type(raw_val))
                                    .is_ok_and(Self::supports_indexed_store)
                            };
                            if ok {
                                self.fused_insts.insert(add_inst);
                            }
                        }
                    }
                }
                InstructionData::Binary { opcode, args } => {
                    let ty = self.val_type(args[0]);
                    if ty.is_int()
                        && !ty.is_vector()
                        && Self::binary_imm_op(opcode, ty).is_some()
                        && self.single_use(args[1])
                        && let Some((c_inst, _)) = self.const_int_def(args[1])
                        && in_block.contains(&c_inst)
                    {
                        self.fused_insts.insert(c_inst);
                    }
                }
                InstructionData::IntCompare { args, .. } => {
                    let ty = self.val_type(args[0]);
                    if !ty.is_vector()
                        && self.single_use(args[1])
                        && let Some((c_inst, _)) = self.const_int_def(args[1])
                        && in_block.contains(&c_inst)
                    {
                        self.fused_insts.insert(c_inst);
                    }
                }
                _ => {}
            }
        }
    }

    fn is_fusable_load_for_bswap(&self, inst: ir::Inst) -> bool {
        match self.func.dfg.insts[inst] {
            InstructionData::Load {
                opcode: Opcode::Load,
                flags,
                ..
            } => {
                if self.func.dfg.mem_flags[flags].volatile() {
                    return false;
                }
                let ty = self
                    .func
                    .dfg
                    .value_type(self.func.dfg.inst_results(inst)[0]);
                matches!(ty, types::I16 | types::I32 | types::I64)
            }
            _ => false,
        }
    }

    fn no_mem_write_between(&self, insts: &[ir::Inst], def_inst: ir::Inst, use_pos: usize) -> bool {
        let Some(def_pos) = insts.iter().position(|&i| i == def_inst) else {
            return false;
        };
        if def_pos >= use_pos {
            return false;
        }
        for &between in &insts[(def_pos + 1)..use_pos] {
            match self.func.dfg.insts[between] {
                InstructionData::Store { .. }
                | InstructionData::StoreNoOffset { .. }
                | InstructionData::AtomicRmw { .. }
                | InstructionData::AtomicCas { .. }
                | InstructionData::Call { .. }
                | InstructionData::CallIndirect { .. }
                | InstructionData::Trap { .. }
                | InstructionData::CondTrap { .. }
                | InstructionData::NullAry {
                    opcode: Opcode::Fence,
                }
                | InstructionData::LoadNoOffset {
                    opcode: Opcode::AtomicLoad,
                    ..
                } => return false,
                InstructionData::Load { flags, .. }
                | InstructionData::LoadNoOffset { flags, .. }
                    if self.func.dfg.mem_flags[flags].volatile() =>
                {
                    return false;
                }
                _ => {}
            }
        }
        true
    }

    /// Emits `IncomingRegArg` / `IncomingStackArg` defs for all entry parameters following the
    /// `PowerPC64` Linux ABI (`r3..r10` int, `f1..f13` float, `v2..v13` vector, overflow on stack).
    fn lower_entry_params(&mut self, entry: ir::Block) -> Result<()> {
        let params: Vec<ir::Value> = self.func.dfg.block_params(entry).to_vec();
        // Unified parameter save area doubleword slot index: slots 0..7 map to r3..r10,
        // and any argument spilled to memory resides at `caller_sp + base + (slot - 8) * 8`.
        let mut param_slot = 0usize;
        let mut fp_idx = 0usize;
        let mut vec_idx = 0usize;

        for val in params {
            let ty = self.val_type(val);
            let vreg = self.vreg_of(val);
            if ty.is_vector() {
                // PowerPC64 ELF AltiVec ABI reserves a 16-byte-aligned pair of doubleword slots
                // in the parameter save area for each 128-bit vector parameter.
                param_slot = ((param_slot + 1) & !1) + 2;
                if let Some(&vr) = VEC_ARG_REGS.get(vec_idx) {
                    vec_idx += 1;
                    let preg = vr.preg();
                    self.vcode.push_inst(
                        Ppc64Inst::IncomingRegArg { preg },
                        &[Operand::reg_fixed_def(vreg, preg)],
                    );
                } else {
                    return Err(InternalError(
                        "ppc64 backend: >12 vector parameters not supported".to_owned(),
                    ));
                }
            } else if ty.is_float() {
                let slot = param_slot;
                param_slot += 1;
                if let Some(&fr) = FLOAT_ARG_REGS.get(fp_idx) {
                    fp_idx += 1;
                    let preg = fr.preg();
                    self.vcode.push_inst(
                        Ppc64Inst::IncomingRegArg { preg },
                        &[Operand::reg_fixed_def(vreg, preg)],
                    );
                } else {
                    let caller_offset =
                        i32::try_from((slot.saturating_sub(8)) * 8).map_err(|_| {
                            InternalError("ppc64 incoming stack arg overflow".to_owned())
                        })?;
                    self.vcode.push_inst(
                        Ppc64Inst::IncomingStackArg {
                            caller_offset,
                            is_float: true,
                            is_f32: ty == types::F32,
                        },
                        &[Operand::reg_def(vreg)],
                    );
                }
            } else {
                let slot = param_slot;
                param_slot += 1;
                if let Some(&gr) = INT_ARG_REGS.get(slot) {
                    let preg = gr.preg();
                    self.vcode.push_inst(
                        Ppc64Inst::IncomingRegArg { preg },
                        &[Operand::reg_fixed_def(vreg, preg)],
                    );
                } else {
                    let caller_offset =
                        i32::try_from((slot.saturating_sub(8)) * 8).map_err(|_| {
                            InternalError("ppc64 incoming stack arg overflow".to_owned())
                        })?;
                    self.vcode.push_inst(
                        Ppc64Inst::IncomingStackArg {
                            caller_offset,
                            is_float: false,
                            is_f32: false,
                        },
                        &[Operand::reg_def(vreg)],
                    );
                }
            }
        }
        Ok(())
    }

    /// Lowers all reachable CLIF blocks + critical-edge trampolines into [`Ppc64VCode`].
    fn lower_all(mut self, reachable: &[ir::Block]) -> Result<Ppc64VCode> {
        for (idx, &blk) in reachable.iter().enumerate() {
            self.plan_block_fusions(blk);
            let ra_blk = RaBlock::new(idx);
            let start = self.vcode.insts.len();
            if idx == 0 {
                self.lower_entry_params(blk)?;
            }
            let insts: Vec<ir::Inst> = self.func.layout.block_insts(blk).collect();
            for inst in insts {
                if self.fused_insts.contains(&inst) {
                    continue;
                }
                self.lower_inst(blk, ra_blk, inst)?;
            }
            let end = self.vcode.insts.len();
            // Ensure every block has at least one terminating instruction for `regalloc2`.
            if end == start
                || (!self.vcode.insts[end - 1].is_branch() && !self.vcode.insts[end - 1].is_ret())
            {
                self.vcode.push_inst(Ppc64Inst::Trap, &[]);
            }
            let final_end = self.vcode.insts.len();
            self.vcode.blocks[idx].inst_start = start;
            self.vcode.blocks[idx].inst_end = final_end;
        }

        // Materialize critical-edge trampoline blocks.
        let trampolines = std::mem::take(&mut self.trampolines);
        for (tramp_blk, target_blk, args, _is_cold) in trampolines {
            let start = self.vcode.insts.len();
            self.vcode
                .push_inst(Ppc64Inst::Jump { target: target_blk }, &[]);
            let end = self.vcode.insts.len();
            let info = &mut self.vcode.blocks[tramp_blk.index()];
            info.inst_start = start;
            info.inst_end = end;
            info.succs.push(target_blk);
            info.succ_args.push(args);
        }

        // Populate `preds` for all blocks from finalized `succs`.
        let num_blocks = self.vcode.blocks.len();
        for b_idx in 0..num_blocks {
            let succs = self.vcode.blocks[b_idx].succs.clone();
            let pred = RaBlock::new(b_idx);
            for succ in succs {
                self.vcode.blocks[succ.index()].preds.push(pred);
            }
        }

        Ok(self.vcode)
    }

    /// Lowers a single CLIF instruction inside `blk` (`ra_blk`).
    #[expect(
        clippy::too_many_lines,
        reason = "dispatches all Cranelift CLIF InstructionData variants to Ppc64Inst"
    )]
    fn lower_inst(&mut self, blk: ir::Block, ra_blk: RaBlock, inst: ir::Inst) -> Result<()> {
        let data = self.func.dfg.insts[inst];
        let results = self.func.dfg.inst_results(inst);
        let res_val = results.first().copied();
        let res_ty = res_val.map(|v| self.val_type(v));

        match data {
            InstructionData::UnaryImm {
                opcode: Opcode::Iconst,
                imm,
            } => {
                let Some(rv) = res_val else {
                    return Ok(());
                };
                let dst = self.vreg_of(rv);
                let ty = res_ty.unwrap_or(types::I64);
                let raw = imm.bits().cast_unsigned();
                let masked = match ty {
                    types::I8 => raw & 0xFF,
                    types::I16 => raw & 0xFFFF,
                    types::I32 => raw & 0xFFFF_FFFF,
                    _ => raw,
                };
                self.vcode.push_inst(
                    Ppc64Inst::IntConst { val: masked },
                    &[Operand::reg_def(dst)],
                );
            }

            InstructionData::UnaryIeee32 {
                opcode: Opcode::F32const,
                imm,
            } => {
                let Some(rv) = res_val else {
                    return Ok(());
                };
                let dst = self.vreg_of(rv);
                self.vcode.push_inst(
                    Ppc64Inst::FloatConst {
                        bits: u64::from(imm.bits()),
                        is_f32: true,
                    },
                    &[Operand::reg_def(dst)],
                );
            }

            InstructionData::UnaryIeee64 {
                opcode: Opcode::F64const,
                imm,
            } => {
                let Some(rv) = res_val else {
                    return Ok(());
                };
                let dst = self.vreg_of(rv);
                self.vcode.push_inst(
                    Ppc64Inst::FloatConst {
                        bits: imm.bits(),
                        is_f32: false,
                    },
                    &[Operand::reg_def(dst)],
                );
            }

            InstructionData::UnaryConst {
                opcode: Opcode::Vconst,
                constant_handle,
            } => {
                let Some(rv) = res_val else {
                    return Ok(());
                };
                let dst = self.vreg_of(rv);
                let slice = self.func.dfg.constants.get(constant_handle).as_slice();
                let mut bytes = [0u8; 16];
                let n = slice.len().min(16);
                bytes[..n].copy_from_slice(&slice[..n]);
                // Cranelift stores `Vconst` lanes in memory order `0..N` with each multi-byte
                // lane encoded in little-endian byte order (`egraph` `splat` folding uses
                // `to_le_bytes()`). Reverse each lane's bytes for PowerPC64 big-endian `lvx`.
                let lane_bytes = res_ty
                    .and_then(|t| usize::try_from(t.lane_type().bytes()).ok())
                    .unwrap_or(1);
                if lane_bytes > 1 {
                    for chunk in bytes.chunks_exact_mut(lane_bytes) {
                        chunk.reverse();
                    }
                }
                self.vcode
                    .push_inst(Ppc64Inst::VecConst { bytes }, &[Operand::reg_def(dst)]);
            }

            InstructionData::NullAry {
                opcode: Opcode::Nop,
            } => {}

            InstructionData::NullAry {
                opcode: Opcode::Fence,
            } => {
                self.vcode.push_inst(Ppc64Inst::Fence, &[]);
            }

            InstructionData::StackAddr {
                stack_slot, offset, ..
            } => {
                let Some(rv) = res_val else {
                    return Ok(());
                };
                let dst = self.vreg_of(rv);
                let slot_index = *self
                    .slot_map
                    .get(&stack_slot)
                    .ok_or_else(|| InternalError("missing CLIF stack slot".to_owned()))?;
                self.vcode.push_inst(
                    Ppc64Inst::StackAddr {
                        slot_index,
                        offset: i32::from(offset),
                    },
                    &[Operand::reg_def(dst)],
                );
            }

            InstructionData::Unary { opcode, arg } => {
                self.lower_unary(opcode, arg, res_val, res_ty)?;
            }

            InstructionData::Binary { opcode, args } => {
                self.lower_binary(opcode, args[0], args[1], res_val, res_ty)?;
            }

            InstructionData::Ternary { opcode, args } => {
                self.lower_ternary(opcode, args, res_val, res_ty)?;
            }

            InstructionData::BinaryImm8 { opcode, arg, imm } => {
                let Some(rv) = res_val else {
                    return Ok(());
                };
                if opcode == Opcode::Extractlane {
                    let lane = type_vec_lane(self.val_type(arg))?;
                    let dst = self.vreg_of(rv);
                    let src = self.vreg_of(arg);
                    self.vcode.needs_vec_scratch = true;
                    self.vcode.push_inst(
                        Ppc64Inst::VecExtractLane { lane, idx: imm },
                        &[Operand::reg_def_at_start(dst), Operand::reg_use(src)],
                    );
                } else {
                    return Err(InternalError(format!(
                        "ppc64 backend: unsupported BinaryImm8 opcode {opcode:?}"
                    )));
                }
            }

            InstructionData::TernaryImm8 { opcode, args, imm } => {
                let Some(rv) = res_val else {
                    return Ok(());
                };
                if opcode == Opcode::Insertlane {
                    let lane = type_vec_lane(self.val_type(args[0]))?;
                    let dst = self.vreg_of(rv);
                    let vec_vr = self.vreg_of(args[0]);
                    let elem_vr = self.vreg_of(args[1]);
                    self.vcode.needs_vec_scratch = true;
                    self.vcode.push_inst(
                        Ppc64Inst::VecInsertLane { lane, idx: imm },
                        &[
                            Operand::reg_def_at_start(dst),
                            Operand::reg_use(vec_vr),
                            Operand::reg_use(elem_vr),
                        ],
                    );
                } else {
                    return Err(InternalError(format!(
                        "ppc64 backend: unsupported TernaryImm8 opcode {opcode:?}"
                    )));
                }
            }

            InstructionData::IntCompare { cond, args, .. } => {
                let Some(rv) = res_val else {
                    return Ok(());
                };
                let dst = self.vreg_of(rv);
                let ty = self.val_type(args[0]);
                if ty.is_vector() {
                    self.lower_vec_icmp(cond, ty, args[0], args[1], dst)?;
                } else if let Some((_, imm)) = self.const_int_def(args[1]) {
                    let kind = map_int_cc(cond);
                    let lhs = self.extend_for_cmp(args[0], ty, kind.is_unsigned());
                    let is_64 = ty == types::I64;
                    let masked_imm = match ty {
                        types::I8 if kind.is_unsigned() => imm & 0xFF,
                        types::I8 => i64::from(imm as i8),
                        types::I16 if kind.is_unsigned() => imm & 0xFFFF,
                        types::I16 => i64::from(imm as i16),
                        types::I32 if kind.is_unsigned() => imm & 0xFFFF_FFFF,
                        types::I32 => i64::from(imm as i32),
                        _ => imm,
                    };
                    self.vcode.push_inst(
                        Ppc64Inst::IntCmpImm {
                            kind,
                            is_64,
                            imm: masked_imm,
                        },
                        &[Operand::reg_def_at_start(dst), Operand::reg_use(lhs)],
                    );
                } else {
                    let (lhs, rhs, is_64) = self.prepare_int_cmp_operands(cond, args[0], args[1]);
                    self.vcode.push_inst(
                        Ppc64Inst::IntCmp {
                            kind: map_int_cc(cond),
                            is_64,
                        },
                        &[
                            Operand::reg_def_at_start(dst),
                            Operand::reg_use(lhs),
                            Operand::reg_use(rhs),
                        ],
                    );
                }
            }

            InstructionData::FloatCompare { cond, args, .. } => {
                let Some(rv) = res_val else {
                    return Ok(());
                };
                let dst = self.vreg_of(rv);
                let ty = self.val_type(args[0]);
                if ty.is_vector() {
                    self.lower_vec_fcmp(cond, ty, args[0], args[1], dst)?;
                } else {
                    let lhs = self.vreg_of(args[0]);
                    let rhs = self.vreg_of(args[1]);
                    self.vcode.push_inst(
                        Ppc64Inst::FloatCmp {
                            kind: map_float_cc(cond),
                        },
                        &[
                            Operand::reg_def_at_start(dst),
                            Operand::reg_use(lhs),
                            Operand::reg_use(rhs),
                        ],
                    );
                }
            }

            InstructionData::Load {
                opcode,
                arg,
                offset,
                ..
            } => {
                let Some(rv) = res_val else {
                    return Ok(());
                };
                let dst = self.vreg_of(rv);
                let ty = res_ty.unwrap_or(types::I64);
                let kind = Self::load_kind_for(opcode, ty)?;
                if let Some((sa_inst, slot_index, slot_off)) = self.stack_addr_def(arg)
                    && self.fused_insts.contains(&sa_inst)
                {
                    if matches!(kind, LoadKind::V128) {
                        self.vcode.needs_vec_scratch = true;
                    }
                    self.vcode.push_inst(
                        Ppc64Inst::StackLoad {
                            slot_index,
                            offset: slot_off.wrapping_add(i32::from(offset)),
                            kind,
                        },
                        &[Operand::reg_def(dst)],
                    );
                    return Ok(());
                }
                if i32::from(offset) == 0
                    && Self::supports_indexed_load(kind)
                    && let Some((add_inst, base_val, idx_val)) = self.iadd_reg_def(arg)
                    && self.fused_insts.contains(&add_inst)
                {
                    let base = self.vreg_of(base_val);
                    let index = self.vreg_of(idx_val);
                    self.vcode.push_inst(
                        Ppc64Inst::LoadIndexed { kind },
                        &[
                            Operand::reg_def(dst),
                            Operand::reg_use(base),
                            Operand::reg_use(index),
                        ],
                    );
                    return Ok(());
                }
                let base = self.vreg_of(arg);
                let op_def = if matches!(kind, LoadKind::V128 | LoadKind::LeI64) {
                    Operand::reg_def_at_start(dst)
                } else {
                    Operand::reg_def(dst)
                };
                self.vcode.push_inst(
                    Ppc64Inst::Load {
                        kind,
                        offset: i32::from(offset),
                    },
                    &[op_def, Operand::reg_use(base)],
                );
            }

            InstructionData::LoadNoOffset { opcode, arg, flags } => {
                let Some(rv) = res_val else {
                    return Ok(());
                };
                let ty = res_ty.unwrap_or(types::I64);
                if opcode == Opcode::Bitcast {
                    self.lower_bitcast(arg, rv, ty)?;
                } else if opcode == Opcode::AtomicLoad {
                    let dst = self.vreg_of(rv);
                    let addr = self.vreg_of(arg);
                    let bytes = u8::try_from(ty.bytes()).unwrap_or(8);
                    // VM-internal IC Acquire loads set `MemFlags::volatile(true)` on `AtomicLoad`
                    // so PPC64 omits the leading heavyweight `sync` while keeping `cmp; bne-; isync`.
                    // Java `volatile` loads leave `volatile == false` and retain full SeqCst `sync`.
                    let ordering = if self.func.dfg.mem_flags[flags].volatile() {
                        AtomicOrdering::Acquire
                    } else {
                        AtomicOrdering::SeqCst
                    };
                    self.vcode.push_inst(
                        Ppc64Inst::AtomicLoad { bytes, ordering },
                        &[Operand::reg_def_at_start(dst), Operand::reg_use(addr)],
                    );
                } else {
                    let dst = self.vreg_of(rv);
                    let base = self.vreg_of(arg);
                    let kind = Self::load_kind_for(opcode, ty)?;
                    self.vcode.push_inst(
                        Ppc64Inst::Load { kind, offset: 0 },
                        &[Operand::reg_def_at_start(dst), Operand::reg_use(base)],
                    );
                }
            }

            InstructionData::Store {
                opcode,
                args,
                offset,
                ..
            } => {
                let raw_val = self.resolve(args[0]);
                let off = i32::from(offset);
                // Check for fused `store(bswap(x), addr + off)` -> hardware `stwbrx`/`sthbrx`!
                if opcode == Opcode::Store
                    && let ValueDef::Result(def_inst, 0) = self.func.dfg.value_def(raw_val)
                    && self.fused_insts.contains(&def_inst)
                    && let InstructionData::Unary {
                        opcode: Opcode::Bswap,
                        arg: orig_val,
                    } = self.func.dfg.insts[def_inst]
                {
                    let orig_ty = self.val_type(orig_val);
                    let val_vr = self.vreg_of(orig_val);
                    let kind = match orig_ty {
                        types::I16 => StoreKind::Le16,
                        types::I32 => StoreKind::Le32,
                        types::I64 => StoreKind::Le64,
                        _ => Self::store_kind_for(opcode, orig_ty)?,
                    };
                    if off == 0
                        && Self::supports_indexed_store(kind)
                        && let Some((add_inst, base_val, idx_val)) = self.iadd_reg_def(args[1])
                        && self.fused_insts.contains(&add_inst)
                    {
                        let base = self.vreg_of(base_val);
                        let index = self.vreg_of(idx_val);
                        self.vcode.push_inst(
                            Ppc64Inst::StoreIndexed { kind },
                            &[
                                Operand::reg_use(val_vr),
                                Operand::reg_use(base),
                                Operand::reg_use(index),
                            ],
                        );
                        return Ok(());
                    }
                    let base = self.vreg_of(args[1]);
                    self.vcode.push_inst(
                        Ppc64Inst::Store { kind, offset: off },
                        &[Operand::reg_use(val_vr), Operand::reg_use(base)],
                    );
                    return Ok(());
                }
                let ty = self.val_type(raw_val);
                let val_vr = self.vreg_of(raw_val);
                let kind = Self::store_kind_for(opcode, ty)?;
                if matches!(kind, StoreKind::V128) {
                    self.vcode.needs_vec_scratch = true;
                }
                if let Some((sa_inst, slot_index, slot_off)) = self.stack_addr_def(args[1])
                    && self.fused_insts.contains(&sa_inst)
                {
                    self.vcode.push_inst(
                        Ppc64Inst::StackStore {
                            slot_index,
                            offset: slot_off.wrapping_add(off),
                            kind,
                        },
                        &[Operand::reg_use(val_vr)],
                    );
                    return Ok(());
                }
                if off == 0
                    && Self::supports_indexed_store(kind)
                    && let Some((add_inst, base_val, idx_val)) = self.iadd_reg_def(args[1])
                    && self.fused_insts.contains(&add_inst)
                {
                    let base = self.vreg_of(base_val);
                    let index = self.vreg_of(idx_val);
                    self.vcode.push_inst(
                        Ppc64Inst::StoreIndexed { kind },
                        &[
                            Operand::reg_use(val_vr),
                            Operand::reg_use(base),
                            Operand::reg_use(index),
                        ],
                    );
                    return Ok(());
                }
                let base = self.vreg_of(args[1]);
                self.vcode.push_inst(
                    Ppc64Inst::Store { kind, offset: off },
                    &[Operand::reg_use(val_vr), Operand::reg_use(base)],
                );
            }

            InstructionData::StoreNoOffset { opcode, args, .. } => {
                let ty = self.val_type(args[0]);
                let val_vr = self.vreg_of(args[0]);
                let addr = self.vreg_of(args[1]);
                if opcode == Opcode::AtomicStore {
                    let bytes = u8::try_from(ty.bytes()).unwrap_or(8);
                    self.vcode.push_inst(
                        Ppc64Inst::AtomicStore { bytes },
                        &[Operand::reg_use(val_vr), Operand::reg_use(addr)],
                    );
                } else {
                    let kind = Self::store_kind_for(opcode, ty)?;
                    if matches!(kind, StoreKind::V128) {
                        self.vcode.needs_vec_scratch = true;
                    }
                    self.vcode.push_inst(
                        Ppc64Inst::Store { kind, offset: 0 },
                        &[Operand::reg_use(val_vr), Operand::reg_use(addr)],
                    );
                }
            }

            InstructionData::AtomicCas { args, .. } => {
                let Some(rv) = res_val else {
                    return Ok(());
                };
                let dst = self.vreg_of(rv);
                let ty = res_ty.unwrap_or(types::I64);
                if ty != types::I32 && ty != types::I64 {
                    return Err(InternalError(format!(
                        "ppc64 backend: unsupported AtomicCas type {ty}"
                    )));
                }
                let addr = self.vreg_of(args[0]);
                let expected = self.vreg_of(args[1]);
                let new_val = self.vreg_of(args[2]);
                self.vcode.push_inst(
                    Ppc64Inst::AtomicCas {
                        is_64: ty == types::I64,
                    },
                    &[
                        Operand::reg_def_at_start(dst),
                        Operand::reg_use(addr),
                        Operand::reg_use(expected),
                        Operand::reg_use(new_val),
                    ],
                );
            }

            InstructionData::AtomicRmw {
                op, args, flags, ..
            } => {
                let Some(rv) = res_val else {
                    return Ok(());
                };
                let dst = self.vreg_of(rv);
                let ty = res_ty.unwrap_or(types::I64);
                if ty != types::I32 && ty != types::I64 {
                    return Err(InternalError(format!(
                        "ppc64 backend: unsupported AtomicRmw type {ty}"
                    )));
                }
                let addr = self.vreg_of(args[0]);
                let operand = self.vreg_of(args[1]);
                let kind = match op {
                    AtomicRmwOp::Xchg => AtomicRmwKind::Xchg,
                    AtomicRmwOp::Add => AtomicRmwKind::Add,
                    AtomicRmwOp::Sub => AtomicRmwKind::Sub,
                    AtomicRmwOp::And => AtomicRmwKind::And,
                    AtomicRmwOp::Or => AtomicRmwKind::Or,
                    AtomicRmwOp::Xor => AtomicRmwKind::Xor,
                    other => {
                        return Err(InternalError(format!(
                            "ppc64 backend: unsupported AtomicRmwOp {other:?}"
                        )));
                    }
                };
                let ordering = if self.func.dfg.mem_flags[flags].volatile() {
                    AtomicOrdering::Release
                } else {
                    AtomicOrdering::SeqCst
                };
                self.vcode.push_inst(
                    Ppc64Inst::AtomicRmw {
                        kind,
                        is_64: ty == types::I64,
                        ordering,
                    },
                    &[
                        Operand::reg_def_at_start(dst),
                        Operand::reg_use(addr),
                        Operand::reg_use(operand),
                    ],
                );
            }

            InstructionData::Call { func_ref, .. } => {
                let ext = &self.func.dfg.ext_funcs[func_ref];
                let sig_params: Vec<AbiParam> =
                    self.func.dfg.signatures[ext.signature].params.clone();
                let target = match &ext.name {
                    ExternalName::User(user_ref) => {
                        let uname = &self.func.params.user_named_funcs()[*user_ref];
                        if uname.namespace == SELF_CALL_NAMESPACE && uname.index == 0 {
                            CallTargetKind::SelfCall
                        } else if uname.namespace == 0 {
                            CallTargetKind::Helper { index: uname.index }
                        } else {
                            return Err(InternalError(format!(
                                "ppc64 backend: unknown user call namespace {}",
                                uname.namespace
                            )));
                        }
                    }
                    other => {
                        return Err(InternalError(format!(
                            "ppc64 backend: unsupported external call target {other:?}"
                        )));
                    }
                };
                let args: Vec<ir::Value> = self.func.dfg.inst_args(inst).to_vec();
                self.lower_call(target, None, &args, &sig_params, res_val, res_ty)?;
            }

            InstructionData::CallIndirect { sig_ref, .. } => {
                let sig_params: Vec<AbiParam> = self.func.dfg.signatures[sig_ref].params.clone();
                let all_args = self.func.dfg.inst_args(inst);
                let (&callee, call_args) = all_args
                    .split_first()
                    .ok_or_else(|| InternalError("call_indirect missing callee".to_owned()))?;
                let call_args = call_args.to_vec();
                self.lower_call(
                    CallTargetKind::Indirect,
                    Some(callee),
                    &call_args,
                    &sig_params,
                    res_val,
                    res_ty,
                )?;
            }

            InstructionData::Jump { destination, .. } => {
                let target_clif = destination.block(&self.func.dfg.value_lists);
                let target_ra = *self
                    .blk_map
                    .get(&target_clif)
                    .ok_or_else(|| InternalError("missing jump target".to_owned()))?;
                let arg_vregs: Vec<VReg> = block_call_values(self.func, destination)
                    .into_iter()
                    .map(|v| self.vreg_of(v))
                    .collect();
                self.vcode
                    .push_inst(Ppc64Inst::Jump { target: target_ra }, &[]);
                let info = &mut self.vcode.blocks[ra_blk.index()];
                info.succs.push(target_ra);
                info.succ_args.push(arg_vregs);
            }

            InstructionData::Brif { arg, blocks, .. } => {
                self.lower_brif(blk, ra_blk, arg, blocks)?;
            }

            InstructionData::BranchTable { arg, table, .. } => {
                self.lower_branch_table(ra_blk, arg, table)?;
            }

            InstructionData::MultiAry {
                opcode: Opcode::Return,
                ..
            } => {
                let ret_args = self.func.dfg.inst_args(inst);
                if let Some(&ret_val) = ret_args.first() {
                    let ty = self.val_type(ret_val);
                    let mut vr = self.vreg_of(ret_val);
                    if let Some(ext) = self.func.signature.returns.first().map(|r| r.extension) {
                        vr = self.apply_abi_extension(vr, ty, ext);
                    }
                    let ret_preg = if ty.is_vector() {
                        Vr(2).preg()
                    } else if ty.is_float() {
                        Fpr::F1.preg()
                    } else {
                        Gpr::R3.preg()
                    };
                    self.vcode.push_inst(
                        Ppc64Inst::Return {
                            ret_reg: Some(ret_preg),
                        },
                        &[Operand::reg_fixed_use(vr, ret_preg)],
                    );
                } else {
                    self.vcode
                        .push_inst(Ppc64Inst::Return { ret_reg: None }, &[]);
                }
            }

            InstructionData::CondTrap { opcode, arg, .. } => {
                let cond_ty = self.val_type(arg);
                let cond_vr = self.extend_for_cmp(arg, cond_ty, true);
                let trap_if_zero = match opcode {
                    Opcode::Trapz => true,
                    Opcode::Trapnz => false,
                    _ => {
                        return Err(InternalError(format!(
                            "ppc64 backend: unsupported CondTrap opcode {opcode:?}"
                        )));
                    }
                };
                self.vcode.push_inst(
                    Ppc64Inst::CondTrap {
                        trap_if_zero,
                        is_64: cond_ty == types::I64,
                    },
                    &[Operand::reg_use(cond_vr)],
                );
            }

            InstructionData::Trap { .. } => {
                self.vcode.push_inst(Ppc64Inst::Trap, &[]);
            }

            other => {
                return Err(InternalError(format!(
                    "ppc64 backend: unsupported CLIF instruction {other:?}"
                )));
            }
        }
        Ok(())
    }

    fn load_kind_for(opcode: Opcode, ty: Type) -> Result<LoadKind> {
        match (opcode, ty) {
            (Opcode::Load, types::I8) | (Opcode::Uload8, _) => Ok(LoadKind::U8),
            (Opcode::Sload8, _) => Ok(LoadKind::S8),
            (Opcode::Load, types::I16) | (Opcode::Uload16, _) => Ok(LoadKind::U16),
            (Opcode::Sload16, _) => Ok(LoadKind::S16),
            (Opcode::Load, types::I32) | (Opcode::Uload32, _) => Ok(LoadKind::U32),
            (Opcode::Sload32, _) => Ok(LoadKind::S32),
            (Opcode::Load, types::I64) => Ok(LoadKind::I64),
            (Opcode::Load, types::F32) => Ok(LoadKind::F32),
            (Opcode::Load, types::F64) => Ok(LoadKind::F64),
            (Opcode::Load, t) if t.is_vector() => Ok(LoadKind::V128),
            _ => Err(InternalError(format!(
                "ppc64 backend: unsupported load {opcode:?} ({ty})"
            ))),
        }
    }

    fn store_kind_for(opcode: Opcode, ty: Type) -> Result<StoreKind> {
        match (opcode, ty) {
            (Opcode::Istore8, _) | (Opcode::Store, types::I8) => Ok(StoreKind::I8),
            (Opcode::Istore16, _) | (Opcode::Store, types::I16) => Ok(StoreKind::I16),
            (Opcode::Istore32, _) | (Opcode::Store, types::I32) => Ok(StoreKind::I32),
            (Opcode::Store, types::I64) => Ok(StoreKind::I64),
            (Opcode::Store, types::F32) => Ok(StoreKind::F32),
            (Opcode::Store, types::F64) => Ok(StoreKind::F64),
            (Opcode::Store, t) if t.is_vector() => Ok(StoreKind::V128),
            _ => Err(InternalError(format!(
                "ppc64 backend: unsupported store {opcode:?} ({ty})"
            ))),
        }
    }

    fn apply_abi_extension(&mut self, src: VReg, ty: Type, ext: ArgumentExtension) -> VReg {
        let op = match (ty, ext) {
            (types::I8, ArgumentExtension::Sext) => AluUnOp::Sext8,
            (types::I8, ArgumentExtension::Uext) => AluUnOp::Zext8,
            (types::I16, ArgumentExtension::Sext) => AluUnOp::Sext16,
            (types::I16, ArgumentExtension::Uext) => AluUnOp::Zext16,
            (types::I32, ArgumentExtension::Sext) => AluUnOp::Sext32,
            (types::I32, ArgumentExtension::Uext) => AluUnOp::Zext32,
            _ => return src,
        };
        let dst = self.vcode.alloc_vreg(RegClass::Int);
        self.vcode.push_inst(
            Ppc64Inst::AluUn { op },
            &[Operand::reg_def(dst), Operand::reg_use(src)],
        );
        dst
    }

    fn extend_for_cmp(&mut self, val: ir::Value, ty: Type, unsigned: bool) -> VReg {
        let src = self.vreg_of(val);
        if ty == types::I32 || ty == types::I64 {
            return src;
        }
        let dst = self.vcode.alloc_vreg(RegClass::Int);
        let op = match (ty, unsigned) {
            (types::I8, true) => AluUnOp::Zext8,
            (types::I8, false) => AluUnOp::Sext8,
            (types::I16, true) => AluUnOp::Zext16,
            (types::I16, false) => AluUnOp::Sext16,
            _ => return src,
        };
        self.vcode.push_inst(
            Ppc64Inst::AluUn { op },
            &[Operand::reg_def(dst), Operand::reg_use(src)],
        );
        dst
    }

    fn prepare_int_cmp_operands(
        &mut self,
        cc: IntCC,
        a: ir::Value,
        b: ir::Value,
    ) -> (VReg, VReg, bool) {
        let ty = self.val_type(a);
        let unsigned = map_int_cc(cc).is_unsigned();
        let lhs = self.extend_for_cmp(a, ty, unsigned);
        let rhs = self.extend_for_cmp(b, ty, unsigned);
        (lhs, rhs, ty == types::I64)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "handles scalar integer, floating-point, conversion, fused bswap, and VMX unary opcodes"
    )]
    fn lower_unary(
        &mut self,
        opcode: Opcode,
        arg: ir::Value,
        res_val: Option<ir::Value>,
        res_ty: Option<Type>,
    ) -> Result<()> {
        let Some(rv) = res_val else {
            return Ok(());
        };
        let dst = self.vreg_of(rv);
        let src_ty = self.val_type(arg);
        let ty = res_ty.unwrap_or(src_ty);

        // Check for hardware byte-reversed load fusion: `bswap(load_i16/i32/i64)`!
        if opcode == Opcode::Bswap {
            let resolved = self.resolve(arg);
            if let ValueDef::Result(def_inst, 0) = self.func.dfg.value_def(resolved)
                && self.fused_insts.contains(&def_inst)
                && let InstructionData::Load {
                    opcode: Opcode::Load,
                    arg: addr_val,
                    offset,
                    ..
                } = self.func.dfg.insts[def_inst]
            {
                let kind = match ty {
                    types::I16 => LoadKind::LeU16,
                    types::I32 => LoadKind::LeU32,
                    types::I64 => LoadKind::LeI64,
                    _ => {
                        return Err(InternalError(format!(
                            "ppc64 backend: unsupported fused bswap load type {ty}"
                        )));
                    }
                };
                if i32::from(offset) == 0
                    && Self::supports_indexed_load(kind)
                    && let Some((add_inst, base_val, idx_val)) = self.iadd_reg_def(addr_val)
                    && self.fused_insts.contains(&add_inst)
                {
                    let base = self.vreg_of(base_val);
                    let index = self.vreg_of(idx_val);
                    self.vcode.push_inst(
                        Ppc64Inst::LoadIndexed { kind },
                        &[
                            Operand::reg_def(dst),
                            Operand::reg_use(base),
                            Operand::reg_use(index),
                        ],
                    );
                    return Ok(());
                }
                let base = self.vreg_of(addr_val);
                self.vcode.push_inst(
                    Ppc64Inst::Load {
                        kind,
                        offset: i32::from(offset),
                    },
                    &[Operand::reg_def_at_start(dst), Operand::reg_use(base)],
                );
                return Ok(());
            }
        }

        // Vector unary operations.
        if ty.is_vector() || src_ty.is_vector() {
            let src = self.vreg_of(arg);
            match opcode {
                Opcode::Splat => {
                    let lane = type_vec_lane(ty)?;
                    self.vcode.needs_vec_scratch = true;
                    self.vcode.push_inst(
                        Ppc64Inst::VecSplat { lane },
                        &[Operand::reg_def_at_start(dst), Operand::reg_use(src)],
                    );
                }
                Opcode::VallTrue | Opcode::VanyTrue => {
                    let lane = type_vec_lane(src_ty)?;
                    let all_true = opcode == Opcode::VallTrue;
                    if all_true && matches!(lane, VecLane::I64x2 | VecLane::F64x2) {
                        self.vcode.needs_vec_scratch = true;
                    }
                    self.vcode.push_inst(
                        Ppc64Inst::VecReduceBool { lane, all_true },
                        &[Operand::reg_def_at_start(dst), Operand::reg_use(src)],
                    );
                }
                Opcode::Bnot
                | Opcode::Ineg
                | Opcode::Fneg
                | Opcode::Iabs
                | Opcode::Fabs
                | Opcode::Sqrt
                | Opcode::SwidenLow
                | Opcode::SwidenHigh
                | Opcode::UwidenLow
                | Opcode::UwidenHigh => {
                    let lane = type_vec_lane(ty)?;
                    let op = match opcode {
                        Opcode::Bnot => VecUnOp::Not,
                        Opcode::Ineg | Opcode::Fneg => VecUnOp::Neg,
                        Opcode::Iabs | Opcode::Fabs => VecUnOp::Abs,
                        Opcode::Sqrt => VecUnOp::Sqrt,
                        Opcode::SwidenLow => VecUnOp::SwidenLow,
                        Opcode::SwidenHigh => VecUnOp::SwidenHigh,
                        Opcode::UwidenLow => VecUnOp::UwidenLow,
                        _ => VecUnOp::UwidenHigh,
                    };
                    if matches!(
                        op,
                        VecUnOp::SwidenLow
                            | VecUnOp::SwidenHigh
                            | VecUnOp::UwidenLow
                            | VecUnOp::UwidenHigh
                    ) && !matches!(lane, VecLane::I16x8 | VecLane::I32x4 | VecLane::I64x2)
                    {
                        return Err(InternalError(format!(
                            "ppc64 backend: unsupported vector widen {opcode:?} -> {ty}"
                        )));
                    }
                    if matches!(op, VecUnOp::Sqrt)
                        && !matches!(lane, VecLane::F32x4 | VecLane::F64x2)
                    {
                        return Err(InternalError(format!(
                            "ppc64 backend: unsupported vector sqrt lane {ty}"
                        )));
                    }
                    if (matches!(lane, VecLane::I64x2)
                        && matches!(
                            op,
                            VecUnOp::Neg | VecUnOp::Abs | VecUnOp::SwidenLow | VecUnOp::SwidenHigh
                        ))
                        || (matches!(lane, VecLane::F64x2)
                            && matches!(op, VecUnOp::Neg | VecUnOp::Abs | VecUnOp::Sqrt))
                        || matches!(op, VecUnOp::Sqrt)
                    {
                        self.vcode.needs_vec_scratch = true;
                    }
                    self.vcode.push_inst(
                        Ppc64Inst::VecUn { op, lane },
                        &[Operand::reg_def_at_start(dst), Operand::reg_use(src)],
                    );
                }
                _ => {
                    return Err(InternalError(format!(
                        "ppc64 backend: unsupported vector unary {opcode:?} ({src_ty} -> {ty})"
                    )));
                }
            }
            return Ok(());
        }

        let src = self.vreg_of(arg);
        match opcode {
            Opcode::Ineg => {
                let op = if ty == types::I64 {
                    AluUnOp::Neg64
                } else {
                    AluUnOp::Neg32
                };
                self.vcode.push_inst(
                    Ppc64Inst::AluUn { op },
                    &[Operand::reg_def(dst), Operand::reg_use(src)],
                );
            }
            Opcode::Iabs => {
                let in_vr = self.extend_for_cmp(arg, ty, false);
                let op = if ty == types::I64 {
                    AluUnOp::Abs64
                } else {
                    AluUnOp::Abs32
                };
                self.vcode.push_inst(
                    Ppc64Inst::AluUn { op },
                    &[Operand::reg_def_at_start(dst), Operand::reg_use(in_vr)],
                );
            }
            Opcode::Bmask => {
                let op = match src_ty {
                    types::I8 => AluUnOp::Bmask8,
                    types::I16 => AluUnOp::Bmask16,
                    types::I32 => AluUnOp::Bmask32,
                    types::I64 => AluUnOp::Bmask64,
                    _ => {
                        return Err(InternalError(format!(
                            "ppc64 backend: unsupported bmask input type {src_ty}"
                        )));
                    }
                };
                self.vcode.push_inst(
                    Ppc64Inst::AluUn { op },
                    &[Operand::reg_def(dst), Operand::reg_use(src)],
                );
            }
            Opcode::Bnot => {
                self.vcode.push_inst(
                    Ppc64Inst::AluUn { op: AluUnOp::Bnot },
                    &[Operand::reg_def(dst), Operand::reg_use(src)],
                );
            }
            Opcode::Ireduce => {
                let op = match ty {
                    types::I8 => Some(AluUnOp::Zext8),
                    types::I16 => Some(AluUnOp::Zext16),
                    types::I32 => Some(AluUnOp::Zext32),
                    _ => None,
                };
                if let Some(op) = op {
                    self.vcode.push_inst(
                        Ppc64Inst::AluUn { op },
                        &[Operand::reg_def(dst), Operand::reg_use(src)],
                    );
                } else {
                    self.vcode.push_inst(
                        Ppc64Inst::Copy {
                            class: RegClass::Int,
                        },
                        &[Operand::reg_def(dst), Operand::reg_use(src)],
                    );
                }
            }
            Opcode::Sextend => {
                let op = match src_ty {
                    types::I8 => AluUnOp::Sext8,
                    types::I16 => AluUnOp::Sext16,
                    types::I32 => AluUnOp::Sext32,
                    _ => {
                        self.vcode.push_inst(
                            Ppc64Inst::Copy {
                                class: RegClass::Int,
                            },
                            &[Operand::reg_def(dst), Operand::reg_use(src)],
                        );
                        return Ok(());
                    }
                };
                self.vcode.push_inst(
                    Ppc64Inst::AluUn { op },
                    &[Operand::reg_def(dst), Operand::reg_use(src)],
                );
            }
            Opcode::Uextend => {
                let op = match src_ty {
                    types::I8 => AluUnOp::Zext8,
                    types::I16 => AluUnOp::Zext16,
                    types::I32 => AluUnOp::Zext32,
                    _ => {
                        self.vcode.push_inst(
                            Ppc64Inst::Copy {
                                class: RegClass::Int,
                            },
                            &[Operand::reg_def(dst), Operand::reg_use(src)],
                        );
                        return Ok(());
                    }
                };
                self.vcode.push_inst(
                    Ppc64Inst::AluUn { op },
                    &[Operand::reg_def(dst), Operand::reg_use(src)],
                );
            }
            Opcode::Clz => {
                if ty == types::I8 || ty == types::I16 {
                    let ext = self.extend_for_cmp(arg, ty, true);
                    let raw = self.vcode.alloc_vreg(RegClass::Int);
                    self.vcode.push_inst(
                        Ppc64Inst::AluUn { op: AluUnOp::Clz32 },
                        &[Operand::reg_def(raw), Operand::reg_use(ext)],
                    );
                    let bias = if ty == types::I8 { -24 } else { -16 };
                    self.vcode.push_inst(
                        Ppc64Inst::AluImm {
                            op: AluImmOp::Add,
                            imm: bias,
                        },
                        &[Operand::reg_def(dst), Operand::reg_use(raw)],
                    );
                } else {
                    let op = if ty == types::I64 {
                        AluUnOp::Clz64
                    } else {
                        AluUnOp::Clz32
                    };
                    self.vcode.push_inst(
                        Ppc64Inst::AluUn { op },
                        &[Operand::reg_def(dst), Operand::reg_use(src)],
                    );
                }
            }
            Opcode::Ctz => {
                if ty == types::I8 || ty == types::I16 {
                    let ext = self.extend_for_cmp(arg, ty, true);
                    let guarded = self.vcode.alloc_vreg(RegClass::Int);
                    let sentinel = if ty == types::I8 { 0x100 } else { 0x1_0000 };
                    self.vcode.push_inst(
                        Ppc64Inst::AluImm {
                            op: AluImmOp::Or,
                            imm: sentinel,
                        },
                        &[Operand::reg_def(guarded), Operand::reg_use(ext)],
                    );
                    self.vcode.push_inst(
                        Ppc64Inst::AluUn { op: AluUnOp::Ctz32 },
                        &[Operand::reg_def_at_start(dst), Operand::reg_use(guarded)],
                    );
                } else {
                    let op = if ty == types::I64 {
                        AluUnOp::Ctz64
                    } else {
                        AluUnOp::Ctz32
                    };
                    self.vcode.push_inst(
                        Ppc64Inst::AluUn { op },
                        &[Operand::reg_def_at_start(dst), Operand::reg_use(src)],
                    );
                }
            }
            Opcode::Popcnt => {
                let in_vr = self.extend_for_cmp(arg, ty, true);
                let op = if ty == types::I64 {
                    AluUnOp::Popcnt64
                } else {
                    AluUnOp::Popcnt32
                };
                self.vcode.push_inst(
                    Ppc64Inst::AluUn { op },
                    &[Operand::reg_def_at_start(dst), Operand::reg_use(in_vr)],
                );
            }
            Opcode::Bswap => {
                let op = match ty {
                    types::I16 => AluUnOp::Bswap16,
                    types::I32 => AluUnOp::Bswap32,
                    types::I64 => AluUnOp::Bswap64,
                    _ => {
                        return Err(InternalError(format!(
                            "ppc64 backend: unsupported bswap type {ty}"
                        )));
                    }
                };
                self.vcode.push_inst(
                    Ppc64Inst::AluUn { op },
                    &[Operand::reg_def_at_start(dst), Operand::reg_use(src)],
                );
            }
            Opcode::Fneg => {
                self.vcode.push_inst(
                    Ppc64Inst::FpUn { op: FpUnOp::Neg },
                    &[Operand::reg_def(dst), Operand::reg_use(src)],
                );
            }
            Opcode::Fabs => {
                self.vcode.push_inst(
                    Ppc64Inst::FpUn { op: FpUnOp::Abs },
                    &[Operand::reg_def(dst), Operand::reg_use(src)],
                );
            }
            Opcode::Sqrt => {
                let op = if ty == types::F32 {
                    FpUnOp::Sqrt32
                } else {
                    FpUnOp::Sqrt64
                };
                self.vcode.push_inst(
                    Ppc64Inst::FpUn { op },
                    &[Operand::reg_def(dst), Operand::reg_use(src)],
                );
            }
            Opcode::Fpromote => {
                self.vcode.push_inst(
                    Ppc64Inst::FpUn {
                        op: FpUnOp::Promote32To64,
                    },
                    &[Operand::reg_def(dst), Operand::reg_use(src)],
                );
            }
            Opcode::Fdemote => {
                self.vcode.push_inst(
                    Ppc64Inst::FpUn {
                        op: FpUnOp::Demote64To32,
                    },
                    &[Operand::reg_def(dst), Operand::reg_use(src)],
                );
            }
            Opcode::FcvtFromSint | Opcode::FcvtFromUint => {
                self.vcode.needs_fp_int_scratch = true;
                let src_signed = opcode == Opcode::FcvtFromSint;
                // Cranelift's `egraph_pass` strips `sextend`/`uextend` feeding `fcvt_from_*`, so
                // `src_ty` may be `I8` or `I16` whose upper bits are not extended to 32 bits.
                let in_vr = self.extend_for_cmp(arg, src_ty, !src_signed);
                self.vcode.push_inst(
                    Ppc64Inst::IntToFloat {
                        src_is_64: src_ty == types::I64,
                        src_signed,
                        dst_is_f32: ty == types::F32,
                    },
                    &[Operand::reg_def(dst), Operand::reg_use(in_vr)],
                );
            }
            Opcode::FcvtToSintSat
            | Opcode::FcvtToUintSat
            | Opcode::FcvtToSint
            | Opcode::FcvtToUint => {
                self.vcode.needs_fp_int_scratch = true;
                self.vcode.push_inst(
                    Ppc64Inst::FloatToIntSat {
                        dst_is_64: ty == types::I64,
                        dst_signed: matches!(opcode, Opcode::FcvtToSintSat | Opcode::FcvtToSint),
                    },
                    &[Operand::reg_def_at_start(dst), Operand::reg_use(src)],
                );
            }
            _ => {
                return Err(InternalError(format!(
                    "ppc64 backend: unsupported unary opcode {opcode:?} ({src_ty} -> {ty})"
                )));
            }
        }
        Ok(())
    }

    fn lower_bitcast(&mut self, arg: ir::Value, rv: ir::Value, ty: Type) -> Result<()> {
        let src_ty = self.val_type(arg);
        let dst = self.vreg_of(rv);
        let src = self.vreg_of(arg);
        if src_ty == ty || (src_ty.is_vector() && ty.is_vector()) {
            self.vcode.push_inst(
                Ppc64Inst::Copy {
                    class: type_reg_class(ty),
                },
                &[Operand::reg_def(dst), Operand::reg_use(src)],
            );
            return Ok(());
        }
        self.vcode.needs_fp_int_scratch = true;
        match (src_ty, ty) {
            (types::I32, types::F32) => self.vcode.push_inst(
                Ppc64Inst::BitcastIntFloat {
                    int_to_float: true,
                    is_64: false,
                },
                &[Operand::reg_def(dst), Operand::reg_use(src)],
            ),
            (types::F32, types::I32) => self.vcode.push_inst(
                Ppc64Inst::BitcastIntFloat {
                    int_to_float: false,
                    is_64: false,
                },
                &[Operand::reg_def(dst), Operand::reg_use(src)],
            ),
            (types::I64, types::F64) => self.vcode.push_inst(
                Ppc64Inst::BitcastIntFloat {
                    int_to_float: true,
                    is_64: true,
                },
                &[Operand::reg_def(dst), Operand::reg_use(src)],
            ),
            (types::F64, types::I64) => self.vcode.push_inst(
                Ppc64Inst::BitcastIntFloat {
                    int_to_float: false,
                    is_64: true,
                },
                &[Operand::reg_def(dst), Operand::reg_use(src)],
            ),
            _ => {
                return Err(InternalError(format!(
                    "ppc64 backend: unsupported bitcast {src_ty} -> {ty}"
                )));
            }
        };
        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "lowers scalar integer, float, and VMX vector binary CLIF ops"
    )]
    fn lower_binary(
        &mut self,
        opcode: Opcode,
        a: ir::Value,
        b: ir::Value,
        res_val: Option<ir::Value>,
        res_ty: Option<Type>,
    ) -> Result<()> {
        let Some(rv) = res_val else {
            return Ok(());
        };
        let dst = self.vreg_of(rv);
        let ty = res_ty.unwrap_or_else(|| self.val_type(a));

        if ty.is_vector() {
            let lhs = self.vreg_of(a);
            let rhs = self.vreg_of(b);
            let lane = type_vec_lane(ty)?;
            if matches!(opcode, Opcode::Unarrow | Opcode::Snarrow) {
                let src_lane = type_vec_lane(self.val_type(a))?;
                if !matches!(src_lane, VecLane::I16x8 | VecLane::I32x4) {
                    return Err(InternalError(format!(
                        "ppc64 backend: unsupported vector narrow source lane {src_lane:?}"
                    )));
                }
                self.vcode.push_inst(
                    Ppc64Inst::VecNarrow {
                        lane: src_lane,
                        unsigned: opcode == Opcode::Unarrow,
                    },
                    &[
                        Operand::reg_def_at_start(dst),
                        Operand::reg_use(lhs),
                        Operand::reg_use(rhs),
                    ],
                );
                return Ok(());
            }
            if matches!(opcode, Opcode::Ishl | Opcode::Ushr | Opcode::Sshr) {
                if matches!(lane, VecLane::F32x4 | VecLane::F64x2) {
                    return Err(InternalError(format!(
                        "ppc64 backend: unsupported vector shift {opcode:?} ({ty})"
                    )));
                }
                let shift_op = match opcode {
                    Opcode::Ishl => VecShiftOp::Shl,
                    Opcode::Ushr => VecShiftOp::Ushr,
                    _ => VecShiftOp::Sshr,
                };
                self.vcode.needs_vec_scratch = true;
                self.vcode.push_inst(
                    Ppc64Inst::VecShift { op: shift_op, lane },
                    &[
                        Operand::reg_def_at_start(dst),
                        Operand::reg_use(lhs),
                        Operand::reg_use(rhs),
                    ],
                );
                return Ok(());
            }
            let op = match opcode {
                Opcode::Iadd | Opcode::Fadd => VecBinOp::Add,
                Opcode::Isub | Opcode::Fsub => VecBinOp::Sub,
                Opcode::Imul | Opcode::Fmul => VecBinOp::Mul,
                Opcode::Fdiv => VecBinOp::Div,
                Opcode::SaddSat => VecBinOp::SaddSat,
                Opcode::UaddSat => VecBinOp::UaddSat,
                Opcode::SsubSat => VecBinOp::SsubSat,
                Opcode::UsubSat => VecBinOp::UsubSat,
                Opcode::Band => VecBinOp::And,
                Opcode::Bor => VecBinOp::Or,
                Opcode::Bxor => VecBinOp::Xor,
                Opcode::Smin => VecBinOp::Smin,
                Opcode::Smax => VecBinOp::Smax,
                Opcode::Umin => VecBinOp::Umin,
                Opcode::Umax => VecBinOp::Umax,
                Opcode::Fmin => VecBinOp::Fmin,
                Opcode::Fmax => VecBinOp::Fmax,
                _ => {
                    return Err(InternalError(format!(
                        "ppc64 backend: unsupported vector binary {opcode:?} ({ty})"
                    )));
                }
            };
            if matches!(lane, VecLane::I64x2 | VecLane::F64x2)
                || matches!(op, VecBinOp::Mul | VecBinOp::Div)
            {
                self.vcode.needs_vec_scratch = true;
            }
            self.vcode.push_inst(
                Ppc64Inst::VecBin { op, lane },
                &[
                    Operand::reg_def_at_start(dst),
                    Operand::reg_use(lhs),
                    Operand::reg_use(rhs),
                ],
            );
            return Ok(());
        }

        let lhs = self.vreg_of(a);

        if ty.is_float() {
            let rhs = self.vreg_of(b);
            let is_f32 = ty == types::F32;
            let op = match opcode {
                Opcode::Fadd => {
                    if is_f32 {
                        FpBinOp::Add32
                    } else {
                        FpBinOp::Add64
                    }
                }
                Opcode::Fsub => {
                    if is_f32 {
                        FpBinOp::Sub32
                    } else {
                        FpBinOp::Sub64
                    }
                }
                Opcode::Fmul => {
                    if is_f32 {
                        FpBinOp::Mul32
                    } else {
                        FpBinOp::Mul64
                    }
                }
                Opcode::Fdiv => {
                    if is_f32 {
                        FpBinOp::Div32
                    } else {
                        FpBinOp::Div64
                    }
                }
                Opcode::Fmin => {
                    if is_f32 {
                        FpBinOp::Min32
                    } else {
                        FpBinOp::Min64
                    }
                }
                Opcode::Fmax => {
                    if is_f32 {
                        FpBinOp::Max32
                    } else {
                        FpBinOp::Max64
                    }
                }
                _ => {
                    return Err(InternalError(format!(
                        "ppc64 backend: unsupported float binary {opcode:?}"
                    )));
                }
            };
            let def_op = if matches!(
                op,
                FpBinOp::Min32 | FpBinOp::Min64 | FpBinOp::Max32 | FpBinOp::Max64
            ) {
                Operand::reg_def_at_start(dst)
            } else {
                Operand::reg_def(dst)
            };
            self.vcode.push_inst(
                Ppc64Inst::FpBin { op },
                &[def_op, Operand::reg_use(lhs), Operand::reg_use(rhs)],
            );
            return Ok(());
        }

        let is_64 = ty == types::I64;
        if let Some(imm_op) = Self::binary_imm_op(opcode, ty)
            && let Some((_, imm)) = self.const_int_def(b)
        {
            self.vcode.push_inst(
                Ppc64Inst::AluImm { op: imm_op, imm },
                &[Operand::reg_def(dst), Operand::reg_use(lhs)],
            );
            return Ok(());
        }

        // Width-sensitive scalar `I8` / `I16` operations: extend operands and wrap shift/rotate
        // counts modulo 8 or 16 instead of executing as 32-bit operations.
        if ty == types::I8 || ty == types::I16 {
            let bits = i64::from(ty.bits());
            let mask = bits - 1;
            match opcode {
                Opcode::Smulhi | Opcode::Umulhi => {
                    let unsigned = opcode == Opcode::Umulhi;
                    let lx = self.extend_for_cmp(a, ty, unsigned);
                    let rx = self.extend_for_cmp(b, ty, unsigned);
                    let prod = self.vcode.alloc_vreg(RegClass::Int);
                    self.vcode.push_inst(
                        Ppc64Inst::AluBin {
                            op: AluBinOp::Mul64,
                        },
                        &[
                            Operand::reg_def(prod),
                            Operand::reg_use(lx),
                            Operand::reg_use(rx),
                        ],
                    );
                    let sh_op = if unsigned {
                        AluImmOp::Ushr64
                    } else {
                        AluImmOp::Sshr64
                    };
                    self.vcode.push_inst(
                        Ppc64Inst::AluImm {
                            op: sh_op,
                            imm: bits,
                        },
                        &[Operand::reg_def(dst), Operand::reg_use(prod)],
                    );
                    return Ok(());
                }
                Opcode::Ishl | Opcode::Ushr | Opcode::Sshr => {
                    let rhs_raw = self.vreg_of(b);
                    let cnt = self.vcode.alloc_vreg(RegClass::Int);
                    self.vcode.push_inst(
                        Ppc64Inst::AluImm {
                            op: AluImmOp::And,
                            imm: mask,
                        },
                        &[Operand::reg_def(cnt), Operand::reg_use(rhs_raw)],
                    );
                    let (in_lhs, sh_op) = match opcode {
                        Opcode::Ishl => (lhs, AluBinOp::Shl32),
                        Opcode::Ushr => (self.extend_for_cmp(a, ty, true), AluBinOp::Ushr32),
                        _ => (self.extend_for_cmp(a, ty, false), AluBinOp::Sshr32),
                    };
                    self.vcode.push_inst(
                        Ppc64Inst::AluBin { op: sh_op },
                        &[
                            Operand::reg_def(dst),
                            Operand::reg_use(in_lhs),
                            Operand::reg_use(cnt),
                        ],
                    );
                    return Ok(());
                }
                Opcode::Rotl | Opcode::Rotr => {
                    let x = self.extend_for_cmp(a, ty, true);
                    let rhs_raw = self.vreg_of(b);
                    let sh = self.vcode.alloc_vreg(RegClass::Int);
                    self.vcode.push_inst(
                        Ppc64Inst::AluImm {
                            op: AluImmOp::And,
                            imm: mask,
                        },
                        &[Operand::reg_def(sh), Operand::reg_use(rhs_raw)],
                    );
                    let neg_sh = self.vcode.alloc_vreg(RegClass::Int);
                    self.vcode.push_inst(
                        Ppc64Inst::AluUn { op: AluUnOp::Neg32 },
                        &[Operand::reg_def(neg_sh), Operand::reg_use(sh)],
                    );
                    let inv_sh = self.vcode.alloc_vreg(RegClass::Int);
                    self.vcode.push_inst(
                        Ppc64Inst::AluImm {
                            op: AluImmOp::And,
                            imm: mask,
                        },
                        &[Operand::reg_def(inv_sh), Operand::reg_use(neg_sh)],
                    );
                    let (op1, op2) = if opcode == Opcode::Rotl {
                        (AluBinOp::Shl32, AluBinOp::Ushr32)
                    } else {
                        (AluBinOp::Ushr32, AluBinOp::Shl32)
                    };
                    let p1 = self.vcode.alloc_vreg(RegClass::Int);
                    self.vcode.push_inst(
                        Ppc64Inst::AluBin { op: op1 },
                        &[
                            Operand::reg_def(p1),
                            Operand::reg_use(x),
                            Operand::reg_use(sh),
                        ],
                    );
                    let p2 = self.vcode.alloc_vreg(RegClass::Int);
                    self.vcode.push_inst(
                        Ppc64Inst::AluBin { op: op2 },
                        &[
                            Operand::reg_def(p2),
                            Operand::reg_use(x),
                            Operand::reg_use(inv_sh),
                        ],
                    );
                    self.vcode.push_inst(
                        Ppc64Inst::AluBin { op: AluBinOp::Or },
                        &[
                            Operand::reg_def(dst),
                            Operand::reg_use(p1),
                            Operand::reg_use(p2),
                        ],
                    );
                    return Ok(());
                }
                Opcode::Sdiv
                | Opcode::Srem
                | Opcode::Udiv
                | Opcode::Urem
                | Opcode::Smin
                | Opcode::Smax
                | Opcode::Umin
                | Opcode::Umax => {
                    let unsigned = matches!(
                        opcode,
                        Opcode::Udiv | Opcode::Urem | Opcode::Umin | Opcode::Umax
                    );
                    let lx = self.extend_for_cmp(a, ty, unsigned);
                    let rx = self.extend_for_cmp(b, ty, unsigned);
                    let op = match opcode {
                        Opcode::Sdiv => AluBinOp::Sdiv32,
                        Opcode::Srem => AluBinOp::Srem32,
                        Opcode::Udiv => AluBinOp::Udiv32,
                        Opcode::Urem => AluBinOp::Urem32,
                        Opcode::Smin => AluBinOp::Smin32,
                        Opcode::Smax => AluBinOp::Smax32,
                        Opcode::Umin => AluBinOp::Umin32,
                        _ => AluBinOp::Umax32,
                    };
                    let def_op = if matches!(opcode, Opcode::Sdiv | Opcode::Udiv) {
                        Operand::reg_def(dst)
                    } else {
                        Operand::reg_def_at_start(dst)
                    };
                    self.vcode.push_inst(
                        Ppc64Inst::AluBin { op },
                        &[def_op, Operand::reg_use(lx), Operand::reg_use(rx)],
                    );
                    return Ok(());
                }
                _ => {}
            }
        }

        let rhs = self.vreg_of(b);
        let op = match opcode {
            Opcode::Iadd => AluBinOp::Add,
            Opcode::Isub => AluBinOp::Sub,
            Opcode::Imul => {
                if is_64 {
                    AluBinOp::Mul64
                } else {
                    AluBinOp::Mul32
                }
            }
            Opcode::Smulhi => {
                if is_64 {
                    AluBinOp::Smulhi64
                } else {
                    AluBinOp::Smulhi32
                }
            }
            Opcode::Umulhi => {
                if is_64 {
                    AluBinOp::Umulhi64
                } else {
                    AluBinOp::Umulhi32
                }
            }
            Opcode::Sdiv => {
                if is_64 {
                    AluBinOp::Sdiv64
                } else {
                    AluBinOp::Sdiv32
                }
            }
            Opcode::Udiv => {
                if is_64 {
                    AluBinOp::Udiv64
                } else {
                    AluBinOp::Udiv32
                }
            }
            Opcode::Srem => {
                if is_64 {
                    AluBinOp::Srem64
                } else {
                    AluBinOp::Srem32
                }
            }
            Opcode::Urem => {
                if is_64 {
                    AluBinOp::Urem64
                } else {
                    AluBinOp::Urem32
                }
            }
            Opcode::Band => AluBinOp::And,
            Opcode::Bor => AluBinOp::Or,
            Opcode::Bxor => AluBinOp::Xor,
            Opcode::Ishl => {
                if is_64 {
                    AluBinOp::Shl64
                } else {
                    AluBinOp::Shl32
                }
            }
            Opcode::Ushr => {
                if is_64 {
                    AluBinOp::Ushr64
                } else {
                    AluBinOp::Ushr32
                }
            }
            Opcode::Sshr => {
                if is_64 {
                    AluBinOp::Sshr64
                } else {
                    AluBinOp::Sshr32
                }
            }
            Opcode::Rotl => {
                if is_64 {
                    AluBinOp::Rotl64
                } else {
                    AluBinOp::Rotl32
                }
            }
            Opcode::Rotr => {
                if is_64 {
                    AluBinOp::Rotr64
                } else {
                    AluBinOp::Rotr32
                }
            }
            Opcode::Smin => {
                if is_64 {
                    AluBinOp::Smin64
                } else {
                    AluBinOp::Smin32
                }
            }
            Opcode::Smax => {
                if is_64 {
                    AluBinOp::Smax64
                } else {
                    AluBinOp::Smax32
                }
            }
            Opcode::Umin => {
                if is_64 {
                    AluBinOp::Umin64
                } else {
                    AluBinOp::Umin32
                }
            }
            Opcode::Umax => {
                if is_64 {
                    AluBinOp::Umax64
                } else {
                    AluBinOp::Umax32
                }
            }
            _ => {
                return Err(InternalError(format!(
                    "ppc64 backend: unsupported integer binary {opcode:?} ({ty})"
                )));
            }
        };
        let needs_early_def = matches!(
            op,
            AluBinOp::Srem32
                | AluBinOp::Srem64
                | AluBinOp::Urem32
                | AluBinOp::Urem64
                | AluBinOp::Smin32
                | AluBinOp::Smin64
                | AluBinOp::Smax32
                | AluBinOp::Smax64
                | AluBinOp::Umin32
                | AluBinOp::Umin64
                | AluBinOp::Umax32
                | AluBinOp::Umax64
                | AluBinOp::Rotr32
                | AluBinOp::Rotr64
        );
        let def_op = if needs_early_def {
            Operand::reg_def_at_start(dst)
        } else {
            Operand::reg_def(dst)
        };
        self.vcode.push_inst(
            Ppc64Inst::AluBin { op },
            &[def_op, Operand::reg_use(lhs), Operand::reg_use(rhs)],
        );
        Ok(())
    }

    fn lower_ternary(
        &mut self,
        opcode: Opcode,
        args: [ir::Value; 3],
        res_val: Option<ir::Value>,
        res_ty: Option<Type>,
    ) -> Result<()> {
        let Some(rv) = res_val else {
            return Ok(());
        };
        let dst = self.vreg_of(rv);
        let ty = res_ty.unwrap_or_else(|| self.val_type(args[1]));
        match opcode {
            Opcode::Select => {
                let cond_ty = self.val_type(args[0]);
                let cond = self.extend_for_cmp(args[0], cond_ty, true);
                let a = self.vreg_of(args[1]);
                let b = self.vreg_of(args[2]);
                self.vcode.push_inst(
                    Ppc64Inst::Select {
                        class: type_reg_class(ty),
                        cond_is_64: cond_ty == types::I64,
                    },
                    &[
                        Operand::reg_def_at_start(dst),
                        Operand::reg_use(cond),
                        Operand::reg_use(a),
                        Operand::reg_use(b),
                    ],
                );
            }
            Opcode::Fma => {
                let a = self.vreg_of(args[0]);
                let b = self.vreg_of(args[1]);
                let c = self.vreg_of(args[2]);
                if ty.is_vector() {
                    let lane = type_vec_lane(ty)?;
                    if lane == VecLane::F64x2 {
                        self.vcode.needs_vec_scratch = true;
                    }
                    self.vcode.push_inst(
                        Ppc64Inst::VecFma { lane },
                        &[
                            Operand::reg_def_at_start(dst),
                            Operand::reg_use(a),
                            Operand::reg_use(b),
                            Operand::reg_use(c),
                        ],
                    );
                } else {
                    self.vcode.push_inst(
                        Ppc64Inst::FpFma {
                            is_f32: ty == types::F32,
                        },
                        &[
                            Operand::reg_def(dst),
                            Operand::reg_use(a),
                            Operand::reg_use(b),
                            Operand::reg_use(c),
                        ],
                    );
                }
            }
            Opcode::Bitselect => {
                let mask = self.vreg_of(args[0]);
                let if_one = self.vreg_of(args[1]);
                let if_zero = self.vreg_of(args[2]);
                if ty.is_vector() {
                    self.vcode.push_inst(
                        Ppc64Inst::VecBitselect,
                        &[
                            Operand::reg_def_at_start(dst),
                            Operand::reg_use(mask),
                            Operand::reg_use(if_one),
                            Operand::reg_use(if_zero),
                        ],
                    );
                } else if ty.is_int() {
                    // Scalar bitwise select: `if_zero ^ ((if_one ^ if_zero) & mask)`.
                    let diff = self.vcode.alloc_vreg(RegClass::Int);
                    let masked = self.vcode.alloc_vreg(RegClass::Int);
                    self.vcode.push_inst(
                        Ppc64Inst::AluBin { op: AluBinOp::Xor },
                        &[
                            Operand::reg_def(diff),
                            Operand::reg_use(if_one),
                            Operand::reg_use(if_zero),
                        ],
                    );
                    self.vcode.push_inst(
                        Ppc64Inst::AluBin { op: AluBinOp::And },
                        &[
                            Operand::reg_def(masked),
                            Operand::reg_use(diff),
                            Operand::reg_use(mask),
                        ],
                    );
                    self.vcode.push_inst(
                        Ppc64Inst::AluBin { op: AluBinOp::Xor },
                        &[
                            Operand::reg_def(dst),
                            Operand::reg_use(if_zero),
                            Operand::reg_use(masked),
                        ],
                    );
                } else {
                    return Err(InternalError(format!(
                        "ppc64 backend: unsupported bitselect type {ty}"
                    )));
                }
            }
            _ => {
                return Err(InternalError(format!(
                    "ppc64 backend: unsupported ternary opcode {opcode:?}"
                )));
            }
        }
        Ok(())
    }

    fn lower_vec_icmp(
        &mut self,
        cc: IntCC,
        ty: Type,
        a: ir::Value,
        b: ir::Value,
        dst: VReg,
    ) -> Result<()> {
        let lane = type_vec_lane(ty)?;
        let lhs = self.vreg_of(a);
        let rhs = self.vreg_of(b);
        if matches!(lane, VecLane::I64x2) {
            self.vcode.needs_vec_scratch = true;
        }
        let op = match cc {
            IntCC::Equal => VecBinOp::CmpEq,
            IntCC::SignedGreaterThan => VecBinOp::CmpGtS,
            IntCC::UnsignedGreaterThan => VecBinOp::CmpGtU,
            IntCC::SignedLessThan => VecBinOp::CmpLtS,
            IntCC::UnsignedLessThan => VecBinOp::CmpLtU,
            IntCC::NotEqual => {
                let tmp = self.vcode.alloc_vreg(RegClass::Vector);
                self.vcode.push_inst(
                    Ppc64Inst::VecBin {
                        op: VecBinOp::CmpEq,
                        lane,
                    },
                    &[
                        Operand::reg_def_at_start(tmp),
                        Operand::reg_use(lhs),
                        Operand::reg_use(rhs),
                    ],
                );
                self.vcode.push_inst(
                    Ppc64Inst::VecUn {
                        op: VecUnOp::Not,
                        lane,
                    },
                    &[Operand::reg_def_at_start(dst), Operand::reg_use(tmp)],
                );
                return Ok(());
            }
            IntCC::SignedLessThanOrEqual
            | IntCC::UnsignedLessThanOrEqual
            | IntCC::SignedGreaterThanOrEqual
            | IntCC::UnsignedGreaterThanOrEqual => {
                let inv_op = match cc {
                    IntCC::SignedLessThanOrEqual => VecBinOp::CmpGtS,
                    IntCC::UnsignedLessThanOrEqual => VecBinOp::CmpGtU,
                    IntCC::SignedGreaterThanOrEqual => VecBinOp::CmpLtS,
                    _ => VecBinOp::CmpLtU,
                };
                let tmp = self.vcode.alloc_vreg(RegClass::Vector);
                self.vcode.push_inst(
                    Ppc64Inst::VecBin { op: inv_op, lane },
                    &[
                        Operand::reg_def_at_start(tmp),
                        Operand::reg_use(lhs),
                        Operand::reg_use(rhs),
                    ],
                );
                self.vcode.push_inst(
                    Ppc64Inst::VecUn {
                        op: VecUnOp::Not,
                        lane,
                    },
                    &[Operand::reg_def_at_start(dst), Operand::reg_use(tmp)],
                );
                return Ok(());
            }
        };
        self.vcode.push_inst(
            Ppc64Inst::VecBin { op, lane },
            &[
                Operand::reg_def_at_start(dst),
                Operand::reg_use(lhs),
                Operand::reg_use(rhs),
            ],
        );
        Ok(())
    }

    fn lower_vec_fcmp(
        &mut self,
        cc: FloatCC,
        ty: Type,
        a: ir::Value,
        b: ir::Value,
        dst: VReg,
    ) -> Result<()> {
        let lane = type_vec_lane(ty)?;
        let lhs = self.vreg_of(a);
        let rhs = self.vreg_of(b);
        if matches!(lane, VecLane::F64x2) {
            self.vcode.needs_vec_scratch = true;
        }
        match cc {
            FloatCC::Equal => {
                self.vcode.push_inst(
                    Ppc64Inst::VecBin {
                        op: VecBinOp::CmpEq,
                        lane,
                    },
                    &[
                        Operand::reg_def_at_start(dst),
                        Operand::reg_use(lhs),
                        Operand::reg_use(rhs),
                    ],
                );
            }
            FloatCC::GreaterThan => {
                self.vcode.push_inst(
                    Ppc64Inst::VecBin {
                        op: VecBinOp::CmpGtF,
                        lane,
                    },
                    &[
                        Operand::reg_def_at_start(dst),
                        Operand::reg_use(lhs),
                        Operand::reg_use(rhs),
                    ],
                );
            }
            FloatCC::GreaterThanOrEqual => {
                self.vcode.push_inst(
                    Ppc64Inst::VecBin {
                        op: VecBinOp::CmpGeF,
                        lane,
                    },
                    &[
                        Operand::reg_def_at_start(dst),
                        Operand::reg_use(lhs),
                        Operand::reg_use(rhs),
                    ],
                );
            }
            FloatCC::LessThan => {
                self.vcode.push_inst(
                    Ppc64Inst::VecBin {
                        op: VecBinOp::CmpGtF,
                        lane,
                    },
                    &[
                        Operand::reg_def_at_start(dst),
                        Operand::reg_use(rhs),
                        Operand::reg_use(lhs),
                    ],
                );
            }
            FloatCC::LessThanOrEqual => {
                self.vcode.push_inst(
                    Ppc64Inst::VecBin {
                        op: VecBinOp::CmpGeF,
                        lane,
                    },
                    &[
                        Operand::reg_def_at_start(dst),
                        Operand::reg_use(rhs),
                        Operand::reg_use(lhs),
                    ],
                );
            }
            FloatCC::NotEqual => {
                let tmp = self.vcode.alloc_vreg(RegClass::Vector);
                self.vcode.push_inst(
                    Ppc64Inst::VecBin {
                        op: VecBinOp::CmpEq,
                        lane,
                    },
                    &[
                        Operand::reg_def_at_start(tmp),
                        Operand::reg_use(lhs),
                        Operand::reg_use(rhs),
                    ],
                );
                self.vcode.push_inst(
                    Ppc64Inst::VecUn {
                        op: VecUnOp::Not,
                        lane,
                    },
                    &[Operand::reg_def_at_start(dst), Operand::reg_use(tmp)],
                );
            }
            _ => {
                return Err(InternalError(format!(
                    "ppc64 backend: unsupported vector float compare {cc:?}"
                )));
            }
        }
        Ok(())
    }

    fn lower_call(
        &mut self,
        target: CallTargetKind,
        callee: Option<ir::Value>,
        args: &[ir::Value],
        sig_params: &[AbiParam],
        res_val: Option<ir::Value>,
        res_ty: Option<Type>,
    ) -> Result<()> {
        self.vcode.has_calls = true;
        let mut ops: Vec<Operand> = Vec::with_capacity(args.len() + 2);
        let ret_reg: Option<PReg> = if let Some(rv) = res_val {
            let ty = res_ty.unwrap_or(types::I64);
            let vr = self.vreg_of(rv);
            let preg = if ty.is_vector() {
                Vr(2).preg()
            } else if ty.is_float() {
                Fpr::F1.preg()
            } else {
                Gpr::R3.preg()
            };
            ops.push(Operand::reg_fixed_def(vr, preg));
            Some(preg)
        } else {
            None
        };

        let indirect_op_idx = if let Some(callee_val) = callee {
            let idx = u8::try_from(ops.len()).unwrap_or(0);
            let vr = self.vreg_of(callee_val);
            ops.push(Operand::reg_use(vr));
            Some(idx)
        } else {
            None
        };

        // Unified parameter save area doubleword slot index: slots 0..7 map to r3..r10,
        // and any argument spilled to memory resides at `sp + base + (slot - 8) * 8`.
        let mut param_slot = 0usize;
        let mut fp_idx = 0usize;
        let mut vec_idx = 0usize;

        for (arg_idx, &arg) in args.iter().enumerate() {
            let ty = self.val_type(arg);
            let mut vr = self.vreg_of(arg);
            if let Some(ext) = sig_params.get(arg_idx).map(|p| p.extension) {
                vr = self.apply_abi_extension(vr, ty, ext);
            }
            if ty.is_vector() {
                // PowerPC64 ELF AltiVec ABI reserves a 16-byte-aligned pair of doubleword slots
                // in the parameter save area for each 128-bit vector parameter.
                param_slot = ((param_slot + 1) & !1) + 2;
                if let Some(&vreg_abi) = VEC_ARG_REGS.get(vec_idx) {
                    vec_idx += 1;
                    ops.push(Operand::reg_fixed_use(vr, vreg_abi.preg()));
                } else {
                    return Err(InternalError(
                        "ppc64 backend: >12 vector call arguments not supported".to_owned(),
                    ));
                }
            } else if ty.is_float() {
                let slot = param_slot;
                param_slot += 1;
                if let Some(&freg_abi) = FLOAT_ARG_REGS.get(fp_idx) {
                    fp_idx += 1;
                    ops.push(Operand::reg_fixed_use(vr, freg_abi.preg()));
                } else {
                    let slot_index = u16::try_from(slot.saturating_sub(8)).map_err(|_| {
                        InternalError("ppc64 outgoing stack arg overflow".to_owned())
                    })?;
                    self.vcode.push_inst(
                        Ppc64Inst::StoreOutgoingStackArg {
                            slot_index,
                            is_float: true,
                            is_f32: ty == types::F32,
                        },
                        &[Operand::reg_use(vr)],
                    );
                }
            } else {
                let slot = param_slot;
                param_slot += 1;
                if let Some(&greg_abi) = INT_ARG_REGS.get(slot) {
                    ops.push(Operand::reg_fixed_use(vr, greg_abi.preg()));
                } else {
                    let slot_index = u16::try_from(slot.saturating_sub(8)).map_err(|_| {
                        InternalError("ppc64 outgoing stack arg overflow".to_owned())
                    })?;
                    self.vcode.push_inst(
                        Ppc64Inst::StoreOutgoingStackArg {
                            slot_index,
                            is_float: false,
                            is_f32: false,
                        },
                        &[Operand::reg_use(vr)],
                    );
                }
            }
        }

        let extra_slots = param_slot.saturating_sub(8);
        if extra_slots > self.vcode.max_outgoing_stack_args {
            self.vcode.max_outgoing_stack_args = extra_slots;
        }

        self.vcode.push_inst(
            Ppc64Inst::Call {
                target,
                ret_reg,
                indirect_op_idx,
            },
            &ops,
        );
        Ok(())
    }

    fn lower_brif(
        &mut self,
        blk: ir::Block,
        ra_blk: RaBlock,
        arg: ir::Value,
        blocks: [BlockCall; 2],
    ) -> Result<()> {
        let then_clif = blocks[0].block(&self.func.dfg.value_lists);
        let else_clif = blocks[1].block(&self.func.dfg.value_lists);
        let then_args: Vec<VReg> = block_call_values(self.func, blocks[0])
            .into_iter()
            .map(|v| self.vreg_of(v))
            .collect();
        let else_args: Vec<VReg> = block_call_values(self.func, blocks[1])
            .into_iter()
            .map(|v| self.vreg_of(v))
            .collect();

        // Degenerate `brif` targeting the exact same block with identical args -> plain Jump.
        if then_clif == else_clif && then_args == else_args {
            let target_ra = *self
                .blk_map
                .get(&then_clif)
                .ok_or_else(|| InternalError("missing brif target".to_owned()))?;
            self.vcode
                .push_inst(Ppc64Inst::Jump { target: target_ra }, &[]);
            let info = &mut self.vcode.blocks[ra_blk.index()];
            info.succs.push(target_ra);
            info.succ_args.push(then_args);
            return Ok(());
        }

        // Static Cell PPE branch prediction hint:
        // - Cold target (throw/deopt/slow-path) -> hint NOT taken (`Some(false)`)
        // - Cold else -> hint TAKEN (`Some(true)`)
        // - Backward loop backedge -> hint TAKEN (`Some(true)`)
        let cur_ord = self.blk_order.get(&blk).copied().unwrap_or(0);
        let then_ord = self.blk_order.get(&then_clif).copied().unwrap_or(0);
        let then_cold = self.func.layout.is_cold(then_clif);
        let else_cold = self.func.layout.is_cold(else_clif);
        let likely_taken = if then_cold && !else_cold {
            Some(false)
        } else if (else_cold && !then_cold) || then_ord <= cur_ord {
            Some(true)
        } else {
            None
        };

        let same_target = then_clif == else_clif;
        let then_ra = self.resolve_multi_succ_edge(then_clif, then_args, same_target)?;
        let else_ra = self.resolve_multi_succ_edge(else_clif, else_args, same_target)?;

        // Check for fused `icmp(a, b)` + `brif(cond)`.
        let resolved = self.resolve(arg);
        if let ValueDef::Result(def_inst, 0) = self.func.dfg.value_def(resolved)
            && self.fused_insts.contains(&def_inst)
            && let InstructionData::IntCompare { cond, args, .. } = self.func.dfg.insts[def_inst]
        {
            let kind = map_int_cc(cond);
            let ty = self.val_type(args[0]);
            let is_64 = ty == types::I64;
            let lhs = self.vreg_of(args[0]);
            // Also check if RHS is an `Iconst` fitting in signed/unsigned 16-bit immediate!
            let rhs_res = self.resolve(args[1]);
            let imm_opt = if let ValueDef::Result(c_inst, 0) = self.func.dfg.value_def(rhs_res)
                && let InstructionData::UnaryImm {
                    opcode: Opcode::Iconst,
                    imm,
                } = self.func.dfg.insts[c_inst]
            {
                let v = imm.bits();
                if kind.is_unsigned() {
                    u16::try_from(v).ok().map(u16::cast_signed)
                } else {
                    i16::try_from(v).ok()
                }
            } else {
                None
            };
            if let Some(imm16) = imm_opt {
                self.vcode.push_inst(
                    Ppc64Inst::BranchIntCmpImm {
                        kind,
                        is_64,
                        imm: imm16,
                        then_target: then_ra,
                        else_target: else_ra,
                        likely_taken,
                    },
                    &[Operand::reg_use(lhs)],
                );
            } else {
                let rhs = self.vreg_of(args[1]);
                self.vcode.push_inst(
                    Ppc64Inst::BranchIntCmp {
                        kind,
                        is_64,
                        then_target: then_ra,
                        else_target: else_ra,
                        likely_taken,
                    },
                    &[Operand::reg_use(lhs), Operand::reg_use(rhs)],
                );
            }
        } else {
            let cond_ty = self.val_type(arg);
            let cond_vr = self.extend_for_cmp(arg, cond_ty, true);
            self.vcode.push_inst(
                Ppc64Inst::BranchIf {
                    is_64: cond_ty == types::I64,
                    then_target: then_ra,
                    else_target: else_ra,
                    likely_taken,
                },
                &[Operand::reg_use(cond_vr)],
            );
        }

        let info = &mut self.vcode.blocks[ra_blk.index()];
        info.succs.push(then_ra);
        info.succs.push(else_ra);
        // Any blockparams were moved onto trampoline edges if needed; direct targets have none.
        info.succ_args.push(Vec::new());
        info.succ_args.push(Vec::new());
        Ok(())
    }

    fn lower_branch_table(
        &mut self,
        ra_blk: RaBlock,
        arg: ir::Value,
        table: ir::JumpTable,
    ) -> Result<()> {
        let jt = &self.func.stencil.dfg.jump_tables[table];
        let def_bc = jt.default_block();
        let entry_bcs: Vec<BlockCall> = jt.as_slice().to_vec();

        // Deduplicate `(target_block, args)` pairs across jump-table arms so `regalloc2` sees
        // each unique successor block at most once, always split via trampoline if multi-pred or
        // carrying block arguments.
        let mut edge_cache: AHashMap<(ir::Block, Vec<VReg>), RaBlock> = AHashMap::new();
        let mut unique_succs: Vec<RaBlock> = Vec::new();
        let mut resolve_arm = |this: &mut Self, bc: BlockCall| -> Result<RaBlock> {
            let clif_blk = bc.block(&this.func.dfg.value_lists);
            let arg_vregs: Vec<VReg> = block_call_values(this.func, bc)
                .into_iter()
                .map(|v| this.vreg_of(v))
                .collect();
            let key = (clif_blk, arg_vregs.clone());
            if let Some(&cached) = edge_cache.get(&key) {
                return Ok(cached);
            }
            let ra_target = this.resolve_multi_succ_edge(clif_blk, arg_vregs, true)?;
            edge_cache.insert(key, ra_target);
            unique_succs.push(ra_target);
            Ok(ra_target)
        };

        let default_target = resolve_arm(self, def_bc)?;
        let mut targets = Vec::with_capacity(entry_bcs.len());
        for bc in entry_bcs {
            targets.push(resolve_arm(self, bc)?);
        }

        let idx_vr = self.vreg_of(arg);
        self.vcode.push_inst(
            Ppc64Inst::JumpTable {
                default_target,
                targets,
            },
            &[Operand::reg_use(idx_vr)],
        );

        let info = &mut self.vcode.blocks[ra_blk.index()];
        for succ in unique_succs {
            info.succs.push(succ);
            info.succ_args.push(Vec::new());
        }
        Ok(())
    }
}

/// Lowers an optimized Cranelift [`Function`] into [`Ppc64VCode`] ready for `regalloc2`.
pub(crate) fn lower_clif_to_vcode(func: &Function) -> Result<Ppc64VCode> {
    let reachable = collect_reachable_blocks(func);
    if reachable.is_empty() {
        return Err(InternalError(
            "ppc64 backend: empty CLIF function".to_owned(),
        ));
    }
    let lowerer = Lowerer::new(func, &reachable);
    lowerer.lower_all(&reachable)
}
