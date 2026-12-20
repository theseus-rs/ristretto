//! Low-level 128-bit Cranelift SIMD IR emission helpers.

use super::{
    BT_EQ, BT_GE, BT_GT, BT_LE, BT_LT, BT_NE, BT_UGE, BT_UGT, BT_ULE, BT_ULT, SimdLaneKind,
    VECTOR_OP_ABS, VECTOR_OP_ADD, VECTOR_OP_AND, VECTOR_OP_DIV, VECTOR_OP_LSHIFT, VECTOR_OP_MAX,
    VECTOR_OP_MIN, VECTOR_OP_MUL, VECTOR_OP_NEG, VECTOR_OP_OR, VECTOR_OP_RSHIFT, VECTOR_OP_SADD,
    VECTOR_OP_SQRT, VECTOR_OP_SSUB, VECTOR_OP_SUADD, VECTOR_OP_SUB, VECTOR_OP_SUSUB,
    VECTOR_OP_UMAX, VECTOR_OP_UMIN, VECTOR_OP_URSHIFT, VECTOR_OP_XOR,
};
use crate::fast::abi::{FastJitContext, FastVectorTypeIds, FlatHeapAbi};
use crate::fast::wasm_backend::CompileTarget;
use cranelift::codegen::ir::{AtomicRmwOp, BlockArg, MemFlagsData};
use cranelift::prelude::*;

/// Helper combining `acc & (lhs <cc> imm)` without overlapping `&mut FunctionBuilder` borrows.
pub(super) fn band_icmp_imm(
    builder: &mut FunctionBuilder<'_>,
    acc: Value,
    cc: IntCC,
    lhs: Value,
    imm: i64,
) -> Value {
    let cmp = builder.ins().icmp_imm_s(cc, lhs, imm);
    builder.ins().band(acc, cmp)
}

/// Emits atomic release OR on `BlockHeader::obj_start_bitmap` for `obj_ptr` (matching `compiler.rs`).
fn emit_obj_start_bitmap_set(
    builder: &mut FunctionBuilder<'_>,
    heap: &FlatHeapAbi,
    obj_ptr: Value,
) {
    let blk = builder.ins().band_imm_s(obj_ptr, !(heap.block_mask as i64));
    let word_bits = builder
        .ins()
        .band_imm_s(obj_ptr, (heap.block_mask & !0x3FF) as i64);
    let word_byte_off = builder.ins().ushr_imm_s(word_bits, 7);
    let word_base = builder.ins().iadd(blk, word_byte_off);
    let word_addr = builder
        .ins()
        .iadd_imm_s(word_base, i64::from(heap.obj_start_bitmap_offset));
    let bit_idx = builder.ins().ushr_imm_s(obj_ptr, 4);
    let one = builder.ins().iconst(types::I64, 1);
    let bit_mask = builder.ins().ishl(one, bit_idx);
    builder.ins().atomic_rmw(
        types::I64,
        MemFlagsData::trusted(),
        AtomicRmwOp::Or,
        word_addr,
        bit_mask,
    );
}

