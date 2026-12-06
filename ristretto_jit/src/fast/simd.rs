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

mod inline_fast_path;
mod ops;
mod preamble;

pub(super) use inline_fast_path::emit_vector_inline_fast_path;
pub(super) use preamble::emit_vector_support_preamble;

use crate::fast::abi::{FastVectorTypeIds, FlatHeapAbi};
use crate::instruction::CallTarget;
use cranelift::codegen::isa::TargetIsa;
use cranelift::prelude::{Type, types};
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
