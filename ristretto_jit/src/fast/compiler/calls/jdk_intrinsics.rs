//! General-purpose inline Cranelift IR intrinsics for core JDK `java/lang/String` (`equals`,
//! `hashCode`, `substring`) and `java/lang/Integer` (`valueOf`) operations.

use super::super::dispatch::stack_live_refs;
use super::super::{
    ConstAsciiString, EmitCtx, IntegerLayout, StringLayout, i32_to_ptr_unsigned, i64_to_ptr,
    ptr_to_i64,
};
use super::intrinsics::emit_byte_arrays_equal_inner;
use crate::Result;
use crate::local_variables::LocalVariables;
use crate::operand_stack::OperandStack;
use cranelift::codegen::ir::{BlockArg, MemFlagsData};
use cranelift::prelude::*;

/// Maximum Latin-1 substring length allocated inline via combined TLAB fast path.
const MAX_INLINE_SUBSTRING_LEN: i64 = 64;

/// Compares `candidate` (either a verified `String` or arbitrary `Object` when `check_null_and_type`
/// is true) against a compile-time constant pure-ASCII Latin-1 string `ascii`, jumping to `done(i32)`.
fn emit_compare_string_to_const_ascii(
    emit: &EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    sl: StringLayout,
    candidate: Value,
    ascii: ConstAsciiString,
    check_null_and_type: bool,
    done: Block,
) {
    let ro = MemFlagsData::trusted().with_readonly(true);
    let zero = builder.ins().iconst(types::I32, 0);
    let one = builder.ins().iconst(types::I32, 1);

    if check_null_and_type {
        if !emit.barrier_elision.is_known_non_null(candidate) {
            let non_null_blk = builder.create_block();
            builder
                .ins()
                .brif(candidate, non_null_blk, &[], done, &[BlockArg::Value(zero)]);
            builder.switch_to_block(non_null_blk);
        }
        if emit.barrier_elision.known_type_id(candidate) != Some(sl.type_id) {
            let tid =
                builder
                    .ins()
                    .load(types::I32, ro, candidate, emit.heap.type_id_offset as i32);
            let is_str = builder
                .ins()
                .icmp_imm_s(IntCC::Equal, tid, i64::from(sl.type_id));
            let tid_ok = builder.create_block();
            builder
                .ins()
                .brif(is_str, tid_ok, &[], done, &[BlockArg::Value(zero)]);
            builder.switch_to_block(tid_ok);
        }
    }

    // Pure-ASCII constant strings always have `coder == 0` (Latin-1); UTF-16 strings cannot match.
    let coder = builder
        .ins()
        .sload8(types::I32, ro, candidate, sl.coder_offset as i32);
    let is_latin1 = builder.ins().icmp_imm_s(IntCC::Equal, coder, 0);
    let coder_ok = builder.create_block();
    builder
        .ins()
        .brif(is_latin1, coder_ok, &[], done, &[BlockArg::Value(zero)]);
    builder.switch_to_block(coder_ok);

    let val = builder
        .ins()
        .load(emit.ptr_type, ro, candidate, sl.value_offset as i32);
    let len = builder
        .ins()
        .load(types::I32, ro, val, emit.heap.aux_offset as i32);
    let len_eq = builder
        .ins()
        .icmp_imm_s(IntCC::Equal, len, i64::from(ascii.len));
    let len_ok = builder.create_block();
    builder
        .ins()
        .brif(len_eq, len_ok, &[], done, &[BlockArg::Value(zero)]);
    builder.switch_to_block(len_ok);

    let hdr = emit.heap.header_size as i32;
    let is_be = emit.isa.is_big_endian();
    let short_imm = |bytes: [u8; 2]| {
        if is_be {
            u16::from_be_bytes(bytes)
        } else {
            u16::from_le_bytes(bytes)
        }
    };
    let int_imm = |bytes: [u8; 4]| {
        if is_be {
            i32::from_be_bytes(bytes)
        } else {
            i32::from_le_bytes(bytes)
        }
    };
    let long_imm = |bytes: [u8; 8]| {
        if is_be {
            i64::from_be_bytes(bytes)
        } else {
            i64::from_le_bytes(bytes)
        }
    };
    let b = &ascii.bytes;
    let eq = match ascii.len {
        0 => {
            builder.ins().jump(done, &[BlockArg::Value(one)]);
            return;
        }
        1 => {
            let v0 = builder
                .ins()
                .uload8(types::I32, MemFlagsData::trusted(), val, hdr);
            builder.ins().icmp_imm_s(IntCC::Equal, v0, i64::from(b[0]))
        }
        2 => {
            let v0 = builder
                .ins()
                .uload16(types::I32, MemFlagsData::trusted(), val, hdr);
            let want = short_imm([b[0], b[1]]);
            builder.ins().icmp_imm_s(IntCC::Equal, v0, i64::from(want))
        }
        3 => {
            let v0 = builder
                .ins()
                .uload16(types::I32, MemFlagsData::trusted(), val, hdr);
            let v2 = builder
                .ins()
                .uload8(types::I32, MemFlagsData::trusted(), val, hdr + 2);
            let want0 = short_imm([b[0], b[1]]);
            let x0 = builder.ins().bxor_imm_s(v0, i64::from(want0));
            let x2 = builder.ins().bxor_imm_s(v2, i64::from(b[2]));
            let diff = builder.ins().bor(x0, x2);
            builder.ins().icmp_imm_s(IntCC::Equal, diff, 0)
        }
        4 => {
            let v0 = builder
                .ins()
                .load(types::I32, MemFlagsData::trusted(), val, hdr);
            let want = int_imm([b[0], b[1], b[2], b[3]]);
            builder.ins().icmp_imm_s(IntCC::Equal, v0, i64::from(want))
        }
        5..=7 => {
            let tail_off = i32::from(ascii.len) - 4;
            let t = tail_off as usize;
            let v0 = builder
                .ins()
                .load(types::I32, MemFlagsData::trusted(), val, hdr);
            let v1 = builder
                .ins()
                .load(types::I32, MemFlagsData::trusted(), val, hdr + tail_off);
            let want0 = int_imm([b[0], b[1], b[2], b[3]]);
            let want1 = int_imm([b[t], b[t + 1], b[t + 2], b[t + 3]]);
            let x0 = builder.ins().bxor_imm_s(v0, i64::from(want0));
            let x1 = builder.ins().bxor_imm_s(v1, i64::from(want1));
            let diff = builder.ins().bor(x0, x1);
            builder.ins().icmp_imm_s(IntCC::Equal, diff, 0)
        }
        8.. => {
            let v0 = builder
                .ins()
                .load(types::I64, MemFlagsData::trusted(), val, hdr);
            let want = long_imm(*b);
            builder.ins().icmp_imm_s(IntCC::Equal, v0, want)
        }
    };
    let eq_i32 = builder.ins().uextend(types::I32, eq);
    builder.ins().jump(done, &[BlockArg::Value(eq_i32)]);
}