/// Allocates a 32-byte backing primitive array (containing `payload_vec` at `+16`) and a 32-byte
/// `*128Vector` / `*128Mask` wrapper object (pointing to the array at `+16`) in a single 64-byte
/// TLAB bump. Branches to `fallback_block` if the TLAB cannot fit 64 bytes.
pub(super) fn emit_tlab_alloc_vector_pair(
    builder: &mut FunctionBuilder<'_>,
    heap: &FlatHeapAbi,
    ctx_ptr: Value,
    payload_vec: Value,
    arr_tid: u32,
    lanes: u32,
    wrapper_tid: Value,
    fallback_block: Block,
) -> Value {
    let cur = builder.ins().load(
        types::I64,
        MemFlagsData::trusted(),
        ctx_ptr,
        FastJitContext::TLAB_CURSOR_OFFSET,
    );
    let lim = builder.ins().load(
        types::I64,
        MemFlagsData::trusted(),
        ctx_ptr,
        FastJitContext::TLAB_LIMIT_OFFSET,
    );
    let next = builder.ins().iadd_imm_s(cur, 64);
    let fits = builder
        .ins()
        .icmp(IntCC::UnsignedLessThanOrEqual, next, lim);
    let init_block = builder.create_block();
    builder
        .ins()
        .brif(fits, init_block, &[], fallback_block, &[]);

    builder.switch_to_block(init_block);
    builder.ins().store(
        MemFlagsData::trusted(),
        next,
        ctx_ptr,
        FastJitContext::TLAB_CURSOR_OFFSET,
    );
    let objs = builder.ins().load(
        types::I64,
        MemFlagsData::trusted(),
        ctx_ptr,
        FastJitContext::LOCAL_ALLOC_OBJECTS_OFFSET,
    );
    let objs_next = builder.ins().iadd_imm_s(objs, 2);
    builder.ins().store(
        MemFlagsData::trusted(),
        objs_next,
        ctx_ptr,
        FastJitContext::LOCAL_ALLOC_OBJECTS_OFFSET,
    );

    let mark_word = builder.ins().load(
        types::I64,
        MemFlagsData::trusted(),
        ctx_ptr,
        FastJitContext::ALLOC_MARK_WORD_OFFSET,
    );

    // Object 1 at `cur`: 32-byte primitive array (16-byte header + 16-byte SIMD payload).
    builder.ins().store(
        MemFlagsData::trusted(),
        payload_vec,
        cur,
        heap.header_size as i32,
    );
    builder.ins().store(
        MemFlagsData::trusted(),
        mark_word,
        cur,
        heap.mark_word_offset as i32,
    );
    let arr_tid_val = builder.ins().iconst(types::I32, i64::from(arr_tid));
    builder.ins().store(
        MemFlagsData::trusted(),
        arr_tid_val,
        cur,
        heap.type_id_offset as i32,
    );
    let lanes_val = builder.ins().iconst(types::I32, i64::from(lanes));
    builder.ins().store(
        MemFlagsData::trusted(),
        lanes_val,
        cur,
        heap.aux_offset as i32,
    );
    emit_obj_start_bitmap_set(builder, heap, cur);

    // Object 2 at `cur + 32`: 32-byte concrete Vector / Mask wrapper (`payload` field at +16).
    let vec_obj = builder.ins().iadd_imm_s(cur, 32);
    builder.ins().store(
        MemFlagsData::trusted(),
        cur,
        vec_obj,
        heap.header_size as i32,
    );
    let zero64 = builder.ins().iconst(types::I64, 0);
    builder.ins().store(
        MemFlagsData::trusted(),
        zero64,
        vec_obj,
        (heap.header_size + 8) as i32,
    );
    builder.ins().store(
        MemFlagsData::trusted(),
        mark_word,
        vec_obj,
        heap.mark_word_offset as i32,
    );
    builder.ins().store(
        MemFlagsData::trusted(),
        wrapper_tid,
        vec_obj,
        heap.type_id_offset as i32,
    );
    let zero32 = builder.ins().iconst(types::I32, 0);
    builder.ins().store(
        MemFlagsData::trusted(),
        zero32,
        vec_obj,
        heap.aux_offset as i32,
    );
    emit_obj_start_bitmap_set(builder, heap, vec_obj);

    vec_obj
}

/// Validates and loads the 16-byte SIMD payload array from a concrete `*128Vector` / `*128Mask`.
pub(super) fn emit_load_payload_vec(
    builder: &mut FunctionBuilder<'_>,
    heap: &FlatHeapAbi,
    vec_obj: Value,
    expected_arr_tid: u32,
    expected_lanes: u32,
    clif_ty: Type,
    fallback_block: Block,
) -> Value {
    let payload = builder.ins().load(
        types::I64,
        MemFlagsData::trusted(),
        vec_obj,
        heap.header_size as i32,
    );
    let non_null = builder.ins().icmp_imm_s(IntCC::NotEqual, payload, 0);
    let check_hdr = builder.create_block();
    builder
        .ins()
        .brif(non_null, check_hdr, &[], fallback_block, &[]);

    builder.switch_to_block(check_hdr);
    let actual_tid = builder.ins().load(
        types::I32,
        MemFlagsData::trusted(),
        payload,
        heap.type_id_offset as i32,
    );
    let actual_len = builder.ins().load(
        types::I32,
        MemFlagsData::trusted(),
        payload,
        heap.aux_offset as i32,
    );
    let tid_ok = builder
        .ins()
        .icmp_imm_s(IntCC::Equal, actual_tid, i64::from(expected_arr_tid));
    let len_ok = builder
        .ins()
        .icmp_imm_s(IntCC::Equal, actual_len, i64::from(expected_lanes));
    let hdr_ok = builder.ins().band(tid_ok, len_ok);
    let load_blk = builder.create_block();
    builder
        .ins()
        .brif(hdr_ok, load_blk, &[], fallback_block, &[]);

    builder.switch_to_block(load_blk);
    builder.ins().load(
        clif_ty,
        MemFlagsData::trusted(),
        payload,
        heap.header_size as i32,
    )
}

