//! Tier 2 inline 128-bit SIMD fast paths for hot `jdk.incubator.vector` call sites.

use super::ops::{
    band_icmp_imm, emit_binary_const_op, emit_load_payload_vec, emit_load_vector_tids_checked,
    emit_tlab_alloc_vector_pair, emit_unary_const_op,
};
use super::{SimdLaneKind, VectorInlineOp};
use crate::fast::abi::{FastVectorTypeIds, FlatHeapAbi};
use crate::fast::wasm_backend::CompileTarget;
use cranelift::codegen::ir::{BlockArg, MemFlagsData};
use cranelift::prelude::*;

/// Emits Tier 2 inline 128-bit SIMD fast path for hot `jdk/incubator/vector/*Vector` methods.
///
/// Jumps to `done_block(result_i64)` on hit, or `fallback_block` (normal `CallIc` dispatch) on
/// any guard miss (null, OOB, non-128-bit species/shape, unlinked class, or TLAB full).
pub(crate) fn emit_vector_inline_fast_path(
    builder: &mut FunctionBuilder<'_>,
    isa: CompileTarget<'_>,
    heap: &FlatHeapAbi,
    ctx_ptr: Value,
    op: VectorInlineOp,
    raw_args: &[Value],
    fallback_block: Block,
    done_block: Block,
) {
    let tids_ptr = emit_load_vector_tids_checked(builder, heap, ctx_ptr, false, fallback_block);

    match op {
        VectorInlineOp::FromArray(kind) => {
            // raw_args: [0: species, 1: arr, 2: idx]
            let species = raw_args[0];
            let arr = raw_args[1];
            let idx = builder.ins().ireduce(types::I32, raw_args[2]);
            let expected_tid = builder.ins().load(
                types::I32,
                MemFlagsData::trusted(),
                tids_ptr,
                kind.vec_tid_offset(),
            );
            let expected_species_tid = builder.ins().load(
                types::I32,
                MemFlagsData::trusted(),
                tids_ptr,
                kind.species_tid_offset(),
            );
            let bits_off = builder.ins().load(
                types::I32,
                MemFlagsData::trusted(),
                tids_ptr,
                FastVectorTypeIds::SPECIES_BIT_SIZE_OFFSET,
            );

            let mut ok = builder.ins().icmp_imm_s(IntCC::NotEqual, species, 0);
            ok = band_icmp_imm(builder, ok, IntCC::NotEqual, arr, 0);
            ok = band_icmp_imm(builder, ok, IntCC::SignedGreaterThanOrEqual, idx, 0);
            ok = band_icmp_imm(builder, ok, IntCC::NotEqual, expected_tid, 0);
            ok = band_icmp_imm(builder, ok, IntCC::NotEqual, expected_species_tid, 0);
            ok = band_icmp_imm(builder, ok, IntCC::NotEqual, bits_off, 0);
            let check_species = builder.create_block();
            builder
                .ins()
                .brif(ok, check_species, &[], fallback_block, &[]);

            builder.switch_to_block(check_species);
            // Verify `species.type_id == expected_species_tid`, `species.vectorBitSize == 128`,
            // and `idx + lanes <= arr.len`.
            let actual_species_tid = builder.ins().load(
                types::I32,
                MemFlagsData::trusted(),
                species,
                heap.type_id_offset as i32,
            );
            let bits_off64 = builder.ins().uextend(types::I64, bits_off);
            let bits_addr = builder.ins().iadd(species, bits_off64);
            let vec_bits = builder
                .ins()
                .load(types::I32, MemFlagsData::trusted(), bits_addr, 0);
            let arr_len = builder.ins().load(
                types::I32,
                MemFlagsData::trusted(),
                arr,
                heap.aux_offset as i32,
            );
            let idx64 = builder.ins().uextend(types::I64, idx);
            let arr_len64 = builder.ins().uextend(types::I64, arr_len);
            let end_idx = builder.ins().iadd_imm_s(idx64, i64::from(kind.lanes()));
            let species_ok =
                builder
                    .ins()
                    .icmp(IntCC::Equal, actual_species_tid, expected_species_tid);
            let bits_ok = builder.ins().icmp_imm_s(IntCC::Equal, vec_bits, 128);
            let bounds_ok = builder
                .ins()
                .icmp(IntCC::UnsignedLessThanOrEqual, end_idx, arr_len64);
            let ok_sb = builder.ins().band(species_ok, bits_ok);
            let ok2 = builder.ins().band(ok_sb, bounds_ok);
            let load_blk = builder.create_block();
            builder.ins().brif(ok2, load_blk, &[], fallback_block, &[]);

            builder.switch_to_block(load_blk);
            let byte_off = if kind.elem_shift() == 0 {
                idx64
            } else {
                builder
                    .ins()
                    .ishl_imm_s(idx64, i64::from(kind.elem_shift()))
            };
            let src = builder.ins().iadd(arr, byte_off);
            let loaded = builder.ins().load(
                kind.clif_type(),
                MemFlagsData::new(),
                src,
                heap.header_size as i32,
            );
            let out = emit_tlab_alloc_vector_pair(
                builder,
                heap,
                ctx_ptr,
                loaded,
                kind.arr_type_id(heap),
                kind.lanes(),
                expected_tid,
                fallback_block,
            );
            builder.ins().jump(done_block, &[BlockArg::Value(out)]);
        }

        VectorInlineOp::Broadcast(kind) => {
            // raw_args: [0: species, 1: scalar_bits]
            let species = raw_args[0];
            let raw_scalar = raw_args[1];
            let expected_tid = builder.ins().load(
                types::I32,
                MemFlagsData::trusted(),
                tids_ptr,
                kind.vec_tid_offset(),
            );
            let expected_species_tid = builder.ins().load(
                types::I32,
                MemFlagsData::trusted(),
                tids_ptr,
                kind.species_tid_offset(),
            );
            let bits_off = builder.ins().load(
                types::I32,
                MemFlagsData::trusted(),
                tids_ptr,
                FastVectorTypeIds::SPECIES_BIT_SIZE_OFFSET,
            );
            let mut ok = builder.ins().icmp_imm_s(IntCC::NotEqual, species, 0);
            ok = band_icmp_imm(builder, ok, IntCC::NotEqual, expected_tid, 0);
            ok = band_icmp_imm(builder, ok, IntCC::NotEqual, expected_species_tid, 0);
            ok = band_icmp_imm(builder, ok, IntCC::NotEqual, bits_off, 0);
            let check_species = builder.create_block();
            builder
                .ins()
                .brif(ok, check_species, &[], fallback_block, &[]);

            builder.switch_to_block(check_species);
            let actual_species_tid = builder.ins().load(
                types::I32,
                MemFlagsData::trusted(),
                species,
                heap.type_id_offset as i32,
            );
            let bits_off64 = builder.ins().uextend(types::I64, bits_off);
            let bits_addr = builder.ins().iadd(species, bits_off64);
            let vec_bits = builder
                .ins()
                .load(types::I32, MemFlagsData::trusted(), bits_addr, 0);
            let species_ok =
                builder
                    .ins()
                    .icmp(IntCC::Equal, actual_species_tid, expected_species_tid);
            let bits_ok = builder.ins().icmp_imm_s(IntCC::Equal, vec_bits, 128);
            let ok2 = builder.ins().band(species_ok, bits_ok);
            let splat_blk = builder.create_block();
            builder.ins().brif(ok2, splat_blk, &[], fallback_block, &[]);

            builder.switch_to_block(splat_blk);
            let scalar = match kind {
                SimdLaneKind::I8X16 => builder.ins().ireduce(types::I8, raw_scalar),
                SimdLaneKind::I16X8 => builder.ins().ireduce(types::I16, raw_scalar),
                SimdLaneKind::I32X4 => builder.ins().ireduce(types::I32, raw_scalar),
                SimdLaneKind::I64X2 => raw_scalar,
                SimdLaneKind::F32X4 => {
                    let bits32 = builder.ins().ireduce(types::I32, raw_scalar);
                    builder
                        .ins()
                        .bitcast(types::F32, MemFlagsData::new(), bits32)
                }
                SimdLaneKind::F64X2 => {
                    builder
                        .ins()
                        .bitcast(types::F64, MemFlagsData::new(), raw_scalar)
                }
            };
            let splatted = builder.ins().splat(kind.clif_type(), scalar);
            let out = emit_tlab_alloc_vector_pair(
                builder,
                heap,
                ctx_ptr,
                splatted,
                kind.arr_type_id(heap),
                kind.lanes(),
                expected_tid,
                fallback_block,
            );
            builder.ins().jump(done_block, &[BlockArg::Value(out)]);
        }

        VectorInlineOp::IntoArray(kind) => {
            // raw_args: [0: this_vec, 1: arr, 2: idx]
            let this_vec = raw_args[0];
            let arr = raw_args[1];
            let idx = builder.ins().ireduce(types::I32, raw_args[2]);
            let expected_tid = builder.ins().load(
                types::I32,
                MemFlagsData::trusted(),
                tids_ptr,
                kind.vec_tid_offset(),
            );

            let mut ok = builder.ins().icmp_imm_s(IntCC::NotEqual, this_vec, 0);
            ok = band_icmp_imm(builder, ok, IntCC::NotEqual, arr, 0);
            ok = band_icmp_imm(builder, ok, IntCC::SignedGreaterThanOrEqual, idx, 0);
            ok = band_icmp_imm(builder, ok, IntCC::NotEqual, expected_tid, 0);
            let check_hdr = builder.create_block();
            builder.ins().brif(ok, check_hdr, &[], fallback_block, &[]);

            builder.switch_to_block(check_hdr);
            let actual_tid = builder.ins().load(
                types::I32,
                MemFlagsData::trusted(),
                this_vec,
                heap.type_id_offset as i32,
            );
            let arr_len = builder.ins().load(
                types::I32,
                MemFlagsData::trusted(),
                arr,
                heap.aux_offset as i32,
            );
            let idx64 = builder.ins().uextend(types::I64, idx);
            let arr_len64 = builder.ins().uextend(types::I64, arr_len);
            let end_idx = builder.ins().iadd_imm_s(idx64, i64::from(kind.lanes()));
            let tid_ok = builder.ins().icmp(IntCC::Equal, actual_tid, expected_tid);
            let bounds_ok = builder
                .ins()
                .icmp(IntCC::UnsignedLessThanOrEqual, end_idx, arr_len64);
            let ok2 = builder.ins().band(tid_ok, bounds_ok);
            let store_blk = builder.create_block();
            builder.ins().brif(ok2, store_blk, &[], fallback_block, &[]);

            builder.switch_to_block(store_blk);
            let vec = emit_load_payload_vec(
                builder,
                heap,
                this_vec,
                kind.arr_type_id(heap),
                kind.lanes(),
                kind.clif_type(),
                fallback_block,
            );
            let byte_off = if kind.elem_shift() == 0 {
                idx64
            } else {
                builder
                    .ins()
                    .ishl_imm_s(idx64, i64::from(kind.elem_shift()))
            };
            let dst = builder.ins().iadd(arr, byte_off);
            builder
                .ins()
                .store(MemFlagsData::new(), vec, dst, heap.header_size as i32);
            let zero = builder.ins().iconst(types::I64, 0);
            builder.ins().jump(done_block, &[BlockArg::Value(zero)]);
        }

        VectorInlineOp::Binary(kind, opr) => {
            // raw_args: [0: v1, 1: v2]
            let v1 = raw_args[0];
            let v2 = raw_args[1];
            let expected_tid = builder.ins().load(
                types::I32,
                MemFlagsData::trusted(),
                tids_ptr,
                kind.vec_tid_offset(),
            );
            let mut ok = builder.ins().icmp_imm_s(IntCC::NotEqual, v1, 0);
            ok = band_icmp_imm(builder, ok, IntCC::NotEqual, v2, 0);
            ok = band_icmp_imm(builder, ok, IntCC::NotEqual, expected_tid, 0);
            let check_tids = builder.create_block();
            builder.ins().brif(ok, check_tids, &[], fallback_block, &[]);

            builder.switch_to_block(check_tids);
            let tid1 = builder.ins().load(
                types::I32,
                MemFlagsData::trusted(),
                v1,
                heap.type_id_offset as i32,
            );
            let tid2 = builder.ins().load(
                types::I32,
                MemFlagsData::trusted(),
                v2,
                heap.type_id_offset as i32,
            );
            let eq1 = builder.ins().icmp(IntCC::Equal, tid1, expected_tid);
            let eq2 = builder.ins().icmp(IntCC::Equal, tid2, expected_tid);
            let tids_ok = builder.ins().band(eq1, eq2);
            let run_blk = builder.create_block();
            builder
                .ins()
                .brif(tids_ok, run_blk, &[], fallback_block, &[]);

            builder.switch_to_block(run_blk);
            let arr_tid = kind.arr_type_id(heap);
            let lanes = kind.lanes();
            let a = emit_load_payload_vec(
                builder,
                heap,
                v1,
                arr_tid,
                lanes,
                kind.clif_type(),
                fallback_block,
            );
            let b = emit_load_payload_vec(
                builder,
                heap,
                v2,
                arr_tid,
                lanes,
                kind.clif_type(),
                fallback_block,
            );
            if let Some(res) = emit_binary_const_op(builder, isa, kind, opr, a, b) {
                let out = emit_tlab_alloc_vector_pair(
                    builder,
                    heap,
                    ctx_ptr,
                    res,
                    arr_tid,
                    lanes,
                    expected_tid,
                    fallback_block,
                );
                builder.ins().jump(done_block, &[BlockArg::Value(out)]);
            } else {
                builder.ins().jump(fallback_block, &[]);
            }
        }

        VectorInlineOp::Unary(kind, opr) => {
            // raw_args: [0: v]
            let v = raw_args[0];
            let expected_tid = builder.ins().load(
                types::I32,
                MemFlagsData::trusted(),
                tids_ptr,
                kind.vec_tid_offset(),
            );
            let c1 = builder.ins().icmp_imm_s(IntCC::NotEqual, v, 0);
            let c2 = builder.ins().icmp_imm_s(IntCC::NotEqual, expected_tid, 0);
            let ok = builder.ins().band(c1, c2);
            let check_tid = builder.create_block();
            builder.ins().brif(ok, check_tid, &[], fallback_block, &[]);

            builder.switch_to_block(check_tid);
            let tid = builder.ins().load(
                types::I32,
                MemFlagsData::trusted(),
                v,
                heap.type_id_offset as i32,
            );
            let tid_ok = builder.ins().icmp(IntCC::Equal, tid, expected_tid);
            let run_blk = builder.create_block();
            builder
                .ins()
                .brif(tid_ok, run_blk, &[], fallback_block, &[]);

            builder.switch_to_block(run_blk);
            let arr_tid = kind.arr_type_id(heap);
            let lanes = kind.lanes();
            let a = emit_load_payload_vec(
                builder,
                heap,
                v,
                arr_tid,
                lanes,
                kind.clif_type(),
                fallback_block,
            );
            if let Some(res) = emit_unary_const_op(builder, kind, opr, a) {
                let out = emit_tlab_alloc_vector_pair(
                    builder,
                    heap,
                    ctx_ptr,
                    res,
                    arr_tid,
                    lanes,
                    expected_tid,
                    fallback_block,
                );
                builder.ins().jump(done_block, &[BlockArg::Value(out)]);
            } else {
                builder.ins().jump(fallback_block, &[]);
            }
        }

        VectorInlineOp::Fma(kind) => {
            // raw_args: [0: v1, 1: v2, 2: v3]
            let v1 = raw_args[0];
            let v2 = raw_args[1];
            let v3 = raw_args[2];
            let expected_tid = builder.ins().load(
                types::I32,
                MemFlagsData::trusted(),
                tids_ptr,
                kind.vec_tid_offset(),
            );
            let mut ok = builder.ins().icmp_imm_s(IntCC::NotEqual, v1, 0);
            ok = band_icmp_imm(builder, ok, IntCC::NotEqual, v2, 0);
            ok = band_icmp_imm(builder, ok, IntCC::NotEqual, v3, 0);
            ok = band_icmp_imm(builder, ok, IntCC::NotEqual, expected_tid, 0);
            let check_tids = builder.create_block();
            builder.ins().brif(ok, check_tids, &[], fallback_block, &[]);

            builder.switch_to_block(check_tids);
            let tid1 = builder.ins().load(
                types::I32,
                MemFlagsData::trusted(),
                v1,
                heap.type_id_offset as i32,
            );
            let tid2 = builder.ins().load(
                types::I32,
                MemFlagsData::trusted(),
                v2,
                heap.type_id_offset as i32,
            );
            let tid3 = builder.ins().load(
                types::I32,
                MemFlagsData::trusted(),
                v3,
                heap.type_id_offset as i32,
            );
            let eq1 = builder.ins().icmp(IntCC::Equal, tid1, expected_tid);
            let eq2 = builder.ins().icmp(IntCC::Equal, tid2, expected_tid);
            let eq3 = builder.ins().icmp(IntCC::Equal, tid3, expected_tid);
            let first_two_eq = builder.ins().band(eq1, eq2);
            let tids_ok = builder.ins().band(first_two_eq, eq3);
            let run_blk = builder.create_block();
            builder
                .ins()
                .brif(tids_ok, run_blk, &[], fallback_block, &[]);

            builder.switch_to_block(run_blk);
            let arr_tid = kind.arr_type_id(heap);
            let lanes = kind.lanes();
            let a = emit_load_payload_vec(
                builder,
                heap,
                v1,
                arr_tid,
                lanes,
                kind.clif_type(),
                fallback_block,
            );
            let b = emit_load_payload_vec(
                builder,
                heap,
                v2,
                arr_tid,
                lanes,
                kind.clif_type(),
                fallback_block,
            );
            let c = emit_load_payload_vec(
                builder,
                heap,
                v3,
                arr_tid,
                lanes,
                kind.clif_type(),
                fallback_block,
            );
            let res = builder.ins().fma(a, b, c);
            let out = emit_tlab_alloc_vector_pair(
                builder,
                heap,
                ctx_ptr,
                res,
                arr_tid,
                lanes,
                expected_tid,
                fallback_block,
            );
            builder.ins().jump(done_block, &[BlockArg::Value(out)]);
        }
    }
}
