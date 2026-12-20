//! CLIF-to-WebAssembly instruction lowering, local allocation, stack-slot framing, and
//! structured control-flow emission.

#![expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::indexing_slicing,
    clippy::too_many_lines,
    reason = "low-level Wasm bytecode lowering manipulates dense indexed IR tables and exact bit widths"
)]

use super::cfg::{StructuredCfg, block_successors};
use super::emit::{WasmTypeTable, clif_type_to_wasm, encode_single_function_module};
use crate::Error::InternalError;
use crate::Result;
use crate::fast::abi::AbiLayout;
use crate::fast::arena::HelperDecls;
use ahash::{AHashMap, AHashSet};
use cranelift::codegen::dominator_tree::DominatorTree;
use cranelift::codegen::entity::EntityRef;
use cranelift::codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift::codegen::ir::{
    AtomicRmwOp, Block, BlockArg, BlockCall, ExternalName, Function, Inst, InstructionData, Opcode,
    StackSlot, Type, Value, types,
};
use std::borrow::Cow;
use wasm_encoder::{
    BlockType, Catch, Ieee32, Ieee64, Instruction as WasmIns, MemArg, MemArgTarget, ValType,
};

/// Builds a non-atomic linear-memory [`MemArg`] targeting memory `0`.
#[inline]
const fn mem_arg(offset: u64, align: u32) -> MemArg {
    MemArg {
        offset,
        align,
        target: MemArgTarget::Memory(0),
        ordering: None,
    }
}

/// Options controlling Wasm binary emission.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct WasmEmitOptions {
    /// When `true`, imports `env.__ristretto_exc_tag` `(param i64)` and wraps linear-memory
    /// stack-frame functions in a zero-cost `try_table` handler to restore `ctx.jit_stack_ptr`
    /// if a Wasm exception unwinds across this frame.
    pub(crate) enable_exc_tag: bool,
}

/// Typed local pool reused within individual instruction lowerings, parallel copies, and linear-scan reuse.
#[derive(Default)]
struct TypedLocalPools {
    int32: Vec<u32>,
    int64: Vec<u32>,
    float32: Vec<u32>,
    float64: Vec<u32>,
    vec128: Vec<u32>,
    other_ref: Vec<u32>,
}

impl TypedLocalPools {
    fn pool(&self, ty: ValType) -> &[u32] {
        match ty {
            ValType::I32 => &self.int32,
            ValType::I64 => &self.int64,
            ValType::F32 => &self.float32,
            ValType::F64 => &self.float64,
            ValType::V128 => &self.vec128,
            ValType::Ref(_) => &self.other_ref,
        }
    }

    fn pool_mut(&mut self, ty: ValType) -> &mut Vec<u32> {
        match ty {
            ValType::I32 => &mut self.int32,
            ValType::I64 => &mut self.int64,
            ValType::F32 => &mut self.float32,
            ValType::F64 => &mut self.float64,
            ValType::V128 => &mut self.vec128,
            ValType::Ref(_) => &mut self.other_ref,
        }
    }
}

/// Assignment of Wasm local indices for function parameters, SSA values, frame pointer, and scratch.
struct LocalAlloc {
    /// Total parameter count (`0..num_params` are function parameters in Wasm).
    num_params: u32,
    /// Declared non-parameter locals grouped by `(count, ValType)` in exact index order.
    extra_locals: Vec<ValType>,
    /// Assigned Wasm local index for each materialized CLIF [`Value`] (dense by `Value::index()`,
    /// `u32::MAX` = unallocated).
    value_local: Vec<u32>,
    /// Optional linear-memory frame pointer local (`$fp`) when `frame_size > 0`.
    fp_local: Option<u32>,
    /// Optional exception payload local (`$exc`) when `try_table` unwind wrapper is active.
    exc_local: Option<u32>,
    /// Optional dispatch selector local (`$pc`) for rare irreducible CFGs.
    dispatch_local: Option<u32>,
    /// Dedicated typed scratch locals (never overlap with any live SSA value).
    scratch: TypedLocalPools,
}

impl LocalAlloc {
    const UNALLOCATED: u32 = u32::MAX;

    fn new(num_params: u32, num_values: usize) -> Self {
        Self {
            num_params,
            extra_locals: Vec::new(),
            value_local: vec![Self::UNALLOCATED; num_values],
            fp_local: None,
            exc_local: None,
            dispatch_local: None,
            scratch: TypedLocalPools::default(),
        }
    }

    #[inline]
    fn get_local(&self, v: Value) -> Option<u32> {
        let local = *self.value_local.get(v.index())?;
        (local != Self::UNALLOCATED).then_some(local)
    }

    #[inline]
    fn set_local(&mut self, v: Value, local: u32) {
        let idx = v.index();
        if idx >= self.value_local.len() {
            self.value_local.resize(idx + 1, Self::UNALLOCATED);
        }
        self.value_local[idx] = local;
    }

    fn alloc_fresh(&mut self, ty: ValType) -> u32 {
        let idx = self.num_params + self.extra_locals.len() as u32;
        self.extra_locals.push(ty);
        idx
    }

    fn scratch(&mut self, ty: ValType, slot: usize) -> u32 {
        let pool_len = self.scratch.pool(ty).len();
        if slot >= pool_len {
            let need = slot + 1 - pool_len;
            for _ in 0..need {
                let idx = self.alloc_fresh(ty);
                self.scratch.pool_mut(ty).push(idx);
            }
        }
        self.scratch.pool(ty)[slot]
    }

    /// Encodes `extra_locals` into compact run-length-encoded `(count, ValType)` declarations.
    fn encoded_locals(&self) -> Vec<(u32, ValType)> {
        let mut out: Vec<(u32, ValType)> = Vec::new();
        for &ty in &self.extra_locals {
            if let Some((cnt, prev_ty)) = out.last_mut()
                && *prev_ty == ty
            {
                *cnt += 1;
                continue;
            }
            out.push((1, ty));
        }
        out
    }
}

/// Active Wasm control-flow scope entry tracked during recursive Beyond-Relooper emission.
#[derive(Clone, Copy, Debug)]
enum ScopeKind {
    /// A `block` targeting forward branches to `Block`.
    ForwardBlock(Block),
    /// A `loop` targeting backward branches to `Block`.
    LoopHeader(Block),
    /// An anonymous structural wrapper (`if`, `try_table`, trampoline `block`, etc.).
    Anonymous,
}

/// Returns `true` if `opcode` is pure (zero side effects, never traps) and can be evaluated
/// inline directly on the WebAssembly operand stack at its single use site.
const fn is_pure_inlineable_opcode(opcode: Opcode) -> bool {
    matches!(
        opcode,
        Opcode::Iconst
            | Opcode::F32const
            | Opcode::F64const
            | Opcode::Vconst
            | Opcode::Iadd
            | Opcode::Isub
            | Opcode::Imul
            | Opcode::Band
            | Opcode::Bor
            | Opcode::Bxor
            | Opcode::Bnot
            | Opcode::Ineg
            | Opcode::Iabs
            | Opcode::Ishl
            | Opcode::Ushr
            | Opcode::Sshr
            | Opcode::Rotl
            | Opcode::Rotr
            | Opcode::Clz
            | Opcode::Ctz
            | Opcode::Popcnt
            | Opcode::Smin
            | Opcode::Smax
            | Opcode::Umin
            | Opcode::Umax
            | Opcode::Icmp
            | Opcode::Fcmp
            | Opcode::Fadd
            | Opcode::Fsub
            | Opcode::Fmul
            | Opcode::Fdiv
            | Opcode::Fneg
            | Opcode::Fabs
            | Opcode::Sqrt
            | Opcode::Ceil
            | Opcode::Floor
            | Opcode::Trunc
            | Opcode::Nearest
            | Opcode::Fmin
            | Opcode::Fmax
            | Opcode::Fcopysign
            | Opcode::Fpromote
            | Opcode::Fdemote
            | Opcode::FcvtFromSint
            | Opcode::FcvtFromUint
            | Opcode::FcvtToSintSat
            | Opcode::FcvtToUintSat
            | Opcode::Sextend
            | Opcode::Uextend
            | Opcode::Ireduce
            | Opcode::Bitcast
            | Opcode::Select
            | Opcode::SelectSpectreGuard
            | Opcode::Bmask
            | Opcode::Bitselect
            | Opcode::StackAddr
            | Opcode::Splat
            | Opcode::Extractlane
            | Opcode::Insertlane
            | Opcode::Swizzle
            | Opcode::Shuffle
            | Opcode::VanyTrue
            | Opcode::VallTrue
            | Opcode::VhighBits
            | Opcode::Bswap
            | Opcode::Bitrev
    )
}

/// Returns `true` if `opcode` is a rematerializable constant or frame address (never needs a Wasm
/// local, and for `StackAddr` ensures emission strictly at actual cold/hot use sites rather than
/// being hoisted into the entry block by Cranelift's egraph pass).
const fn is_remat_const_opcode(opcode: Opcode) -> bool {
    matches!(
        opcode,
        Opcode::Iconst | Opcode::F32const | Opcode::F64const | Opcode::Vconst | Opcode::StackAddr
    )
}

/// Computes static stack-slot offsets inside the linear-memory JIT stack frame (`ctx.jit_stack_ptr`).
fn layout_stack_slots(func: &Function) -> (u32, AHashMap<StackSlot, u32>) {
    let mut offsets: AHashMap<StackSlot, u32> = AHashMap::default();
    let mut cursor = 0u32;
    for (slot, data) in &func.sized_stack_slots {
        let align = 1u32 << u32::from(data.align_shift).clamp(3, 6);
        cursor = (cursor + align - 1) & !(align - 1);
        offsets.insert(slot, cursor);
        cursor = cursor.saturating_add(data.size);
    }
    if cursor > 0 {
        // Keep the linear-memory stack pointer 16-byte aligned across calls.
        cursor = (cursor + 15) & !15;
    }
    (cursor, offsets)
}

/// Resolves a CLIF [`Value`] through any remaining DFG aliases.
#[inline]
fn resolve_val(func: &Function, v: Value) -> Value {
    func.dfg.resolve_aliases(v)
}

/// Collects value operands referenced by a CLIF instruction (excluding `BlockCall` args).
fn inst_direct_operands(func: &Function, inst: Inst, out: &mut Vec<Value>) {
    out.clear();
    let args = func.dfg.inst_args(inst);
    for &v in args {
        out.push(resolve_val(func, v));
    }
}

/// Extracts resolved [`Value`] arguments from a Cranelift [`BlockCall`].
fn block_call_values(func: &Function, bc: BlockCall) -> Vec<Value> {
    bc.args(&func.dfg.value_lists)
        .filter_map(|arg| match arg {
            BlockArg::Value(v) => Some(resolve_val(func, v)),
            _ => None,
        })
        .collect()
}

/// Invokes `f` on every resolved [`Value`] argument across all `BlockCall`s of a terminator
/// instruction without allocating intermediate vectors.
#[inline]
fn for_each_terminator_arg(func: &Function, inst: Inst, mut f: impl FnMut(Value)) {
    let mut visit_bc = |bc: BlockCall| {
        for arg in bc.args(&func.dfg.value_lists) {
            if let BlockArg::Value(v) = arg {
                f(resolve_val(func, v));
            }
        }
    };
    match &func.dfg.insts[inst] {
        InstructionData::Jump { destination, .. } => visit_bc(*destination),
        InstructionData::Brif { blocks, .. } => {
            visit_bc(blocks[0]);
            visit_bc(blocks[1]);
        }
        InstructionData::BranchTable { table, .. } => {
            let jt = &func.stencil.dfg.jump_tables[*table];
            visit_bc(jt.default_block());
            for &bc in jt.as_slice() {
                visit_bc(bc);
            }
        }
        _ => {}
    }
}