/// Emits pure, call-free inline `java/lang/String.equals(Ljava/lang/Object;)Z` with constant-ASCII
/// specialization on either operand and full Latin-1/UTF-16 dynamic fast path.
pub(super) fn emit_string_equals(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    bci: usize,
    sl: StringLayout,
) -> Result<()> {
    let other = stack.pop_object(builder)?;
    let this_str = stack.pop_object(builder)?;
    let mut npe_refs = stack_live_refs(stack);
    npe_refs.push(other);
    emit.emit_null_check(builder, locals, &npe_refs, this_str, bci)?;
    emit.barrier_elision.record_non_null(this_str);
    emit.barrier_elision.record_type_id(this_str, sl.type_id);

    let done = builder.create_block();
    builder.append_block_param(done, types::I32);

    if sl.compact_strings
        && let Some(ascii) = emit.barrier_elision.known_const_ascii_string(this_str)
    {
        emit_compare_string_to_const_ascii(emit, builder, sl, other, ascii, true, done);
        builder.switch_to_block(done);
        let eq_out = builder.block_params(done)[0];
        return stack.push_int(builder, eq_out);
    }
    if sl.compact_strings
        && let Some(ascii) = emit.barrier_elision.known_const_ascii_string(other)
    {
        emit_compare_string_to_const_ascii(emit, builder, sl, this_str, ascii, false, done);
        builder.switch_to_block(done);
        let eq_out = builder.block_params(done)[0];
        return stack.push_int(builder, eq_out);
    }

    let ro = MemFlagsData::trusted().with_readonly(true);
    let zero = builder.ins().iconst(types::I32, 0);
    let one = builder.ins().iconst(types::I32, 1);

    let not_same = builder.create_block();
    let same_ptr = builder.ins().icmp(IntCC::Equal, this_str, other);
    builder
        .ins()
        .brif(same_ptr, done, &[BlockArg::Value(one)], not_same, &[]);
    builder.switch_to_block(not_same);

    if !emit.barrier_elision.is_known_non_null(other) {
        let non_null_blk = builder.create_block();
        builder
            .ins()
            .brif(other, non_null_blk, &[], done, &[BlockArg::Value(zero)]);
        builder.switch_to_block(non_null_blk);
    }
    if emit.barrier_elision.known_type_id(other) != Some(sl.type_id) {
        let tid = builder
            .ins()
            .load(types::I32, ro, other, emit.heap.type_id_offset as i32);
        let is_str = builder
            .ins()
            .icmp_imm_s(IntCC::Equal, tid, i64::from(sl.type_id));
        let tid_ok = builder.create_block();
        builder
            .ins()
            .brif(is_str, tid_ok, &[], done, &[BlockArg::Value(zero)]);
        builder.switch_to_block(tid_ok);
    }
    if sl.compact_strings {
        let c0 = builder
            .ins()
            .sload8(types::I32, ro, this_str, sl.coder_offset as i32);
        let c1 = builder
            .ins()
            .sload8(types::I32, ro, other, sl.coder_offset as i32);
        let coder_eq = builder.ins().icmp(IntCC::Equal, c0, c1);
        let coder_ok = builder.create_block();
        builder
            .ins()
            .brif(coder_eq, coder_ok, &[], done, &[BlockArg::Value(zero)]);
        builder.switch_to_block(coder_ok);
    }
    let a = builder
        .ins()
        .load(emit.ptr_type, ro, this_str, sl.value_offset as i32);
    let b = builder
        .ins()
        .load(emit.ptr_type, ro, other, sl.value_offset as i32);
    emit_byte_arrays_equal_inner(emit, builder, a, b, done);

    builder.switch_to_block(done);
    let eq_out = builder.block_params(done)[0];
    stack.push_int(builder, eq_out)
}

