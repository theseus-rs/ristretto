//! Cranelift 128-bit SIMD lowering for `jdk.incubator.vector` and `jdk.internal.vm.vector.VectorSupport`.
//!
//! Provides two complementary compilation tiers on 128-bit SIMD hosts (`aarch64` NEON, `x86_64` SSE,
//! and `riscv64` with `V`):
//! - **Tier 1 (`emit_vector_support_preamble`)**: Fast-path SIMD preamble injected into compiled
//!   `jdk/internal/vm/vector/VectorSupport` `@IntrinsicCandidate` methods (`binaryOp`, `unaryOp`,
//!   `ternaryOp`, `broadcastInt`, `reductionCoerced`, `extract`, `insert`, `blend`, `compare`,
//!   `store`, `test`). Any guard miss falls through cleanly to `block_zero` (the original Java
//!   fallback lambda).
//! - **Tier 2 (`emit_vector_inline_fast_path`)**: Direct inline 128-bit SIMD lowering at hot user
//!   loop call sites (`fromArray`, `broadcast`, `intoArray`, `add`, `sub`, `mul`, `div`, `min`,
//!   `max`, `and`, `or`, `xor`, `neg`, `abs`, `sqrt`, `fma`) with cold fallback to `CallIc`.

#![expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::indexing_slicing,
    clippy::missing_asserts_for_indexing,
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "low-level Cranelift SIMD IR codegen manipulates fixed offsets and arity-checked block parameters"
)]

use crate::fast::abi::{FastJitContext, FastVectorTypeIds, FlatHeapAbi};
use crate::instruction::CallTarget;
use cranelift::codegen::ir::{AtomicRmwOp, BlockArg, MemFlagsData};
use cranelift::codegen::isa::TargetIsa;
use cranelift::prelude::*;
use ristretto_classfile::{Constant, ConstantPool};

// `jdk.internal.vm.vector.VectorSupport` operation opcodes (consistent across JDK 17, 21, and 25).
const VECTOR_OP_ABS: i64 = 0;
const VECTOR_OP_NEG: i64 = 1;
const VECTOR_OP_SQRT: i64 = 2;
const VECTOR_OP_ADD: i64 = 4;
const VECTOR_OP_SUB: i64 = 5;
const VECTOR_OP_MUL: i64 = 6;
const VECTOR_OP_DIV: i64 = 7;
const VECTOR_OP_MIN: i64 = 8;
const VECTOR_OP_MAX: i64 = 9;
const VECTOR_OP_AND: i64 = 10;
const VECTOR_OP_OR: i64 = 11;
const VECTOR_OP_XOR: i64 = 12;
const VECTOR_OP_FMA: i64 = 13;
const VECTOR_OP_LSHIFT: i64 = 14;
const VECTOR_OP_RSHIFT: i64 = 15;
const VECTOR_OP_URSHIFT: i64 = 16;
// JDK 25 saturating and unsigned min/max opcodes.
const VECTOR_OP_SADD: i64 = 119;
const VECTOR_OP_SSUB: i64 = 120;
const VECTOR_OP_SUADD: i64 = 121;
const VECTOR_OP_SUSUB: i64 = 122;
const VECTOR_OP_UMIN: i64 = 123;
const VECTOR_OP_UMAX: i64 = 124;

// `jdk.internal.vm.vector.VectorSupport` comparison / test condition codes.
const BT_EQ: i64 = 0;
const BT_GT: i64 = 1;
const BT_OVERFLOW: i64 = 2;
const BT_LT: i64 = 3;
const BT_NE: i64 = 4;
const BT_LE: i64 = 5;
const BT_GE: i64 = 7;
const BT_UGT: i64 = 17;
const BT_ULT: i64 = 19;
const BT_ULE: i64 = 21;
const BT_UGE: i64 = 23;

/// Returns `true` if `isa` natively lowers 128-bit Cranelift SIMD instructions.
#[must_use]
pub(super) fn supports_simd_128(isa: &dyn TargetIsa) -> bool {
    match isa.name() {
        "aarch64" | "x64" => true,
        "riscv64" => isa
            .isa_flags()
            .iter()
            .any(|f| f.name == "has_v" && f.as_bool() == Some(true)),
        _ => false,
    }
}

/// Supported 128-bit SIMD vector lane types.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SimdLaneKind {
    I8X16,
    I16X8,
    I32X4,
    I64X2,
    F32X4,
    F64X2,
}

impl SimdLaneKind {
    const ALL: [Self; 6] = [
        Self::I8X16,
        Self::I16X8,
        Self::I32X4,
        Self::I64X2,
        Self::F32X4,
        Self::F64X2,
    ];

