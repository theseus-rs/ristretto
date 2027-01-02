//! Virtual-register MIPS32 O32 IR (`MipsVCode`) implementing [`regalloc2::Function`].
//!
//! All values live in 32-bit `RegClass::Int` virtual registers (`I8`/`I16`/`I32`/`F32` occupy 1
//! `VReg`; `I64`/`F64` occupy a little-endian `(lo, hi)` `VReg` pair).

#![expect(
    clippy::indexing_slicing,
    reason = "dense regalloc2::Function block/inst/operand tables are indexed by validated IDs"
)]

use super::regs::{Gpr, call_clobbers};
use super::softfloat::MipsBuiltin;
use regalloc2::{Block, Inst, InstRange, Operand, PReg, PRegSet, RegClass, VReg};

/// 32-bit or 64-bit integer comparison kind.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum IntCmpKind {
    Eq,
    Ne,
    Slt,
    Sle,
    Sgt,
    Sge,
    Ult,
    Ule,
    Ugt,
    Uge,
}

impl IntCmpKind {
    #[inline]
    pub(crate) const fn invert(self) -> Self {
        match self {
            Self::Eq => Self::Ne,
            Self::Ne => Self::Eq,
            Self::Slt => Self::Sge,
            Self::Sle => Self::Sgt,
            Self::Sgt => Self::Sle,
            Self::Sge => Self::Slt,
            Self::Ult => Self::Uge,
            Self::Ule => Self::Ugt,
            Self::Ugt => Self::Ule,
            Self::Uge => Self::Ult,
        }
    }
}

/// Scalar memory load width & signedness (32-bit word result; 64-bit loads use two 32-bit loads).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LoadKind32 {
    U8,
    S8,
    U16,
    S16,
    I32,
}

/// Scalar memory store width (32-bit word source; 64-bit stores use two 32-bit stores).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum StoreKind32 {
    I8,
    I16,
    I32,
}

/// 32-bit atomic RMW operation kind.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AtomicRmwKind {
    Xchg,
    Add,
    Sub,
    And,
    Or,
    Xor,
}

/// 32-bit integer binary ALU op.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Alu32BinOp {
    Add,
    Sub,
    Mul,
    Smulhi,
    Umulhi,
    Sdiv,
    Udiv,
    Srem,
    Urem,
    And,
    Or,
    Xor,
    Shl,
    Ushr,
    Sshr,
    Rotl,
    Rotr,
    Smin,
    Smax,
    Umin,
    Umax,
}

/// 32-bit integer immediate ALU op.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Alu32ImmOp {
    Add,
    And,
    Or,
    Xor,
    Shl,
    Ushr,
    Sshr,
    Rotl,
    Rotr,
}

/// 32-bit integer unary ALU op.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Alu32UnOp {
    Neg,
    Abs,
    Bnot,
    Bmask,
    Sext8,
    Sext16,
    Zext8,
    Zext16,
    Bswap16,
    Bswap32,
}

/// Call target for a MIPS32 O32 `jalr $t9` call instruction.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CallTargetKind {
    /// Runtime VM helper index resolved via `HelperDecls` at arena publish time.
    Helper(u32),
    /// Internal MIPS32 soft-float / 64-bit div / `portable_atomic` builtin.
    Builtin(MipsBuiltin),
    /// Direct recursive self-call to offset 0 of the current function.
    SelfCall,
    /// Indirect function pointer passed as an extra operand (`VReg`).
    Indirect,
}

/// Explicit CLIF stack slot metadata.
#[derive(Clone, Copy, Debug)]
pub(crate) struct StackSlotInfo {
    pub(crate) size: u32,
    pub(crate) align_shift: u8,
}

/// Per-block metadata for `regalloc2` and hot/cold block layout.
#[derive(Clone, Debug)]
pub(crate) struct BlockInfo {
    pub(crate) inst_start: u32,
    pub(crate) inst_end: u32,
    pub(crate) params: Vec<VReg>,
    pub(crate) succs: Vec<Block>,
    pub(crate) preds: Vec<Block>,
    pub(crate) is_cold: bool,
}

