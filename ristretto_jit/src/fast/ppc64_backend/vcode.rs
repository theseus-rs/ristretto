//! Virtual-register `PowerPC64` IR (`Ppc64VCode`) implementing [`regalloc2::Function`].
//!
//! Each instruction's register operands are stored in a flat `operands` array indexed by
//! `(op_start, op_len)`, guaranteeing exact 1:1 correspondence between `regalloc2`'s
//! [`Output::inst_allocs`](regalloc2::Output::inst_allocs) and [`super::emit`].

#![expect(
    clippy::indexing_slicing,
    reason = "dense regalloc2::Function block/inst/operand tables are indexed by validated IDs"
)]

use super::encode::BranchCond;
use super::regs::{Fpr, Gpr, Vr, call_clobbers};
use regalloc2::{Block, Inst, InstRange, Operand, PReg, PRegSet, RegClass, VReg};

/// Logical integer comparison kind for `PowerPC64` lowering.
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
    /// Returns `true` if this comparison uses unsigned PowerPC `cmpl*` instructions.
    #[inline]
    pub(crate) const fn is_unsigned(self) -> bool {
        matches!(self, Self::Ult | Self::Ule | Self::Ugt | Self::Uge)
    }

    /// Maps this integer comparison to the corresponding CR0 [`BranchCond`].
    #[inline]
    pub(crate) const fn branch_cond(self) -> BranchCond {
        match self {
            Self::Eq => BranchCond::EQ,
            Self::Ne => BranchCond::NE,
            Self::Slt | Self::Ult => BranchCond::LT,
            Self::Sle | Self::Ule => BranchCond::LE,
            Self::Sgt | Self::Ugt => BranchCond::GT,
            Self::Sge | Self::Uge => BranchCond::GE,
        }
    }
}

/// Logical floating-point comparison kind (`fcmpu` on CR0).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FloatCmpKind {
    Equal,
    NotEqual,
    LessThan,
    LessThanOrEqual,
    GreaterThan,
    GreaterThanOrEqual,
    Ordered,
    Unordered,
    UnorderedOrEqual,
    UnorderedOrLessThan,
    UnorderedOrLessThanOrEqual,
    UnorderedOrGreaterThan,
    UnorderedOrGreaterThanOrEqual,
    OrderedNotEqual,
}

/// Width and signedness of a scalar memory load.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LoadKind {
    U8,
    S8,
    U16,
    S16,
    U32,
    S32,
    I64,
    F32,
    F64,
    /// Single-instruction hardware little-endian 16-bit load (`lhbrx`, zero-extended).
    LeU16,
    /// Hardware little-endian 16-bit load (`lhbrx` + `extsh`, sign-extended).
    LeS16,
    /// Single-instruction hardware little-endian 32-bit load (`lwbrx`, zero-extended).
    LeU32,
    /// Hardware little-endian 32-bit load (`lwbrx` + `extsw`, sign-extended).
    LeS32,
    /// Hardware little-endian 64-bit load (paired `lwbrx` + `rldimi`, strictly ISA 2.02).
    LeI64,
    /// 128-bit VMX unaligned load (`lvsl`/`lvx`/`vperm`).
    V128,
}

/// Width of a scalar or vector memory store.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum StoreKind {
    I8,
    I16,
    I32,
    I64,
    F32,
    F64,
    /// Single-instruction hardware little-endian 16-bit store (`sthbrx`).
    Le16,
    /// Single-instruction hardware little-endian 32-bit store (`stwbrx`).
    Le32,
    /// Hardware little-endian 64-bit store (paired `stwbrx`, strictly ISA 2.02).
    Le64,
    /// 128-bit VMX store (fast `stvx` when 16-byte aligned, race-free 2×`std` otherwise).
    V128,
}

/// Memory ordering strength for `PowerPC64` atomic instructions.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AtomicOrdering {
    /// Acquire ordering (`load; cmp; bne- $+4; isync`, no leading `sync`).
    Acquire,
    /// Release ordering (`lwsync; ldarx/stdcx.`, no heavyweight `sync` or trailing `isync`).
    Release,
    /// Full sequential consistency (`sync; ...; isync`).
    SeqCst,
}

/// Atomic read-modify-write operation kind.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AtomicRmwKind {
    Xchg,
    Add,
    Sub,
    And,
    Or,
    Xor,
}