/// Portable `I8X16` lane-wise multiply: native `imul` on `AArch64` NEON, widen-mul-`unarrow` on x64.
fn emit_i8x16_mul(
    builder: &mut FunctionBuilder<'_>,
    isa: CompileTarget<'_>,
    a: Value,
    b: Value,
) -> Value {
    if isa.name() == "aarch64" {
        return builder.ins().imul(a, b);
    }
    let a_lo = builder.ins().swiden_low(a);
    let b_lo = builder.ins().swiden_low(b);
    let a_hi = builder.ins().swiden_high(a);
    let b_hi = builder.ins().swiden_high(b);
    let p_lo = builder.ins().imul(a_lo, b_lo);
    let p_hi = builder.ins().imul(a_hi, b_hi);
    let mask_scalar = builder.ins().iconst(types::I16, 0x00FF);
    let mask_vec = builder.ins().splat(types::I16X8, mask_scalar);
    let m_lo = builder.ins().band(p_lo, mask_vec);
    let m_hi = builder.ins().band(p_hi, mask_vec);
    // Every lane in `m_lo` / `m_hi` is in `0..=255` (non-negative signed `i16`), so `unarrow`
    // packs the exact low 8 bits of all 16 products with zero saturation loss.
    builder.ins().unarrow(m_lo, m_hi)
}

/// Emits a known-opcode binary SIMD operation (for Tier 2 compile-time constant opcodes).
pub(super) fn emit_binary_const_op(
    builder: &mut FunctionBuilder<'_>,
    isa: CompileTarget<'_>,
    kind: SimdLaneKind,
    op: i64,
    a: Value,
    b: Value,
) -> Option<Value> {
    if kind.is_float() {
        match op {
            VECTOR_OP_ADD => Some(builder.ins().fadd(a, b)),
            VECTOR_OP_SUB => Some(builder.ins().fsub(a, b)),
            VECTOR_OP_MUL => Some(builder.ins().fmul(a, b)),
            VECTOR_OP_DIV => Some(builder.ins().fdiv(a, b)),
            VECTOR_OP_MIN => Some(builder.ins().fmin(a, b)),
            VECTOR_OP_MAX => Some(builder.ins().fmax(a, b)),
            _ => None,
        }
    } else {
        match op {
            VECTOR_OP_ADD => Some(builder.ins().iadd(a, b)),
            VECTOR_OP_SUB => Some(builder.ins().isub(a, b)),
            VECTOR_OP_MUL => Some(if kind == SimdLaneKind::I8X16 {
                emit_i8x16_mul(builder, isa, a, b)
            } else {
                builder.ins().imul(a, b)
            }),
            VECTOR_OP_MIN => Some(builder.ins().smin(a, b)),
            VECTOR_OP_MAX => Some(builder.ins().smax(a, b)),
            VECTOR_OP_AND => Some(builder.ins().band(a, b)),
            VECTOR_OP_OR => Some(builder.ins().bor(a, b)),
            VECTOR_OP_XOR => Some(builder.ins().bxor(a, b)),
            VECTOR_OP_UMIN => Some(builder.ins().umin(a, b)),
            VECTOR_OP_UMAX => Some(builder.ins().umax(a, b)),
            VECTOR_OP_SADD if matches!(kind, SimdLaneKind::I8X16 | SimdLaneKind::I16X8) => {
                Some(builder.ins().sadd_sat(a, b))
            }
            VECTOR_OP_SSUB if matches!(kind, SimdLaneKind::I8X16 | SimdLaneKind::I16X8) => {
                Some(builder.ins().ssub_sat(a, b))
            }
            VECTOR_OP_SUADD if matches!(kind, SimdLaneKind::I8X16 | SimdLaneKind::I16X8) => {
                Some(builder.ins().uadd_sat(a, b))
            }
            VECTOR_OP_SUSUB if matches!(kind, SimdLaneKind::I8X16 | SimdLaneKind::I16X8) => {
                Some(builder.ins().usub_sat(a, b))
            }
            _ => None,
        }
    }
}