/// MIPS32 virtual instruction.
#[derive(Clone, Debug)]
pub(crate) enum MipsInst {
    /// Entry-block register-parameter anchor (`def(fixed $a0..$a3)`).
    ArgDef,
    /// Load a 32-bit incoming stack argument at `[caller_sp + byte_off]` (`def(dst)`).
    LoadIncomingStackArg { byte_off: i32 },
    /// Store a 32-bit outgoing call argument to `[sp + byte_off]` (`use(val)`).
    StoreOutgoingStackArg { byte_off: i32 },
    /// Materialize a 32-bit integer constant (`def(dst)`).
    Imm32 { val: u32 },
    /// Register-to-register 32-bit copy (`def(dst), use(src)`).
    Mov,
    /// Address of an explicit CLIF stack slot (`def(dst)`).
    StackAddr { slot: u32, offset: i32 },
    /// 32-bit binary ALU (`def(dst), use(lhs), use(rhs)`).
    Alu32Bin { op: Alu32BinOp },
    /// 32-bit immediate ALU (`def(dst), use(lhs)`).
    Alu32Imm { op: Alu32ImmOp, imm: i32 },
    /// 32-bit unary ALU (`def(dst), use(src)`).
    Alu32Un { op: Alu32UnOp },
    /// 64-bit add (`def(d_lo), def(d_hi), use(a_lo), use(a_hi), use(b_lo), use(b_hi)`).
    Add64,
    /// 64-bit sub (`def(d_lo), def(d_hi), use(a_lo), use(a_hi), use(b_lo), use(b_hi)`).
    Sub64,
    /// 64-bit mul (`def(d_lo), def(d_hi), use(a_lo), use(a_hi), use(b_lo), use(b_hi)`).
    Mul64,
    /// 64-bit shift by register (`def(d_lo), def(d_hi), use(a_lo), use(a_hi), use(sh)`).
    Shift64 { kind: Shift64Kind },
    /// 64-bit shift by constant (`def(d_lo), def(d_hi), use(a_lo), use(a_hi)`).
    Shift64Imm { kind: Shift64Kind, amt: u8 },
    /// 32-bit integer comparison producing 0 or 1 (`def(dst), use(lhs), use(rhs)`).
    Cmp32 { kind: IntCmpKind },
    /// 64-bit integer comparison producing 0 or 1 (`def(dst), use(a_lo), use(a_hi), use(b_lo), use(b_hi)`).
    Cmp64 { kind: IntCmpKind },
    /// Branchless 32-bit select (`def(dst), use(cond), use(t_val), use(f_val)`).
    Select32,
    /// Scalar 8/16/32-bit load from `[base + offset]` (`def(dst), use(base)`).
    Load32 {
        kind: LoadKind32,
        offset: i32,
        aligned: bool,
    },
    /// Scalar 8/16/32-bit store to `[base + offset]` (`use(val), use(base)`).
    Store32 {
        kind: StoreKind32,
        offset: i32,
        aligned: bool,
    },
    /// 64-bit load from `[base + offset]` (`def(d_lo), def(d_hi), use(base)`).
    Load64 { offset: i32, aligned: bool },
    /// 64-bit store to `[base + offset]` (`use(v_lo), use(v_hi), use(base)`).
    Store64 { offset: i32, aligned: bool },
    /// Explicit stack-slot 32-bit load (`def(dst)`).
    StackLoad32 { slot: u32, offset: i32 },
    /// Explicit stack-slot 32-bit store (`use(val)`).
    StackStore32 { slot: u32, offset: i32 },
    /// Explicit stack-slot 64-bit load (`def(d_lo), def(d_hi)`).
    StackLoad64 { slot: u32, offset: i32 },
    /// Explicit stack-slot 64-bit store (`use(v_lo), use(v_hi)`).
    StackStore64 { slot: u32, offset: i32 },
    /// Full MIPS `sync` memory fence (0 operands).
    Fence,
    /// 32-bit/sub-word atomic load (`[sync] + lw/lhu/lbu + sync`) (`def(dst), use(addr)`).
    /// When `acquire_only` is true (VM-internal IC Acquire loads), omits the leading `sync`.
    AtomicLoad32 { bytes: u8, acquire_only: bool },
    /// 32-bit/sub-word atomic store (`sync` + `sw`/`sh`/`sb` + `sync`) (`use(val), use(addr)`).
    AtomicStore32 { bytes: u8 },
    /// 32-bit/sub-word `ll`/`sc` CAS returning previous value (`def(old), use(addr), use(exp), use(new)`).
    AtomicCas32 { bytes: u8 },
    /// 32-bit/sub-word `ll`/`sc` RMW returning previous value:
    /// - 4-byte: `def(old), use(addr), use(val)`
    /// - 1/2-byte: `def(old), use(addr), use(val), early_def(tmp_old), early_def(tmp_new)`
    AtomicRmw32 { op: AtomicRmwKind, bytes: u8 },
    /// O32 call (`jalr $t9`): operands = `[fixed $a0..$a3 uses, optional indirect target, fixed $v0/$v1 defs]`.
    Call {
        target: CallTargetKind,
        clobbers: PRegSet,
    },
    /// Unconditional branch to `target`.
    Jump { target: Block },
    /// Conditional branch on 32-bit nonzero (`use(cond)`).
    BranchNz {
        true_target: Block,
        false_target: Block,
    },
    /// Fused 32-bit compare-and-branch (`use(lhs), use(rhs)`).
    BranchCmp32 {
        kind: IntCmpKind,
        true_target: Block,
        false_target: Block,
    },
    /// Compact PC-relative jump table (`use(index)`).
    JumpTable {
        default_target: Block,
        targets: Vec<Block>,
    },
    /// Return (`uses` = fixed `$v0` / `$v1` when returning 32-bit / 64-bit).
    Ret,
    /// Conditional hardware trap (`teq cond, $0` when `trap_if_zero`, `tne cond, $0` otherwise) (`use(cond)`).
    CondTrap { trap_if_zero: bool },
    /// Non-terminating debug breakpoint trap (`teq $0, $0`).
    DebugTrap,
    /// Unconditional terminating hardware trap (`teq $0, $0`).
    Trap,
}