/// Emits an inline fast path for `java/lang/String.hashCode()I`: cached `hash`/`hashIsZero` check,
/// 1-byte Latin-1 fast path, and 2×-unrolled Latin-1 hash loop with `this.hash` memoization.
/// Falls back to `call_ic_fallback` on `null`, UTF-16, empty string, or zero computed hash.
pub(super) fn emit_string_hash_code_fast_path(
    emit: &EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    raw_args: &[Value],
    sl: StringLayout,
    call_ic_fallback: Block,
    done_block: Block,
) {
    let ro = MemFlagsData::trusted().with_readonly(true);
    let this_raw = raw_args[0];
    let this_str = i64_to_ptr(builder, emit.ptr_type, this_raw);

    let non_null = builder.create_block();
    builder
        .ins()
        .brif(this_str, non_null, &[], call_ic_fallback, &[]);
    builder.switch_to_block(non_null);

    let cached_h = builder.ins().load(
        types::I32,
        MemFlagsData::trusted(),
        this_str,
        sl.hash_offset as i32,
    );
    let cached_nz = builder.ins().icmp_imm_s(IntCC::NotEqual, cached_h, 0);
    let ret_cached = builder.create_block();
    let check_hz = builder.create_block();
    builder
        .ins()
        .brif(cached_nz, ret_cached, &[], check_hz, &[]);

    builder.switch_to_block(ret_cached);
    let cached64 = builder.ins().sextend(types::I64, cached_h);
    builder.ins().jump(done_block, &[BlockArg::Value(cached64)]);

    builder.switch_to_block(check_hz);
    let hz = builder.ins().uload8(
        types::I32,
        MemFlagsData::trusted(),
        this_str,
        sl.hash_is_zero_offset as i32,
    );
    let zero64 = builder.ins().iconst(types::I64, 0);
    let compute_blk = builder.create_block();
    builder
        .ins()
        .brif(hz, done_block, &[BlockArg::Value(zero64)], compute_blk, &[]);

    builder.switch_to_block(compute_blk);
    if sl.compact_strings {
        let coder = builder
            .ins()
            .sload8(types::I32, ro, this_str, sl.coder_offset as i32);
        let is_latin1 = builder.ins().icmp_imm_s(IntCC::Equal, coder, 0);
        let latin1_blk = builder.create_block();
        builder
            .ins()
            .brif(is_latin1, latin1_blk, &[], call_ic_fallback, &[]);
        builder.switch_to_block(latin1_blk);
    }

    let arr = builder
        .ins()
        .load(emit.ptr_type, ro, this_str, sl.value_offset as i32);
    let len = builder
        .ins()
        .load(types::I32, ro, arr, emit.heap.aux_offset as i32);
    let hdr = emit.heap.header_size as i32;

    let store_hash = builder.create_block();
    builder.append_block_param(store_hash, types::I32);

    let is_one = builder.ins().icmp_imm_s(IntCC::Equal, len, 1);
    let len1_blk = builder.create_block();
    let check_empty = builder.create_block();
    builder.ins().brif(is_one, len1_blk, &[], check_empty, &[]);

    builder.switch_to_block(len1_blk);
    let b0 = builder
        .ins()
        .uload8(types::I32, MemFlagsData::trusted(), arr, hdr);
    builder.ins().brif(
        b0,
        store_hash,
        &[BlockArg::Value(b0)],
        call_ic_fallback,
        &[],
    );

    builder.switch_to_block(check_empty);
    let is_zero = builder.ins().icmp_imm_s(IntCC::Equal, len, 0);
    let loop_init = builder.create_block();
    builder
        .ins()
        .brif(is_zero, call_ic_fallback, &[], loop_init, &[]);

    builder.switch_to_block(loop_init);
    let len_ptr = i32_to_ptr_unsigned(builder, emit.ptr_type, len);
    let zero_ptr = builder.ins().iconst(emit.ptr_type, 0);
    let zero_i32 = builder.ins().iconst(types::I32, 0);
    let loop2 = builder.create_block();
    let loop2_body = builder.create_block();
    let tail1_check = builder.create_block();
    let tail1_body = builder.create_block();
    let check_computed = builder.create_block();
    builder.append_block_param(loop2, emit.ptr_type);
    builder.append_block_param(loop2, types::I32);
    builder.append_block_param(tail1_check, emit.ptr_type);
    builder.append_block_param(tail1_check, types::I32);
    builder.append_block_param(check_computed, types::I32);
    builder.ins().jump(
        loop2,
        &[BlockArg::Value(zero_ptr), BlockArg::Value(zero_i32)],
    );

    builder.switch_to_block(loop2);
    let i = builder.block_params(loop2)[0];
    let h = builder.block_params(loop2)[1];
    let i_plus_2 = builder.ins().iadd_imm_s(i, 2);
    let can2 = builder
        .ins()
        .icmp(IntCC::UnsignedLessThanOrEqual, i_plus_2, len_ptr);
    builder.ins().brif(
        can2,
        loop2_body,
        &[],
        tail1_check,
        &[BlockArg::Value(i), BlockArg::Value(h)],
    );

    builder.switch_to_block(loop2_body);
    let p = builder.ins().iadd(arr, i);
    let c0 = builder
        .ins()
        .uload8(types::I32, MemFlagsData::trusted(), p, hdr);
    let c1 = builder
        .ins()
        .uload8(types::I32, MemFlagsData::trusted(), p, hdr + 1);
    let hm1 = builder.ins().imul_imm_s(h, 31);
    let h1 = builder.ins().iadd(hm1, c0);
    let hm2 = builder.ins().imul_imm_s(h1, 31);
    let h2 = builder.ins().iadd(hm2, c1);
    builder
        .ins()
        .jump(loop2, &[BlockArg::Value(i_plus_2), BlockArg::Value(h2)]);

    builder.switch_to_block(tail1_check);
    let ti = builder.block_params(tail1_check)[0];
    let th = builder.block_params(tail1_check)[1];
    let has1 = builder.ins().icmp(IntCC::UnsignedLessThan, ti, len_ptr);
    builder.ins().brif(
        has1,
        tail1_body,
        &[],
        check_computed,
        &[BlockArg::Value(th)],
    );

    builder.switch_to_block(tail1_body);
    let tp = builder.ins().iadd(arr, ti);
    let ct = builder
        .ins()
        .uload8(types::I32, MemFlagsData::trusted(), tp, hdr);
    let hmf = builder.ins().imul_imm_s(th, 31);
    let hf = builder.ins().iadd(hmf, ct);
    builder.ins().jump(check_computed, &[BlockArg::Value(hf)]);

    builder.switch_to_block(check_computed);
    let final_h = builder.block_params(check_computed)[0];
    builder.ins().brif(
        final_h,
        store_hash,
        &[BlockArg::Value(final_h)],
        call_ic_fallback,
        &[],
    );

    builder.switch_to_block(store_hash);
    let h_val = builder.block_params(store_hash)[0];
    builder.ins().store(
        MemFlagsData::trusted(),
        h_val,
        this_str,
        sl.hash_offset as i32,
    );
    let h64 = builder.ins().sextend(types::I64, h_val);
    builder.ins().jump(done_block, &[BlockArg::Value(h64)]);
}