/// Determines which CLIF SSA values can be inlined directly onto the Wasm operand stack (zero
/// locals) vs which values must be materialized into Wasm locals, and assigns pooled locals using
/// sound backward dataflow liveness over the CFG.
fn analyze_and_allocate_locals(
    func: &Function,
    cfg: &StructuredCfg,
    frame_size: u32,
    import_exc_tag: bool,
) -> (LocalAlloc, Vec<bool>, Vec<Option<Inst>>) {
    let num_params = func.signature.params.len() as u32;
    let num_vals = func.dfg.num_values();
    let mut alloc = LocalAlloc::new(num_params, num_vals);
    let mut val_def_inst: Vec<Option<Inst>> = vec![None; num_vals];
    let mut val_def_block: Vec<Option<Block>> = vec![None; num_vals];
    let mut use_count: Vec<u32> = vec![0; num_vals];
    let mut single_use_block: Vec<Option<Block>> = vec![None; num_vals];
    // Bit 0: used in a `BlockCall`, Bit 1: used across multiple blocks.
    let mut use_flags: Vec<u8> = vec![0; num_vals];

    let Some(entry) = func.layout.entry_block() else {
        return (alloc, vec![false; num_vals], val_def_inst);
    };

    // Function parameters map directly to Wasm locals `0..num_params`.
    for (idx, &param) in func.dfg.block_params(entry).iter().enumerate() {
        let v = resolve_val(func, param);
        alloc.set_local(v, idx as u32);
        val_def_block[v.index()] = Some(entry);
    }

    let mut ops_buf = Vec::new();
    for &blk in &cfg.rpo {
        if blk != entry {
            for &param in func.dfg.block_params(blk) {
                val_def_block[resolve_val(func, param).index()] = Some(blk);
            }
        }
        for inst in func.layout.block_insts(blk) {
            for &res in func.dfg.inst_results(inst) {
                let rv = resolve_val(func, res);
                let ri = rv.index();
                val_def_inst[ri] = Some(inst);
                val_def_block[ri] = Some(blk);
            }
            inst_direct_operands(func, inst, &mut ops_buf);
            for &v in &ops_buf {
                let vi = v.index();
                use_count[vi] = use_count[vi].saturating_add(1);
                match single_use_block[vi] {
                    None => single_use_block[vi] = Some(blk),
                    Some(prev) if prev != blk => use_flags[vi] |= 2,
                    Some(_) => {}
                }
            }
            for_each_terminator_arg(func, inst, |v| {
                let vi = v.index();
                use_count[vi] = use_count[vi].saturating_add(1);
                use_flags[vi] |= 3;
            });
        }
    }

    // Identify stack-inlineable values:
    // 1. Rematerializable constants (`iconst`, `f32const`, `f64const`, `vconst`, `null`): ALWAYS
    //    emitted inline at every use site (0 locals!).
    // 2. Single-use, same-block, pure non-trapping ops not passed as `BlockCall` args: emitted
    //    directly on the Wasm operand stack at their single use site (0 locals!).
    let mut inline_values: Vec<bool> = vec![false; num_vals];
    for vi in 0..num_vals {
        let Some(inst) = val_def_inst[vi] else {
            continue;
        };
        let opcode = func.dfg.insts[inst].opcode();
        if is_remat_const_opcode(opcode) {
            inline_values[vi] = true;
            continue;
        }
        if func.dfg.inst_results(inst).len() == 1
            && is_pure_inlineable_opcode(opcode)
            && use_count[vi] == 1
            && use_flags[vi] == 0
            && val_def_block[vi] == single_use_block[vi]
        {
            inline_values[vi] = true;
        }
    }

    // Collect all materialized (non-inlined, non-entry-param) SSA values and assign each a dense
    // ID for fast backward dataflow liveness.
    let mut mat_vals: Vec<Value> = Vec::new();
    let mut mat_id: Vec<u32> = vec![u32::MAX; num_vals];
    for &blk in &cfg.rpo {
        if blk != entry {
            for &param in func.dfg.block_params(blk) {
                let v = resolve_val(func, param);
                let vi = v.index();
                if mat_id[vi] == u32::MAX {
                    mat_id[vi] = mat_vals.len() as u32;
                    mat_vals.push(v);
                }
            }
        }
        for inst in func.layout.block_insts(blk) {
            for &res in func.dfg.inst_results(inst) {
                let v = resolve_val(func, res);
                let vi = v.index();
                if !inline_values[vi]
                    && alloc.value_local[vi] == LocalAlloc::UNALLOCATED
                    && use_count[vi] > 0
                    && mat_id[vi] == u32::MAX
                {
                    mat_id[vi] = mat_vals.len() as u32;
                    mat_vals.push(v);
                }
            }
        }
    }

    // Compute per-block `use` and `def` sets in contiguous flat bitsets (recursively tracing
    // through inlined expressions so any materialized value read inside an inlined expression is
    // recorded as used in that block!).
    let num_blocks = cfg.rpo.len();
    let num_mat = mat_vals.len();
    let words = num_mat.div_ceil(64);
    let total_words = num_blocks * words;
    let mut blk_use: Vec<u64> = vec![0u64; total_words];
    let mut blk_def: Vec<u64> = vec![0u64; total_words];

    let mark_bit = |bits: &mut [u64], id: usize| {
        bits[id >> 6] |= 1u64 << (id & 63);
    };
    let has_bit = |bits: &[u64], id: usize| -> bool { (bits[id >> 6] & (1u64 << (id & 63))) != 0 };

    // Helper: record all materialized leaf inputs of `v` as used in block `bi` if not yet defined.
    let mut trace_stack: Vec<Value> = Vec::new();
    for (bi, &blk) in cfg.rpo.iter().enumerate() {
        let base = bi * words;
        let def_slice = &mut blk_def[base..base + words];
        let use_slice = &mut blk_use[base..base + words];
        if blk != entry {
            for &param in func.dfg.block_params(blk) {
                let id = mat_id[resolve_val(func, param).index()];
                if id != u32::MAX {
                    mark_bit(def_slice, id as usize);
                }
            }
        }
        for inst in func.layout.block_insts(blk) {
            // Skip instructions whose sole result is inlined (their leaves are traced at the root).
            let res_slice = func.dfg.inst_results(inst);
            if res_slice.len() == 1 && inline_values[resolve_val(func, res_slice[0]).index()] {
                continue;
            }
            inst_direct_operands(func, inst, &mut ops_buf);
            trace_stack.clear();
            trace_stack.extend_from_slice(&ops_buf);
            for_each_terminator_arg(func, inst, |v| trace_stack.push(v));
            while let Some(v) = trace_stack.pop() {
                let vi = v.index();
                if inline_values[vi] {
                    if let Some(def_i) = val_def_inst[vi] {
                        for &arg in func.dfg.inst_args(def_i) {
                            trace_stack.push(resolve_val(func, arg));
                        }
                    }
                } else {
                    let id = mat_id[vi];
                    if id != u32::MAX && !has_bit(def_slice, id as usize) {
                        mark_bit(use_slice, id as usize);
                    }
                }
            }
            for &res in res_slice {
                let id = mat_id[resolve_val(func, res).index()];
                if id != u32::MAX {
                    mark_bit(def_slice, id as usize);
                }
            }
        }
    }

    // Standard backward dataflow liveness fixpoint over flat contiguous bitsets:
    //   live_out[b] = union_{s in succs(b)} live_in[s]
    //   live_in[b]  = blk_use[b] | (live_out[b] & !blk_def[b])
    let mut live_in: Vec<u64> = vec![0u64; total_words];
    let mut live_out: Vec<u64> = vec![0u64; total_words];
    let succ_indices: Vec<Vec<usize>> = cfg
        .rpo
        .iter()
        .map(|&b| {
            block_successors(func, b)
                .into_iter()
                .filter_map(|s| cfg.rpo_pos.get(&s).copied())
                .collect()
        })
        .collect();

    if words > 0 {
        let mut changed = true;
        while changed {
            changed = false;
            for bi in (0..num_blocks).rev() {
                let b_base = bi * words;
                for &si in &succ_indices[bi] {
                    let s_base = si * words;
                    for w in 0..words {
                        let new_out = live_out[b_base + w] | live_in[s_base + w];
                        if new_out != live_out[b_base + w] {
                            live_out[b_base + w] = new_out;
                            changed = true;
                        }
                    }
                }
                for w in 0..words {
                    let new_in =
                        blk_use[b_base + w] | (live_out[b_base + w] & !blk_def[b_base + w]);
                    if new_in != live_in[b_base + w] {
                        live_in[b_base + w] = new_in;
                        changed = true;
                    }
                }
            }
        }
    }

    // Build conservative RPO live intervals `[start, end]` for each materialized value:
    // - Covers defining block, every block where the value is in `live_in` or `live_out`, AND
    //   for block parameters of `B`, covers every predecessor of `B` (since edge moves write the
    //   block-param local at the end of every predecessor!).
    let mut min_start: Vec<usize> = vec![0; num_mat];
    let mut max_end: Vec<usize> = vec![0; num_mat];
    for (id, &v) in mat_vals.iter().enumerate() {
        let def_blk = val_def_block[v.index()].unwrap_or(entry);
        let def_pos = cfg.rpo_pos.get(&def_blk).copied().unwrap_or(0);
        let mut start = def_pos;
        let mut end = def_pos;

        // If `v` is a block parameter of `def_blk`, include every predecessor's RPO position.
        if func.dfg.block_params(def_blk).contains(&v)
            && let Some(ps) = cfg.preds.get(&def_blk)
        {
            for &p in ps {
                if let Some(&pp) = cfg.rpo_pos.get(&p) {
                    start = start.min(pp);
                    end = end.max(pp);
                }
            }
        }
        min_start[id] = start;
        max_end[id] = end;
    }
    // Row-wise bit-scan over flat bitsets: visits only live `(block, value)` pairs in sequential
    // cache order instead of O(num_mat * num_blocks) column probes.
    if words > 0 {
        for bi in 0..num_blocks {
            let base = bi * words;
            for w in 0..words {
                let mut bits = live_in[base + w] | live_out[base + w] | blk_use[base + w];
                let id_base = w << 6;
                while bits != 0 {
                    let tz = bits.trailing_zeros() as usize;
                    let id = id_base + tz;
                    if bi < min_start[id] {
                        min_start[id] = bi;
                    }
                    if bi > max_end[id] {
                        max_end[id] = bi;
                    }
                    bits &= bits - 1;
                }
            }
        }
    }
    let mut intervals: Vec<(usize, usize, usize)> = (0..num_mat)
        .map(|id| (min_start[id], max_end[id], id))
        .collect();

    // Linear-scan local slot pooling per Wasm `ValType`.
    // Note: if two values are defined and last-used in the SAME block (`start == end == bi`),
    // they can overlap within `bi` — using strict `active_end < start` prevents same-block
    // reuse collisions completely while still recycling dead locals across blocks!
    intervals.sort_by_key(|&(start, end, id)| (start, end, id));
    let mut active: Vec<(usize, ValType, u32)> = Vec::new();
    let mut free_pools = TypedLocalPools::default();

    for (start, end, id) in intervals {
        // Expire strictly-finished intervals (`active_end < start`).
        let mut i = 0;
        while i < active.len() {
            if active[i].0 < start {
                let (_, ty, local_idx) = active.swap_remove(i);
                free_pools.pool_mut(ty).push(local_idx);
            } else {
                i += 1;
            }
        }
        let v = mat_vals[id];
        let wasm_ty = clif_type_to_wasm(func.dfg.value_type(v));
        let local_idx = free_pools
            .pool_mut(wasm_ty)
            .pop()
            .unwrap_or_else(|| alloc.alloc_fresh(wasm_ty));
        alloc.set_local(v, local_idx);
        active.push((end, wasm_ty, local_idx));
    }

    if frame_size > 0 {
        alloc.fp_local = Some(alloc.alloc_fresh(ValType::I32));
        if import_exc_tag {
            alloc.exc_local = Some(alloc.alloc_fresh(ValType::I64));
        }
    }
    if !cfg.is_reducible {
        alloc.dispatch_local = Some(alloc.alloc_fresh(ValType::I32));
    }

    (alloc, inline_values, val_def_inst)
}

struct LowerCtx<'a> {
    func: &'a Function,
    cfg: &'a StructuredCfg,
    helper_decls: &'a HelperDecls,
    helper_slots: &'a AHashMap<&'static str, u32>,
    types: WasmTypeTable,
    alloc: LocalAlloc,
    inline_values: Vec<bool>,
    val_def_inst: Vec<Option<Inst>>,
    stack_offsets: AHashMap<StackSlot, u32>,
    frame_size: u32,
    cold_only_frame: bool,
    frame_may_be_allocated: AHashSet<Block>,
    frame_known_allocated_in_block: bool,
    scopes: Vec<ScopeKind>,
    insns: Vec<WasmIns<'static>>,
}