/// 64-bit shift / rotate kind.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Shift64Kind {
    Shl,
    Ushr,
    Sshr,
    Rotl,
    Rotr,
}

/// Complete MIPS32 O32 `VCode` function ready for [`regalloc2::run`].
pub(crate) struct MipsVCode {
    pub(crate) insts: Vec<MipsInst>,
    pub(crate) operands: Vec<Operand>,
    pub(crate) inst_op_ranges: Vec<(u32, u16)>,
    pub(crate) blocks: Vec<BlockInfo>,
    pub(crate) inst_block: Vec<Block>,
    pub(crate) num_vregs: usize,
    pub(crate) stack_slots: Vec<StackSlotInfo>,
    pub(crate) has_calls: bool,
    pub(crate) max_outgoing_stack_bytes: usize,
    /// `branch_args[(src_block, succ_index)]` holds `VReg`s passed to `succ`'s block params.
    pub(crate) branch_args: Vec<Vec<Vec<VReg>>>,
}

impl MipsVCode {
    pub(crate) fn new() -> Self {
        Self {
            insts: Vec::with_capacity(256),
            operands: Vec::with_capacity(512),
            inst_op_ranges: Vec::with_capacity(256),
            blocks: Vec::with_capacity(32),
            inst_block: Vec::with_capacity(256),
            num_vregs: 0,
            stack_slots: Vec::new(),
            has_calls: false,
            max_outgoing_stack_bytes: 0,
            branch_args: Vec::new(),
        }
    }

    #[inline]
    pub(crate) fn alloc_vreg(&mut self) -> VReg {
        let v = VReg::new(self.num_vregs, RegClass::Int);
        self.num_vregs += 1;
        v
    }

    #[inline]
    pub(crate) fn alloc_vreg_pair(&mut self) -> (VReg, VReg) {
        (self.alloc_vreg(), self.alloc_vreg())
    }