    const fn clif_type(self) -> Type {
        match self {
            Self::I8X16 => types::I8X16,
            Self::I16X8 => types::I16X8,
            Self::I32X4 => types::I32X4,
            Self::I64X2 => types::I64X2,
            Self::F32X4 => types::F32X4,
            Self::F64X2 => types::F64X2,
        }
    }

    const fn lanes(self) -> u32 {
        match self {
            Self::I8X16 => 16,
            Self::I16X8 => 8,
            Self::I32X4 | Self::F32X4 => 4,
            Self::I64X2 | Self::F64X2 => 2,
        }
    }

    const fn elem_shift(self) -> u32 {
        match self {
            Self::I8X16 => 0,
            Self::I16X8 => 1,
            Self::I32X4 | Self::F32X4 => 2,
            Self::I64X2 | Self::F64X2 => 3,
        }
    }

    const fn elem_bits(self) -> u32 {
        match self {
            Self::I8X16 => 8,
            Self::I16X8 => 16,
            Self::I32X4 | Self::F32X4 => 32,
            Self::I64X2 | Self::F64X2 => 64,
        }
    }

    const fn is_float(self) -> bool {
        matches!(self, Self::F32X4 | Self::F64X2)
    }

    const fn arr_type_id(self, heap: &FlatHeapAbi) -> u32 {
        match self {
            Self::I8X16 => heap.type_id_byte_array,
            Self::I16X8 => heap.type_id_short_array,
            Self::I32X4 => heap.type_id_int_array,
            Self::I64X2 => heap.type_id_long_array,
            Self::F32X4 => heap.type_id_float_array,
            Self::F64X2 => heap.type_id_double_array,
        }
    }

    const fn vec_tid_offset(self) -> i32 {
        match self {
            Self::I8X16 => FastVectorTypeIds::BYTE128_OFFSET,
            Self::I16X8 => FastVectorTypeIds::SHORT128_OFFSET,
            Self::I32X4 => FastVectorTypeIds::INT128_OFFSET,
            Self::I64X2 => FastVectorTypeIds::LONG128_OFFSET,
            Self::F32X4 => FastVectorTypeIds::FLOAT128_OFFSET,
            Self::F64X2 => FastVectorTypeIds::DOUBLE128_OFFSET,
        }
    }

    const fn mask_tid_offset(self) -> i32 {
        match self {
            Self::I8X16 => FastVectorTypeIds::BYTE128_MASK_OFFSET,
            Self::I16X8 => FastVectorTypeIds::SHORT128_MASK_OFFSET,
            Self::I32X4 => FastVectorTypeIds::INT128_MASK_OFFSET,
            Self::I64X2 => FastVectorTypeIds::LONG128_MASK_OFFSET,
            Self::F32X4 => FastVectorTypeIds::FLOAT128_MASK_OFFSET,
            Self::F64X2 => FastVectorTypeIds::DOUBLE128_MASK_OFFSET,
        }
    }

    const fn species_tid_offset(self) -> i32 {
        match self {
            Self::I8X16 => FastVectorTypeIds::BYTE_SPECIES_OFFSET,
            Self::I16X8 => FastVectorTypeIds::SHORT_SPECIES_OFFSET,
            Self::I32X4 => FastVectorTypeIds::INT_SPECIES_OFFSET,
            Self::I64X2 => FastVectorTypeIds::LONG_SPECIES_OFFSET,
            Self::F32X4 => FastVectorTypeIds::FLOAT_SPECIES_OFFSET,
            Self::F64X2 => FastVectorTypeIds::DOUBLE_SPECIES_OFFSET,
        }
    }
}

/// Inline user-loop SIMD operation recognized at `emit_invoke` call sites (Tier 2).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum VectorInlineOp {
    FromArray(SimdLaneKind),
    Broadcast(SimdLaneKind),
    IntoArray(SimdLaneKind),
    Binary(SimdLaneKind, i64),
    Unary(SimdLaneKind, i64),
    Fma(SimdLaneKind),
}

