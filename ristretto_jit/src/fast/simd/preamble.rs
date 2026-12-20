//! Tier 1 SIMD fast-path preambles for `jdk.internal.vm.vector.VectorSupport`.

use super::ops::{
    band_icmp_imm, emit_binary_dispatch, emit_blend_with_mask_bytes, emit_compare_dispatch,
    emit_dispatch_by_vector_tid, emit_load_payload_vec, emit_load_vector_tids_checked,
    emit_reduction_dispatch, emit_shift_dispatch, emit_tlab_alloc_vector_pair, emit_unary_dispatch,
};
use super::{BT_NE, BT_OVERFLOW, SimdLaneKind, VECTOR_OP_FMA};
use crate::fast::abi::FlatHeapAbi;
use crate::fast::wasm_backend::CompileTarget;
use cranelift::codegen::ir::{BlockArg, MemFlagsData};
use cranelift::prelude::*;

/// Emits Tier 1 Cranelift 128-bit SIMD fast-path preamble for `jdk/internal/vm/vector/VectorSupport`
/// methods. If recognized, terminates the current block with a jump to either `epilogue_block`
/// (on fast-path hit) or `block_zero` (on guard miss) and returns `true`.
pub(crate) fn emit_vector_support_preamble(
    builder: &mut FunctionBuilder<'_>,
    isa: CompileTarget<'_>,
    heap: &FlatHeapAbi,
    ctx_ptr: Value,
    method_name: &str,
    descriptor: &str,
    raw_args: &[Value],
    block_zero: Block,
    epilogue_block: Block,
) -> bool {
    let nargs = raw_args.len();
    match (method_name, nargs) {
        // JDK 17: (0:oprId, 1:vmClass, 2:eClass, 3:len, 4:v1, 5:v2, 6:defaultImpl)
        // JDK 21/25: (0:oprId, 1:vmClass, 2:mClass, 3:eClass, 4:len, 5:v1, 6:v2, 7:m, 8:defaultImpl)
        ("binaryOp", 7 | 9) => {
            let (v1_idx, v2_idx, mask_idx) = if nargs == 7 {
                (4, 5, None)
            } else {
                (5, 6, Some(7))
            };
            let tids_ptr = emit_load_vector_tids_checked(builder, heap, ctx_ptr, true, block_zero);
            let opr_id = builder.ins().ireduce(types::I32, raw_args[0]);
            let v1 = raw_args[v1_idx];
            let v2 = raw_args[v2_idx];

            let mut cond = builder.ins().icmp_imm_s(IntCC::NotEqual, v1, 0);
            let v2_ok = builder.ins().icmp_imm_s(IntCC::NotEqual, v2, 0);
            cond = builder.ins().band(cond, v2_ok);
            if let Some(mi) = mask_idx {
                let m_null = builder.ins().icmp_imm_s(IntCC::Equal, raw_args[mi], 0);
                cond = builder.ins().band(cond, m_null);
            }
            let check_tids = builder.create_block();
            builder.ins().brif(cond, check_tids, &[], block_zero, &[]);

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
            let same_tid = builder.ins().icmp(IntCC::Equal, tid1, tid2);
            let dispatch_blk = builder.create_block();
            builder
                .ins()
                .brif(same_tid, dispatch_blk, &[], block_zero, &[]);

            builder.switch_to_block(dispatch_blk);
            emit_dispatch_by_vector_tid(builder, tids_ptr, tid1, block_zero, |b, kind, vec_tid| {
                let arr_tid = kind.arr_type_id(heap);
                let lanes = kind.lanes();
                let a = emit_load_payload_vec(
                    b,
                    heap,
                    v1,
                    arr_tid,
                    lanes,
                    kind.clif_type(),
                    block_zero,
                );
                let rhs = emit_load_payload_vec(
                    b,
                    heap,
                    v2,
                    arr_tid,
                    lanes,
                    kind.clif_type(),
                    block_zero,
                );
                let res = emit_binary_dispatch(b, isa, kind, opr_id, a, rhs, block_zero);
                let out = emit_tlab_alloc_vector_pair(
                    b, heap, ctx_ptr, res, arr_tid, lanes, vec_tid, block_zero,
                );
                b.ins().jump(epilogue_block, &[BlockArg::Value(out)]);
            });
            true
        }

        // JDK 17: (0:oprId, 1:vmClass, 2:eClass, 3:len, 4:v, 5:defaultImpl)
        // JDK 21/25: (0:oprId, 1:vmClass, 2:mClass, 3:eClass, 4:len, 5:v, 6:m, 7:defaultImpl)
        ("unaryOp", 6 | 8) => {
            let (v_idx, mask_idx) = if nargs == 6 { (4, None) } else { (5, Some(6)) };
            let tids_ptr = emit_load_vector_tids_checked(builder, heap, ctx_ptr, true, block_zero);
            let opr_id = builder.ins().ireduce(types::I32, raw_args[0]);
            let v = raw_args[v_idx];
            let mut cond = builder.ins().icmp_imm_s(IntCC::NotEqual, v, 0);
            if let Some(mi) = mask_idx {
                let m_null = builder.ins().icmp_imm_s(IntCC::Equal, raw_args[mi], 0);
                cond = builder.ins().band(cond, m_null);
            }
            let dispatch_blk = builder.create_block();
            builder.ins().brif(cond, dispatch_blk, &[], block_zero, &[]);

            builder.switch_to_block(dispatch_blk);
            let tid = builder.ins().load(
                types::I32,
                MemFlagsData::trusted(),
                v,
                heap.type_id_offset as i32,
            );
            emit_dispatch_by_vector_tid(builder, tids_ptr, tid, block_zero, |b, kind, vec_tid| {
                let arr_tid = kind.arr_type_id(heap);
                let lanes = kind.lanes();
                let a =
                    emit_load_payload_vec(b, heap, v, arr_tid, lanes, kind.clif_type(), block_zero);
                let res = emit_unary_dispatch(b, kind, opr_id, a, block_zero);
                let out = emit_tlab_alloc_vector_pair(
                    b, heap, ctx_ptr, res, arr_tid, lanes, vec_tid, block_zero,
                );
                b.ins().jump(epilogue_block, &[BlockArg::Value(out)]);
            });
            true
        }

        // JDK 17: (0:oprId, 1:vmClass, 2:eClass, 3:len, 4:v1, 5:v2, 6:v3, 7:defaultImpl)
        // JDK 21/25: (0:oprId, 1:vmClass, 2:mClass, 3:eClass, 4:len, 5:v1, 6:v2, 7:v3, 8:m, 9:defaultImpl)
        ("ternaryOp", 8 | 10) if isa.has_native_fma() => {
            let (v1_idx, v2_idx, v3_idx, mask_idx) = if nargs == 8 {
                (4, 5, 6, None)
            } else {
                (5, 6, 7, Some(8))
            };
            let tids_ptr = emit_load_vector_tids_checked(builder, heap, ctx_ptr, true, block_zero);
            let opr_id = builder.ins().ireduce(types::I32, raw_args[0]);
            let is_fma = builder
                .ins()
                .icmp_imm_s(IntCC::Equal, opr_id, VECTOR_OP_FMA);
            let v1 = raw_args[v1_idx];
            let v2 = raw_args[v2_idx];
            let v3 = raw_args[v3_idx];
            let mut cond = band_icmp_imm(builder, is_fma, IntCC::NotEqual, v1, 0);
            cond = band_icmp_imm(builder, cond, IntCC::NotEqual, v2, 0);
            cond = band_icmp_imm(builder, cond, IntCC::NotEqual, v3, 0);
            if let Some(mi) = mask_idx {
                let m_null = builder.ins().icmp_imm_s(IntCC::Equal, raw_args[mi], 0);
                cond = builder.ins().band(cond, m_null);
            }
            let check_tids = builder.create_block();
            builder.ins().brif(cond, check_tids, &[], block_zero, &[]);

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
            let eq12 = builder.ins().icmp(IntCC::Equal, tid1, tid2);
            let eq13 = builder.ins().icmp(IntCC::Equal, tid1, tid3);
            let all_eq = builder.ins().band(eq12, eq13);
            let dispatch_blk = builder.create_block();
            builder
                .ins()
                .brif(all_eq, dispatch_blk, &[], block_zero, &[]);

            builder.switch_to_block(dispatch_blk);
            for kind in [SimdLaneKind::F32X4, SimdLaneKind::F64X2] {
                let expected = builder.ins().load(
                    types::I32,
                    MemFlagsData::trusted(),
                    tids_ptr,
                    kind.vec_tid_offset(),
                );
                let nz = builder.ins().icmp_imm_s(IntCC::NotEqual, expected, 0);
                let eq = builder.ins().icmp(IntCC::Equal, tid1, expected);
                let hit = builder.ins().band(nz, eq);
                let hit_blk = builder.create_block();
                let next_blk = builder.create_block();
                builder.ins().brif(hit, hit_blk, &[], next_blk, &[]);
                builder.switch_to_block(hit_blk);
                let arr_tid = kind.arr_type_id(heap);
                let lanes = kind.lanes();
                let a = emit_load_payload_vec(
                    builder,
                    heap,
                    v1,
                    arr_tid,
                    lanes,
                    kind.clif_type(),
                    block_zero,
                );
                let b_vec = emit_load_payload_vec(
                    builder,
                    heap,
                    v2,
                    arr_tid,
                    lanes,
                    kind.clif_type(),
                    block_zero,
                );
                let c = emit_load_payload_vec(
                    builder,
                    heap,
                    v3,
                    arr_tid,
                    lanes,
                    kind.clif_type(),
                    block_zero,
                );
                let res = builder.ins().fma(a, b_vec, c);
                let out = emit_tlab_alloc_vector_pair(
                    builder, heap, ctx_ptr, res, arr_tid, lanes, expected, block_zero,
                );
                builder.ins().jump(epilogue_block, &[BlockArg::Value(out)]);
                builder.switch_to_block(next_blk);
            }
            builder.ins().jump(block_zero, &[]);
            true
        }

        // JDK 17: (0:oprId, 1:vClass, 2:eClass, 3:len, 4:v, 5:n, 6:defaultImpl)
        // JDK 21/25: (0:oprId, 1:vClass, 2:mClass, 3:eClass, 4:len, 5:v, 6:n, 7:m, 8:defaultImpl)
        ("broadcastInt", 7 | 9) => {
            let (v_idx, n_idx, mask_idx) = if nargs == 7 {
                (4, 5, None)
            } else {
                (5, 6, Some(7))
            };
            let tids_ptr = emit_load_vector_tids_checked(builder, heap, ctx_ptr, true, block_zero);
            let opr_id = builder.ins().ireduce(types::I32, raw_args[0]);
            let v = raw_args[v_idx];
            let n = builder.ins().ireduce(types::I32, raw_args[n_idx]);
            let mut cond = builder.ins().icmp_imm_s(IntCC::NotEqual, v, 0);
            if let Some(mi) = mask_idx {
                let m_null = builder.ins().icmp_imm_s(IntCC::Equal, raw_args[mi], 0);
                cond = builder.ins().band(cond, m_null);
            }
            let dispatch_blk = builder.create_block();
            builder.ins().brif(cond, dispatch_blk, &[], block_zero, &[]);

            builder.switch_to_block(dispatch_blk);
            let tid = builder.ins().load(
                types::I32,
                MemFlagsData::trusted(),
                v,
                heap.type_id_offset as i32,
            );
            emit_dispatch_by_vector_tid(builder, tids_ptr, tid, block_zero, |b, kind, vec_tid| {
                if kind.is_float() {
                    b.ins().jump(block_zero, &[]);
                    return;
                }
                let arr_tid = kind.arr_type_id(heap);
                let lanes = kind.lanes();
                let a =
                    emit_load_payload_vec(b, heap, v, arr_tid, lanes, kind.clif_type(), block_zero);
                let res = emit_shift_dispatch(b, kind, opr_id, a, n, block_zero);
                let out = emit_tlab_alloc_vector_pair(
                    b, heap, ctx_ptr, res, arr_tid, lanes, vec_tid, block_zero,
                );
                b.ins().jump(epilogue_block, &[BlockArg::Value(out)]);
            });
            true
        }

        // JDK 17: (0:oprId, 1:vClass, 2:eClass, 3:len, 4:v, 5:defaultImpl) -> J
        // JDK 21/25: (0:oprId, 1:vClass, 2:mClass, 3:eClass, 4:len, 5:v, 6:m, 7:defaultImpl) -> J
        ("reductionCoerced", 6 | 8) => {
            let (v_idx, mask_idx) = if nargs == 6 { (4, None) } else { (5, Some(6)) };
            let tids_ptr = emit_load_vector_tids_checked(builder, heap, ctx_ptr, true, block_zero);
            let opr_id = builder.ins().ireduce(types::I32, raw_args[0]);
            let v = raw_args[v_idx];
            let mut cond = builder.ins().icmp_imm_s(IntCC::NotEqual, v, 0);
            if let Some(mi) = mask_idx {
                let m_null = builder.ins().icmp_imm_s(IntCC::Equal, raw_args[mi], 0);
                cond = builder.ins().band(cond, m_null);
            }
            let dispatch_blk = builder.create_block();
            builder.ins().brif(cond, dispatch_blk, &[], block_zero, &[]);

            builder.switch_to_block(dispatch_blk);
            let tid = builder.ins().load(
                types::I32,
                MemFlagsData::trusted(),
                v,
                heap.type_id_offset as i32,
            );
            emit_dispatch_by_vector_tid(builder, tids_ptr, tid, block_zero, |b, kind, _vec_tid| {
                let arr_tid = kind.arr_type_id(heap);
                let lanes = kind.lanes();
                let a =
                    emit_load_payload_vec(b, heap, v, arr_tid, lanes, kind.clif_type(), block_zero);
                let bits = emit_reduction_dispatch(b, kind, opr_id, a, block_zero);
                b.ins().jump(epilogue_block, &[BlockArg::Value(bits)]);
            });
            true
        }

        // JDK 17/21/25: (0:vClass, 1:eClass, 2:len, 3:v, 4:i, 5:defaultImpl) -> J
        ("extract", 6) => {
            let tids_ptr = emit_load_vector_tids_checked(builder, heap, ctx_ptr, true, block_zero);
            let v = raw_args[3];
            let lane_i = builder.ins().ireduce(types::I32, raw_args[4]);
            let v_ok = builder.ins().icmp_imm_s(IntCC::NotEqual, v, 0);
            let dispatch_blk = builder.create_block();
            builder.ins().brif(v_ok, dispatch_blk, &[], block_zero, &[]);

            builder.switch_to_block(dispatch_blk);
            let tid = builder.ins().load(
                types::I32,
                MemFlagsData::trusted(),
                v,
                heap.type_id_offset as i32,
            );
            emit_dispatch_by_vector_tid(builder, tids_ptr, tid, block_zero, |b, kind, _vec_tid| {
                let in_bounds =
                    b.ins()
                        .icmp_imm_s(IntCC::UnsignedLessThan, lane_i, i64::from(kind.lanes()));
                let payload_blk = b.create_block();
                b.ins().brif(in_bounds, payload_blk, &[], block_zero, &[]);

                b.switch_to_block(payload_blk);
                let payload = b.ins().load(
                    types::I64,
                    MemFlagsData::trusted(),
                    v,
                    heap.header_size as i32,
                );
                let p_ok = b.ins().icmp_imm_s(IntCC::NotEqual, payload, 0);
                let check_arr = b.create_block();
                b.ins().brif(p_ok, check_arr, &[], block_zero, &[]);

                b.switch_to_block(check_arr);
                let arr_tid = b.ins().load(
                    types::I32,
                    MemFlagsData::trusted(),
                    payload,
                    heap.type_id_offset as i32,
                );
                let arr_len = b.ins().load(
                    types::I32,
                    MemFlagsData::trusted(),
                    payload,
                    heap.aux_offset as i32,
                );
                let ok1 =
                    b.ins()
                        .icmp_imm_s(IntCC::Equal, arr_tid, i64::from(kind.arr_type_id(heap)));
                let ok2 = b
                    .ins()
                    .icmp_imm_s(IntCC::Equal, arr_len, i64::from(kind.lanes()));
                let ok = b.ins().band(ok1, ok2);
                let load_blk = b.create_block();
                b.ins().brif(ok, load_blk, &[], block_zero, &[]);

                b.switch_to_block(load_blk);
                let idx64 = b.ins().uextend(types::I64, lane_i);
                let byte_off = if kind.elem_shift() == 0 {
                    idx64
                } else {
                    b.ins().ishl_imm_s(idx64, i64::from(kind.elem_shift()))
                };
                let elem_addr = b.ins().iadd(payload, byte_off);
                let hdr = heap.header_size as i32;
                let bits = match kind {
                    SimdLaneKind::I8X16 => {
                        let v8 = b
                            .ins()
                            .load(types::I8, MemFlagsData::trusted(), elem_addr, hdr);
                        b.ins().sextend(types::I64, v8)
                    }
                    SimdLaneKind::I16X8 => {
                        let v16 = b
                            .ins()
                            .load(types::I16, MemFlagsData::trusted(), elem_addr, hdr);
                        b.ins().sextend(types::I64, v16)
                    }
                    SimdLaneKind::I32X4 | SimdLaneKind::F32X4 => {
                        let v32 = b
                            .ins()
                            .load(types::I32, MemFlagsData::trusted(), elem_addr, hdr);
                        b.ins().sextend(types::I64, v32)
                    }
                    SimdLaneKind::I64X2 | SimdLaneKind::F64X2 => {
                        b.ins()
                            .load(types::I64, MemFlagsData::trusted(), elem_addr, hdr)
                    }
                };
                b.ins().jump(epilogue_block, &[BlockArg::Value(bits)]);
            });
            true
        }

        // JDK 17/21/25: (0:vClass, 1:eClass, 2:len, 3:v, 4:i, 5:val:J, 6:defaultImpl) -> Vector
        ("insert", 7) => {
            let tids_ptr = emit_load_vector_tids_checked(builder, heap, ctx_ptr, true, block_zero);
            let v = raw_args[3];
            let lane_i = builder.ins().ireduce(types::I32, raw_args[4]);
            let val_bits = raw_args[5];
            let v_ok = builder.ins().icmp_imm_s(IntCC::NotEqual, v, 0);
            let dispatch_blk = builder.create_block();
            builder.ins().brif(v_ok, dispatch_blk, &[], block_zero, &[]);

            builder.switch_to_block(dispatch_blk);
            let tid = builder.ins().load(
                types::I32,
                MemFlagsData::trusted(),
                v,
                heap.type_id_offset as i32,
            );
            emit_dispatch_by_vector_tid(builder, tids_ptr, tid, block_zero, |b, kind, vec_tid| {
                let in_bounds =
                    b.ins()
                        .icmp_imm_s(IntCC::UnsignedLessThan, lane_i, i64::from(kind.lanes()));
                let load_blk = b.create_block();
                b.ins().brif(in_bounds, load_blk, &[], block_zero, &[]);

                b.switch_to_block(load_blk);
                let arr_tid = kind.arr_type_id(heap);
                let lanes = kind.lanes();
                let vec =
                    emit_load_payload_vec(b, heap, v, arr_tid, lanes, kind.clif_type(), block_zero);
                // Allocate new pair (payload array is at `out - 32`), overwrite lane `i` before
                // returning (single-threaded ownership until returned to caller).
                let out = emit_tlab_alloc_vector_pair(
                    b, heap, ctx_ptr, vec, arr_tid, lanes, vec_tid, block_zero,
                );
                let out_arr = b.ins().iadd_imm_s(out, -32);
                let idx64 = b.ins().uextend(types::I64, lane_i);
                let byte_off = if kind.elem_shift() == 0 {
                    idx64
                } else {
                    b.ins().ishl_imm_s(idx64, i64::from(kind.elem_shift()))
                };
                let elem_addr = b.ins().iadd(out_arr, byte_off);
                let hdr = heap.header_size as i32;
                match kind {
                    SimdLaneKind::I8X16 => {
                        let v8 = b.ins().ireduce(types::I8, val_bits);
                        b.ins().store(MemFlagsData::trusted(), v8, elem_addr, hdr);
                    }
                    SimdLaneKind::I16X8 => {
                        let v16 = b.ins().ireduce(types::I16, val_bits);
                        b.ins().store(MemFlagsData::trusted(), v16, elem_addr, hdr);
                    }
                    SimdLaneKind::I32X4 | SimdLaneKind::F32X4 => {
                        let v32 = b.ins().ireduce(types::I32, val_bits);
                        b.ins().store(MemFlagsData::trusted(), v32, elem_addr, hdr);
                    }
                    SimdLaneKind::I64X2 | SimdLaneKind::F64X2 => {
                        b.ins()
                            .store(MemFlagsData::trusted(), val_bits, elem_addr, hdr);
                    }
                }
                b.ins().jump(epilogue_block, &[BlockArg::Value(out)]);
            });
            true
        }

        // JDK 17/21/25: (0:vClass, 1:mClass, 2:eClass, 3:len, 4:v1, 5:v2, 6:m, 7:defaultImpl)
        ("blend", 8) => {
            let tids_ptr = emit_load_vector_tids_checked(builder, heap, ctx_ptr, true, block_zero);
            let v1 = raw_args[4];
            let v2 = raw_args[5];
            let m = raw_args[6];
            let c1 = builder.ins().icmp_imm_s(IntCC::NotEqual, v1, 0);
            let c2 = builder.ins().icmp_imm_s(IntCC::NotEqual, v2, 0);
            let c3 = builder.ins().icmp_imm_s(IntCC::NotEqual, m, 0);
            let c12 = builder.ins().band(c1, c2);
            let all_nn = builder.ins().band(c12, c3);
            let check_tids = builder.create_block();
            builder.ins().brif(all_nn, check_tids, &[], block_zero, &[]);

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
            let mtid = builder.ins().load(
                types::I32,
                MemFlagsData::trusted(),
                m,
                heap.type_id_offset as i32,
            );
            let same = builder.ins().icmp(IntCC::Equal, tid1, tid2);
            let dispatch_blk = builder.create_block();
            builder.ins().brif(same, dispatch_blk, &[], block_zero, &[]);

            builder.switch_to_block(dispatch_blk);
            emit_dispatch_by_vector_tid(builder, tids_ptr, tid1, block_zero, |b, kind, vec_tid| {
                let expected_mtid = b.ins().load(
                    types::I32,
                    MemFlagsData::trusted(),
                    tids_ptr,
                    kind.mask_tid_offset(),
                );
                let m_nz = b.ins().icmp_imm_s(IntCC::NotEqual, expected_mtid, 0);
                let m_eq = b.ins().icmp(IntCC::Equal, mtid, expected_mtid);
                let m_ok = b.ins().band(m_nz, m_eq);
                let run_blk = b.create_block();
                b.ins().brif(m_ok, run_blk, &[], block_zero, &[]);

                b.switch_to_block(run_blk);
                let arr_tid = kind.arr_type_id(heap);
                let lanes = kind.lanes();
                let a = emit_load_payload_vec(
                    b,
                    heap,
                    v1,
                    arr_tid,
                    lanes,
                    kind.clif_type(),
                    block_zero,
                );
                let rhs = emit_load_payload_vec(
                    b,
                    heap,
                    v2,
                    arr_tid,
                    lanes,
                    kind.clif_type(),
                    block_zero,
                );
                let m_bytes = emit_load_payload_vec(
                    b,
                    heap,
                    m,
                    heap.type_id_boolean_array,
                    lanes,
                    types::I8X16,
                    block_zero,
                );
                let blended = emit_blend_with_mask_bytes(b, kind, a, rhs, m_bytes);
                let out = emit_tlab_alloc_vector_pair(
                    b, heap, ctx_ptr, blended, arr_tid, lanes, vec_tid, block_zero,
                );
                b.ins().jump(epilogue_block, &[BlockArg::Value(out)]);
            });
            true
        }

        // JDK 17: (0:cond, 1:vClass, 2:mClass, 3:eClass, 4:len, 5:v1, 6:v2, 7:defaultImpl)
        // JDK 21/25: (0:cond, 1:vClass, 2:mClass, 3:eClass, 4:len, 5:v1, 6:v2, 7:m, 8:defaultImpl)
        ("compare", 8 | 9) => {
            let mask_idx = (nargs == 9).then_some(7);
            let tids_ptr = emit_load_vector_tids_checked(builder, heap, ctx_ptr, true, block_zero);
            let cond_id = builder.ins().ireduce(types::I32, raw_args[0]);
            let v1 = raw_args[5];
            let v2 = raw_args[6];
            let mut cond = builder.ins().icmp_imm_s(IntCC::NotEqual, v1, 0);
            cond = band_icmp_imm(builder, cond, IntCC::NotEqual, v2, 0);
            if let Some(mi) = mask_idx {
                let m_null = builder.ins().icmp_imm_s(IntCC::Equal, raw_args[mi], 0);
                cond = builder.ins().band(cond, m_null);
            }
            let check_tids = builder.create_block();
            builder.ins().brif(cond, check_tids, &[], block_zero, &[]);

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
            let same = builder.ins().icmp(IntCC::Equal, tid1, tid2);
            let dispatch_blk = builder.create_block();
            builder.ins().brif(same, dispatch_blk, &[], block_zero, &[]);

            builder.switch_to_block(dispatch_blk);
            emit_dispatch_by_vector_tid(
                builder,
                tids_ptr,
                tid1,
                block_zero,
                |b, kind, _vec_tid| {
                    let mask_tid = b.ins().load(
                        types::I32,
                        MemFlagsData::trusted(),
                        tids_ptr,
                        kind.mask_tid_offset(),
                    );
                    let mask_ok = b.ins().icmp_imm_s(IntCC::NotEqual, mask_tid, 0);
                    let run_blk = b.create_block();
                    b.ins().brif(mask_ok, run_blk, &[], block_zero, &[]);

                    b.switch_to_block(run_blk);
                    let arr_tid = kind.arr_type_id(heap);
                    let lanes = kind.lanes();
                    let a = emit_load_payload_vec(
                        b,
                        heap,
                        v1,
                        arr_tid,
                        lanes,
                        kind.clif_type(),
                        block_zero,
                    );
                    let rhs = emit_load_payload_vec(
                        b,
                        heap,
                        v2,
                        arr_tid,
                        lanes,
                        kind.clif_type(),
                        block_zero,
                    );
                    let packed = emit_compare_dispatch(b, kind, cond_id, a, rhs, block_zero);
                    let out = emit_tlab_alloc_vector_pair(
                        b,
                        heap,
                        ctx_ptr,
                        packed,
                        heap.type_id_boolean_array,
                        lanes,
                        mask_tid,
                        block_zero,
                    );
                    b.ins().jump(epilogue_block, &[BlockArg::Value(out)]);
                },
            );
            true
        }

        // JDK 17/21: (0:vClass, 1:eClass, 2:len, 3:base, 4:offset:J, 5:v, 6:container, 7:idx, 8:defaultImpl)
        // JDK 25:    (0:vClass, 1:eClass, 2:len, 3:base, 4:offset:J, 5:fromSeg:Z, 6:v, 7:container, 8:idx:J, 9:defaultImpl)
        ("store", 9 | 10) => {
            let (from_seg_idx, v_idx) = if nargs == 10 { (Some(5), 6) } else { (None, 5) };
            let tids_ptr = emit_load_vector_tids_checked(builder, heap, ctx_ptr, true, block_zero);
            let base = raw_args[3];
            let offset = raw_args[4];
            let v = raw_args[v_idx];
            let mut cond = builder.ins().icmp_imm_s(IntCC::NotEqual, base, 0);
            cond = band_icmp_imm(builder, cond, IntCC::NotEqual, v, 0);
            cond = band_icmp_imm(builder, cond, IntCC::SignedGreaterThanOrEqual, offset, 0);
            if let Some(fsi) = from_seg_idx {
                let fs = builder.ins().ireduce(types::I32, raw_args[fsi]);
                let not_seg = builder.ins().icmp_imm_s(IntCC::Equal, fs, 0);
                cond = builder.ins().band(cond, not_seg);
            }
            let dispatch_blk = builder.create_block();
            builder.ins().brif(cond, dispatch_blk, &[], block_zero, &[]);

            builder.switch_to_block(dispatch_blk);
            let tid = builder.ins().load(
                types::I32,
                MemFlagsData::trusted(),
                v,
                heap.type_id_offset as i32,
            );
            let base_tid = builder.ins().load(
                types::I32,
                MemFlagsData::trusted(),
                base,
                heap.type_id_offset as i32,
            );
            let base_len = builder.ins().load(
                types::I32,
                MemFlagsData::trusted(),
                base,
                heap.aux_offset as i32,
            );
            emit_dispatch_by_vector_tid(builder, tids_ptr, tid, block_zero, |b, kind, _vec_tid| {
                let arr_tid = kind.arr_type_id(heap);
                let lanes = kind.lanes();
                let base_tid_ok = b
                    .ins()
                    .icmp_imm_s(IntCC::Equal, base_tid, i64::from(arr_tid));
                let base_len64 = b.ins().uextend(types::I64, base_len);
                let base_bytes = if kind.elem_shift() == 0 {
                    base_len64
                } else {
                    b.ins().ishl_imm_s(base_len64, i64::from(kind.elem_shift()))
                };
                let end_off = b.ins().iadd_imm_s(offset, 16);
                let bounds_ok = b
                    .ins()
                    .icmp(IntCC::UnsignedLessThanOrEqual, end_off, base_bytes);
                let ok = b.ins().band(base_tid_ok, bounds_ok);
                let store_blk = b.create_block();
                b.ins().brif(ok, store_blk, &[], block_zero, &[]);

                b.switch_to_block(store_blk);
                let vec =
                    emit_load_payload_vec(b, heap, v, arr_tid, lanes, kind.clif_type(), block_zero);
                let dst = b.ins().iadd(base, offset);
                b.ins()
                    .store(MemFlagsData::new(), vec, dst, heap.header_size as i32);
                let zero = b.ins().iconst(types::I64, 0);
                b.ins().jump(epilogue_block, &[BlockArg::Value(zero)]);
            });
            true
        }

        // JDK 17/21/25: (0:cond, 1:mClass, 2:eClass, 3:len, 4:m1, 5:m2, 6:defaultImpl) -> Z
        ("test", 7) if descriptor.ends_with(")Z") => {
            let tids_ptr = emit_load_vector_tids_checked(builder, heap, ctx_ptr, true, block_zero);
            let cond_id = builder.ins().ireduce(types::I32, raw_args[0]);
            let m1 = raw_args[4];
            let m2 = raw_args[5];
            // Standard `anyTrue()` / `allTrue()` pass `m1 == m2` non-null (`BT_NE` / `BT_OVERFLOW`).
            let nn = builder.ins().icmp_imm_s(IntCC::NotEqual, m1, 0);
            let same = builder.ins().icmp(IntCC::Equal, m1, m2);
            let ok = builder.ins().band(nn, same);
            let dispatch_blk = builder.create_block();
            builder.ins().brif(ok, dispatch_blk, &[], block_zero, &[]);

            builder.switch_to_block(dispatch_blk);
            let mtid = builder.ins().load(
                types::I32,
                MemFlagsData::trusted(),
                m1,
                heap.type_id_offset as i32,
            );
            for kind in SimdLaneKind::ALL {
                let expected = builder.ins().load(
                    types::I32,
                    MemFlagsData::trusted(),
                    tids_ptr,
                    kind.mask_tid_offset(),
                );
                let nz = builder.ins().icmp_imm_s(IntCC::NotEqual, expected, 0);
                let eq = builder.ins().icmp(IntCC::Equal, mtid, expected);
                let is_kind = builder.ins().band(nz, eq);
                let hit_blk = builder.create_block();
                let next_blk = builder.create_block();
                builder.ins().brif(is_kind, hit_blk, &[], next_blk, &[]);
                builder.switch_to_block(hit_blk);

                let m_bytes = emit_load_payload_vec(
                    builder,
                    heap,
                    m1,
                    heap.type_id_boolean_array,
                    kind.lanes(),
                    types::I8X16,
                    block_zero,
                );
                // `anyTrue`: `cond == BT_NE` (all unused trailing bytes in 32B array are 0).
                let is_any = builder.ins().icmp_imm_s(IntCC::Equal, cond_id, BT_NE);
                let any_blk = builder.create_block();
                let check_all_blk = builder.create_block();
                builder.ins().brif(is_any, any_blk, &[], check_all_blk, &[]);

                builder.switch_to_block(any_blk);
                let any_b = builder.ins().vany_true(m_bytes);
                let any_i64 = builder.ins().uextend(types::I64, any_b);
                builder
                    .ins()
                    .jump(epilogue_block, &[BlockArg::Value(any_i64)]);

                // `allTrue`: `cond == BT_OVERFLOW` (only for full 16-lane `I8X16` via `vall_true`,
                // or lane-width check for 8/4/2-lane masks).
                builder.switch_to_block(check_all_blk);
                let is_all = builder.ins().icmp_imm_s(IntCC::Equal, cond_id, BT_OVERFLOW);
                let all_blk = builder.create_block();
                builder.ins().brif(is_all, all_blk, &[], block_zero, &[]);

                builder.switch_to_block(all_blk);
                let all_b = match kind {
                    SimdLaneKind::I8X16 => builder.ins().vall_true(m_bytes),
                    SimdLaneKind::I16X8 => {
                        let w16 = builder.ins().swiden_low(m_bytes);
                        builder.ins().vall_true(w16)
                    }
                    SimdLaneKind::I32X4 | SimdLaneKind::F32X4 => {
                        let w16 = builder.ins().swiden_low(m_bytes);
                        let w32 = builder.ins().swiden_low(w16);
                        builder.ins().vall_true(w32)
                    }
                    SimdLaneKind::I64X2 | SimdLaneKind::F64X2 => {
                        let w16 = builder.ins().swiden_low(m_bytes);
                        let w32 = builder.ins().swiden_low(w16);
                        let w64 = builder.ins().swiden_low(w32);
                        builder.ins().vall_true(w64)
                    }
                };
                let all_i64 = builder.ins().uextend(types::I64, all_b);
                builder
                    .ins()
                    .jump(epilogue_block, &[BlockArg::Value(all_i64)]);

                builder.switch_to_block(next_blk);
            }
            builder.ins().jump(block_zero, &[]);
            true
        }

        _ => false,
    }
}
