//! Stack-allocated `FastShadowFrame` root spilling, lazy leaf-frame linking, and shared throw blocks.

use crate::Error::InternalError;
use crate::Result;
use crate::fast::abi::{AbiLayout, MAX_FAST_CALL_DEPTH};
use crate::local_variables::LocalVariables;
use crate::reference_liveness::ReferenceLiveness;
use cranelift::codegen::ir::{
    BlockArg, FuncRef, MemFlagsData, StackSlot, StackSlotData, StackSlotKind,
};
use cranelift::prelude::*;
use std::cell::Cell;
use std::rc::Rc;

/// Leaf-frame context metadata used to lazily materialize and link a `FastShadowFrame` only inside
/// cold error / SATB paths when a leaf method elides its prologue shadow frame.
#[derive(Clone, Copy)]
pub(super) struct LeafShadowMeta {
    pub(super) ctx_ptr: Value,
    pub(super) class_ptr_raw: usize,
    pub(super) method_ptr_raw: usize,
    pub(super) ic_table_ptr_raw: usize,
}

/// Shared out-of-loop cold throw blocks on `wasm32` for non-leaf functions so dozens of inline
/// null/bounds/arithmetic checks inside loops share a single out-of-loop `call_indirect` instead
/// of emitting duplicate table/signature checks and hoisting cold constants into loop preheaders.
#[derive(Default)]
pub(super) struct SharedThrowBlocks {
    pub(super) npe: Cell<Option<Block>>,
    pub(super) aioobe: Cell<Option<Block>>,
    pub(super) arith: Cell<Option<Block>>,
    pub(super) stack_overflow: Cell<Option<Block>>,
}

pub(super) struct ShadowState {
    pub(super) ptr_type: Type,
    pub(super) abi: AbiLayout,
    pub(super) is_big_endian: bool,
    pub(super) liveness: ReferenceLiveness,
    pub(super) frame_slot: Rc<Cell<Option<StackSlot>>>,
    pub(super) roots_slot: Rc<Cell<Option<StackSlot>>>,
    pub(super) shared_throws: Rc<SharedThrowBlocks>,
    pub(super) capacity: usize,
    /// Immutable reference parameters pinned once in the prologue into `roots_slot[0..pinned_roots.len()]`
    /// (for non-leaf frames) so hot loops never re-store invariant roots on every call.
    pub(super) pinned_roots: Vec<Value>,
    pub(super) inherited_roots: Vec<Value>,
    /// Cranelift SSA variables holding `FastFieldKind::Reference` fields of scalar-replaced
    /// virtual objects, spilled into `FastShadowFrame` at every GC safepoint / slow call.
    pub(super) virtual_ref_vars: Vec<Variable>,
    pub(super) inline_frame_id: u32,
    pub(super) leaf_meta: Option<LeafShadowMeta>,
}

