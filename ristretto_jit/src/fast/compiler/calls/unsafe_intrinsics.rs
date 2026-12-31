//! Direct Cranelift IR lowering for hot `jdk/internal/misc/Unsafe` and `sun/misc/Unsafe`
//! off-heap (`base == null`) and primitive-array (`base != null`) memory and atomic CAS operations.
//!
//! - **Off-heap (`base == null`, native 64-bit)**: verifies `ctx.native_mem_occupancy != null`
//!   (enabled iff foreign host memory access is permitted), `addr >= 0x1_0000`, alignment /
//!   single-2 MiB-bucket containment, and a `0` bit in `NativeMemory`'s lock-free occupancy
//!   bitmap before issuing a direct hardware load/store/CAS with JMM ordering.
//! - **Primitive arrays (`base != null`, native 64-bit & `wasm32`)**: verifies `type_id` is in
//!   `[TYPE_ID_BOOLEAN_ARRAY..=TYPE_ID_DOUBLE_ARRAY]`, checks overflow-proof byte bounds
//!   (`byte_len >= N && (offset as u64) <= byte_len - N`), and accesses the flat array payload
//!   directly.
//! - Any guard miss (VM-managed `NativeMemory`, OOB/UAF, foreign access disabled, unaligned
//!   ordered access, reference arrays, instance/static field slot indices, or null `Unsafe`
//!   receiver) falls through cleanly to the cold `CallIc` fallback.

use super::super::{EmitCtx, emit_seqcst_store, i64_to_ptr, ptr_to_i64};
use crate::fast::abi::{
    FAST_CLASS_MIRROR_SLOTS, FAST_NATIVE_REGION_LEN_MASK, FAST_NATIVE_REGION_SLOTS_OFFSET,
    FAST_NATIVE_REGION_WRITABLE_BIT, MANAGED_OCCUPANCY_BITS, MANAGED_OCCUPANCY_BUCKET_BYTES,
    MANAGED_OCCUPANCY_SHIFT,
};
use crate::instruction::CallTarget;
use cranelift::codegen::ir::{AtomicRmwOp, BlockArg, MemFlagsData};
use cranelift::prelude::*;
use ristretto_classfile::{Constant, ConstantPool};

/// Minimum foreign host virtual address permitted for direct off-heap `Unsafe` lowering
/// (matches `ristretto_intrinsics::foreign_memory::MIN_FOREIGN_HOST_ADDRESS`).
const MIN_FOREIGN_HOST_ADDRESS: i64 = 0x1_0000;