/// Emits an inline Latin-1 fast path for `java/lang/String.substring(II)Ljava/lang/String;`:
/// bounds check, full-slice identity return, and a single combined TLAB allocation for `byte[len]`
/// and `String` (`1 <= len <= 64`) with a dedicated 1-byte fast path (which Cranelift
/// constant-folds when `end == begin + 1`) and 2/4/8-byte copy paths. Falls back to
/// `call_ic_fallback` on `null`, UTF-16, OOB, empty `""`, `len > 64`, or TLAB refill.
#[expect(
    clippy::too_many_lines,
    reason = "inline String.substring combines bounds, TLAB alloc, byte copy, and header publication"
)]
pub(super) fn emit_string_substring_fast_path(
    emit: &EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    raw_args: &[Value],
    sl: StringLayout,
    call_ic_fallback: Block,
    done_block: Block,
) {
    let hdr_size = usize::try_from(emit.heap.header_size).unwrap_or(16);
    let str_alloc_size = sl.alloc_size as usize;
    if !sl.compact_strings
        || str_alloc_size < hdr_size
        || !str_alloc_size.is_multiple_of(16)
        || str_alloc_size > emit.heap.max_immix_object_size as usize
    {
        builder.ins().jump(call_ic_fallback, &[]);
        return;
    }

    let ptr_type = emit.ptr_type;
    let ro = MemFlagsData::trusted().with_readonly(true);
    let [this_raw, begin_raw, end_raw, ..] = *raw_args else {
        builder.ins().jump(call_ic_fallback, &[]);
        return;
    };
    let this_str = i64_to_ptr(builder, ptr_type, this_raw);
    let begin = builder.ins().ireduce(types::I32, begin_raw);
    let end = builder.ins().ireduce(types::I32, end_raw);

    let non_null = builder.create_block();
    builder
        .ins()
        .brif(this_str, non_null, &[], call_ic_fallback, &[]);
    builder.switch_to_block(non_null);

    let coder = builder
        .ins()
        .sload8(types::I32, ro, this_str, sl.coder_offset as i32);
    let is_latin1 = builder.ins().icmp_imm_s(IntCC::Equal, coder, 0);
    let latin1_blk = builder.create_block();
    builder
        .ins()
        .brif(is_latin1, latin1_blk, &[], call_ic_fallback, &[]);
    builder.switch_to_block(latin1_blk);

    let val = builder
        .ins()
        .load(ptr_type, ro, this_str, sl.value_offset as i32);
    let arr_len = builder
        .ins()
        .load(types::I32, ro, val, emit.heap.aux_offset as i32);

    // Overflow-proof JVMS range check: `0 <= begin <= end <= arr_len` iff `(u32)begin <= (u32)end && (u32)end <= (u32)arr_len`.
    let b_le_e = builder
        .ins()
        .icmp(IntCC::UnsignedLessThanOrEqual, begin, end);
    let e_le_l = builder
        .ins()
        .icmp(IntCC::UnsignedLessThanOrEqual, end, arr_len);
    let bounds_ok = builder.ins().band(b_le_e, e_le_l);
    let in_bounds = builder.create_block();
    builder
        .ins()
        .brif(bounds_ok, in_bounds, &[], call_ic_fallback, &[]);
    builder.switch_to_block(in_bounds);

    let sub_len = builder.ins().isub(end, begin);
    // Full-slice identity: `sub_len == arr_len` implies `begin == 0 && end == arr_len`.
    let is_full = builder.ins().icmp(IntCC::Equal, sub_len, arr_len);
    let check_sub_len = builder.create_block();
    builder.ins().brif(
        is_full,
        done_block,
        &[BlockArg::Value(this_raw)],
        check_sub_len,
        &[],
    );
    builder.switch_to_block(check_sub_len);

    // Inline fast path handles `1 <= sub_len <= 64` (empty `""` and long substrings fall back).
    let sub_len_m1 = builder.ins().iadd_imm_s(sub_len, -1);
    let small_non_empty = builder.ins().icmp_imm_u(
        IntCC::UnsignedLessThan,
        sub_len_m1,
        MAX_INLINE_SUBSTRING_LEN,
    );
    let tlab_check = builder.create_block();
    builder
        .ins()
        .brif(small_non_empty, tlab_check, &[], call_ic_fallback, &[]);
    builder.switch_to_block(tlab_check);

    let sub_len_ptr = i32_to_ptr_unsigned(builder, ptr_type, sub_len);
    let raw_arr_sz = builder
        .ins()
        .iadd_imm_s(sub_len_ptr, i64::from(emit.heap.header_size) + 15);
    let byte_alloc_size = builder.ins().band_imm_s(raw_arr_sz, !15i64);

    let cur = builder.ins().load(
        ptr_type,
        MemFlagsData::trusted(),
        emit.ctx_ptr,
        emit.abi.ctx_tlab_cursor,
    );
    let lim = builder.ins().load(
        ptr_type,
        MemFlagsData::trusted(),
        emit.ctx_ptr,
        emit.abi.ctx_tlab_limit,
    );
    let str_ptr = builder.ins().iadd(cur, byte_alloc_size);
    let next = builder.ins().iadd_imm_s(str_ptr, str_alloc_size as i64);
    let fits = builder
        .ins()
        .icmp(IntCC::UnsignedLessThanOrEqual, next, lim);
    let alloc_ok = builder.create_block();
    builder
        .ins()
        .brif(fits, alloc_ok, &[], call_ic_fallback, &[]);
    builder.switch_to_block(alloc_ok);

    // Advance TLAB cursor and count BOTH newly allocated objects (`byte[]` + `String`).
    builder.ins().store(
        MemFlagsData::trusted(),
        next,
        emit.ctx_ptr,
        emit.abi.ctx_tlab_cursor,
    );
    let objs = builder.ins().load(
        ptr_type,
        MemFlagsData::trusted(),
        emit.ctx_ptr,
        emit.abi.ctx_local_alloc_objects,
    );
    let objs_next = builder.ins().iadd_imm_s(objs, 2);
    builder.ins().store(
        MemFlagsData::trusted(),
        objs_next,
        emit.ctx_ptr,
        emit.abi.ctx_local_alloc_objects,
    );

    // Zero the final 16 bytes `[str_ptr - 16 .. str_ptr)` of the aligned `byte[]` granule BEFORE
    // copying `sub_len` bytes, guaranteeing every padding byte after `sub_len` is zero.
    let zero64 = builder.ins().iconst(types::I64, 0);
    builder
        .ins()
        .store(MemFlagsData::trusted(), zero64, str_ptr, -16);
    builder
        .ins()
        .store(MemFlagsData::trusted(), zero64, str_ptr, -8);

    // Copy `sub_len` Latin-1 bytes from `val + hdr + begin` to `cur + hdr`.
    let hdr = i64::from(emit.heap.header_size);
    let begin_ptr = i32_to_ptr_unsigned(builder, ptr_type, begin);
    let src_hdr = builder.ins().iadd_imm_s(val, hdr);
    let src_base = builder.ins().iadd(src_hdr, begin_ptr);
    let dst_base = builder.ins().iadd_imm_s(cur, hdr);

    let after_copy = builder.create_block();
    let is_1b = builder.ins().icmp_imm_s(IntCC::Equal, sub_len, 1);
    let copy1 = builder.create_block();
    let copy_multi = builder.create_block();
    builder.ins().brif(is_1b, copy1, &[], copy_multi, &[]);

    builder.switch_to_block(copy1);
    let b0 = builder
        .ins()
        .uload8(types::I32, MemFlagsData::trusted(), src_base, 0);
    builder
        .ins()
        .istore8(MemFlagsData::trusted(), b0, dst_base, 0);
    builder.ins().jump(after_copy, &[]);

    builder.switch_to_block(copy_multi);
    let ge8 = builder
        .ins()
        .icmp_imm_u(IntCC::UnsignedGreaterThanOrEqual, sub_len, 8);
    let copy8_blk = builder.create_block();
    let copy_small = builder.create_block();
    builder.ins().brif(ge8, copy8_blk, &[], copy_small, &[]);

    // `8 <= sub_len <= 64`: 8-byte loop + overlapping final 8 bytes at `sub_len - 8`.
    builder.switch_to_block(copy8_blk);
    let limit8 = builder.ins().iadd_imm_s(sub_len_ptr, -8);
    let zero_p = builder.ins().iconst(ptr_type, 0);
    let loop8 = builder.create_block();
    let body8 = builder.create_block();
    let tail8 = builder.create_block();
    builder.append_block_param(loop8, ptr_type);
    builder.ins().jump(loop8, &[BlockArg::Value(zero_p)]);

    builder.switch_to_block(loop8);
    let off = builder.block_params(loop8)[0];
    let more = builder.ins().icmp(IntCC::UnsignedLessThan, off, limit8);
    builder.ins().brif(more, body8, &[], tail8, &[]);

    builder.switch_to_block(body8);
    let s8 = builder.ins().iadd(src_base, off);
    let d8 = builder.ins().iadd(dst_base, off);
    let w = builder
        .ins()
        .load(types::I64, MemFlagsData::trusted(), s8, 0);
    builder.ins().store(MemFlagsData::trusted(), w, d8, 0);
    let next_o = builder.ins().iadd_imm_s(off, 8);
    builder.ins().jump(loop8, &[BlockArg::Value(next_o)]);

    builder.switch_to_block(tail8);
    let ts8 = builder.ins().iadd(src_base, limit8);
    let td8 = builder.ins().iadd(dst_base, limit8);
    let tw = builder
        .ins()
        .load(types::I64, MemFlagsData::trusted(), ts8, 0);
    builder.ins().store(MemFlagsData::trusted(), tw, td8, 0);
    builder.ins().jump(after_copy, &[]);

    // `2 <= sub_len <= 7`: overlapping 4-byte or 2-byte pair.
    builder.switch_to_block(copy_small);
    let ge4 = builder
        .ins()
        .icmp_imm_u(IntCC::UnsignedGreaterThanOrEqual, sub_len, 4);
    let copy4 = builder.create_block();
    let copy2 = builder.create_block();
    builder.ins().brif(ge4, copy4, &[], copy2, &[]);

    builder.switch_to_block(copy4);
    let t4 = builder.ins().iadd_imm_s(sub_len_ptr, -4);
    let s4_1 = builder.ins().iadd(src_base, t4);
    let d4_1 = builder.ins().iadd(dst_base, t4);
    let v4_0 = builder
        .ins()
        .load(types::I32, MemFlagsData::trusted(), src_base, 0);
    let v4_1 = builder
        .ins()
        .load(types::I32, MemFlagsData::trusted(), s4_1, 0);
    builder
        .ins()
        .store(MemFlagsData::trusted(), v4_0, dst_base, 0);
    builder.ins().store(MemFlagsData::trusted(), v4_1, d4_1, 0);
    builder.ins().jump(after_copy, &[]);

    builder.switch_to_block(copy2);
    let t2 = builder.ins().iadd_imm_s(sub_len_ptr, -2);
    let s2_1 = builder.ins().iadd(src_base, t2);
    let d2_1 = builder.ins().iadd(dst_base, t2);
    let v2_0 = builder
        .ins()
        .uload16(types::I32, MemFlagsData::trusted(), src_base, 0);
    let v2_1 = builder
        .ins()
        .uload16(types::I32, MemFlagsData::trusted(), s2_1, 0);
    builder
        .ins()
        .istore16(MemFlagsData::trusted(), v2_0, dst_base, 0);
    builder
        .ins()
        .istore16(MemFlagsData::trusted(), v2_1, d2_1, 0);
    builder.ins().jump(after_copy, &[]);

    // Publish `byte[]` header + `obj_start_bitmap`, then initialize and publish `String`.
    builder.switch_to_block(after_copy);
    let mark_word = builder.ins().load(
        types::I64,
        MemFlagsData::trusted(),
        emit.ctx_ptr,
        emit.abi.ctx_alloc_mark_word,
    );
    let ba_tid = builder
        .ins()
        .iconst(types::I32, i64::from(emit.heap.type_id_byte_array));
    builder.ins().store(
        MemFlagsData::trusted(),
        mark_word,
        cur,
        emit.heap.mark_word_offset as i32,
    );
    builder.ins().store(
        MemFlagsData::trusted(),
        ba_tid,
        cur,
        emit.heap.type_id_offset as i32,
    );
    builder.ins().store(
        MemFlagsData::trusted(),
        sub_len,
        cur,
        emit.heap.aux_offset as i32,
    );
    emit.emit_publish_object_start(builder, cur);

    // Zero `String` payload (`coder = 0`, `hash = 0`, `hashIsZero = false`), then store `value = cur`.
    let mut off = hdr_size;
    while off < str_alloc_size {
        builder
            .ins()
            .store(MemFlagsData::trusted(), zero64, str_ptr, off as i32);
        off += 8;
    }
    builder.ins().store(
        MemFlagsData::trusted(),
        cur,
        str_ptr,
        sl.value_offset as i32,
    );
    let str_tid = builder.ins().iconst(types::I32, i64::from(sl.type_id));
    let zero_aux = builder.ins().iconst(types::I32, 0);
    builder.ins().store(
        MemFlagsData::trusted(),
        mark_word,
        str_ptr,
        emit.heap.mark_word_offset as i32,
    );
    builder.ins().store(
        MemFlagsData::trusted(),
        str_tid,
        str_ptr,
        emit.heap.type_id_offset as i32,
    );
    builder.ins().store(
        MemFlagsData::trusted(),
        zero_aux,
        str_ptr,
        emit.heap.aux_offset as i32,
    );
    emit.emit_publish_object_start(builder, str_ptr);

    let str64 = ptr_to_i64(builder, ptr_type, str_ptr);
    builder.ins().jump(done_block, &[BlockArg::Value(str64)]);
}

