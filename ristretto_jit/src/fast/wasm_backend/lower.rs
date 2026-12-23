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

mod control_flow;
mod ops;
mod peephole;

use super::cfg::{StructuredCfg, block_successors};
use super::emit::{
    LoweredWasmFunction, WasmTypeTable, clif_type_to_wasm, encode_multi_function_module,
};
use crate::Error::InternalError;
use crate::Result;
use crate::fast::abi::AbiLayout;
use crate::fast::arena::HelperDecls;
use ahash::{AHashMap, AHashSet};
use cranelift::codegen::dominator_tree::DominatorTree;
use cranelift::codegen::entity::EntityRef;
use cranelift::codegen::ir::{
    Block, BlockArg, BlockCall, Function, Inst, InstructionData, Opcode, StackSlot, Type, Value,
    types,
};
use peephole::peephole_optimize;
use std::borrow::Cow;
use wasm_encoder::{BlockType, Catch, Instruction as WasmIns, MemArg, MemArgTarget, ValType};

/// `UserExternalName::namespace` identifying intra-module bundled Wasm callees lowered to direct
/// `WasmIns::Call(index)` / `WasmIns::ReturnCall(index)` instead of `call_indirect`.
pub(crate) const BUNDLED_FUNC_NAMESPACE: u32 = 1;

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
    /// When `true`, allows tail-call peepholes to lower cross-instance `CallIndirect` into
    /// `return_call_indirect`. Disabled for JVM modules because `WebKit`'s JSPI stack scanner
    /// rejects the synthetic `RestoreFrameMode` frame created by cross-instance
    /// `return_call_indirect`.
    pub(crate) enable_indirect_tail_calls: bool,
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
    let mut single_use_inst: Vec<Option<Inst>> = vec![None; num_vals];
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
                single_use_inst[vi] = Some(inst);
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
    // 3. Single-use, same-block non-atomic `Load`s with no intervening side-effecting store, call,
    //    atomic, or trap between definition and ultimate materialized consumer (0 locals!).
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

    let mut inst_mem_epoch: AHashMap<Inst, u32> = AHashMap::default();
    for &blk in &cfg.rpo {
        inst_mem_epoch.clear();
        let mut mem_epoch: u32 = 0;
        for inst in func.layout.block_insts(blk) {
            inst_mem_epoch.insert(inst, mem_epoch);
            let op = func.dfg.insts[inst].opcode();
            if matches!(
                op,
                Opcode::Store
                    | Opcode::Istore8
                    | Opcode::Istore16
                    | Opcode::Istore32
                    | Opcode::AtomicStore
                    | Opcode::AtomicLoad
                    | Opcode::AtomicRmw
                    | Opcode::AtomicCas
                    | Opcode::Fence
                    | Opcode::Call
                    | Opcode::CallIndirect
                    | Opcode::ReturnCall
                    | Opcode::ReturnCallIndirect
                    | Opcode::Trap
                    | Opcode::Trapz
                    | Opcode::Trapnz
                    | Opcode::Sdiv
                    | Opcode::Udiv
                    | Opcode::Srem
                    | Opcode::Urem
            ) {
                mem_epoch = mem_epoch.wrapping_add(1);
            }
        }
        for inst in func.layout.block_insts(blk) {
            let res_slice = func.dfg.inst_results(inst);
            if res_slice.len() != 1 {
                continue;
            }
            let vi = resolve_val(func, res_slice[0]).index();
            if inline_values[vi]
                || use_count[vi] != 1
                || use_flags[vi] != 0
                || val_def_block[vi] != Some(blk)
                || single_use_block[vi] != Some(blk)
            {
                continue;
            }
            let is_inlineable_load = matches!(
                func.dfg.insts[inst],
                InstructionData::Load {
                    opcode: Opcode::Load
                        | Opcode::Uload8
                        | Opcode::Sload8
                        | Opcode::Uload16
                        | Opcode::Sload16
                        | Opcode::Uload32
                        | Opcode::Sload32,
                    ..
                } | InstructionData::LoadNoOffset {
                    opcode: Opcode::Load
                        | Opcode::Uload8
                        | Opcode::Sload8
                        | Opcode::Uload16
                        | Opcode::Sload16
                        | Opcode::Uload32
                        | Opcode::Sload32,
                    ..
                }
            );
            if !is_inlineable_load {
                continue;
            }
            let Some(&def_epoch) = inst_mem_epoch.get(&inst) else {
                continue;
            };
            let mut cur_use = single_use_inst[vi];
            let mut hops = 0u32;
            let mut safe = false;
            while let Some(u_inst) = cur_use {
                hops += 1;
                if hops > 32 {
                    break;
                }
                let u_res = func.dfg.inst_results(u_inst);
                if u_res.len() == 1 && inline_values[resolve_val(func, u_res[0]).index()] {
                    let u_vi = resolve_val(func, u_res[0]).index();
                    cur_use = single_use_inst[u_vi];
                    continue;
                }
                if inst_mem_epoch.get(&u_inst).copied() == Some(def_epoch) {
                    safe = true;
                }
                break;
            }
            if safe {
                inline_values[vi] = true;
            }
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
    types: &'a mut WasmTypeTable,
    alloc: LocalAlloc,
    inline_values: Vec<bool>,
    val_def_inst: Vec<Option<Inst>>,
    stack_offsets: AHashMap<StackSlot, u32>,
    frame_size: u32,
    cold_only_frame: bool,
    frame_may_be_allocated: AHashSet<Block>,
    frame_known_allocated_in_block: bool,
    enable_indirect_tail_calls: bool,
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

    fn const_i64_val(&self, v: Value) -> Option<i64> {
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
            Some(imm.bits())
        } else {
            None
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
}

/// Lowers a single optimized Cranelift [`Function`] + [`DominatorTree`] into a
/// [`LoweredWasmFunction`] using the shared module [`WasmTypeTable`].
pub(crate) fn lower_function_body(
    func: &Function,
    domtree: &DominatorTree,
    helper_decls: &HelperDecls,
    helper_slots: &AHashMap<&'static str, u32>,
    types: &mut WasmTypeTable,
    options: WasmEmitOptions,
) -> Result<(LoweredWasmFunction, bool)> {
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
                        Opcode::Return | Opcode::ReturnCall | Opcode::ReturnCallIndirect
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
        enable_indirect_tail_calls: options.enable_indirect_tail_calls,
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
    Ok((
        LoweredWasmFunction {
            type_idx: entry_type_idx,
            locals: encoded_locals,
            instructions: ctx.insns,
        },
        import_exc_tag,
    ))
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
    let mut types = WasmTypeTable::default();
    let (body, import_exc_tag) = lower_function_body(
        func,
        domtree,
        helper_decls,
        helper_slots,
        &mut types,
        options,
    )?;
    Ok(encode_multi_function_module(types, &[body], import_exc_tag))
}
