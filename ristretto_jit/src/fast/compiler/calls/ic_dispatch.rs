//! Call inline-cache (`CallIc`) dispatch, slow invoke fallbacks, and receiver `type_id` dispatch.

use super::super::{EmitCtx, call_target_info, i32_to_ptr_unsigned};
use super::emit_direct_call_indirect;
use crate::Error::InternalError;
use crate::Result;
use crate::fast::abi::{
    CallIc, CallIcMega, CallIcMegaEntry, CallIcPic, MhDispatchEntry, PIC_ENTRIES,
};
use crate::instruction::CallTarget;
use crate::local_variables::LocalVariables;
use cranelift::codegen::ir::{BlockArg, BlockCall, JumpTableData, MemFlagsData};
use cranelift::prelude::*;
use ristretto_classfile::{Constant, ConstantPool};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PolyHandleKind {
    /// `java/lang/invoke/VarHandle.<accessMode>`: key is `raw_args[0]`, forward all `raw_args`.
    VarHandle,
    /// `java/lang/invoke/MethodHandle.{invokeExact,invokeBasic,invoke}`: key is `raw_args[0]`,
    /// forward `&raw_args[1..]`.
    MethodHandle,
}

fn classify_poly_handle_site(
    pool: &ConstantPool<'_>,
    target: CallTarget,
) -> Option<PolyHandleKind> {
    let CallTarget::Virtual(index) = target else {
        return None;
    };
    let Some(Constant::MethodRef {
        class_index,
        name_and_type_index,
    }) = pool.get(index)
    else {
        return None;
    };
    let class_name = pool.try_get_class(*class_index).ok()?.as_bytes();
    let (name_idx, _) = pool.try_get_name_and_type(*name_and_type_index).ok()?;
    let method_name = pool.try_get_utf8(*name_idx).ok()?.as_bytes();
    match class_name {
        b"java/lang/invoke/MethodHandle"
            if matches!(method_name, b"invokeExact" | b"invokeBasic" | b"invoke") =>
        {
            Some(PolyHandleKind::MethodHandle)
        }
        b"java/lang/invoke/VarHandle"
            if matches!(
                method_name,
                b"get"
                    | b"set"
                    | b"getVolatile"
                    | b"setVolatile"
                    | b"getAcquire"
                    | b"setRelease"
                    | b"getOpaque"
                    | b"setOpaque"
                    | b"compareAndSet"
                    | b"compareAndExchange"
                    | b"compareAndExchangeAcquire"
                    | b"compareAndExchangeRelease"
                    | b"weakCompareAndSetPlain"
                    | b"weakCompareAndSet"
                    | b"weakCompareAndSetAcquire"
                    | b"weakCompareAndSetRelease"
                    | b"getAndSet"
                    | b"getAndSetAcquire"
                    | b"getAndSetRelease"
                    | b"getAndAdd"
                    | b"getAndAddAcquire"
                    | b"getAndAddRelease"
                    | b"getAndBitwiseOr"
                    | b"getAndBitwiseOrRelease"
                    | b"getAndBitwiseOrAcquire"
                    | b"getAndBitwiseAnd"
                    | b"getAndBitwiseAndRelease"
                    | b"getAndBitwiseAndAcquire"
                    | b"getAndBitwiseXor"
                    | b"getAndBitwiseXorRelease"
                    | b"getAndBitwiseXorAcquire"
            ) =>
        {
            Some(PolyHandleKind::VarHandle)
        }
        _ => None,
    }
}