/// Emits a known-opcode unary SIMD operation.
pub(super) fn emit_unary_const_op(
    builder: &mut FunctionBuilder<'_>,
    kind: SimdLaneKind,
    op: i64,
    a: Value,
) -> Option<Value> {
    if kind.is_float() {
        match op {
            VECTOR_OP_ABS => Some(builder.ins().fabs(a)),
            VECTOR_OP_NEG => Some(builder.ins().fneg(a)),
            VECTOR_OP_SQRT => Some(builder.ins().sqrt(a)),
            _ => None,
        }
    } else {
        match op {
            VECTOR_OP_ABS => Some(builder.ins().iabs(a)),
            VECTOR_OP_NEG => Some(builder.ins().ineg(a)),
            _ => None,
        }
    }
}

/// Emits a runtime-dispatched binary SIMD operation for Tier 1 `VectorSupport.binaryOp`.
pub(super) fn emit_binary_dispatch(
    builder: &mut FunctionBuilder<'_>,
    isa: CompileTarget<'_>,
    kind: SimdLaneKind,
    opr_id: Value,
    a: Value,
    b: Value,
    fallback_block: Block,
) -> Value {
    let ops: &[i64] = if kind.is_float() {
        &[
            VECTOR_OP_ADD,
            VECTOR_OP_SUB,
            VECTOR_OP_MUL,
            VECTOR_OP_DIV,
            VECTOR_OP_MIN,
            VECTOR_OP_MAX,
        ]
    } else if matches!(kind, SimdLaneKind::I8X16 | SimdLaneKind::I16X8) {
        &[
            VECTOR_OP_ADD,
            VECTOR_OP_SUB,
            VECTOR_OP_MUL,
            VECTOR_OP_MIN,
            VECTOR_OP_MAX,
            VECTOR_OP_AND,
            VECTOR_OP_OR,
            VECTOR_OP_XOR,
            VECTOR_OP_SADD,
            VECTOR_OP_SSUB,
            VECTOR_OP_SUADD,
            VECTOR_OP_SUSUB,
            VECTOR_OP_UMIN,
            VECTOR_OP_UMAX,
        ]
    } else {
        &[
            VECTOR_OP_ADD,
            VECTOR_OP_SUB,
            VECTOR_OP_MUL,
            VECTOR_OP_MIN,
            VECTOR_OP_MAX,
            VECTOR_OP_AND,
            VECTOR_OP_OR,
            VECTOR_OP_XOR,
            VECTOR_OP_UMIN,
            VECTOR_OP_UMAX,
        ]
    };

    let merge = builder.create_block();
    builder.append_block_param(merge, kind.clif_type());

    for &op in ops {
        let is_op = builder.ins().icmp_imm_s(IntCC::Equal, opr_id, op);
        let hit_blk = builder.create_block();
        let next_blk = builder.create_block();
        builder.ins().brif(is_op, hit_blk, &[], next_blk, &[]);
        builder.switch_to_block(hit_blk);
        if let Some(res) = emit_binary_const_op(builder, isa, kind, op, a, b) {
            builder.ins().jump(merge, &[BlockArg::Value(res)]);
        } else {
            builder.ins().jump(fallback_block, &[]);
        }
        builder.switch_to_block(next_blk);
    }
    builder.ins().jump(fallback_block, &[]);

    builder.switch_to_block(merge);
    builder.block_params(merge)[0]
}

/// Emits a runtime-dispatched unary SIMD operation for Tier 1 `VectorSupport.unaryOp`.
pub(super) fn emit_unary_dispatch(
    builder: &mut FunctionBuilder<'_>,
    kind: SimdLaneKind,
    opr_id: Value,
    a: Value,
    fallback_block: Block,
) -> Value {
    let ops: &[i64] = if kind.is_float() {
        &[VECTOR_OP_ABS, VECTOR_OP_NEG, VECTOR_OP_SQRT]
    } else {
        &[VECTOR_OP_ABS, VECTOR_OP_NEG]
    };
    let merge = builder.create_block();
    builder.append_block_param(merge, kind.clif_type());

    for &op in ops {
        let is_op = builder.ins().icmp_imm_s(IntCC::Equal, opr_id, op);
        let hit_blk = builder.create_block();
        let next_blk = builder.create_block();
        builder.ins().brif(is_op, hit_blk, &[], next_blk, &[]);
        builder.switch_to_block(hit_blk);
        if let Some(res) = emit_unary_const_op(builder, kind, op, a) {
            builder.ins().jump(merge, &[BlockArg::Value(res)]);
        } else {
            builder.ins().jump(fallback_block, &[]);
        }
        builder.switch_to_block(next_blk);
    }
    builder.ins().jump(fallback_block, &[]);

    builder.switch_to_block(merge);
    builder.block_params(merge)[0]
}