    pub(crate) fn push_inst(&mut self, block: Block, inst: MipsInst, ops: &[Operand]) -> Inst {
        let start = u32::try_from(self.operands.len()).unwrap_or(u32::MAX);
        let len = u16::try_from(ops.len()).unwrap_or(u16::MAX);
        self.operands.extend_from_slice(ops);
        self.inst_op_ranges.push((start, len));
        let idx = self.insts.len();
        self.insts.push(inst);
        self.inst_block.push(block);
        Inst::new(idx)
    }

    pub(crate) fn build_call_clobbers(ret_regs: &[PReg]) -> PRegSet {
        call_clobbers(ret_regs)
    }

    /// Reorders all blocks (including critical-edge trampolines) and their instructions into
    /// strict Reverse Postorder (RPO) rooted at `Block(0)`.
    ///
    /// Required by `regalloc2::Algorithm::Fastalloc`, whose reverse block-index pass
    /// (`(0..num_blocks).rev()`) requires every dominating definition block (such as `try`/`catch`
    /// dispatch blocks and split critical-edge trampolines) to have a smaller block index than the
    /// blocks it dominates.
    pub(crate) fn canonicalize_rpo(&mut self) {
        let n = self.blocks.len();
        if n <= 1 {
            if n == 1 {
                self.blocks[0].preds = self.blocks[0]
                    .succs
                    .iter()
                    .filter(|s| s.index() == 0)
                    .map(|_| Block::new(0))
                    .collect();
            }
            return;
        }
        let mut visited = vec![false; n];
        let mut postorder = Vec::with_capacity(n);
        let mut stack: Vec<(usize, usize)> = Vec::with_capacity(n);
        visited[0] = true;
        stack.push((0, 0));
        while let Some((b, si)) = stack.last_mut() {
            let succs = &self.blocks[*b].succs;
            if *si < succs.len() {
                let s = succs[*si].index();
                *si += 1;
                if !visited[s] {
                    visited[s] = true;
                    stack.push((s, 0));
                }
            } else {
                postorder.push(*b);
                stack.pop();
            }
        }
        postorder.reverse();

        let mut new_of_old: Vec<Option<Block>> = vec![None; n];
        for (new_idx, &old_b) in postorder.iter().enumerate() {
            new_of_old[old_b] = Some(Block::new(new_idx));
        }
        let remap = |b: Block| -> Block { new_of_old[b.index()].unwrap_or(b) };

        let mut new_insts = Vec::with_capacity(self.insts.len());
        let mut new_operands = Vec::with_capacity(self.operands.len());
        let mut new_inst_op_ranges = Vec::with_capacity(self.inst_op_ranges.len());
        let mut new_inst_block = Vec::with_capacity(self.inst_block.len());
        let mut new_blocks = Vec::with_capacity(postorder.len());
        let mut new_branch_args = Vec::with_capacity(postorder.len());

        for (new_idx, &old_b) in postorder.iter().enumerate() {
            let new_blk = Block::new(new_idx);
            let old_info = &self.blocks[old_b];
            let inst_start = u32::try_from(new_insts.len()).unwrap_or(u32::MAX);
            for old_inst_idx in (old_info.inst_start as usize)..(old_info.inst_end as usize) {
                let mut inst = self.insts[old_inst_idx].clone();
                Self::remap_inst_targets(&mut inst, remap);
                let (op_start, op_len) = self.inst_op_ranges[old_inst_idx];
                let s = op_start as usize;
                let new_op_start = u32::try_from(new_operands.len()).unwrap_or(u32::MAX);
                new_operands.extend_from_slice(&self.operands[s..s + usize::from(op_len)]);
                new_inst_op_ranges.push((new_op_start, op_len));
                new_insts.push(inst);
                new_inst_block.push(new_blk);
            }
            let inst_end = u32::try_from(new_insts.len()).unwrap_or(u32::MAX);
            let new_succs: Vec<Block> = old_info.succs.iter().map(|&s| remap(s)).collect();
            new_branch_args.push(self.branch_args[old_b].clone());
            new_blocks.push(BlockInfo {
                inst_start,
                inst_end,
                params: old_info.params.clone(),
                succs: new_succs,
                preds: Vec::new(),
                is_cold: old_info.is_cold,
            });
        }

        for b_idx in 0..new_blocks.len() {
            let succs = new_blocks[b_idx].succs.clone();
            let src = Block::new(b_idx);
            for succ in succs {
                new_blocks[succ.index()].preds.push(src);
            }
        }

        self.insts = new_insts;
        self.operands = new_operands;
        self.inst_op_ranges = new_inst_op_ranges;
        self.inst_block = new_inst_block;
        self.blocks = new_blocks;
        self.branch_args = new_branch_args;
    }