pub(super) fn emit_call_ic_dispatch(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    refs: &[Value],
    ref_args: &[Value],
    bci: usize,
    target: CallTarget,
    ic_ptr: Value,
    ic_addr: usize,
    recv_val: Option<Value>,
    known_actual_tid: Option<Value>,
    raw_args: &[Value],
    done_block: Block,
    is_cold: bool,
) -> Result<()> {
    let mk_block = |b: &mut FunctionBuilder<'_>| -> Block {
        let blk = b.create_block();
        if is_cold {
            b.set_cold_block(blk);
        }
        blk
    };
    let slow_block = builder.create_block();
    builder.set_cold_block(slow_block);
    let post_call_exc = mk_block(builder);
    builder.append_block_param(post_call_exc, types::I64);
    let is_leaf = emit.shadow.leaf_meta.is_some();

    match target {
        CallTarget::Virtual(_) | CallTarget::Interface(_, _) => {
            let recv = recv_val.ok_or_else(|| InternalError("missing call receiver".to_owned()))?;
            let (cp_idx, _, kind_code) = call_target_info(target);
            if let Some(poly_kind) = classify_poly_handle_site(emit.constant_pool, target) {
                // Zero-FFI monomorphic inline dispatch for signature-polymorphic `VarHandle` and
                // `MethodHandle` call sites through `ic.mh_ptr -> MhDispatchTable.entries[0]`.
                // Polymorphic sites (entries 1..3), mutable CallSites, constants, and null
                // receivers fall through cleanly to `slow_block` (`jit_fast_invoke_slow`).
                let ro = MemFlagsData::trusted().with_readonly(true);
                let mh_ptr_addr = builder
                    .ins()
                    .iadd_imm_s(ic_ptr, i64::from(emit.abi.call_ic_mh_ptr));
                let mh_tbl = builder.ins().load(
                    emit.ptr_type,
                    MemFlagsData::trusted().with_volatile(true),
                    mh_ptr_addr,
                    0,
                );
                let check_entry0 = mk_block(builder);
                builder
                    .ins()
                    .brif(mh_tbl, check_entry0, &[], slow_block, &[]);
                builder.seal_block(check_entry0);

                builder.switch_to_block(check_entry0);
                let key0 = builder
                    .ins()
                    .load(emit.ptr_type, ro, mh_tbl, emit.abi.mh_entry_key_ptr);
                // `key0` is always non-zero when populated, so `recv == null` misses cleanly.
                let key_match = builder.ins().icmp(IntCC::Equal, recv, key0);
                let check_flags = mk_block(builder);
                builder
                    .ins()
                    .brif(key_match, check_flags, &[], slow_block, &[]);
                builder.seal_block(check_flags);

                builder.switch_to_block(check_flags);
                let flags0 = builder
                    .ins()
                    .load(types::I32, ro, mh_tbl, emit.abi.mh_entry_flags);
                let call_blk = mk_block(builder);
                match poly_kind {
                    PolyHandleKind::VarHandle => {
                        let ok = builder.ins().icmp_imm_s(
                            IntCC::Equal,
                            flags0,
                            i64::from(MhDispatchEntry::FLAG_INLINE_DIRECT),
                        );
                        builder.ins().brif(ok, call_blk, &[], slow_block, &[]);
                    }
                    PolyHandleKind::MethodHandle => {
                        let base_flags =
                            MhDispatchEntry::FLAG_INLINE_DIRECT | MhDispatchEntry::FLAG_DROP_FIRST;
                        let is_direct =
                            builder
                                .ins()
                                .icmp_imm_s(IntCC::Equal, flags0, i64::from(base_flags));
                        if let Some(&arg0_raw) = raw_args.get(1) {
                            let check_nc = mk_block(builder);
                            builder.ins().brif(is_direct, call_blk, &[], check_nc, &[]);
                            builder.seal_block(check_nc);

                            builder.switch_to_block(check_nc);
                            let nc_flags = base_flags | MhDispatchEntry::FLAG_NULL_CHECK_ARG0;
                            let is_nc =
                                builder
                                    .ins()
                                    .icmp_imm_s(IntCC::Equal, flags0, i64::from(nc_flags));
                            let verify_arg0 = mk_block(builder);
                            builder.ins().brif(is_nc, verify_arg0, &[], slow_block, &[]);
                            builder.seal_block(verify_arg0);

                            builder.switch_to_block(verify_arg0);
                            builder.ins().brif(arg0_raw, call_blk, &[], slow_block, &[]);
                        } else {
                            builder
                                .ins()
                                .brif(is_direct, call_blk, &[], slow_block, &[]);
                        }
                    }
                }
                builder.seal_block(call_blk);

                builder.switch_to_block(call_blk);
                let fn0 = builder
                    .ins()
                    .load(emit.ptr_type, ro, mh_tbl, emit.abi.mh_entry_fn_ptr);
                let leaf_state = if is_leaf {
                    emit.spill_and_link_for_call(builder, locals, refs, ref_args, bci)?
                } else {
                    None
                };
                let forwarded = match poly_kind {
                    PolyHandleKind::VarHandle => raw_args,
                    PolyHandleKind::MethodHandle => raw_args.get(1..).unwrap_or(&[]),
                };
                let ret = emit_direct_call_indirect(emit, builder, fn0, forwarded)?;
                emit.shadow.unlink_for_call(builder, leaf_state);
                builder.ins().jump(post_call_exc, &[BlockArg::Value(ret)]);
            } else if emit.inliner.is_direct_virtual_call(
                emit.declaring_class_ptr,
                kind_code,
                cp_idx,
            ) {
                let fn_addr = builder
                    .ins()
                    .iadd_imm_s(ic_ptr, i64::from(emit.abi.call_ic_fn_ptr));
                let fn_ptr = builder.ins().atomic_load(
                    emit.ptr_type,
                    MemFlagsData::trusted().with_volatile(true),
                    fn_addr,
                );
                let direct_block = mk_block(builder);
                builder
                    .ins()
                    .brif(fn_ptr, direct_block, &[], slow_block, &[]);
                builder.seal_block(direct_block);

                builder.switch_to_block(direct_block);
                if known_actual_tid.is_none() {
                    emit.emit_null_check(builder, locals, refs, recv, bci)?;
                }
                let leaf_state = if is_leaf {
                    emit.spill_and_link_for_call(builder, locals, refs, ref_args, bci)?
                } else {
                    None
                };
                let ret = emit_direct_call_indirect(emit, builder, fn_ptr, raw_args)?;
                emit.shadow.unlink_for_call(builder, leaf_state);
                builder.ins().jump(post_call_exc, &[BlockArg::Value(ret)]);
            } else {
                // Inside cold catch-handler bytecode or cold speculative-inline miss fallbacks,
                // emit a compact 4-slot PIC loop and a 6-instruction dense-only megamorphic table
                // (omitting the open-addressed hash probe and profiling machinery) so cold paths
                // stay tiny (~240B vs ~1.7KB) while still dispatching 3..4-way PIC and dense
                // megamorphic receivers natively with zero `jit_fast_invoke_slow` storms.
                let compact_cold = emit.in_cold_bytecode || is_cold;
                let prefer_mega_first = !compact_cold
                    && emit.inliner.is_call_site_megamorphic(
                        emit.declaring_class_ptr,
                        emit.scope_id,
                        bci,
                    );
                let direct_block = mk_block(builder);
                builder.append_block_param(direct_block, emit.ptr_type);
                let poly_block = mk_block(builder);
                builder.append_block_param(poly_block, emit.ptr_type);
                let mega_valid = {
                    let blk = mk_block(builder);
                    builder.append_block_param(blk, emit.ptr_type);
                    Some(blk)
                };
                let fast_call_block = mk_block(builder);
                builder.append_block_param(fast_call_block, emit.ptr_type);

                let check_state_block =
                    mega_valid.filter(|_| prefer_mega_first).map(|mega_valid| {
                        // Known-megamorphic site: check `ic.mega_ptr != 0` on the very first branch
                        // (1 atomic load + 1 branch, skipping `state`, DIRECT, and POLY checks!).
                        let fallback_state = builder.create_block();
                        builder.set_cold_block(fallback_state);
                        let mega_ptr_addr = builder
                            .ins()
                            .iadd_imm_s(ic_ptr, i64::from(emit.abi.call_ic_mega_ptr));
                        let mega_ptr = builder.ins().load(
                            emit.ptr_type,
                            MemFlagsData::trusted().with_volatile(true),
                            mega_ptr_addr,
                            0,
                        );
                        builder.ins().brif(
                            mega_ptr,
                            mega_valid,
                            &[BlockArg::Value(mega_ptr)],
                            fallback_state,
                            &[],
                        );
                        builder.seal_block(fallback_state);
                        builder.switch_to_block(fallback_state);
                        fallback_state
                    });

                // Fast path 1: single-target devirtualized call (`final`, `private`, or CHA unique
                // virtual/interface target) — single `ic.fn_ptr` load, zero `ic.state` load!
                let fn_addr = builder
                    .ins()
                    .iadd_imm_s(ic_ptr, i64::from(emit.abi.call_ic_fn_ptr));
                let direct_fn_ptr = builder.ins().atomic_load(
                    emit.ptr_type,
                    MemFlagsData::trusted().with_volatile(true),
                    fn_addr,
                );
                let check_poly = mk_block(builder);
                builder.ins().brif(
                    direct_fn_ptr,
                    direct_block,
                    &[BlockArg::Value(direct_fn_ptr)],
                    check_poly,
                    &[],
                );
                builder.seal_block(direct_block);
                builder.seal_block(check_poly);

                builder.switch_to_block(direct_block);
                let direct_fn = builder.block_params(direct_block)[0];
                if known_actual_tid.is_none() {
                    emit.emit_null_check(builder, locals, refs, recv, bci)?;
                }
                builder
                    .ins()
                    .jump(fast_call_block, &[BlockArg::Value(direct_fn)]);

                // Fast path 2: 1..4-entry polymorphic inline cache (PIC) — direct `ic.pic_ptr` load!
                builder.switch_to_block(check_poly);
                let pic_ptr_addr = builder
                    .ins()
                    .iadd_imm_s(ic_ptr, i64::from(emit.abi.call_ic_pic_ptr));
                let loaded_pic_ptr = builder.ins().load(
                    emit.ptr_type,
                    MemFlagsData::trusted().with_volatile(true),
                    pic_ptr_addr,
                    0,
                );
                if let Some(mega_valid) = mega_valid.filter(|_| check_state_block.is_none()) {
                    let check_mega = mk_block(builder);
                    builder.ins().brif(
                        loaded_pic_ptr,
                        poly_block,
                        &[BlockArg::Value(loaded_pic_ptr)],
                        check_mega,
                        &[],
                    );
                    builder.seal_block(check_mega);

                    // Fast path 3: megamorphic dispatch table — direct `ic.mega_ptr` load!
                    builder.switch_to_block(check_mega);
                    let mega_ptr_addr = builder
                        .ins()
                        .iadd_imm_s(ic_ptr, i64::from(emit.abi.call_ic_mega_ptr));
                    let mega_ptr = builder.ins().load(
                        emit.ptr_type,
                        MemFlagsData::trusted().with_volatile(true),
                        mega_ptr_addr,
                        0,
                    );
                    builder.ins().brif(
                        mega_ptr,
                        mega_valid,
                        &[BlockArg::Value(mega_ptr)],
                        slow_block,
                        &[],
                    );
                } else {
                    builder.ins().brif(
                        loaded_pic_ptr,
                        poly_block,
                        &[BlockArg::Value(loaded_pic_ptr)],
                        slow_block,
                        &[],
                    );
                }
                builder.seal_block(poly_block);
                if let Some(mega_valid) = mega_valid {
                    builder.seal_block(mega_valid);
                }

                // Single-load immutable PIC dispatch (zero seqlock, zero per-slot atomics).
                builder.switch_to_block(poly_block);
                let pic_ptr = builder.block_params(poly_block)[0];
                if known_actual_tid.is_none() {
                    emit.emit_null_check(builder, locals, refs, recv, bci)?;
                }
                let actual_tid = known_actual_tid.unwrap_or_else(|| {
                    builder.ins().load(
                        types::I32,
                        MemFlagsData::trusted().with_readonly(true),
                        recv,
                        emit.heap.type_id_offset as i32,
                    )
                });
                let probe_entry = mk_block(builder);
                builder
                    .ins()
                    .brif(actual_tid, probe_entry, &[], slow_block, &[]);
                builder.seal_block(probe_entry);

                if compact_cold {
                    // Compact 4-entry PIC loop: covers all `PIC_ENTRIES` slots in ~70B.
                    let pic_loop = mk_block(builder);
                    builder.append_block_param(pic_loop, types::I32);
                    let pic_hit = mk_block(builder);
                    let pic_miss = mk_block(builder);
                    let pic_next = mk_block(builder);
                    builder.switch_to_block(probe_entry);
                    let zero_slot = builder.ins().iconst(types::I32, 0);
                    builder.ins().jump(pic_loop, &[BlockArg::Value(zero_slot)]);

                    builder.switch_to_block(pic_loop);
                    let slot_idx = builder.block_params(pic_loop)[0];
                    let slot_ptr = i32_to_ptr_unsigned(builder, emit.ptr_type, slot_idx);
                    let tid_off = builder.ins().ishl_imm_s(slot_ptr, 2);
                    let tid_addr = builder.ins().iadd(pic_ptr, tid_off);
                    let cached_tid = builder.ins().load(
                        types::I32,
                        MemFlagsData::trusted().with_readonly(true),
                        tid_addr,
                        CallIcPic::tid_offset(0),
                    );
                    let tid_match = builder.ins().icmp(IntCC::Equal, actual_tid, cached_tid);
                    builder.ins().brif(tid_match, pic_hit, &[], pic_miss, &[]);
                    builder.seal_block(pic_hit);
                    builder.seal_block(pic_miss);

                    builder.switch_to_block(pic_hit);
                    let fn_off = builder
                        .ins()
                        .ishl_imm_s(slot_ptr, i64::from(emit.abi.ref_shift));
                    let fn_addr = builder.ins().iadd(pic_ptr, fn_off);
                    let fn_ptr = builder.ins().load(
                        emit.ptr_type,
                        MemFlagsData::trusted().with_readonly(true),
                        fn_addr,
                        emit.abi.call_ic_pic_fns,
                    );
                    builder
                        .ins()
                        .jump(fast_call_block, &[BlockArg::Value(fn_ptr)]);

                    builder.switch_to_block(pic_miss);
                    builder
                        .ins()
                        .brif(cached_tid, pic_next, &[], slow_block, &[]);
                    builder.seal_block(pic_next);

                    builder.switch_to_block(pic_next);
                    let next_slot = builder.ins().iadd_imm_s(slot_idx, 1);
                    let has_more = builder.ins().icmp_imm_u(
                        IntCC::UnsignedLessThan,
                        next_slot,
                        PIC_ENTRIES as i64,
                    );
                    builder.ins().brif(
                        has_more,
                        pic_loop,
                        &[BlockArg::Value(next_slot)],
                        slow_block,
                        &[],
                    );
                    builder.seal_block(pic_loop);
                } else {
                    let mut cur_probe = probe_entry;
                    for slot in 0..PIC_ENTRIES {
                        builder.switch_to_block(cur_probe);
                        let cached_tid = builder.ins().load(
                            types::I32,
                            MemFlagsData::trusted().with_readonly(true),
                            pic_ptr,
                            CallIcPic::tid_offset(slot),
                        );
                        let tid_match = builder.ins().icmp(IntCC::Equal, actual_tid, cached_tid);
                        let hit_load_block = mk_block(builder);
                        let miss_block = mk_block(builder);
                        builder
                            .ins()
                            .brif(tid_match, hit_load_block, &[], miss_block, &[]);
                        builder.seal_block(hit_load_block);
                        builder.seal_block(miss_block);

                        builder.switch_to_block(hit_load_block);
                        let fn_ptr = builder.ins().load(
                            emit.ptr_type,
                            MemFlagsData::trusted().with_readonly(true),
                            pic_ptr,
                            emit.abi.call_ic_pic_fn_offset(slot),
                        );
                        builder
                            .ins()
                            .jump(fast_call_block, &[BlockArg::Value(fn_ptr)]);

                        builder.switch_to_block(miss_block);
                        if slot + 1 < PIC_ENTRIES {
                            let next_probe = mk_block(builder);
                            builder
                                .ins()
                                .brif(cached_tid, next_probe, &[], slow_block, &[]);
                            builder.seal_block(next_probe);
                            cur_probe = next_probe;
                        } else {
                            builder.ins().jump(slow_block, &[]);
                        }
                    }
                }

                if let Some(mega_valid) = mega_valid {
                    // Lock-free inline contiguous open-addressed megamorphic dispatch (2-cycle hash +
                    // inline linear probe loop over `[mega_ptr + 16]` -> `call_indirect`, zero secondary
                    // pointer chase, zero false misses).
                    builder.switch_to_block(mega_valid);
                    let mega_ptr = builder.block_params(mega_valid)[0];
                    if known_actual_tid.is_none() {
                        emit.emit_null_check(builder, locals, refs, recv, bci)?;
                    }
                    let mega_tid = known_actual_tid.unwrap_or_else(|| {
                        builder.ins().load(
                            types::I32,
                            MemFlagsData::trusted().with_readonly(true),
                            recv,
                            emit.heap.type_id_offset as i32,
                        )
                    });
                    let mega_probe_init = mk_block(builder);
                    builder
                        .ins()
                        .brif(mega_tid, mega_probe_init, &[], slow_block, &[]);
                    builder.seal_block(mega_probe_init);

                    builder.switch_to_block(mega_probe_init);
                    let site_mega_profile_threshold =
                        emit.inliner.mega_profile_threshold().filter(|_| {
                            !emit.inliner.has_bundled_mega_callee()
                                || emit.inliner.is_partial_megamorphic_site(
                                    emit.declaring_class_ptr,
                                    emit.scope_id,
                                    bci,
                                )
                        });
                    let use_dense_only = compact_cold;
                    let use_dense_first = use_dense_only || site_mega_profile_threshold.is_none();
                    let hash_probe_start = if use_dense_first {
                        // Direct dense `type_id` lookup `[mega_ptr + 32 + ((tid - min_tid) << ref_shift)]`:
                        // 1 dependent load, zero hashing/collision probing. In `compact_cold` paths,
                        // skip the hash table completely (~50B total) and fall back to `slow_block`
                        // only on sparse/unseen types.
                        let dense_min = builder.ins().load(
                            types::I32,
                            MemFlagsData::trusted().with_readonly(true),
                            mega_ptr,
                            CallIcMega::DENSE_MIN_TID_OFFSET,
                        );
                        let dense_len = builder.ins().load(
                            types::I32,
                            MemFlagsData::trusted().with_readonly(true),
                            mega_ptr,
                            CallIcMega::DENSE_LEN_OFFSET,
                        );
                        let dense_idx = builder.ins().isub(mega_tid, dense_min);
                        let in_dense =
                            builder
                                .ins()
                                .icmp(IntCC::UnsignedLessThan, dense_idx, dense_len);
                        let dense_load_blk = mk_block(builder);
                        let miss_target = if use_dense_only {
                            slow_block
                        } else {
                            let hash_fallback = builder.create_block();
                            builder.set_cold_block(hash_fallback);
                            hash_fallback
                        };
                        builder
                            .ins()
                            .brif(in_dense, dense_load_blk, &[], miss_target, &[]);
                        builder.seal_block(dense_load_blk);
                        if !use_dense_only {
                            builder.seal_block(miss_target);
                        }

                        builder.switch_to_block(dense_load_blk);
                        let dense_idx_ptr = i32_to_ptr_unsigned(builder, emit.ptr_type, dense_idx);
                        let dense_off = builder
                            .ins()
                            .ishl_imm_s(dense_idx_ptr, i64::from(emit.abi.ref_shift));
                        let dense_slot = builder.ins().iadd(mega_ptr, dense_off);
                        let dense_fn = builder.ins().load(
                            emit.ptr_type,
                            MemFlagsData::trusted().with_readonly(true),
                            dense_slot,
                            CallIcMega::DENSE_PTRS_OFFSET,
                        );
                        builder.ins().brif(
                            dense_fn,
                            fast_call_block,
                            &[BlockArg::Value(dense_fn)],
                            slow_block,
                            &[],
                        );
                        (!use_dense_only).then_some(miss_target)
                    } else {
                        Some(mega_probe_init)
                    };
                    if let Some(hash_blk) = hash_probe_start {
                        if hash_blk != mega_probe_init {
                            builder.switch_to_block(hash_blk);
                        }
                        let mask32 = builder.ins().load(
                            types::I32,
                            MemFlagsData::trusted().with_readonly(true),
                            mega_ptr,
                            CallIcMega::MASK_OFFSET,
                        );
                        let hash_off = builder.ins().load(
                            emit.ptr_type,
                            MemFlagsData::trusted().with_readonly(true),
                            mega_ptr,
                            CallIcMega::HASH_OFFSET_OFFSET,
                        );
                        let entries_ptr = builder.ins().iadd(mega_ptr, hash_off);
                        let h1 = builder.ins().ushr_imm_s(mega_tid, 8);
                        let h = builder.ins().bxor(mega_tid, h1);
                        let idx0 = builder.ins().band(h, mask32);

                        let mega_hit = mk_block(builder);
                        builder.append_block_param(mega_hit, emit.ptr_type);
                        let mega_probe_loop = builder.create_block();
                        builder.set_cold_block(mega_probe_loop);
                        builder.append_block_param(mega_probe_loop, types::I32);

                        // Unrolled Probe #0: at <=25% load factor ~92% of megamorphic calls hit on the
                        // first slot, avoiding a loop header and block-param phi on the common path.
                        let idx0_ptr = i32_to_ptr_unsigned(builder, emit.ptr_type, idx0);
                        let off0 = builder.ins().ishl_imm_s(idx0_ptr, 4);
                        let slot0 = builder.ins().iadd(entries_ptr, off0);
                        let slot0_tid = builder.ins().load(
                            types::I32,
                            MemFlagsData::trusted().with_readonly(true),
                            slot0,
                            CallIcMegaEntry::TID_OFFSET,
                        );
                        let tid0_hit = builder.ins().icmp(IntCC::Equal, mega_tid, slot0_tid);
                        let mega_miss0 = builder.create_block();
                        builder.set_cold_block(mega_miss0);
                        builder.ins().brif(
                            tid0_hit,
                            mega_hit,
                            &[BlockArg::Value(slot0)],
                            mega_miss0,
                            &[],
                        );
                        builder.seal_block(mega_miss0);

                        builder.switch_to_block(mega_miss0);
                        let mega_next0 = builder.create_block();
                        builder.set_cold_block(mega_next0);
                        builder
                            .ins()
                            .brif(slot0_tid, mega_next0, &[], slow_block, &[]);
                        builder.seal_block(mega_next0);

                        builder.switch_to_block(mega_next0);
                        let idx1_raw = builder.ins().iadd_imm_s(idx0, 1);
                        let idx1 = builder.ins().band(idx1_raw, mask32);
                        builder
                            .ins()
                            .jump(mega_probe_loop, &[BlockArg::Value(idx1)]);

                        // Collision linear-probe loop (cold): probes slots 1.. until match or empty sentinel.
                        let mega_miss = builder.create_block();
                        builder.set_cold_block(mega_miss);
                        let mega_next = builder.create_block();
                        builder.set_cold_block(mega_next);

                        builder.switch_to_block(mega_probe_loop);
                        let cur_idx = builder.block_params(mega_probe_loop)[0];
                        let cur_idx_ptr = i32_to_ptr_unsigned(builder, emit.ptr_type, cur_idx);
                        let cur_off = builder.ins().ishl_imm_s(cur_idx_ptr, 4);
                        let cur_slot = builder.ins().iadd(entries_ptr, cur_off);
                        let probed_tid = builder.ins().load(
                            types::I32,
                            MemFlagsData::trusted().with_readonly(true),
                            cur_slot,
                            CallIcMegaEntry::TID_OFFSET,
                        );
                        let probed_hit = builder.ins().icmp(IntCC::Equal, mega_tid, probed_tid);
                        builder.ins().brif(
                            probed_hit,
                            mega_hit,
                            &[BlockArg::Value(cur_slot)],
                            mega_miss,
                            &[],
                        );
                        builder.seal_block(mega_hit);
                        builder.seal_block(mega_miss);

                        builder.switch_to_block(mega_miss);
                        builder
                            .ins()
                            .brif(probed_tid, mega_next, &[], slow_block, &[]);
                        builder.seal_block(mega_next);

                        builder.switch_to_block(mega_next);
                        let next_idx_raw = builder.ins().iadd_imm_s(cur_idx, 1);
                        let next_idx = builder.ins().band(next_idx_raw, mask32);
                        builder
                            .ins()
                            .jump(mega_probe_loop, &[BlockArg::Value(next_idx)]);
                        builder.seal_block(mega_probe_loop);

                        builder.switch_to_block(mega_hit);
                        let hit_slot = builder.block_params(mega_hit)[0];
                        // Profile per-receiver megamorphic frequency until final specialization disables it:
                        // Tier-1/Tier-2 promote at `MEGA_PROFILE_PROMOTE_THRESHOLD`; Tier-3a keeps lightweight
                        // profiling only on its `miss_block` at `MEGA_PROFILE_RESPECIALIZE_THRESHOLD` to
                        // detect workload phase shifts; final Tier-3b omits this counter completely.
                        if let Some(promote_threshold) = site_mega_profile_threshold {
                            let prev_hits = builder.ins().load(
                                types::I32,
                                MemFlagsData::trusted(),
                                hit_slot,
                                CallIcMegaEntry::HIT_COUNT_OFFSET,
                            );
                            let next_hits = builder.ins().iadd_imm_s(prev_hits, 1);
                            builder.ins().store(
                                MemFlagsData::trusted(),
                                next_hits,
                                hit_slot,
                                CallIcMegaEntry::HIT_COUNT_OFFSET,
                            );
                            // Fire at exactly `promote_threshold` and retry periodically every
                            // `retry_stride` hits so a deferred/cost-gated promotion never wedges.
                            let retry_stride = if promote_threshold.is_power_of_two() {
                                promote_threshold
                            } else {
                                262_144
                            };
                            let trigger_mask = (0x8000_0000u32 | (retry_stride - 1)) as i32;
                            let diff = builder
                                .ins()
                                .iadd_imm_s(next_hits, -i64::from(promote_threshold));
                            let masked = builder.ins().band_imm_s(diff, i64::from(trigger_mask));
                            let reached = builder.ins().icmp_imm_s(IntCC::Equal, masked, 0);
                            let signal_blk = builder.create_block();
                            builder.set_cold_block(signal_blk);
                            let after_signal = mk_block(builder);
                            builder
                                .ins()
                                .brif(reached, signal_blk, &[], after_signal, &[]);
                            builder.seal_block(signal_blk);

                            builder.switch_to_block(signal_blk);
                            let flag_ptr = builder.ins().iconst(
                                emit.ptr_type,
                                emit.ic_table.mega_profile_ready_ptr() as usize as i64,
                            );
                            let one = builder.ins().iconst(types::I32, 1);
                            builder
                                .ins()
                                .store(MemFlagsData::trusted(), one, flag_ptr, 0);
                            if emit.abi.is_wasm32 {
                                // Force the next cooperative loop entry/backedge to enter
                                // `jit_fast_safepoint_poll` promptly instead of waiting for a 1024+ trip loop.
                                let zero = builder.ins().iconst(types::I32, 0);
                                builder.ins().store(
                                    MemFlagsData::trusted(),
                                    zero,
                                    emit.ctx_ptr,
                                    emit.abi.ctx_coop_budget,
                                );
                            } else {
                                // On native, allocation-free steady-state loops may not hit a GC
                                // safepoint for seconds; invoke `safepoint_poll` once from this cold
                                // one-shot trigger block so background Tier-3/Tier-4 specialization
                                // enqueues immediately.
                                let leaf_prev = emit
                                    .shadow
                                    .spill_and_link(builder, locals, refs, ref_args, bci)?;
                                builder
                                    .ins()
                                    .call(emit.helpers.safepoint_poll, &[emit.ctx_ptr]);
                                emit.shadow.unlink_if_leaf(builder, leaf_prev);
                            }
                            builder.ins().jump(after_signal, &[]);
                            builder.seal_block(after_signal);

                            builder.switch_to_block(after_signal);
                        }
                        let hit_fn = builder.ins().load(
                            emit.ptr_type,
                            MemFlagsData::trusted().with_readonly(true),
                            hit_slot,
                            CallIcMegaEntry::FN_PTR_OFFSET,
                        );
                        builder
                            .ins()
                            .jump(fast_call_block, &[BlockArg::Value(hit_fn)]);
                    }
                }
                builder.seal_block(fast_call_block);

                builder.switch_to_block(fast_call_block);
                let target_fn_ptr = builder.block_params(fast_call_block)[0];
                let leaf_state = if is_leaf {
                    emit.spill_and_link_for_call(builder, locals, refs, ref_args, bci)?
                } else {
                    None
                };
                let ret = emit_direct_call_indirect(emit, builder, target_fn_ptr, raw_args)?;
                emit.shadow.unlink_for_call(builder, leaf_state);
                builder.ins().jump(post_call_exc, &[BlockArg::Value(ret)]);
            }
        }
        CallTarget::Special(_) => {
            let recv = recv_val.ok_or_else(|| InternalError("missing call receiver".to_owned()))?;
            let fn_addr = builder
                .ins()
                .iadd_imm_s(ic_ptr, i64::from(emit.abi.call_ic_fn_ptr));
            let fn_ptr = builder.ins().atomic_load(
                emit.ptr_type,
                MemFlagsData::trusted().with_volatile(true),
                fn_addr,
            );
            let direct_block = mk_block(builder);
            let check_noop = mk_block(builder);
            builder
                .ins()
                .brif(fn_ptr, direct_block, &[], check_noop, &[]);
            builder.seal_block(direct_block);
            builder.seal_block(check_noop);

            builder.switch_to_block(check_noop);
            let state = builder.ins().load(
                types::I32,
                MemFlagsData::trusted().with_volatile(true),
                ic_ptr,
                0,
            );
            let is_noop =
                builder
                    .ins()
                    .icmp_imm_s(IntCC::Equal, state, i64::from(CallIc::NOOP_INIT));
            let noop_block = mk_block(builder);
            builder
                .ins()
                .brif(is_noop, noop_block, &[], slow_block, &[]);
            builder.seal_block(noop_block);

            builder.switch_to_block(noop_block);
            emit.emit_null_check(builder, locals, refs, recv, bci)?;
            let zero = builder.ins().iconst(types::I64, 0);
            builder.ins().jump(done_block, &[BlockArg::Value(zero)]);

            builder.switch_to_block(direct_block);
            emit.emit_null_check(builder, locals, refs, recv, bci)?;
            let leaf_state = if is_leaf {
                emit.spill_and_link_for_call(builder, locals, refs, ref_args, bci)?
            } else {
                None
            };
            let ret = emit_direct_call_indirect(emit, builder, fn_ptr, raw_args)?;
            emit.shadow.unlink_for_call(builder, leaf_state);
            builder.ins().jump(post_call_exc, &[BlockArg::Value(ret)]);
        }
        CallTarget::Static(_) => {
            let fn_addr = builder
                .ins()
                .iadd_imm_s(ic_ptr, i64::from(emit.abi.call_ic_fn_ptr));
            let fn_ptr = builder.ins().atomic_load(
                emit.ptr_type,
                MemFlagsData::trusted().with_volatile(true),
                fn_addr,
            );
            let direct_block = mk_block(builder);
            builder
                .ins()
                .brif(fn_ptr, direct_block, &[], slow_block, &[]);
            builder.seal_block(direct_block);

            builder.switch_to_block(direct_block);
            let leaf_state = if is_leaf {
                emit.spill_and_link_for_call(builder, locals, refs, ref_args, bci)?
            } else {
                None
            };
            let ret = emit_direct_call_indirect(emit, builder, fn_ptr, raw_args)?;
            emit.shadow.unlink_for_call(builder, leaf_state);
            builder.ins().jump(post_call_exc, &[BlockArg::Value(ret)]);
        }
    }

    builder.seal_block(slow_block);
    builder.switch_to_block(slow_block);
    let slow_leaf_state = if is_leaf {
        emit.spill_and_link_for_call(builder, locals, refs, ref_args, bci)?
    } else {
        None
    };
    let slow_ret = emit_slow_invoke_raw(
        emit,
        builder,
        bci,
        target,
        ic_addr,
        raw_args,
        slow_leaf_state,
    );
    builder
        .ins()
        .jump(post_call_exc, &[BlockArg::Value(slow_ret)]);
    builder.seal_block(post_call_exc);
    builder.switch_to_block(post_call_exc);
    let call_ret = builder.block_params(post_call_exc)[0];
    emit.emit_pending_exception_check(builder, bci);
    builder.ins().jump(done_block, &[BlockArg::Value(call_ret)]);
    Ok(())
}