/// Scalar integer binary operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AluBinOp {
    Add,
    Sub,
    Mul32,
    Mul64,
    Smulhi32,
    Smulhi64,
    Umulhi32,
    Umulhi64,
    Sdiv32,
    Sdiv64,
    Udiv32,
    Udiv64,
    Srem32,
    Srem64,
    Urem32,
    Urem64,
    And,
    Or,
    Xor,
    Shl32,
    Shl64,
    Ushr32,
    Ushr64,
    Sshr32,
    Sshr64,
    Rotl32,
    Rotl64,
    Rotr32,
    Rotr64,
    Smin32,
    Smin64,
    Smax32,
    Smax64,
    Umin32,
    Umin64,
    Umax32,
    Umax64,
}

/// Scalar integer immediate operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AluImmOp {
    Add,
    And,
    Or,
    Xor,
    Mul,
    Shl32,
    Shl64,
    Ushr32,
    Ushr64,
    Sshr32,
    Sshr64,
}

/// Scalar integer unary operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AluUnOp {
    Neg32,
    Neg64,
    Abs32,
    Abs64,
    Bnot,
    Sext8,
    Sext16,
    Sext32,
    Zext8,
    Zext16,
    Zext32,
    Clz32,
    Clz64,
    Ctz32,
    Ctz64,
    Popcnt32,
    Popcnt64,
    Bswap16,
    Bswap32,
    Bswap64,
    Bmask8,
    Bmask16,
    Bmask32,
    Bmask64,
}

/// Scalar floating-point binary operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FpBinOp {
    Add32,
    Add64,
    Sub32,
    Sub64,
    Mul32,
    Mul64,
    Div32,
    Div64,
    Min32,
    Min64,
    Max32,
    Max64,
}

/// Scalar floating-point unary operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FpUnOp {
    Neg,
    Abs,
    Sqrt32,
    Sqrt64,
    Promote32To64,
    Demote64To32,
}

/// VMX/AltiVec 128-bit vector lane element shape.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum VecLane {
    I8x16,
    I16x8,
    I32x4,
    I64x2,
    F32x4,
    F64x2,
}

/// VMX/AltiVec binary vector operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum VecBinOp {
    Add,
    Sub,
    Mul,
    Div,
    SaddSat,
    UaddSat,
    SsubSat,
    UsubSat,
    And,
    AndNot,
    Or,
    Xor,
    Smin,
    Smax,
    Umin,
    Umax,
    Fmin,
    Fmax,
    CmpEq,
    CmpGtS,
    CmpGtU,
    CmpLtS,
    CmpLtU,
    CmpGeF,
    CmpGtF,
}

/// VMX/AltiVec shift-by-scalar operation (`ishl`/`ushr`/`sshr` on `v128`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum VecShiftOp {
    Shl,
    Ushr,
    Sshr,
}

/// VMX/AltiVec unary vector operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum VecUnOp {
    Not,
    Neg,
    Abs,
    Sqrt,
    SwidenLow,
    SwidenHigh,
    UwidenLow,
    UwidenHigh,
}

/// Call target descriptor for `Call` instructions.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CallTargetKind {
    /// Imported runtime helper (`UserExternalName { namespace: 0, index }`).
    Helper { index: u32 },
    /// Colocated recursive self-call (`SELF_CALL_NAMESPACE`).
    SelfCall,
    /// Indirect call through register operand (JIT-to-JIT, fast-copy, or JNI target).
    Indirect,
}