/// Packed 2-bit element-size shift table indexed by `(type_id - 1) * 2` for
/// `TYPE_ID_BOOLEAN_ARRAY (1)` through `TYPE_ID_DOUBLE_ARRAY (8)`:
/// `1:bool(0), 2:byte(0), 3:char(1), 4:short(1), 5:int(2), 6:long(3), 7:float(2), 8:double(3)`.
const PRIM_ARRAY_SHIFT_TABLE: i64 = 0xEE50;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum UnsafeMemOrder {
    Plain,
    Opaque,
    Acquire,
    Release,
    Volatile,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum UnsafeElem {
    Boolean,
    Byte,
    Char,
    Short,
    Int,
    Long,
    Float,
    Double,
}

impl UnsafeElem {
    #[inline]
    const fn byte_width(self) -> usize {
        match self {
            Self::Boolean | Self::Byte => 1,
            Self::Char | Self::Short => 2,
            Self::Int | Self::Float => 4,
            Self::Long | Self::Double => 8,
        }
    }

    #[inline]
    const fn mem_type(self) -> Type {
        match self {
            Self::Boolean | Self::Byte => types::I8,
            Self::Char | Self::Short => types::I16,
            Self::Int | Self::Float => types::I32,
            Self::Long | Self::Double => types::I64,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum UnsafeRefOp {
    Get { order: UnsafeMemOrder },
    Put { order: UnsafeMemOrder },
    Cas { return_bool: bool },
    Xchg,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum UnsafePrimOp {
    Get {
        elem: UnsafeElem,
        order: UnsafeMemOrder,
        has_base: bool,
        unaligned_big_endian_arg: bool,
    },
    Put {
        elem: UnsafeElem,
        order: UnsafeMemOrder,
        has_base: bool,
        unaligned_big_endian_arg: bool,
    },
    Cas {
        is_long: bool,
        return_bool: bool,
    },
    Rmw {
        is_long: bool,
        is_add: bool,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum UnsafeInlineOp {
    Prim(UnsafePrimOp),
    Ref(UnsafeRefOp),
    CopyMemory { has_base: bool },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ClassifiedUnsafeOp {
    pub(super) op: UnsafeInlineOp,
    /// Leading `MemorySessionImpl` / `ScopedMemoryAccess$Scope` parameter count (`0` for `Unsafe`,
    /// `1` for single-session `ScopedMemoryAccess` ops, `2` for `ScopedMemoryAccess.copyMemory`).
    pub(super) session_args: u8,
}

impl ClassifiedUnsafeOp {
    #[inline]
    pub(super) const fn expected_raw_args(self) -> usize {
        let base_args = match self.op {
            UnsafeInlineOp::Prim(UnsafePrimOp::Get {
                has_base: false, ..
            }) => 2,
            UnsafeInlineOp::Prim(
                UnsafePrimOp::Get {
                    has_base: true,
                    unaligned_big_endian_arg: false,
                    ..
                }
                | UnsafePrimOp::Put {
                    has_base: false, ..
                },
            )
            | UnsafeInlineOp::Ref(UnsafeRefOp::Get { .. }) => 3,
            UnsafeInlineOp::Prim(
                UnsafePrimOp::Get {
                    has_base: true,
                    unaligned_big_endian_arg: true,
                    ..
                }
                | UnsafePrimOp::Put {
                    has_base: true,
                    unaligned_big_endian_arg: false,
                    ..
                }
                | UnsafePrimOp::Rmw { .. },
            )
            | UnsafeInlineOp::Ref(UnsafeRefOp::Put { .. } | UnsafeRefOp::Xchg)
            | UnsafeInlineOp::CopyMemory { has_base: false } => 4,
            UnsafeInlineOp::Prim(
                UnsafePrimOp::Put {
                    has_base: true,
                    unaligned_big_endian_arg: true,
                    ..
                }
                | UnsafePrimOp::Cas { .. },
            )
            | UnsafeInlineOp::Ref(UnsafeRefOp::Cas { .. }) => 5,
            UnsafeInlineOp::CopyMemory { has_base: true } => 6,
        };
        base_args + (self.session_args as usize)
    }
}

/// Returns `true` if `target` is eligible for direct Cranelift `Unsafe` / `ScopedMemoryAccess`
/// lowering (and therefore must not be planned for bytecode inlining in `precount`).
pub(in crate::fast::compiler) fn is_unsafe_inline_op(
    pool: &ConstantPool<'_>,
    target: CallTarget,
) -> bool {
    classify_unsafe_op(pool, target).is_some()
}

fn strip_scoped_session_prefix(desc: &[u8]) -> Option<&[u8]> {
    desc.strip_prefix(b"Ljdk/internal/foreign/MemorySessionImpl;")
        .or_else(|| desc.strip_prefix(b"Ljdk/internal/misc/ScopedMemoryAccess$Scope;"))
}

/// Classifies an `invokevirtual` (or `invokespecial` for private `ScopedMemoryAccess.*Internal`)
/// targeting `jdk/internal/misc/Unsafe`, `sun/misc/Unsafe`, or
/// `jdk/internal/misc/ScopedMemoryAccess` eligible for direct Cranelift lowering.
pub(super) fn classify_unsafe_op(
    pool: &ConstantPool<'_>,
    target: CallTarget,
) -> Option<ClassifiedUnsafeOp> {
    let (index, is_virtual) = match target {
        CallTarget::Virtual(index) => (index, true),
        CallTarget::Special(index) => (index, false),
        _ => return None,
    };
    let Some(Constant::MethodRef {
        class_index,
        name_and_type_index,
    }) = pool.get(index)
    else {
        return None;
    };
    let class_name = pool.try_get_class(*class_index).ok()?.as_bytes();
    let (name_idx, desc_idx) = pool.try_get_name_and_type(*name_and_type_index).ok()?;
    let method_name = pool.try_get_utf8(*name_idx).ok()?.as_bytes();
    let descriptor = pool.try_get_utf8(*desc_idx).ok()?.as_bytes();

    if class_name == b"jdk/internal/misc/Unsafe" || class_name == b"sun/misc/Unsafe" {
        if !is_virtual {
            return None;
        }
        match (method_name, descriptor) {
            (b"copyMemory", b"(Ljava/lang/Object;JLjava/lang/Object;JJ)V") => {
                return Some(ClassifiedUnsafeOp {
                    op: UnsafeInlineOp::CopyMemory { has_base: true },
                    session_args: 0,
                });
            }
            (b"copyMemory", b"(JJJ)V") => {
                return Some(ClassifiedUnsafeOp {
                    op: UnsafeInlineOp::CopyMemory { has_base: false },
                    session_args: 0,
                });
            }
            _ => {}
        }
        if let Some(ref_op) = classify_unsafe_ref_op(method_name, descriptor) {
            return Some(ClassifiedUnsafeOp {
                op: UnsafeInlineOp::Ref(ref_op),
                session_args: 0,
            });
        }
        return classify_unsafe_prim_op(method_name, descriptor).map(|prim| ClassifiedUnsafeOp {
            op: UnsafeInlineOp::Prim(prim),
            session_args: 0,
        });
    }

    if class_name == b"jdk/internal/misc/ScopedMemoryAccess" {
        let base_name = method_name.strip_suffix(b"Internal").unwrap_or(method_name);
        let rest = descriptor.strip_prefix(b"(")?;
        let after1 = strip_scoped_session_prefix(rest)?;
        if base_name == b"copyMemory"
            && let Some(after2) = strip_scoped_session_prefix(after1)
            && after2 == b"Ljava/lang/Object;JLjava/lang/Object;JJ)V"
        {
            return Some(ClassifiedUnsafeOp {
                op: UnsafeInlineOp::CopyMemory { has_base: true },
                session_args: 2,
            });
        }
        if after1.len() < 63 {
            let mut stripped = [0u8; 64];
            stripped[0] = b'(';
            if let Some(dst) = stripped.get_mut(1..=after1.len()) {
                dst.copy_from_slice(after1);
            }
            if let Some(prim) = classify_unsafe_prim_op(base_name, &stripped[..=after1.len()]) {
                return Some(ClassifiedUnsafeOp {
                    op: UnsafeInlineOp::Prim(prim),
                    session_args: 1,
                });
            }
        }
    }

    None
}

fn classify_unsafe_ref_op(method_name: &[u8], descriptor: &[u8]) -> Option<UnsafeRefOp> {
    match (method_name, descriptor) {
        // ---- Reference (Object, long) getters ----
        (b"getReference" | b"getObject", b"(Ljava/lang/Object;J)Ljava/lang/Object;") => {
            Some(UnsafeRefOp::Get {
                order: UnsafeMemOrder::Plain,
            })
        }
        (b"getReferenceOpaque", b"(Ljava/lang/Object;J)Ljava/lang/Object;") => {
            Some(UnsafeRefOp::Get {
                order: UnsafeMemOrder::Opaque,
            })
        }
        (b"getReferenceAcquire", b"(Ljava/lang/Object;J)Ljava/lang/Object;") => {
            Some(UnsafeRefOp::Get {
                order: UnsafeMemOrder::Acquire,
            })
        }
        (
            b"getReferenceVolatile" | b"getObjectVolatile",
            b"(Ljava/lang/Object;J)Ljava/lang/Object;",
        ) => Some(UnsafeRefOp::Get {
            order: UnsafeMemOrder::Volatile,
        }),
        // ---- Reference (Object, long, Object) putters ----
        (b"putReference" | b"putObject", b"(Ljava/lang/Object;JLjava/lang/Object;)V") => {
            Some(UnsafeRefOp::Put {
                order: UnsafeMemOrder::Plain,
            })
        }
        (b"putReferenceOpaque", b"(Ljava/lang/Object;JLjava/lang/Object;)V") => {
            Some(UnsafeRefOp::Put {
                order: UnsafeMemOrder::Opaque,
            })
        }
        (
            b"putReferenceRelease" | b"putOrderedObject",
            b"(Ljava/lang/Object;JLjava/lang/Object;)V",
        ) => Some(UnsafeRefOp::Put {
            order: UnsafeMemOrder::Release,
        }),
        (
            b"putReferenceVolatile" | b"putObjectVolatile",
            b"(Ljava/lang/Object;JLjava/lang/Object;)V",
        ) => Some(UnsafeRefOp::Put {
            order: UnsafeMemOrder::Volatile,
        }),
        // ---- Atomic reference CAS / XCHG ----
        (
            b"compareAndSetReference" | b"compareAndSetObject" | b"compareAndSwapObject",
            b"(Ljava/lang/Object;JLjava/lang/Object;Ljava/lang/Object;)Z",
        ) => Some(UnsafeRefOp::Cas { return_bool: true }),
        (
            b"compareAndExchangeReference" | b"compareAndExchangeObject",
            b"(Ljava/lang/Object;JLjava/lang/Object;Ljava/lang/Object;)Ljava/lang/Object;",
        ) => Some(UnsafeRefOp::Cas { return_bool: false }),
        (
            b"getAndSetReference" | b"getAndSetObject",
            b"(Ljava/lang/Object;JLjava/lang/Object;)Ljava/lang/Object;",
        ) => Some(UnsafeRefOp::Xchg),
        _ => None,
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "single exhaustive dispatch table covering all primitive Unsafe memory and CAS overloads"
)]
fn classify_unsafe_prim_op(method_name: &[u8], descriptor: &[u8]) -> Option<UnsafePrimOp> {
    match (method_name, descriptor) {
        // ---- (Object, long) getters ----
        (b"getBoolean", b"(Ljava/lang/Object;J)Z") => Some(UnsafePrimOp::Get {
            elem: UnsafeElem::Boolean,
            order: UnsafeMemOrder::Plain,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"getBooleanOpaque", b"(Ljava/lang/Object;J)Z") => Some(UnsafePrimOp::Get {
            elem: UnsafeElem::Boolean,
            order: UnsafeMemOrder::Opaque,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"getBooleanAcquire", b"(Ljava/lang/Object;J)Z") => Some(UnsafePrimOp::Get {
            elem: UnsafeElem::Boolean,
            order: UnsafeMemOrder::Acquire,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"getBooleanVolatile", b"(Ljava/lang/Object;J)Z") => Some(UnsafePrimOp::Get {
            elem: UnsafeElem::Boolean,
            order: UnsafeMemOrder::Volatile,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"getByte", b"(Ljava/lang/Object;J)B") => Some(UnsafePrimOp::Get {
            elem: UnsafeElem::Byte,
            order: UnsafeMemOrder::Plain,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"getByteOpaque", b"(Ljava/lang/Object;J)B") => Some(UnsafePrimOp::Get {
            elem: UnsafeElem::Byte,
            order: UnsafeMemOrder::Opaque,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"getByteAcquire", b"(Ljava/lang/Object;J)B") => Some(UnsafePrimOp::Get {
            elem: UnsafeElem::Byte,
            order: UnsafeMemOrder::Acquire,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"getByteVolatile", b"(Ljava/lang/Object;J)B") => Some(UnsafePrimOp::Get {
            elem: UnsafeElem::Byte,
            order: UnsafeMemOrder::Volatile,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"getChar" | b"getCharUnaligned", b"(Ljava/lang/Object;J)C") => Some(UnsafePrimOp::Get {
            elem: UnsafeElem::Char,
            order: UnsafeMemOrder::Plain,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"getCharUnaligned", b"(Ljava/lang/Object;JZ)C") => Some(UnsafePrimOp::Get {
            elem: UnsafeElem::Char,
            order: UnsafeMemOrder::Plain,
            has_base: true,
            unaligned_big_endian_arg: true,
        }),
        (b"getCharOpaque", b"(Ljava/lang/Object;J)C") => Some(UnsafePrimOp::Get {
            elem: UnsafeElem::Char,
            order: UnsafeMemOrder::Opaque,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"getCharAcquire", b"(Ljava/lang/Object;J)C") => Some(UnsafePrimOp::Get {
            elem: UnsafeElem::Char,
            order: UnsafeMemOrder::Acquire,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"getCharVolatile", b"(Ljava/lang/Object;J)C") => Some(UnsafePrimOp::Get {
            elem: UnsafeElem::Char,
            order: UnsafeMemOrder::Volatile,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"getShort" | b"getShortUnaligned", b"(Ljava/lang/Object;J)S") => {
            Some(UnsafePrimOp::Get {
                elem: UnsafeElem::Short,
                order: UnsafeMemOrder::Plain,
                has_base: true,
                unaligned_big_endian_arg: false,
            })
        }
        (b"getShortUnaligned", b"(Ljava/lang/Object;JZ)S") => Some(UnsafePrimOp::Get {
            elem: UnsafeElem::Short,
            order: UnsafeMemOrder::Plain,
            has_base: true,
            unaligned_big_endian_arg: true,
        }),
        (b"getShortOpaque", b"(Ljava/lang/Object;J)S") => Some(UnsafePrimOp::Get {
            elem: UnsafeElem::Short,
            order: UnsafeMemOrder::Opaque,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"getShortAcquire", b"(Ljava/lang/Object;J)S") => Some(UnsafePrimOp::Get {
            elem: UnsafeElem::Short,
            order: UnsafeMemOrder::Acquire,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"getShortVolatile", b"(Ljava/lang/Object;J)S") => Some(UnsafePrimOp::Get {
            elem: UnsafeElem::Short,
            order: UnsafeMemOrder::Volatile,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"getInt" | b"getIntUnaligned", b"(Ljava/lang/Object;J)I") => Some(UnsafePrimOp::Get {
            elem: UnsafeElem::Int,
            order: UnsafeMemOrder::Plain,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"getIntUnaligned", b"(Ljava/lang/Object;JZ)I") => Some(UnsafePrimOp::Get {
            elem: UnsafeElem::Int,
            order: UnsafeMemOrder::Plain,
            has_base: true,
            unaligned_big_endian_arg: true,
        }),
        (b"getIntOpaque", b"(Ljava/lang/Object;J)I") => Some(UnsafePrimOp::Get {
            elem: UnsafeElem::Int,
            order: UnsafeMemOrder::Opaque,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"getIntAcquire", b"(Ljava/lang/Object;J)I") => Some(UnsafePrimOp::Get {
            elem: UnsafeElem::Int,
            order: UnsafeMemOrder::Acquire,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"getIntVolatile", b"(Ljava/lang/Object;J)I") => Some(UnsafePrimOp::Get {
            elem: UnsafeElem::Int,
            order: UnsafeMemOrder::Volatile,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"getLong" | b"getLongUnaligned", b"(Ljava/lang/Object;J)J") => Some(UnsafePrimOp::Get {
            elem: UnsafeElem::Long,
            order: UnsafeMemOrder::Plain,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"getLongUnaligned", b"(Ljava/lang/Object;JZ)J") => Some(UnsafePrimOp::Get {
            elem: UnsafeElem::Long,
            order: UnsafeMemOrder::Plain,
            has_base: true,
            unaligned_big_endian_arg: true,
        }),
        (b"getLongOpaque", b"(Ljava/lang/Object;J)J") => Some(UnsafePrimOp::Get {
            elem: UnsafeElem::Long,
            order: UnsafeMemOrder::Opaque,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"getLongAcquire", b"(Ljava/lang/Object;J)J") => Some(UnsafePrimOp::Get {
            elem: UnsafeElem::Long,
            order: UnsafeMemOrder::Acquire,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"getLongVolatile", b"(Ljava/lang/Object;J)J") => Some(UnsafePrimOp::Get {
            elem: UnsafeElem::Long,
            order: UnsafeMemOrder::Volatile,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"getFloat", b"(Ljava/lang/Object;J)F") => Some(UnsafePrimOp::Get {
            elem: UnsafeElem::Float,
            order: UnsafeMemOrder::Plain,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"getFloatOpaque", b"(Ljava/lang/Object;J)F") => Some(UnsafePrimOp::Get {
            elem: UnsafeElem::Float,
            order: UnsafeMemOrder::Opaque,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"getFloatAcquire", b"(Ljava/lang/Object;J)F") => Some(UnsafePrimOp::Get {
            elem: UnsafeElem::Float,
            order: UnsafeMemOrder::Acquire,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"getFloatVolatile", b"(Ljava/lang/Object;J)F") => Some(UnsafePrimOp::Get {
            elem: UnsafeElem::Float,
            order: UnsafeMemOrder::Volatile,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"getDouble", b"(Ljava/lang/Object;J)D") => Some(UnsafePrimOp::Get {
            elem: UnsafeElem::Double,
            order: UnsafeMemOrder::Plain,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"getDoubleOpaque", b"(Ljava/lang/Object;J)D") => Some(UnsafePrimOp::Get {
            elem: UnsafeElem::Double,
            order: UnsafeMemOrder::Opaque,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"getDoubleAcquire", b"(Ljava/lang/Object;J)D") => Some(UnsafePrimOp::Get {
            elem: UnsafeElem::Double,
            order: UnsafeMemOrder::Acquire,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"getDoubleVolatile", b"(Ljava/lang/Object;J)D") => Some(UnsafePrimOp::Get {
            elem: UnsafeElem::Double,
            order: UnsafeMemOrder::Volatile,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),

        // ---- Direct off-heap (long) getters ----
        (b"getByte", b"(J)B") => Some(UnsafePrimOp::Get {
            elem: UnsafeElem::Byte,
            order: UnsafeMemOrder::Plain,
            has_base: false,
            unaligned_big_endian_arg: false,
        }),
        (b"getChar", b"(J)C") => Some(UnsafePrimOp::Get {
            elem: UnsafeElem::Char,
            order: UnsafeMemOrder::Plain,
            has_base: false,
            unaligned_big_endian_arg: false,
        }),
        (b"getShort", b"(J)S") => Some(UnsafePrimOp::Get {
            elem: UnsafeElem::Short,
            order: UnsafeMemOrder::Plain,
            has_base: false,
            unaligned_big_endian_arg: false,
        }),
        (b"getInt", b"(J)I") => Some(UnsafePrimOp::Get {
            elem: UnsafeElem::Int,
            order: UnsafeMemOrder::Plain,
            has_base: false,
            unaligned_big_endian_arg: false,
        }),
        (b"getLong" | b"getAddress", b"(J)J") => Some(UnsafePrimOp::Get {
            elem: UnsafeElem::Long,
            order: UnsafeMemOrder::Plain,
            has_base: false,
            unaligned_big_endian_arg: false,
        }),
        (b"getFloat", b"(J)F") => Some(UnsafePrimOp::Get {
            elem: UnsafeElem::Float,
            order: UnsafeMemOrder::Plain,
            has_base: false,
            unaligned_big_endian_arg: false,
        }),
        (b"getDouble", b"(J)D") => Some(UnsafePrimOp::Get {
            elem: UnsafeElem::Double,
            order: UnsafeMemOrder::Plain,
            has_base: false,
            unaligned_big_endian_arg: false,
        }),

        // ---- (Object, long, val) putters ----
        (b"putBoolean", b"(Ljava/lang/Object;JZ)V") => Some(UnsafePrimOp::Put {
            elem: UnsafeElem::Boolean,
            order: UnsafeMemOrder::Plain,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"putBooleanOpaque", b"(Ljava/lang/Object;JZ)V") => Some(UnsafePrimOp::Put {
            elem: UnsafeElem::Boolean,
            order: UnsafeMemOrder::Opaque,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"putBooleanRelease", b"(Ljava/lang/Object;JZ)V") => Some(UnsafePrimOp::Put {
            elem: UnsafeElem::Boolean,
            order: UnsafeMemOrder::Release,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"putBooleanVolatile", b"(Ljava/lang/Object;JZ)V") => Some(UnsafePrimOp::Put {
            elem: UnsafeElem::Boolean,
            order: UnsafeMemOrder::Volatile,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"putByte", b"(Ljava/lang/Object;JB)V") => Some(UnsafePrimOp::Put {
            elem: UnsafeElem::Byte,
            order: UnsafeMemOrder::Plain,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"putByteOpaque", b"(Ljava/lang/Object;JB)V") => Some(UnsafePrimOp::Put {
            elem: UnsafeElem::Byte,
            order: UnsafeMemOrder::Opaque,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"putByteRelease", b"(Ljava/lang/Object;JB)V") => Some(UnsafePrimOp::Put {
            elem: UnsafeElem::Byte,
            order: UnsafeMemOrder::Release,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"putByteVolatile", b"(Ljava/lang/Object;JB)V") => Some(UnsafePrimOp::Put {
            elem: UnsafeElem::Byte,
            order: UnsafeMemOrder::Volatile,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"putChar" | b"putCharUnaligned", b"(Ljava/lang/Object;JC)V") => Some(UnsafePrimOp::Put {
            elem: UnsafeElem::Char,
            order: UnsafeMemOrder::Plain,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"putCharUnaligned", b"(Ljava/lang/Object;JCZ)V") => Some(UnsafePrimOp::Put {
            elem: UnsafeElem::Char,
            order: UnsafeMemOrder::Plain,
            has_base: true,
            unaligned_big_endian_arg: true,
        }),
        (b"putCharOpaque", b"(Ljava/lang/Object;JC)V") => Some(UnsafePrimOp::Put {
            elem: UnsafeElem::Char,
            order: UnsafeMemOrder::Opaque,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"putCharRelease", b"(Ljava/lang/Object;JC)V") => Some(UnsafePrimOp::Put {
            elem: UnsafeElem::Char,
            order: UnsafeMemOrder::Release,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"putCharVolatile", b"(Ljava/lang/Object;JC)V") => Some(UnsafePrimOp::Put {
            elem: UnsafeElem::Char,
            order: UnsafeMemOrder::Volatile,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"putShort" | b"putShortUnaligned", b"(Ljava/lang/Object;JS)V") => {
            Some(UnsafePrimOp::Put {
                elem: UnsafeElem::Short,
                order: UnsafeMemOrder::Plain,
                has_base: true,
                unaligned_big_endian_arg: false,
            })
        }
        (b"putShortUnaligned", b"(Ljava/lang/Object;JSZ)V") => Some(UnsafePrimOp::Put {
            elem: UnsafeElem::Short,
            order: UnsafeMemOrder::Plain,
            has_base: true,
            unaligned_big_endian_arg: true,
        }),
        (b"putShortOpaque", b"(Ljava/lang/Object;JS)V") => Some(UnsafePrimOp::Put {
            elem: UnsafeElem::Short,
            order: UnsafeMemOrder::Opaque,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"putShortRelease", b"(Ljava/lang/Object;JS)V") => Some(UnsafePrimOp::Put {
            elem: UnsafeElem::Short,
            order: UnsafeMemOrder::Release,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"putShortVolatile", b"(Ljava/lang/Object;JS)V") => Some(UnsafePrimOp::Put {
            elem: UnsafeElem::Short,
            order: UnsafeMemOrder::Volatile,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"putInt" | b"putIntUnaligned", b"(Ljava/lang/Object;JI)V") => Some(UnsafePrimOp::Put {
            elem: UnsafeElem::Int,
            order: UnsafeMemOrder::Plain,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"putIntUnaligned", b"(Ljava/lang/Object;JIZ)V") => Some(UnsafePrimOp::Put {
            elem: UnsafeElem::Int,
            order: UnsafeMemOrder::Plain,
            has_base: true,
            unaligned_big_endian_arg: true,
        }),
        (b"putIntOpaque", b"(Ljava/lang/Object;JI)V") => Some(UnsafePrimOp::Put {
            elem: UnsafeElem::Int,
            order: UnsafeMemOrder::Opaque,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"putIntRelease" | b"putOrderedInt", b"(Ljava/lang/Object;JI)V") => {
            Some(UnsafePrimOp::Put {
                elem: UnsafeElem::Int,
                order: UnsafeMemOrder::Release,
                has_base: true,
                unaligned_big_endian_arg: false,
            })
        }
        (b"putIntVolatile", b"(Ljava/lang/Object;JI)V") => Some(UnsafePrimOp::Put {
            elem: UnsafeElem::Int,
            order: UnsafeMemOrder::Volatile,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"putLong" | b"putLongUnaligned", b"(Ljava/lang/Object;JJ)V") => Some(UnsafePrimOp::Put {
            elem: UnsafeElem::Long,
            order: UnsafeMemOrder::Plain,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"putLongUnaligned", b"(Ljava/lang/Object;JJZ)V") => Some(UnsafePrimOp::Put {
            elem: UnsafeElem::Long,
            order: UnsafeMemOrder::Plain,
            has_base: true,
            unaligned_big_endian_arg: true,
        }),
        (b"putLongOpaque", b"(Ljava/lang/Object;JJ)V") => Some(UnsafePrimOp::Put {
            elem: UnsafeElem::Long,
            order: UnsafeMemOrder::Opaque,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"putLongRelease" | b"putOrderedLong", b"(Ljava/lang/Object;JJ)V") => {
            Some(UnsafePrimOp::Put {
                elem: UnsafeElem::Long,
                order: UnsafeMemOrder::Release,
                has_base: true,
                unaligned_big_endian_arg: false,
            })
        }
        (b"putLongVolatile", b"(Ljava/lang/Object;JJ)V") => Some(UnsafePrimOp::Put {
            elem: UnsafeElem::Long,
            order: UnsafeMemOrder::Volatile,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"putFloat", b"(Ljava/lang/Object;JF)V") => Some(UnsafePrimOp::Put {
            elem: UnsafeElem::Float,
            order: UnsafeMemOrder::Plain,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"putFloatOpaque", b"(Ljava/lang/Object;JF)V") => Some(UnsafePrimOp::Put {
            elem: UnsafeElem::Float,
            order: UnsafeMemOrder::Opaque,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"putFloatRelease", b"(Ljava/lang/Object;JF)V") => Some(UnsafePrimOp::Put {
            elem: UnsafeElem::Float,
            order: UnsafeMemOrder::Release,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"putFloatVolatile", b"(Ljava/lang/Object;JF)V") => Some(UnsafePrimOp::Put {
            elem: UnsafeElem::Float,
            order: UnsafeMemOrder::Volatile,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"putDouble", b"(Ljava/lang/Object;JD)V") => Some(UnsafePrimOp::Put {
            elem: UnsafeElem::Double,
            order: UnsafeMemOrder::Plain,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"putDoubleOpaque", b"(Ljava/lang/Object;JD)V") => Some(UnsafePrimOp::Put {
            elem: UnsafeElem::Double,
            order: UnsafeMemOrder::Opaque,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"putDoubleRelease", b"(Ljava/lang/Object;JD)V") => Some(UnsafePrimOp::Put {
            elem: UnsafeElem::Double,
            order: UnsafeMemOrder::Release,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),
        (b"putDoubleVolatile", b"(Ljava/lang/Object;JD)V") => Some(UnsafePrimOp::Put {
            elem: UnsafeElem::Double,
            order: UnsafeMemOrder::Volatile,
            has_base: true,
            unaligned_big_endian_arg: false,
        }),

        // ---- Direct off-heap (long, val) putters ----
        (b"putByte", b"(JB)V") => Some(UnsafePrimOp::Put {
            elem: UnsafeElem::Byte,
            order: UnsafeMemOrder::Plain,
            has_base: false,
            unaligned_big_endian_arg: false,
        }),
        (b"putChar", b"(JC)V") => Some(UnsafePrimOp::Put {
            elem: UnsafeElem::Char,
            order: UnsafeMemOrder::Plain,
            has_base: false,
            unaligned_big_endian_arg: false,
        }),
        (b"putShort", b"(JS)V") => Some(UnsafePrimOp::Put {
            elem: UnsafeElem::Short,
            order: UnsafeMemOrder::Plain,
            has_base: false,
            unaligned_big_endian_arg: false,
        }),
        (b"putInt", b"(JI)V") => Some(UnsafePrimOp::Put {
            elem: UnsafeElem::Int,
            order: UnsafeMemOrder::Plain,
            has_base: false,
            unaligned_big_endian_arg: false,
        }),
        (b"putLong" | b"putAddress", b"(JJ)V") => Some(UnsafePrimOp::Put {
            elem: UnsafeElem::Long,
            order: UnsafeMemOrder::Plain,
            has_base: false,
            unaligned_big_endian_arg: false,
        }),
        (b"putFloat", b"(JF)V") => Some(UnsafePrimOp::Put {
            elem: UnsafeElem::Float,
            order: UnsafeMemOrder::Plain,
            has_base: false,
            unaligned_big_endian_arg: false,
        }),
        (b"putDouble", b"(JD)V") => Some(UnsafePrimOp::Put {
            elem: UnsafeElem::Double,
            order: UnsafeMemOrder::Plain,
            has_base: false,
            unaligned_big_endian_arg: false,
        }),

        // ---- Atomic CAS (int / long) ----
        (b"compareAndSetInt" | b"compareAndSwapInt", b"(Ljava/lang/Object;JII)Z") => {
            Some(UnsafePrimOp::Cas {
                is_long: false,
                return_bool: true,
            })
        }
        (b"compareAndExchangeInt", b"(Ljava/lang/Object;JII)I") => Some(UnsafePrimOp::Cas {
            is_long: false,
            return_bool: false,
        }),
        (b"compareAndSetLong" | b"compareAndSwapLong", b"(Ljava/lang/Object;JJJ)Z") => {
            Some(UnsafePrimOp::Cas {
                is_long: true,
                return_bool: true,
            })
        }
        (b"compareAndExchangeLong", b"(Ljava/lang/Object;JJJ)J") => Some(UnsafePrimOp::Cas {
            is_long: true,
            return_bool: false,
        }),
        // ---- Atomic RMW (getAndAdd / getAndSet int / long) ----
        (b"getAndAddInt", b"(Ljava/lang/Object;JI)I") => Some(UnsafePrimOp::Rmw {
            is_long: false,
            is_add: true,
        }),
        (b"getAndAddLong", b"(Ljava/lang/Object;JJ)J") => Some(UnsafePrimOp::Rmw {
            is_long: true,
            is_add: true,
        }),
        (b"getAndSetInt", b"(Ljava/lang/Object;JI)I") => Some(UnsafePrimOp::Rmw {
            is_long: false,
            is_add: false,
        }),
        (b"getAndSetLong", b"(Ljava/lang/Object;JJ)J") => Some(UnsafePrimOp::Rmw {
            is_long: true,
            is_add: false,
        }),
        _ => None,
    }
}

/// Emits the inline hardware fast path for reference `Unsafe` loads, stores, CAS, and XCHG across
/// both reference arrays (`FastInstanceMeta::FLAG_REF_ARRAY`) and non-`Reference` object instances
/// (exact slot verified via `FastInstanceMeta::all_ref_word_bitmap`), including full SATB and
/// generational card-table barriers.
#[expect(
    clippy::too_many_lines,
    clippy::cast_possible_wrap,
    clippy::missing_asserts_for_indexing,
    reason = "single unified lowering covering reference-array and object-instance reference Unsafe ops with SATB and card barriers"
)]
fn emit_unsafe_ref_fast_path(
    emit: &EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    op: UnsafeRefOp,
    raw_args: &[Value],
    call_ic_fallback: Block,
    done_block: Block,
) {
    let ro = MemFlagsData::trusted().with_readonly(true);
    let ptr_type = emit.ptr_type;
    let recv = i64_to_ptr(builder, ptr_type, raw_args[0]);
    if !emit.barrier_elision.is_known_non_null(recv) {
        let recv_ok = builder.create_block();
        builder
            .ins()
            .brif(recv, recv_ok, &[], call_ic_fallback, &[]);
        builder.switch_to_block(recv_ok);
    }

    let base_ptr = i64_to_ptr(builder, ptr_type, raw_args[1]);
    let base_ok = builder.create_block();
    builder
        .ins()
        .brif(base_ptr, base_ok, &[], call_ic_fallback, &[]);
    builder.switch_to_block(base_ok);

    let offset = raw_args[2];
    let ptr_bytes = i64::from(emit.abi.ptr_bytes);
    let misalign = builder.ins().band_imm_u(offset, ptr_bytes - 1);
    let align_ok = builder.create_block();
    builder
        .ins()
        .brif(misalign, call_ic_fallback, &[], align_ok, &[]);
    builder.switch_to_block(align_ok);

    let tid = builder
        .ins()
        .load(types::I32, ro, base_ptr, emit.heap.type_id_offset as i32);
    let meta_base = builder
        .ins()
        .load(ptr_type, ro, emit.ctx_ptr, emit.abi.ctx_instance_meta);
    let has_meta = builder.ins().icmp_imm_s(IntCC::NotEqual, meta_base, 0);
    let not_prim_arr = builder.ins().icmp_imm_u(IntCC::UnsignedGreaterThan, tid, 8);
    let tid_in_tbl =
        builder
            .ins()
            .icmp_imm_u(IntCC::UnsignedLessThan, tid, FAST_CLASS_MIRROR_SLOTS as i64);
    let can_meta = builder.ins().band(has_meta, not_prim_arr);
    let can_meta = builder.ins().band(can_meta, tid_in_tbl);
    let meta_blk = builder.create_block();
    builder
        .ins()
        .brif(can_meta, meta_blk, &[], call_ic_fallback, &[]);

    builder.switch_to_block(meta_blk);
    let tid_ptr = if ptr_type == types::I64 {
        builder.ins().uextend(types::I64, tid)
    } else {
        tid
    };
    let meta_off = builder.ins().ishl_imm_s(tid_ptr, 4); // `size_of::<FastInstanceMeta>() == 16`
    let entry_ptr = builder.ins().iadd(meta_base, meta_off);
    let flags = builder.ins().load(types::I32, ro, entry_ptr, 4);
    // Bit 2 (`4`) is `FastInstanceMeta::FLAG_REF_ARRAY`.
    let is_ref_arr = builder.ins().band_imm_u(flags, 4);
    let ref_arr_blk = builder.create_block();
    let inst_blk = builder.create_block();
    let perform_blk = builder.create_block();
    builder.append_block_param(perform_blk, ptr_type);
    builder
        .ins()
        .brif(is_ref_arr, ref_arr_blk, &[], inst_blk, &[]);

    // ---- Reference array (`offset` is byte offset from array payload start) ----
    builder.switch_to_block(ref_arr_blk);
    let aux = builder
        .ins()
        .load(types::I32, ro, base_ptr, emit.heap.aux_offset as i32);
    let aux64 = builder.ins().uextend(types::I64, aux);
    let byte_len = builder
        .ins()
        .ishl_imm_s(aux64, i64::from(emit.abi.ref_shift));
    let len_ok = builder
        .ins()
        .icmp_imm_u(IntCC::UnsignedGreaterThanOrEqual, byte_len, ptr_bytes);
    let ref_arr_bounds = builder.create_block();
    builder
        .ins()
        .brif(len_ok, ref_arr_bounds, &[], call_ic_fallback, &[]);

    builder.switch_to_block(ref_arr_bounds);
    let max_off = builder.ins().iadd_imm_s(byte_len, -ptr_bytes);
    let arr_in_bounds = builder
        .ins()
        .icmp(IntCC::UnsignedLessThanOrEqual, offset, max_off);
    let ref_arr_addr = builder.create_block();
    builder
        .ins()
        .brif(arr_in_bounds, ref_arr_addr, &[], call_ic_fallback, &[]);

    builder.switch_to_block(ref_arr_addr);
    let payload = builder
        .ins()
        .iadd_imm_s(base_ptr, i64::from(emit.heap.header_size));
    let arr_off_ptr = i64_to_ptr(builder, ptr_type, offset);
    let elem_addr = builder.ins().iadd(payload, arr_off_ptr);
    builder
        .ins()
        .jump(perform_blk, &[BlockArg::Value(elem_addr)]);

    // ---- Object instance (`offset` is flat byte offset >= HEADER_SIZE) ----
    builder.switch_to_block(inst_blk);
    // Reject classes with >64-word ref fields (`FLAG_OVERFLOW_REFS = 1`) or `Reference.referent`
    // (`FLAG_HAS_REFERENT = 2`, which requires `read_referent_barrier`/`write_referent_barrier`).
    let bad_flags = builder.ins().band_imm_u(flags, 3);
    let inst_size_blk = builder.create_block();
    builder
        .ins()
        .brif(bad_flags, call_ic_fallback, &[], inst_size_blk, &[]);

    builder.switch_to_block(inst_size_blk);
    let inst_size = builder.ins().load(types::I32, ro, entry_ptr, 0);
    let hdr_plus_ptr = i64::from(emit.heap.header_size) + ptr_bytes;
    let size_ok =
        builder
            .ins()
            .icmp_imm_u(IntCC::UnsignedGreaterThanOrEqual, inst_size, hdr_plus_ptr);
    let inst_bounds_blk = builder.create_block();
    builder
        .ins()
        .brif(size_ok, inst_bounds_blk, &[], call_ic_fallback, &[]);

    builder.switch_to_block(inst_bounds_blk);
    let rel = builder
        .ins()
        .iadd_imm_s(offset, -i64::from(emit.heap.header_size));
    let inst_size64 = builder.ins().uextend(types::I64, inst_size);
    let max_rel = builder.ins().iadd_imm_s(inst_size64, -hdr_plus_ptr);
    let inst_in_bounds = builder
        .ins()
        .icmp(IntCC::UnsignedLessThanOrEqual, rel, max_rel);
    let inst_bmp_blk = builder.create_block();
    builder
        .ins()
        .brif(inst_in_bounds, inst_bmp_blk, &[], call_ic_fallback, &[]);

    builder.switch_to_block(inst_bmp_blk);
    let w = builder.ins().ushr_imm_u(rel, i64::from(emit.abi.ref_shift));
    let w_in_bmp = builder.ins().icmp_imm_u(IntCC::UnsignedLessThan, w, 64);
    let inst_bit_blk = builder.create_block();
    builder
        .ins()
        .brif(w_in_bmp, inst_bit_blk, &[], call_ic_fallback, &[]);

    builder.switch_to_block(inst_bit_blk);
    let ref_bitmap = builder.ins().load(types::I64, ro, entry_ptr, 8);
    let shifted = builder.ins().ushr(ref_bitmap, w);
    let is_ref_slot = builder.ins().band_imm_u(shifted, 1);
    let inst_addr_blk = builder.create_block();
    builder
        .ins()
        .brif(is_ref_slot, inst_addr_blk, &[], call_ic_fallback, &[]);

    builder.switch_to_block(inst_addr_blk);
    let inst_off_ptr = i64_to_ptr(builder, ptr_type, offset);
    let inst_slot_addr = builder.ins().iadd(base_ptr, inst_off_ptr);
    builder
        .ins()
        .jump(perform_blk, &[BlockArg::Value(inst_slot_addr)]);

    // ---- Perform memory op with GC barriers ----
    builder.switch_to_block(perform_blk);
    let addr = builder.block_params(perform_blk)[0];
    match op {
        UnsafeRefOp::Get { order } => {
            let val = match order {
                UnsafeMemOrder::Opaque | UnsafeMemOrder::Acquire | UnsafeMemOrder::Volatile => {
                    builder
                        .ins()
                        .atomic_load(ptr_type, MemFlagsData::trusted(), addr)
                }
                UnsafeMemOrder::Plain | UnsafeMemOrder::Release => {
                    builder
                        .ins()
                        .load(ptr_type, MemFlagsData::trusted(), addr, 0)
                }
            };
            let encoded = ptr_to_i64(builder, ptr_type, val);
            builder.ins().jump(done_block, &[BlockArg::Value(encoded)]);
        }
        UnsafeRefOp::Put { order } => {
            let new_val = i64_to_ptr(builder, ptr_type, raw_args[3]);
            emit.emit_satb_atomic_or_plain_ref_store(
                builder,
                addr,
                new_val,
                |builder| match order {
                    UnsafeMemOrder::Volatile => {
                        emit_seqcst_store(builder, emit.isa, new_val, addr);
                    }
                    UnsafeMemOrder::Release => {
                        if emit.isa.name() == "x64" {
                            builder
                                .ins()
                                .store(MemFlagsData::trusted(), new_val, addr, 0);
                        } else {
                            builder
                                .ins()
                                .atomic_store(MemFlagsData::trusted(), new_val, addr);
                        }
                    }
                    UnsafeMemOrder::Plain | UnsafeMemOrder::Opaque | UnsafeMemOrder::Acquire => {
                        builder
                            .ins()
                            .store(MemFlagsData::trusted(), new_val, addr, 0);
                    }
                },
            );
            emit.emit_card_mark_only(builder, base_ptr, addr, new_val, false);
            let zero64 = builder.ins().iconst(types::I64, 0);
            builder.ins().jump(done_block, &[BlockArg::Value(zero64)]);
        }
        UnsafeRefOp::Cas { return_bool } => {
            let exp = i64_to_ptr(builder, ptr_type, raw_args[3]);
            let new_v = i64_to_ptr(builder, ptr_type, raw_args[4]);
            let prev = builder
                .ins()
                .atomic_cas(MemFlagsData::trusted(), addr, exp, new_v);
            let succeeded = builder.ins().icmp(IntCC::Equal, prev, exp);
            let cas_ok = builder.create_block();
            let cas_done = builder.create_block();
            builder.ins().brif(succeeded, cas_ok, &[], cas_done, &[]);

            builder.switch_to_block(cas_ok);
            // No safepoint exists between `atomic_cas` and the SATB/card barriers below; `prev`
            // is the exact overwritten reference (zero TOCTOU race and zero extra memory load).
            emit.emit_satb_barrier_for_old_val(builder, prev);
            emit.emit_card_mark_only(builder, base_ptr, addr, new_v, false);
            builder.ins().jump(cas_done, &[]);

            builder.switch_to_block(cas_done);
            let encoded = if return_bool {
                builder.ins().uextend(types::I64, succeeded)
            } else {
                ptr_to_i64(builder, ptr_type, prev)
            };
            builder.ins().jump(done_block, &[BlockArg::Value(encoded)]);
        }
        UnsafeRefOp::Xchg => {
            let new_v = i64_to_ptr(builder, ptr_type, raw_args[3]);
            let prev = builder.ins().atomic_rmw(
                ptr_type,
                MemFlagsData::trusted(),
                AtomicRmwOp::Xchg,
                addr,
                new_v,
            );
            emit.emit_satb_barrier_for_old_val(builder, prev);
            emit.emit_card_mark_only(builder, base_ptr, addr, new_v, false);
            let encoded = ptr_to_i64(builder, ptr_type, prev);
            builder.ins().jump(done_block, &[BlockArg::Value(encoded)]);
        }
    }
}

/// Verifies that a `ScopedMemoryAccess` session argument is either `null` (all `DirectByteBuffer`
/// and `MappedByteBuffer` accesses) or an unowned open `MemorySessionImpl` (`owner == null &&
/// atomic_load(state) >= 0`, covering `GlobalSession`, `ImplicitSession`, and open `SharedSession`).
/// Any confined or closed session jumps cleanly to `call_ic_fallback`.
#[expect(
    clippy::cast_possible_wrap,
    reason = "field offsets within MemorySessionImpl are small positive values"
)]
fn emit_scoped_session_guard(
    emit: &EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    session_raw: Value,
    call_ic_fallback: Block,
) {
    let session_ptr = i64_to_ptr(builder, emit.ptr_type, session_raw);
    let session_ok = builder.create_block();
    if let Some((owner_off, state_off)) = emit.inliner.resolve_memory_session_layout() {
        let non_null_blk = builder.create_block();
        builder
            .ins()
            .brif(session_ptr, non_null_blk, &[], session_ok, &[]);
        builder.switch_to_block(non_null_blk);
        let ro = MemFlagsData::trusted().with_readonly(true);
        let owner = builder
            .ins()
            .load(emit.ptr_type, ro, session_ptr, owner_off as i32);
        let unowned_blk = builder.create_block();
        builder
            .ins()
            .brif(owner, call_ic_fallback, &[], unowned_blk, &[]);
        builder.switch_to_block(unowned_blk);
        let state_addr = builder.ins().iadd_imm_s(session_ptr, i64::from(state_off));
        let state = builder
            .ins()
            .atomic_load(types::I32, MemFlagsData::trusted(), state_addr);
        let is_open = builder
            .ins()
            .icmp_imm_s(IntCC::SignedGreaterThanOrEqual, state, 0);
        builder
            .ins()
            .brif(is_open, session_ok, &[], call_ic_fallback, &[]);
    } else {
        builder
            .ins()
            .brif(session_ptr, call_ic_fallback, &[], session_ok, &[]);
    }
    builder.switch_to_block(session_ok);
}

/// Emits the inline hardware fast path for `classified`, jumping to `done_block(result_i64)` on hit
/// and `call_ic_fallback` on any guard miss.
#[expect(
    clippy::too_many_lines,
    clippy::cast_possible_wrap,
    clippy::missing_asserts_for_indexing,
    reason = "single unified lowering covering scoped session guards, managed fast-region table, off-heap occupancy guard, primitive-array bounds guard, copyMemory, and hardware load/store/CAS; arity is validated by classify_unsafe_op"
)]
pub(super) fn emit_unsafe_inline_fast_path(
    emit: &EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    classified: ClassifiedUnsafeOp,
    raw_args: &[Value],
    call_ic_fallback: Block,
    done_block: Block,
) {
    let session_args = usize::from(classified.session_args);
    let ro = MemFlagsData::trusted().with_readonly(true);
    let recv = i64_to_ptr(builder, emit.ptr_type, raw_args[0]);
    if !emit.barrier_elision.is_known_non_null(recv) {
        let recv_ok = builder.create_block();
        builder
            .ins()
            .brif(recv, recv_ok, &[], call_ic_fallback, &[]);
        builder.switch_to_block(recv_ok);
    }
    for s in 0..session_args {
        emit_scoped_session_guard(emit, builder, raw_args[1 + s], call_ic_fallback);
    }

    // Build shifted argument view `[recv, args_after_sessions...]` without heap allocation.
    let mut shifted_buf = [raw_args[0]; 6];
    let mut shifted_len = 1usize;
    for &arg in &raw_args[1 + session_args..] {
        if let Some(slot) = shifted_buf.get_mut(shifted_len) {
            *slot = arg;
            shifted_len += 1;
        }
    }
    let op_args = &shifted_buf[..shifted_len];

    let op = match classified.op {
        UnsafeInlineOp::Ref(ref_op) => {
            emit_unsafe_ref_fast_path(emit, builder, ref_op, op_args, call_ic_fallback, done_block);
            return;
        }
        UnsafeInlineOp::CopyMemory { has_base } => {
            if emit.abi.is_wasm32 {
                builder.ins().jump(call_ic_fallback, &[]);
                return;
            }
            let fn_ptr = builder.ins().load(
                emit.ptr_type,
                ro,
                emit.ctx_ptr,
                emit.abi.ctx_copy_memory_fast,
            );
            let has_fn = builder.create_block();
            builder
                .ins()
                .brif(fn_ptr, has_fn, &[], call_ic_fallback, &[]);
            builder.switch_to_block(has_fn);

            let zero64 = builder.ins().iconst(types::I64, 0);
            let (src_base, src_off, dst_base, dst_off, bytes) = if has_base {
                (op_args[1], op_args[2], op_args[3], op_args[4], op_args[5])
            } else {
                (zero64, op_args[1], zero64, op_args[2], op_args[3])
            };
            let mut sig = Signature::new(emit.isa.default_call_conv());
            sig.params.push(AbiParam::new(emit.ptr_type));
            for _ in 0..5 {
                sig.params.push(AbiParam::new(types::I64));
            }
            sig.returns.push(AbiParam::new(types::I32));
            let sig_ref = builder.import_signature(sig);
            let call = builder.ins().call_indirect(
                sig_ref,
                fn_ptr,
                &[emit.ctx_ptr, src_base, src_off, dst_base, dst_off, bytes],
            );
            let handled = builder.inst_results(call)[0];
            builder.ins().brif(
                handled,
                done_block,
                &[BlockArg::Value(zero64)],
                call_ic_fallback,
                &[],
            );
            return;
        }
        UnsafeInlineOp::Prim(prim_op) => prim_op,
    };

    let (has_base, width, needs_natural_alignment, mutates_memory) = match op {
        UnsafePrimOp::Get {
            elem,
            order,
            has_base,
            ..
        } => (
            has_base,
            elem.byte_width(),
            order != UnsafeMemOrder::Plain && elem.byte_width() > 1,
            false,
        ),
        UnsafePrimOp::Put {
            elem,
            order,
            has_base,
            ..
        } => (
            has_base,
            elem.byte_width(),
            order != UnsafeMemOrder::Plain && elem.byte_width() > 1,
            true,
        ),
        UnsafePrimOp::Cas { is_long, .. } | UnsafePrimOp::Rmw { is_long, .. } => {
            (true, if is_long { 8 } else { 4 }, true, true)
        }
    };

    let offset = if has_base { op_args[2] } else { op_args[1] };

    // On 32-bit targets (`wasm32` and 32-bit native MIPS O32), off-heap-only overloads delegate
    // directly to the Rust helper so 64-bit raw addresses never truncate to `I32`.
    if !has_base && (emit.abi.is_wasm32 || emit.abi.is_32bit()) {
        builder.ins().jump(call_ic_fallback, &[]);
        return;
    }

    let perform_blk = builder.create_block();
    builder.append_block_param(perform_blk, emit.ptr_type);

    let emit_offheap_path = |builder: &mut FunctionBuilder<'_>| {
        let foreign_occ_blk = builder.create_block();
        let managed_hit_blk = builder.create_block();

        // 1. Lock-free `FastNativeRegionTable` lookup (covers `Unsafe.allocateMemory` and OS
        // `mmap` / `MappedByteBuffer` / `MemorySegment` backings with zero locks and zero FFI).
        let regions_ptr = builder.ins().load(
            emit.ptr_type,
            ro,
            emit.ctx_ptr,
            emit.abi.ctx_native_mem_regions,
        );
        let has_regions_blk = builder.create_block();
        builder
            .ins()
            .brif(regions_ptr, has_regions_blk, &[], foreign_occ_blk, &[]);

        builder.switch_to_block(has_regions_blk);
        let active = builder
            .ins()
            .atomic_load(types::I64, MemFlagsData::trusted(), regions_ptr);
        let has_active_blk = builder.create_block();
        builder
            .ins()
            .brif(active, has_active_blk, &[], foreign_occ_blk, &[]);

        builder.switch_to_block(has_active_blk);
        let slots_base = builder
            .ins()
            .iadd_imm_s(regions_ptr, i64::from(FAST_NATIVE_REGION_SLOTS_OFFSET));
        let min_laf = if mutates_memory {
            (FAST_NATIVE_REGION_WRITABLE_BIT | (width as u64)) as i64
        } else {
            width as i64
        };
        let len_mask_v = builder
            .ins()
            .iconst(types::I64, FAST_NATIVE_REGION_LEN_MASK as i64);
        let neg_min_laf = builder.ins().iconst(types::I64, min_laf.wrapping_neg());
        let neg_width = -(width as i64);

        // Fast MRU slot probe (`ctx.native_mem_last_slot`).
        let scan_init_blk = builder.create_block();
        let mru_probe_blk = builder.create_block();
        let last_slot = builder.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            emit.ctx_ptr,
            emit.abi.ctx_native_mem_last_slot,
        );
        let last_in_bounds = builder
            .ins()
            .icmp(IntCC::UnsignedLessThan, last_slot, active);
        builder
            .ins()
            .brif(last_in_bounds, mru_probe_blk, &[], scan_init_blk, &[]);

        builder.switch_to_block(mru_probe_blk);
        let mru_off = builder.ins().ishl_imm_s(last_slot, 4);
        let mru_slot_ptr = builder.ins().iadd(slots_base, mru_off);
        let mru_laf_ptr = builder.ins().iadd_imm_s(mru_slot_ptr, 8);
        let mru_laf = builder
            .ins()
            .atomic_load(types::I64, MemFlagsData::trusted(), mru_laf_ptr);
        let (mru_len_ok, mru_max_rel) = if mutates_memory {
            let min_v = builder.ins().iconst(types::I64, min_laf);
            let ok = builder
                .ins()
                .icmp(IntCC::UnsignedGreaterThanOrEqual, mru_laf, min_v);
            let max_rel = builder.ins().iadd(mru_laf, neg_min_laf);
            (ok, max_rel)
        } else {
            let reg_len = builder.ins().band(mru_laf, len_mask_v);
            let ok =
                builder
                    .ins()
                    .icmp_imm_u(IntCC::UnsignedGreaterThanOrEqual, reg_len, width as i64);
            let max_rel = builder.ins().iadd_imm_s(reg_len, neg_width);
            (ok, max_rel)
        };
        let mru_range_blk = builder.create_block();
        builder
            .ins()
            .brif(mru_len_ok, mru_range_blk, &[], scan_init_blk, &[]);

        builder.switch_to_block(mru_range_blk);
        let mru_base = builder
            .ins()
            .load(types::I64, MemFlagsData::trusted(), mru_slot_ptr, 0);
        let mru_rel = builder.ins().isub(offset, mru_base);
        let mru_in_range = builder
            .ins()
            .icmp(IntCC::UnsignedLessThanOrEqual, mru_rel, mru_max_rel);
        builder
            .ins()
            .brif(mru_in_range, managed_hit_blk, &[], scan_init_blk, &[]);

        // Bounded scan over `0..active`.
        builder.switch_to_block(scan_init_blk);
        let scan_loop_blk = builder.create_block();
        builder.append_block_param(scan_loop_blk, types::I64);
        let zero64 = builder.ins().iconst(types::I64, 0);
        builder
            .ins()
            .jump(scan_loop_blk, &[BlockArg::Value(zero64)]);

        builder.switch_to_block(scan_loop_blk);
        let idx = builder.block_params(scan_loop_blk)[0];
        let idx_lt = builder.ins().icmp(IntCC::UnsignedLessThan, idx, active);
        let scan_body_blk = builder.create_block();
        builder
            .ins()
            .brif(idx_lt, scan_body_blk, &[], foreign_occ_blk, &[]);

        builder.switch_to_block(scan_body_blk);
        let next_idx = builder.ins().iadd_imm_s(idx, 1);
        let slot_off = builder.ins().ishl_imm_s(idx, 4);
        let slot_ptr = builder.ins().iadd(slots_base, slot_off);
        let laf_ptr = builder.ins().iadd_imm_s(slot_ptr, 8);
        let laf = builder
            .ins()
            .atomic_load(types::I64, MemFlagsData::trusted(), laf_ptr);
        let (len_ok, max_rel) = if mutates_memory {
            let min_v = builder.ins().iconst(types::I64, min_laf);
            let ok = builder
                .ins()
                .icmp(IntCC::UnsignedGreaterThanOrEqual, laf, min_v);
            let max_rel = builder.ins().iadd(laf, neg_min_laf);
            (ok, max_rel)
        } else {
            let reg_len = builder.ins().band(laf, len_mask_v);
            let ok =
                builder
                    .ins()
                    .icmp_imm_u(IntCC::UnsignedGreaterThanOrEqual, reg_len, width as i64);
            let max_rel = builder.ins().iadd_imm_s(reg_len, neg_width);
            (ok, max_rel)
        };
        let scan_range_blk = builder.create_block();
        builder.ins().brif(
            len_ok,
            scan_range_blk,
            &[],
            scan_loop_blk,
            &[BlockArg::Value(next_idx)],
        );

        builder.switch_to_block(scan_range_blk);
        let region_base = builder
            .ins()
            .load(types::I64, MemFlagsData::trusted(), slot_ptr, 0);
        let rel = builder.ins().isub(offset, region_base);
        let in_range = builder
            .ins()
            .icmp(IntCC::UnsignedLessThanOrEqual, rel, max_rel);
        let scan_hit_blk = builder.create_block();
        builder.ins().brif(
            in_range,
            scan_hit_blk,
            &[],
            scan_loop_blk,
            &[BlockArg::Value(next_idx)],
        );

        builder.switch_to_block(scan_hit_blk);
        builder.ins().store(
            MemFlagsData::trusted(),
            idx,
            emit.ctx_ptr,
            emit.abi.ctx_native_mem_last_slot,
        );
        builder.ins().jump(managed_hit_blk, &[]);

        builder.switch_to_block(managed_hit_blk);
        if width > 1 && needs_natural_alignment {
            let misalign = builder.ins().band_imm_u(offset, (width - 1) as i64);
            builder.ins().brif(
                misalign,
                call_ic_fallback,
                &[],
                perform_blk,
                &[BlockArg::Value(offset)],
            );
        } else {
            builder.ins().jump(perform_blk, &[BlockArg::Value(offset)]);
        }

        // 2. Foreign host pointer fallback (only active when foreign host memory is enabled).
        builder.switch_to_block(foreign_occ_blk);
        let occ_ptr = builder.ins().load(
            emit.ptr_type,
            ro,
            emit.ctx_ptr,
            emit.abi.ctx_native_mem_occupancy,
        );
        let has_occ = builder.create_block();
        builder
            .ins()
            .brif(occ_ptr, has_occ, &[], call_ic_fallback, &[]);
        builder.switch_to_block(has_occ);

        // Signed `offset >= 0x1_0000` proves `offset >= 0`, above guard page, and `offset + 8`
        // cannot overflow.
        let ge_min = builder.ins().icmp_imm_s(
            IntCC::SignedGreaterThanOrEqual,
            offset,
            MIN_FOREIGN_HOST_ADDRESS,
        );
        let min_ok = builder.create_block();
        builder
            .ins()
            .brif(ge_min, min_ok, &[], call_ic_fallback, &[]);
        builder.switch_to_block(min_ok);

        if width > 1 {
            let align_ok = builder.create_block();
            if needs_natural_alignment {
                // Natural alignment also guarantees the access never crosses a 2 MiB bucket.
                let misalign = builder.ins().band_imm_u(offset, (width - 1) as i64);
                builder
                    .ins()
                    .brif(misalign, call_ic_fallback, &[], align_ok, &[]);
            } else {
                let in_bucket = builder
                    .ins()
                    .band_imm_u(offset, (MANAGED_OCCUPANCY_BUCKET_BYTES - 1) as i64);
                let fits = builder.ins().icmp_imm_u(
                    IntCC::UnsignedLessThanOrEqual,
                    in_bucket,
                    (MANAGED_OCCUPANCY_BUCKET_BYTES - width) as i64,
                );
                builder
                    .ins()
                    .brif(fits, align_ok, &[], call_ic_fallback, &[]);
            }
            builder.switch_to_block(align_ok);
        }

        let bucket = builder
            .ins()
            .ushr_imm_u(offset, i64::from(MANAGED_OCCUPANCY_SHIFT));
        let idx = builder
            .ins()
            .band_imm_u(bucket, (MANAGED_OCCUPANCY_BITS - 1) as i64);
        let word_idx = builder.ins().ushr_imm_u(idx, 6);
        let word_off = builder.ins().ishl_imm_s(word_idx, 3);
        let word_addr = builder.ins().iadd(occ_ptr, word_off);
        let word = builder
            .ins()
            .atomic_load(types::I64, MemFlagsData::trusted(), word_addr);
        let bit_idx = builder.ins().band_imm_u(idx, 63);
        let shifted = builder.ins().ushr(word, bit_idx);
        let occupied = builder.ins().band_imm_u(shifted, 1);
        builder.ins().brif(
            occupied,
            call_ic_fallback,
            &[],
            perform_blk,
            &[BlockArg::Value(offset)],
        );
    };

    if has_base {
        let base_ptr = i64_to_ptr(builder, emit.ptr_type, op_args[1]);
        let heap_blk = builder.create_block();
        if emit.abi.is_wasm32 || emit.abi.is_32bit() {
            builder
                .ins()
                .brif(base_ptr, heap_blk, &[], call_ic_fallback, &[]);
        } else {
            let offheap_blk = builder.create_block();
            builder
                .ins()
                .brif(base_ptr, heap_blk, &[], offheap_blk, &[]);
            builder.switch_to_block(offheap_blk);
            emit_offheap_path(builder);
        }

        builder.switch_to_block(heap_blk);
        debug_assert_eq!(emit.heap.type_id_boolean_array, 1);
        debug_assert_eq!(emit.heap.type_id_byte_array, 2);
        debug_assert_eq!(emit.heap.type_id_char_array, 3);
        debug_assert_eq!(emit.heap.type_id_short_array, 4);
        debug_assert_eq!(emit.heap.type_id_int_array, 5);
        debug_assert_eq!(emit.heap.type_id_long_array, 6);
        debug_assert_eq!(emit.heap.type_id_float_array, 7);
        debug_assert_eq!(emit.heap.type_id_double_array, 8);

        let tid = builder
            .ins()
            .load(types::I32, ro, base_ptr, emit.heap.type_id_offset as i32);
        let tid_m1 = builder.ins().iadd_imm_s(tid, -1);
        let is_prim_arr = builder.ins().icmp_imm_u(IntCC::UnsignedLessThan, tid_m1, 8);
        let prim_ok = builder.create_block();
        let inst_chk = builder.create_block();
        builder.ins().brif(is_prim_arr, prim_ok, &[], inst_chk, &[]);

        // ---- Object-instance fast path (`tid > 8`, flat byte offset `>= HEADER_SIZE`) ----
        builder.switch_to_block(inst_chk);
        let meta_base =
            builder
                .ins()
                .load(emit.ptr_type, ro, emit.ctx_ptr, emit.abi.ctx_instance_meta);
        let has_meta = builder.ins().icmp_imm_s(IntCC::NotEqual, meta_base, 0);
        let tid_in_tbl =
            builder
                .ins()
                .icmp_imm_u(IntCC::UnsignedLessThan, tid, FAST_CLASS_MIRROR_SLOTS as i64);
        let can_inst = builder.ins().band(has_meta, tid_in_tbl);
        let inst_meta_blk = builder.create_block();
        builder
            .ins()
            .brif(can_inst, inst_meta_blk, &[], call_ic_fallback, &[]);

        builder.switch_to_block(inst_meta_blk);
        let tid_ptr = if emit.ptr_type == types::I64 {
            builder.ins().uextend(types::I64, tid)
        } else {
            tid
        };
        let meta_off = builder.ins().ishl_imm_s(tid_ptr, 4); // `size_of::<FastInstanceMeta>() == 16`
        let entry_ptr = builder.ins().iadd(meta_base, meta_off);
        let inst_size = builder.ins().load(types::I32, ro, entry_ptr, 0);
        let hdr_plus_w = i64::from(emit.heap.header_size) + (width as i64);
        let inst_size_ok =
            builder
                .ins()
                .icmp_imm_u(IntCC::UnsignedGreaterThanOrEqual, inst_size, hdr_plus_w);
        let inst_bounds_blk = builder.create_block();
        builder
            .ins()
            .brif(inst_size_ok, inst_bounds_blk, &[], call_ic_fallback, &[]);

        // Overflow-proof bounds check: `offset >= HEADER_SIZE && (offset - HEADER_SIZE) <= inst_size - HEADER_SIZE - width`.
        // This simultaneously rejects negative offsets, header-overlapping offsets (`< 16`),
        // `STATIC_FIELD_OFFSET_MASK` (`1 << 62`), and past-the-end offsets in one unsigned compare!
        builder.switch_to_block(inst_bounds_blk);
        let rel = builder
            .ins()
            .iadd_imm_s(offset, -i64::from(emit.heap.header_size));
        let inst_size64 = builder.ins().uextend(types::I64, inst_size);
        let max_rel = builder.ins().iadd_imm_s(inst_size64, -hdr_plus_w);
        let inst_in_bounds = builder
            .ins()
            .icmp(IntCC::UnsignedLessThanOrEqual, rel, max_rel);
        let inst_align_blk = builder.create_block();
        builder
            .ins()
            .brif(inst_in_bounds, inst_align_blk, &[], call_ic_fallback, &[]);

        builder.switch_to_block(inst_align_blk);
        if needs_natural_alignment {
            let misalign = builder.ins().band_imm_u(offset, (width - 1) as i64);
            let inst_aligned = builder.create_block();
            builder
                .ins()
                .brif(misalign, call_ic_fallback, &[], inst_aligned, &[]);
            builder.switch_to_block(inst_aligned);
        }

        // For mutating primitive ops (`Put` / `Cas` / `Rmw`), verify no GC reference slot overlaps
        // `[offset, offset + width)` using `FastInstanceMeta::all_ref_word_bitmap`.
        if mutates_memory {
            let flags = builder.ins().load(types::I32, ro, entry_ptr, 4);
            let overflow_refs = builder.ins().band_imm_u(flags, 1);
            let no_overflow_blk = builder.create_block();
            builder
                .ins()
                .brif(overflow_refs, call_ic_fallback, &[], no_overflow_blk, &[]);
            builder.switch_to_block(no_overflow_blk);

            let ref_bitmap = builder.ins().load(types::I64, ro, entry_ptr, 8);
            let w0 = builder.ins().ushr_imm_u(rel, i64::from(emit.abi.ref_shift));
            let rel_last = builder.ins().iadd_imm_s(rel, (width as i64) - 1);
            let w1 = builder
                .ins()
                .ushr_imm_u(rel_last, i64::from(emit.abi.ref_shift));
            let w1_in_bmp = builder.ins().icmp_imm_u(IntCC::UnsignedLessThan, w1, 64);
            let bmp_chk_blk = builder.create_block();
            let bmp_ok_blk = builder.create_block();
            // If `w1 >= 64` and `overflow_refs == 0`, there are NO reference fields at word >= 64,
            // so we only need to check `w0` if `w0 < 64` (conservatively fall back if `w0 < 64 && w1 >= 64`).
            let w0_ge_64 = builder
                .ins()
                .icmp_imm_u(IntCC::UnsignedGreaterThanOrEqual, w0, 64);
            let hi_ok_blk = builder.create_block();
            builder
                .ins()
                .brif(w1_in_bmp, bmp_chk_blk, &[], hi_ok_blk, &[]);

            builder.switch_to_block(hi_ok_blk);
            builder
                .ins()
                .brif(w0_ge_64, bmp_ok_blk, &[], call_ic_fallback, &[]);

            builder.switch_to_block(bmp_chk_blk);
            let shifted0 = builder.ins().ushr(ref_bitmap, w0);
            let shifted1 = builder.ins().ushr(ref_bitmap, w1);
            let mut overlap = builder.ins().bor(shifted0, shifted1);
            if width > emit.abi.ptr_bytes as usize {
                // On 32-bit targets, an unaligned 8-byte write can span 3 pointer words (`w0`, `w0+1`, `w1`).
                let w_mid = builder.ins().iadd_imm_s(w0, 1);
                let shifted_mid = builder.ins().ushr(ref_bitmap, w_mid);
                overlap = builder.ins().bor(overlap, shifted_mid);
            }
            let overlap_bit = builder.ins().band_imm_u(overlap, 1);
            builder
                .ins()
                .brif(overlap_bit, call_ic_fallback, &[], bmp_ok_blk, &[]);

            builder.switch_to_block(bmp_ok_blk);
        }

        let inst_off_ptr = i64_to_ptr(builder, emit.ptr_type, offset);
        let inst_elem_addr = builder.ins().iadd(base_ptr, inst_off_ptr);
        builder
            .ins()
            .jump(perform_blk, &[BlockArg::Value(inst_elem_addr)]);

        // ---- Primitive-array fast path (`tid` in `1..=8`, byte offset relative to payload) ----
        builder.switch_to_block(prim_ok);

        let shift_bits = builder.ins().ishl_imm_s(tid_m1, 1);
        let table_v = builder.ins().iconst(types::I32, PRIM_ARRAY_SHIFT_TABLE);
        let shifted_tbl = builder.ins().ushr(table_v, shift_bits);
        let elem_shift = builder.ins().band_imm_u(shifted_tbl, 3);

        let aux = builder
            .ins()
            .load(types::I32, ro, base_ptr, emit.heap.aux_offset as i32);
        let aux64 = builder.ins().uextend(types::I64, aux);
        let byte_len = builder.ins().ishl(aux64, elem_shift);

        // Overflow-proof bounds check: `byte_len >= width && (offset as u64) <= byte_len - width`.
        let len_ok =
            builder
                .ins()
                .icmp_imm_u(IntCC::UnsignedGreaterThanOrEqual, byte_len, width as i64);
        let bounds_chk = builder.create_block();
        builder
            .ins()
            .brif(len_ok, bounds_chk, &[], call_ic_fallback, &[]);
        builder.switch_to_block(bounds_chk);

        let max_off = builder.ins().iadd_imm_s(byte_len, -(width as i64));
        let in_bounds = builder
            .ins()
            .icmp(IntCC::UnsignedLessThanOrEqual, offset, max_off);
        let align_blk = builder.create_block();
        builder
            .ins()
            .brif(in_bounds, align_blk, &[], call_ic_fallback, &[]);
        builder.switch_to_block(align_blk);

        if needs_natural_alignment {
            let misalign = builder.ins().band_imm_u(offset, (width - 1) as i64);
            let aligned_blk = builder.create_block();
            builder
                .ins()
                .brif(misalign, call_ic_fallback, &[], aligned_blk, &[]);
            builder.switch_to_block(aligned_blk);
        }

        let payload = builder
            .ins()
            .iadd_imm_s(base_ptr, i64::from(emit.heap.header_size));
        let off_ptr = i64_to_ptr(builder, emit.ptr_type, offset);
        let elem_addr = builder.ins().iadd(payload, off_ptr);
        builder
            .ins()
            .jump(perform_blk, &[BlockArg::Value(elem_addr)]);
    } else {
        emit_offheap_path(builder);
    }

    builder.switch_to_block(perform_blk);
    let addr = builder.block_params(perform_blk)[0];
    match op {
        UnsafePrimOp::Get {
            elem,
            order,
            unaligned_big_endian_arg,
            ..
        } => {
            let ty = elem.mem_type();
            let mem_flags = MemFlagsData::trusted().with_aligned(needs_natural_alignment);
            let raw = match order {
                UnsafeMemOrder::Opaque | UnsafeMemOrder::Acquire | UnsafeMemOrder::Volatile => {
                    builder.ins().atomic_load(ty, MemFlagsData::trusted(), addr)
                }
                UnsafeMemOrder::Plain | UnsafeMemOrder::Release => {
                    builder.ins().load(ty, mem_flags, addr, 0)
                }
            };
            let val = if unaligned_big_endian_arg {
                let be_i32 = builder.ins().ireduce(types::I32, op_args[3]);
                let need_swap = if emit.isa.is_big_endian() {
                    builder.ins().icmp_imm_s(IntCC::Equal, be_i32, 0)
                } else {
                    builder.ins().icmp_imm_s(IntCC::NotEqual, be_i32, 0)
                };
                let swapped = builder.ins().bswap(raw);
                builder.ins().select(need_swap, swapped, raw)
            } else {
                raw
            };
            let encoded = match elem {
                UnsafeElem::Boolean => {
                    let nz = builder.ins().icmp_imm_s(IntCC::NotEqual, val, 0);
                    builder.ins().uextend(types::I64, nz)
                }
                UnsafeElem::Byte | UnsafeElem::Short | UnsafeElem::Int => {
                    builder.ins().sextend(types::I64, val)
                }
                UnsafeElem::Char | UnsafeElem::Float => builder.ins().uextend(types::I64, val),
                UnsafeElem::Long | UnsafeElem::Double => val,
            };
            builder.ins().jump(done_block, &[BlockArg::Value(encoded)]);
        }
        UnsafePrimOp::Put {
            elem,
            order,
            has_base,
            unaligned_big_endian_arg,
        } => {
            let val_raw = if has_base { op_args[3] } else { op_args[2] };
            let ty = elem.mem_type();
            let narrowed = if elem == UnsafeElem::Boolean {
                let i32_v = builder.ins().ireduce(types::I32, val_raw);
                builder.ins().icmp_imm_s(IntCC::NotEqual, i32_v, 0)
            } else if ty == types::I64 {
                val_raw
            } else {
                builder.ins().ireduce(ty, val_raw)
            };
            let val = if unaligned_big_endian_arg {
                let be_i32 = builder.ins().ireduce(types::I32, op_args[4]);
                let need_swap = if emit.isa.is_big_endian() {
                    builder.ins().icmp_imm_s(IntCC::Equal, be_i32, 0)
                } else {
                    builder.ins().icmp_imm_s(IntCC::NotEqual, be_i32, 0)
                };
                let swapped = builder.ins().bswap(narrowed);
                builder.ins().select(need_swap, swapped, narrowed)
            } else {
                narrowed
            };
            let mem_flags = MemFlagsData::trusted().with_aligned(needs_natural_alignment);
            match order {
                UnsafeMemOrder::Volatile => {
                    emit_seqcst_store(builder, emit.isa, val, addr);
                }
                UnsafeMemOrder::Release => {
                    if emit.isa.name() == "x64" {
                        builder.ins().store(mem_flags, val, addr, 0);
                    } else {
                        builder
                            .ins()
                            .atomic_store(MemFlagsData::trusted(), val, addr);
                    }
                }
                UnsafeMemOrder::Opaque => {
                    if ty == types::I64 && emit.abi.is_32bit() && !emit.abi.is_wasm32 {
                        // On 32-bit native targets (e.g. MIPS32/R5900), 64-bit atomics are backed
                        // by `portable_atomic::AtomicU64`'s striped lock; a plain 64-bit store
                        // would lower to two unlocked 32-bit `sw` instructions and tear or race
                        // outside the lock with atomic readers/CAS/RMW.
                        builder
                            .ins()
                            .atomic_store(MemFlagsData::trusted(), val, addr);
                    } else {
                        builder.ins().store(mem_flags, val, addr, 0);
                    }
                }
                UnsafeMemOrder::Plain | UnsafeMemOrder::Acquire => {
                    builder.ins().store(mem_flags, val, addr, 0);
                }
            }
            let zero64 = builder.ins().iconst(types::I64, 0);
            builder.ins().jump(done_block, &[BlockArg::Value(zero64)]);
        }
        UnsafePrimOp::Cas {
            is_long,
            return_bool,
        } => {
            let (exp, new_v) = if is_long {
                (op_args[3], op_args[4])
            } else {
                (
                    builder.ins().ireduce(types::I32, op_args[3]),
                    builder.ins().ireduce(types::I32, op_args[4]),
                )
            };
            let prev = builder
                .ins()
                .atomic_cas(MemFlagsData::trusted(), addr, exp, new_v);
            let encoded = if return_bool {
                let eq = builder.ins().icmp(IntCC::Equal, prev, exp);
                builder.ins().uextend(types::I64, eq)
            } else if is_long {
                prev
            } else {
                builder.ins().sextend(types::I64, prev)
            };
            builder.ins().jump(done_block, &[BlockArg::Value(encoded)]);
        }
        UnsafePrimOp::Rmw { is_long, is_add } => {
            let (ty, operand) = if is_long {
                (types::I64, op_args[3])
            } else {
                (types::I32, builder.ins().ireduce(types::I32, op_args[3]))
            };
            let rmw_op = if is_add {
                AtomicRmwOp::Add
            } else {
                AtomicRmwOp::Xchg
            };
            let prev = builder
                .ins()
                .atomic_rmw(ty, MemFlagsData::trusted(), rmw_op, addr, operand);
            let encoded = if is_long {
                prev
            } else {
                builder.ins().sextend(types::I64, prev)
            };
            builder.ins().jump(done_block, &[BlockArg::Value(encoded)]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_unsafe_op_covers_all_ref_prim_and_negative_overloads() {
        let mut pool = ConstantPool::default();
        let jdk_unsafe = pool
            .add_class("jdk/internal/misc/Unsafe")
            .expect("jdk unsafe");
        let sun_unsafe = pool.add_class("sun/misc/Unsafe").expect("sun unsafe");
        let other_cls = pool.add_class("java/lang/Object").expect("object");

        // Non-virtual, non-Unsafe, and invalid CP indices must return None.
        let obj_m = pool
            .add_method_ref(other_cls, "getInt", "(Ljava/lang/Object;J)I")
            .expect("obj method");
        assert!(classify_unsafe_op(&pool, CallTarget::Virtual(obj_m)).is_none());
        assert!(!is_unsafe_inline_op(&pool, CallTarget::Static(obj_m)));
        assert!(classify_unsafe_op(&pool, CallTarget::Virtual(u16::MAX)).is_none());

        let unknown_m = pool
            .add_method_ref(jdk_unsafe, "allocateMemory", "(J)J")
            .expect("unknown method");
        assert!(classify_unsafe_op(&pool, CallTarget::Virtual(unknown_m)).is_none());

        let ref_cases: &[(&str, &str, usize)] = &[
            ("getReference", "(Ljava/lang/Object;J)Ljava/lang/Object;", 3),
            ("getObject", "(Ljava/lang/Object;J)Ljava/lang/Object;", 3),
            (
                "getReferenceOpaque",
                "(Ljava/lang/Object;J)Ljava/lang/Object;",
                3,
            ),
            (
                "getReferenceAcquire",
                "(Ljava/lang/Object;J)Ljava/lang/Object;",
                3,
            ),
            (
                "getReferenceVolatile",
                "(Ljava/lang/Object;J)Ljava/lang/Object;",
                3,
            ),
            (
                "getObjectVolatile",
                "(Ljava/lang/Object;J)Ljava/lang/Object;",
                3,
            ),
            (
                "putReference",
                "(Ljava/lang/Object;JLjava/lang/Object;)V",
                4,
            ),
            ("putObject", "(Ljava/lang/Object;JLjava/lang/Object;)V", 4),
            (
                "putReferenceOpaque",
                "(Ljava/lang/Object;JLjava/lang/Object;)V",
                4,
            ),
            (
                "putReferenceRelease",
                "(Ljava/lang/Object;JLjava/lang/Object;)V",
                4,
            ),
            (
                "putOrderedObject",
                "(Ljava/lang/Object;JLjava/lang/Object;)V",
                4,
            ),
            (
                "putReferenceVolatile",
                "(Ljava/lang/Object;JLjava/lang/Object;)V",
                4,
            ),
            (
                "putObjectVolatile",
                "(Ljava/lang/Object;JLjava/lang/Object;)V",
                4,
            ),
            (
                "compareAndSetReference",
                "(Ljava/lang/Object;JLjava/lang/Object;Ljava/lang/Object;)Z",
                5,
            ),
            (
                "compareAndSwapObject",
                "(Ljava/lang/Object;JLjava/lang/Object;Ljava/lang/Object;)Z",
                5,
            ),
            (
                "compareAndExchangeReference",
                "(Ljava/lang/Object;JLjava/lang/Object;Ljava/lang/Object;)Ljava/lang/Object;",
                5,
            ),
            (
                "getAndSetReference",
                "(Ljava/lang/Object;JLjava/lang/Object;)Ljava/lang/Object;",
                4,
            ),
        ];

        let prim_cases: &[(&str, &str, usize)] = &[
            ("getBoolean", "(Ljava/lang/Object;J)Z", 3),
            ("getBooleanOpaque", "(Ljava/lang/Object;J)Z", 3),
            ("getBooleanAcquire", "(Ljava/lang/Object;J)Z", 3),
            ("getBooleanVolatile", "(Ljava/lang/Object;J)Z", 3),
            ("getByte", "(Ljava/lang/Object;J)B", 3),
            ("getByteOpaque", "(Ljava/lang/Object;J)B", 3),
            ("getByteAcquire", "(Ljava/lang/Object;J)B", 3),
            ("getByteVolatile", "(Ljava/lang/Object;J)B", 3),
            ("getChar", "(Ljava/lang/Object;J)C", 3),
            ("getCharUnaligned", "(Ljava/lang/Object;J)C", 3),
            ("getCharUnaligned", "(Ljava/lang/Object;JZ)C", 4),
            ("getCharOpaque", "(Ljava/lang/Object;J)C", 3),
            ("getCharAcquire", "(Ljava/lang/Object;J)C", 3),
            ("getCharVolatile", "(Ljava/lang/Object;J)C", 3),
            ("getShort", "(Ljava/lang/Object;J)S", 3),
            ("getShortUnaligned", "(Ljava/lang/Object;J)S", 3),
            ("getShortUnaligned", "(Ljava/lang/Object;JZ)S", 4),
            ("getShortOpaque", "(Ljava/lang/Object;J)S", 3),
            ("getShortAcquire", "(Ljava/lang/Object;J)S", 3),
            ("getShortVolatile", "(Ljava/lang/Object;J)S", 3),
            ("getInt", "(Ljava/lang/Object;J)I", 3),
            ("getIntUnaligned", "(Ljava/lang/Object;J)I", 3),
            ("getIntUnaligned", "(Ljava/lang/Object;JZ)I", 4),
            ("getIntOpaque", "(Ljava/lang/Object;J)I", 3),
            ("getIntAcquire", "(Ljava/lang/Object;J)I", 3),
            ("getIntVolatile", "(Ljava/lang/Object;J)I", 3),
            ("getLong", "(Ljava/lang/Object;J)J", 3),
            ("getLongUnaligned", "(Ljava/lang/Object;J)J", 3),
            ("getLongUnaligned", "(Ljava/lang/Object;JZ)J", 4),
            ("getLongOpaque", "(Ljava/lang/Object;J)J", 3),
            ("getLongAcquire", "(Ljava/lang/Object;J)J", 3),
            ("getLongVolatile", "(Ljava/lang/Object;J)J", 3),
            ("getFloat", "(Ljava/lang/Object;J)F", 3),
            ("getFloatOpaque", "(Ljava/lang/Object;J)F", 3),
            ("getFloatAcquire", "(Ljava/lang/Object;J)F", 3),
            ("getFloatVolatile", "(Ljava/lang/Object;J)F", 3),
            ("getDouble", "(Ljava/lang/Object;J)D", 3),
            ("getDoubleOpaque", "(Ljava/lang/Object;J)D", 3),
            ("getDoubleAcquire", "(Ljava/lang/Object;J)D", 3),
            ("getDoubleVolatile", "(Ljava/lang/Object;J)D", 3),
            ("getByte", "(J)B", 2),
            ("getChar", "(J)C", 2),
            ("getShort", "(J)S", 2),
            ("getInt", "(J)I", 2),
            ("getLong", "(J)J", 2),
            ("getAddress", "(J)J", 2),
            ("getFloat", "(J)F", 2),
            ("getDouble", "(J)D", 2),
            ("putBoolean", "(Ljava/lang/Object;JZ)V", 4),
            ("putBooleanOpaque", "(Ljava/lang/Object;JZ)V", 4),
            ("putBooleanRelease", "(Ljava/lang/Object;JZ)V", 4),
            ("putBooleanVolatile", "(Ljava/lang/Object;JZ)V", 4),
            ("putByte", "(Ljava/lang/Object;JB)V", 4),
            ("putByteOpaque", "(Ljava/lang/Object;JB)V", 4),
            ("putByteRelease", "(Ljava/lang/Object;JB)V", 4),
            ("putByteVolatile", "(Ljava/lang/Object;JB)V", 4),
            ("putChar", "(Ljava/lang/Object;JC)V", 4),
            ("putCharUnaligned", "(Ljava/lang/Object;JC)V", 4),
            ("putCharUnaligned", "(Ljava/lang/Object;JCZ)V", 5),
            ("putCharOpaque", "(Ljava/lang/Object;JC)V", 4),
            ("putCharRelease", "(Ljava/lang/Object;JC)V", 4),
            ("putCharVolatile", "(Ljava/lang/Object;JC)V", 4),
            ("putShort", "(Ljava/lang/Object;JS)V", 4),
            ("putShortUnaligned", "(Ljava/lang/Object;JS)V", 4),
            ("putShortUnaligned", "(Ljava/lang/Object;JSZ)V", 5),
            ("putShortOpaque", "(Ljava/lang/Object;JS)V", 4),
            ("putShortRelease", "(Ljava/lang/Object;JS)V", 4),
            ("putShortVolatile", "(Ljava/lang/Object;JS)V", 4),
            ("putInt", "(Ljava/lang/Object;JI)V", 4),
            ("putIntUnaligned", "(Ljava/lang/Object;JI)V", 4),
            ("putIntUnaligned", "(Ljava/lang/Object;JIZ)V", 5),
            ("putIntOpaque", "(Ljava/lang/Object;JI)V", 4),
            ("putIntRelease", "(Ljava/lang/Object;JI)V", 4),
            ("putOrderedInt", "(Ljava/lang/Object;JI)V", 4),
            ("putIntVolatile", "(Ljava/lang/Object;JI)V", 4),
            ("putLong", "(Ljava/lang/Object;JJ)V", 4),
            ("putLongUnaligned", "(Ljava/lang/Object;JJ)V", 4),
            ("putLongUnaligned", "(Ljava/lang/Object;JJZ)V", 5),
            ("putLongOpaque", "(Ljava/lang/Object;JJ)V", 4),
            ("putLongRelease", "(Ljava/lang/Object;JJ)V", 4),
            ("putOrderedLong", "(Ljava/lang/Object;JJ)V", 4),
            ("putLongVolatile", "(Ljava/lang/Object;JJ)V", 4),
            ("putFloat", "(Ljava/lang/Object;JF)V", 4),
            ("putFloatOpaque", "(Ljava/lang/Object;JF)V", 4),
            ("putFloatRelease", "(Ljava/lang/Object;JF)V", 4),
            ("putFloatVolatile", "(Ljava/lang/Object;JF)V", 4),
            ("putDouble", "(Ljava/lang/Object;JD)V", 4),
            ("putDoubleOpaque", "(Ljava/lang/Object;JD)V", 4),
            ("putDoubleRelease", "(Ljava/lang/Object;JD)V", 4),
            ("putDoubleVolatile", "(Ljava/lang/Object;JD)V", 4),
            ("putByte", "(JB)V", 3),
            ("putChar", "(JC)V", 3),
            ("putShort", "(JS)V", 3),
            ("putInt", "(JI)V", 3),
            ("putLong", "(JJ)V", 3),
            ("putAddress", "(JJ)V", 3),
            ("putFloat", "(JF)V", 3),
            ("putDouble", "(JD)V", 3),
            ("compareAndSetInt", "(Ljava/lang/Object;JII)Z", 5),
            ("compareAndExchangeInt", "(Ljava/lang/Object;JII)I", 5),
            ("compareAndSetLong", "(Ljava/lang/Object;JJJ)Z", 5),
            ("compareAndExchangeLong", "(Ljava/lang/Object;JJJ)J", 5),
            ("getAndAddInt", "(Ljava/lang/Object;JI)I", 4),
            ("getAndAddLong", "(Ljava/lang/Object;JJ)J", 4),
            ("getAndSetInt", "(Ljava/lang/Object;JI)I", 4),
            ("getAndSetLong", "(Ljava/lang/Object;JJ)J", 4),
        ];

        for &(name, desc, expected_args) in ref_cases.iter().chain(prim_cases.iter()) {
            let idx = pool
                .add_method_ref(jdk_unsafe, name, desc)
                .expect("method ref");
            let op = classify_unsafe_op(&pool, CallTarget::Virtual(idx))
                .unwrap_or_else(|| panic!("expected Some for {name}{desc}"));
            assert_eq!(op.expected_raw_args(), expected_args, "{name}{desc}");
            assert!(is_unsafe_inline_op(&pool, CallTarget::Virtual(idx)));
        }

        // Verify `sun/misc/Unsafe` is also recognized.
        let sun_idx = pool
            .add_method_ref(sun_unsafe, "getInt", "(Ljava/lang/Object;J)I")
            .expect("sun method ref");
        assert!(is_unsafe_inline_op(&pool, CallTarget::Virtual(sun_idx)));

        // Verify `Unsafe.copyMemory` overloads.
        let cp_obj = pool
            .add_method_ref(
                jdk_unsafe,
                "copyMemory",
                "(Ljava/lang/Object;JLjava/lang/Object;JJ)V",
            )
            .expect("copyMemory obj");
        assert_eq!(
            classify_unsafe_op(&pool, CallTarget::Virtual(cp_obj))
                .expect("copyMemory obj")
                .expected_raw_args(),
            6
        );
        let cp_raw = pool
            .add_method_ref(jdk_unsafe, "copyMemory", "(JJJ)V")
            .expect("copyMemory raw");
        assert_eq!(
            classify_unsafe_op(&pool, CallTarget::Virtual(cp_raw))
                .expect("copyMemory raw")
                .expected_raw_args(),
            4
        );

        // Verify `ScopedMemoryAccess` public + `*Internal` overloads (JDK 21/25 & JDK 17).
        let sma = pool
            .add_class("jdk/internal/misc/ScopedMemoryAccess")
            .expect("sma");
        let sma_cases: &[(&str, &str, usize, u8)] = &[
            (
                "getByte",
                "(Ljdk/internal/foreign/MemorySessionImpl;Ljava/lang/Object;J)B",
                4,
                1,
            ),
            (
                "getByteInternal",
                "(Ljdk/internal/foreign/MemorySessionImpl;Ljava/lang/Object;J)B",
                4,
                1,
            ),
            (
                "getShortUnaligned",
                "(Ljdk/internal/foreign/MemorySessionImpl;Ljava/lang/Object;JZ)S",
                5,
                1,
            ),
            (
                "getShortUnalignedInternal",
                "(Ljdk/internal/foreign/MemorySessionImpl;Ljava/lang/Object;JZ)S",
                5,
                1,
            ),
            (
                "putLongUnaligned",
                "(Ljdk/internal/foreign/MemorySessionImpl;Ljava/lang/Object;JJZ)V",
                6,
                1,
            ),
            (
                "getInt",
                "(Ljdk/internal/misc/ScopedMemoryAccess$Scope;Ljava/lang/Object;J)I",
                4,
                1,
            ),
            (
                "copyMemory",
                "(Ljdk/internal/foreign/MemorySessionImpl;Ljdk/internal/foreign/MemorySessionImpl;Ljava/lang/Object;JLjava/lang/Object;JJ)V",
                8,
                2,
            ),
            (
                "copyMemoryInternal",
                "(Ljdk/internal/foreign/MemorySessionImpl;Ljdk/internal/foreign/MemorySessionImpl;Ljava/lang/Object;JLjava/lang/Object;JJ)V",
                8,
                2,
            ),
        ];
        for &(name, desc, expected_args, expected_sessions) in sma_cases {
            let idx = pool.add_method_ref(sma, name, desc).expect("sma ref");
            let classified = classify_unsafe_op(&pool, CallTarget::Virtual(idx))
                .unwrap_or_else(|| panic!("expected Some for ScopedMemoryAccess.{name}{desc}"));
            assert_eq!(classified.expected_raw_args(), expected_args);
            assert_eq!(classified.session_args, expected_sessions);
            assert!(is_unsafe_inline_op(&pool, CallTarget::Special(idx)));
        }
    }
}