fn emit_slow_invoke_raw(
    emit: &EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    bci: usize,
    target: CallTarget,
    ic_addr: usize,
    raw_args: &[Value],
    leaf_call_state: Option<(Value, Value)>,
) -> Value {
    let (cp_idx, _, kind_code) = call_target_info(target);
    let ptr_type = builder.func.dfg.value_type(emit.ctx_ptr);
    let args_ptr = if let Some(slot) = emit.call_args_slot {
        debug_assert!(
            (builder.func.sized_stack_slots[slot].size as usize) >= raw_args.len() * 8,
            "call_args_slot too small ({} bytes) for {} arguments",
            builder.func.sized_stack_slots[slot].size,
            raw_args.len()
        );
        for (i, &arg) in raw_args.iter().enumerate() {
            builder
                .ins()
                .stack_store(ptr_type, arg, slot, (i * 8) as i32);
        }
        builder.ins().stack_addr(ptr_type, slot, 0)
    } else {
        builder.ins().iconst(ptr_type, 0)
    };
    let site_addr = emit
        .ic_table
        .alloc_invoke_slow_site(crate::fast::abi::InvokeSlowSite {
            bci: bci as i32,
            kind_code: kind_code as i32,
            cp_idx: i32::from(cp_idx),
            nargs: raw_args.len() as i32,
            class_ptr: emit.declaring_class_ptr,
            ic_ptr: ic_addr,
            ic_table_ptr: std::ptr::from_ref(emit.ic_table) as usize,
        });
    let site_ptr = builder.ins().iconst(ptr_type, site_addr as i64);
    let call = builder.ins().call(
        emit.helpers.invoke_slow,
        &[emit.ctx_ptr, site_ptr, args_ptr],
    );
    let slow_ret = builder.inst_results(call)[0];
    emit.shadow.unlink_for_call(builder, leaf_call_state);
    slow_ret
}