/// Virtual-register `PowerPC64` instruction.
///
/// Register operand positions in `operands` are documented on each variant.
#[derive(Clone, Debug)]
pub(crate) enum Ppc64Inst {
    /// Defines an incoming register parameter at function entry.
    /// Operands: `[fixed_def(dst, reg)]`.
    IncomingRegArg { preg: PReg },
    /// Loads an incoming stack parameter (arg index >= 8 in GPR/FPR) from caller's frame.
    /// Operands: `[def(dst)]`.
    IncomingStackArg {
        /// Byte offset from caller's SP (adjusted by `frame_size` in emitter).
        caller_offset: i32,
        is_float: bool,
        is_f32: bool,
    },
    /// Materializes a 64-bit integer constant.
    /// Operands: `[def(dst)]`.
    IntConst { val: u64 },
    /// Materializes an `f32` or `f64` constant from the inline constant pool.
    /// Operands: `[def(dst)]`.
    FloatConst { bits: u64, is_f32: bool },
    /// Materializes a 128-bit vector constant from the aligned constant pool.
    /// Operands: `[def(dst)]`.
    VecConst { bytes: [u8; 16] },
    /// Computes address of an explicit CLIF stack slot + immediate byte offset.
    /// Operands: `[def(dst)]`.
    StackAddr { slot_index: u32, offset: i32 },
    /// Loads from an explicit CLIF stack slot + immediate offset.
    /// Operands: `[def(dst)]`.
    StackLoad {
        slot_index: u32,
        offset: i32,
        kind: LoadKind,
    },
    /// Stores to an explicit CLIF stack slot + immediate offset.
    /// Operands: `[use(val)]`.
    StackStore {
        slot_index: u32,
        offset: i32,
        kind: StoreKind,
    },
    /// Register-to-register copy (used for trivial moves).
    /// Operands: `[def(dst), use(src)]`.
    Copy { class: RegClass },
    /// Scalar integer binary operation.
    /// Operands: `[def/early_def(dst), use(lhs), use(rhs)]`.
    AluBin { op: AluBinOp },
    /// Scalar integer immediate operation.
    /// Operands: `[def/early_def(dst), use(src)]`.
    AluImm { op: AluImmOp, imm: i64 },
    /// Scalar integer unary operation.
    /// Operands: `[def/early_def(dst), use(src)]`.
    AluUn { op: AluUnOp },
    /// Integer compare producing boolean `0` or `1` in a GPR.
    /// Operands: `[early_def(dst), use(lhs), use(rhs)]`.
    IntCmp { kind: IntCmpKind, is_64: bool },
    /// Integer compare with immediate producing boolean `0` or `1` in a GPR.
    /// Operands: `[early_def(dst), use(lhs)]`.
    IntCmpImm {
        kind: IntCmpKind,
        is_64: bool,
        imm: i64,
    },
    /// Floating-point compare producing boolean `0` or `1` in a GPR.
    /// Operands: `[early_def(dst), use(lhs), use(rhs)]`.
    FloatCmp { kind: FloatCmpKind },
    /// Conditional select (`cond != 0 ? a : b`).
    /// Operands: `[early_def(dst), use(cond), use(if_true), use(if_false)]`.
    Select { class: RegClass, cond_is_64: bool },
    /// Memory load `[base + offset]`.
    /// Operands: `[def/early_def(dst), use(base)]`.
    Load { kind: LoadKind, offset: i32 },
    /// Indexed memory load `[base + index]` (Power ISA 2.02 `lbzx`/`lhzx`/`lwzx`/`ldx`/`lhbrx`/`lwbrx`).
    /// Operands: `[def/early_def(dst), use(base), use(index)]`.
    LoadIndexed { kind: LoadKind },
    /// Memory store `[base + offset] = val`.
    /// Operands: `[use(val), use(base)]`.
    Store { kind: StoreKind, offset: i32 },
    /// Indexed memory store `[base + index] = val` (Power ISA 2.02 `stbx`/`sthx`/`stwx`/`stdx`/`sthbrx`/`stwbrx`).
    /// Operands: `[use(val), use(base), use(index)]`.
    StoreIndexed { kind: StoreKind },
    /// Atomic load (`I8`, `I16`, `I32`, `I64`) with PowerPC acquire or seqcst barrier.
    /// Operands: `[early_def(dst), use(addr)]`.
    AtomicLoad { bytes: u8, ordering: AtomicOrdering },
    /// Atomic store (`I8`, `I16`, `I32`, `I64`) with PowerPC release/seqcst barrier.
    /// Operands: `[use(val), use(addr)]`.
    AtomicStore { bytes: u8 },
    /// Atomic compare-and-swap (`I32` or `I64`) via `lwarx`/`stwcx.` or `ldarx`/`stdcx.`.
    /// Operands: `[early_def(prev), use(addr), use(expected), use(new_val)]`.
    AtomicCas { is_64: bool },
    /// Atomic read-modify-write (`I32` or `I64`) via LL/SC loop.
    /// Operands: `[early_def(prev), use(addr), use(operand)]`.
    AtomicRmw {
        kind: AtomicRmwKind,
        is_64: bool,
        ordering: AtomicOrdering,
    },
    /// Full memory fence (`sync`).
    /// Operands: `[]`.
    Fence,
    /// Scalar floating-point binary op.
    /// Operands: `[def/early_def(dst), use(lhs), use(rhs)]`.
    FpBin { op: FpBinOp },
    /// Scalar floating-point fused multiply-add (`a * b + c`).
    /// Operands: `[def(dst), use(a), use(b), use(c)]`.
    FpFma { is_f32: bool },
    /// Scalar floating-point unary op.
    /// Operands: `[def(dst), use(src)]`.
    FpUn { op: FpUnOp },
    /// Integer to floating-point conversion (`fcfid` + optional `frsp`).
    /// Operands: `[def(dst), use(src)]`.
    IntToFloat {
        src_is_64: bool,
        src_signed: bool,
        dst_is_f32: bool,
    },
    /// Saturating floating-point to signed integer conversion (Java `f2i`/`f2l`/`d2i`/`d2l`).
    /// Operands: `[early_def(dst), use(src)]`.
    FloatToIntSat { dst_is_64: bool, dst_signed: bool },
    /// Raw bitcast between GPR and FPR (`I32 <-> F32`, `I64 <-> F64`) via 16-byte scratch slot.
    /// Operands: `[def(dst), use(src)]`.
    BitcastIntFloat { int_to_float: bool, is_64: bool },
    /// VMX splat scalar into all lanes of a 128-bit vector.
    /// Operands: `[early_def(dst), use(src)]`.
    VecSplat { lane: VecLane },
    /// VMX extract single lane to GPR/FPR.
    /// Operands: `[early_def(dst), use(vec)]`.
    VecExtractLane { lane: VecLane, idx: u8 },
    /// VMX insert single lane from GPR/FPR into vector.
    /// Operands: `[early_def(dst), use(vec), use(val)]`.
    VecInsertLane { lane: VecLane, idx: u8 },
    /// VMX binary vector operation.
    /// Operands: `[early_def(dst), use(lhs), use(rhs)]`.
    VecBin { op: VecBinOp, lane: VecLane },
    /// VMX vector shift by scalar integer shift count (`ishl`/`ushr`/`sshr`).
    /// Operands: `[early_def(dst), use(vec_lhs), use(scalar_shift_gpr)]`.
    VecShift { op: VecShiftOp, lane: VecLane },
    /// VMX fused multiply-add (`dst = a * b + c`).
    /// Operands: `[early_def(dst), use(a), use(b), use(c)]`.
    VecFma { lane: VecLane },
    /// VMX unary vector operation.
    /// Operands: `[early_def(dst), use(src)]`.
    VecUn { op: VecUnOp, lane: VecLane },
    /// VMX bitwise select (`vsel`: mask bit 1 -> a, bit 0 -> b; matches CLIF `bitselect(c, x, y)`).
    /// Operands: `[early_def(dst), use(cond_mask), use(if_one), use(if_zero)]`.
    VecBitselect,
    /// VMX narrowing pack (`unarrow` / `snarrow`).
    /// Operands: `[early_def(dst), use(lhs), use(rhs)]`.
    VecNarrow { lane: VecLane, unsigned: bool },
    /// VMX reduction test (`vall_true` / `vany_true`) returning `0` or `1` in GPR.
    /// Operands: `[early_def(dst), use(vec)]`.
    VecReduceBool { lane: VecLane, all_true: bool },
    /// Stores an outgoing stack argument (for calls with >8 int or >13 float args) into
    /// our outgoing parameter area before the `Call` instruction.
    /// Operands: `[use(val)]`.
    StoreOutgoingStackArg {
        slot_index: u16,
        is_float: bool,
        is_f32: bool,
    },
    /// Function call (helper, self-recursion, or indirect).
    /// Operands:
    /// - Optional `[fixed_def(ret, r3/f1/v2)]` (if `has_ret`)
    /// - Optional `[use(callee_ptr)]` (if `target == Indirect`)
    /// - `[fixed_use(arg_i, arg_preg_i), ...]` for register arguments.
    Call {
        target: CallTargetKind,
        ret_reg: Option<PReg>,
        /// Index of `callee_ptr` in `operands` when `target == Indirect`.
        indirect_op_idx: Option<u8>,
    },
    /// Unconditional branch to `target` block.
    /// Operands: `[]`.
    Jump { target: Block },
    /// Conditional branch on GPR != 0 (`brif`).
    /// Operands: `[use(cond)]`.
    BranchIf {
        is_64: bool,
        then_target: Block,
        else_target: Block,
        likely_taken: Option<bool>,
    },
    /// Fused integer compare + conditional branch (avoids materializing boolean in GPR).
    /// Operands: `[use(lhs), use(rhs)]`.
    BranchIntCmp {
        kind: IntCmpKind,
        is_64: bool,
        then_target: Block,
        else_target: Block,
        likely_taken: Option<bool>,
    },
    /// Fused integer compare-immediate + conditional branch.
    /// Operands: `[use(lhs)]`.
    BranchIntCmpImm {
        kind: IntCmpKind,
        is_64: bool,
        imm: i16,
        then_target: Block,
        else_target: Block,
        likely_taken: Option<bool>,
    },
    /// Compact PC-relative jump table dispatch (`br_table`).
    /// Operands: `[use(index)]`.
    JumpTable {
        default_target: Block,
        targets: Vec<Block>,
    },
    /// Function return.
    /// Operands: `[]` or `[fixed_use(ret_val, r3/f1/v2)]`.
    Return { ret_reg: Option<PReg> },
    /// Conditional hardware trap (`trapz` / `trapnz` synthesized by Cranelift `egraph_pass`).
    /// Operands: `[use(cond)]`.
    CondTrap { trap_if_zero: bool, is_64: bool },
    /// Unconditional hardware trap (`tw 31, r0, r0`).
    /// Operands: `[]`.
    Trap,
}