    fn remap_inst_targets(inst: &mut MipsInst, remap: impl Fn(Block) -> Block) {
        match inst {
            MipsInst::Jump { target } => *target = remap(*target),
            MipsInst::BranchNz {
                true_target,
                false_target,
            }
            | MipsInst::BranchCmp32 {
                true_target,
                false_target,
                ..
            } => {
                *true_target = remap(*true_target);
                *false_target = remap(*false_target);
            }
            MipsInst::JumpTable {
                default_target,
                targets,
            } => {
                *default_target = remap(*default_target);
                for t in targets.iter_mut() {
                    *t = remap(*t);
                }
            }
            _ => {}
        }
    }
}

impl regalloc2::Function for MipsVCode {
    fn num_insts(&self) -> usize {
        self.insts.len()
    }

    fn num_blocks(&self) -> usize {
        self.blocks.len()
    }

    fn entry_block(&self) -> Block {
        Block::new(0)
    }

    fn block_insns(&self, block: Block) -> InstRange {
        let info = &self.blocks[block.index()];
        InstRange::new(
            Inst::new(info.inst_start as usize),
            Inst::new(info.inst_end as usize),
        )
    }

    fn block_succs(&self, block: Block) -> &[Block] {
        &self.blocks[block.index()].succs
    }

    fn block_preds(&self, block: Block) -> &[Block] {
        &self.blocks[block.index()].preds
    }

    fn block_params(&self, block: Block) -> &[VReg] {
        &self.blocks[block.index()].params
    }

    fn is_ret(&self, insn: Inst) -> bool {
        matches!(self.insts[insn.index()], MipsInst::Ret | MipsInst::Trap)
    }

    fn is_branch(&self, insn: Inst) -> bool {
        matches!(
            self.insts[insn.index()],
            MipsInst::Jump { .. }
                | MipsInst::BranchNz { .. }
                | MipsInst::BranchCmp32 { .. }
                | MipsInst::JumpTable { .. }
        )
    }

    fn branch_blockparams(&self, block: Block, _insn: Inst, succ_idx: usize) -> &[VReg] {
        &self.branch_args[block.index()][succ_idx]
    }

    fn inst_operands(&self, insn: Inst) -> &[Operand] {
        let (start, len) = self.inst_op_ranges[insn.index()];
        let s = start as usize;
        &self.operands[s..s + usize::from(len)]
    }

    fn inst_clobbers(&self, insn: Inst) -> PRegSet {
        match &self.insts[insn.index()] {
            MipsInst::Call { clobbers, .. } => *clobbers,
            _ => PRegSet::empty(),
        }
    }

    fn num_vregs(&self) -> usize {
        self.num_vregs
    }

    fn spillslot_size(&self, _regclass: RegClass) -> usize {
        // Every MIPS32 O32 spill slot is 4 bytes (1 unit of 4-byte spill slots).
        1
    }
}

/// Extracts an allocated physical [`Gpr`] from a [`regalloc2::Allocation`].
#[inline]
pub(crate) fn alloc_gpr(alloc: regalloc2::Allocation) -> Gpr {
    debug_assert!(alloc.is_reg(), "expected Int register allocation");
    alloc.as_reg().map_or(Gpr::ZERO, Gpr::from_preg)
}