/// Emits an inline fast path for `java/lang/Integer.valueOf(I)Ljava/lang/Integer;`:
/// single unsigned range check into the pinned `IntegerCache.cache` array, plus inline TLAB
/// allocation for uncached integers (falling back to `call_ic_fallback` only on TLAB refill).
pub(super) fn emit_integer_value_of_fast_path(
    emit: &EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    raw_args: &[Value],
    il: IntegerLayout,
    call_ic_fallback: Block,
    done_block: Block,
) {
    let ptr_type = emit.ptr_type;
    let val = builder.ins().ireduce(types::I32, raw_args[0]);
    let span = i64::from(il.cache_high) - i64::from(il.cache_low);
    let offset = builder.ins().iadd_imm_s(val, -i64::from(il.cache_low));
    let in_cache = builder
        .ins()
        .icmp_imm_u(IntCC::UnsignedLessThanOrEqual, offset, span);

    let cache_blk = builder.create_block();
    let alloc_blk = builder.create_block();
    builder.ins().brif(in_cache, cache_blk, &[], alloc_blk, &[]);

    builder.switch_to_block(cache_blk);
    let cache_ptr = builder.ins().iconst(ptr_type, il.cache_array_ptr as i64);
    let off_ptr = i32_to_ptr_unsigned(builder, ptr_type, offset);
    let byte_off = builder
        .ins()
        .ishl_imm_s(off_ptr, i64::from(emit.abi.ref_shift));
    let elem_addr = builder.ins().iadd(cache_ptr, byte_off);
    let cached_obj = builder.ins().load(
        ptr_type,
        MemFlagsData::trusted().with_readonly(true),
        elem_addr,
        emit.heap.header_size as i32,
    );
    let cached64 = ptr_to_i64(builder, ptr_type, cached_obj);
    builder.ins().jump(done_block, &[BlockArg::Value(cached64)]);

    builder.switch_to_block(alloc_blk);
    let alloc_size = il.alloc_size as usize;
    let total_v = builder.ins().iconst(ptr_type, alloc_size as i64);
    let tid_v = builder.ins().iconst(types::I32, i64::from(il.type_id));
    let zero_aux = builder.ins().iconst(types::I32, 0);
    let init_int_blk = builder.create_block();
    builder.append_block_param(init_int_blk, ptr_type);
    emit.emit_inline_tlab_alloc(
        builder,
        total_v,
        Some(alloc_size),
        tid_v,
        zero_aux,
        call_ic_fallback,
        init_int_blk,
    );

    builder.switch_to_block(init_int_blk);
    let new_int = builder.block_params(init_int_blk)[0];
    builder.ins().store(
        MemFlagsData::trusted(),
        val,
        new_int,
        il.value_offset as i32,
    );
    let new_int64 = ptr_to_i64(builder, ptr_type, new_int);
    builder
        .ins()
        .jump(done_block, &[BlockArg::Value(new_int64)]);
}

