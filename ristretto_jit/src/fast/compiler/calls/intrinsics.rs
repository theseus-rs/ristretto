//! Inline Cranelift IR intrinsics for `StringLatin1.equals`, `StringLatin1.hashCode`, and
//! `System.arraycopy` fast paths (with full fallback to `CallIc` on edge cases).

use super::super::dispatch::stack_live_refs;
use super::super::{EmitCtx, i32_to_ptr_unsigned, i64_to_ptr};
use crate::Result;
use crate::local_variables::LocalVariables;
use crate::operand_stack::OperandStack;
use cranelift::codegen::ir::{BlockArg, MemFlagsData};
use cranelift::prelude::*;

/// Emits inline `java/lang/StringLatin1.equals([B[B)Z` using branchless 1/2/4/8-byte comparisons
/// (with overlapping tail loads for lengths 2..7 and 8-byte `I64` loop + overlapping tail for
/// lengths >= 8), preserving exact NPE order (`a` then `b`).
pub(super) fn emit_string_latin1_equals(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    bci: usize,
) -> Result<()> {
    let b = stack.pop_object(builder)?;
    let a = stack.pop_object(builder)?;
    let mut refs_a = stack_live_refs(stack);
    refs_a.push(b);
    emit.emit_null_check(builder, locals, &refs_a, a, bci)?;
    emit.barrier_elision.record_non_null(a);
    let mut refs_b = stack_live_refs(stack);
    refs_b.push(a);
    emit.emit_null_check(builder, locals, &refs_b, b, bci)?;
    emit.barrier_elision.record_non_null(b);

    let done = builder.create_block();
    builder.append_block_param(done, types::I32);
    emit_byte_arrays_equal_inner(emit, builder, a, b, done);
    builder.switch_to_block(done);
    let eq_out = builder.block_params(done)[0];
    stack.push_int(builder, eq_out)
}