/// Emits a runtime-dispatched lane shift for Tier 1 `VectorSupport.broadcastInt`.
pub(super) fn emit_shift_dispatch(
    builder: &mut FunctionBuilder<'_>,
    kind: SimdLaneKind,
    opr_id: Value,
    a: Value,
    shift_raw: Value,
    fallback_block: Block,
) -> Value {
    if kind.is_float() {
        builder.ins().jump(fallback_block, &[]);
        let dead = builder.create_block();
        builder.switch_to_block(dead);
        return a;
    }
    let mask = i64::from(kind.elem_bits() - 1);
    let shift = builder.ins().band_imm_s(shift_raw, mask);
    let merge = builder.create_block();
    builder.append_block_param(merge, kind.clif_type());

    for &op in &[VECTOR_OP_LSHIFT, VECTOR_OP_RSHIFT, VECTOR_OP_URSHIFT] {
        let is_op = builder.ins().icmp_imm_s(IntCC::Equal, opr_id, op);
        let hit_blk = builder.create_block();
        let next_blk = builder.create_block();
        builder.ins().brif(is_op, hit_blk, &[], next_blk, &[]);
        builder.switch_to_block(hit_blk);
        let res = match op {
            VECTOR_OP_LSHIFT => builder.ins().ishl(a, shift),
            VECTOR_OP_RSHIFT => builder.ins().sshr(a, shift),
            _ => builder.ins().ushr(a, shift),
        };
        builder.ins().jump(merge, &[BlockArg::Value(res)]);
        builder.switch_to_block(next_blk);
    }
    builder.ins().jump(fallback_block, &[]);

    builder.switch_to_block(merge);
    builder.block_params(merge)[0]
}

/// Converts a scalar lane value to the sign-extended `i64` representation expected by
/// `VectorSupport.reductionCoerced` and `VectorSupport.extract` (`toBits`).
fn lane_scalar_to_bits_i64(
    builder: &mut FunctionBuilder<'_>,
    kind: SimdLaneKind,
    scalar: Value,
) -> Value {
    match kind {
        SimdLaneKind::I8X16 | SimdLaneKind::I16X8 | SimdLaneKind::I32X4 => {
            builder.ins().sextend(types::I64, scalar)
        }
        SimdLaneKind::I64X2 => scalar,
        SimdLaneKind::F32X4 => {
            let bits32 = builder
                .ins()
                .bitcast(types::I32, MemFlagsData::new(), scalar);
            builder.ins().sextend(types::I64, bits32)
        }
        SimdLaneKind::F64X2 => builder
            .ins()
            .bitcast(types::I64, MemFlagsData::new(), scalar),
    }
}