impl Ppc64Inst {
    /// Returns `true` if this instruction is a block-terminating branch (not `Return`).
    #[inline]
    pub(crate) const fn is_branch(&self) -> bool {
        matches!(
            self,
            Self::Jump { .. }
                | Self::BranchIf { .. }
                | Self::BranchIntCmp { .. }
                | Self::BranchIntCmpImm { .. }
                | Self::JumpTable { .. }
                | Self::Trap
        )
    }

    /// Returns `true` if this instruction is a function return.
    #[inline]
    pub(crate) const fn is_ret(&self) -> bool {
        matches!(self, Self::Return { .. })
    }

    /// Returns `true` if this instruction may have side effects, memory barriers, or control flow
    /// preventing the Cell PPE scheduler from reordering across it.
    #[inline]
    pub(crate) const fn is_scheduling_barrier(&self) -> bool {
        matches!(
            self,
            Self::IncomingRegArg { .. }
                | Self::IncomingStackArg { .. }
                | Self::AtomicLoad { .. }
                | Self::AtomicStore { .. }
                | Self::AtomicCas { .. }
                | Self::AtomicRmw { .. }
                | Self::Fence
                | Self::StoreOutgoingStackArg { .. }
                | Self::Call { .. }
                | Self::Jump { .. }
                | Self::BranchIf { .. }
                | Self::BranchIntCmp { .. }
                | Self::BranchIntCmpImm { .. }
                | Self::JumpTable { .. }
                | Self::Return { .. }
                | Self::CondTrap { .. }
                | Self::Trap
        )
    }
}