/// Emits branchless 1/2/4/8-byte comparison of two non-null `byte[]` values `a` and `b`, jumping
/// to `done(eq: i32)`. Shared by `StringLatin1.equals` and `String.equals`.
pub(super) fn emit_byte_arrays_equal_inner(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    a: Value,
    b: Value,
    done: Block,
) {
    let hdr = emit.heap.header_size as i32;
    let one = builder.ins().iconst(types::I32, 1);
    let zero = builder.ins().iconst(types::I32, 0);

    let check_len = builder.create_block();
    let same_ptr = builder.ins().icmp(IntCC::Equal, a, b);
    builder
        .ins()
        .brif(same_ptr, done, &[BlockArg::Value(one)], check_len, &[]);

    builder.switch_to_block(check_len);
    let len_a = if let Some(cached) = emit.barrier_elision.known_array_length(a) {
        cached
    } else {
        let loaded = builder.ins().load(
            types::I32,
            MemFlagsData::trusted().with_readonly(true),
            a,
            emit.heap.aux_offset as i32,
        );
        emit.barrier_elision.record_array_length(a, loaded);
        loaded
    };
    let len_b = if let Some(cached) = emit.barrier_elision.known_array_length(b) {
        cached
    } else {
        let loaded = builder.ins().load(
            types::I32,
            MemFlagsData::trusted().with_readonly(true),
            b,
            emit.heap.aux_offset as i32,
        );
        emit.barrier_elision.record_array_length(b, loaded);
        loaded
    };
    let len_eq = builder.ins().icmp(IntCC::Equal, len_a, len_b);
    let check_one = builder.create_block();
    builder
        .ins()
        .brif(len_eq, check_one, &[], done, &[BlockArg::Value(zero)]);

    // Fast path for length == 1 (very common for single-char token comparisons).
    builder.switch_to_block(check_one);
    let is_one = builder.ins().icmp_imm_s(IntCC::Equal, len_a, 1);
    let len1_blk = builder.create_block();
    let check_zero = builder.create_block();
    builder.ins().brif(is_one, len1_blk, &[], check_zero, &[]);

    builder.switch_to_block(len1_blk);
    let ba0 = builder
        .ins()
        .uload8(types::I32, MemFlagsData::trusted(), a, hdr);
    let bb0 = builder
        .ins()
        .uload8(types::I32, MemFlagsData::trusted(), b, hdr);
    let eq1 = builder.ins().icmp(IntCC::Equal, ba0, bb0);
    let eq1_i32 = builder.ins().uextend(types::I32, eq1);
    builder.ins().jump(done, &[BlockArg::Value(eq1_i32)]);

    builder.switch_to_block(check_zero);
    let is_zero = builder.ins().icmp_imm_s(IntCC::Equal, len_a, 0);
    let check_ge8 = builder.create_block();
    builder
        .ins()
        .brif(is_zero, done, &[BlockArg::Value(one)], check_ge8, &[]);

    builder.switch_to_block(check_ge8);
    let len_ptr = i32_to_ptr_unsigned(builder, emit.ptr_type, len_a);
    let ge8 = builder
        .ins()
        .icmp_imm_u(IntCC::UnsignedGreaterThanOrEqual, len_a, 8);
    let ge8_blk = builder.create_block();
    let lt8_blk = builder.create_block();
    builder.ins().brif(ge8, ge8_blk, &[], lt8_blk, &[]);

    // Length 2..=7: overlapping 4-byte or 2-byte loads (zero loop).
    builder.switch_to_block(lt8_blk);
    let ge4 = builder
        .ins()
        .icmp_imm_u(IntCC::UnsignedGreaterThanOrEqual, len_a, 4);
    let len4_blk = builder.create_block();
    let len2_blk = builder.create_block();
    builder.ins().brif(ge4, len4_blk, &[], len2_blk, &[]);

    builder.switch_to_block(len4_blk);
    let a4_0 = builder
        .ins()
        .load(types::I32, MemFlagsData::trusted(), a, hdr);
    let b4_0 = builder
        .ins()
        .load(types::I32, MemFlagsData::trusted(), b, hdr);
    let tail4 = builder.ins().iadd_imm_s(len_ptr, -4);
    let a4_t_addr = builder.ins().iadd(a, tail4);
    let b4_t_addr = builder.ins().iadd(b, tail4);
    let a4_1 = builder
        .ins()
        .load(types::I32, MemFlagsData::trusted(), a4_t_addr, hdr);
    let b4_1 = builder
        .ins()
        .load(types::I32, MemFlagsData::trusted(), b4_t_addr, hdr);
    let x4_0 = builder.ins().bxor(a4_0, b4_0);
    let x4_1 = builder.ins().bxor(a4_1, b4_1);
    let diff4 = builder.ins().bor(x4_0, x4_1);
    let eq4 = builder.ins().icmp_imm_s(IntCC::Equal, diff4, 0);
    let eq4_i32 = builder.ins().uextend(types::I32, eq4);
    builder.ins().jump(done, &[BlockArg::Value(eq4_i32)]);

    builder.switch_to_block(len2_blk);
    let a2_0 = builder
        .ins()
        .uload16(types::I32, MemFlagsData::trusted(), a, hdr);
    let b2_0 = builder
        .ins()
        .uload16(types::I32, MemFlagsData::trusted(), b, hdr);
    let tail2 = builder.ins().iadd_imm_s(len_ptr, -2);
    let a2_t_addr = builder.ins().iadd(a, tail2);
    let b2_t_addr = builder.ins().iadd(b, tail2);
    let a2_1 = builder
        .ins()
        .uload16(types::I32, MemFlagsData::trusted(), a2_t_addr, hdr);
    let b2_1 = builder
        .ins()
        .uload16(types::I32, MemFlagsData::trusted(), b2_t_addr, hdr);
    let x2_0 = builder.ins().bxor(a2_0, b2_0);
    let x2_1 = builder.ins().bxor(a2_1, b2_1);
    let diff2 = builder.ins().bor(x2_0, x2_1);
    let eq2 = builder.ins().icmp_imm_s(IntCC::Equal, diff2, 0);
    let eq2_i32 = builder.ins().uextend(types::I32, eq2);
    builder.ins().jump(done, &[BlockArg::Value(eq2_i32)]);

    // Length >= 8: 8-byte `I64` loop over `[0..len - 8)` plus overlapping final 8 bytes at `len - 8`.
    builder.switch_to_block(ge8_blk);
    let limit8 = builder.ins().iadd_imm_s(len_ptr, -8);
    let zero_ptr = builder.ins().iconst(emit.ptr_type, 0);
    let loop8 = builder.create_block();
    let loop8_body = builder.create_block();
    let tail8_blk = builder.create_block();
    builder.append_block_param(loop8, emit.ptr_type);
    builder.ins().jump(loop8, &[BlockArg::Value(zero_ptr)]);

    builder.switch_to_block(loop8);
    let off = builder.block_params(loop8)[0];
    let more = builder.ins().icmp(IntCC::UnsignedLessThan, off, limit8);
    builder.ins().brif(more, loop8_body, &[], tail8_blk, &[]);

    builder.switch_to_block(loop8_body);
    let lhs_ptr = builder.ins().iadd(a, off);
    let rhs_ptr = builder.ins().iadd(b, off);
    let wa = builder
        .ins()
        .load(types::I64, MemFlagsData::trusted(), lhs_ptr, hdr);
    let wb = builder
        .ins()
        .load(types::I64, MemFlagsData::trusted(), rhs_ptr, hdr);
    let w_eq = builder.ins().icmp(IntCC::Equal, wa, wb);
    let next_off = builder.ins().iadd_imm_s(off, 8);
    builder.ins().brif(
        w_eq,
        loop8,
        &[BlockArg::Value(next_off)],
        done,
        &[BlockArg::Value(zero)],
    );

    builder.switch_to_block(tail8_blk);
    let lhs_tail = builder.ins().iadd(a, limit8);
    let rhs_tail = builder.ins().iadd(b, limit8);
    let wat = builder
        .ins()
        .load(types::I64, MemFlagsData::trusted(), lhs_tail, hdr);
    let wbt = builder
        .ins()
        .load(types::I64, MemFlagsData::trusted(), rhs_tail, hdr);
    let eq8 = builder.ins().icmp(IntCC::Equal, wat, wbt);
    let eq8_i32 = builder.ins().uextend(types::I32, eq8);
    builder.ins().jump(done, &[BlockArg::Value(eq8_i32)]);
}