/// Emits a lane reduction for Tier 1 `VectorSupport.reductionCoerced`, returning coerced `i64` bits.
///
/// Floating-point `ADD` / `MUL` reduce strictly left-to-right starting from their exact identity
/// (`0.0` / `1.0`) to preserve IEEE-754 `-0.0` and `NaN` bit-exactness with `OpenJDK`.
pub(super) fn emit_reduction_dispatch(
    builder: &mut FunctionBuilder<'_>,
    kind: SimdLaneKind,
    opr_id: Value,
    vec: Value,
    fallback_block: Block,
) -> Value {
    let ops: &[i64] = if kind.is_float() {
        &[VECTOR_OP_ADD, VECTOR_OP_MUL, VECTOR_OP_MIN, VECTOR_OP_MAX]
    } else {
        &[
            VECTOR_OP_ADD,
            VECTOR_OP_MUL,
            VECTOR_OP_MIN,
            VECTOR_OP_MAX,
            VECTOR_OP_AND,
            VECTOR_OP_OR,
            VECTOR_OP_XOR,
            VECTOR_OP_UMIN,
            VECTOR_OP_UMAX,
        ]
    };

    let merge = builder.create_block();
    builder.append_block_param(merge, types::I64);
    let lanes = kind.lanes() as u8;

    for &op in ops {
        let is_op = builder.ins().icmp_imm_s(IntCC::Equal, opr_id, op);
        let hit_blk = builder.create_block();
        let next_blk = builder.create_block();
        builder.ins().brif(is_op, hit_blk, &[], next_blk, &[]);
        builder.switch_to_block(hit_blk);

        let acc = if kind.is_float() {
            let mut acc = match op {
                VECTOR_OP_ADD => {
                    let init = if kind == SimdLaneKind::F32X4 {
                        builder.ins().f32const(0.0)
                    } else {
                        builder.ins().f64const(0.0)
                    };
                    let l0 = builder.ins().extractlane(vec, 0);
                    builder.ins().fadd(init, l0)
                }
                VECTOR_OP_MUL => {
                    let init = if kind == SimdLaneKind::F32X4 {
                        builder.ins().f32const(1.0)
                    } else {
                        builder.ins().f64const(1.0)
                    };
                    let l0 = builder.ins().extractlane(vec, 0);
                    builder.ins().fmul(init, l0)
                }
                _ => builder.ins().extractlane(vec, 0),
            };
            for lane in 1..lanes {
                let elem = builder.ins().extractlane(vec, lane);
                acc = match op {
                    VECTOR_OP_ADD => builder.ins().fadd(acc, elem),
                    VECTOR_OP_MUL => builder.ins().fmul(acc, elem),
                    VECTOR_OP_MIN => builder.ins().fmin(acc, elem),
                    _ => builder.ins().fmax(acc, elem),
                };
            }
            acc
        } else {
            let mut acc = builder.ins().extractlane(vec, 0);
            for lane in 1..lanes {
                let elem = builder.ins().extractlane(vec, lane);
                acc = match op {
                    VECTOR_OP_ADD => builder.ins().iadd(acc, elem),
                    VECTOR_OP_MUL => builder.ins().imul(acc, elem),
                    VECTOR_OP_MIN => builder.ins().smin(acc, elem),
                    VECTOR_OP_MAX => builder.ins().smax(acc, elem),
                    VECTOR_OP_AND => builder.ins().band(acc, elem),
                    VECTOR_OP_OR => builder.ins().bor(acc, elem),
                    VECTOR_OP_XOR => builder.ins().bxor(acc, elem),
                    VECTOR_OP_UMIN => builder.ins().umin(acc, elem),
                    _ => builder.ins().umax(acc, elem),
                };
            }
            acc
        };

        let bits = lane_scalar_to_bits_i64(builder, kind, acc);
        builder.ins().jump(merge, &[BlockArg::Value(bits)]);
        builder.switch_to_block(next_blk);
    }
    builder.ins().jump(fallback_block, &[]);

    builder.switch_to_block(merge);
    builder.block_params(merge)[0]
}

/// Packs a lane-width SIMD comparison result (all-1s / all-0s per lane) into an `I8X16`
/// boolean array payload (`0x00`/`0x01` in lanes `0..N`, `0x00` in `N..16`).
fn pack_cmp_to_bool_bytes(
    builder: &mut FunctionBuilder<'_>,
    kind: SimdLaneKind,
    cmp: Value,
) -> Value {
    match kind {
        SimdLaneKind::I8X16 => {
            let one = builder.ins().iconst(types::I8, 1);
            let ones = builder.ins().splat(types::I8X16, one);
            builder.ins().band(cmp, ones)
        }
        SimdLaneKind::I16X8 => {
            let one = builder.ins().iconst(types::I16, 1);
            let ones = builder.ins().splat(types::I16X8, one);
            let zero = builder.ins().iconst(types::I16, 0);
            let zeros = builder.ins().splat(types::I16X8, zero);
            let masked = builder.ins().band(cmp, ones);
            builder.ins().unarrow(masked, zeros)
        }
        SimdLaneKind::I32X4 | SimdLaneKind::F32X4 => {
            let one = builder.ins().iconst(types::I32, 1);
            let ones = builder.ins().splat(types::I32X4, one);
            let zero_i32 = builder.ins().iconst(types::I32, 0);
            let zero_vec32 = builder.ins().splat(types::I32X4, zero_i32);
            let zero_i16 = builder.ins().iconst(types::I16, 0);
            let zero_vec16 = builder.ins().splat(types::I16X8, zero_i16);
            let masked = builder.ins().band(cmp, ones);
            let narrow16 = builder.ins().unarrow(masked, zero_vec32);
            builder.ins().unarrow(narrow16, zero_vec16)
        }
        SimdLaneKind::I64X2 | SimdLaneKind::F64X2 => {
            let l0 = builder.ins().extractlane(cmp, 0);
            let l1 = builder.ins().extractlane(cmp, 1);
            let b0 = builder.ins().ireduce(types::I8, l0);
            let b1 = builder.ins().ireduce(types::I8, l1);
            let b0 = builder.ins().band_imm_s(b0, 1);
            let b1 = builder.ins().band_imm_s(b1, 1);
            let zero = builder.ins().iconst(types::I8, 0);
            let vec = builder.ins().splat(types::I8X16, zero);
            let vec = builder.ins().insertlane(vec, b0, 0);
            builder.ins().insertlane(vec, b1, 1)
        }
    }
}