pub(super) fn emit_slow_invoke(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    bci: usize,
    target: CallTarget,
    ic_addr: usize,
    raw_args: &[Value],
    leaf_call_state: Option<(Value, Value)>,
) -> Value {
    let slow_ret = emit_slow_invoke_raw(
        emit,
        builder,
        bci,
        target,
        ic_addr,
        raw_args,
        leaf_call_state,
    );
    emit.emit_pending_exception_check(builder, bci);
    slow_ret
}

enum TidCheckItem {
    Single(u32, usize),
    Bitmask {
        base: u32,
        width: u32,
        mask: u64,
        target_idx: usize,
    },
}

/// Emits an O(1) `type_id` dispatch from `actual_tid` to `body_blocks` (or `default_blk`):
/// 1. For compact dense `type_id` spans (`span <= 512`, or `<= 2048` when `>= 32` targets), emits
///    a single `br_table(actual_tid - min_tid)` directly into `body_blocks` with **zero** hash
///    mixing and **zero** per-target `actual_tid == expected_tid` verification blocks (unsigned
///    underflow for `actual_tid < min_tid` wraps `>= span` into `br_table`'s default arm).
/// 2. For sparse large sites, falls back to [`build_tid_hash_table`] with O(1) hash + verify.
/// 3. For small polymorphic sites (`< 5` checks), emits a compact linear branch chain.
pub(super) fn emit_tid_dispatch(
    builder: &mut FunctionBuilder<'_>,
    actual_tid: Value,
    checks: &[(u32, usize)],
    body_blocks: &[Option<Block>],
    default_blk: Block,
    active_target_count: usize,
) -> Result<()> {
    if checks.is_empty() {
        builder.ins().jump(default_blk, &[]);
        return Ok(());
    }
    let use_table = checks.len() >= 8 || (checks.len() >= 5 && active_target_count >= 3);
    if use_table {
        let mut min_tid = u32::MAX;
        let mut max_tid = 0u32;
        for &(tid, _) in checks {
            min_tid = min_tid.min(tid);
            max_tid = max_tid.max(tid);
        }
        let span_u64 = u64::from(max_tid - min_tid) + 1;
        let max_dense_span: u64 = if checks.len() >= 32 {
            2048
        } else if active_target_count <= 2 {
            64
        } else {
            512
        };
        if span_u64 <= max_dense_span {
            let span = span_u64 as usize;
            let mut jt_blocks = vec![default_blk; span];
            for &(tid, target_idx) in checks {
                let target_blk = body_blocks[target_idx]
                    .ok_or_else(|| InternalError("missing guarded target block".to_owned()))?;
                jt_blocks[(tid - min_tid) as usize] = target_blk;
            }
            let idx_val = if min_tid == 0 {
                actual_tid
            } else {
                builder.ins().iadd_imm_s(actual_tid, -i64::from(min_tid))
            };
            let def_call = builder.func.dfg.block_call(default_blk, &[]);
            let jt_calls: Vec<BlockCall> = jt_blocks
                .into_iter()
                .map(|blk| builder.func.dfg.block_call(blk, &[]))
                .collect();
            let jt = builder.create_jump_table(JumpTableData::new(def_call, &jt_calls));
            builder.ins().br_table(idx_val, jt);
            return Ok(());
        }

        let (table_len, shift, slot_buckets) = build_tid_hash_table(checks);
        let mask = (table_len - 1) as i64;
        let mixed = if shift == 0 {
            actual_tid
        } else {
            let shifted = builder.ins().ushr_imm_s(actual_tid, i64::from(shift));
            builder.ins().bxor(actual_tid, shifted)
        };
        let slot_idx = builder.ins().band_imm_s(mixed, mask);
        let mut verify_blocks: Vec<(Block, Vec<(u32, usize)>)> = Vec::with_capacity(checks.len());
        let mut jt_blocks = vec![default_blk; table_len];
        for (slot, bucket) in slot_buckets.into_iter().enumerate() {
            if !bucket.is_empty() {
                let vblk = builder.create_block();
                jt_blocks[slot] = vblk;
                verify_blocks.push((vblk, bucket));
            }
        }
        let def_call = builder.func.dfg.block_call(default_blk, &[]);
        let jt_calls: Vec<BlockCall> = jt_blocks
            .into_iter()
            .map(|blk| builder.func.dfg.block_call(blk, &[]))
            .collect();
        let jt = builder.create_jump_table(JumpTableData::new(def_call, &jt_calls));
        builder.ins().br_table(slot_idx, jt);
        for (vblk, bucket) in verify_blocks {
            builder.seal_block(vblk);
            builder.switch_to_block(vblk);
            for (b_idx, &(expected_tid, target_idx)) in bucket.iter().enumerate() {
                let is_match =
                    builder
                        .ins()
                        .icmp_imm_s(IntCC::Equal, actual_tid, i64::from(expected_tid));
                let target_blk = body_blocks[target_idx]
                    .ok_or_else(|| InternalError("missing guarded target block".to_owned()))?;
                let next_blk = if b_idx + 1 < bucket.len() {
                    builder.create_block()
                } else {
                    default_blk
                };
                builder.ins().brif(is_match, target_blk, &[], next_blk, &[]);
                if b_idx + 1 < bucket.len() {
                    builder.seal_block(next_blk);
                    builder.switch_to_block(next_blk);
                }
            }
        }
        return Ok(());
    }

    // Coalesce consecutive runs of >= 3 `type_id` checks targeting the same `body_blocks[target]`
    // into compact 32-bit/64-bit bitmask range checks (`(tid - base) < width && ((mask >> diff) & 1)`),
    // reducing 3..64 clustered subclass branches to a single branchless bit test.
    let mut items: Vec<TidCheckItem> = Vec::with_capacity(checks.len());
    let mut run_start = 0usize;
    while run_start < checks.len() {
        let target_idx = checks[run_start].1;
        let mut run_end = run_start + 1;
        while run_end < checks.len() && checks[run_end].1 == target_idx {
            run_end += 1;
        }
        let run_len = run_end - run_start;
        if run_len >= 3 {
            let mut sorted_tids: Vec<u32> = checks[run_start..run_end]
                .iter()
                .map(|&(tid, _)| tid)
                .collect();
            sorted_tids.sort_unstable();
            sorted_tids.dedup();
            let mut clusters: Vec<Vec<u32>> = Vec::new();
            let mut ci = 0usize;
            while ci < sorted_tids.len() {
                let base = sorted_tids[ci];
                let mut cj = ci + 1;
                while cj < sorted_tids.len() && sorted_tids[cj] - base < 64 {
                    cj += 1;
                }
                clusters.push(sorted_tids[ci..cj].to_vec());
                ci = cj;
            }
            // Test largest clusters first; on ties prefer higher `type_id`s (classes linked during
            // steady-state execution ahead of early startup classes).
            clusters.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| b.last().cmp(&a.last())));
            for cluster in clusters {
                if cluster.len() >= 3 {
                    let base = cluster[0];
                    let span = cluster[cluster.len() - 1] - base;
                    let width = if span < 32 { 32 } else { 64 };
                    let mut mask = 0u64;
                    for &tid in &cluster {
                        mask |= 1u64 << (tid - base);
                    }
                    items.push(TidCheckItem::Bitmask {
                        base,
                        width,
                        mask,
                        target_idx,
                    });
                } else {
                    for tid in cluster {
                        items.push(TidCheckItem::Single(tid, target_idx));
                    }
                }
            }
        } else {
            for &(tid, tidx) in &checks[run_start..run_end] {
                items.push(TidCheckItem::Single(tid, tidx));
            }
        }
        run_start = run_end;
    }

    for (i_idx, item) in items.iter().enumerate() {
        let has_next = i_idx + 1 < items.len();
        let next_check = if has_next {
            builder.create_block()
        } else {
            default_blk
        };
        match *item {
            TidCheckItem::Single(expected_tid, target_idx) => {
                let is_match =
                    builder
                        .ins()
                        .icmp_imm_s(IntCC::Equal, actual_tid, i64::from(expected_tid));
                let target_blk = body_blocks[target_idx]
                    .ok_or_else(|| InternalError("missing guarded target block".to_owned()))?;
                builder
                    .ins()
                    .brif(is_match, target_blk, &[], next_check, &[]);
            }
            TidCheckItem::Bitmask {
                base,
                width,
                mask,
                target_idx,
            } => {
                let target_blk = body_blocks[target_idx]
                    .ok_or_else(|| InternalError("missing guarded target block".to_owned()))?;
                let diff = if base == 0 {
                    actual_tid
                } else {
                    builder.ins().iadd_imm_s(actual_tid, -i64::from(base))
                };
                let in_range =
                    builder
                        .ins()
                        .icmp_imm_u(IntCC::UnsignedLessThan, diff, i64::from(width));
                let bit_check_blk = builder.create_block();
                builder
                    .ins()
                    .brif(in_range, bit_check_blk, &[], next_check, &[]);
                builder.seal_block(bit_check_blk);
                builder.switch_to_block(bit_check_blk);
                let bit = if width == 32 {
                    let mask_v = builder.ins().iconst(types::I32, i64::from(mask as i32));
                    let shifted = builder.ins().ushr(mask_v, diff);
                    builder.ins().band_imm_s(shifted, 1)
                } else {
                    let diff64 = builder.ins().uextend(types::I64, diff);
                    let mask_v = builder.ins().iconst(types::I64, mask as i64);
                    let shifted = builder.ins().ushr(mask_v, diff64);
                    builder.ins().band_imm_s(shifted, 1)
                };
                builder.ins().brif(bit, target_blk, &[], next_check, &[]);
            }
        }
        if has_next {
            builder.seal_block(next_check);
            builder.switch_to_block(next_check);
        }
    }
    Ok(())
}