/// Emits inline `java/lang/StringLatin1.hashCode([B)I` (`h = 31 * h + (b & 0xff)`), with a
/// 1-load fast path for 1-byte strings and a 2×-unrolled bounds-check-free loop for longer arrays.
pub(super) fn emit_string_latin1_hash_code(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    bci: usize,
) -> Result<()> {
    let arr = stack.pop_object(builder)?;
    let live_refs = stack_live_refs(stack);
    emit.emit_null_check(builder, locals, &live_refs, arr, bci)?;
    emit.barrier_elision.record_non_null(arr);

    let hdr = emit.heap.header_size as i32;
    let len = if let Some(cached) = emit.barrier_elision.known_array_length(arr) {
        cached
    } else {
        let loaded = builder.ins().load(
            types::I32,
            MemFlagsData::trusted().with_readonly(true),
            arr,
            emit.heap.aux_offset as i32,
        );
        emit.barrier_elision.record_array_length(arr, loaded);
        loaded
    };
    let done = builder.create_block();
    builder.append_block_param(done, types::I32);

    let is_one = builder.ins().icmp_imm_s(IntCC::Equal, len, 1);
    let len1_blk = builder.create_block();
    let check_zero = builder.create_block();
    builder.ins().brif(is_one, len1_blk, &[], check_zero, &[]);

    builder.switch_to_block(len1_blk);
    let b0 = builder
        .ins()
        .uload8(types::I32, MemFlagsData::trusted(), arr, hdr);
    builder.ins().jump(done, &[BlockArg::Value(b0)]);

    builder.switch_to_block(check_zero);
    let zero = builder.ins().iconst(types::I32, 0);
    let is_zero = builder.ins().icmp_imm_s(IntCC::Equal, len, 0);
    let loop_init = builder.create_block();
    builder
        .ins()
        .brif(is_zero, done, &[BlockArg::Value(zero)], loop_init, &[]);

    builder.switch_to_block(loop_init);
    let len_ptr = i32_to_ptr_unsigned(builder, emit.ptr_type, len);
    let zero_ptr = builder.ins().iconst(emit.ptr_type, 0);
    let loop2 = builder.create_block();
    let loop2_body = builder.create_block();
    let tail1_check = builder.create_block();
    let tail1_body = builder.create_block();
    builder.append_block_param(loop2, emit.ptr_type);
    builder.append_block_param(loop2, types::I32);
    builder.append_block_param(tail1_check, emit.ptr_type);
    builder.append_block_param(tail1_check, types::I32);
    builder
        .ins()
        .jump(loop2, &[BlockArg::Value(zero_ptr), BlockArg::Value(zero)]);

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
    builder
        .ins()
        .brif(has1, tail1_body, &[], done, &[BlockArg::Value(th)]);

    builder.switch_to_block(tail1_body);
    let tp = builder.ins().iadd(arr, ti);
    let ct = builder
        .ins()
        .uload8(types::I32, MemFlagsData::trusted(), tp, hdr);
    let hmf = builder.ins().imul_imm_s(th, 31);
    let hf = builder.ins().iadd(hmf, ct);
    builder.ins().jump(done, &[BlockArg::Value(hf)]);

    builder.switch_to_block(done);
    let hash_out = builder.block_params(done)[0];
    stack.push_int(builder, hash_out)
}