impl LowerCtx<'_> {
    fn emit(&mut self, ins: WasmIns<'static>) {
        self.insns.push(ins);
    }

    fn resolve(&self, v: Value) -> Value {
        resolve_val(self.func, v)
    }

    fn val_type(&self, v: Value) -> Type {
        self.func.dfg.value_type(self.resolve(v))
    }

    fn wasm_type(&self, v: Value) -> ValType {
        clif_type_to_wasm(self.val_type(v))
    }

    /// Computes the relative Wasm branch depth for a forward or backward edge to `target`.
    fn label_depth(&self, src: Block, target: Block) -> Result<u32> {
        let src_pos = self.cfg.rpo_pos.get(&src).copied().unwrap_or(0);
        let dst_pos = self.cfg.rpo_pos.get(&target).copied().unwrap_or(0);
        let want_loop = dst_pos <= src_pos;
        for (depth, scope) in self.scopes.iter().rev().enumerate() {
            match *scope {
                ScopeKind::LoopHeader(b) if want_loop && b == target => return Ok(depth as u32),
                ScopeKind::ForwardBlock(b) if !want_loop && b == target => {
                    return Ok(depth as u32);
                }
                _ => {}
            }
        }
        Err(InternalError(format!(
            "wasm backend: missing structured label for edge {src} -> {target} (want_loop={want_loop}, scopes={:?})",
            self.scopes
        )))
    }

    /// Emits `ctx->jit_stack_ptr` frame allocation prologue (only when `frame_size > 0` and at
    /// least one hot block touches stack slots; cold-only leaf frames allocate lazily inside cold
    /// blocks so the hot path pays zero prologue overhead).
    fn emit_frame_prologue(&mut self) {
        if self.cold_only_frame {
            return;
        }
        if let Some(fp) = self.alloc.fp_local {
            // Parameter 0 is always `ctx_ptr: *mut FastJitContext` (I32 on wasm32).
            let off = AbiLayout::WASM32.ctx_jit_stack_ptr as u64;
            let mem = mem_arg(off, 2);
            self.emit(WasmIns::LocalGet(0));
            self.emit(WasmIns::LocalGet(0));
            self.emit(WasmIns::I32Load(mem));
            self.emit(WasmIns::LocalTee(fp));
            self.emit(WasmIns::I32Const(self.frame_size as i32));
            self.emit(WasmIns::I32Add);
            self.emit(WasmIns::I32Store(mem));
        }
    }

    /// Lazily allocates `ctx->jit_stack_ptr` inside a cold block when `cold_only_frame` is active.
    fn ensure_frame_allocated(&mut self) {
        if !self.cold_only_frame || self.frame_known_allocated_in_block {
            return;
        }
        if let Some(fp) = self.alloc.fp_local {
            let off = AbiLayout::WASM32.ctx_jit_stack_ptr as u64;
            let mem = mem_arg(off, 2);
            self.emit(WasmIns::LocalGet(fp));
            self.emit(WasmIns::I32Eqz);
            self.emit(WasmIns::If(BlockType::Empty));
            self.emit(WasmIns::LocalGet(0));
            self.emit(WasmIns::LocalGet(0));
            self.emit(WasmIns::I32Load(mem));
            self.emit(WasmIns::LocalTee(fp));
            self.emit(WasmIns::I32Const(self.frame_size as i32));
            self.emit(WasmIns::I32Add);
            self.emit(WasmIns::I32Store(mem));
            self.emit(WasmIns::End);
            self.frame_known_allocated_in_block = true;
        }
    }

    /// Emits `ctx->jit_stack_ptr = $fp` restoration epilogue (only when `frame_size > 0`).
    fn emit_frame_epilogue(&mut self, block: Option<Block>) {
        if let Some(fp) = self.alloc.fp_local {
            if self.cold_only_frame {
                if block.is_some_and(|b| !self.frame_may_be_allocated.contains(&b)) {
                    return;
                }
                let mem = mem_arg(AbiLayout::WASM32.ctx_jit_stack_ptr as u64, 2);
                self.emit(WasmIns::LocalGet(fp));
                self.emit(WasmIns::If(BlockType::Empty));
                self.emit(WasmIns::LocalGet(0));
                self.emit(WasmIns::LocalGet(fp));
                self.emit(WasmIns::I32Store(mem));
                self.emit(WasmIns::End);
            } else {
                let mem = mem_arg(AbiLayout::WASM32.ctx_jit_stack_ptr as u64, 2);
                self.emit(WasmIns::LocalGet(0));
                self.emit(WasmIns::LocalGet(fp));
                self.emit(WasmIns::I32Store(mem));
            }
        }
    }

    /// Pushes CLIF value `v` onto the WebAssembly operand stack (evaluating inline if pure/const,
    /// otherwise `local.get`).
    fn push_value(&mut self, v: Value) -> Result<()> {
        let v = self.resolve(v);
        let vi = v.index();
        if self.inline_values.get(vi).copied().unwrap_or(false) {
            let inst = self
                .val_def_inst
                .get(vi)
                .copied()
                .flatten()
                .ok_or_else(|| InternalError(format!("missing def inst for inlined {v}")))?;
            self.emit_inst_value(inst)
        } else if let Some(local) = self.alloc.get_local(v) {
            self.emit(WasmIns::LocalGet(local));
            Ok(())
        } else {
            Err(InternalError(format!("unallocated CLIF value {v}")))
        }
    }

    /// Pushes `v` normalized as a Wasm `i32` truthy condition (`0` or non-zero).
    fn push_cond_i32(&mut self, v: Value) -> Result<()> {
        let ty = self.val_type(v);
        self.push_value(v)?;
        if ty == types::I64 {
            self.emit(WasmIns::I64Const(0));
            self.emit(WasmIns::I64Ne);
        }
        Ok(())
    }

    /// Pushes an operand of type `I8`/`I16`/`I32`/`I64`, sign-extending `I8`/`I16` to `I32`
    /// when `signed == true` (preserving our zero-extended sub-word invariant).
    fn push_int_operand(&mut self, v: Value, signed: bool) -> Result<()> {
        let ty = self.val_type(v);
        self.push_value(v)?;
        if signed {
            if ty == types::I8 {
                self.emit(WasmIns::I32Extend8S);
            } else if ty == types::I16 {
                self.emit(WasmIns::I32Extend16S);
            }
        }
        Ok(())
    }

    /// Masks an `I8`/`I16` ALU result on top of stack to preserve the zero-extended invariant.
    fn mask_subword_result(&mut self, ty: Type) {
        if ty == types::I8 {
            self.emit(WasmIns::I32Const(0xFF));
            self.emit(WasmIns::I32And);
        } else if ty == types::I16 {
            self.emit(WasmIns::I32Const(0xFFFF));
            self.emit(WasmIns::I32And);
        }
    }

    /// Resolves `(base_val, total_offset_i64)` by folding constant `iadd` chains and `StackAddr`
    /// directly into Wasm `MemArg.offset`!
    fn resolve_addr_and_offset(&mut self, addr: Value, raw_offset: i32) -> Result<MemArg> {
        let mut cur = self.resolve(addr);
        let mut total_off = i64::from(raw_offset);

        // Iteratively fold `iadd(base, iconst(c))` chains and terminate if we reach a
        // `StackAddr(ss, off)`. Never bypass a materialized `cur` to read a non-parameter
        // materialized `base`, because `analyze_and_allocate_locals` only extends `base`'s live
        // range across `inline_values` and `base`'s local slot may have been recycled!
        let num_params = self.func.signature.params.len() as u32;
        for _ in 0..4 {
            let Some(def_inst) = self.val_def_inst.get(cur.index()).copied().flatten() else {
                break;
            };
            match &self.func.dfg.insts[def_inst] {
                InstructionData::StackAddr {
                    stack_slot, offset, ..
                } => {
                    let fp = self.alloc.fp_local.ok_or_else(|| {
                        InternalError("stack_addr without allocated fp_local".to_owned())
                    })?;
                    let slot_off =
                        i64::from(self.stack_offsets.get(stack_slot).copied().ok_or_else(
                            || InternalError("missing stack slot offset".to_owned()),
                        )?);
                    let combined = slot_off + i64::from(i32::from(*offset)) + total_off;
                    if let Ok(combined_u32) = u32::try_from(combined) {
                        self.ensure_frame_allocated();
                        self.emit(WasmIns::LocalGet(fp));
                        return Ok(mem_arg(u64::from(combined_u32), 0));
                    }
                    break;
                }
                InstructionData::Binary {
                    opcode: Opcode::Iadd,
                    args,
                } => {
                    let a = self.resolve(args[0]);
                    let b = self.resolve(args[1]);
                    let can_fold = |base: Value| -> bool {
                        self.inline_values
                            .get(cur.index())
                            .copied()
                            .unwrap_or(false)
                            || self
                                .alloc
                                .get_local(base)
                                .is_some_and(|local_idx| local_idx < num_params)
                            || self
                                .val_def_inst
                                .get(base.index())
                                .copied()
                                .flatten()
                                .is_some_and(|bi| {
                                    is_remat_const_opcode(self.func.dfg.insts[bi].opcode())
                                        || matches!(
                                            self.func.dfg.insts[bi],
                                            InstructionData::StackAddr { .. }
                                        )
                                })
                    };
                    if let Some(c) = self.const_i32_val(b)
                        && total_off + i64::from(c) >= 0
                        && total_off + i64::from(c) <= i64::from(u32::MAX)
                        && can_fold(a)
                    {
                        cur = a;
                        total_off += i64::from(c);
                        continue;
                    }
                    if let Some(c) = self.const_i32_val(a)
                        && total_off + i64::from(c) >= 0
                        && total_off + i64::from(c) <= i64::from(u32::MAX)
                        && can_fold(b)
                    {
                        cur = b;
                        total_off += i64::from(c);
                        continue;
                    }
                    break;
                }
                _ => break,
            }
        }

        self.push_value(cur)?;
        if let Ok(off_u32) = u32::try_from(total_off) {
            Ok(mem_arg(u64::from(off_u32), 0))
        } else {
            self.emit(WasmIns::I32Const(total_off as i32));
            self.emit(WasmIns::I32Add);
            Ok(mem_arg(0, 0))
        }
    }

    fn const_i32_val(&self, v: Value) -> Option<i32> {
        let inst = self
            .val_def_inst
            .get(self.resolve(v).index())
            .copied()
            .flatten()?;
        if let InstructionData::UnaryImm {
            opcode: Opcode::Iconst,
            imm,
        } = self.func.dfg.insts[inst]
        {
            i32::try_from(imm.bits()).ok()
        } else {
            None
        }
    }

    /// Emits parallel-copy edge moves for a branch `-> target(args)` into `target`'s param locals.
    fn emit_edge_moves(&mut self, target: Block, args: &[Value]) -> Result<()> {
        // Separate constant sources (never clobbered, emitted last) from local-to-local copies.
        enum Src {
            Local(u32),
            Const(Value),
        }

        let params = self.func.dfg.block_params(target);
        if args.is_empty() || params.is_empty() {
            return Ok(());
        }
        debug_assert_eq!(args.len(), params.len());

        let mut const_moves: Vec<(u32, Value)> = Vec::new();
        let mut copies: Vec<(u32, u32, ValType)> = Vec::new();

        for (&param, &arg) in params.iter().zip(args.iter()) {
            let dst = self
                .alloc
                .get_local(self.resolve(param))
                .ok_or_else(|| InternalError(format!("missing local for block param {param}")))?;
            let arg = self.resolve(arg);
            let src = if self
                .inline_values
                .get(arg.index())
                .copied()
                .unwrap_or(false)
            {
                Src::Const(arg)
            } else {
                let s = self
                    .alloc
                    .get_local(arg)
                    .ok_or_else(|| InternalError(format!("missing local for edge arg {arg}")))?;
                Src::Local(s)
            };
            match src {
                Src::Local(s) if s == dst => {}
                Src::Local(s) => copies.push((dst, s, self.wasm_type(param))),
                Src::Const(c) => const_moves.push((dst, c)),
            }
        }

        // Resolve arbitrary parallel-copy DAGs and permutation cycles using scratch locals.
        while !copies.is_empty() {
            let ready_idx = copies
                .iter()
                .position(|&(dst, _, _)| !copies.iter().any(|&(_, src, _)| src == dst));
            if let Some(idx) = ready_idx {
                let (dst, src, _) = copies.swap_remove(idx);
                self.emit(WasmIns::LocalGet(src));
                self.emit(WasmIns::LocalSet(dst));
            } else {
                // Break a cycle: save `copies[0].dst` into a typed scratch local and rewrite reads.
                let (cycle_dst, _, ty) = copies[0];
                let tmp = self.alloc.scratch(ty, 0);
                self.emit(WasmIns::LocalGet(cycle_dst));
                self.emit(WasmIns::LocalSet(tmp));
                for &mut (_, ref mut src, _) in &mut copies {
                    if *src == cycle_dst {
                        *src = tmp;
                    }
                }
            }
        }

        // Emit constant/inlined edge arguments after all local-to-local copies complete.
        for (dst, c) in const_moves {
            self.push_value(c)?;
            self.emit(WasmIns::LocalSet(dst));
        }
        Ok(())
    }

    /// Emits a single non-terminator CLIF instruction leaving its result(s) on the Wasm stack.
    fn emit_inst_value(&mut self, inst: Inst) -> Result<()> {
        let data = self.func.dfg.insts[inst];
        let res_ty = self
            .func
            .dfg
            .inst_results(inst)
            .first()
            .map(|&v| self.func.dfg.value_type(v));

        match data {
            InstructionData::UnaryImm {
                opcode: Opcode::Iconst,
                imm,
            } => {
                let ty = res_ty.unwrap_or(types::I32);
                let bits = imm.bits();
                if ty == types::I64 {
                    self.emit(WasmIns::I64Const(bits));
                } else if ty == types::I8 {
                    self.emit(WasmIns::I32Const(i32::from(bits as u8)));
                } else if ty == types::I16 {
                    self.emit(WasmIns::I32Const(i32::from(bits as u16)));
                } else {
                    self.emit(WasmIns::I32Const(bits as i32));
                }
            }
            InstructionData::UnaryIeee32 {
                opcode: Opcode::F32const,
                imm,
            } => {
                self.emit(WasmIns::F32Const(Ieee32::new(imm.bits())));
            }
            InstructionData::UnaryIeee64 {
                opcode: Opcode::F64const,
                imm,
            } => {
                self.emit(WasmIns::F64Const(Ieee64::new(imm.bits())));
            }
            InstructionData::UnaryConst {
                opcode: Opcode::Vconst,
                constant_handle,
            } => {
                let bytes = self.func.dfg.constants.get(constant_handle).as_slice();
                let mut arr = [0u8; 16];
                let n = bytes.len().min(16);
                arr[..n].copy_from_slice(&bytes[..n]);
                self.emit(WasmIns::V128Const(i128::from_le_bytes(arr)));
            }
            InstructionData::NullAry {
                opcode: Opcode::Fence | Opcode::Nop,
            } => {}

            InstructionData::StackAddr {
                stack_slot, offset, ..
            } => {
                let fp = self.alloc.fp_local.ok_or_else(|| {
                    InternalError("stack_addr without allocated fp_local".to_owned())
                })?;
                let slot_off = self
                    .stack_offsets
                    .get(&stack_slot)
                    .copied()
                    .ok_or_else(|| InternalError("missing stack slot offset".to_owned()))?;
                let total = (slot_off as i32).wrapping_add(i32::from(offset));
                self.ensure_frame_allocated();
                self.emit(WasmIns::LocalGet(fp));
                if total != 0 {
                    self.emit(WasmIns::I32Const(total));
                    self.emit(WasmIns::I32Add);
                }
            }

            InstructionData::Unary { opcode, arg } => {
                let ty = res_ty.unwrap_or_else(|| self.val_type(arg));
                let src_ty = self.val_type(arg);
                match opcode {
                    Opcode::Ineg => {
                        if ty == types::I64 {
                            self.emit(WasmIns::I64Const(0));
                            self.push_value(arg)?;
                            self.emit(WasmIns::I64Sub);
                        } else if ty.is_vector() {
                            self.push_value(arg)?;
                            self.emit_vec_unary(opcode, ty)?;
                        } else {
                            self.emit(WasmIns::I32Const(0));
                            self.push_value(arg)?;
                            self.emit(WasmIns::I32Sub);
                            self.mask_subword_result(ty);
                        }
                    }
                    Opcode::Bnot => {
                        self.push_value(arg)?;
                        if ty == types::I64 {
                            self.emit(WasmIns::I64Const(-1));
                            self.emit(WasmIns::I64Xor);
                        } else if ty.is_vector() {
                            self.emit(WasmIns::V128Not);
                        } else {
                            self.emit(WasmIns::I32Const(-1));
                            self.emit(WasmIns::I32Xor);
                            self.mask_subword_result(ty);
                        }
                    }
                    Opcode::Iabs => {
                        if ty == types::I64 {
                            let s0 = self.alloc.scratch(ValType::I64, 0);
                            let s1 = self.alloc.scratch(ValType::I64, 1);
                            self.push_value(arg)?;
                            self.emit(WasmIns::LocalTee(s0));
                            self.emit(WasmIns::I64Const(63));
                            self.emit(WasmIns::I64ShrS);
                            self.emit(WasmIns::LocalTee(s1));
                            self.emit(WasmIns::LocalGet(s0));
                            self.emit(WasmIns::I64Xor);
                            self.emit(WasmIns::LocalGet(s1));
                            self.emit(WasmIns::I64Sub);
                        } else if ty.is_vector() {
                            self.push_value(arg)?;
                            self.emit_vec_unary(opcode, ty)?;
                        } else {
                            let s0 = self.alloc.scratch(ValType::I32, 0);
                            let s1 = self.alloc.scratch(ValType::I32, 1);
                            self.push_int_operand(arg, true)?;
                            self.emit(WasmIns::LocalTee(s0));
                            self.emit(WasmIns::I32Const(31));
                            self.emit(WasmIns::I32ShrS);
                            self.emit(WasmIns::LocalTee(s1));
                            self.emit(WasmIns::LocalGet(s0));
                            self.emit(WasmIns::I32Xor);
                            self.emit(WasmIns::LocalGet(s1));
                            self.emit(WasmIns::I32Sub);
                            self.mask_subword_result(ty);
                        }
                    }
                    Opcode::Clz => {
                        self.push_value(arg)?;
                        if ty == types::I64 {
                            self.emit(WasmIns::I64Clz);
                        } else {
                            self.emit(WasmIns::I32Clz);
                            if ty == types::I8 {
                                self.emit(WasmIns::I32Const(24));
                                self.emit(WasmIns::I32Sub);
                            } else if ty == types::I16 {
                                self.emit(WasmIns::I32Const(16));
                                self.emit(WasmIns::I32Sub);
                            }
                        }
                    }
                    Opcode::Ctz => {
                        self.push_value(arg)?;
                        if ty == types::I64 {
                            self.emit(WasmIns::I64Ctz);
                        } else if ty == types::I8 {
                            self.emit(WasmIns::I32Const(0x100));
                            self.emit(WasmIns::I32Or);
                            self.emit(WasmIns::I32Ctz);
                        } else if ty == types::I16 {
                            self.emit(WasmIns::I32Const(0x1_0000));
                            self.emit(WasmIns::I32Or);
                            self.emit(WasmIns::I32Ctz);
                        } else {
                            self.emit(WasmIns::I32Ctz);
                        }
                    }
                    Opcode::Popcnt => {
                        self.push_value(arg)?;
                        if ty == types::I64 {
                            self.emit(WasmIns::I64Popcnt);
                        } else if ty == types::I8X16 {
                            self.emit(WasmIns::I8x16Popcnt);
                        } else {
                            self.emit(WasmIns::I32Popcnt);
                        }
                    }
                    Opcode::Bswap => self.emit_bswap(arg, ty)?,
                    Opcode::Bmask => {
                        if ty == types::I64 {
                            self.emit(WasmIns::I64Const(-1));
                            self.emit(WasmIns::I64Const(0));
                        } else {
                            let all_ones = if ty == types::I8 {
                                0xFF
                            } else if ty == types::I16 {
                                0xFFFF
                            } else {
                                -1
                            };
                            self.emit(WasmIns::I32Const(all_ones));
                            self.emit(WasmIns::I32Const(0));
                        }
                        self.push_cond_i32(arg)?;
                        self.emit(WasmIns::Select);
                    }
                    Opcode::Sextend => {
                        self.push_value(arg)?;
                        match (src_ty, ty) {
                            (types::I8, types::I16) => {
                                self.emit(WasmIns::I32Extend8S);
                                self.mask_subword_result(types::I16);
                            }
                            (types::I8, types::I32) => self.emit(WasmIns::I32Extend8S),
                            (types::I16, types::I32) => self.emit(WasmIns::I32Extend16S),
                            (types::I8, types::I64) => {
                                self.emit(WasmIns::I32Extend8S);
                                self.emit(WasmIns::I64ExtendI32S);
                            }
                            (types::I16, types::I64) => {
                                self.emit(WasmIns::I32Extend16S);
                                self.emit(WasmIns::I64ExtendI32S);
                            }
                            (types::I32, types::I64) => self.emit(WasmIns::I64ExtendI32S),
                            _ => {
                                return Err(InternalError(format!(
                                    "wasm backend: unsupported sextend {src_ty} -> {ty}"
                                )));
                            }
                        }
                    }
                    Opcode::Uextend => {
                        self.push_value(arg)?;
                        // Because I8/I16 values are already zero-extended in i32, I8/I16 -> I32 is a no-op!
                        if ty == types::I64 && src_ty != types::I64 {
                            self.emit(WasmIns::I64ExtendI32U);
                        }
                    }
                    Opcode::Ireduce => {
                        self.push_value(arg)?;
                        if src_ty == types::I64 && ty != types::I64 {
                            self.emit(WasmIns::I32WrapI64);
                        }
                        self.mask_subword_result(ty);
                    }
                    Opcode::Fneg => {
                        self.push_value(arg)?;
                        if ty == types::F32 {
                            self.emit(WasmIns::F32Neg);
                        } else if ty == types::F64 {
                            self.emit(WasmIns::F64Neg);
                        } else {
                            self.emit_vec_unary(opcode, ty)?;
                        }
                    }
                    Opcode::Fabs => {
                        self.push_value(arg)?;
                        if ty == types::F32 {
                            self.emit(WasmIns::F32Abs);
                        } else if ty == types::F64 {
                            self.emit(WasmIns::F64Abs);
                        } else {
                            self.emit_vec_unary(opcode, ty)?;
                        }
                    }
                    Opcode::Sqrt => {
                        self.push_value(arg)?;
                        if ty == types::F32 {
                            self.emit(WasmIns::F32Sqrt);
                        } else if ty == types::F64 {
                            self.emit(WasmIns::F64Sqrt);
                        } else {
                            self.emit_vec_unary(opcode, ty)?;
                        }
                    }
                    Opcode::Ceil => {
                        self.push_value(arg)?;
                        if ty == types::F32 {
                            self.emit(WasmIns::F32Ceil);
                        } else if ty == types::F64 {
                            self.emit(WasmIns::F64Ceil);
                        } else {
                            self.emit_vec_unary(opcode, ty)?;
                        }
                    }
                    Opcode::Floor => {
                        self.push_value(arg)?;
                        if ty == types::F32 {
                            self.emit(WasmIns::F32Floor);
                        } else if ty == types::F64 {
                            self.emit(WasmIns::F64Floor);
                        } else {
                            self.emit_vec_unary(opcode, ty)?;
                        }
                    }
                    Opcode::Trunc => {
                        self.push_value(arg)?;
                        if ty == types::F32 {
                            self.emit(WasmIns::F32Trunc);
                        } else if ty == types::F64 {
                            self.emit(WasmIns::F64Trunc);
                        } else {
                            self.emit_vec_unary(opcode, ty)?;
                        }
                    }
                    Opcode::Nearest => {
                        self.push_value(arg)?;
                        if ty == types::F32 {
                            self.emit(WasmIns::F32Nearest);
                        } else if ty == types::F64 {
                            self.emit(WasmIns::F64Nearest);
                        } else {
                            self.emit_vec_unary(opcode, ty)?;
                        }
                    }
                    Opcode::Fpromote => {
                        self.push_value(arg)?;
                        self.emit(WasmIns::F64PromoteF32);
                    }
                    Opcode::Fdemote => {
                        self.push_value(arg)?;
                        self.emit(WasmIns::F32DemoteF64);
                    }
                    Opcode::FcvtFromSint => {
                        self.push_int_operand(arg, true)?;
                        match (src_ty, ty) {
                            (types::I64, types::F32) => self.emit(WasmIns::F32ConvertI64S),
                            (types::I64, types::F64) => self.emit(WasmIns::F64ConvertI64S),
                            (_, types::F32) => self.emit(WasmIns::F32ConvertI32S),
                            (_, types::F64) => self.emit(WasmIns::F64ConvertI32S),
                            _ => {
                                return Err(InternalError(format!(
                                    "wasm backend: unsupported fcvt_from_sint {src_ty} -> {ty}"
                                )));
                            }
                        }
                    }
                    Opcode::FcvtFromUint => {
                        self.push_value(arg)?;
                        match (src_ty, ty) {
                            (types::I64, types::F32) => self.emit(WasmIns::F32ConvertI64U),
                            (types::I64, types::F64) => self.emit(WasmIns::F64ConvertI64U),
                            (_, types::F32) => self.emit(WasmIns::F32ConvertI32U),
                            (_, types::F64) => self.emit(WasmIns::F64ConvertI32U),
                            _ => {
                                return Err(InternalError(format!(
                                    "wasm backend: unsupported fcvt_from_uint {src_ty} -> {ty}"
                                )));
                            }
                        }
                    }
                    Opcode::FcvtToSintSat | Opcode::FcvtToSint => {
                        self.push_value(arg)?;
                        match (src_ty, ty) {
                            (types::F32, types::I64) => self.emit(WasmIns::I64TruncSatF32S),
                            (types::F64, types::I64) => self.emit(WasmIns::I64TruncSatF64S),
                            (types::F32, _) => self.emit(WasmIns::I32TruncSatF32S),
                            (types::F64, _) => self.emit(WasmIns::I32TruncSatF64S),
                            _ => {
                                return Err(InternalError(format!(
                                    "wasm backend: unsupported fcvt_to_sint {src_ty} -> {ty}"
                                )));
                            }
                        }
                    }
                    Opcode::FcvtToUintSat | Opcode::FcvtToUint => {
                        self.push_value(arg)?;
                        match (src_ty, ty) {
                            (types::F32, types::I64) => self.emit(WasmIns::I64TruncSatF32U),
                            (types::F64, types::I64) => self.emit(WasmIns::I64TruncSatF64U),
                            (types::F32, _) => self.emit(WasmIns::I32TruncSatF32U),
                            (types::F64, _) => self.emit(WasmIns::I32TruncSatF64U),
                            _ => {
                                return Err(InternalError(format!(
                                    "wasm backend: unsupported fcvt_to_uint {src_ty} -> {ty}"
                                )));
                            }
                        }
                    }
                    Opcode::Splat => {
                        self.push_value(arg)?;
                        match ty {
                            types::I8X16 => self.emit(WasmIns::I8x16Splat),
                            types::I16X8 => self.emit(WasmIns::I16x8Splat),
                            types::I32X4 => self.emit(WasmIns::I32x4Splat),
                            types::I64X2 => self.emit(WasmIns::I64x2Splat),
                            types::F32X4 => self.emit(WasmIns::F32x4Splat),
                            types::F64X2 => self.emit(WasmIns::F64x2Splat),
                            _ => {
                                return Err(InternalError(format!(
                                    "wasm backend: unsupported splat {ty}"
                                )));
                            }
                        }
                    }
                    Opcode::VanyTrue => {
                        self.push_value(arg)?;
                        self.emit(WasmIns::V128AnyTrue);
                    }
                    Opcode::VallTrue => {
                        self.push_value(arg)?;
                        match src_ty {
                            types::I8X16 => self.emit(WasmIns::I8x16AllTrue),
                            types::I16X8 => self.emit(WasmIns::I16x8AllTrue),
                            types::I32X4 => self.emit(WasmIns::I32x4AllTrue),
                            types::I64X2 => self.emit(WasmIns::I64x2AllTrue),
                            _ => {
                                return Err(InternalError(format!(
                                    "wasm backend: unsupported vall_true {src_ty}"
                                )));
                            }
                        }
                    }
                    Opcode::VhighBits => {
                        self.push_value(arg)?;
                        match src_ty {
                            types::I8X16 => self.emit(WasmIns::I8x16Bitmask),
                            types::I16X8 => self.emit(WasmIns::I16x8Bitmask),
                            types::I32X4 => self.emit(WasmIns::I32x4Bitmask),
                            types::I64X2 => self.emit(WasmIns::I64x2Bitmask),
                            _ => {
                                return Err(InternalError(format!(
                                    "wasm backend: unsupported vhigh_bits {src_ty}"
                                )));
                            }
                        }
                    }
                    other => {
                        return Err(InternalError(format!(
                            "wasm backend: unsupported unary opcode {other} ({src_ty} -> {ty})"
                        )));
                    }
                }
            }

            InstructionData::Binary { opcode, args } => {
                let ty = res_ty.unwrap_or_else(|| self.val_type(args[0]));
                let a = args[0];
                let b = args[1];
                match opcode {
                    Opcode::Iadd => {
                        self.push_value(a)?;
                        self.push_value(b)?;
                        if ty.is_vector() {
                            self.emit_vec_binary(opcode, ty)?;
                        } else if ty == types::I64 {
                            self.emit(WasmIns::I64Add);
                        } else {
                            self.emit(WasmIns::I32Add);
                            self.mask_subword_result(ty);
                        }
                    }
                    Opcode::Isub => {
                        self.push_value(a)?;
                        self.push_value(b)?;
                        if ty.is_vector() {
                            self.emit_vec_binary(opcode, ty)?;
                        } else if ty == types::I64 {
                            self.emit(WasmIns::I64Sub);
                        } else {
                            self.emit(WasmIns::I32Sub);
                            self.mask_subword_result(ty);
                        }
                    }
                    Opcode::Imul => {
                        self.push_value(a)?;
                        self.push_value(b)?;
                        if ty.is_vector() {
                            self.emit_vec_binary(opcode, ty)?;
                        } else if ty == types::I64 {
                            self.emit(WasmIns::I64Mul);
                        } else {
                            self.emit(WasmIns::I32Mul);
                            self.mask_subword_result(ty);
                        }
                    }
                    Opcode::Smulhi => self.emit_mulhi(true, ty, a, b)?,
                    Opcode::Umulhi => self.emit_mulhi(false, ty, a, b)?,
                    Opcode::Sdiv => {
                        self.push_int_operand(a, true)?;
                        self.push_int_operand(b, true)?;
                        if ty == types::I64 {
                            self.emit(WasmIns::I64DivS);
                        } else {
                            self.emit(WasmIns::I32DivS);
                            self.mask_subword_result(ty);
                        }
                    }
                    Opcode::Udiv => {
                        self.push_value(a)?;
                        self.push_value(b)?;
                        if ty == types::I64 {
                            self.emit(WasmIns::I64DivU);
                        } else {
                            self.emit(WasmIns::I32DivU);
                            self.mask_subword_result(ty);
                        }
                    }
                    Opcode::Srem => {
                        self.push_int_operand(a, true)?;
                        self.push_int_operand(b, true)?;
                        if ty == types::I64 {
                            self.emit(WasmIns::I64RemS);
                        } else {
                            self.emit(WasmIns::I32RemS);
                            self.mask_subword_result(ty);
                        }
                    }
                    Opcode::Urem => {
                        self.push_value(a)?;
                        self.push_value(b)?;
                        if ty == types::I64 {
                            self.emit(WasmIns::I64RemU);
                        } else {
                            self.emit(WasmIns::I32RemU);
                            self.mask_subword_result(ty);
                        }
                    }
                    Opcode::Band => {
                        self.push_value(a)?;
                        self.push_value(b)?;
                        if ty == types::I64 {
                            self.emit(WasmIns::I64And);
                        } else if ty.is_vector() {
                            self.emit(WasmIns::V128And);
                        } else {
                            self.emit(WasmIns::I32And);
                        }
                    }
                    Opcode::Bor => {
                        self.push_value(a)?;
                        self.push_value(b)?;
                        if ty == types::I64 {
                            self.emit(WasmIns::I64Or);
                        } else if ty.is_vector() {
                            self.emit(WasmIns::V128Or);
                        } else {
                            self.emit(WasmIns::I32Or);
                        }
                    }
                    Opcode::Bxor => {
                        self.push_value(a)?;
                        self.push_value(b)?;
                        if ty == types::I64 {
                            self.emit(WasmIns::I64Xor);
                        } else if ty.is_vector() {
                            self.emit(WasmIns::V128Xor);
                        } else {
                            self.emit(WasmIns::I32Xor);
                        }
                    }
                    Opcode::Ishl | Opcode::Ushr | Opcode::Sshr | Opcode::Rotl | Opcode::Rotr => {
                        self.emit_shift_or_rotate(opcode, ty, a, b)?;
                    }
                    Opcode::Smin | Opcode::Smax | Opcode::Umin | Opcode::Umax => {
                        if ty.is_vector() {
                            self.push_value(a)?;
                            self.push_value(b)?;
                            self.emit_vec_binary(opcode, ty)?;
                        } else {
                            self.emit_int_minmax(opcode, ty, a, b)?;
                        }
                    }
                    Opcode::Fadd => {
                        self.push_value(a)?;
                        self.push_value(b)?;
                        if ty == types::F32 {
                            self.emit(WasmIns::F32Add);
                        } else if ty == types::F64 {
                            self.emit(WasmIns::F64Add);
                        } else {
                            self.emit_vec_binary(opcode, ty)?;
                        }
                    }
                    Opcode::Fsub => {
                        self.push_value(a)?;
                        self.push_value(b)?;
                        if ty == types::F32 {
                            self.emit(WasmIns::F32Sub);
                        } else if ty == types::F64 {
                            self.emit(WasmIns::F64Sub);
                        } else {
                            self.emit_vec_binary(opcode, ty)?;
                        }
                    }
                    Opcode::Fmul => {
                        self.push_value(a)?;
                        self.push_value(b)?;
                        if ty == types::F32 {
                            self.emit(WasmIns::F32Mul);
                        } else if ty == types::F64 {
                            self.emit(WasmIns::F64Mul);
                        } else {
                            self.emit_vec_binary(opcode, ty)?;
                        }
                    }
                    Opcode::Fdiv => {
                        self.push_value(a)?;
                        self.push_value(b)?;
                        if ty == types::F32 {
                            self.emit(WasmIns::F32Div);
                        } else if ty == types::F64 {
                            self.emit(WasmIns::F64Div);
                        } else {
                            self.emit_vec_binary(opcode, ty)?;
                        }
                    }
                    Opcode::Fmin => {
                        self.push_value(a)?;
                        self.push_value(b)?;
                        if ty == types::F32 {
                            self.emit(WasmIns::F32Min);
                        } else if ty == types::F64 {
                            self.emit(WasmIns::F64Min);
                        } else {
                            self.emit_vec_binary(opcode, ty)?;
                        }
                    }
                    Opcode::Fmax => {
                        self.push_value(a)?;
                        self.push_value(b)?;
                        if ty == types::F32 {
                            self.emit(WasmIns::F32Max);
                        } else if ty == types::F64 {
                            self.emit(WasmIns::F64Max);
                        } else {
                            self.emit_vec_binary(opcode, ty)?;
                        }
                    }
                    Opcode::Fcopysign => {
                        self.push_value(a)?;
                        self.push_value(b)?;
                        if ty == types::F32 {
                            self.emit(WasmIns::F32Copysign);
                        } else {
                            self.emit(WasmIns::F64Copysign);
                        }
                    }
                    Opcode::SaddSat | Opcode::UaddSat | Opcode::SsubSat | Opcode::UsubSat => {
                        self.push_value(a)?;
                        self.push_value(b)?;
                        self.emit_vec_binary(opcode, ty)?;
                    }
                    Opcode::Swizzle => {
                        self.push_value(a)?;
                        self.push_value(b)?;
                        self.emit(WasmIns::I8x16Swizzle);
                    }
                    other => {
                        return Err(InternalError(format!(
                            "wasm backend: unsupported binary opcode {other} ({ty})"
                        )));
                    }
                }
            }

            InstructionData::IntCompare { cond, args, .. } => {
                let op_ty = self.val_type(args[0]);
                if op_ty.is_vector() {
                    self.push_value(args[0])?;
                    self.push_value(args[1])?;
                    self.emit_vec_icmp(cond, op_ty)?;
                } else {
                    let is_signed = matches!(
                        cond,
                        IntCC::SignedLessThan
                            | IntCC::SignedLessThanOrEqual
                            | IntCC::SignedGreaterThan
                            | IntCC::SignedGreaterThanOrEqual
                    );
                    self.push_int_operand(args[0], is_signed)?;
                    self.push_int_operand(args[1], is_signed)?;
                    if op_ty == types::I64 {
                        self.emit(match cond {
                            IntCC::Equal => WasmIns::I64Eq,
                            IntCC::NotEqual => WasmIns::I64Ne,
                            IntCC::SignedLessThan => WasmIns::I64LtS,
                            IntCC::UnsignedLessThan => WasmIns::I64LtU,
                            IntCC::SignedGreaterThan => WasmIns::I64GtS,
                            IntCC::UnsignedGreaterThan => WasmIns::I64GtU,
                            IntCC::SignedLessThanOrEqual => WasmIns::I64LeS,
                            IntCC::UnsignedLessThanOrEqual => WasmIns::I64LeU,
                            IntCC::SignedGreaterThanOrEqual => WasmIns::I64GeS,
                            IntCC::UnsignedGreaterThanOrEqual => WasmIns::I64GeU,
                        });
                    } else {
                        self.emit(match cond {
                            IntCC::Equal => WasmIns::I32Eq,
                            IntCC::NotEqual => WasmIns::I32Ne,
                            IntCC::SignedLessThan => WasmIns::I32LtS,
                            IntCC::UnsignedLessThan => WasmIns::I32LtU,
                            IntCC::SignedGreaterThan => WasmIns::I32GtS,
                            IntCC::UnsignedGreaterThan => WasmIns::I32GtU,
                            IntCC::SignedLessThanOrEqual => WasmIns::I32LeS,
                            IntCC::UnsignedLessThanOrEqual => WasmIns::I32LeU,
                            IntCC::SignedGreaterThanOrEqual => WasmIns::I32GeS,
                            IntCC::UnsignedGreaterThanOrEqual => WasmIns::I32GeU,
                        });
                    }
                }
            }

            InstructionData::FloatCompare { cond, args, .. } => {
                let op_ty = self.val_type(args[0]);
                if op_ty.is_vector() {
                    self.push_value(args[0])?;
                    self.push_value(args[1])?;
                    self.emit_vec_fcmp(cond, op_ty)?;
                } else {
                    self.emit_scalar_fcmp(cond, op_ty, args[0], args[1])?;
                }
            }

            InstructionData::Ternary { opcode, args } => match opcode {
                Opcode::Select | Opcode::SelectSpectreGuard => {
                    self.push_value(args[1])?;
                    self.push_value(args[2])?;
                    self.push_cond_i32(args[0])?;
                    self.emit(WasmIns::Select);
                }
                Opcode::Bitselect => {
                    self.push_value(args[1])?;
                    self.push_value(args[2])?;
                    self.push_value(args[0])?;
                    self.emit(WasmIns::V128Bitselect);
                }
                other => {
                    return Err(InternalError(format!(
                        "wasm backend: unsupported ternary opcode {other}"
                    )));
                }
            },

            InstructionData::BinaryImm8 {
                opcode: Opcode::Extractlane,
                arg,
                imm,
            } => {
                let vec_ty = self.val_type(arg);
                self.push_value(arg)?;
                match vec_ty {
                    types::I8X16 => self.emit(WasmIns::I8x16ExtractLaneU(imm)),
                    types::I16X8 => self.emit(WasmIns::I16x8ExtractLaneU(imm)),
                    types::I32X4 => self.emit(WasmIns::I32x4ExtractLane(imm)),
                    types::I64X2 => self.emit(WasmIns::I64x2ExtractLane(imm)),
                    types::F32X4 => self.emit(WasmIns::F32x4ExtractLane(imm)),
                    types::F64X2 => self.emit(WasmIns::F64x2ExtractLane(imm)),
                    _ => {
                        return Err(InternalError(format!(
                            "wasm backend: unsupported extractlane on {vec_ty}"
                        )));
                    }
                }
            }

            InstructionData::TernaryImm8 {
                opcode: Opcode::Insertlane,
                args,
                imm,
            } => {
                let vec_ty = self.val_type(args[0]);
                self.push_value(args[0])?;
                self.push_value(args[1])?;
                match vec_ty {
                    types::I8X16 => self.emit(WasmIns::I8x16ReplaceLane(imm)),
                    types::I16X8 => self.emit(WasmIns::I16x8ReplaceLane(imm)),
                    types::I32X4 => self.emit(WasmIns::I32x4ReplaceLane(imm)),
                    types::I64X2 => self.emit(WasmIns::I64x2ReplaceLane(imm)),
                    types::F32X4 => self.emit(WasmIns::F32x4ReplaceLane(imm)),
                    types::F64X2 => self.emit(WasmIns::F64x2ReplaceLane(imm)),
                    _ => {
                        return Err(InternalError(format!(
                            "wasm backend: unsupported insertlane on {vec_ty}"
                        )));
                    }
                }
            }

            InstructionData::Shuffle { args, imm, .. } => {
                let mask_bytes = self.func.dfg.immediates.get(imm).ok_or_else(|| {
                    InternalError("wasm backend: missing shuffle immediate".to_owned())
                })?;
                let mut lanes = [0u8; 16];
                let n = mask_bytes.as_slice().len().min(16);
                lanes[..n].copy_from_slice(&mask_bytes.as_slice()[..n]);
                self.push_value(args[0])?;
                self.push_value(args[1])?;
                self.emit(WasmIns::I8x16Shuffle(lanes));
            }

            InstructionData::Load {
                opcode,
                arg,
                offset,
                ..
            } => {
                let ty = res_ty.unwrap_or(types::I32);
                let mem = self.resolve_addr_and_offset(arg, i32::from(offset))?;
                self.emit_load(opcode, ty, mem)?;
            }

            InstructionData::LoadNoOffset { opcode, arg, .. } => {
                let ty = res_ty.unwrap_or(types::I32);
                if opcode == Opcode::Bitcast {
                    let src_ty = self.val_type(arg);
                    self.push_value(arg)?;
                    match (src_ty, ty) {
                        (types::I32, types::F32) => self.emit(WasmIns::F32ReinterpretI32),
                        (types::F32, types::I32) => self.emit(WasmIns::I32ReinterpretF32),
                        (types::I64, types::F64) => self.emit(WasmIns::F64ReinterpretI64),
                        (types::F64, types::I64) => self.emit(WasmIns::I64ReinterpretF64),
                        (a, b) if a == b || (a.is_vector() && b.is_vector()) => {}
                        _ => {
                            return Err(InternalError(format!(
                                "wasm backend: unsupported bitcast {src_ty} -> {ty}"
                            )));
                        }
                    }
                } else {
                    let mem = self.resolve_addr_and_offset(arg, 0)?;
                    self.emit_load(opcode, ty, mem)?;
                }
            }

            InstructionData::Store {
                opcode,
                args,
                offset,
                ..
            } => {
                let val_ty = self.val_type(args[0]);
                let mem = self.resolve_addr_and_offset(args[1], i32::from(offset))?;
                self.push_value(args[0])?;
                self.emit_store(opcode, val_ty, mem)?;
            }

            InstructionData::StoreNoOffset { opcode, args, .. } => {
                let val_ty = self.val_type(args[0]);
                let mem = self.resolve_addr_and_offset(args[1], 0)?;
                self.push_value(args[0])?;
                self.emit_store(opcode, val_ty, mem)?;
            }

            InstructionData::AtomicRmw { op, args, .. } => {
                let ty = res_ty.unwrap_or(types::I32);
                self.emit_single_threaded_atomic_rmw(op, ty, args[0], args[1])?;
            }

            InstructionData::AtomicCas { args, .. } => {
                let ty = res_ty.unwrap_or(types::I32);
                self.emit_single_threaded_atomic_cas(ty, args[0], args[1], args[2])?;
            }

            InstructionData::Call { func_ref, args, .. } => {
                let ext = &self.func.dfg.ext_funcs[func_ref];
                let sig = &self.func.dfg.signatures[ext.signature];
                let type_index = self.types.intern_clif(sig);
                let slot = self.resolve_helper_slot(&ext.name)?;
                let arg_vals: Vec<Value> = args.as_slice(&self.func.dfg.value_lists).to_vec();
                for v in arg_vals {
                    self.push_value(v)?;
                }
                self.emit(WasmIns::I32Const(slot as i32));
                self.emit(WasmIns::CallIndirect {
                    type_index,
                    table_index: 0,
                });
            }

            InstructionData::CallIndirect { sig_ref, args, .. } => {
                let sig = &self.func.dfg.signatures[sig_ref];
                let type_index = self.types.intern_clif(sig);
                let arg_vals: Vec<Value> = args.as_slice(&self.func.dfg.value_lists).to_vec();
                let callee = arg_vals[0];
                for &v in &arg_vals[1..] {
                    self.push_value(v)?;
                }
                self.push_value(callee)?;
                self.emit(WasmIns::CallIndirect {
                    type_index,
                    table_index: 0,
                });
            }

            InstructionData::Trap { .. } => {
                self.emit(WasmIns::Unreachable);
            }

            InstructionData::CondTrap { opcode, arg, .. } => {
                self.push_cond_i32(arg)?;
                if opcode == Opcode::Trapz {
                    self.emit(WasmIns::I32Eqz);
                }
                self.emit(WasmIns::If(BlockType::Empty));
                self.emit(WasmIns::Unreachable);
                self.emit(WasmIns::End);
            }

            other => {
                return Err(InternalError(format!(
                    "wasm backend: unsupported CLIF instruction {other:?}"
                )));
            }
        }
        Ok(())
    }

    fn resolve_helper_slot(&self, name: &ExternalName) -> Result<u32> {
        let ExternalName::User(user_ref) = name else {
            return Err(InternalError(format!(
                "wasm backend: unsupported non-user external call {name:?}"
            )));
        };
        let user_name = &self.func.params.user_named_funcs()[*user_ref];
        let sym_name = self
            .helper_decls
            .symbol_name(user_name.index)
            .ok_or_else(|| {
                InternalError(format!(
                    "wasm backend: unknown helper index {}",
                    user_name.index
                ))
            })?;
        self.helper_slots.get(sym_name).copied().ok_or_else(|| {
            InternalError(format!(
                "wasm backend: missing table slot for helper symbol '{sym_name}'"
            ))
        })
    }

    /// Emits exact high-half multiplication (`smulhi` / `umulhi`) for `I8`, `I16`, `I32`, and `I64`
    /// (generated by Cranelift's egraph strength reduction of constant integer division/remainder).
    fn emit_mulhi(&mut self, signed: bool, ty: Type, a: Value, b: Value) -> Result<()> {
        if ty == types::I8 {
            self.push_int_operand(a, signed)?;
            self.push_int_operand(b, signed)?;
            self.emit(WasmIns::I32Mul);
            self.emit(WasmIns::I32Const(8));
            self.emit(WasmIns::I32ShrU);
            if signed {
                self.mask_subword_result(types::I8);
            }
            return Ok(());
        }
        if ty == types::I16 {
            self.push_int_operand(a, signed)?;
            self.push_int_operand(b, signed)?;
            self.emit(WasmIns::I32Mul);
            self.emit(WasmIns::I32Const(16));
            self.emit(WasmIns::I32ShrU);
            return Ok(());
        }
        if ty == types::I32 {
            self.push_value(a)?;
            self.emit(if signed {
                WasmIns::I64ExtendI32S
            } else {
                WasmIns::I64ExtendI32U
            });
            self.push_value(b)?;
            self.emit(if signed {
                WasmIns::I64ExtendI32S
            } else {
                WasmIns::I64ExtendI32U
            });
            self.emit(WasmIns::I64Mul);
            self.emit(WasmIns::I64Const(32));
            self.emit(WasmIns::I64ShrU);
            self.emit(WasmIns::I32WrapI64);
            return Ok(());
        }
        if ty == types::I64 {
            // Evaluate both operands before touching scratch locals to avoid aliasing with inlined
            // sub-expressions.
            self.push_value(a)?;
            self.push_value(b)?;
            let sa = self.alloc.scratch(ValType::I64, 0);
            let sb = self.alloc.scratch(ValType::I64, 1);
            let su0 = self.alloc.scratch(ValType::I64, 2);
            let su1 = self.alloc.scratch(ValType::I64, 3);
            let sv0 = self.alloc.scratch(ValType::I64, 4);
            let sv1 = self.alloc.scratch(ValType::I64, 5);
            let st = self.alloc.scratch(ValType::I64, 6);
            self.emit(WasmIns::LocalSet(sb));
            self.emit(WasmIns::LocalSet(sa));

            // u0 = sa & 0xFFFF_FFFF; u1 = sa >>> 32
            self.emit(WasmIns::LocalGet(sa));
            self.emit(WasmIns::I64Const(0xFFFF_FFFF));
            self.emit(WasmIns::I64And);
            self.emit(WasmIns::LocalSet(su0));
            self.emit(WasmIns::LocalGet(sa));
            self.emit(WasmIns::I64Const(32));
            self.emit(WasmIns::I64ShrU);
            self.emit(WasmIns::LocalSet(su1));

            // v0 = sb & 0xFFFF_FFFF; v1 = sb >>> 32
            self.emit(WasmIns::LocalGet(sb));
            self.emit(WasmIns::I64Const(0xFFFF_FFFF));
            self.emit(WasmIns::I64And);
            self.emit(WasmIns::LocalSet(sv0));
            self.emit(WasmIns::LocalGet(sb));
            self.emit(WasmIns::I64Const(32));
            self.emit(WasmIns::I64ShrU);
            self.emit(WasmIns::LocalSet(sv1));

            // t = u1 * v0 + ((u0 * v0) >>> 32)
            self.emit(WasmIns::LocalGet(su1));
            self.emit(WasmIns::LocalGet(sv0));
            self.emit(WasmIns::I64Mul);
            self.emit(WasmIns::LocalGet(su0));
            self.emit(WasmIns::LocalGet(sv0));
            self.emit(WasmIns::I64Mul);
            self.emit(WasmIns::I64Const(32));
            self.emit(WasmIns::I64ShrU);
            self.emit(WasmIns::I64Add);
            self.emit(WasmIns::LocalSet(st));

            // umulhi = (u1 * v1) + (t >>> 32) + ((u0 * v1 + (t & 0xFFFF_FFFF)) >>> 32)
            self.emit(WasmIns::LocalGet(su1));
            self.emit(WasmIns::LocalGet(sv1));
            self.emit(WasmIns::I64Mul);
            self.emit(WasmIns::LocalGet(st));
            self.emit(WasmIns::I64Const(32));
            self.emit(WasmIns::I64ShrU);
            self.emit(WasmIns::I64Add);
            self.emit(WasmIns::LocalGet(su0));
            self.emit(WasmIns::LocalGet(sv1));
            self.emit(WasmIns::I64Mul);
            self.emit(WasmIns::LocalGet(st));
            self.emit(WasmIns::I64Const(0xFFFF_FFFF));
            self.emit(WasmIns::I64And);
            self.emit(WasmIns::I64Add);
            self.emit(WasmIns::I64Const(32));
            self.emit(WasmIns::I64ShrU);
            self.emit(WasmIns::I64Add);

            if signed {
                // smulhi(a, b) = umulhi(a, b) - ((a >>s 63) & b) - ((b >>s 63) & a)
                self.emit(WasmIns::LocalGet(sa));
                self.emit(WasmIns::I64Const(63));
                self.emit(WasmIns::I64ShrS);
                self.emit(WasmIns::LocalGet(sb));
                self.emit(WasmIns::I64And);
                self.emit(WasmIns::I64Sub);
                self.emit(WasmIns::LocalGet(sb));
                self.emit(WasmIns::I64Const(63));
                self.emit(WasmIns::I64ShrS);
                self.emit(WasmIns::LocalGet(sa));
                self.emit(WasmIns::I64And);
                self.emit(WasmIns::I64Sub);
            }
            return Ok(());
        }
        Err(InternalError(format!(
            "wasm backend: unsupported mulhi type {ty}"
        )))
    }

    fn emit_load(&mut self, opcode: Opcode, ty: Type, mut mem: MemArg) -> Result<()> {
        let nat_align = |bytes: u64, log2_max: u32| -> u32 {
            if mem.offset.is_multiple_of(bytes) {
                log2_max
            } else {
                0
            }
        };
        match opcode {
            Opcode::Load | Opcode::AtomicLoad => {
                if ty == types::I8 {
                    self.emit(WasmIns::I32Load8U(mem));
                } else if ty == types::I16 {
                    mem.align = nat_align(2, 1);
                    self.emit(WasmIns::I32Load16U(mem));
                } else if ty == types::I32 {
                    mem.align = nat_align(4, 2);
                    self.emit(WasmIns::I32Load(mem));
                } else if ty == types::I64 {
                    mem.align = nat_align(8, 3);
                    self.emit(WasmIns::I64Load(mem));
                } else if ty == types::F32 {
                    mem.align = nat_align(4, 2);
                    self.emit(WasmIns::F32Load(mem));
                } else if ty == types::F64 {
                    mem.align = nat_align(8, 3);
                    self.emit(WasmIns::F64Load(mem));
                } else if ty.is_vector() && ty.bits() == 128 {
                    mem.align = nat_align(16, 4);
                    self.emit(WasmIns::V128Load(mem));
                } else {
                    return Err(InternalError(format!(
                        "wasm backend: unsupported load type {ty}"
                    )));
                }
            }
            Opcode::Uload8 => {
                if ty == types::I64 {
                    self.emit(WasmIns::I64Load8U(mem));
                } else {
                    self.emit(WasmIns::I32Load8U(mem));
                }
            }
            Opcode::Sload8 => {
                if ty == types::I64 {
                    self.emit(WasmIns::I64Load8S(mem));
                } else {
                    self.emit(WasmIns::I32Load8S(mem));
                }
            }
            Opcode::Uload16 => {
                mem.align = nat_align(2, 1);
                if ty == types::I64 {
                    self.emit(WasmIns::I64Load16U(mem));
                } else {
                    self.emit(WasmIns::I32Load16U(mem));
                }
            }
            Opcode::Sload16 => {
                mem.align = nat_align(2, 1);
                if ty == types::I64 {
                    self.emit(WasmIns::I64Load16S(mem));
                } else {
                    self.emit(WasmIns::I32Load16S(mem));
                }
            }
            Opcode::Uload32 => {
                mem.align = nat_align(4, 2);
                self.emit(WasmIns::I64Load32U(mem));
            }
            Opcode::Sload32 => {
                mem.align = nat_align(4, 2);
                self.emit(WasmIns::I64Load32S(mem));
            }
            other => {
                return Err(InternalError(format!(
                    "wasm backend: unsupported load opcode {other}"
                )));
            }
        }
        Ok(())
    }

    fn emit_store(&mut self, opcode: Opcode, val_ty: Type, mut mem: MemArg) -> Result<()> {
        let nat_align = |bytes: u64, log2_max: u32| -> u32 {
            if mem.offset.is_multiple_of(bytes) {
                log2_max
            } else {
                0
            }
        };
        match opcode {
            Opcode::Store | Opcode::AtomicStore => {
                if val_ty == types::I8 {
                    self.emit(WasmIns::I32Store8(mem));
                } else if val_ty == types::I16 {
                    mem.align = nat_align(2, 1);
                    self.emit(WasmIns::I32Store16(mem));
                } else if val_ty == types::I32 {
                    mem.align = nat_align(4, 2);
                    self.emit(WasmIns::I32Store(mem));
                } else if val_ty == types::I64 {
                    mem.align = nat_align(8, 3);
                    self.emit(WasmIns::I64Store(mem));
                } else if val_ty == types::F32 {
                    mem.align = nat_align(4, 2);
                    self.emit(WasmIns::F32Store(mem));
                } else if val_ty == types::F64 {
                    mem.align = nat_align(8, 3);
                    self.emit(WasmIns::F64Store(mem));
                } else if val_ty.is_vector() && val_ty.bits() == 128 {
                    mem.align = nat_align(16, 4);
                    self.emit(WasmIns::V128Store(mem));
                } else {
                    return Err(InternalError(format!(
                        "wasm backend: unsupported store type {val_ty}"
                    )));
                }
            }
            Opcode::Istore8 => {
                if val_ty == types::I64 {
                    self.emit(WasmIns::I64Store8(mem));
                } else {
                    self.emit(WasmIns::I32Store8(mem));
                }
            }
            Opcode::Istore16 => {
                mem.align = nat_align(2, 1);
                if val_ty == types::I64 {
                    self.emit(WasmIns::I64Store16(mem));
                } else {
                    self.emit(WasmIns::I32Store16(mem));
                }
            }
            Opcode::Istore32 => {
                mem.align = nat_align(4, 2);
                if val_ty == types::I64 {
                    self.emit(WasmIns::I64Store32(mem));
                } else {
                    self.emit(WasmIns::I32Store(mem));
                }
            }
            other => {
                return Err(InternalError(format!(
                    "wasm backend: unsupported store opcode {other}"
                )));
            }
        }
        Ok(())
    }

    fn emit_shift_or_rotate(
        &mut self,
        opcode: Opcode,
        ty: Type,
        val: Value,
        amt: Value,
    ) -> Result<()> {
        if ty.is_vector() {
            self.push_value(val)?;
            self.push_value(amt)?;
            if self.val_type(amt) == types::I64 {
                self.emit(WasmIns::I32WrapI64);
            }
            return self.emit_vec_binary(opcode, ty);
        }
        let amt_ty = self.val_type(amt);
        if ty == types::I64 {
            self.push_value(val)?;
            self.push_value(amt)?;
            if amt_ty != types::I64 {
                self.emit(WasmIns::I64ExtendI32U);
            }
            self.emit(match opcode {
                Opcode::Ishl => WasmIns::I64Shl,
                Opcode::Ushr => WasmIns::I64ShrU,
                Opcode::Sshr => WasmIns::I64ShrS,
                Opcode::Rotl => WasmIns::I64Rotl,
                Opcode::Rotr => WasmIns::I64Rotr,
                other => {
                    return Err(InternalError(format!(
                        "wasm backend: unsupported 64-bit shift/rotate opcode {other}"
                    )));
                }
            });
        } else {
            let signed = opcode == Opcode::Sshr;
            self.push_int_operand(val, signed)?;
            self.push_value(amt)?;
            if amt_ty == types::I64 {
                self.emit(WasmIns::I32WrapI64);
            }
            self.emit(match opcode {
                Opcode::Ishl => WasmIns::I32Shl,
                Opcode::Ushr => WasmIns::I32ShrU,
                Opcode::Sshr => WasmIns::I32ShrS,
                Opcode::Rotl => WasmIns::I32Rotl,
                Opcode::Rotr => WasmIns::I32Rotr,
                other => {
                    return Err(InternalError(format!(
                        "wasm backend: unsupported 32-bit shift/rotate opcode {other}"
                    )));
                }
            });
            self.mask_subword_result(ty);
        }
        Ok(())
    }

    fn emit_int_minmax(&mut self, opcode: Opcode, ty: Type, a: Value, b: Value) -> Result<()> {
        let is_signed = matches!(opcode, Opcode::Smin | Opcode::Smax);
        let wasm_ty = clif_type_to_wasm(ty);
        let sa = self.alloc.scratch(wasm_ty, 0);
        let sb = self.alloc.scratch(wasm_ty, 1);
        self.push_int_operand(a, is_signed)?;
        self.emit(WasmIns::LocalTee(sa));
        self.push_int_operand(b, is_signed)?;
        self.emit(WasmIns::LocalTee(sb));
        self.emit(WasmIns::LocalGet(sa));
        self.emit(WasmIns::LocalGet(sb));
        if ty == types::I64 {
            self.emit(match opcode {
                Opcode::Smin => WasmIns::I64LtS,
                Opcode::Smax => WasmIns::I64GtS,
                Opcode::Umin => WasmIns::I64LtU,
                Opcode::Umax => WasmIns::I64GtU,
                other => {
                    return Err(InternalError(format!(
                        "wasm backend: unsupported 64-bit minmax opcode {other}"
                    )));
                }
            });
        } else {
            self.emit(match opcode {
                Opcode::Smin => WasmIns::I32LtS,
                Opcode::Smax => WasmIns::I32GtS,
                Opcode::Umin => WasmIns::I32LtU,
                Opcode::Umax => WasmIns::I32GtU,
                other => {
                    return Err(InternalError(format!(
                        "wasm backend: unsupported 32-bit minmax opcode {other}"
                    )));
                }
            });
        }
        self.emit(WasmIns::Select);
        self.mask_subword_result(ty);
        Ok(())
    }

    fn emit_bswap(&mut self, arg: Value, ty: Type) -> Result<()> {
        if ty == types::I16 {
            let s = self.alloc.scratch(ValType::I32, 0);
            self.push_value(arg)?;
            self.emit(WasmIns::LocalTee(s));
            self.emit(WasmIns::I32Const(8));
            self.emit(WasmIns::I32ShrU);
            self.emit(WasmIns::LocalGet(s));
            self.emit(WasmIns::I32Const(8));
            self.emit(WasmIns::I32Shl);
            self.emit(WasmIns::I32Or);
            self.mask_subword_result(types::I16);
        } else if ty == types::I32 {
            let s = self.alloc.scratch(ValType::I32, 0);
            self.push_value(arg)?;
            self.emit(WasmIns::LocalTee(s));
            self.emit(WasmIns::I32Const(24));
            self.emit(WasmIns::I32ShrU);
            self.emit(WasmIns::LocalGet(s));
            self.emit(WasmIns::I32Const(8));
            self.emit(WasmIns::I32ShrU);
            self.emit(WasmIns::I32Const(0xFF00));
            self.emit(WasmIns::I32And);
            self.emit(WasmIns::I32Or);
            self.emit(WasmIns::LocalGet(s));
            self.emit(WasmIns::I32Const(8));
            self.emit(WasmIns::I32Shl);
            self.emit(WasmIns::I32Const(0x00FF_0000));
            self.emit(WasmIns::I32And);
            self.emit(WasmIns::I32Or);
            self.emit(WasmIns::LocalGet(s));
            self.emit(WasmIns::I32Const(24));
            self.emit(WasmIns::I32Shl);
            self.emit(WasmIns::I32Or);
        } else if ty == types::I64 {
            let s = self.alloc.scratch(ValType::I64, 0);
            self.push_value(arg)?;
            self.emit(WasmIns::LocalSet(s));
            for i in 0..8i64 {
                self.emit(WasmIns::LocalGet(s));
                let shift = (7 - 2 * i) * 8;
                if shift > 0 {
                    self.emit(WasmIns::I64Const(shift));
                    self.emit(WasmIns::I64Shl);
                } else if shift < 0 {
                    self.emit(WasmIns::I64Const(-shift));
                    self.emit(WasmIns::I64ShrU);
                }
                let mask = 0xFFi64 << ((7 - i) * 8);
                self.emit(WasmIns::I64Const(mask));
                self.emit(WasmIns::I64And);
                if i > 0 {
                    self.emit(WasmIns::I64Or);
                }
            }
        } else {
            self.push_value(arg)?;
        }
        Ok(())
    }

    fn emit_scalar_fcmp(&mut self, cond: FloatCC, ty: Type, a: Value, b: Value) -> Result<()> {
        let is_f64 = ty == types::F64;
        let eq = if is_f64 {
            WasmIns::F64Eq
        } else {
            WasmIns::F32Eq
        };
        let ne = if is_f64 {
            WasmIns::F64Ne
        } else {
            WasmIns::F32Ne
        };
        let lt = if is_f64 {
            WasmIns::F64Lt
        } else {
            WasmIns::F32Lt
        };
        let le = if is_f64 {
            WasmIns::F64Le
        } else {
            WasmIns::F32Le
        };
        let gt = if is_f64 {
            WasmIns::F64Gt
        } else {
            WasmIns::F32Gt
        };
        let ge = if is_f64 {
            WasmIns::F64Ge
        } else {
            WasmIns::F32Ge
        };

        match cond {
            FloatCC::Equal => {
                self.push_value(a)?;
                self.push_value(b)?;
                self.emit(eq);
            }
            FloatCC::NotEqual => {
                self.push_value(a)?;
                self.push_value(b)?;
                self.emit(ne);
            }
            FloatCC::LessThan => {
                self.push_value(a)?;
                self.push_value(b)?;
                self.emit(lt);
            }
            FloatCC::LessThanOrEqual => {
                self.push_value(a)?;
                self.push_value(b)?;
                self.emit(le);
            }
            FloatCC::GreaterThan => {
                self.push_value(a)?;
                self.push_value(b)?;
                self.emit(gt);
            }
            FloatCC::GreaterThanOrEqual => {
                self.push_value(a)?;
                self.push_value(b)?;
                self.emit(ge);
            }
            FloatCC::UnorderedOrLessThan => {
                self.push_value(a)?;
                self.push_value(b)?;
                self.emit(ge);
                self.emit(WasmIns::I32Eqz);
            }
            FloatCC::UnorderedOrLessThanOrEqual => {
                self.push_value(a)?;
                self.push_value(b)?;
                self.emit(gt);
                self.emit(WasmIns::I32Eqz);
            }
            FloatCC::UnorderedOrGreaterThan => {
                self.push_value(a)?;
                self.push_value(b)?;
                self.emit(le);
                self.emit(WasmIns::I32Eqz);
            }
            FloatCC::UnorderedOrGreaterThanOrEqual => {
                self.push_value(a)?;
                self.push_value(b)?;
                self.emit(lt);
                self.emit(WasmIns::I32Eqz);
            }
            FloatCC::Ordered | FloatCC::Unordered => {
                let wty = if is_f64 { ValType::F64 } else { ValType::F32 };
                let sa = self.alloc.scratch(wty, 0);
                let sb = self.alloc.scratch(wty, 1);
                self.push_value(a)?;
                self.emit(WasmIns::LocalTee(sa));
                self.emit(WasmIns::LocalGet(sa));
                self.emit(if cond == FloatCC::Ordered {
                    eq.clone()
                } else {
                    ne.clone()
                });
                self.push_value(b)?;
                self.emit(WasmIns::LocalTee(sb));
                self.emit(WasmIns::LocalGet(sb));
                self.emit(if cond == FloatCC::Ordered { eq } else { ne });
                self.emit(if cond == FloatCC::Ordered {
                    WasmIns::I32And
                } else {
                    WasmIns::I32Or
                });
            }
            FloatCC::OrderedNotEqual | FloatCC::UnorderedOrEqual => {
                let wty = if is_f64 { ValType::F64 } else { ValType::F32 };
                let sa = self.alloc.scratch(wty, 0);
                let sb = self.alloc.scratch(wty, 1);
                self.push_value(a)?;
                self.emit(WasmIns::LocalTee(sa));
                self.push_value(b)?;
                self.emit(WasmIns::LocalTee(sb));
                self.emit(lt);
                self.emit(WasmIns::LocalGet(sa));
                self.emit(WasmIns::LocalGet(sb));
                self.emit(gt);
                self.emit(WasmIns::I32Or);
                if cond == FloatCC::UnorderedOrEqual {
                    self.emit(WasmIns::I32Eqz);
                }
            }
        }
        Ok(())
    }

    fn emit_single_threaded_atomic_rmw(
        &mut self,
        op: AtomicRmwOp,
        ty: Type,
        addr: Value,
        operand: Value,
    ) -> Result<()> {
        let addr_local = self.alloc.scratch(ValType::I32, 0);
        let val_wty = clif_type_to_wasm(ty);
        let old_local = self.alloc.scratch(val_wty, 1);
        let op_local = self.alloc.scratch(val_wty, 2);

        self.push_value(addr)?;
        self.emit(WasmIns::LocalSet(addr_local));
        self.push_value(operand)?;
        self.emit(WasmIns::LocalSet(op_local));

        let mem = mem_arg(0, 0);
        // old = load(addr)
        self.emit(WasmIns::LocalGet(addr_local));
        self.emit_load(Opcode::Load, ty, mem)?;
        self.emit(WasmIns::LocalSet(old_local));

        // store(addr, apply(op, old, operand))
        self.emit(WasmIns::LocalGet(addr_local));
        match op {
            AtomicRmwOp::Xchg => self.emit(WasmIns::LocalGet(op_local)),
            AtomicRmwOp::Add => {
                self.emit(WasmIns::LocalGet(old_local));
                self.emit(WasmIns::LocalGet(op_local));
                self.emit(if ty == types::I64 {
                    WasmIns::I64Add
                } else {
                    WasmIns::I32Add
                });
            }
            AtomicRmwOp::Sub => {
                self.emit(WasmIns::LocalGet(old_local));
                self.emit(WasmIns::LocalGet(op_local));
                self.emit(if ty == types::I64 {
                    WasmIns::I64Sub
                } else {
                    WasmIns::I32Sub
                });
            }
            AtomicRmwOp::And => {
                self.emit(WasmIns::LocalGet(old_local));
                self.emit(WasmIns::LocalGet(op_local));
                self.emit(if ty == types::I64 {
                    WasmIns::I64And
                } else {
                    WasmIns::I32And
                });
            }
            AtomicRmwOp::Nand => {
                self.emit(WasmIns::LocalGet(old_local));
                self.emit(WasmIns::LocalGet(op_local));
                if ty == types::I64 {
                    self.emit(WasmIns::I64And);
                    self.emit(WasmIns::I64Const(-1));
                    self.emit(WasmIns::I64Xor);
                } else {
                    self.emit(WasmIns::I32And);
                    self.emit(WasmIns::I32Const(-1));
                    self.emit(WasmIns::I32Xor);
                }
            }
            AtomicRmwOp::Or => {
                self.emit(WasmIns::LocalGet(old_local));
                self.emit(WasmIns::LocalGet(op_local));
                self.emit(if ty == types::I64 {
                    WasmIns::I64Or
                } else {
                    WasmIns::I32Or
                });
            }
            AtomicRmwOp::Xor => {
                self.emit(WasmIns::LocalGet(old_local));
                self.emit(WasmIns::LocalGet(op_local));
                self.emit(if ty == types::I64 {
                    WasmIns::I64Xor
                } else {
                    WasmIns::I32Xor
                });
            }
            AtomicRmwOp::Smin | AtomicRmwOp::Smax | AtomicRmwOp::Umin | AtomicRmwOp::Umax => {
                self.emit(WasmIns::LocalGet(old_local));
                self.emit(WasmIns::LocalGet(op_local));
                self.emit(WasmIns::LocalGet(old_local));
                if matches!(op, AtomicRmwOp::Smin | AtomicRmwOp::Smax) {
                    if ty == types::I8 {
                        self.emit(WasmIns::I32Extend8S);
                    } else if ty == types::I16 {
                        self.emit(WasmIns::I32Extend16S);
                    }
                }
                self.emit(WasmIns::LocalGet(op_local));
                if matches!(op, AtomicRmwOp::Smin | AtomicRmwOp::Smax) {
                    if ty == types::I8 {
                        self.emit(WasmIns::I32Extend8S);
                    } else if ty == types::I16 {
                        self.emit(WasmIns::I32Extend16S);
                    }
                }
                self.emit(match (ty == types::I64, op) {
                    (true, AtomicRmwOp::Smin) => WasmIns::I64LtS,
                    (true, AtomicRmwOp::Smax) => WasmIns::I64GtS,
                    (true, AtomicRmwOp::Umin) => WasmIns::I64LtU,
                    (true, AtomicRmwOp::Umax) => WasmIns::I64GtU,
                    (false, AtomicRmwOp::Smin) => WasmIns::I32LtS,
                    (false, AtomicRmwOp::Smax) => WasmIns::I32GtS,
                    (false, AtomicRmwOp::Umin) => WasmIns::I32LtU,
                    (false, AtomicRmwOp::Umax) => WasmIns::I32GtU,
                    (_, other) => {
                        return Err(InternalError(format!(
                            "wasm backend: unsupported atomic rmw minmax op {other:?}"
                        )));
                    }
                });
                self.emit(WasmIns::Select);
            }
        }
        self.emit_store(Opcode::Store, ty, mem)?;

        // Return `old` on stack.
        self.emit(WasmIns::LocalGet(old_local));
        Ok(())
    }

    fn emit_single_threaded_atomic_cas(
        &mut self,
        ty: Type,
        addr: Value,
        expected: Value,
        replacement: Value,
    ) -> Result<()> {
        let addr_local = self.alloc.scratch(ValType::I32, 0);
        let val_wty = clif_type_to_wasm(ty);
        let actual_local = self.alloc.scratch(val_wty, 1);
        let exp_local = self.alloc.scratch(val_wty, 2);
        let rep_local = self.alloc.scratch(val_wty, 3);

        self.push_value(addr)?;
        self.emit(WasmIns::LocalSet(addr_local));
        self.push_value(expected)?;
        self.emit(WasmIns::LocalSet(exp_local));
        self.push_value(replacement)?;
        self.emit(WasmIns::LocalSet(rep_local));

        let mem = mem_arg(0, 0);
        self.emit(WasmIns::LocalGet(addr_local));
        self.emit_load(Opcode::Load, ty, mem)?;
        self.emit(WasmIns::LocalTee(actual_local));
        self.emit(WasmIns::LocalGet(exp_local));
        self.emit(if ty == types::I64 {
            WasmIns::I64Eq
        } else {
            WasmIns::I32Eq
        });
        self.emit(WasmIns::If(BlockType::Empty));
        self.emit(WasmIns::LocalGet(addr_local));
        self.emit(WasmIns::LocalGet(rep_local));
        self.emit_store(Opcode::Store, ty, mem)?;
        self.emit(WasmIns::End);
        self.emit(WasmIns::LocalGet(actual_local));
        Ok(())
    }

    fn emit_vec_unary(&mut self, opcode: Opcode, ty: Type) -> Result<()> {
        let ins = match (opcode, ty) {
            (Opcode::Ineg, types::I8X16) => WasmIns::I8x16Neg,
            (Opcode::Ineg, types::I16X8) => WasmIns::I16x8Neg,
            (Opcode::Ineg, types::I32X4) => WasmIns::I32x4Neg,
            (Opcode::Ineg, types::I64X2) => WasmIns::I64x2Neg,
            (Opcode::Iabs, types::I8X16) => WasmIns::I8x16Abs,
            (Opcode::Iabs, types::I16X8) => WasmIns::I16x8Abs,
            (Opcode::Iabs, types::I32X4) => WasmIns::I32x4Abs,
            (Opcode::Iabs, types::I64X2) => WasmIns::I64x2Abs,
            (Opcode::Fneg, types::F32X4) => WasmIns::F32x4Neg,
            (Opcode::Fneg, types::F64X2) => WasmIns::F64x2Neg,
            (Opcode::Fabs, types::F32X4) => WasmIns::F32x4Abs,
            (Opcode::Fabs, types::F64X2) => WasmIns::F64x2Abs,
            (Opcode::Sqrt, types::F32X4) => WasmIns::F32x4Sqrt,
            (Opcode::Sqrt, types::F64X2) => WasmIns::F64x2Sqrt,
            (Opcode::Ceil, types::F32X4) => WasmIns::F32x4Ceil,
            (Opcode::Ceil, types::F64X2) => WasmIns::F64x2Ceil,
            (Opcode::Floor, types::F32X4) => WasmIns::F32x4Floor,
            (Opcode::Floor, types::F64X2) => WasmIns::F64x2Floor,
            (Opcode::Trunc, types::F32X4) => WasmIns::F32x4Trunc,
            (Opcode::Trunc, types::F64X2) => WasmIns::F64x2Trunc,
            (Opcode::Nearest, types::F32X4) => WasmIns::F32x4Nearest,
            (Opcode::Nearest, types::F64X2) => WasmIns::F64x2Nearest,
            _ => {
                return Err(InternalError(format!(
                    "wasm backend: unsupported SIMD unary {opcode} on {ty}"
                )));
            }
        };
        self.emit(ins);
        Ok(())
    }

    fn emit_vec_binary(&mut self, opcode: Opcode, ty: Type) -> Result<()> {
        let ins = match (opcode, ty) {
            (Opcode::Iadd, types::I8X16) => WasmIns::I8x16Add,
            (Opcode::Iadd, types::I16X8) => WasmIns::I16x8Add,
            (Opcode::Iadd, types::I32X4) => WasmIns::I32x4Add,
            (Opcode::Iadd, types::I64X2) => WasmIns::I64x2Add,
            (Opcode::Isub, types::I8X16) => WasmIns::I8x16Sub,
            (Opcode::Isub, types::I16X8) => WasmIns::I16x8Sub,
            (Opcode::Isub, types::I32X4) => WasmIns::I32x4Sub,
            (Opcode::Isub, types::I64X2) => WasmIns::I64x2Sub,
            (Opcode::Imul, types::I16X8) => WasmIns::I16x8Mul,
            (Opcode::Imul, types::I32X4) => WasmIns::I32x4Mul,
            (Opcode::Imul, types::I64X2) => WasmIns::I64x2Mul,
            (Opcode::Smin, types::I8X16) => WasmIns::I8x16MinS,
            (Opcode::Smin, types::I16X8) => WasmIns::I16x8MinS,
            (Opcode::Smin, types::I32X4) => WasmIns::I32x4MinS,
            (Opcode::Smax, types::I8X16) => WasmIns::I8x16MaxS,
            (Opcode::Smax, types::I16X8) => WasmIns::I16x8MaxS,
            (Opcode::Smax, types::I32X4) => WasmIns::I32x4MaxS,
            (Opcode::Umin, types::I8X16) => WasmIns::I8x16MinU,
            (Opcode::Umin, types::I16X8) => WasmIns::I16x8MinU,
            (Opcode::Umin, types::I32X4) => WasmIns::I32x4MinU,
            (Opcode::Umax, types::I8X16) => WasmIns::I8x16MaxU,
            (Opcode::Umax, types::I16X8) => WasmIns::I16x8MaxU,
            (Opcode::Umax, types::I32X4) => WasmIns::I32x4MaxU,
            (Opcode::SaddSat, types::I8X16) => WasmIns::I8x16AddSatS,
            (Opcode::SaddSat, types::I16X8) => WasmIns::I16x8AddSatS,
            (Opcode::UaddSat, types::I8X16) => WasmIns::I8x16AddSatU,
            (Opcode::UaddSat, types::I16X8) => WasmIns::I16x8AddSatU,
            (Opcode::SsubSat, types::I8X16) => WasmIns::I8x16SubSatS,
            (Opcode::SsubSat, types::I16X8) => WasmIns::I16x8SubSatS,
            (Opcode::UsubSat, types::I8X16) => WasmIns::I8x16SubSatU,
            (Opcode::UsubSat, types::I16X8) => WasmIns::I16x8SubSatU,
            (Opcode::Ishl, types::I8X16) => WasmIns::I8x16Shl,
            (Opcode::Ishl, types::I16X8) => WasmIns::I16x8Shl,
            (Opcode::Ishl, types::I32X4) => WasmIns::I32x4Shl,
            (Opcode::Ishl, types::I64X2) => WasmIns::I64x2Shl,
            (Opcode::Sshr, types::I8X16) => WasmIns::I8x16ShrS,
            (Opcode::Sshr, types::I16X8) => WasmIns::I16x8ShrS,
            (Opcode::Sshr, types::I32X4) => WasmIns::I32x4ShrS,
            (Opcode::Sshr, types::I64X2) => WasmIns::I64x2ShrS,
            (Opcode::Ushr, types::I8X16) => WasmIns::I8x16ShrU,
            (Opcode::Ushr, types::I16X8) => WasmIns::I16x8ShrU,
            (Opcode::Ushr, types::I32X4) => WasmIns::I32x4ShrU,
            (Opcode::Ushr, types::I64X2) => WasmIns::I64x2ShrU,
            (Opcode::Fadd, types::F32X4) => WasmIns::F32x4Add,
            (Opcode::Fadd, types::F64X2) => WasmIns::F64x2Add,
            (Opcode::Fsub, types::F32X4) => WasmIns::F32x4Sub,
            (Opcode::Fsub, types::F64X2) => WasmIns::F64x2Sub,
            (Opcode::Fmul, types::F32X4) => WasmIns::F32x4Mul,
            (Opcode::Fmul, types::F64X2) => WasmIns::F64x2Mul,
            (Opcode::Fdiv, types::F32X4) => WasmIns::F32x4Div,
            (Opcode::Fdiv, types::F64X2) => WasmIns::F64x2Div,
            (Opcode::Fmin, types::F32X4) => WasmIns::F32x4Min,
            (Opcode::Fmin, types::F64X2) => WasmIns::F64x2Min,
            (Opcode::Fmax, types::F32X4) => WasmIns::F32x4Max,
            (Opcode::Fmax, types::F64X2) => WasmIns::F64x2Max,
            _ => {
                return Err(InternalError(format!(
                    "wasm backend: unsupported SIMD binary {opcode} on {ty}"
                )));
            }
        };
        self.emit(ins);
        Ok(())
    }

    fn emit_vec_icmp(&mut self, cond: IntCC, ty: Type) -> Result<()> {
        let ins = match (ty, cond) {
            (types::I8X16, IntCC::Equal) => WasmIns::I8x16Eq,
            (types::I8X16, IntCC::NotEqual) => WasmIns::I8x16Ne,
            (types::I8X16, IntCC::SignedLessThan) => WasmIns::I8x16LtS,
            (types::I8X16, IntCC::UnsignedLessThan) => WasmIns::I8x16LtU,
            (types::I8X16, IntCC::SignedGreaterThan) => WasmIns::I8x16GtS,
            (types::I8X16, IntCC::UnsignedGreaterThan) => WasmIns::I8x16GtU,
            (types::I8X16, IntCC::SignedLessThanOrEqual) => WasmIns::I8x16LeS,
            (types::I8X16, IntCC::UnsignedLessThanOrEqual) => WasmIns::I8x16LeU,
            (types::I8X16, IntCC::SignedGreaterThanOrEqual) => WasmIns::I8x16GeS,
            (types::I8X16, IntCC::UnsignedGreaterThanOrEqual) => WasmIns::I8x16GeU,
            (types::I16X8, IntCC::Equal) => WasmIns::I16x8Eq,
            (types::I16X8, IntCC::NotEqual) => WasmIns::I16x8Ne,
            (types::I16X8, IntCC::SignedLessThan) => WasmIns::I16x8LtS,
            (types::I16X8, IntCC::UnsignedLessThan) => WasmIns::I16x8LtU,
            (types::I16X8, IntCC::SignedGreaterThan) => WasmIns::I16x8GtS,
            (types::I16X8, IntCC::UnsignedGreaterThan) => WasmIns::I16x8GtU,
            (types::I16X8, IntCC::SignedLessThanOrEqual) => WasmIns::I16x8LeS,
            (types::I16X8, IntCC::UnsignedLessThanOrEqual) => WasmIns::I16x8LeU,
            (types::I16X8, IntCC::SignedGreaterThanOrEqual) => WasmIns::I16x8GeS,
            (types::I16X8, IntCC::UnsignedGreaterThanOrEqual) => WasmIns::I16x8GeU,
            (types::I32X4, IntCC::Equal) => WasmIns::I32x4Eq,
            (types::I32X4, IntCC::NotEqual) => WasmIns::I32x4Ne,
            (types::I32X4, IntCC::SignedLessThan) => WasmIns::I32x4LtS,
            (types::I32X4, IntCC::UnsignedLessThan) => WasmIns::I32x4LtU,
            (types::I32X4, IntCC::SignedGreaterThan) => WasmIns::I32x4GtS,
            (types::I32X4, IntCC::UnsignedGreaterThan) => WasmIns::I32x4GtU,
            (types::I32X4, IntCC::SignedLessThanOrEqual) => WasmIns::I32x4LeS,
            (types::I32X4, IntCC::UnsignedLessThanOrEqual) => WasmIns::I32x4LeU,
            (types::I32X4, IntCC::SignedGreaterThanOrEqual) => WasmIns::I32x4GeS,
            (types::I32X4, IntCC::UnsignedGreaterThanOrEqual) => WasmIns::I32x4GeU,
            (types::I64X2, IntCC::Equal) => WasmIns::I64x2Eq,
            (types::I64X2, IntCC::NotEqual) => WasmIns::I64x2Ne,
            (types::I64X2, IntCC::SignedLessThan) => WasmIns::I64x2LtS,
            (types::I64X2, IntCC::SignedGreaterThan) => WasmIns::I64x2GtS,
            (types::I64X2, IntCC::SignedLessThanOrEqual) => WasmIns::I64x2LeS,
            (types::I64X2, IntCC::SignedGreaterThanOrEqual) => WasmIns::I64x2GeS,
            _ => {
                return Err(InternalError(format!(
                    "wasm backend: unsupported SIMD icmp {cond:?} on {ty}"
                )));
            }
        };
        self.emit(ins);
        Ok(())
    }

    fn emit_vec_fcmp(&mut self, cond: FloatCC, ty: Type) -> Result<()> {
        let ins = match (ty, cond) {
            (types::F32X4, FloatCC::Equal) => WasmIns::F32x4Eq,
            (types::F32X4, FloatCC::NotEqual) => WasmIns::F32x4Ne,
            (types::F32X4, FloatCC::LessThan) => WasmIns::F32x4Lt,
            (types::F32X4, FloatCC::GreaterThan) => WasmIns::F32x4Gt,
            (types::F32X4, FloatCC::LessThanOrEqual) => WasmIns::F32x4Le,
            (types::F32X4, FloatCC::GreaterThanOrEqual) => WasmIns::F32x4Ge,
            (types::F64X2, FloatCC::Equal) => WasmIns::F64x2Eq,
            (types::F64X2, FloatCC::NotEqual) => WasmIns::F64x2Ne,
            (types::F64X2, FloatCC::LessThan) => WasmIns::F64x2Lt,
            (types::F64X2, FloatCC::GreaterThan) => WasmIns::F64x2Gt,
            (types::F64X2, FloatCC::LessThanOrEqual) => WasmIns::F64x2Le,
            (types::F64X2, FloatCC::GreaterThanOrEqual) => WasmIns::F64x2Ge,
            _ => {
                return Err(InternalError(format!(
                    "wasm backend: unsupported SIMD fcmp {cond:?} on {ty}"
                )));
            }
        };
        self.emit(ins);
        Ok(())
    }

    /// Emits all non-terminator instructions in `block`, then lowers `block`'s terminator.
    ///
    /// Supports tail-call peephole (`call` / `call_indirect` immediately followed by `return` of
    /// its exact result when `frame_size == 0` -> `return_call_indirect`).
    fn emit_block_body(&mut self, block: Block) -> Result<()> {
        self.frame_known_allocated_in_block = false;
        let insts: Vec<Inst> = self.func.layout.block_insts(block).collect();
        if insts.is_empty() {
            return Ok(());
        }
        let last_idx = insts.len() - 1;
        let last_inst = insts[last_idx];

        // Detect tail-call peephole: leaf function (`frame_size == 0`) or cold-only frame on a hot
        // path where `$fp` is provably unallocated, where the penultimate instruction is `Call` or
        // `CallIndirect` whose result(s) are directly returned by `Return`.
        let tail_call_safe = self.frame_size == 0
            || (self.cold_only_frame && !self.frame_may_be_allocated.contains(&block));
        let tail_call_pair = if tail_call_safe
            && insts.len() >= 2
            && let InstructionData::MultiAry {
                opcode: Opcode::Return,
                args,
            } = self.func.dfg.insts[last_inst]
        {
            let ret_vals: Vec<Value> = args
                .as_slice(&self.func.dfg.value_lists)
                .iter()
                .map(|&v| self.resolve(v))
                .collect();
            let prev_inst = insts[last_idx - 1];
            let prev_results: Vec<Value> = self
                .func
                .dfg
                .inst_results(prev_inst)
                .iter()
                .map(|&v| self.resolve(v))
                .collect();
            let is_call = matches!(
                self.func.dfg.insts[prev_inst],
                InstructionData::Call { .. } | InstructionData::CallIndirect { .. }
            );
            is_call && ret_vals == prev_results
        } else {
            false
        };

        let body_end = if tail_call_pair {
            last_idx - 1
        } else {
            last_idx
        };

        for &inst in &insts[..body_end] {
            let results: Vec<Value> = self
                .func
                .dfg
                .inst_results(inst)
                .iter()
                .map(|&v| self.resolve(v))
                .collect();
            // Skip instructions whose sole result is inlined at its use site.
            if results.len() == 1 && self.inline_values[results[0].index()] {
                continue;
            }
            // Skip pure dead instructions whose result is never used.
            let opcode = self.func.dfg.insts[inst].opcode();
            if results.len() == 1
                && self.alloc.get_local(results[0]).is_none()
                && is_pure_inlineable_opcode(opcode)
            {
                continue;
            }
            self.emit_inst_value(inst)?;
            // Pop results into their assigned Wasm locals (reverse order for multi-result ops) or drop.
            for &res in results.iter().rev() {
                if let Some(local) = self.alloc.get_local(res) {
                    self.emit(WasmIns::LocalSet(local));
                } else {
                    self.emit(WasmIns::Drop);
                }
            }
        }

        if tail_call_pair {
            return self.emit_tail_call(insts[last_idx - 1]);
        }

        self.emit_terminator(block, last_inst)
    }

    fn emit_tail_call(&mut self, call_inst: Inst) -> Result<()> {
        match self.func.dfg.insts[call_inst] {
            InstructionData::Call { func_ref, args, .. } => {
                let ext = &self.func.dfg.ext_funcs[func_ref];
                let sig = &self.func.dfg.signatures[ext.signature];
                let type_index = self.types.intern_clif(sig);
                let slot = self.resolve_helper_slot(&ext.name)?;
                let arg_vals: Vec<Value> = args.as_slice(&self.func.dfg.value_lists).to_vec();
                for v in arg_vals {
                    self.push_value(v)?;
                }
                self.emit(WasmIns::I32Const(slot as i32));
                self.emit(WasmIns::ReturnCallIndirect {
                    type_index,
                    table_index: 0,
                });
            }
            InstructionData::CallIndirect { sig_ref, args, .. } => {
                let sig = &self.func.dfg.signatures[sig_ref];
                let type_index = self.types.intern_clif(sig);
                let arg_vals: Vec<Value> = args.as_slice(&self.func.dfg.value_lists).to_vec();
                let callee = arg_vals[0];
                for &v in &arg_vals[1..] {
                    self.push_value(v)?;
                }
                self.push_value(callee)?;
                self.emit(WasmIns::ReturnCallIndirect {
                    type_index,
                    table_index: 0,
                });
            }
            other => {
                return Err(InternalError(format!(
                    "wasm backend: tail call target is not Call or CallIndirect: {other:?}"
                )));
            }
        }
        Ok(())
    }

    /// Emits a structured branch or inline subtree for an unconditional edge `src -> target(args)`.
    fn emit_branch_or_inline(&mut self, src: Block, target: Block, args: &[Value]) -> Result<()> {
        self.emit_edge_moves(target, args)?;
        if self.cfg.should_inline(src, target) {
            self.emit_node(target)
        } else if self.cfg.is_reducible {
            let depth = self.label_depth(src, target)?;
            self.emit(WasmIns::Br(depth));
            Ok(())
        } else {
            let dst_idx = *self
                .cfg
                .rpo_pos
                .get(&target)
                .ok_or_else(|| InternalError(format!("missing RPO index for {target}")))?;
            let pc_local = self
                .alloc
                .dispatch_local
                .ok_or_else(|| InternalError("missing dispatch local".to_owned()))?;
            self.emit(WasmIns::I32Const(dst_idx as i32));
            self.emit(WasmIns::LocalSet(pc_local));
            // In irreducible mode, `scopes[0]` is always the outer dispatch `loop`.
            let loop_depth = (self.scopes.len() - 1) as u32;
            self.emit(WasmIns::Br(loop_depth));
            Ok(())
        }
    }

    fn emit_terminator(&mut self, block: Block, term: Inst) -> Result<()> {
        match self.func.dfg.insts[term] {
            InstructionData::MultiAry {
                opcode: Opcode::Return,
                args,
            } => {
                let ret_vals: Vec<Value> = args.as_slice(&self.func.dfg.value_lists).to_vec();
                self.emit_frame_epilogue(Some(block));
                for v in ret_vals {
                    self.push_value(v)?;
                }
                self.emit(WasmIns::Return);
                Ok(())
            }
            InstructionData::CallIndirect {
                opcode: Opcode::ReturnCallIndirect,
                sig_ref,
                args,
            } => {
                let sig = &self.func.dfg.signatures[sig_ref];
                let type_index = self.types.intern_clif(sig);
                let arg_vals: Vec<Value> = args.as_slice(&self.func.dfg.value_lists).to_vec();
                let callee = arg_vals[0];
                // Materialize callee/args before restoring jit_stack_ptr only if needed (safe since
                // all call args are locals or pure expressions; stack_addr args wouldn't survive
                // a tail call anyway).
                self.emit_frame_epilogue(Some(block));
                for &v in &arg_vals[1..] {
                    self.push_value(v)?;
                }
                self.push_value(callee)?;
                self.emit(WasmIns::ReturnCallIndirect {
                    type_index,
                    table_index: 0,
                });
                Ok(())
            }
            InstructionData::Trap { .. } => {
                self.emit(WasmIns::Unreachable);
                Ok(())
            }
            InstructionData::Jump { destination, .. } => {
                let target = destination.block(&self.func.dfg.value_lists);
                let args = block_call_values(self.func, destination);
                self.emit_branch_or_inline(block, target, &args)
            }
            InstructionData::Brif { arg, blocks, .. } => {
                let t_blk = blocks[0].block(&self.func.dfg.value_lists);
                let e_blk = blocks[1].block(&self.func.dfg.value_lists);
                let t_args = block_call_values(self.func, blocks[0]);
                let e_args = block_call_values(self.func, blocks[1]);

                if t_blk == e_blk {
                    if t_args == e_args {
                        return self.emit_branch_or_inline(block, t_blk, &t_args);
                    }
                    self.push_cond_i32(arg)?;
                    self.emit(WasmIns::If(BlockType::Empty));
                    self.scopes.push(ScopeKind::Anonymous);
                    self.emit_edge_moves(t_blk, &t_args)?;
                    self.emit(WasmIns::Else);
                    self.emit_edge_moves(e_blk, &e_args)?;
                    self.emit(WasmIns::End);
                    self.scopes.pop();
                    if self.cfg.should_inline(block, t_blk) {
                        return self.emit_node(t_blk);
                    }
                    return self.emit_branch_or_inline(block, t_blk, &[]);
                }

                let t_inline = self.cfg.should_inline(block, t_blk);
                let e_inline = self.cfg.should_inline(block, e_blk);

                match (t_inline, e_inline) {
                    (true, true) => {
                        self.push_cond_i32(arg)?;
                        self.emit(WasmIns::If(BlockType::Empty));
                        self.scopes.push(ScopeKind::Anonymous);
                        self.emit_edge_moves(t_blk, &t_args)?;
                        self.emit_node(t_blk)?;
                        self.emit(WasmIns::Else);
                        self.emit_edge_moves(e_blk, &e_args)?;
                        self.emit_node(e_blk)?;
                        self.emit(WasmIns::End);
                        self.scopes.pop();
                        Ok(())
                    }
                    (true, false) => {
                        if e_args.is_empty() && self.cfg.is_reducible {
                            self.push_cond_i32(arg)?;
                            self.emit(WasmIns::I32Eqz);
                            let e_depth = self.label_depth(block, e_blk)?;
                            self.emit(WasmIns::BrIf(e_depth));
                        } else {
                            self.push_cond_i32(arg)?;
                            self.emit(WasmIns::I32Eqz);
                            self.emit(WasmIns::If(BlockType::Empty));
                            self.scopes.push(ScopeKind::Anonymous);
                            self.emit_branch_or_inline(block, e_blk, &e_args)?;
                            self.emit(WasmIns::End);
                            self.scopes.pop();
                        }
                        self.emit_edge_moves(t_blk, &t_args)?;
                        self.emit_node(t_blk)
                    }
                    (false, true) => {
                        if t_args.is_empty() && self.cfg.is_reducible {
                            self.push_cond_i32(arg)?;
                            let t_depth = self.label_depth(block, t_blk)?;
                            self.emit(WasmIns::BrIf(t_depth));
                        } else {
                            self.push_cond_i32(arg)?;
                            self.emit(WasmIns::If(BlockType::Empty));
                            self.scopes.push(ScopeKind::Anonymous);
                            self.emit_branch_or_inline(block, t_blk, &t_args)?;
                            self.emit(WasmIns::End);
                            self.scopes.pop();
                        }
                        self.emit_edge_moves(e_blk, &e_args)?;
                        self.emit_node(e_blk)
                    }
                    (false, false) => {
                        if t_args.is_empty() && self.cfg.is_reducible {
                            self.push_cond_i32(arg)?;
                            let t_depth = self.label_depth(block, t_blk)?;
                            self.emit(WasmIns::BrIf(t_depth));
                            self.emit_branch_or_inline(block, e_blk, &e_args)
                        } else if e_args.is_empty() && self.cfg.is_reducible {
                            self.push_cond_i32(arg)?;
                            self.emit(WasmIns::I32Eqz);
                            let e_depth = self.label_depth(block, e_blk)?;
                            self.emit(WasmIns::BrIf(e_depth));
                            self.emit_branch_or_inline(block, t_blk, &t_args)
                        } else {
                            self.push_cond_i32(arg)?;
                            self.emit(WasmIns::If(BlockType::Empty));
                            self.scopes.push(ScopeKind::Anonymous);
                            self.emit_branch_or_inline(block, t_blk, &t_args)?;
                            self.emit(WasmIns::End);
                            self.scopes.pop();
                            self.emit_branch_or_inline(block, e_blk, &e_args)
                        }
                    }
                }
            }
            InstructionData::BranchTable { arg, table, .. } => {
                let jt = &self.func.stencil.dfg.jump_tables[table];
                let default_bc = jt.default_block();
                let entries: Vec<BlockCall> = jt.as_slice().to_vec();
                let default_blk = default_bc.block(&self.func.dfg.value_lists);
                let default_args = block_call_values(self.func, default_bc);
                let entry_targets: Vec<(Block, Vec<Value>)> = entries
                    .iter()
                    .map(|&bc| {
                        (
                            bc.block(&self.func.dfg.value_lists),
                            block_call_values(self.func, bc),
                        )
                    })
                    .collect();

                let any_args =
                    !default_args.is_empty() || entry_targets.iter().any(|(_, a)| !a.is_empty());

                if !any_args && self.cfg.is_reducible {
                    let mut depths = Vec::with_capacity(entry_targets.len());
                    for &(t, _) in &entry_targets {
                        depths.push(self.label_depth(block, t)?);
                    }
                    let def_depth = self.label_depth(block, default_blk)?;
                    self.push_value(arg)?;
                    self.emit(WasmIns::BrTable(Cow::Owned(depths), def_depth));
                    return Ok(());
                }

                // General case (edge arguments or irreducible dispatcher): wrap `br_table` in
                // compact trampoline `block`s for each unique `(target, args)` destination.
                let mut unique_dests: Vec<(Block, Vec<Value>)> = Vec::new();
                let mut intern_dest = |dest: (Block, Vec<Value>)| -> u32 {
                    if let Some(pos) = unique_dests.iter().position(|d| *d == dest) {
                        pos as u32
                    } else {
                        let idx = unique_dests.len() as u32;
                        unique_dests.push(dest);
                        idx
                    }
                };
                let mut table_depths = Vec::with_capacity(entry_targets.len());
                for dest in entry_targets {
                    table_depths.push(intern_dest(dest));
                }
                let def_depth = intern_dest((default_blk, default_args));

                // Open `unique_dests.len()` nested anonymous blocks (index 0 = innermost).
                for _ in 0..unique_dests.len() {
                    self.emit(WasmIns::Block(BlockType::Empty));
                    self.scopes.push(ScopeKind::Anonymous);
                }
                self.push_value(arg)?;
                self.emit(WasmIns::BrTable(Cow::Owned(table_depths), def_depth));
                for (target, args) in unique_dests {
                    self.emit(WasmIns::End);
                    self.scopes.pop();
                    self.emit_branch_or_inline(block, target, &args)?;
                }
                Ok(())
            }
            _ => {
                // Non-terminator as last instruction (only possible in malformed IR).
                self.emit_inst_value(term)?;
                self.emit(WasmIns::Unreachable);
                Ok(())
            }
        }
    }

    /// Recursively emits `block` and its entire dominated subtree using Beyond Relooper.
    fn emit_node(&mut self, block: Block) -> Result<()> {
        let outer_merges: Vec<Block> = self
            .cfg
            .outer_merge_children
            .get(&block)
            .cloned()
            .unwrap_or_default();
        let inner_merges: Vec<Block> = self
            .cfg
            .inner_merge_children
            .get(&block)
            .cloned()
            .unwrap_or_default();
        let is_loop = self.cfg.is_loop_header.contains(&block);

        // 1. Open outer merge blocks (`highest RPO` = outermost, `lowest RPO` = innermost).
        for &m in outer_merges.iter().rev() {
            self.emit(WasmIns::Block(BlockType::Empty));
            self.scopes.push(ScopeKind::ForwardBlock(m));
        }

        // 2. If `block` is a loop header, open `loop $block` inside outer exits, enclosing inner merges.
        if is_loop {
            self.emit(WasmIns::Loop(BlockType::Empty));
            self.scopes.push(ScopeKind::LoopHeader(block));
        }

        // 3. Open inner merge blocks (`highest RPO` = outermost, `lowest RPO` = innermost).
        for &m in inner_merges.iter().rev() {
            self.emit(WasmIns::Block(BlockType::Empty));
            self.scopes.push(ScopeKind::ForwardBlock(m));
        }

        // 4. Emit `block`'s own instructions and terminator (inlining non-wrapped children).
        self.emit_block_body(block)?;

        // 5. Close inner merge blocks in ascending RPO order and emit each merge child's subtree.
        for &m in &inner_merges {
            self.emit(WasmIns::End);
            self.scopes.pop();
            self.emit_node(m)?;
        }

        // 6. Close `loop $block` if open.
        if is_loop {
            self.emit(WasmIns::End);
            self.scopes.pop();
        }

        // 7. Close outer merge blocks in ascending RPO order and emit each exit child's subtree.
        for &m in &outer_merges {
            self.emit(WasmIns::End);
            self.scopes.pop();
            self.emit_node(m)?;
        }

        Ok(())
    }

    /// Sound fallback emitter for rare irreducible CFGs: single `loop { br_table $pc [0..N] }`.
    fn emit_irreducible(&mut self) -> Result<()> {
        let n = self.cfg.rpo.len();
        if n == 0 {
            self.emit(WasmIns::Unreachable);
            return Ok(());
        }
        let pc_local = self
            .alloc
            .dispatch_local
            .ok_or_else(|| InternalError("missing dispatch local".to_owned()))?;
        self.emit(WasmIns::I32Const(0));
        self.emit(WasmIns::LocalSet(pc_local));

        self.emit(WasmIns::Loop(BlockType::Empty));
        self.scopes.push(ScopeKind::Anonymous); // depth = scopes.len() - 1 from any inner point

        for _ in 0..n {
            self.emit(WasmIns::Block(BlockType::Empty));
            self.scopes.push(ScopeKind::Anonymous);
        }
        let targets: Vec<u32> = (0..n as u32).collect();
        self.emit(WasmIns::LocalGet(pc_local));
        self.emit(WasmIns::BrTable(Cow::Owned(targets), 0));

        for i in 0..n {
            self.emit(WasmIns::End);
            self.scopes.pop();
            self.emit_block_body(self.cfg.rpo[i])?;
        }

        self.emit(WasmIns::End);
        self.scopes.pop();
        self.emit(WasmIns::Unreachable);
        Ok(())
    }
}