/// Classifies hot `jdk/incubator/vector/*Vector` call sites eligible for Tier 2 inline 128-bit SIMD.
pub(super) fn classify_vector_inline_op(
    pool: &ConstantPool<'_>,
    target: CallTarget,
    has_native_fma: bool,
) -> Option<VectorInlineOp> {
    let index = target.constant_pool_index();
    let (class_idx, nat_idx) = match pool.get(index)? {
        Constant::MethodRef {
            class_index,
            name_and_type_index,
        } => (*class_index, *name_and_type_index),
        _ => return None,
    };
    let class_name = pool.try_get_class(class_idx).ok()?.as_bytes();
    let (name_idx, desc_idx) = pool.try_get_name_and_type(nat_idx).ok()?;
    let method_name = pool.try_get_utf8(*name_idx).ok()?.as_bytes();
    let descriptor = pool.try_get_utf8(*desc_idx).ok()?.as_bytes();

    let (kind, elem_sig, vec_sig): (SimdLaneKind, &[u8], &[u8]) = match class_name {
        b"jdk/incubator/vector/ByteVector" => (
            SimdLaneKind::I8X16,
            b"B",
            b"Ljdk/incubator/vector/ByteVector;",
        ),
        b"jdk/incubator/vector/ShortVector" => (
            SimdLaneKind::I16X8,
            b"S",
            b"Ljdk/incubator/vector/ShortVector;",
        ),
        b"jdk/incubator/vector/IntVector" => (
            SimdLaneKind::I32X4,
            b"I",
            b"Ljdk/incubator/vector/IntVector;",
        ),
        b"jdk/incubator/vector/LongVector" => (
            SimdLaneKind::I64X2,
            b"J",
            b"Ljdk/incubator/vector/LongVector;",
        ),
        b"jdk/incubator/vector/FloatVector" => (
            SimdLaneKind::F32X4,
            b"F",
            b"Ljdk/incubator/vector/FloatVector;",
        ),
        b"jdk/incubator/vector/DoubleVector" => (
            SimdLaneKind::F64X2,
            b"D",
            b"Ljdk/incubator/vector/DoubleVector;",
        ),
        _ => return None,
    };

    match target {
        CallTarget::Static(_) => match method_name {
            b"fromArray" => {
                // `(Ljdk/incubator/vector/VectorSpecies;[TI)Ljdk/incubator/vector/XxxVector;`
                let mut expected = Vec::with_capacity(40 + vec_sig.len());
                expected.extend_from_slice(b"(Ljdk/incubator/vector/VectorSpecies;[");
                expected.extend_from_slice(elem_sig);
                expected.extend_from_slice(b"I)");
                expected.extend_from_slice(vec_sig);
                (descriptor == expected.as_slice()).then_some(VectorInlineOp::FromArray(kind))
            }
            b"broadcast" => {
                // `(Ljdk/incubator/vector/VectorSpecies;T)Ljdk/incubator/vector/XxxVector;`
                let mut expected = Vec::with_capacity(40 + vec_sig.len());
                expected.extend_from_slice(b"(Ljdk/incubator/vector/VectorSpecies;");
                expected.extend_from_slice(elem_sig);
                expected.push(b')');
                expected.extend_from_slice(vec_sig);
                (descriptor == expected.as_slice()).then_some(VectorInlineOp::Broadcast(kind))
            }
            _ => None,
        },
        CallTarget::Virtual(_) => match method_name {
            b"intoArray" => {
                // `([TI)V`
                let expected = [b'(', b'[', elem_sig[0], b'I', b')', b'V'];
                (descriptor == expected.as_slice()).then_some(VectorInlineOp::IntoArray(kind))
            }
            b"add" | b"sub" | b"mul" | b"div" | b"min" | b"max" | b"and" | b"or" | b"xor" => {
                // `(Ljdk/incubator/vector/Vector;)Ljdk/incubator/vector/XxxVector;`
                let rest = descriptor.strip_prefix(b"(Ljdk/incubator/vector/Vector;)")?;
                if rest != vec_sig {
                    return None;
                }
                let op = match method_name {
                    b"add" => VECTOR_OP_ADD,
                    b"sub" => VECTOR_OP_SUB,
                    b"mul" => VECTOR_OP_MUL,
                    b"div" if kind.is_float() => VECTOR_OP_DIV,
                    b"min" => VECTOR_OP_MIN,
                    b"max" => VECTOR_OP_MAX,
                    b"and" if !kind.is_float() => VECTOR_OP_AND,
                    b"or" if !kind.is_float() => VECTOR_OP_OR,
                    b"xor" if !kind.is_float() => VECTOR_OP_XOR,
                    _ => return None,
                };
                Some(VectorInlineOp::Binary(kind, op))
            }
            b"neg" | b"abs" | b"sqrt" => {
                if descriptor.strip_prefix(b"()") != Some(vec_sig) {
                    return None;
                }
                let op = match method_name {
                    b"neg" => VECTOR_OP_NEG,
                    b"abs" => VECTOR_OP_ABS,
                    b"sqrt" if kind.is_float() => VECTOR_OP_SQRT,
                    _ => return None,
                };
                Some(VectorInlineOp::Unary(kind, op))
            }
            b"fma" if kind.is_float() && has_native_fma => {
                let prefix = b"(Ljdk/incubator/vector/Vector;Ljdk/incubator/vector/Vector;)";
                (descriptor.strip_prefix(prefix) == Some(vec_sig))
                    .then_some(VectorInlineOp::Fma(kind))
            }
            _ => None,
        },
        CallTarget::Special(_) | CallTarget::Interface(_, _) => None,
    }
}