/// Emits an inline fast path for `java/lang/System.arraycopy(Ljava/lang/Object;ILjava/lang/Object;II)V`
/// covering distinct same-type primitive arrays (`byte[]`, `boolean[]`, `char[]`, `short[]`,
/// `int[]`, `float[]`, `long[]`, `double[]`) and distinct `Object[] -> Object[]` copies when SATB
/// marking is inactive. Any null/OOB/overlap/covariant/SATB/LOS case falls back cleanly to
/// `call_ic_fallback`.
#[expect(
    clippy::too_many_lines,
    reason = "inline System.arraycopy lowers bounds, type dispatch, SIMD copy, and card marking"
)]
pub(super) fn emit_system_arraycopy_fast_path(
    emit: &EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    raw_args: &[Value],
    dst_fresh_young: bool,
    call_ic_fallback: Block,
    done_block: Block,
) {
    let &[src_raw, src_pos_raw, dst_raw, dst_pos_raw, len_raw] = raw_args else {
        builder.ins().jump(call_ic_fallback, &[]);
        return;
    };
    let ptr_type = emit.ptr_type;
    let src = i64_to_ptr(builder, ptr_type, src_raw);
    let src_pos = builder.ins().ireduce(types::I32, src_pos_raw);
    let dst = i64_to_ptr(builder, ptr_type, dst_raw);
    let dst_pos = builder.ins().ireduce(types::I32, dst_pos_raw);
    let len = builder.ins().ireduce(types::I32, len_raw);
    let zero64 = builder.ins().iconst(types::I64, 0);

    // 1. Distinct non-null arrays and non-negative indices/length.
    let src_nz = builder.ins().icmp_imm_u(IntCC::NotEqual, src, 0);
    let dst_nz = builder.ins().icmp_imm_u(IntCC::NotEqual, dst, 0);
    let distinct = builder.ins().icmp(IntCC::NotEqual, src, dst);
    let pos_or = builder.ins().bor(src_pos, dst_pos);
    let neg_or = builder.ins().bor(pos_or, len);
    let non_neg = builder
        .ins()
        .icmp_imm_s(IntCC::SignedGreaterThanOrEqual, neg_or, 0);
    let both_nz = builder.ins().band(src_nz, dst_nz);
    let distinct_non_neg = builder.ins().band(distinct, non_neg);
    let basic_ok = builder.ins().band(both_nz, distinct_non_neg);
    let check_types = builder.create_block();
    builder
        .ins()
        .brif(basic_ok, check_types, &[], call_ic_fallback, &[]);

    // 2. Exact same runtime type_id and valid bounds in `i64` (no overflow).
    builder.switch_to_block(check_types);
    let src_tid = builder.ins().load(
        types::I32,
        MemFlagsData::trusted().with_readonly(true),
        src,
        emit.heap.type_id_offset as i32,
    );
    let dst_tid = builder.ins().load(
        types::I32,
        MemFlagsData::trusted().with_readonly(true),
        dst,
        emit.heap.type_id_offset as i32,
    );
    let same_tid = builder.ins().icmp(IntCC::Equal, src_tid, dst_tid);
    let src_len = builder.ins().load(
        types::I32,
        MemFlagsData::trusted().with_readonly(true),
        src,
        emit.heap.aux_offset as i32,
    );
    let dst_len = builder.ins().load(
        types::I32,
        MemFlagsData::trusted().with_readonly(true),
        dst,
        emit.heap.aux_offset as i32,
    );
    let src_pos64 = builder.ins().uextend(types::I64, src_pos);
    let dst_pos64 = builder.ins().uextend(types::I64, dst_pos);
    let len64 = builder.ins().uextend(types::I64, len);
    let src_len64 = builder.ins().uextend(types::I64, src_len);
    let dst_len64 = builder.ins().uextend(types::I64, dst_len);
    let src_end = builder.ins().iadd(src_pos64, len64);
    let dst_end = builder.ins().iadd(dst_pos64, len64);
    let src_ok = builder
        .ins()
        .icmp(IntCC::UnsignedLessThanOrEqual, src_end, src_len64);
    let dst_ok = builder
        .ins()
        .icmp(IntCC::UnsignedLessThanOrEqual, dst_end, dst_len64);
    let ranges_ok = builder.ins().band(src_ok, dst_ok);
    let bounds_ok = builder.ins().band(same_tid, ranges_ok);
    let dispatch_tid = builder.create_block();
    builder
        .ins()
        .brif(bounds_ok, dispatch_tid, &[], call_ic_fallback, &[]);

    // 3. Dispatch on `src_tid`: `byte[]`/`boolean[]` first (String hot path), then `Object[]`,
    //    then `char[]`/`short[]`, `int[]`/`float[]`, `long[]`/`double[]`.
    let prim_copy = builder.create_block();
    builder.append_block_param(prim_copy, types::I32);
    let ref_copy = builder.create_block();

    builder.switch_to_block(dispatch_tid);
    let is_byte = builder.ins().icmp_imm_s(
        IntCC::Equal,
        src_tid,
        i64::from(emit.heap.type_id_byte_array),
    );
    let is_bool = builder.ins().icmp_imm_s(
        IntCC::Equal,
        src_tid,
        i64::from(emit.heap.type_id_boolean_array),
    );
    let is_s0 = builder.ins().bor(is_byte, is_bool);
    let sh0 = builder.ins().iconst(types::I32, 0);
    let check_obj = builder.create_block();
    builder
        .ins()
        .brif(is_s0, prim_copy, &[BlockArg::Value(sh0)], check_obj, &[]);

    builder.switch_to_block(check_obj);
    let obj_arr_tid = builder.ins().load(
        types::I32,
        MemFlagsData::trusted(),
        emit.ctx_ptr,
        emit.abi.ctx_object_array_type_id,
    );
    let obj_nz = builder.ins().icmp_imm_s(IntCC::NotEqual, obj_arr_tid, 0);
    let tid_eq_obj = builder.ins().icmp(IntCC::Equal, src_tid, obj_arr_tid);
    let is_obj_arr = builder.ins().band(obj_nz, tid_eq_obj);
    let check_other_prim = builder.create_block();
    builder
        .ins()
        .brif(is_obj_arr, ref_copy, &[], check_other_prim, &[]);

    builder.switch_to_block(check_other_prim);
    let is_char = builder.ins().icmp_imm_s(
        IntCC::Equal,
        src_tid,
        i64::from(emit.heap.type_id_char_array),
    );
    let is_short = builder.ins().icmp_imm_s(
        IntCC::Equal,
        src_tid,
        i64::from(emit.heap.type_id_short_array),
    );
    let is_s1 = builder.ins().bor(is_char, is_short);
    let sh1 = builder.ins().iconst(types::I32, 1);
    let check_s2 = builder.create_block();
    builder
        .ins()
        .brif(is_s1, prim_copy, &[BlockArg::Value(sh1)], check_s2, &[]);

    builder.switch_to_block(check_s2);
    let is_int = builder.ins().icmp_imm_s(
        IntCC::Equal,
        src_tid,
        i64::from(emit.heap.type_id_int_array),
    );
    let is_float = builder.ins().icmp_imm_s(
        IntCC::Equal,
        src_tid,
        i64::from(emit.heap.type_id_float_array),
    );
    let is_s2 = builder.ins().bor(is_int, is_float);
    let sh2 = builder.ins().iconst(types::I32, 2);
    let check_s3 = builder.create_block();
    builder
        .ins()
        .brif(is_s2, prim_copy, &[BlockArg::Value(sh2)], check_s3, &[]);

    builder.switch_to_block(check_s3);
    let is_long = builder.ins().icmp_imm_s(
        IntCC::Equal,
        src_tid,
        i64::from(emit.heap.type_id_long_array),
    );
    let is_double = builder.ins().icmp_imm_s(
        IntCC::Equal,
        src_tid,
        i64::from(emit.heap.type_id_double_array),
    );
    let is_s3 = builder.ins().bor(is_long, is_double);
    let sh3 = builder.ins().iconst(types::I32, 3);
    builder.ins().brif(
        is_s3,
        prim_copy,
        &[BlockArg::Value(sh3)],
        call_ic_fallback,
        &[],
    );

    // 4. Primitive non-overlapping copy (zero loop for <= 16 bytes; 16-byte SIMD loop > 16 bytes).
    let hdr = i64::from(emit.heap.header_size);
    let use_simd =
        !emit.abi.is_wasm32 && (emit.isa.name() == "x64" || emit.isa.name() == "aarch64");
    builder.switch_to_block(prim_copy);
    let shift = builder.block_params(prim_copy)[0];
    let len_is_zero = builder.ins().icmp_imm_s(IntCC::Equal, len, 0);
    let prim_non_empty = builder.create_block();
    builder.ins().brif(
        len_is_zero,
        done_block,
        &[BlockArg::Value(zero64)],
        prim_non_empty,
        &[],
    );

    builder.switch_to_block(prim_non_empty);
    let sp_ptr = i32_to_ptr_unsigned(builder, ptr_type, src_pos);
    let dp_ptr = i32_to_ptr_unsigned(builder, ptr_type, dst_pos);
    let ln_ptr = i32_to_ptr_unsigned(builder, ptr_type, len);
    let src_off = builder.ins().ishl(sp_ptr, shift);
    let dst_off = builder.ins().ishl(dp_ptr, shift);
    let byte_len = builder.ins().ishl(ln_ptr, shift);
    let src_hdr = builder.ins().iadd_imm_s(src, hdr);
    let dst_hdr = builder.ins().iadd_imm_s(dst, hdr);
    let src_base = builder.ins().iadd(src_hdr, src_off);
    let dst_base = builder.ins().iadd(dst_hdr, dst_off);

    let is_1b = builder.ins().icmp_imm_u(IntCC::Equal, byte_len, 1);
    let copy1 = builder.create_block();
    let check_le16 = builder.create_block();
    builder.ins().brif(is_1b, copy1, &[], check_le16, &[]);

    builder.switch_to_block(copy1);
    let b0 = builder
        .ins()
        .uload8(types::I32, MemFlagsData::trusted(), src_base, 0);
    builder
        .ins()
        .istore8(MemFlagsData::trusted(), b0, dst_base, 0);
    builder.ins().jump(done_block, &[BlockArg::Value(zero64)]);

    builder.switch_to_block(check_le16);
    let le16 = builder
        .ins()
        .icmp_imm_u(IntCC::UnsignedLessThanOrEqual, byte_len, 16);
    let small_blk = builder.create_block();
    let big_blk = builder.create_block();
    builder.ins().brif(le16, small_blk, &[], big_blk, &[]);

    builder.switch_to_block(small_blk);
    let ge8 = builder
        .ins()
        .icmp_imm_u(IntCC::UnsignedGreaterThanOrEqual, byte_len, 8);
    let copy8_16 = builder.create_block();
    let check_ge4 = builder.create_block();
    builder.ins().brif(ge8, copy8_16, &[], check_ge4, &[]);

    builder.switch_to_block(copy8_16);
    let tail8 = builder.ins().iadd_imm_s(byte_len, -8);
    let src_t8 = builder.ins().iadd(src_base, tail8);
    let dst_t8 = builder.ins().iadd(dst_base, tail8);
    let v0 = builder
        .ins()
        .load(types::I64, MemFlagsData::trusted(), src_base, 0);
    let v1 = builder
        .ins()
        .load(types::I64, MemFlagsData::trusted(), src_t8, 0);
    builder
        .ins()
        .store(MemFlagsData::trusted(), v0, dst_base, 0);
    builder.ins().store(MemFlagsData::trusted(), v1, dst_t8, 0);
    builder.ins().jump(done_block, &[BlockArg::Value(zero64)]);

    builder.switch_to_block(check_ge4);
    let ge4 = builder
        .ins()
        .icmp_imm_u(IntCC::UnsignedGreaterThanOrEqual, byte_len, 4);
    let copy4_7 = builder.create_block();
    let copy2_3 = builder.create_block();
    builder.ins().brif(ge4, copy4_7, &[], copy2_3, &[]);

    builder.switch_to_block(copy4_7);
    let tail4 = builder.ins().iadd_imm_s(byte_len, -4);
    let src_t4 = builder.ins().iadd(src_base, tail4);
    let dst_t4 = builder.ins().iadd(dst_base, tail4);
    let v0 = builder
        .ins()
        .load(types::I32, MemFlagsData::trusted(), src_base, 0);
    let v1 = builder
        .ins()
        .load(types::I32, MemFlagsData::trusted(), src_t4, 0);
    builder
        .ins()
        .store(MemFlagsData::trusted(), v0, dst_base, 0);
    builder.ins().store(MemFlagsData::trusted(), v1, dst_t4, 0);
    builder.ins().jump(done_block, &[BlockArg::Value(zero64)]);

    builder.switch_to_block(copy2_3);
    let tail2 = builder.ins().iadd_imm_s(byte_len, -2);
    let src_t2 = builder.ins().iadd(src_base, tail2);
    let dst_t2 = builder.ins().iadd(dst_base, tail2);
    let v0 = builder
        .ins()
        .uload16(types::I32, MemFlagsData::trusted(), src_base, 0);
    let v1 = builder
        .ins()
        .uload16(types::I32, MemFlagsData::trusted(), src_t2, 0);
    builder
        .ins()
        .istore16(MemFlagsData::trusted(), v0, dst_base, 0);
    builder
        .ins()
        .istore16(MemFlagsData::trusted(), v1, dst_t2, 0);
    builder.ins().jump(done_block, &[BlockArg::Value(zero64)]);

    // `byte_len > 16`: 16-byte SIMD (or 8-byte scalar on wasm32) loop + overlapping final chunk.
    builder.switch_to_block(big_blk);
    let chunk_bytes: i64 = if use_simd { 16 } else { 8 };
    let chunk_ty = if use_simd { types::I64X2 } else { types::I64 };
    let limit_b = builder.ins().iadd_imm_s(byte_len, -chunk_bytes);
    let zero_p = builder.ins().iconst(ptr_type, 0);
    let big_loop = builder.create_block();
    let big_body = builder.create_block();
    let big_tail = builder.create_block();
    builder.append_block_param(big_loop, ptr_type);
    builder.ins().jump(big_loop, &[BlockArg::Value(zero_p)]);

    builder.switch_to_block(big_loop);
    let off = builder.block_params(big_loop)[0];
    let more = builder.ins().icmp(IntCC::UnsignedLessThan, off, limit_b);
    builder.ins().brif(more, big_body, &[], big_tail, &[]);

    builder.switch_to_block(big_body);
    let body_src = builder.ins().iadd(src_base, off);
    let body_dst = builder.ins().iadd(dst_base, off);
    let cv = builder
        .ins()
        .load(chunk_ty, MemFlagsData::trusted(), body_src, 0);
    builder
        .ins()
        .store(MemFlagsData::trusted(), cv, body_dst, 0);
    let next_o = builder.ins().iadd_imm_s(off, chunk_bytes);
    builder.ins().jump(big_loop, &[BlockArg::Value(next_o)]);

    builder.switch_to_block(big_tail);
    let tail_src = builder.ins().iadd(src_base, limit_b);
    let tail_dst = builder.ins().iadd(dst_base, limit_b);
    let tv = builder
        .ins()
        .load(chunk_ty, MemFlagsData::trusted(), tail_src, 0);
    builder
        .ins()
        .store(MemFlagsData::trusted(), tv, tail_dst, 0);
    builder.ins().jump(done_block, &[BlockArg::Value(zero64)]);

    // 5. Distinct `Object[] -> Object[]` fast path when SATB is inactive and `dst` is either
    //    `fresh_young` or within the contiguous native arena (bulk-marking dirty cards after copy).
    builder.switch_to_block(ref_copy);
    if !dst_fresh_young && !emit.heap.arena_always_contiguous {
        builder.ins().jump(call_ic_fallback, &[]);
        return;
    }
    let ref_len_zero = builder.ins().icmp_imm_s(IntCC::Equal, len, 0);
    let ref_non_empty = builder.create_block();
    builder.ins().brif(
        ref_len_zero,
        done_block,
        &[BlockArg::Value(zero64)],
        ref_non_empty,
        &[],
    );

    builder.switch_to_block(ref_non_empty);
    let satb_active_ptr = emit.satb_active_ptr.unwrap_or_else(|| {
        builder.ins().load(
            ptr_type,
            MemFlagsData::trusted().with_readonly(true),
            emit.ctx_ptr,
            emit.abi.ctx_satb_active,
        )
    });
    let satb_flag = builder.ins().load(
        types::I8,
        MemFlagsData::trusted().with_volatile(true),
        satb_active_ptr,
        0,
    );
    let ref_copy_start = builder.create_block();
    builder
        .ins()
        .brif(satb_flag, call_ic_fallback, &[], ref_copy_start, &[]);

    builder.switch_to_block(ref_copy_start);
    let r_shift = i64::from(emit.abi.ref_shift);
    let r_src_pos_p = i32_to_ptr_unsigned(builder, ptr_type, src_pos);
    let r_dst_pos_p = i32_to_ptr_unsigned(builder, ptr_type, dst_pos);
    let r_len_p = i32_to_ptr_unsigned(builder, ptr_type, len);
    let r_src_off = builder.ins().ishl_imm_s(r_src_pos_p, r_shift);
    let r_dst_off = builder.ins().ishl_imm_s(r_dst_pos_p, r_shift);
    let r_bytes = builder.ins().ishl_imm_s(r_len_p, r_shift);
    let r_src_hdr = builder.ins().iadd_imm_s(src, hdr);
    let r_dst_hdr = builder.ins().iadd_imm_s(dst, hdr);
    let r_src = builder.ins().iadd(r_src_hdr, r_src_off);
    let r_dst = builder.ins().iadd(r_dst_hdr, r_dst_off);
    let r_dst_end = builder.ins().iadd(r_dst, r_bytes);

    if !dst_fresh_young {
        let arena_base = emit.arena_base.unwrap_or_else(|| {
            builder.ins().load(
                ptr_type,
                MemFlagsData::trusted().with_readonly(true),
                emit.ctx_ptr,
                emit.abi.ctx_arena_base,
            )
        });
        let arena_len = emit.arena_len.unwrap_or_else(|| {
            builder.ins().load(
                ptr_type,
                MemFlagsData::trusted().with_readonly(true),
                emit.ctx_ptr,
                emit.abi.ctx_arena_len,
            )
        });
        let rel_start = builder.ins().isub(r_dst, arena_base);
        let rel_end = builder.ins().isub(r_dst_end, arena_base);
        let start_in = builder
            .ins()
            .icmp(IntCC::UnsignedLessThan, rel_start, arena_len);
        let end_in = builder
            .ins()
            .icmp(IntCC::UnsignedLessThanOrEqual, rel_end, arena_len);
        let in_arena = builder.ins().band(start_in, end_in);
        let ref_copy_go = builder.create_block();
        builder
            .ins()
            .brif(in_arena, ref_copy_go, &[], call_ic_fallback, &[]);
        builder.switch_to_block(ref_copy_go);
    }

    // Copy `r_bytes` reference slots (16-byte SIMD loop + optional 8-byte tail on native64).
    let r_zero = builder.ins().iconst(ptr_type, 0);
    let r_after_copy = builder.create_block();
    if use_simd && emit.abi.ref_shift == 3 {
        let r_loop16 = builder.create_block();
        let r_body16 = builder.create_block();
        let r_tail8 = builder.create_block();
        let r_tail8_body = builder.create_block();
        builder.append_block_param(r_loop16, ptr_type);
        builder.append_block_param(r_tail8, ptr_type);
        builder.ins().jump(r_loop16, &[BlockArg::Value(r_zero)]);

        builder.switch_to_block(r_loop16);
        let o = builder.block_params(r_loop16)[0];
        let o16 = builder.ins().iadd_imm_s(o, 16);
        let can16 = builder
            .ins()
            .icmp(IntCC::UnsignedLessThanOrEqual, o16, r_bytes);
        builder
            .ins()
            .brif(can16, r_body16, &[], r_tail8, &[BlockArg::Value(o)]);

        builder.switch_to_block(r_body16);
        let src_v16 = builder.ins().iadd(r_src, o);
        let dst_v16 = builder.ins().iadd(r_dst, o);
        let v = builder
            .ins()
            .load(types::I64X2, MemFlagsData::trusted(), src_v16, 0);
        builder.ins().store(MemFlagsData::trusted(), v, dst_v16, 0);
        builder.ins().jump(r_loop16, &[BlockArg::Value(o16)]);

        builder.switch_to_block(r_tail8);
        let to = builder.block_params(r_tail8)[0];
        let has8 = builder.ins().icmp(IntCC::UnsignedLessThan, to, r_bytes);
        builder
            .ins()
            .brif(has8, r_tail8_body, &[], r_after_copy, &[]);

        builder.switch_to_block(r_tail8_body);
        let rs8 = builder.ins().iadd(r_src, to);
        let rd8 = builder.ins().iadd(r_dst, to);
        let v = builder
            .ins()
            .load(types::I64, MemFlagsData::trusted(), rs8, 0);
        builder.ins().store(MemFlagsData::trusted(), v, rd8, 0);
        builder.ins().jump(r_after_copy, &[]);
    } else {
        let step_b = 1i64 << emit.abi.ref_shift;
        let r_loop = builder.create_block();
        let r_body = builder.create_block();
        builder.append_block_param(r_loop, ptr_type);
        builder.ins().jump(r_loop, &[BlockArg::Value(r_zero)]);

        builder.switch_to_block(r_loop);
        let o = builder.block_params(r_loop)[0];
        let more = builder.ins().icmp(IntCC::UnsignedLessThan, o, r_bytes);
        builder.ins().brif(more, r_body, &[], r_after_copy, &[]);

        builder.switch_to_block(r_body);
        let rs = builder.ins().iadd(r_src, o);
        let rd = builder.ins().iadd(r_dst, o);
        let v = builder.ins().load(ptr_type, MemFlagsData::trusted(), rs, 0);
        builder.ins().store(MemFlagsData::trusted(), v, rd, 0);
        let next_o = builder.ins().iadd_imm_s(o, step_b);
        builder.ins().jump(r_loop, &[BlockArg::Value(next_o)]);
    }

    builder.switch_to_block(r_after_copy);
    if dst_fresh_young {
        builder.ins().jump(done_block, &[BlockArg::Value(zero64)]);
    } else {
        // Bulk-mark dirty cards spanning `[r_dst .. r_dst_end)`.
        let card_table_bias = emit.card_table_bias.unwrap_or_else(|| {
            builder.ins().load(
                ptr_type,
                MemFlagsData::trusted().with_readonly(true),
                emit.ctx_ptr,
                emit.abi.ctx_card_table_bias,
            )
        });
        let card_shift = i64::from(emit.heap.card_shift);
        let first_idx = builder.ins().ushr_imm_s(r_dst, card_shift);
        let first_card = builder.ins().iadd(card_table_bias, first_idx);
        let last_slot = builder.ins().iadd_imm_s(r_dst_end, -1);
        let last_idx = builder.ins().ushr_imm_s(last_slot, card_shift);
        let last_card = builder.ins().iadd(card_table_bias, last_idx);
        let dirty = builder
            .ins()
            .iconst(types::I8, i64::from(emit.heap.card_dirty));
        let card_loop = builder.create_block();
        builder.append_block_param(card_loop, ptr_type);
        builder
            .ins()
            .jump(card_loop, &[BlockArg::Value(first_card)]);

        builder.switch_to_block(card_loop);
        let cp = builder.block_params(card_loop)[0];
        builder.ins().store(MemFlagsData::trusted(), dirty, cp, 0);
        let next_cp = builder.ins().iadd_imm_s(cp, 1);
        let more_c = builder
            .ins()
            .icmp(IntCC::UnsignedLessThanOrEqual, next_cp, last_card);
        builder.ins().brif(
            more_c,
            card_loop,
            &[BlockArg::Value(next_cp)],
            done_block,
            &[BlockArg::Value(zero64)],
        );
    }
}