/// Builds a compact power-of-2 O(1) hash table `(tid ^ (tid >> shift)) & (len - 1)` mapping all
/// `(expected_tid, target_idx)` pairs in `checks` to jump-table buckets. Prefers a zero-collision
/// perfect hash (`max_bucket == 1`) up to 512 slots, and otherwise picks the minimum-collision
/// `(table_len, shift)` so large N-way dispatch sites always stay O(1) instead of degrading to
/// linear branch chains.
pub(crate) fn build_tid_hash_table(
    checks: &[(u32, usize)],
) -> (usize, u32, Vec<Vec<(u32, usize)>>) {
    let min_len = checks.len().next_power_of_two().max(8);
    // 1. Try collision-free perfect hash up to 512 slots (keeps the jump table <= 2 KiB in L1d).
    let max_perfect_len = 512usize;
    let mut table_len = min_len;
    while table_len <= max_perfect_len {
        let mask = (table_len - 1) as u32;
        for shift in 0..16u32 {
            let mut slots: Vec<Option<(u32, usize)>> = vec![None; table_len];
            let mut ok = true;
            for &(tid, target_idx) in checks {
                let h = if shift == 0 {
                    tid & mask
                } else {
                    (tid ^ (tid >> shift)) & mask
                } as usize;
                if slots[h].is_some() {
                    ok = false;
                    break;
                }
                slots[h] = Some((tid, target_idx));
            }
            if ok {
                let buckets = slots
                    .into_iter()
                    .map(|opt| opt.map_or_else(Vec::new, |e| vec![e]))
                    .collect();
                return (table_len, shift, buckets);
            }
        }
        table_len *= 2;
    }

    // 2. Fallback: guaranteed compact bucketed O(1) hash table (256 or 512 slots) picking the
    //    shift with minimum maximum bucket depth and fewest colliding entries.
    let fallback_len = (checks.len().saturating_mul(4))
        .next_power_of_two()
        .clamp(64, 512);
    let mask = (fallback_len - 1) as u32;
    let mut best_score = (usize::MAX, usize::MAX);
    let mut best_shift = 0u32;
    let mut best_buckets: Vec<Vec<(u32, usize)>> = Vec::new();
    for shift in 0..16u32 {
        let mut buckets: Vec<Vec<(u32, usize)>> = vec![Vec::new(); fallback_len];
        for &(tid, target_idx) in checks {
            let h = if shift == 0 {
                tid & mask
            } else {
                (tid ^ (tid >> shift)) & mask
            } as usize;
            buckets[h].push((tid, target_idx));
        }
        let max_depth = buckets.iter().map(Vec::len).max().unwrap_or(0);
        let extra_cmps: usize = buckets.iter().map(|b| b.len().saturating_sub(1)).sum();
        let score = (max_depth, extra_cmps);
        if score < best_score {
            best_score = score;
            best_shift = shift;
            best_buckets = buckets;
            if max_depth <= 1 {
                break;
            }
        }
    }
    (fallback_len, best_shift, best_buckets)
}