impl ShadowState {
    pub(super) fn ensure_frame_slot(&self, builder: &mut FunctionBuilder<'_>) -> StackSlot {
        if let Some(slot) = self.frame_slot.get() {
            return slot;
        }
        let slot = builder.create_sized_stack_slot(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            self.abi.sf_size,
            if self.abi.is_wasm32 { 4 } else { 3 },
        ));
        self.frame_slot.set(Some(slot));
        slot
    }

    pub(super) fn ensure_roots_slot(&self, builder: &mut FunctionBuilder<'_>) -> Option<StackSlot> {
        if self.capacity == 0 {
            return None;
        }
        if let Some(slot) = self.roots_slot.get() {
            return Some(slot);
        }
        let slot = builder.create_sized_stack_slot(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            (self.capacity * self.abi.ptr_bytes as usize) as u32,
            3,
        ));
        self.roots_slot.set(Some(slot));
        Some(slot)
    }

    pub(super) fn store_bci_meta(
        &self,
        builder: &mut FunctionBuilder<'_>,
        frame_slot: StackSlot,
        bci: usize,
    ) {
        if self.abi.is_wasm32 || self.is_big_endian || self.abi.is_32bit() {
            // Emit two 32-bit stores on 32-bit targets (avoiding 64-bit constant packing/hoisting)
            // and on big-endian targets (keeping `current_bci` at `sf_current_bci` and
            // `inline_frame_id` at `sf_inline_frame_id` without endian byte reversal).
            let bci_v = builder.ins().iconst(types::I32, i64::from(bci as i32));
            let fid_v = builder
                .ins()
                .iconst(types::I32, i64::from(self.inline_frame_id as i32));
            builder
                .ins()
                .stack_store(self.ptr_type, bci_v, frame_slot, self.abi.sf_current_bci);
            builder.ins().stack_store(
                self.ptr_type,
                fid_v,
                frame_slot,
                self.abi.sf_inline_frame_id,
            );
        } else {
            // Pack `(current_bci: u32, inline_frame_id: u32)` into a single 64-bit little-endian
            // store so slow helpers, `Throwable.fillInStackTrace()`, and `StackWalker` observe
            // exact frames at half the store count.
            let packed_meta = u64::from(bci as u32) | (u64::from(self.inline_frame_id) << 32);
            let meta_val = builder.ins().iconst(types::I64, packed_meta as i64);
            builder
                .ins()
                .stack_store(self.ptr_type, meta_val, frame_slot, self.abi.sf_current_bci);
        }
    }

    pub(super) fn spill_roots_only(
        &self,
        builder: &mut FunctionBuilder<'_>,
        frame_slot: StackSlot,
        locals: &LocalVariables,
        stack_refs: &[Value],
        extra_refs: &[Value],
        bci: usize,
    ) -> Result<()> {
        let Some(roots_slot) = self.ensure_roots_slot(builder) else {
            return Ok(());
        };
        let ptr_type = self.ptr_type;
        let slot_stride = self.abi.ptr_bytes as usize;
        let mut spilled: Vec<Value> = Vec::with_capacity(self.pinned_roots.len() + 8);
        // Leading immutable roots are already stored in `roots_slot[0..pinned_roots.len()]` in the
        // non-leaf prologue; skip re-storing them on every call/safepoint.
        spilled.extend_from_slice(&self.pinned_roots);
        let mut push_unique = |b: &mut FunctionBuilder<'_>, val: Value| {
            if spilled.len() < self.capacity && !spilled.contains(&val) {
                let off = (spilled.len() * slot_stride) as i32;
                b.ins().stack_store(ptr_type, val, roots_slot, off);
                spilled.push(val);
            }
        };
        for &val in &self.inherited_roots {
            push_unique(builder, val);
        }
        for local_index in self.liveness.at(bci)? {
            let val = locals.get_object(builder, local_index)?;
            push_unique(builder, val);
        }
        for &val in stack_refs.iter().chain(extra_refs.iter()) {
            push_unique(builder, val);
        }
        for &vref in &self.virtual_ref_vars {
            let val = builder.use_var(vref);
            push_unique(builder, val);
        }
        let count_val = builder.ins().iconst(self.ptr_type, spilled.len() as i64);
        builder
            .ins()
            .stack_store(self.ptr_type, count_val, frame_slot, self.abi.sf_count);
        Ok(())
    }

    pub(super) fn spill(
        &self,
        builder: &mut FunctionBuilder<'_>,
        locals: &LocalVariables,
        stack_refs: &[Value],
        extra_refs: &[Value],
        bci: usize,
    ) -> Result<()> {
        let frame_slot = self.ensure_frame_slot(builder);
        self.store_bci_meta(builder, frame_slot, bci);
        self.spill_roots_only(builder, frame_slot, locals, stack_refs, extra_refs, bci)
    }

    /// Spills an explicit deduplicated set of reference local indices (used by shared exception
    /// dispatch blocks covering multiple throw BCIs in the same `try` range) and lazily links a
    /// leaf shadow frame when needed.
    pub(super) fn spill_and_link_for_locals(
        &self,
        builder: &mut FunctionBuilder<'_>,
        locals: &LocalVariables,
        ref_local_indices: &[usize],
        bci: usize,
    ) -> Result<Option<Value>> {
        let frame_slot = self.ensure_frame_slot(builder);
        self.store_bci_meta(builder, frame_slot, bci);
        if let Some(roots_slot) = self.ensure_roots_slot(builder) {
            let ptr_type = self.ptr_type;
            let slot_stride = self.abi.ptr_bytes as usize;
            let mut spilled: Vec<Value> = Vec::with_capacity(self.pinned_roots.len() + 8);
            spilled.extend_from_slice(&self.pinned_roots);
            let mut push_unique = |b: &mut FunctionBuilder<'_>, val: Value| {
                if spilled.len() < self.capacity && !spilled.contains(&val) {
                    let off = (spilled.len() * slot_stride) as i32;
                    b.ins().stack_store(ptr_type, val, roots_slot, off);
                    spilled.push(val);
                }
            };
            for &val in &self.inherited_roots {
                push_unique(builder, val);
            }
            for &local_index in ref_local_indices {
                let val = locals.get_object(builder, local_index)?;
                push_unique(builder, val);
            }
            for &vref in &self.virtual_ref_vars {
                let val = builder.use_var(vref);
                push_unique(builder, val);
            }
            let count_val = builder.ins().iconst(self.ptr_type, spilled.len() as i64);
            builder
                .ins()
                .stack_store(self.ptr_type, count_val, frame_slot, self.abi.sf_count);
        }
        let Some(meta) = self.leaf_meta else {
            return Ok(None);
        };
        let ptr_type = self.ptr_type;
        let sf = self.ensure_frame_slot(builder);
        let prev = builder.ins().load(
            ptr_type,
            MemFlagsData::trusted(),
            meta.ctx_ptr,
            self.abi.ctx_shadow_frame_top,
        );
        let slots_addr = if let Some(rs) = self.ensure_roots_slot(builder) {
            builder.ins().stack_addr(ptr_type, rs, 0)
        } else {
            let zero_cnt = builder.ins().iconst(ptr_type, 0);
            builder
                .ins()
                .stack_store(ptr_type, zero_cnt, sf, self.abi.sf_count);
            builder.ins().iconst(ptr_type, 0)
        };
        let sf_addr = builder.ins().stack_addr(ptr_type, sf, 0);
        builder
            .ins()
            .stack_store(ptr_type, prev, sf, self.abi.sf_prev);
        builder
            .ins()
            .stack_store(ptr_type, slots_addr, sf, self.abi.sf_slots);
        let class_ptr = builder.ins().iconst(ptr_type, meta.class_ptr_raw as i64);
        let method_ptr = builder.ins().iconst(ptr_type, meta.method_ptr_raw as i64);
        let ic_table_ptr = builder.ins().iconst(ptr_type, meta.ic_table_ptr_raw as i64);
        builder
            .ins()
            .stack_store(ptr_type, class_ptr, sf, self.abi.sf_class_ptr);
        builder
            .ins()
            .stack_store(ptr_type, method_ptr, sf, self.abi.sf_method_ptr);
        builder
            .ins()
            .stack_store(ptr_type, ic_table_ptr, sf, self.abi.sf_ic_table_ptr);
        builder.ins().store(
            MemFlagsData::trusted(),
            sf_addr,
            meta.ctx_ptr,
            self.abi.ctx_shadow_frame_top,
        );
        Ok(Some(prev))
    }

    /// Lazily populates and links a leaf frame's `FastShadowFrame` onto `ctx.shadow_frame_top`
    /// without touching `roots_slot` (caller has already written roots and `sf_count`).
    /// Returns the previous top pointer for [`Self::unlink_if_leaf`].
    pub(super) fn link_if_leaf(&self, builder: &mut FunctionBuilder<'_>) -> Option<Value> {
        let meta = self.leaf_meta?;
        let ptr_type = self.ptr_type;
        let sf = self.ensure_frame_slot(builder);
        let prev = builder.ins().load(
            ptr_type,
            MemFlagsData::trusted(),
            meta.ctx_ptr,
            self.abi.ctx_shadow_frame_top,
        );
        let slots_addr = if let Some(rs) = self.ensure_roots_slot(builder) {
            builder.ins().stack_addr(ptr_type, rs, 0)
        } else {
            let zero_cnt = builder.ins().iconst(ptr_type, 0);
            builder
                .ins()
                .stack_store(ptr_type, zero_cnt, sf, self.abi.sf_count);
            builder.ins().iconst(ptr_type, 0)
        };
        let sf_addr = builder.ins().stack_addr(ptr_type, sf, 0);
        builder
            .ins()
            .stack_store(ptr_type, prev, sf, self.abi.sf_prev);
        builder
            .ins()
            .stack_store(ptr_type, slots_addr, sf, self.abi.sf_slots);
        let class_ptr = builder.ins().iconst(ptr_type, meta.class_ptr_raw as i64);
        let method_ptr = builder.ins().iconst(ptr_type, meta.method_ptr_raw as i64);
        let ic_table_ptr = builder.ins().iconst(ptr_type, meta.ic_table_ptr_raw as i64);
        builder
            .ins()
            .stack_store(ptr_type, class_ptr, sf, self.abi.sf_class_ptr);
        builder
            .ins()
            .stack_store(ptr_type, method_ptr, sf, self.abi.sf_method_ptr);
        builder
            .ins()
            .stack_store(ptr_type, ic_table_ptr, sf, self.abi.sf_ic_table_ptr);
        builder.ins().store(
            MemFlagsData::trusted(),
            sf_addr,
            meta.ctx_ptr,
            self.abi.ctx_shadow_frame_top,
        );
        Some(prev)
    }

    /// Spills live roots and, if this is a leaf frame whose prologue elided `FastShadowFrame`
    /// linking, lazily populates and links `frame_slot` onto `ctx.shadow_frame_top` returning the
    /// previous top pointer so [`Self::unlink_if_leaf`] restores it right after the cold FFI call.
    pub(super) fn spill_and_link(
        &self,
        builder: &mut FunctionBuilder<'_>,
        locals: &LocalVariables,
        stack_refs: &[Value],
        extra_refs: &[Value],
        bci: usize,
    ) -> Result<Option<Value>> {
        let Some(meta) = self.leaf_meta else {
            self.spill(builder, locals, stack_refs, extra_refs, bci)?;
            return Ok(None);
        };
        let ptr_type = self.ptr_type;
        let sf = self.ensure_frame_slot(builder);
        if !self.abi.is_wasm32 {
            self.store_bci_meta(builder, sf, bci);
        }
        self.spill_roots_only(builder, sf, locals, stack_refs, extra_refs, bci)?;
        let prev = builder.ins().load(
            ptr_type,
            MemFlagsData::trusted(),
            meta.ctx_ptr,
            self.abi.ctx_shadow_frame_top,
        );
        let slots_addr = if let Some(rs) = self.ensure_roots_slot(builder) {
            builder.ins().stack_addr(ptr_type, rs, 0)
        } else {
            let zero_cnt = builder.ins().iconst(ptr_type, 0);
            builder
                .ins()
                .stack_store(ptr_type, zero_cnt, sf, self.abi.sf_count);
            builder.ins().iconst(ptr_type, 0)
        };
        let sf_addr = builder.ins().stack_addr(ptr_type, sf, 0);
        builder
            .ins()
            .stack_store(ptr_type, prev, sf, self.abi.sf_prev);
        builder
            .ins()
            .stack_store(ptr_type, slots_addr, sf, self.abi.sf_slots);
        let class_ptr = builder.ins().iconst(ptr_type, meta.class_ptr_raw as i64);
        builder
            .ins()
            .stack_store(ptr_type, class_ptr, sf, self.abi.sf_class_ptr);
        if self.abi.is_wasm32 {
            // Single 16-byte SIMD store initializes `[method_ptr, ic_table_ptr, bci, inline_id]`.
            let mut meta_bytes = [0u8; 16];
            meta_bytes[0..4].copy_from_slice(&(meta.method_ptr_raw as u32).to_le_bytes());
            meta_bytes[4..8].copy_from_slice(&(meta.ic_table_ptr_raw as u32).to_le_bytes());
            meta_bytes[8..12].copy_from_slice(&(bci as u32).to_le_bytes());
            meta_bytes[12..16].copy_from_slice(&self.inline_frame_id.to_le_bytes());
            let meta_const = builder
                .func
                .dfg
                .constants
                .insert(codegen::ir::ConstantData::from(meta_bytes.as_slice()));
            let meta_vec = builder.ins().vconst(types::I32X4, meta_const);
            builder.ins().store(
                MemFlagsData::trusted(),
                meta_vec,
                sf_addr,
                self.abi.sf_method_ptr,
            );
        } else {
            let method_ptr = builder.ins().iconst(ptr_type, meta.method_ptr_raw as i64);
            let ic_table_ptr = builder.ins().iconst(ptr_type, meta.ic_table_ptr_raw as i64);
            builder
                .ins()
                .stack_store(ptr_type, method_ptr, sf, self.abi.sf_method_ptr);
            builder
                .ins()
                .stack_store(ptr_type, ic_table_ptr, sf, self.abi.sf_ic_table_ptr);
        }
        builder.ins().store(
            MemFlagsData::trusted(),
            sf_addr,
            meta.ctx_ptr,
            self.abi.ctx_shadow_frame_top,
        );
        Ok(Some(prev))
    }

    /// Restores `ctx.shadow_frame_top` after a cold FFI call inside a leaf frame.
    pub(super) fn unlink_if_leaf(&self, builder: &mut FunctionBuilder<'_>, prev: Option<Value>) {
        if let (Some(meta), Some(prev_val)) = (self.leaf_meta, prev) {
            builder.ins().store(
                MemFlagsData::trusted(),
                prev_val,
                meta.ctx_ptr,
                self.abi.ctx_shadow_frame_top,
            );
        }
    }

    /// Spills live roots and, for a lazy-leaf frame performing a cold nested call, checks and
    /// increments `ctx.call_depth` (preventing unbounded native stack recursion through cold
    /// `catch`/`athrow`/PIC-miss paths) and links the lazy `FastShadowFrame`.
    pub(super) fn spill_and_link_for_call(
        &self,
        builder: &mut FunctionBuilder<'_>,
        locals: &LocalVariables,
        stack_refs: &[Value],
        extra_refs: &[Value],
        bci: usize,
        throw_stack_overflow: FuncRef,
        overflow_target: Block,
        is_epilogue: bool,
    ) -> Result<Option<(Value, Value)>> {
        let Some(meta) = self.leaf_meta else {
            self.spill(builder, locals, stack_refs, extra_refs, bci)?;
            return Ok(None);
        };
        let depth = builder.ins().load(
            types::I32,
            MemFlagsData::trusted(),
            meta.ctx_ptr,
            self.abi.ctx_call_depth,
        );
        let max_allowed = MAX_FAST_CALL_DEPTH.saturating_sub(2);
        let overflowed =
            builder
                .ins()
                .icmp_imm_s(IntCC::UnsignedGreaterThan, depth, i64::from(max_allowed));
        let ok_blk = builder.create_block();
        if self.abi.is_wasm32 && is_epilogue {
            let shared_so = self.shared_throws.stack_overflow.get().unwrap_or_else(|| {
                let blk = builder.create_block();
                builder.set_cold_block(blk);
                self.shared_throws.stack_overflow.set(Some(blk));
                blk
            });
            builder.ins().brif(overflowed, shared_so, &[], ok_blk, &[]);
            builder.seal_block(ok_blk);
        } else {
            let overflow_blk = builder.create_block();
            builder.set_cold_block(overflow_blk);
            builder
                .ins()
                .brif(overflowed, overflow_blk, &[], ok_blk, &[]);
            builder.seal_block(overflow_blk);
            builder.seal_block(ok_blk);

            builder.switch_to_block(overflow_blk);
            let leaf_prev = if is_epilogue {
                None
            } else {
                self.spill_and_link(builder, locals, stack_refs, extra_refs, bci)?
            };
            let bci_v = builder.ins().iconst(types::I32, bci as i64);
            builder
                .ins()
                .call(throw_stack_overflow, &[meta.ctx_ptr, bci_v]);
            self.unlink_if_leaf(builder, leaf_prev);
            if is_epilogue {
                let zero_ret = builder.ins().iconst(types::I64, 0);
                builder
                    .ins()
                    .jump(overflow_target, &[BlockArg::Value(zero_ret)]);
            } else {
                builder.ins().jump(overflow_target, &[]);
            }
        }

        builder.switch_to_block(ok_blk);
        let depth_inc = builder.ins().iadd_imm_s(depth, 2);
        builder.ins().store(
            MemFlagsData::trusted(),
            depth_inc,
            meta.ctx_ptr,
            self.abi.ctx_call_depth,
        );
        let prev = self
            .spill_and_link(builder, locals, stack_refs, extra_refs, bci)?
            .ok_or_else(|| InternalError("missing leaf prev shadow frame".to_owned()))?;
        Ok(Some((prev, depth)))
    }

    /// Restores `ctx.shadow_frame_top` and `ctx.call_depth` after a cold nested call in a leaf frame.
    pub(super) fn unlink_for_call(
        &self,
        builder: &mut FunctionBuilder<'_>,
        state: Option<(Value, Value)>,
    ) {
        if let (Some(meta), Some((prev_val, old_depth))) = (self.leaf_meta, state) {
            builder.ins().store(
                MemFlagsData::trusted(),
                prev_val,
                meta.ctx_ptr,
                self.abi.ctx_shadow_frame_top,
            );
            builder.ins().store(
                MemFlagsData::trusted(),
                old_depth,
                meta.ctx_ptr,
                self.abi.ctx_call_depth,
            );
        }
    }

    pub(super) fn spill_inherited_and_extra(
        &self,
        builder: &mut FunctionBuilder<'_>,
        extra_refs: &[Value],
        bci: usize,
    ) {
        let frame_slot = self.ensure_frame_slot(builder);
        self.store_bci_meta(builder, frame_slot, bci);
        let Some(roots_slot) = self.ensure_roots_slot(builder) else {
            return;
        };
        let ptr_type = self.ptr_type;
        let slot_stride = self.abi.ptr_bytes as usize;
        let mut spilled: Vec<Value> = Vec::with_capacity(self.pinned_roots.len() + 8);
        spilled.extend_from_slice(&self.pinned_roots);
        let mut push_unique = |b: &mut FunctionBuilder<'_>, val: Value| {
            if spilled.len() < self.capacity && !spilled.contains(&val) {
                let off = (spilled.len() * slot_stride) as i32;
                b.ins().stack_store(ptr_type, val, roots_slot, off);
                spilled.push(val);
            }
        };
        for &val in self.inherited_roots.iter().chain(extra_refs.iter()) {
            push_unique(builder, val);
        }
        for &vref in &self.virtual_ref_vars {
            let val = builder.use_var(vref);
            push_unique(builder, val);
        }
        let count_val = builder.ins().iconst(self.ptr_type, spilled.len() as i64);
        builder
            .ins()
            .stack_store(self.ptr_type, count_val, frame_slot, self.abi.sf_count);
    }
}