/// Lowers an optimized Cranelift [`Function`] + [`DominatorTree`] into a standalone WebAssembly
/// binary module (`.wasm`).
pub(crate) fn lower_function_to_wasm(
    func: &Function,
    domtree: &DominatorTree,
    helper_decls: &HelperDecls,
    helper_slots: &AHashMap<&'static str, u32>,
    options: WasmEmitOptions,
) -> Result<Vec<u8>> {
    let cfg = StructuredCfg::analyze(func, domtree);
    let (frame_size, stack_offsets) = layout_stack_slots(func);
    let import_exc_tag = options.enable_exc_tag && frame_size > 0;
    let (alloc, inline_values, val_def_inst) =
        analyze_and_allocate_locals(func, &cfg, frame_size, import_exc_tag);

    // Determine whether `ctx->jit_stack_ptr` frame allocation can be deferred lazily into only
    // the blocks that actually touch a `StackAddr`:
    // - `entry` never touches a stack slot,
    // - no stack-using block resides inside a natural loop (avoiding repeated `$fp == 0` checks
    //   per iteration unless every stack-using block is marked cold), and
    // - at least one stack-free fast path reaches a `return` without touching any stack slot.
    let (cold_only_frame, frame_may_be_allocated) = if frame_size > 0 {
        let entry = func.layout.entry_block();
        let mut stack_blocks: AHashSet<Block> = AHashSet::default();
        let mut in_any_loop: AHashSet<Block> = AHashSet::default();
        for nodes in cfg.loop_nodes.values() {
            in_any_loop.extend(nodes.iter().copied());
        }
        let mut all_cold = true;
        let mut any_stack_in_hot_loop = false;
        let mut ops_buf: Vec<Value> = Vec::new();
        let mut trace_stack: Vec<Value> = Vec::new();
        for &blk in &cfg.rpo {
            let mut touches_stack = false;
            for inst in func.layout.block_insts(blk) {
                let res_slice = func.dfg.inst_results(inst);
                if res_slice.len() == 1 && inline_values[resolve_val(func, res_slice[0]).index()] {
                    continue;
                }
                inst_direct_operands(func, inst, &mut ops_buf);
                trace_stack.clear();
                trace_stack.extend_from_slice(&ops_buf);
                for_each_terminator_arg(func, inst, |v| trace_stack.push(v));
                while let Some(v) = trace_stack.pop() {
                    let vi = v.index();
                    if let Some(def_i) = val_def_inst[vi] {
                        if matches!(func.dfg.insts[def_i], InstructionData::StackAddr { .. }) {
                            touches_stack = true;
                            break;
                        }
                        if inline_values[vi] {
                            for &arg in func.dfg.inst_args(def_i) {
                                trace_stack.push(resolve_val(func, arg));
                            }
                        }
                    }
                }
                if touches_stack {
                    break;
                }
            }
            if touches_stack {
                if !func.layout.is_cold(blk) || Some(blk) == entry {
                    all_cold = false;
                }
                if in_any_loop.contains(&blk) && !func.layout.is_cold(blk) {
                    any_stack_in_hot_loop = true;
                }
                stack_blocks.insert(blk);
            }
        }
        let has_stack_free_return = if !any_stack_in_hot_loop
            && let Some(e) = entry
            && !stack_blocks.contains(&e)
        {
            let mut seen = AHashSet::default();
            let mut q = std::collections::VecDeque::new();
            seen.insert(e);
            q.push_back(e);
            let mut found_ret = false;
            while let Some(b) = q.pop_front() {
                if let Some(term) = func.layout.last_inst(b)
                    && matches!(
                        func.dfg.insts[term].opcode(),
                        Opcode::Return | Opcode::ReturnCallIndirect
                    )
                {
                    found_ret = true;
                    break;
                }
                for succ in block_successors(func, b) {
                    if !func.layout.is_cold(succ)
                        && !stack_blocks.contains(&succ)
                        && seen.insert(succ)
                    {
                        q.push_back(succ);
                    }
                }
            }
            found_ret
        } else {
            false
        };
        if !stack_blocks.is_empty() && (all_cold || has_stack_free_return) {
            let mut reachable = AHashSet::default();
            let mut queue = std::collections::VecDeque::new();
            for blk in stack_blocks {
                if reachable.insert(blk) {
                    queue.push_back(blk);
                }
            }
            while let Some(b) = queue.pop_front() {
                for succ in block_successors(func, b) {
                    if reachable.insert(succ) {
                        queue.push_back(succ);
                    }
                }
            }
            (true, reachable)
        } else {
            (false, AHashSet::default())
        }
    } else {
        (false, AHashSet::default())
    };

    let mut types = WasmTypeTable::default();
    let entry_type_idx = types.intern_clif(&func.signature);

    let mut ctx = LowerCtx {
        func,
        cfg: &cfg,
        helper_decls,
        helper_slots,
        types,
        alloc,
        inline_values,
        val_def_inst,
        stack_offsets,
        frame_size,
        cold_only_frame,
        frame_may_be_allocated,
        frame_known_allocated_in_block: false,
        scopes: Vec::new(),
        insns: Vec::with_capacity(func.dfg.num_insts() * 2 + 16),
    };

    ctx.emit_frame_prologue();

    if import_exc_tag {
        // Wrap body in a zero-cost `try_table` catching `env.__ristretto_exc_tag` (index 0) so
        // `ctx->jit_stack_ptr` is guaranteed to be restored even on cross-frame Wasm throws.
        ctx.emit(WasmIns::Block(BlockType::Result(ValType::I64)));
        ctx.scopes.push(ScopeKind::Anonymous);
        ctx.emit(WasmIns::TryTable(
            BlockType::Empty,
            Cow::Owned(vec![Catch::One { tag: 0, label: 0 }]),
        ));
        ctx.scopes.push(ScopeKind::Anonymous);
    }

    if let Some(entry) = func.layout.entry_block() {
        if cfg.is_reducible {
            ctx.emit_node(entry)?;
        } else {
            ctx.emit_irreducible()?;
        }
    }
    ctx.emit(WasmIns::Unreachable);

    if import_exc_tag {
        ctx.emit(WasmIns::End); // end try_table
        ctx.scopes.pop();
        ctx.emit(WasmIns::Unreachable); // satisfy outer `block (result i64)` fallthrough
        ctx.emit(WasmIns::End); // end catch block (stack holds caught `i64` payload)
        ctx.scopes.pop();
        let exc_local = ctx
            .alloc
            .exc_local
            .ok_or_else(|| InternalError("missing exc_local".to_owned()))?;
        ctx.emit(WasmIns::LocalSet(exc_local));
        ctx.emit_frame_epilogue(None);
        ctx.emit(WasmIns::LocalGet(exc_local));
        ctx.emit(WasmIns::Throw(0));
    }

    peephole_optimize(&mut ctx.insns);
    let encoded_locals = ctx.alloc.encoded_locals();
    Ok(encode_single_function_module(
        ctx.types,
        entry_type_idx,
        &encoded_locals,
        &ctx.insns,
        import_exc_tag,
    ))
}