/// Helper combining `acc & (lhs <cc> imm)` without overlapping `&mut FunctionBuilder` borrows.
fn band_icmp_imm(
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
fn emit_tlab_alloc_vector_pair(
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
fn emit_load_payload_vec(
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
    isa: &dyn TargetIsa,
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
fn emit_binary_const_op(
    builder: &mut FunctionBuilder<'_>,
    isa: &dyn TargetIsa,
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
fn emit_unary_const_op(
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
fn emit_binary_dispatch(
    builder: &mut FunctionBuilder<'_>,
    isa: &dyn TargetIsa,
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
fn emit_unary_dispatch(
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
fn emit_shift_dispatch(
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
fn emit_reduction_dispatch(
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
fn emit_compare_dispatch(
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
fn emit_blend_with_mask_bytes(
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
fn emit_load_vector_tids_checked(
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
fn emit_dispatch_by_vector_tid(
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

/// Emits Tier 1 Cranelift 128-bit SIMD fast-path preamble for `jdk/internal/vm/vector/VectorSupport`
/// methods. If recognized, terminates the current block with a jump to either `epilogue_block`
/// (on fast-path hit) or `block_zero` (on guard miss) and returns `true`.
pub(super) fn emit_vector_support_preamble(
    builder: &mut FunctionBuilder<'_>,
    isa: &dyn TargetIsa,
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

/// Emits Tier 2 inline 128-bit SIMD fast path for hot `jdk/incubator/vector/*Vector` methods.
///
/// Jumps to `done_block(result_i64)` on hit, or `fallback_block` (normal `CallIc` dispatch) on
/// any guard miss (null, OOB, non-128-bit species/shape, unlinked class, or TLAB full).
pub(super) fn emit_vector_inline_fast_path(
    builder: &mut FunctionBuilder<'_>,
    isa: &dyn TargetIsa,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_classify_vector_inline_ops() -> crate::Result<()> {
        let mut pool = ConstantPool::default();
        let int_vec = pool.add_class("jdk/incubator/vector/IntVector")?;
        let flt_vec = pool.add_class("jdk/incubator/vector/FloatVector")?;
        let from_arr = pool.add_method_ref(
            int_vec,
            "fromArray",
            "(Ljdk/incubator/vector/VectorSpecies;[II)Ljdk/incubator/vector/IntVector;",
        )?;
        let into_arr = pool.add_method_ref(int_vec, "intoArray", "([II)V")?;
        let add_ref = pool.add_method_ref(
            int_vec,
            "add",
            "(Ljdk/incubator/vector/Vector;)Ljdk/incubator/vector/IntVector;",
        )?;
        let int_div = pool.add_method_ref(
            int_vec,
            "div",
            "(Ljdk/incubator/vector/Vector;)Ljdk/incubator/vector/IntVector;",
        )?;
        let flt_div = pool.add_method_ref(
            flt_vec,
            "div",
            "(Ljdk/incubator/vector/Vector;)Ljdk/incubator/vector/FloatVector;",
        )?;
        let flt_fma = pool.add_method_ref(
            flt_vec,
            "fma",
            "(Ljdk/incubator/vector/Vector;Ljdk/incubator/vector/Vector;)Ljdk/incubator/vector/FloatVector;",
        )?;

        assert_eq!(
            classify_vector_inline_op(&pool, CallTarget::Static(from_arr), true),
            Some(VectorInlineOp::FromArray(SimdLaneKind::I32X4))
        );
        assert_eq!(
            classify_vector_inline_op(&pool, CallTarget::Virtual(into_arr), true),
            Some(VectorInlineOp::IntoArray(SimdLaneKind::I32X4))
        );
        assert_eq!(
            classify_vector_inline_op(&pool, CallTarget::Virtual(add_ref), true),
            Some(VectorInlineOp::Binary(SimdLaneKind::I32X4, VECTOR_OP_ADD))
        );
        // Integer division must fall back to Java for `/ by zero` exception semantics.
        assert_eq!(
            classify_vector_inline_op(&pool, CallTarget::Virtual(int_div), true),
            None
        );
        assert_eq!(
            classify_vector_inline_op(&pool, CallTarget::Virtual(flt_div), true),
            Some(VectorInlineOp::Binary(SimdLaneKind::F32X4, VECTOR_OP_DIV))
        );
        assert_eq!(
            classify_vector_inline_op(&pool, CallTarget::Virtual(flt_fma), true),
            Some(VectorInlineOp::Fma(SimdLaneKind::F32X4))
        );
        assert_eq!(
            classify_vector_inline_op(&pool, CallTarget::Virtual(flt_fma), false),
            None
        );
        Ok(())
    }
}