/// Explicit CLIF stack slot metadata preserved for frame layout.
#[derive(Clone, Copy, Debug)]
pub(crate) struct StackSlotInfo {
    pub(crate) size: u32,
    pub(crate) align_shift: u8,
}

/// Per-block CFG & parameter storage for [`Ppc64VCode`].
#[derive(Clone, Debug, Default)]
pub(crate) struct BlockInfo {
    pub(crate) inst_start: usize,
    pub(crate) inst_end: usize,
    pub(crate) succs: Vec<Block>,
    pub(crate) preds: Vec<Block>,
    pub(crate) params: Vec<VReg>,
    /// Outgoing blockparam arguments for each successor in `succs` (indexed identically).
    pub(crate) succ_args: Vec<Vec<VReg>>,
    pub(crate) is_cold: bool,
}

/// Complete virtual-register `PowerPC64` function ready for `regalloc2`, Cell PPE scheduling,
/// and binary emission.
#[derive(Clone, Debug)]
pub(crate) struct Ppc64VCode {
    pub(crate) insts: Vec<Ppc64Inst>,
    pub(crate) operands: Vec<Operand>,
    pub(crate) inst_op_ranges: Vec<(u32, u16)>,
    pub(crate) blocks: Vec<BlockInfo>,
    pub(crate) stack_slots: Vec<StackSlotInfo>,
    pub(crate) num_vregs: usize,
    pub(crate) has_calls: bool,
    pub(crate) max_outgoing_stack_args: usize,
    pub(crate) needs_fp_int_scratch: bool,
    pub(crate) needs_vec_scratch: bool,
}

