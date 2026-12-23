//! Inline thin-lock `monitorenter` / `monitorexit` Cranelift IR emitters.

use super::{i32_to_ptr_unsigned, ptr_to_i64};
use crate::Result;
use crate::fast::abi::{AbiLayout, FastJitContext, FlatHeapAbi, header_bits};
use cranelift::codegen::ir::{FuncRef, MemFlagsData};
use cranelift::prelude::*;

/// Emits an inline uncontended thin-lock monitor acquisition (`00 -> 01` CAS on
/// `ObjectHeader::mark_word[12..14]` plus single-slot re-entrancy on `FastJitContext`), falling
/// back to `monitorenter_helper` only on nested distinct locks, contention, or inflated monitors.
///
/// The caller must guarantee `obj != 0`. On return, `builder` is positioned in the post-acquire
/// continuation block.
pub(super) fn emit_inline_thin_monitorenter(
    builder: &mut FunctionBuilder<'_>,
    ctx_ptr: Value,
    heap: FlatHeapAbi,
    obj: Value,
    bci: usize,
    monitorenter_helper: FuncRef,
    emit_slow_spill: impl FnOnce(&mut FunctionBuilder<'_>) -> Result<()>,
    emit_slow_after_call: impl FnOnce(&mut FunctionBuilder<'_>, Block),
) -> Result<()> {
    let ptr_type = builder.func.dfg.value_type(ctx_ptr);
    let abi = AbiLayout::for_ptr_type(ptr_type);
    let obj64 = ptr_to_i64(builder, ptr_type, obj);

    if abi.is_wasm32 {
        // Single-threaded cooperative `wasm32` fast path: no concurrent OS threads can race on
        // `ObjectHeader::mark_word` between the lock-bit check and write, and `LOCK_MASK`
        // (`0x3000`) lives in the low 32 bits of the little-endian mark word. Combine the 99.9%
        // uncontended non-nested case into a single branch (`cur_obj == 0 && (mw32 & LOCK_MASK) == 0`)
        // while preserving full inline re-entrancy and cooperative-thread contention fallback.
        let fast_acquire_block = builder.create_block();
        let non_fast_block = builder.create_block();
        let reenter_block = builder.create_block();
        let slow_block = builder.create_block();
        builder.set_cold_block(non_fast_block);
        builder.set_cold_block(reenter_block);
        builder.set_cold_block(slow_block);
        let done_block = builder.create_block();

        let cur_obj = builder.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            ctx_ptr,
            abi.ctx_thin_lock_obj,
        );
        let mw32 = builder.ins().load(
            types::I32,
            MemFlagsData::trusted(),
            obj,
            heap.mark_word_offset as i32,
        );
        let lock_bits = builder
            .ins()
            .band_imm_s(mw32, header_bits::LOCK_MASK as i64);
        let cur_zero = builder.ins().icmp_imm_u(IntCC::Equal, cur_obj, 0);
        let unlocked = builder.ins().icmp_imm_u(IntCC::Equal, lock_bits, 0);
        let fast_ok = builder.ins().band(cur_zero, unlocked);
        builder
            .ins()
            .brif(fast_ok, fast_acquire_block, &[], non_fast_block, &[]);

        builder.switch_to_block(fast_acquire_block);
        let locked_mw32 = builder
            .ins()
            .bor_imm_s(mw32, header_bits::THIN_LOCK_BIT as i64);
        builder.ins().store(
            MemFlagsData::trusted(),
            locked_mw32,
            obj,
            heap.mark_word_offset as i32,
        );
        builder.ins().store(
            MemFlagsData::trusted(),
            obj64,
            ctx_ptr,
            abi.ctx_thin_lock_obj,
        );
        let one = builder.ins().iconst(types::I32, 1);
        builder.ins().store(
            MemFlagsData::trusted(),
            one,
            ctx_ptr,
            abi.ctx_thin_lock_depth,
        );
        builder.ins().jump(done_block, &[]);

        builder.switch_to_block(non_fast_block);
        let is_same = builder.ins().icmp(IntCC::Equal, cur_obj, obj64);
        let depth = builder.ins().load(
            types::I32,
            MemFlagsData::trusted(),
            ctx_ptr,
            abi.ctx_thin_lock_depth,
        );
        let not_max = builder
            .ins()
            .icmp_imm_u(IntCC::NotEqual, depth, i64::from(u32::MAX));
        let can_reenter = builder.ins().band(is_same, not_max);
        builder
            .ins()
            .brif(can_reenter, reenter_block, &[], slow_block, &[]);

        builder.switch_to_block(reenter_block);
        let next_depth = builder.ins().iadd_imm_s(depth, 1);
        builder.ins().store(
            MemFlagsData::trusted(),
            next_depth,
            ctx_ptr,
            abi.ctx_thin_lock_depth,
        );
        builder.ins().jump(done_block, &[]);

        builder.switch_to_block(slow_block);
        emit_slow_spill(builder)?;
        let bci_v = builder.ins().iconst(types::I32, bci as i64);
        builder
            .ins()
            .call(monitorenter_helper, &[ctx_ptr, bci_v, obj64]);
        emit_slow_after_call(builder, done_block);

        builder.switch_to_block(done_block);
        return Ok(());
    }

    // Native 64-bit biased + thin-lock fast path:
    // 1. Common case (uncontended lock already biased to this thread with `thin_lock_obj == 0`):
    //    one plain mark-word load + mask + compare + two thread-local stores (ZERO `atomic_cas`,
    //    ZERO writes to `ObjectHeader`).
    // 2. Cold non-fast path handles re-entrancy, nested biased push, first-time bias/thin CAS on
    //    an unlocked (`00`) header, and slow helper fallback for contended/inflated locks.
    let biased_fast_block = builder.create_block();
    let non_fast_block = builder.create_block();
    let reenter_block = builder.create_block();
    let inc_block = builder.create_block();
    let try_fresh_block = builder.create_block();
    let check_nested_block = builder.create_block();
    let check_biased_nested_block = builder.create_block();
    let cas_check_block = builder.create_block();
    let cas_block = builder.create_block();
    let acquire_done_block = builder.create_block();
    let push_prev_block = builder.create_block();
    let store_top_block = builder.create_block();
    let slow_block = builder.create_block();
    builder.set_cold_block(non_fast_block);
    builder.set_cold_block(reenter_block);
    builder.set_cold_block(inc_block);
    builder.set_cold_block(try_fresh_block);
    builder.set_cold_block(check_nested_block);
    builder.set_cold_block(check_biased_nested_block);
    builder.set_cold_block(cas_check_block);
    builder.set_cold_block(cas_block);
    builder.set_cold_block(acquire_done_block);
    builder.set_cold_block(push_prev_block);
    builder.set_cold_block(store_top_block);
    builder.set_cold_block(slow_block);
    let done_block = builder.create_block();

    let mw_addr = if heap.mark_word_offset == 0 {
        obj
    } else {
        builder
            .ins()
            .iadd_imm_s(obj, i64::from(heap.mark_word_offset))
    };
    let mw = builder
        .ins()
        .atomic_load(types::I64, MemFlagsData::trusted(), mw_addr);
    let bias_pat = builder.ins().load(
        types::I64,
        MemFlagsData::trusted().with_readonly(true),
        ctx_ptr,
        abi.ctx_bias_mark_pattern,
    );
    let cur_obj = builder.ins().load(
        types::I64,
        MemFlagsData::trusted(),
        ctx_ptr,
        abi.ctx_thin_lock_obj,
    );
    let bias_mask = builder
        .ins()
        .iconst(types::I64, header_bits::BIAS_CHECK_MASK as i64);
    let mw_bias_bits = builder.ins().band(mw, bias_mask);
    let bias_enabled = builder.ins().icmp_imm_u(IntCC::NotEqual, bias_pat, 0);
    let bias_matches = builder.ins().icmp(IntCC::Equal, mw_bias_bits, bias_pat);
    let is_biased_to_me = builder.ins().band(bias_enabled, bias_matches);
    let cur_zero = builder.ins().icmp_imm_u(IntCC::Equal, cur_obj, 0);
    let fast_biased_ok = builder.ins().band(is_biased_to_me, cur_zero);
    builder
        .ins()
        .brif(fast_biased_ok, biased_fast_block, &[], non_fast_block, &[]);

    builder.switch_to_block(biased_fast_block);
    builder.ins().store(
        MemFlagsData::trusted(),
        obj64,
        ctx_ptr,
        abi.ctx_thin_lock_obj,
    );
    let fast_one = builder.ins().iconst(types::I32, 1);
    builder.ins().store(
        MemFlagsData::trusted(),
        fast_one,
        ctx_ptr,
        abi.ctx_thin_lock_depth,
    );
    builder.ins().jump(done_block, &[]);

    builder.switch_to_block(non_fast_block);
    let is_same = builder.ins().icmp(IntCC::Equal, cur_obj, obj64);
    builder
        .ins()
        .brif(is_same, reenter_block, &[], try_fresh_block, &[]);

    builder.switch_to_block(reenter_block);
    let depth = builder.ins().load(
        types::I32,
        MemFlagsData::trusted(),
        ctx_ptr,
        abi.ctx_thin_lock_depth,
    );
    let not_max = builder
        .ins()
        .icmp_imm_u(IntCC::NotEqual, depth, i64::from(u32::MAX));
    builder.ins().brif(not_max, inc_block, &[], slow_block, &[]);

    builder.switch_to_block(inc_block);
    let next_depth = builder.ins().iadd_imm_s(depth, 1);
    builder.ins().store(
        MemFlagsData::trusted(),
        next_depth,
        ctx_ptr,
        abi.ctx_thin_lock_depth,
    );
    builder.ins().jump(done_block, &[]);

    builder.switch_to_block(try_fresh_block);
    builder
        .ins()
        .brif(cur_obj, check_nested_block, &[], cas_check_block, &[]);

    // Nested distinct lock: allow inline push onto `thin_lock_prev_*` while capacity remains.
    // If `obj` is already held deeper in `thin_lock_prev_*`, fall back to `slow_block` so
    // re-entrancy increments its existing slot instead of pushing a duplicate entry.
    builder.switch_to_block(check_nested_block);
    let nested_prev_len = builder.ins().load(
        types::I32,
        MemFlagsData::trusted(),
        ctx_ptr,
        abi.ctx_thin_lock_prev_len,
    );
    let has_prev_space = builder.ins().icmp_imm_u(
        IntCC::UnsignedLessThan,
        nested_prev_len,
        FastJitContext::THIN_LOCK_PREV_SLOTS as i64,
    );
    builder.ins().brif(
        has_prev_space,
        check_biased_nested_block,
        &[],
        slow_block,
        &[],
    );

    // If `obj` is biased to us and `prev_len == 0` (meaning ONLY `cur_obj != obj` is held and
    // nothing is deeper in `thin_lock_prev_*`), we can push nested biased lock with zero CAS!
    builder.switch_to_block(check_biased_nested_block);
    let prev_empty = builder.ins().icmp_imm_u(IntCC::Equal, nested_prev_len, 0);
    let fast_nested_biased = builder.ins().band(is_biased_to_me, prev_empty);
    builder.ins().brif(
        fast_nested_biased,
        push_prev_block,
        &[],
        cas_check_block,
        &[],
    );

    builder.switch_to_block(cas_check_block);
    // Require BOTH `LOCK_MASK == 0` and `BIAS_OWNER_MASK == 0` (`mw_bias_bits == 0`) so
    // `mw | acquire_bits` can never OR our `bias_pat` onto a non-zero owner ID.
    builder
        .ins()
        .brif(mw_bias_bits, slow_block, &[], cas_block, &[]);

    builder.switch_to_block(cas_block);
    let thin_bit = builder
        .ins()
        .iconst(types::I64, header_bits::THIN_LOCK_BIT as i64);
    let acquire_bits = builder.ins().select(bias_enabled, bias_pat, thin_bit);
    let desired = builder.ins().bor(mw, acquire_bits);
    let actual = builder
        .ins()
        .atomic_cas(MemFlagsData::trusted(), mw_addr, mw, desired);
    let won = builder.ins().icmp(IntCC::Equal, actual, mw);
    builder
        .ins()
        .brif(won, acquire_done_block, &[], slow_block, &[]);

    builder.switch_to_block(acquire_done_block);
    builder
        .ins()
        .brif(cur_obj, push_prev_block, &[], store_top_block, &[]);

    builder.switch_to_block(push_prev_block);
    let push_len = builder.ins().load(
        types::I32,
        MemFlagsData::trusted(),
        ctx_ptr,
        abi.ctx_thin_lock_prev_len,
    );
    let cur_depth = builder.ins().load(
        types::I32,
        MemFlagsData::trusted(),
        ctx_ptr,
        abi.ctx_thin_lock_depth,
    );
    let push_len_ptr = i32_to_ptr_unsigned(builder, ptr_type, push_len);
    let obj_off = builder.ins().ishl_imm_s(push_len_ptr, 3);
    let obj_base = builder
        .ins()
        .iadd_imm_s(ctx_ptr, i64::from(abi.ctx_thin_lock_prev_objs));
    let obj_slot = builder.ins().iadd(obj_base, obj_off);
    builder
        .ins()
        .store(MemFlagsData::trusted(), cur_obj, obj_slot, 0);
    let depth_off = builder.ins().ishl_imm_s(push_len_ptr, 2);
    let depth_base = builder
        .ins()
        .iadd_imm_s(ctx_ptr, i64::from(abi.ctx_thin_lock_prev_depths));
    let depth_slot = builder.ins().iadd(depth_base, depth_off);
    builder
        .ins()
        .store(MemFlagsData::trusted(), cur_depth, depth_slot, 0);
    let next_len = builder.ins().iadd_imm_s(push_len, 1);
    builder.ins().store(
        MemFlagsData::trusted(),
        next_len,
        ctx_ptr,
        abi.ctx_thin_lock_prev_len,
    );
    builder.ins().jump(store_top_block, &[]);

    builder.switch_to_block(store_top_block);
    builder.ins().store(
        MemFlagsData::trusted(),
        obj64,
        ctx_ptr,
        abi.ctx_thin_lock_obj,
    );
    let one = builder.ins().iconst(types::I32, 1);
    builder.ins().store(
        MemFlagsData::trusted(),
        one,
        ctx_ptr,
        abi.ctx_thin_lock_depth,
    );
    builder.ins().jump(done_block, &[]);

    builder.switch_to_block(slow_block);
    emit_slow_spill(builder)?;
    let bci_v = builder.ins().iconst(types::I32, bci as i64);
    builder
        .ins()
        .call(monitorenter_helper, &[ctx_ptr, bci_v, obj64]);
    emit_slow_after_call(builder, done_block);

    builder.switch_to_block(done_block);
    Ok(())
}

/// Emits an inline uncontended biased/thin-lock monitor release, falling back to
/// `monitorexit_helper` only for inflated, contended (`11`), non-LIFO, or unbalanced monitors.
///
/// The caller must guarantee `obj != 0`. On return, `builder` is positioned in the post-release
/// continuation block.
pub(super) fn emit_inline_thin_monitorexit(
    builder: &mut FunctionBuilder<'_>,
    ctx_ptr: Value,
    heap: FlatHeapAbi,
    obj: Value,
    bci: usize,
    monitorexit_helper: FuncRef,
    emit_slow_spill: impl FnOnce(&mut FunctionBuilder<'_>) -> Result<()>,
    emit_slow_after_call: impl FnOnce(&mut FunctionBuilder<'_>, Block),
) -> Result<()> {
    let ptr_type = builder.func.dfg.value_type(ctx_ptr);
    let abi = AbiLayout::for_ptr_type(ptr_type);
    let obj64 = ptr_to_i64(builder, ptr_type, obj);

    if abi.is_wasm32 {
        // Single-threaded cooperative `wasm32` fast path: combine unnested thin-lock release into
        // one branch with a direct 32-bit mark-word store (no redundant `atomic_cas`), preserving
        // inline re-entrant depth decrement and full slow-path fallback for nested/inflated/unbalanced.
        let fast_release_block = builder.create_block();
        let non_fast_block = builder.create_block();
        let dec_block = builder.create_block();
        let slow_block = builder.create_block();
        builder.set_cold_block(non_fast_block);
        builder.set_cold_block(dec_block);
        builder.set_cold_block(slow_block);
        let done_block = builder.create_block();

        let cur_obj = builder.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            ctx_ptr,
            abi.ctx_thin_lock_obj,
        );
        let depth = builder.ins().load(
            types::I32,
            MemFlagsData::trusted(),
            ctx_ptr,
            abi.ctx_thin_lock_depth,
        );
        let prev_len = builder.ins().load(
            types::I32,
            MemFlagsData::trusted(),
            ctx_ptr,
            abi.ctx_thin_lock_prev_len,
        );
        let mw32 = builder.ins().load(
            types::I32,
            MemFlagsData::trusted(),
            obj,
            heap.mark_word_offset as i32,
        );
        let is_same = builder.ins().icmp(IntCC::Equal, cur_obj, obj64);
        let depth_one = builder.ins().icmp_imm_u(IntCC::Equal, depth, 1);
        let no_prev = builder.ins().icmp_imm_u(IntCC::Equal, prev_len, 0);
        let lock_bits = builder
            .ins()
            .band_imm_s(mw32, header_bits::LOCK_MASK as i64);
        let is_thin =
            builder
                .ins()
                .icmp_imm_u(IntCC::Equal, lock_bits, header_bits::THIN_LOCK_BIT as i64);
        let ok1 = builder.ins().band(is_same, depth_one);
        let ok2 = builder.ins().band(no_prev, is_thin);
        let fast_ok = builder.ins().band(ok1, ok2);
        builder
            .ins()
            .brif(fast_ok, fast_release_block, &[], non_fast_block, &[]);

        builder.switch_to_block(fast_release_block);
        let unlocked_mw32 = builder
            .ins()
            .band_imm_s(mw32, i64::from(!(header_bits::LOCK_MASK as i32)));
        builder.ins().store(
            MemFlagsData::trusted(),
            unlocked_mw32,
            obj,
            heap.mark_word_offset as i32,
        );
        let zero64 = builder.ins().iconst(types::I64, 0);
        builder.ins().store(
            MemFlagsData::trusted(),
            zero64,
            ctx_ptr,
            abi.ctx_thin_lock_obj,
        );
        let zero32 = builder.ins().iconst(types::I32, 0);
        builder.ins().store(
            MemFlagsData::trusted(),
            zero32,
            ctx_ptr,
            abi.ctx_thin_lock_depth,
        );
        builder.ins().jump(done_block, &[]);

        builder.switch_to_block(non_fast_block);
        let is_reentrant = builder
            .ins()
            .icmp_imm_u(IntCC::UnsignedGreaterThan, depth, 1);
        let can_dec = builder.ins().band(is_same, is_reentrant);
        builder.ins().brif(can_dec, dec_block, &[], slow_block, &[]);

        builder.switch_to_block(dec_block);
        let dec_depth = builder.ins().iadd_imm_s(depth, -1);
        builder.ins().store(
            MemFlagsData::trusted(),
            dec_depth,
            ctx_ptr,
            abi.ctx_thin_lock_depth,
        );
        builder.ins().jump(done_block, &[]);

        builder.switch_to_block(slow_block);
        emit_slow_spill(builder)?;
        let bci_v = builder.ins().iconst(types::I32, bci as i64);
        builder
            .ins()
            .call(monitorexit_helper, &[ctx_ptr, bci_v, obj64]);
        emit_slow_after_call(builder, done_block);

        builder.switch_to_block(done_block);
        return Ok(());
    }

    // Native 64-bit biased + thin-lock release:
    // 1. Common case (`thin_lock_obj == obj && depth == 1 && prev_len == 0 && biased_to_me`):
    //    clears thread-local `thin_lock_obj`/`thin_lock_depth` with ZERO `atomic_cas` and ZERO
    //    writes to `ObjectHeader::mark_word`.
    // 2. Cold path handles re-entrant depth decrement, nested biased pop, unbiased thin-lock
    //    `01 -> 00` CAS release, and slow helper fallback for contended/inflated/non-LIFO exits.
    let biased_fast_exit_block = builder.create_block();
    let non_fast_block = builder.create_block();
    let check_depth_block = builder.create_block();
    let dec_block = builder.create_block();
    let release_check_block = builder.create_block();
    let check_unbiased_thin_block = builder.create_block();
    let cas_release_block = builder.create_block();
    let clear_slot_block = builder.create_block();
    let pop_prev_block = builder.create_block();
    let empty_slot_block = builder.create_block();
    let slow_block = builder.create_block();
    builder.set_cold_block(non_fast_block);
    builder.set_cold_block(check_depth_block);
    builder.set_cold_block(dec_block);
    builder.set_cold_block(release_check_block);
    builder.set_cold_block(check_unbiased_thin_block);
    builder.set_cold_block(cas_release_block);
    builder.set_cold_block(clear_slot_block);
    builder.set_cold_block(pop_prev_block);
    builder.set_cold_block(empty_slot_block);
    builder.set_cold_block(slow_block);
    let done_block = builder.create_block();

    let cur_obj = builder.ins().load(
        types::I64,
        MemFlagsData::trusted(),
        ctx_ptr,
        abi.ctx_thin_lock_obj,
    );
    let depth = builder.ins().load(
        types::I32,
        MemFlagsData::trusted(),
        ctx_ptr,
        abi.ctx_thin_lock_depth,
    );
    let prev_len = builder.ins().load(
        types::I32,
        MemFlagsData::trusted(),
        ctx_ptr,
        abi.ctx_thin_lock_prev_len,
    );
    let mw_addr = if heap.mark_word_offset == 0 {
        obj
    } else {
        builder
            .ins()
            .iadd_imm_s(obj, i64::from(heap.mark_word_offset))
    };
    let mw = builder
        .ins()
        .atomic_load(types::I64, MemFlagsData::trusted(), mw_addr);
    let bias_pat = builder.ins().load(
        types::I64,
        MemFlagsData::trusted().with_readonly(true),
        ctx_ptr,
        abi.ctx_bias_mark_pattern,
    );
    let bias_mask = builder
        .ins()
        .iconst(types::I64, header_bits::BIAS_CHECK_MASK as i64);
    let mw_bias_bits = builder.ins().band(mw, bias_mask);
    let bias_enabled = builder.ins().icmp_imm_u(IntCC::NotEqual, bias_pat, 0);
    let bias_matches = builder.ins().icmp(IntCC::Equal, mw_bias_bits, bias_pat);
    let is_biased_to_me = builder.ins().band(bias_enabled, bias_matches);
    let is_same = builder.ins().icmp(IntCC::Equal, cur_obj, obj64);
    let depth_one = builder.ins().icmp_imm_u(IntCC::Equal, depth, 1);
    let no_prev = builder.ins().icmp_imm_u(IntCC::Equal, prev_len, 0);
    let ok1 = builder.ins().band(is_same, depth_one);
    let ok2 = builder.ins().band(no_prev, is_biased_to_me);
    let fast_biased_exit = builder.ins().band(ok1, ok2);
    builder.ins().brif(
        fast_biased_exit,
        biased_fast_exit_block,
        &[],
        non_fast_block,
        &[],
    );

    builder.switch_to_block(biased_fast_exit_block);
    let fast_zero64 = builder.ins().iconst(types::I64, 0);
    builder.ins().store(
        MemFlagsData::trusted(),
        fast_zero64,
        ctx_ptr,
        abi.ctx_thin_lock_obj,
    );
    let fast_zero32 = builder.ins().iconst(types::I32, 0);
    builder.ins().store(
        MemFlagsData::trusted(),
        fast_zero32,
        ctx_ptr,
        abi.ctx_thin_lock_depth,
    );
    builder.ins().jump(done_block, &[]);

    builder.switch_to_block(non_fast_block);
    builder
        .ins()
        .brif(is_same, check_depth_block, &[], slow_block, &[]);

    builder.switch_to_block(check_depth_block);
    let is_reentrant = builder
        .ins()
        .icmp_imm_u(IntCC::UnsignedGreaterThan, depth, 1);
    builder
        .ins()
        .brif(is_reentrant, dec_block, &[], release_check_block, &[]);

    builder.switch_to_block(dec_block);
    let dec_depth = builder.ins().iadd_imm_s(depth, -1);
    builder.ins().store(
        MemFlagsData::trusted(),
        dec_depth,
        ctx_ptr,
        abi.ctx_thin_lock_depth,
    );
    builder.ins().jump(done_block, &[]);

    builder.switch_to_block(release_check_block);
    builder.ins().brif(
        is_biased_to_me,
        clear_slot_block,
        &[],
        check_unbiased_thin_block,
        &[],
    );

    builder.switch_to_block(check_unbiased_thin_block);
    let can_cas_release = builder.ins().icmp_imm_u(
        IntCC::Equal,
        mw_bias_bits,
        header_bits::THIN_LOCK_BIT as i64,
    );
    builder
        .ins()
        .brif(can_cas_release, cas_release_block, &[], slow_block, &[]);

    builder.switch_to_block(cas_release_block);
    let unlocked = builder
        .ins()
        .band_imm_s(mw, !(header_bits::LOCK_MASK as i64));
    let actual = builder
        .ins()
        .atomic_cas(MemFlagsData::trusted(), mw_addr, mw, unlocked);
    let won = builder.ins().icmp(IntCC::Equal, actual, mw);
    builder
        .ins()
        .brif(won, clear_slot_block, &[], slow_block, &[]);

    builder.switch_to_block(clear_slot_block);
    builder
        .ins()
        .brif(prev_len, pop_prev_block, &[], empty_slot_block, &[]);

    builder.switch_to_block(pop_prev_block);
    let new_len = builder.ins().iadd_imm_s(prev_len, -1);
    builder.ins().store(
        MemFlagsData::trusted(),
        new_len,
        ctx_ptr,
        abi.ctx_thin_lock_prev_len,
    );
    let new_len_ptr = i32_to_ptr_unsigned(builder, ptr_type, new_len);
    let pop_obj_off = builder.ins().ishl_imm_s(new_len_ptr, 3);
    let pop_obj_base = builder
        .ins()
        .iadd_imm_s(ctx_ptr, i64::from(abi.ctx_thin_lock_prev_objs));
    let pop_obj_slot = builder.ins().iadd(pop_obj_base, pop_obj_off);
    let pop_obj = builder
        .ins()
        .load(types::I64, MemFlagsData::trusted(), pop_obj_slot, 0);
    let pop_depth_off = builder.ins().ishl_imm_s(new_len_ptr, 2);
    let pop_depth_base = builder
        .ins()
        .iadd_imm_s(ctx_ptr, i64::from(abi.ctx_thin_lock_prev_depths));
    let pop_depth_slot = builder.ins().iadd(pop_depth_base, pop_depth_off);
    let pop_depth = builder
        .ins()
        .load(types::I32, MemFlagsData::trusted(), pop_depth_slot, 0);
    builder.ins().store(
        MemFlagsData::trusted(),
        pop_obj,
        ctx_ptr,
        abi.ctx_thin_lock_obj,
    );
    builder.ins().store(
        MemFlagsData::trusted(),
        pop_depth,
        ctx_ptr,
        abi.ctx_thin_lock_depth,
    );
    builder.ins().jump(done_block, &[]);

    builder.switch_to_block(empty_slot_block);
    let zero64 = builder.ins().iconst(types::I64, 0);
    builder.ins().store(
        MemFlagsData::trusted(),
        zero64,
        ctx_ptr,
        abi.ctx_thin_lock_obj,
    );
    let zero32 = builder.ins().iconst(types::I32, 0);
    builder.ins().store(
        MemFlagsData::trusted(),
        zero32,
        ctx_ptr,
        abi.ctx_thin_lock_depth,
    );
    builder.ins().jump(done_block, &[]);

    builder.switch_to_block(slow_block);
    emit_slow_spill(builder)?;
    let bci_v = builder.ins().iconst(types::I32, bci as i64);
    builder
        .ins()
        .call(monitorexit_helper, &[ctx_ptr, bci_v, obj64]);
    emit_slow_after_call(builder, done_block);

    builder.switch_to_block(done_block);
    Ok(())
}