/// Emits an inline fast path for `java/lang/ref/Reference.refersTo0(Ljava/lang/Object;)Z` and
/// `java/lang/ref/PhantomReference.refersTo0(Ljava/lang/Object;)Z`: when concurrent GC marking is
/// idle (`*satb_active == 0`), performs a direct `Acquire` pointer load of `Reference.referent`
/// and pointer-equality compare without resurrection, FFI, or `GcObject` rooting; defers to
/// `call_ic_fallback` (`reference_lock`) only when `recv == null` or `*satb_active != 0`.
pub(super) fn emit_reference_refers_to0_fast_path(
    emit: &EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    raw_args: &[Value],
    referent_offset: u32,
    call_ic_fallback: Block,
    done_block: Block,
) {
    let &[recv_raw, candidate_raw] = raw_args else {
        builder.ins().jump(call_ic_fallback, &[]);
        return;
    };
    let ptr_type = emit.ptr_type;
    let recv = i64_to_ptr(builder, ptr_type, recv_raw);
    if !emit.barrier_elision.is_known_non_null(recv) {
        let non_null = builder.create_block();
        builder
            .ins()
            .brif(recv, non_null, &[], call_ic_fallback, &[]);
        builder.switch_to_block(non_null);
    }

    let satb_active_ptr = emit.satb_active_ptr.unwrap_or_else(|| {
        builder.ins().load(
            ptr_type,
            MemFlagsData::trusted().with_readonly(true),
            emit.ctx_ptr,
            emit.abi.ctx_satb_active,
        )
    });
    let satb_flag = builder.ins().atomic_load(
        types::I8,
        MemFlagsData::trusted().with_volatile(true),
        satb_active_ptr,
    );
    let fast_load = builder.create_block();
    builder
        .ins()
        .brif(satb_flag, call_ic_fallback, &[], fast_load, &[]);

    builder.switch_to_block(fast_load);
    let slot_addr = builder.ins().iadd_imm_s(recv, i64::from(referent_offset));
    let referent = builder
        .ins()
        .atomic_load(ptr_type, MemFlagsData::trusted(), slot_addr);
    let candidate = i64_to_ptr(builder, ptr_type, candidate_raw);
    let matched = builder.ins().icmp(IntCC::Equal, referent, candidate);
    let res64 = builder.ins().uextend(types::I64, matched);
    builder.ins().jump(done_block, &[BlockArg::Value(res64)]);
}