/// Emits a runtime-dispatched SIMD comparison for Tier 1 `VectorSupport.compare`, returning
/// packed `I8X16` `0x00`/`0x01` boolean bytes.
pub(super) fn emit_compare_dispatch(
    builder: &mut FunctionBuilder<'_>,
    kind: SimdLaneKind,
    cond_id: Value,
    a: Value,
    b: Value,
    fallback_block: Block,
) -> Value {
    let merge = builder.create_block();
    builder.append_block_param(merge, types::I8X16);

    if kind.is_float() {
        let cases = [
            (BT_EQ, FloatCC::Equal),
            (BT_NE, FloatCC::NotEqual),
            (BT_LT, FloatCC::LessThan),
            (BT_LE, FloatCC::LessThanOrEqual),
            (BT_GT, FloatCC::GreaterThan),
            (BT_GE, FloatCC::GreaterThanOrEqual),
        ];
        for (bt, cc) in cases {
            let is_c = builder.ins().icmp_imm_s(IntCC::Equal, cond_id, bt);
            let hit = builder.create_block();
            let next = builder.create_block();
            builder.ins().brif(is_c, hit, &[], next, &[]);
            builder.switch_to_block(hit);
            let cmp = builder.ins().fcmp(cc, a, b);
            let packed = pack_cmp_to_bool_bytes(builder, kind, cmp);
            builder.ins().jump(merge, &[BlockArg::Value(packed)]);
            builder.switch_to_block(next);
        }
    } else {
        let cases = [
            (BT_EQ, IntCC::Equal),
            (BT_NE, IntCC::NotEqual),
            (BT_LT, IntCC::SignedLessThan),
            (BT_LE, IntCC::SignedLessThanOrEqual),
            (BT_GT, IntCC::SignedGreaterThan),
            (BT_GE, IntCC::SignedGreaterThanOrEqual),
            (BT_ULT, IntCC::UnsignedLessThan),
            (BT_ULE, IntCC::UnsignedLessThanOrEqual),
            (BT_UGT, IntCC::UnsignedGreaterThan),
            (BT_UGE, IntCC::UnsignedGreaterThanOrEqual),
        ];
        for (bt, cc) in cases {
            let is_c = builder.ins().icmp_imm_s(IntCC::Equal, cond_id, bt);
            let hit = builder.create_block();
            let next = builder.create_block();
            builder.ins().brif(is_c, hit, &[], next, &[]);
            builder.switch_to_block(hit);
            let cmp = builder.ins().icmp(cc, a, b);
            let packed = pack_cmp_to_bool_bytes(builder, kind, cmp);
            builder.ins().jump(merge, &[BlockArg::Value(packed)]);
            builder.switch_to_block(next);
        }
    }
    builder.ins().jump(fallback_block, &[]);

    builder.switch_to_block(merge);
    builder.block_params(merge)[0]
}

/// Expands `I8X16` `0`/`1` boolean bytes into a lane-width all-0s/all-1s mask and selects
/// `v2` where true and `v1` where false (`bitselect`).
pub(super) fn emit_blend_with_mask_bytes(
    builder: &mut FunctionBuilder<'_>,
    kind: SimdLaneKind,
    v1: Value,
    v2: Value,
    mask_bytes: Value,
) -> Value {
    let lane_mask = match kind {
        SimdLaneKind::I8X16 => {
            let zero = builder.ins().iconst(types::I8, 0);
            let zeros = builder.ins().splat(types::I8X16, zero);
            builder.ins().icmp(IntCC::NotEqual, mask_bytes, zeros)
        }
        SimdLaneKind::I16X8 => {
            let w16 = builder.ins().swiden_low(mask_bytes);
            let zero = builder.ins().iconst(types::I16, 0);
            let zeros = builder.ins().splat(types::I16X8, zero);
            builder.ins().icmp(IntCC::NotEqual, w16, zeros)
        }
        SimdLaneKind::I32X4 | SimdLaneKind::F32X4 => {
            let w16 = builder.ins().swiden_low(mask_bytes);
            let w32 = builder.ins().swiden_low(w16);
            let zero = builder.ins().iconst(types::I32, 0);
            let zeros = builder.ins().splat(types::I32X4, zero);
            let m = builder.ins().icmp(IntCC::NotEqual, w32, zeros);
            if kind == SimdLaneKind::F32X4 {
                builder.ins().bitcast(types::F32X4, MemFlagsData::new(), m)
            } else {
                m
            }
        }
        SimdLaneKind::I64X2 | SimdLaneKind::F64X2 => {
            let w16 = builder.ins().swiden_low(mask_bytes);
            let w32 = builder.ins().swiden_low(w16);
            let w64 = builder.ins().swiden_low(w32);
            let zero = builder.ins().iconst(types::I64, 0);
            let zeros = builder.ins().splat(types::I64X2, zero);
            let m = builder.ins().icmp(IntCC::NotEqual, w64, zeros);
            if kind == SimdLaneKind::F64X2 {
                builder.ins().bitcast(types::F64X2, MemFlagsData::new(), m)
            } else {
                m
            }
        }
    };
    builder.ins().bitselect(lane_mask, v2, v1)
}