/// Compact linear peephole pass over emitted WebAssembly instructions:
/// - `local.set $x; local.get $x` -> `local.tee $x`
/// - `i32.const 0; i32.eq` -> `i32.eqz` (and `i64` equivalent)
/// - `i32.const 0; i32.add|sub` -> elided (and `i64` equivalent)
/// - `i32.const 0; i32.ne; if|br_if` -> `if|br_if`
/// - `i64.const 0; i64.ne; i32.eqz` -> `i64.eqz`
/// - `<cmp>; i32.eqz` -> inverted `<cmp>` (all signed/unsigned `i32` and `i64` comparisons)
/// - `i32.eqz; i32.eqz; if|br_if` -> `if|br_if`
fn peephole_optimize(insns: &mut Vec<WasmIns<'static>>) {
    for _pass in 0..2 {
        let mut out = Vec::with_capacity(insns.len());
        let n = insns.len();
        let mut i = 0;
        let mut changed = false;
        while i < n {
            if i + 2 < n {
                match (&insns[i], &insns[i + 1], &insns[i + 2]) {
                    (WasmIns::I32Const(0), WasmIns::I32Ne, WasmIns::If(_) | WasmIns::BrIf(_))
                    | (WasmIns::I32Eqz, WasmIns::I32Eqz, WasmIns::If(_) | WasmIns::BrIf(_)) => {
                        out.push(insns[i + 2].clone());
                        i += 3;
                        changed = true;
                        continue;
                    }
                    (WasmIns::I64Const(0), WasmIns::I64Ne, WasmIns::I32Eqz) => {
                        out.push(WasmIns::I64Eqz);
                        i += 3;
                        changed = true;
                        continue;
                    }
                    _ => {}
                }
            }
            if i + 1 < n {
                match (&insns[i], &insns[i + 1]) {
                    (WasmIns::LocalSet(a), WasmIns::LocalGet(b)) if a == b => {
                        out.push(WasmIns::LocalTee(*a));
                        i += 2;
                        changed = true;
                        continue;
                    }
                    (WasmIns::I32Const(0), WasmIns::I32Eq) => {
                        out.push(WasmIns::I32Eqz);
                        i += 2;
                        changed = true;
                        continue;
                    }
                    (WasmIns::I64Const(0), WasmIns::I64Eq) => {
                        out.push(WasmIns::I64Eqz);
                        i += 2;
                        changed = true;
                        continue;
                    }
                    (WasmIns::I32Const(0), WasmIns::I32Add | WasmIns::I32Sub)
                    | (WasmIns::I64Const(0), WasmIns::I64Add | WasmIns::I64Sub) => {
                        i += 2;
                        changed = true;
                        continue;
                    }
                    (cmp, WasmIns::I32Eqz) => {
                        let inverted = match cmp {
                            WasmIns::I32Eq => Some(WasmIns::I32Ne),
                            WasmIns::I32Ne => Some(WasmIns::I32Eq),
                            WasmIns::I32LtS => Some(WasmIns::I32GeS),
                            WasmIns::I32GeS => Some(WasmIns::I32LtS),
                            WasmIns::I32GtS => Some(WasmIns::I32LeS),
                            WasmIns::I32LeS => Some(WasmIns::I32GtS),
                            WasmIns::I32LtU => Some(WasmIns::I32GeU),
                            WasmIns::I32GeU => Some(WasmIns::I32LtU),
                            WasmIns::I32GtU => Some(WasmIns::I32LeU),
                            WasmIns::I32LeU => Some(WasmIns::I32GtU),
                            WasmIns::I64Eq => Some(WasmIns::I64Ne),
                            WasmIns::I64Ne => Some(WasmIns::I64Eq),
                            WasmIns::I64LtS => Some(WasmIns::I64GeS),
                            WasmIns::I64GeS => Some(WasmIns::I64LtS),
                            WasmIns::I64GtS => Some(WasmIns::I64LeS),
                            WasmIns::I64LeS => Some(WasmIns::I64GtS),
                            WasmIns::I64LtU => Some(WasmIns::I64GeU),
                            WasmIns::I64GeU => Some(WasmIns::I64LtU),
                            WasmIns::I64GtU => Some(WasmIns::I64LeU),
                            WasmIns::I64LeU => Some(WasmIns::I64GtU),
                            _ => None,
                        };
                        if let Some(inv) = inverted {
                            out.push(inv);
                            i += 2;
                            changed = true;
                            continue;
                        }
                    }
                    _ => {}
                }
            }
            out.push(insns[i].clone());
            i += 1;
        }
        *insns = out;
        if !changed {
            break;
        }
    }
}