impl Ppc64VCode {
    /// Creates an empty [`Ppc64VCode`].
    #[must_use]
    pub(crate) fn new(stack_slots: Vec<StackSlotInfo>) -> Self {
        Self {
            insts: Vec::new(),
            operands: Vec::new(),
            inst_op_ranges: Vec::new(),
            blocks: Vec::new(),
            stack_slots,
            num_vregs: 0,
            has_calls: false,
            max_outgoing_stack_args: 0,
            needs_fp_int_scratch: false,
            needs_vec_scratch: false,
        }
    }

    /// Allocates a fresh virtual register of `class`.
    #[inline]
    pub(crate) fn alloc_vreg(&mut self, class: RegClass) -> VReg {
        let idx = self.num_vregs;
        self.num_vregs += 1;
        VReg::new(idx, class)
    }

    /// Appends an instruction and its register operands.
    pub(crate) fn push_inst(&mut self, inst: Ppc64Inst, ops: &[Operand]) -> Inst {
        let op_start = u32::try_from(self.operands.len()).unwrap_or(u32::MAX);
        let op_len = u16::try_from(ops.len()).unwrap_or(u16::MAX);
        self.operands.extend_from_slice(ops);
        self.inst_op_ranges.push((op_start, op_len));
        let idx = self.insts.len();
        self.insts.push(inst);
        Inst::new(idx)
    }

    /// Helper: returns the `regalloc2::Operand` slice for `inst`.
    #[inline]
    pub(crate) fn operands_of(&self, inst: Inst) -> &[Operand] {
        let Some(&(start, len)) = self.inst_op_ranges.get(inst.index()) else {
            return &[];
        };
        let s = start as usize;
        let e = s + usize::from(len);
        self.operands.get(s..e).unwrap_or(&[])
    }
}

impl regalloc2::Function for Ppc64VCode {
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
        InstRange::new(Inst::new(info.inst_start), Inst::new(info.inst_end))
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
        self.insts[insn.index()].is_ret()
    }

    fn is_branch(&self, insn: Inst) -> bool {
        self.insts[insn.index()].is_branch()
    }

    fn branch_blockparams(&self, block: Block, _insn: Inst, succ_idx: usize) -> &[VReg] {
        self.blocks[block.index()]
            .succ_args
            .get(succ_idx)
            .map_or(&[], Vec::as_slice)
    }

    fn inst_operands(&self, insn: Inst) -> &[Operand] {
        self.operands_of(insn)
    }

    fn inst_clobbers(&self, insn: Inst) -> PRegSet {
        match self.insts[insn.index()] {
            Ppc64Inst::Call { ret_reg, .. } => call_clobbers(ret_reg),
            _ => PRegSet::empty(),
        }
    }

    fn num_vregs(&self) -> usize {
        self.num_vregs
    }

    fn spillslot_size(&self, regclass: RegClass) -> usize {
        match regclass {
            RegClass::Int | RegClass::Float => 1,
            RegClass::Vector => 2,
        }
    }

    fn is_block_cold(&self, block: Block) -> bool {
        self.blocks[block.index()].is_cold
    }
}

/// Helper to read a concrete `Gpr` from a `regalloc2::Allocation`.
#[inline]
pub(crate) fn alloc_gpr(alloc: regalloc2::Allocation) -> Option<Gpr> {
    alloc.as_reg().map(Gpr::from_preg)
}

/// Helper to read a concrete `Fpr` from a `regalloc2::Allocation`.
#[inline]
pub(crate) fn alloc_fpr(alloc: regalloc2::Allocation) -> Option<Fpr> {
    alloc.as_reg().map(Fpr::from_preg)
}

/// Helper to read a concrete `Vr` from a `regalloc2::Allocation`.
#[inline]
pub(crate) fn alloc_vr(alloc: regalloc2::Allocation) -> Option<Vr> {
    alloc.as_reg().map(Vr::from_preg)
}