/// Guards `vector_tids != null && payload_offset == 16` (and optionally `assertions_disabled != 0`)
/// and returns the `vector_tids` pointer. Jumps to `fallback_block` on miss.
pub(super) fn emit_load_vector_tids_checked(
    builder: &mut FunctionBuilder<'_>,
    heap: &FlatHeapAbi,
    ctx_ptr: Value,
    require_assertions_disabled: bool,
    fallback_block: Block,
) -> Value {
    let ptr_type = builder.func.dfg.value_type(ctx_ptr);
    let tids_ptr = builder.ins().load(
        ptr_type,
        MemFlagsData::trusted(),
        ctx_ptr,
        FastJitContext::VECTOR_TIDS_OFFSET,
    );
    let non_null = builder.ins().icmp_imm_s(IntCC::NotEqual, tids_ptr, 0);
    let check_layout = builder.create_block();
    builder
        .ins()
        .brif(non_null, check_layout, &[], fallback_block, &[]);

    builder.switch_to_block(check_layout);
    let payload_off = builder.ins().load(
        types::I32,
        MemFlagsData::trusted(),
        tids_ptr,
        FastVectorTypeIds::PAYLOAD_OFFSET,
    );
    let layout_ok =
        builder
            .ins()
            .icmp_imm_s(IntCC::Equal, payload_off, i64::from(heap.header_size));
    let ok_cond = if require_assertions_disabled {
        let asserts_off = builder.ins().load(
            types::I32,
            MemFlagsData::trusted(),
            tids_ptr,
            FastVectorTypeIds::ASSERTIONS_DISABLED_OFFSET,
        );
        let asserts_ok = builder.ins().icmp_imm_s(IntCC::NotEqual, asserts_off, 0);
        builder.ins().band(layout_ok, asserts_ok)
    } else {
        layout_ok
    };
    let ready_blk = builder.create_block();
    builder
        .ins()
        .brif(ok_cond, ready_blk, &[], fallback_block, &[]);
    builder.switch_to_block(ready_blk);
    tids_ptr
}

/// Dispatches `actual_tid` against the 6 concrete `*128Vector` type IDs in `tids_ptr`, calling
/// `emit_kind` for each matching lane kind. Non-zero guard ensures unlinked classes miss cleanly.
pub(super) fn emit_dispatch_by_vector_tid(
    builder: &mut FunctionBuilder<'_>,
    tids_ptr: Value,
    actual_tid: Value,
    fallback_block: Block,
    mut emit_kind: impl FnMut(&mut FunctionBuilder<'_>, SimdLaneKind, Value),
) {
    for kind in SimdLaneKind::ALL {
        let expected_tid = builder.ins().load(
            types::I32,
            MemFlagsData::trusted(),
            tids_ptr,
            kind.vec_tid_offset(),
        );
        let non_zero = builder.ins().icmp_imm_s(IntCC::NotEqual, expected_tid, 0);
        let matches = builder.ins().icmp(IntCC::Equal, actual_tid, expected_tid);
        let is_kind = builder.ins().band(non_zero, matches);
        let hit_blk = builder.create_block();
        let next_blk = builder.create_block();
        builder.ins().brif(is_kind, hit_blk, &[], next_blk, &[]);
        builder.switch_to_block(hit_blk);
        emit_kind(builder, kind, expected_tid);
        builder.switch_to_block(next_blk);
    }
    builder.ins().jump(fallback_block, &[]);
}
