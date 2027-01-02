//! Production flat-heap fast-path JIT runtime bridge, inline-cache resolvers, and
//! zero-STW safepoint/allocation helpers for [`ristretto_jit::fast::FastFunction`].

#![expect(
    unsafe_code,
    reason = "audited flat-heap fast JIT FFI runtime helpers and direct invocation"
)]
#![expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::cast_ptr_alignment,
    reason = "FFI ABI between Cranelift native code and Rust runtime helpers uses aligned type-erased pointers and JVM integer widths"
)]

mod alloc;
mod async_bridge;
mod deopt;
mod exceptions;
mod fields;
mod indy;
mod intrinsics;
mod invoke;
#[cfg(not(target_family = "wasm"))]
pub(crate) mod jni_bridge;
pub(crate) mod mh_compile;
mod monitor;
#[cfg(target_family = "wasm")]
pub(crate) mod wasm_rt;

#[cfg(not(target_family = "wasm"))]
pub(crate) use exceptions::expand_lazy_shadow_segment;
pub(crate) use intrinsics::{SyncIntrinsicDesc, SyncTrampolineIntrinsic};
#[cfg(target_family = "wasm")]
pub use wasm_rt::set_coop_turn_deadline;

use crate::Error::InternalError;
use crate::{Result, Thread, VM};
#[cfg(target_family = "wasm")]
use async_bridge::{
    PendingCoopFuture, WasmCoopResumePlan, prepare_wasm_coop_resume, resume_wasm_coop_yield,
    tlab_sync_out,
};
use async_bridge::{
    initial_fast_call_depth, run_async_gc_safe, run_async_gc_safe_coop,
    run_async_gc_safe_coop_prologue, run_async_gc_safe_coop_then, run_async_gc_safe_deopt_coop,
    tlab_sync_in, with_fast_jit_leaf_stack, with_fast_jit_reentry_stack, with_fast_jit_stack,
};
#[cfg(not(target_family = "wasm"))]
use ristretto_classfile::JavaStr;
use ristretto_classfile::{BaseType, FieldType};
use ristretto_classloader::{Class, FlatFieldKind, GcObject, Value};
use ristretto_gc::{
    ExecutionContext, GarbageCollector, HeapRef, ObjectHeader, ShadowFrame, TYPE_ID_BOOLEAN_ARRAY,
    TYPE_ID_BYTE_ARRAY, TYPE_ID_CHAR_ARRAY, TYPE_ID_DOUBLE_ARRAY, TYPE_ID_FLOAT_ARRAY,
    TYPE_ID_INT_ARRAY, TYPE_ID_LONG_ARRAY, TYPE_ID_SHORT_ARRAY,
};
use ristretto_jit::fast::{
    FastFieldKind, FastFunction, FastJitContext, FastShadowFrame, FastValueKind, FlatHeapAbi,
    symbols,
};
#[cfg(not(target_family = "wasm"))]
use ristretto_types::VM as _;
use std::mem::offset_of;
use std::sync::Arc;
#[cfg(not(target_family = "wasm"))]
use std::sync::atomic::Ordering;

// Compile-time ABI contract checks between `ristretto_gc::ShadowFrame` and `FastShadowFrame`.
// `FastShadowFrame` shares the exact leading 3-field prefix of `ShadowFrame` (`prev`, `count`,
// `slots`) followed by call-frame metadata (`class_ptr`, `method_ptr`, `ic_table_ptr`, `current_bci`,
// `inline_frame_id`).
const _: () = assert!(size_of::<FastShadowFrame>() >= size_of::<ShadowFrame>());
const _: () = assert!(FastShadowFrame::PREV_OFFSET as usize == offset_of!(ShadowFrame, prev));
const _: () = assert!(FastShadowFrame::COUNT_OFFSET as usize == offset_of!(ShadowFrame, count));
const _: () = assert!(FastShadowFrame::SLOTS_OFFSET as usize == offset_of!(ShadowFrame, slots));
const _: () = assert!(size_of::<usize>() == size_of::<HeapRef>());
const _: () = assert!(ristretto_jit::fast::header_bits::OLD_BIT == ristretto_gc::header::OLD_BIT);
const _: () = assert!(ristretto_jit::fast::header_bits::LOS_BIT == ristretto_gc::header::LOS_BIT);
const _: () =
    assert!(ristretto_jit::fast::header_bits::LOCK_SHIFT == ristretto_gc::header::LOCK_SHIFT);
const _: () =
    assert!(ristretto_jit::fast::header_bits::LOCK_MASK == ristretto_gc::header::LOCK_MASK);
const _: () =
    assert!(ristretto_jit::fast::header_bits::THIN_LOCK_BIT == ristretto_gc::header::THIN_LOCK_BIT);
const _: () = assert!(
    ristretto_jit::fast::header_bits::INFLATED_LOCK_BIT == ristretto_gc::header::INFLATED_LOCK_BIT
);
const _: () = assert!(
    ristretto_jit::fast::header_bits::THIN_CONTENDED_BITS
        == ristretto_gc::header::THIN_CONTENDED_BITS
);
const _: () = assert!(ristretto_jit::fast::header_bits::HASH_BIT == ristretto_gc::header::HASH_BIT);
const _: () =
    assert!(ristretto_jit::fast::header_bits::ID_HASH_SHIFT == ristretto_gc::header::ID_HASH_SHIFT);
const _: () =
    assert!(ristretto_jit::fast::header_bits::ID_HASH_MASK == ristretto_gc::header::ID_HASH_MASK);
const _: () = assert!(
    ristretto_jit::fast::header_bits::BIAS_OWNER_SHIFT == ristretto_gc::header::BIAS_OWNER_SHIFT
);
const _: () = assert!(
    ristretto_jit::fast::header_bits::BIAS_OWNER_MASK == ristretto_gc::header::BIAS_OWNER_MASK
);
const _: () = assert!(
    ristretto_jit::fast::header_bits::BIAS_CHECK_MASK == ristretto_gc::header::BIAS_CHECK_MASK
);

/// Visits `java.lang.Class` mirror headers (and custom `ClassLoader` object headers) for all
/// unloadable classes currently executing in native Fast-JIT or inlined frames starting at
/// `shadow_frame_top`, ensuring active static methods keep their defining class and loader alive
/// during GC marking (JLS §12.7).
pub(crate) fn visit_fast_shadow_frame_class_mirrors(
    shadow_frame_top: *const ShadowFrame,
    visitor: &mut dyn FnMut(*mut ObjectHeader),
) {
    let mut cur = shadow_frame_top.cast::<u8>();
    let cap = (ristretto_jit::fast::MAX_FAST_CALL_DEPTH as usize) + 256;
    let mut visited = 0usize;
    while !cur.is_null() && visited < cap {
        visited += 1;
        // SAFETY: `cur` is a live stack-allocated `FastShadowFrame` on a stopped/handshaking
        // mutator thread.
        let sf = unsafe { &*cur.cast::<FastShadowFrame>() };
        if sf.class_ptr != 0 {
            // SAFETY: `sf.class_ptr` points to a `CompiledClassOwner` retained by `FastIcTable`.
            let owner = unsafe { &*(sf.class_ptr as *const CompiledClassOwner) };
            visit_unloadable_frame_class(&owner.class, visitor);
        }
        if sf.ic_table_ptr != 0 {
            // SAFETY: `sf.ic_table_ptr` points to the active function's pinned `FastIcTable`.
            let ic_table =
                unsafe { &*(sf.ic_table_ptr as *const ristretto_jit::fast::FastIcTable) };
            // Visit all unloadable classes referenced by this compiled function's code (such as
            // inlined JEP 371 weak hidden classes or baked `type_id`/constant dependencies) even
            // when the thread is currently stopped in the outer frame (`inline_frame_id == 0`).
            for &cls_ptr in ic_table.pinned_frame_class_ptrs() {
                if cls_ptr != 0 {
                    // SAFETY: `cls_ptr` is an `Arc<Class>` pointer retained in `ic_table.owners`.
                    let cls = unsafe { &*(cls_ptr as *const Class) };
                    visit_unloadable_frame_class(cls, visitor);
                }
            }
            if sf.inline_frame_id != 0 {
                let mut id = sf.inline_frame_id;
                let mut depth = 0usize;
                while id != 0 && depth < 16 {
                    let Some(entry) = ic_table.inline_frames.get((id - 1) as usize) else {
                        break;
                    };
                    if entry.class_ptr != 0 {
                        // SAFETY: `entry.class_ptr` is retained in `ic_table.owners`.
                        let owner = unsafe { &*(entry.class_ptr as *const CompiledClassOwner) };
                        visit_unloadable_frame_class(&owner.class, visitor);
                    }
                    id = entry.parent;
                    depth += 1;
                }
            }
        }
        cur = sf.prev;
    }
}

#[inline]
fn visit_unloadable_frame_class(class: &Class, visitor: &mut dyn FnMut(*mut ObjectHeader)) {
    if !class.is_unloadable() {
        return;
    }
    let mirror = class.mirror_header_raw();
    if !mirror.is_null() {
        visitor(mirror);
    }
    if !class.is_weak_hidden()
        && let Ok(Some(loader)) = class.class_loader()
    {
        let lhdr = loader.object_header_raw();
        if !lhdr.is_null() {
            visitor(lhdr);
        }
    }
}

/// Returns the flat Immix heap geometry constants for [`ristretto_jit::fast::FastCompiler`].
const _: () = assert!(
    ristretto_jit::fast::header_bits::EXTERNAL_LOS_BIT == ristretto_gc::header::EXTERNAL_LOS_BIT
);
const _: () = assert!(
    ristretto_jit::fast::abi::FAST_CLASS_MIRROR_SLOTS == ristretto_gc::FAST_CLASS_MIRROR_SLOTS
);
const _: () = assert!(
    ristretto_jit::fast::abi::FAST_PRIMARY_DISPLAY_DEPTH
        == ristretto_gc::FAST_PRIMARY_DISPLAY_DEPTH
);
const _: () = assert!(size_of::<ristretto_gc::FastInstanceMeta>() == 16);
const _: () = assert!(
    ristretto_jit::fast::MANAGED_OCCUPANCY_SHIFT
        == ristretto_types::native_memory::MANAGED_OCCUPANCY_SHIFT
);
const _: () = assert!(
    ristretto_jit::fast::MANAGED_OCCUPANCY_BUCKET_BYTES
        == ristretto_types::native_memory::MANAGED_OCCUPANCY_BUCKET_BYTES
);
const _: () = assert!(
    ristretto_jit::fast::MANAGED_OCCUPANCY_BITS
        == ristretto_types::native_memory::MANAGED_OCCUPANCY_BITS
);
const _: () = assert!(
    ristretto_jit::fast::FAST_NATIVE_REGION_SLOTS
        == ristretto_types::native_memory::FAST_NATIVE_REGION_SLOTS
);
const _: () = assert!(
    ristretto_jit::fast::FAST_NATIVE_REGION_WRITABLE_BIT
        == ristretto_types::native_memory::FAST_NATIVE_REGION_WRITABLE_BIT
);
const _: () = assert!(
    ristretto_jit::fast::FAST_NATIVE_REGION_LEN_MASK
        == ristretto_types::native_memory::FAST_NATIVE_REGION_LEN_MASK
);

#[must_use]
pub(crate) const fn flat_heap_abi(
    arena_always_contiguous: bool,
    uses_inline_cards: bool,
) -> FlatHeapAbi {
    FlatHeapAbi {
        header_size: ristretto_gc::HEADER_SIZE as u32,
        mark_word_offset: ristretto_gc::header::MARK_WORD_OFFSET as u32,
        type_id_offset: ristretto_gc::header::TYPE_ID_OFFSET as u32,
        aux_offset: ristretto_gc::header::AUX_OFFSET as u32,
        block_mask: ristretto_gc::arena::BLOCK_MASK as u64,
        obj_start_bitmap_offset: ristretto_gc::arena::OBJ_START_BITMAP_OFFSET as u32,
        mark_bitmap_offset: ristretto_gc::arena::MARK_BITMAP_OFFSET as u32,
        inline_cards_offset: if uses_inline_cards {
            ristretto_gc::arena::INLINE_CARDS_OFFSET as u32
        } else {
            0
        },
        max_immix_object_size: ristretto_gc::arena::MAX_IMMIX_OBJECT_SIZE as u32,
        card_shift: ristretto_gc::arena::CARD_SHIFT as u32,
        card_dirty: ristretto_gc::arena::CARD_DIRTY,
        arena_always_contiguous,
        type_id_boolean_array: TYPE_ID_BOOLEAN_ARRAY,
        type_id_byte_array: TYPE_ID_BYTE_ARRAY,
        type_id_char_array: TYPE_ID_CHAR_ARRAY,
        type_id_short_array: TYPE_ID_SHORT_ARRAY,
        type_id_int_array: TYPE_ID_INT_ARRAY,
        type_id_long_array: TYPE_ID_LONG_ARRAY,
        type_id_float_array: TYPE_ID_FLOAT_ARRAY,
        type_id_double_array: TYPE_ID_DOUBLE_ARRAY,
    }
}

/// Returns the symbol table of cold `extern "C"` runtime helpers for `FastCompiler`.
#[expect(
    clippy::too_many_lines,
    reason = "central FFI symbol registration table for FastCompiler runtime helpers"
)]
#[must_use]
pub(crate) fn fast_helper_symbols() -> Vec<(&'static str, *const u8)> {
    vec![
        (
            symbols::SAFEPOINT_POLL,
            jit_fast_safepoint_poll as *const u8,
        ),
        (symbols::SATB_BARRIER, jit_fast_satb_barrier as *const u8),
        (
            symbols::CARD_MARK_SLOW,
            jit_fast_card_mark_slow as *const u8,
        ),
        (
            symbols::ALLOC_OBJECT_SLOW,
            alloc::jit_fast_alloc_object_slow as *const u8,
        ),
        (
            symbols::NEWARRAY_SLOW,
            alloc::jit_fast_newarray_slow as *const u8,
        ),
        (
            symbols::ANEWARRAY_SLOW,
            alloc::jit_fast_anewarray_slow as *const u8,
        ),
        (
            symbols::MULTIANEWARRAY_SLOW,
            alloc::jit_fast_multianewarray_slow as *const u8,
        ),
        (
            symbols::GETFIELD_SLOW,
            fields::jit_fast_getfield_slow as *const u8,
        ),
        (
            symbols::PUTFIELD_SLOW,
            fields::jit_fast_putfield_slow as *const u8,
        ),
        (
            symbols::GETSTATIC_SLOW,
            fields::jit_fast_getstatic_slow as *const u8,
        ),
        (
            symbols::PUTSTATIC_SLOW,
            fields::jit_fast_putstatic_slow as *const u8,
        ),
        (
            symbols::AASTORE_SLOW,
            fields::jit_fast_aastore_slow as *const u8,
        ),
        (
            symbols::CHECKCAST_SLOW,
            fields::jit_fast_checkcast_slow as *const u8,
        ),
        (
            symbols::INSTANCEOF_SLOW,
            fields::jit_fast_instanceof_slow as *const u8,
        ),
        (symbols::LDC_SLOW, fields::jit_fast_ldc_slow as *const u8),
        (
            symbols::INVOKE_SLOW,
            invoke::jit_fast_invoke_slow as *const u8,
        ),
        (
            symbols::INVOKEDYNAMIC_SLOW,
            indy::jit_fast_invokedynamic_slow as *const u8,
        ),
        (
            symbols::MONITORENTER,
            monitor::jit_fast_monitorenter as *const u8,
        ),
        (
            symbols::MONITORENTER_STATIC,
            monitor::jit_fast_monitorenter_static as *const u8,
        ),
        (
            symbols::MONITOREXIT,
            monitor::jit_fast_monitorexit as *const u8,
        ),
        (
            symbols::THROW_NPE,
            exceptions::jit_fast_throw_npe as *const u8,
        ),
        (
            symbols::THROW_AIOOBE,
            exceptions::jit_fast_throw_aioobe as *const u8,
        ),
        (
            symbols::THROW_ARITH,
            exceptions::jit_fast_throw_arith as *const u8,
        ),
        (
            symbols::THROW_STACK_OVERFLOW,
            exceptions::jit_fast_throw_stack_overflow as *const u8,
        ),
        (symbols::ATHROW, exceptions::jit_fast_athrow as *const u8),
        (
            symbols::EXCEPTION_MATCHES,
            exceptions::jit_fast_exception_matches as *const u8,
        ),
        (
            symbols::TAKE_EXCEPTION,
            exceptions::jit_fast_take_exception as *const u8,
        ),
        (
            symbols::CALL_SYNC_INTRINSIC,
            intrinsics::jit_fast_call_sync_intrinsic as *const u8,
        ),
        (symbols::DEOPT_TRAP, deopt::jit_fast_deopt_trap as *const u8),
    ]
}

/// Returns `true` when `a` and `b` share the exact same defining `ClassLoader` (or both are
/// bootstrap-loaded).
#[inline]
pub(crate) fn same_class_loader(a: &Class, b: &Class) -> bool {
    match (a.class_loader(), b.class_loader()) {
        (Ok(Some(la)), Ok(Some(lb))) => Arc::ptr_eq(&la, &lb),
        (Ok(None), Ok(None)) => true,
        _ => false,
    }
}

#[inline]
pub(super) fn is_bootstrap_loader(class: &Class) -> bool {
    match class.class_loader() {
        Ok(None) => true,
        Ok(Some(loader)) => {
            loader.loader_type() == Some(ristretto_classloader::ClassLoaderType::Bootstrap)
        }
        Err(_) => false,
    }
}

/// Returns `true` when `target` is permanent (`!is_unloadable()`), the exact same class as
/// `caller`, or a non-weak-hidden class in the exact same unloadable defining `ClassLoader` as an
/// unloadable `caller`.
///
/// This guarantees that:
/// - permanent callers (`!caller.is_unloadable()`) never strongly root custom-loader classes or
///   JEP 371 weak hidden classes in their permanent IC tables, and
/// - unloadable callers never pin an unrelated loader or keep a JEP 371 weak hidden class alive
///   for the lifetime of its defining loader.
#[inline]
pub(super) fn target_safe_for_caller_ic(caller: &Class, target: &Class) -> bool {
    !target.is_unloadable()
        || std::ptr::eq(caller, target)
        || (caller.is_unloadable() && !target.is_weak_hidden() && same_class_loader(caller, target))
}

/// Converts a JVM [`FieldType`] into its corresponding fast-JIT ABI [`FastValueKind`].
#[inline]
#[must_use]
pub(crate) fn field_type_to_fast_kind(ft: &FieldType) -> FastValueKind {
    match ft {
        FieldType::Base(
            BaseType::Boolean | BaseType::Byte | BaseType::Char | BaseType::Short | BaseType::Int,
        ) => FastValueKind::Int,
        FieldType::Base(BaseType::Long) => FastValueKind::Long,
        FieldType::Base(BaseType::Float) => FastValueKind::Float,
        FieldType::Base(BaseType::Double) => FastValueKind::Double,
        FieldType::Object(_) | FieldType::Array(_) => FastValueKind::Object,
    }
}

#[cfg(target_family = "wasm")]
#[inline]
async fn refresh_vector_type_ids(_vm: &VM, _gc: &GarbageCollector) {}

/// Lazily populates `FastVectorTypeIds` from already-loaded `jdk.incubator.vector` and
/// `jdk.internal.vm.vector.VectorSupport` classes without triggering premature class loads.
#[cfg(not(target_family = "wasm"))]
#[expect(
    clippy::too_many_lines,
    reason = "populates all 18 128-bit Vector/Mask/Species type IDs and payload/species offsets in one pass"
)]
async fn refresh_vector_type_ids(vm: &VM, gc: &GarbageCollector) {
    let target_gen = vm.vector_type_ids_gen();
    if vm.vector_type_ids_synced_gen() >= target_gen {
        return;
    }
    let tids = vm.vector_type_ids();
    // Fast skip when `VectorSupport` has not been loaded yet (most non-vector programs).
    let loader = vm.root_class_loader();
    let Some(vs_class) = loader
        .find_loaded(JavaStr::cow_from_str("jdk/internal/vm/vector/VectorSupport").as_ref())
        .await
    else {
        vm.mark_vector_type_ids_synced(target_gen);
        return;
    };

    if tids.assertions_disabled.load(Ordering::Relaxed) == 0
        && let Ok(val) = vs_class.static_value("$assertionsDisabled")
        && let Ok(disabled) = val.as_bool()
        && disabled
    {
        tids.assertions_disabled.store(1, Ordering::Release);
    }

    if tids.payload_offset.load(Ordering::Relaxed) == 0
        && let Some(payload_cls) = loader
            .find_loaded(
                JavaStr::cow_from_str("jdk/internal/vm/vector/VectorSupport$VectorPayload")
                    .as_ref(),
            )
            .await
        && let Ok(slot) = payload_cls.object_field_offset("payload")
        && let Ok((byte_off, _)) = payload_cls.field_byte_offset(slot)
    {
        tids.payload_offset.store(byte_off, Ordering::Release);
    }

    // Single-pass scan over `ClassRegistry` mirrors only if any entry is still 0.
    let any_missing = tids.species_bit_size_offset.load(Ordering::Relaxed) == 0
        || tids.byte128.load(Ordering::Relaxed) == 0
        || tids.short128.load(Ordering::Relaxed) == 0
        || tids.int128.load(Ordering::Relaxed) == 0
        || tids.long128.load(Ordering::Relaxed) == 0
        || tids.float128.load(Ordering::Relaxed) == 0
        || tids.double128.load(Ordering::Relaxed) == 0
        || tids.byte128_mask.load(Ordering::Relaxed) == 0
        || tids.short128_mask.load(Ordering::Relaxed) == 0
        || tids.int128_mask.load(Ordering::Relaxed) == 0
        || tids.long128_mask.load(Ordering::Relaxed) == 0
        || tids.float128_mask.load(Ordering::Relaxed) == 0
        || tids.double128_mask.load(Ordering::Relaxed) == 0
        || tids.byte_species.load(Ordering::Relaxed) == 0
        || tids.short_species.load(Ordering::Relaxed) == 0
        || tids.int_species.load(Ordering::Relaxed) == 0
        || tids.long_species.load(Ordering::Relaxed) == 0
        || tids.float_species.load(Ordering::Relaxed) == 0
        || tids.double_species.load(Ordering::Relaxed) == 0;
    if !any_missing {
        return;
    }

    let mut mirrors: Option<Vec<Arc<Class>>> = None;
    let find_in_mirrors =
        |mirrors: &mut Option<Vec<Arc<Class>>>, name: &str| -> Option<Arc<Class>> {
            let list = mirrors.get_or_insert_with(|| {
                ristretto_types::ClassRegistry::for_vm(vm).map_or_default(|r| r.all_mirrors())
            });
            list.iter().find(|c| c.name() == name).cloned()
        };

    if tids.species_bit_size_offset.load(Ordering::Relaxed) == 0 {
        let species_cls = match loader
            .find_loaded(JavaStr::cow_from_str("jdk/incubator/vector/AbstractSpecies").as_ref())
            .await
        {
            Some(c) => Some(c),
            None => find_in_mirrors(&mut mirrors, "jdk/incubator/vector/AbstractSpecies"),
        };
        if let Some(species_cls) = species_cls
            && let Ok(slot) = species_cls.object_field_offset("vectorBitSize")
            && let Ok((byte_off, _)) = species_cls.field_byte_offset(slot)
        {
            tids.species_bit_size_offset
                .store(byte_off, Ordering::Release);
        }
    }

    let entries: [(&str, &std::sync::atomic::AtomicU32); 18] = [
        ("jdk/incubator/vector/Byte128Vector", &tids.byte128),
        ("jdk/incubator/vector/Short128Vector", &tids.short128),
        ("jdk/incubator/vector/Int128Vector", &tids.int128),
        ("jdk/incubator/vector/Long128Vector", &tids.long128),
        ("jdk/incubator/vector/Float128Vector", &tids.float128),
        ("jdk/incubator/vector/Double128Vector", &tids.double128),
        (
            "jdk/incubator/vector/Byte128Vector$Byte128Mask",
            &tids.byte128_mask,
        ),
        (
            "jdk/incubator/vector/Short128Vector$Short128Mask",
            &tids.short128_mask,
        ),
        (
            "jdk/incubator/vector/Int128Vector$Int128Mask",
            &tids.int128_mask,
        ),
        (
            "jdk/incubator/vector/Long128Vector$Long128Mask",
            &tids.long128_mask,
        ),
        (
            "jdk/incubator/vector/Float128Vector$Float128Mask",
            &tids.float128_mask,
        ),
        (
            "jdk/incubator/vector/Double128Vector$Double128Mask",
            &tids.double128_mask,
        ),
        (
            "jdk/incubator/vector/ByteVector$ByteSpecies",
            &tids.byte_species,
        ),
        (
            "jdk/incubator/vector/ShortVector$ShortSpecies",
            &tids.short_species,
        ),
        (
            "jdk/incubator/vector/IntVector$IntSpecies",
            &tids.int_species,
        ),
        (
            "jdk/incubator/vector/LongVector$LongSpecies",
            &tids.long_species,
        ),
        (
            "jdk/incubator/vector/FloatVector$FloatSpecies",
            &tids.float_species,
        ),
        (
            "jdk/incubator/vector/DoubleVector$DoubleSpecies",
            &tids.double_species,
        ),
    ];
    for (name, slot) in entries {
        if slot.load(Ordering::Relaxed) == 0 {
            let cls = match loader
                .find_loaded(JavaStr::cow_from_str(name).as_ref())
                .await
            {
                Some(c) => Some(c),
                None => find_in_mirrors(&mut mirrors, name),
            };
            if let Some(cls) = cls
                && cls.is_linked()
                && let Ok(tid) = cls.gc_type_id(gc)
            {
                slot.store(tid, Ordering::Release);
            }
        }
    }
    vm.mark_vector_type_ids_synced(target_gen);
}

/// Host VM context living on the Rust stack across a top-level [`execute_fast`] call.
struct FastVmContext<'a> {
    gc: &'a Arc<GarbageCollector>,
    gc_ctx: &'a ExecutionContext,
    vm: &'a Arc<VM>,
    thread: &'a Arc<Thread>,
    entry_shadow_frame_top: *const u8,
    pending_exception_root: Option<GcObject>,
    pending_host_error: Option<crate::Error>,
    #[cfg(not(target_family = "wasm"))]
    fast_jni_pin: Option<crate::jni::state::FastJniPin>,
    #[cfg(target_family = "wasm")]
    coop_frames: Vec<crate::thread::DeoptFrameInput>,
    #[cfg(target_family = "wasm")]
    pending_coop_future: Option<PendingCoopFuture>,
}

/// Outcome of an OSR execution invoked from `Thread::run_interpreter`.
pub(crate) enum FastOsrOutcome {
    /// The OSR-compiled method returned normally or threw an exception.
    Completed(Result<Option<Value>>),
    /// Single-threaded `wasm32` cooperative yield: resume reconstructed frames inline inside the
    /// enclosing `run_interpreter` loop so repeated OSR yields maintain O(1) async stack depth.
    #[cfg(target_family = "wasm")]
    CoopResume {
        frames: Vec<crate::thread::DeoptFrameInput>,
        initial_error: Option<crate::Error>,
    },
}

/// Executes a flat-heap compiled [`FastFunction`] directly on the attached mutator thread.
#[expect(
    clippy::too_many_lines,
    reason = "single top-level entry marshalling ABI registers, TLAB sync, and exception unwind"
)]
pub(crate) async fn execute_fast(
    function: &Arc<FastFunction>,
    parameters: &[Value],
    gc: &Arc<GarbageCollector>,
    vm: &Arc<VM>,
    thread: &Arc<Thread>,
) -> Result<Option<Value>> {
    let Some(gc_ctx) = thread.gc_context() else {
        return Err(InternalError(
            "fast JIT execution requires an attached ExecutionContext".to_owned(),
        ));
    };

    let arg_kinds = function.arg_kinds();
    if parameters.len() != arg_kinds.len() {
        return Err(InternalError(format!(
            "fast JIT argument count mismatch: expected {}, got {}",
            arg_kinds.len(),
            parameters.len()
        )));
    }
    let mut stack_args = [0u64; 16];
    let mut heap_args: Vec<u64> = Vec::new();
    let raw_args: &[u64] = if arg_kinds.len() <= stack_args.len() {
        for (slot, (val, &kind)) in stack_args.iter_mut().zip(parameters.iter().zip(arg_kinds)) {
            *slot = encode_value(val, kind)?;
        }
        stack_args.get(..arg_kinds.len()).unwrap_or(&[])
    } else {
        heap_args.reserve_exact(parameters.len());
        for (val, &kind) in parameters.iter().zip(arg_kinds) {
            heap_args.push(encode_value(val, kind)?);
        }
        &heap_args
    };

    // Resolve `Object[]` type_id once per VM so `aastore` into `Object[]` is a 1-instruction check.
    let object_array_type_id = match vm.cached_object_array_type_id() {
        0 => {
            if let Ok(obj_arr_class) = thread.class("[Ljava/lang/Object;").await
                && let Ok(tid) = obj_arr_class.gc_type_id(gc)
            {
                vm.set_cached_object_array_type_id(tid);
                tid
            } else {
                0
            }
        }
        tid => tid,
    };

    refresh_vector_type_ids(vm, gc).await;
    let vector_tids = std::ptr::from_ref(vm.vector_type_ids());

    let (arena_base, arena_end) = gc.arena_address_range();
    let arena_len = arena_end.saturating_sub(arena_base);
    let card_table_bias = gc.arena_card_table_bias();
    let satb_active = gc.satb_active_flag_ptr().cast::<u8>();
    let safepoint_flag = gc_ctx.safepoint_flag_ptr().cast::<u8>();

    let (cursor, limit, alloc_mark_word) = gc_ctx.jit_tlab_sync_in();
    let prev_shadow_frame_top = gc_ctx.shadow_frame_top();
    let mut vm_ctx = FastVmContext {
        gc,
        gc_ctx,
        vm,
        thread,
        entry_shadow_frame_top: prev_shadow_frame_top.cast(),
        pending_exception_root: None,
        pending_host_error: None,
        #[cfg(not(target_family = "wasm"))]
        fast_jni_pin: None,
        #[cfg(target_family = "wasm")]
        coop_frames: Vec::new(),
        #[cfg(target_family = "wasm")]
        pending_coop_future: None,
    };
    #[cfg(target_family = "wasm")]
    wasm_rt::begin_thread_slice(thread.id());
    #[cfg(target_family = "wasm")]
    let mut wasm_stack = wasm_rt::WasmJitStackGuard::acquire();
    #[cfg(target_family = "wasm")]
    let initial_jit_stack_ptr = wasm_stack.as_mut_ptr();
    #[cfg(not(target_family = "wasm"))]
    let initial_jit_stack_ptr = std::ptr::null_mut();
    #[cfg(target_family = "wasm")]
    let initial_coop_budget = wasm_rt::coop_budget_refill();
    #[cfg(not(target_family = "wasm"))]
    let initial_coop_budget = 0;
    #[cfg(not(target_family = "wasm"))]
    let bias_mark_pattern = {
        let tid = thread.id();
        if tid > 0 && tid <= ristretto_gc::header::BIAS_OWNER_MAX {
            (tid << ristretto_gc::header::BIAS_OWNER_SHIFT) | ristretto_gc::header::THIN_LOCK_BIT
        } else {
            0
        }
    };
    #[cfg(target_family = "wasm")]
    let bias_mark_pattern = 0u64;

    let mut jit_ctx = FastJitContext {
        tlab_cursor: cursor,
        tlab_limit: limit,
        tlab_span_start: cursor,
        alloc_mark_word,
        local_alloc_objects: 0,
        safepoint_flag,
        satb_active,
        card_table_bias,
        arena_base,
        arena_len,
        shadow_frame_top: prev_shadow_frame_top.cast(),
        pending_exception: 0,
        vm_ctx: (&raw mut vm_ctx).cast::<u8>(),
        object_array_type_id,
        call_depth: initial_fast_call_depth(thread),
        vector_tids,
        thin_lock_obj: 0,
        thin_lock_depth: 0,
        thin_lock_prev_len: 0,
        thin_lock_prev_objs: [0; FastJitContext::THIN_LOCK_PREV_SLOTS],
        thin_lock_prev_depths: [0; FastJitContext::THIN_LOCK_PREV_SLOTS],
        thin_lock_pad: 0,
        jit_stack_ptr: initial_jit_stack_ptr,
        coop_budget: initial_coop_budget,
        coop_yield_pending: 0,
        bias_mark_pattern,
        class_mirrors: gc.types().fast_class_mirrors_ptr(),
        #[cfg(not(target_family = "wasm"))]
        native_mem_occupancy: if vm.native_memory().allows_foreign_host_access() {
            vm.native_memory().managed_occupancy_ptr()
        } else {
            std::ptr::null()
        },
        #[cfg(target_family = "wasm")]
        native_mem_occupancy: std::ptr::null(),
        #[cfg(not(target_family = "wasm"))]
        cached_jni_env: vm.jni_runtime().current_os_thread_fast_jni_env(thread),
        #[cfg(target_family = "wasm")]
        cached_jni_env: std::ptr::null_mut(),
        gc_slot_state: gc_ctx.slot_state_ptr().cast::<u32>().cast_mut(),
        gc_slot_shadow_frame_top: gc_ctx
            .slot_shadow_frame_top_ptr()
            .cast::<*mut u8>()
            .cast_mut(),
        gc_slot_tlab_epoch: gc_ctx.slot_tlab_epoch_ptr().cast::<u64>(),
        instance_meta: gc.types().fast_instance_meta_ptr().cast::<u8>(),
        primary_displays: gc.types().fast_primary_displays_ptr(),
        #[cfg(not(target_family = "wasm"))]
        native_mem_regions: vm.native_memory().fast_regions_ptr(),
        #[cfg(target_family = "wasm")]
        native_mem_regions: std::ptr::null(),
        #[cfg(not(target_family = "wasm"))]
        copy_memory_fast: intrinsics::jit_fast_copy_memory as *const u8,
        #[cfg(target_family = "wasm")]
        copy_memory_fast: std::ptr::null(),
        native_mem_last_slot: 0,
    };

    let entry_monitor_checkpoint = thread.explicit_monitors_checkpoint();

    // Keep TLAB flushed and restore any enclosing outer `ShadowFrame` chain on exit even if unwinding occurs.
    let raw_ret = {
        struct SyncOutGuard<'b> {
            jit_ctx: *mut FastJitContext,
            gc_ctx: &'b ExecutionContext,
            prev_shadow_frame_top: *const ShadowFrame,
        }
        impl Drop for SyncOutGuard<'_> {
            fn drop(&mut self) {
                // SAFETY: `jit_ctx` lives on `execute_fast`'s stack until after `SyncOutGuard` drops,
                // and `_hook_guard` was already dropped before `guard`.
                let jit_ctx = unsafe { &mut *self.jit_ctx };
                if jit_ctx.thin_lock_obj != 0 {
                    // SAFETY: `vm_ctx` lives on `execute_fast`'s stack until after `SyncOutGuard` drops.
                    let vm_ctx = unsafe { &*jit_ctx.vm_ctx.cast::<FastVmContext<'_>>() };
                    monitor::inflate_current_thread_thin_lock(jit_ctx, vm_ctx);
                }
                #[cfg(not(target_family = "wasm"))]
                {
                    jit_ctx.cached_jni_env = std::ptr::null_mut();
                    // SAFETY: `vm_ctx` lives on `execute_fast`'s stack and no JNI/JIT code is
                    // active during `SyncOutGuard::drop`; drop `fast_jni_pin` on this exact OS thread.
                    let vm_ctx = unsafe { &mut *jit_ctx.vm_ctx.cast::<FastVmContext<'_>>() };
                    vm_ctx.fast_jni_pin = None;
                }
                if jit_ctx.tlab_cursor != jit_ctx.tlab_span_start
                    || jit_ctx.local_alloc_objects != 0
                {
                    self.gc_ctx.jit_tlab_sync_out(
                        jit_ctx.tlab_cursor,
                        jit_ctx.tlab_span_start,
                        jit_ctx.local_alloc_objects,
                        self.prev_shadow_frame_top,
                    );
                } else {
                    self.gc_ctx
                        .jit_publish_shadow_frame_top(self.prev_shadow_frame_top);
                }
            }
        }
        let ctx_ptr: *mut FastJitContext = &raw mut jit_ctx;
        let _guard = SyncOutGuard {
            jit_ctx: ctx_ptr,
            gc_ctx,
            prev_shadow_frame_top,
        };
        #[cfg(not(target_family = "wasm"))]
        // SAFETY: `ctx_ptr` remains valid for the entire lifetime of `_hook_guard` (dropped before `_guard`).
        let _hook_guard = unsafe {
            ristretto_gc::handshake::SafepointHookGuard::push(
                monitor::safepoint_inflate_contended_hook,
                monitor::detach_inflate_all_hook,
                ctx_ptr.cast(),
            )
        };
        let is_leaf = function.ic_table().calls.is_empty() && function.ic_table().indys.is_empty();
        if is_leaf {
            with_fast_jit_leaf_stack(|| {
                // SAFETY: `ctx_ptr` is initialized, `parameters` keep all object args rooted across
                // the call, and `_guard` flushes TLAB state back into `gc_ctx` on return.
                unsafe { function.call_raw(ctx_ptr, raw_args) }
            })
        } else {
            with_fast_jit_stack(|| {
                // SAFETY: `ctx_ptr` is initialized, `parameters` keep all object args rooted across
                // the call, and `_guard` flushes TLAB state back into `gc_ctx` on return.
                unsafe { function.call_raw(ctx_ptr, raw_args) }
            })
        }
    };
    #[cfg(target_family = "wasm")]
    drop(wasm_stack);

    // Wrap any returned HeapRef BEFORE dropping `parameters` or checking further!
    let return_val = if jit_ctx.pending_exception == 0 {
        decode_return_value(gc, function.return_kind(), raw_ret)
    } else {
        None
    };

    if jit_ctx.pending_exception != 0 {
        #[cfg(target_family = "wasm")]
        if jit_ctx.pending_exception == FastJitContext::COOP_YIELD_SENTINEL {
            let coop_frames = std::mem::take(&mut vm_ctx.coop_frames);
            let pending_fut = vm_ctx.pending_coop_future.take();
            return resume_wasm_coop_yield(coop_frames, pending_fut, gc, thread).await;
        }
        if let Some(host_err) = vm_ctx.pending_host_error.take() {
            // Host errors (`System.exit`, runtime shutdown, caught FFI panics) skip Java `finally`
            // blocks; release any explicit monitors acquired inside this JIT invocation.
            thread.cancel_explicit_monitors_since(entry_monitor_checkpoint);
            return Err(host_err);
        }
        if let Some(exc_obj) = vm_ctx.pending_exception_root.take() {
            return Err(crate::Error::Throwable(Value::Object(Some(exc_obj))));
        }
        let ptr_addr = jit_ctx.pending_exception as usize;
        let ptr = ptr_addr as *mut ObjectHeader;
        if ptr_addr >= align_of::<ObjectHeader>()
            && ptr_addr.is_multiple_of(align_of::<ObjectHeader>())
            && let Some(exc_obj) = GcObject::from_heap_ref_rooted(gc, HeapRef(ptr))
        {
            return Err(crate::Error::Throwable(Value::Object(Some(exc_obj))));
        }
        return Err(InternalError(
            "fast JIT threw an unrooted exception".to_owned(),
        ));
    }

    #[cfg(target_family = "wasm")]
    if wasm_rt::should_yield_on_return(initial_coop_budget.saturating_sub(jit_ctx.coop_budget)) {
        wasm_rt::coop_yield_fair(thread.id()).await;
    }

    Ok(return_val)
}

/// Executes an OSR-compiled [`FastFunction`] (`FastCompiler::compile_osr`) starting directly at
/// a hot loop header using the thread's live JVM local variable buffer (`raw_locals`), keeping
/// all live managed references rooted via `rooted_refs`.
#[cfg_attr(
    target_family = "wasm",
    expect(dead_code, reason = "used by native OSR unit tests")
)]
pub(crate) async fn execute_fast_osr(
    function: &Arc<FastFunction>,
    raw_locals: &[u64],
    rooted_refs: &[GcObject],
    gc: &Arc<GarbageCollector>,
    vm: &Arc<VM>,
    thread: &Arc<Thread>,
) -> Result<Option<Value>> {
    match execute_fast_osr_outcome(function, raw_locals, rooted_refs, gc, vm, thread).await {
        FastOsrOutcome::Completed(res) => res,
        #[cfg(target_family = "wasm")]
        FastOsrOutcome::CoopResume {
            frames,
            initial_error,
        } => {
            thread
                .execute_deopt_frames_with_error(frames, true, initial_error)
                .await
        }
    }
}

/// Executes an OSR-compiled [`FastFunction`], returning cooperative-yield frames to the enclosing
/// `run_interpreter` loop on `wasm32` so repeated OSR re-entries stay O(1) in async stack depth.
#[expect(
    clippy::too_many_lines,
    reason = "top-level OSR entry marshalling TLAB sync, rooted locals, and exception unwind"
)]
pub(crate) async fn execute_fast_osr_outcome(
    function: &Arc<FastFunction>,
    raw_locals: &[u64],
    rooted_refs: &[GcObject],
    gc: &Arc<GarbageCollector>,
    vm: &Arc<VM>,
    thread: &Arc<Thread>,
) -> FastOsrOutcome {
    let Some(gc_ctx) = thread.gc_context() else {
        return FastOsrOutcome::Completed(Err(InternalError(
            "fast JIT OSR execution requires an attached ExecutionContext".to_owned(),
        )));
    };

    let object_array_type_id = match vm.cached_object_array_type_id() {
        0 => {
            if let Ok(obj_arr_class) = thread.class("[Ljava/lang/Object;").await
                && let Ok(tid) = obj_arr_class.gc_type_id(gc)
            {
                vm.set_cached_object_array_type_id(tid);
                tid
            } else {
                0
            }
        }
        tid => tid,
    };

    refresh_vector_type_ids(vm, gc).await;
    let vector_tids = std::ptr::from_ref(vm.vector_type_ids());

    let (arena_base, arena_end) = gc.arena_address_range();
    let arena_len = arena_end.saturating_sub(arena_base);
    let card_table_bias = gc.arena_card_table_bias();
    let satb_active = gc.satb_active_flag_ptr().cast::<u8>();
    let safepoint_flag = gc_ctx.safepoint_flag_ptr().cast::<u8>();

    let (cursor, limit, alloc_mark_word) = gc_ctx.jit_tlab_sync_in();
    let prev_shadow_frame_top = gc_ctx.shadow_frame_top();
    let mut vm_ctx = FastVmContext {
        gc,
        gc_ctx,
        vm,
        thread,
        entry_shadow_frame_top: prev_shadow_frame_top.cast(),
        pending_exception_root: None,
        pending_host_error: None,
        #[cfg(not(target_family = "wasm"))]
        fast_jni_pin: None,
        #[cfg(target_family = "wasm")]
        coop_frames: Vec::new(),
        #[cfg(target_family = "wasm")]
        pending_coop_future: None,
    };
    #[cfg(target_family = "wasm")]
    wasm_rt::begin_thread_slice(thread.id());
    #[cfg(target_family = "wasm")]
    let mut wasm_stack = wasm_rt::WasmJitStackGuard::acquire();
    #[cfg(target_family = "wasm")]
    let initial_jit_stack_ptr = wasm_stack.as_mut_ptr();
    #[cfg(not(target_family = "wasm"))]
    let initial_jit_stack_ptr = std::ptr::null_mut();
    #[cfg(target_family = "wasm")]
    let initial_coop_budget = wasm_rt::coop_budget_refill();
    #[cfg(not(target_family = "wasm"))]
    let initial_coop_budget = 0;
    #[cfg(not(target_family = "wasm"))]
    let bias_mark_pattern = {
        let tid = thread.id();
        if tid > 0 && tid <= ristretto_gc::header::BIAS_OWNER_MAX {
            (tid << ristretto_gc::header::BIAS_OWNER_SHIFT) | ristretto_gc::header::THIN_LOCK_BIT
        } else {
            0
        }
    };
    #[cfg(target_family = "wasm")]
    let bias_mark_pattern = 0u64;

    let mut jit_ctx = FastJitContext {
        tlab_cursor: cursor,
        tlab_limit: limit,
        tlab_span_start: cursor,
        alloc_mark_word,
        local_alloc_objects: 0,
        safepoint_flag,
        satb_active,
        card_table_bias,
        arena_base,
        arena_len,
        shadow_frame_top: prev_shadow_frame_top.cast(),
        pending_exception: 0,
        vm_ctx: (&raw mut vm_ctx).cast::<u8>(),
        object_array_type_id,
        call_depth: initial_fast_call_depth(thread),
        vector_tids,
        thin_lock_obj: 0,
        thin_lock_depth: 0,
        thin_lock_prev_len: 0,
        thin_lock_prev_objs: [0; FastJitContext::THIN_LOCK_PREV_SLOTS],
        thin_lock_prev_depths: [0; FastJitContext::THIN_LOCK_PREV_SLOTS],
        thin_lock_pad: 0,
        jit_stack_ptr: initial_jit_stack_ptr,
        coop_budget: initial_coop_budget,
        coop_yield_pending: 0,
        bias_mark_pattern,
        class_mirrors: gc.types().fast_class_mirrors_ptr(),
        #[cfg(not(target_family = "wasm"))]
        native_mem_occupancy: if vm.native_memory().allows_foreign_host_access() {
            vm.native_memory().managed_occupancy_ptr()
        } else {
            std::ptr::null()
        },
        #[cfg(target_family = "wasm")]
        native_mem_occupancy: std::ptr::null(),
        #[cfg(not(target_family = "wasm"))]
        cached_jni_env: vm.jni_runtime().current_os_thread_fast_jni_env(thread),
        #[cfg(target_family = "wasm")]
        cached_jni_env: std::ptr::null_mut(),
        gc_slot_state: gc_ctx.slot_state_ptr().cast::<u32>().cast_mut(),
        gc_slot_shadow_frame_top: gc_ctx
            .slot_shadow_frame_top_ptr()
            .cast::<*mut u8>()
            .cast_mut(),
        gc_slot_tlab_epoch: gc_ctx.slot_tlab_epoch_ptr().cast::<u64>(),
        instance_meta: gc.types().fast_instance_meta_ptr().cast::<u8>(),
        primary_displays: gc.types().fast_primary_displays_ptr(),
        #[cfg(not(target_family = "wasm"))]
        native_mem_regions: vm.native_memory().fast_regions_ptr(),
        #[cfg(target_family = "wasm")]
        native_mem_regions: std::ptr::null(),
        #[cfg(not(target_family = "wasm"))]
        copy_memory_fast: intrinsics::jit_fast_copy_memory as *const u8,
        #[cfg(target_family = "wasm")]
        copy_memory_fast: std::ptr::null(),
        native_mem_last_slot: 0,
    };

    let entry_monitor_checkpoint = thread.explicit_monitors_checkpoint();

    let raw_ret = {
        struct SyncOutGuard<'b> {
            jit_ctx: *mut FastJitContext,
            gc_ctx: &'b ExecutionContext,
            prev_shadow_frame_top: *const ShadowFrame,
        }
        impl Drop for SyncOutGuard<'_> {
            fn drop(&mut self) {
                // SAFETY: `jit_ctx` lives on `execute_fast_osr`'s stack until after `SyncOutGuard` drops,
                // and `_hook_guard` was already dropped before `_guard`.
                let jit_ctx = unsafe { &mut *self.jit_ctx };
                if jit_ctx.thin_lock_obj != 0 {
                    // SAFETY: `vm_ctx` lives on `execute_fast_osr`'s stack until after `SyncOutGuard` drops.
                    let vm_ctx = unsafe { &*jit_ctx.vm_ctx.cast::<FastVmContext<'_>>() };
                    monitor::inflate_current_thread_thin_lock(jit_ctx, vm_ctx);
                }
                #[cfg(not(target_family = "wasm"))]
                {
                    jit_ctx.cached_jni_env = std::ptr::null_mut();
                    // SAFETY: `vm_ctx` lives on `execute_fast_osr`'s stack and no JNI/JIT code is
                    // active during `SyncOutGuard::drop`; drop `fast_jni_pin` on this exact OS thread.
                    let vm_ctx = unsafe { &mut *jit_ctx.vm_ctx.cast::<FastVmContext<'_>>() };
                    vm_ctx.fast_jni_pin = None;
                }
                if jit_ctx.tlab_cursor != jit_ctx.tlab_span_start
                    || jit_ctx.local_alloc_objects != 0
                {
                    self.gc_ctx.jit_tlab_sync_out(
                        jit_ctx.tlab_cursor,
                        jit_ctx.tlab_span_start,
                        jit_ctx.local_alloc_objects,
                        self.prev_shadow_frame_top,
                    );
                } else {
                    self.gc_ctx
                        .jit_publish_shadow_frame_top(self.prev_shadow_frame_top);
                }
            }
        }
        let ctx_ptr: *mut FastJitContext = &raw mut jit_ctx;
        let _guard = SyncOutGuard {
            jit_ctx: ctx_ptr,
            gc_ctx,
            prev_shadow_frame_top,
        };
        #[cfg(not(target_family = "wasm"))]
        // SAFETY: `ctx_ptr` remains valid for the entire lifetime of `_hook_guard` (dropped before `_guard`).
        let _hook_guard = unsafe {
            ristretto_gc::handshake::SafepointHookGuard::push(
                monitor::safepoint_inflate_contended_hook,
                monitor::detach_inflate_all_hook,
                ctx_ptr.cast(),
            )
        };
        let locals_ptr = raw_locals.as_ptr();
        with_fast_jit_stack(|| {
            // SAFETY: `ctx_ptr` is initialized, `rooted_refs` keep all live object locals rooted
            // across entry, and `_guard` flushes TLAB state back into `gc_ctx` on return.
            unsafe { function.call_osr(ctx_ptr, locals_ptr) }
        })
    };
    #[cfg(target_family = "wasm")]
    drop(wasm_stack);
    let _ = rooted_refs;

    let return_val = if jit_ctx.pending_exception == 0 {
        decode_return_value(gc, function.return_kind(), raw_ret)
    } else {
        None
    };

    if jit_ctx.pending_exception != 0 {
        #[cfg(target_family = "wasm")]
        if jit_ctx.pending_exception == FastJitContext::COOP_YIELD_SENTINEL {
            let coop_frames = std::mem::take(&mut vm_ctx.coop_frames);
            let pending_fut = vm_ctx.pending_coop_future.take();
            return match prepare_wasm_coop_resume(coop_frames, pending_fut, gc, thread).await {
                WasmCoopResumePlan::Finished(res) => FastOsrOutcome::Completed(res),
                WasmCoopResumePlan::ResumeFrames {
                    frames,
                    initial_error,
                } => FastOsrOutcome::CoopResume {
                    frames,
                    initial_error,
                },
            };
        }
        if let Some(host_err) = vm_ctx.pending_host_error.take() {
            thread.cancel_explicit_monitors_since(entry_monitor_checkpoint);
            return FastOsrOutcome::Completed(Err(host_err));
        }
        if let Some(exc_obj) = vm_ctx.pending_exception_root.take() {
            return FastOsrOutcome::Completed(Err(crate::Error::Throwable(Value::Object(Some(
                exc_obj,
            )))));
        }
        let ptr_addr = jit_ctx.pending_exception as usize;
        let ptr = ptr_addr as *mut ObjectHeader;
        if ptr_addr >= align_of::<ObjectHeader>()
            && ptr_addr.is_multiple_of(align_of::<ObjectHeader>())
            && let Some(exc_obj) = GcObject::from_heap_ref_rooted(gc, HeapRef(ptr))
        {
            return FastOsrOutcome::Completed(Err(crate::Error::Throwable(Value::Object(Some(
                exc_obj,
            )))));
        }
        return FastOsrOutcome::Completed(Err(InternalError(
            "fast JIT OSR threw an unrooted exception".to_owned(),
        )));
    }

    FastOsrOutcome::Completed(Ok(return_val))
}

fn encode_value(val: &Value, kind: FastValueKind) -> Result<u64> {
    match (kind, val) {
        (FastValueKind::Int, Value::Int(v)) => Ok(i64::from(*v) as u64),
        (FastValueKind::Long, Value::Long(v)) => Ok(*v as u64),
        (FastValueKind::Float, Value::Float(v)) => Ok(u64::from(v.to_bits())),
        (FastValueKind::Double, Value::Double(v)) => Ok(v.to_bits()),
        (FastValueKind::Object, Value::Object(None)) => Ok(0),
        (FastValueKind::Object, Value::Object(Some(obj))) => Ok(obj.header_ptr() as usize as u64),
        _ => Err(InternalError(format!(
            "fast JIT argument type mismatch: expected {kind:?}, got {val:?}"
        ))),
    }
}

fn decode_return_value(gc: &Arc<GarbageCollector>, kind: FastValueKind, raw: u64) -> Option<Value> {
    match kind {
        FastValueKind::Void => None,
        FastValueKind::Int => Some(Value::Int(raw as i32)),
        FastValueKind::Long => Some(Value::Long(raw as i64)),
        FastValueKind::Float => Some(Value::Float(f32::from_bits(raw as u32))),
        FastValueKind::Double => Some(Value::Double(f64::from_bits(raw))),
        FastValueKind::Object => {
            let ptr = raw as usize as *mut ObjectHeader;
            Some(Value::Object(GcObject::from_heap_ref_rooted(
                gc,
                HeapRef(ptr),
            )))
        }
    }
}

fn encode_opt_value(val: Option<Value>, kind: Option<&FieldType>) -> u64 {
    match (kind, val) {
        (Some(FieldType::Base(BaseType::Long)), Some(Value::Long(v))) => v as u64,
        (Some(FieldType::Base(BaseType::Double)), Some(Value::Double(v))) => v.to_bits(),
        (Some(FieldType::Base(BaseType::Float)), Some(Value::Float(v))) => u64::from(v.to_bits()),
        (Some(FieldType::Base(_)), Some(Value::Int(v))) => i64::from(v) as u64,
        (Some(FieldType::Object(_) | FieldType::Array(_)), Some(Value::Object(Some(obj)))) => {
            obj.header_ptr() as usize as u64
        }
        _ => 0,
    }
}

#[inline]
unsafe fn ctx_and_vm<'a>(
    ctx: *mut FastJitContext,
) -> (&'a mut FastJitContext, &'a mut FastVmContext<'a>) {
    // SAFETY: JIT passes a valid pinned `*mut FastJitContext` whose `vm_ctx` points to the live
    // `FastVmContext` on the stack of `execute_fast`.
    let jit_ctx = unsafe { &mut *ctx };
    // SAFETY: `vm_ctx` is initialized in `execute_fast` and outlives all native helpers.
    let vm_ctx = unsafe { &mut *jit_ctx.vm_ctx.cast::<FastVmContext<'a>>() };
    (jit_ctx, vm_ctx)
}

/// Retains both the declaring `Class` and the exact `ClassFile` version compiled into a
/// `FastFunction` (or an inlined callee) so slow-path constant-pool resolution stays EMCP-safe
/// even if the class is concurrently redefined while an older compiled frame is on stack.
#[derive(Debug)]
pub(crate) struct CompiledClassOwner {
    pub(crate) class: Arc<Class>,
    pub(crate) class_file: Arc<ristretto_classfile::ClassFile<'static>>,
    /// Pre-resolved classes, methods, fields, and constant objects when this owner backs a
    /// compiled `MethodHandle` / `LambdaForm` synthetic thunk.
    pub(crate) mh_thunk: Option<Arc<mh_compile::MhThunkContext>>,
}

/// Reconstructs a cloned `Arc<CompiledClassOwner>` from a pinned `class_ptr` retained in `FastIcTable`.
#[inline]
unsafe fn arc_owner_from_ptr(class_ptr: *const u8) -> Arc<CompiledClassOwner> {
    let raw = class_ptr.cast::<CompiledClassOwner>();
    // SAFETY: `class_ptr` came from `Arc::as_ptr(&owner)` and is kept alive by `FastIcTable`.
    unsafe {
        Arc::increment_strong_count(raw);
        Arc::from_raw(raw)
    }
}

/// Reconstructs a cloned `Arc<Method>` from a pinned `method_ptr` retained in `FastIcTable`.
#[inline]
unsafe fn arc_method_from_ptr(method_ptr: usize) -> Arc<ristretto_classloader::Method> {
    let raw = method_ptr as *const ristretto_classloader::Method;
    // SAFETY: `method_ptr` came from `Arc::as_ptr(&method)` and is kept alive by `FastIcTable`.
    unsafe {
        Arc::increment_strong_count(raw);
        Arc::from_raw(raw)
    }
}

fn guard_ffi<R: Default>(
    ctx: *mut FastJitContext,
    name: &'static str,
    f: impl FnOnce() -> R + std::panic::UnwindSafe,
) -> R {
    if let Ok(v) = std::panic::catch_unwind(f) {
        v
    } else {
        tracing::error!("panic caught at fast JIT FFI boundary: {name}");
        if !ctx.is_null() {
            // Force immediate unwind out of native code so loops never spin on a panicked runtime.
            // SAFETY: `ctx` is non-null and points to the live `FastJitContext` from `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            jit_ctx.pending_exception = FastJitContext::HOST_ERROR_SENTINEL;
            vm_ctx.pending_exception_root = None;
            vm_ctx.pending_host_error = Some(InternalError(format!(
                "panic caught at fast JIT FFI boundary: {name}"
            )));
        }
        R::default()
    }
}

// ---------------------------------------------------------------------------
// Core Runtime `extern "C"` Helpers
// ---------------------------------------------------------------------------

/// Temporarily roots ALL active thin/biased-locked monitor objects held by the current thread
/// (`thin_lock_obj` plus all nested entries in `thin_lock_prev_objs[..thin_lock_prev_len]`) across
/// synchronous GC safepoint polls or slow-path allocations so unstructured `monitorenter` blocks
/// that overwrite their Java locals never allow a locked object to be collected.
#[inline]
pub(super) fn root_thin_lock(
    jit_ctx: &FastJitContext,
    gc: &Arc<GarbageCollector>,
) -> [Option<GcObject>; FastJitContext::THIN_LOCK_PREV_SLOTS + 1] {
    let mut roots: [Option<GcObject>; FastJitContext::THIN_LOCK_PREV_SLOTS + 1] =
        std::array::from_fn(|_| None);
    if jit_ctx.thin_lock_obj == 0 {
        return roots;
    }
    roots[0] = Some(GcObject::from_live_header_rooted(
        gc,
        jit_ctx.thin_lock_obj as usize as *mut ObjectHeader,
    ));
    let prev_len = (jit_ctx.thin_lock_prev_len as usize).min(FastJitContext::THIN_LOCK_PREV_SLOTS);
    for (slot, &raw) in roots
        .iter_mut()
        .skip(1)
        .zip(jit_ctx.thin_lock_prev_objs.iter().take(prev_len))
    {
        if raw != 0 {
            *slot = Some(GcObject::from_live_header_rooted(
                gc,
                raw as usize as *mut ObjectHeader,
            ));
        }
    }
    roots
}

/// Inspects up to 8 active JIT frames for megamorphic profile readiness (and safepoint-sampled
/// Tier-2 promotion on `wasm32`), plus registered loop-free leaf re-optimization candidates.
/// Returns `true` if a synchronous compilation ran on `wasm32`.
fn poll_stack_reopt_triggers(jit_ctx: &FastJitContext, vm_ctx: &FastVmContext<'_>) -> bool {
    #[cfg(target_family = "wasm")]
    let defer_wasm_reopt = wasm_rt::should_defer_wasm_reopt(std::time::Duration::from_millis(5));
    #[cfg(not(target_family = "wasm"))]
    let defer_wasm_reopt = false;
    if defer_wasm_reopt {
        return false;
    }
    let Some(compiler) = vm_ctx.vm.compiler() else {
        return false;
    };
    let mut cur_sf = jit_ctx.shadow_frame_top;
    let mut depth = 0usize;
    let mut promoted_on_wasm = false;
    let mut wasm_compiled = false;
    while !cur_sf.is_null() && cur_sf != vm_ctx.entry_shadow_frame_top && depth < 8 {
        // SAFETY: every node between `shadow_frame_top` and `entry_shadow_frame_top`
        // is a live stack-allocated `FastShadowFrame` on this thread's JIT stack.
        let sf = unsafe { &*cur_sf.cast::<FastShadowFrame>() };
        if sf.class_ptr != 0 && sf.method_ptr != 0 && sf.ic_table_ptr != 0 {
            // SAFETY: `ic_table_ptr` points to the active function's `FastIcTable`.
            let ic_table =
                unsafe { &*(sf.ic_table_ptr as *const ristretto_jit::fast::FastIcTable) };
            // Check lock-free IC readiness bits BEFORE hitting `tier2_attempts`/`fast_cache`
            // DashMaps so quiescent safepoints avoid 2×N map lookups per frame.
            if ic_table.has_any_reopt_ready() && compiler.is_method_reopt_eligible(sf.method_ptr) {
                let mega_ready = ic_table.take_mega_profile_ready();
                // In interactive cooperative Wasm sessions, route Tier-1 promotions through
                // `poll_reopt_candidates` so low-frequency loops are rate-gated and pacing cooldown
                // is respected; native (async background T2) and headless Wasm promote directly.
                let t1_direct = {
                    #[cfg(target_family = "wasm")]
                    {
                        !wasm_rt::has_active_coop_deadline()
                    }
                    #[cfg(not(target_family = "wasm"))]
                    {
                        true
                    }
                };
                let t1_ready = t1_direct && ic_table.take_t1_promote_ready();
                if mega_ready || t1_ready {
                    // SAFETY: `class_ptr` and `method_ptr` are retained in `ic_table.owners`.
                    let owner = unsafe { arc_owner_from_ptr(sf.class_ptr as *const u8) };
                    // SAFETY: retained in `ic_table.owners`.
                    let method = unsafe { arc_method_from_ptr(sf.method_ptr) };
                    if t1_ready && !mega_ready {
                        compiler.maybe_enqueue_tier2_t1_hot(vm_ctx.vm, &owner.class, &method);
                    } else {
                        compiler.maybe_enqueue_tier2_from_ic(vm_ctx.vm, &owner.class, &method);
                    }
                    // On single-threaded wasm32 Tier-2 compiles synchronously; limit to
                    // one promotion per safepoint poll to keep turn latency bounded.
                    if cfg!(target_family = "wasm") {
                        promoted_on_wasm = true;
                        wasm_compiled = true;
                        break;
                    }
                }
            }
        }
        cur_sf = sf.prev;
        depth += 1;
    }
    if !promoted_on_wasm && compiler.poll_reopt_candidates(vm_ctx.vm) {
        wasm_compiled = true;
    }
    wasm_compiled
}

extern "C" fn jit_fast_safepoint_poll(ctx: *mut FastJitContext) {
    guard_ffi(
        ctx,
        "jit_fast_safepoint_poll",
        std::panic::AssertUnwindSafe(|| {
            #[cfg(target_family = "wasm")]
            {
                // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
                let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
                let (should_yield, refill) = wasm_rt::safepoint_yield_and_refill();
                jit_ctx.coop_budget = refill;
                if should_yield {
                    monitor::inflate_current_thread_thin_lock(jit_ctx, vm_ctx);
                    tlab_sync_out(jit_ctx, vm_ctx);
                    tlab_sync_in(jit_ctx, vm_ctx);
                    jit_ctx.pending_exception = FastJitContext::COOP_YIELD_SENTINEL;
                    return;
                }
            }
            // Copy TLAB fields and root active thin locks in a short scope so no `&mut FastJitContext`
            // or `&mut FastVmContext` is alive when `jit_poll_safepoint` invokes `SafepointHookGuard`.
            let (gc_ctx, cursor, span_start, local_alloc_objects, shadow_frame_top, thin_lock_root) = {
                // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
                let jit_ctx = unsafe { &*ctx };
                // SAFETY: `vm_ctx` outlives `jit_ctx`.
                let vm_ctx = unsafe { &*jit_ctx.vm_ctx.cast::<FastVmContext<'_>>() };
                let roots = root_thin_lock(jit_ctx, vm_ctx.gc);
                (
                    vm_ctx.gc_ctx,
                    jit_ctx.tlab_cursor,
                    jit_ctx.tlab_span_start,
                    jit_ctx.local_alloc_objects,
                    jit_ctx.shadow_frame_top.cast(),
                    roots,
                )
            };
            let (cur, lim, mw) = gc_ctx.jit_poll_safepoint(
                cursor,
                span_start,
                local_alloc_objects,
                shadow_frame_top,
            );
            drop(thin_lock_root);
            // SAFETY: `jit_poll_safepoint` has returned; safe to reborrow `&mut FastJitContext`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            jit_ctx.tlab_cursor = cur;
            jit_ctx.tlab_limit = lim;
            jit_ctx.tlab_span_start = cur;
            jit_ctx.alloc_mark_word = mw;
            jit_ctx.local_alloc_objects = 0;

            let wasm_compiled = poll_stack_reopt_triggers(jit_ctx, vm_ctx);
            #[cfg(target_family = "wasm")]
            if wasm_compiled {
                let (should_yield, refill) = wasm_rt::safepoint_yield_and_refill();
                jit_ctx.coop_budget = refill;
                if should_yield {
                    monitor::inflate_current_thread_thin_lock(jit_ctx, vm_ctx);
                    tlab_sync_out(jit_ctx, vm_ctx);
                    tlab_sync_in(jit_ctx, vm_ctx);
                    jit_ctx.pending_exception = FastJitContext::COOP_YIELD_SENTINEL;
                }
            }
            #[cfg(not(target_family = "wasm"))]
            let _ = wasm_compiled;
        }),
    );
}

extern "C" fn jit_fast_satb_barrier(ctx: *mut FastJitContext, old_ref: i64) {
    guard_ffi(
        ctx,
        "jit_fast_satb_barrier",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (_, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            let ptr = old_ref as usize as *mut ObjectHeader;
            vm_ctx.gc.record_satb_old_ref(ptr);
        }),
    );
}

extern "C" fn jit_fast_card_mark_slow(ctx: *mut FastJitContext, owner: i64, slot_addr: i64) {
    guard_ffi(
        ctx,
        "jit_fast_card_mark_slow",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (_, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            let owner_ptr = owner as usize as *mut ObjectHeader;
            // SAFETY: `owner_ptr` is a live flat heap object header passed by the attached mutator.
            unsafe {
                vm_ctx
                    .gc
                    .mark_slot_card_dirty(owner_ptr, slot_addr as usize);
            }
        }),
    );
}

pub(crate) fn flat_kind_to_fast(kind: FlatFieldKind) -> FastFieldKind {
    match kind {
        FlatFieldKind::Boolean => FastFieldKind::Boolean,
        FlatFieldKind::Byte => FastFieldKind::Byte,
        FlatFieldKind::Char => FastFieldKind::Char,
        FlatFieldKind::Short => FastFieldKind::Short,
        FlatFieldKind::Int => FastFieldKind::Int,
        FlatFieldKind::Long => FastFieldKind::Long,
        FlatFieldKind::Float => FastFieldKind::Float,
        FlatFieldKind::Double => FastFieldKind::Double,
        FlatFieldKind::Reference => FastFieldKind::Reference,
    }
}

fn decode_field_bits(gc: &Arc<GarbageCollector>, ft: &FieldType, bits: i64) -> Value {
    match ft {
        FieldType::Base(BaseType::Long) => Value::Long(bits),
        FieldType::Base(BaseType::Double) => Value::Double(f64::from_bits(bits as u64)),
        FieldType::Base(BaseType::Float) => Value::Float(f32::from_bits(bits as u32)),
        FieldType::Base(_) => Value::Int(bits as i32),
        FieldType::Object(_) | FieldType::Array(_) => Value::Object(
            GcObject::from_heap_ref_rooted(gc, HeapRef(bits as usize as *mut ObjectHeader)),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool};
    use ristretto_classloader::{ClassLoader, ClassPath};
    use ristretto_jit::fast::InlineFrameEntry;

    #[expect(
        clippy::too_many_lines,
        reason = "tests outer frame, inline frame, and pinned_frame_class_ptrs mirror visiting"
    )]
    #[tokio::test]
    async fn test_visit_fast_jit_shadow_frames_visits_unloadable_owners_and_inlines() -> Result<()>
    {
        let gc = GarbageCollector::new();
        let custom_loader = ClassLoader::new_custom("jit_unload", ClassPath::new(Vec::new()));
        let loader_obj = Value::Object(Some(GcObject::try_new_primitive_array(
            &gc,
            &BaseType::Byte,
            4,
        )?));
        custom_loader.set_object(Some(loader_obj)).await;

        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("JitUnloadable")?;
        let cf = ClassFile {
            constant_pool: pool,
            access_flags: ClassAccessFlags::PUBLIC,
            this_class,
            ..Default::default()
        };
        let class = Class::from(Some(Arc::downgrade(&custom_loader)), cf.clone())?;
        let mirror = Value::Object(Some(GcObject::try_new_primitive_array(
            &gc,
            &BaseType::Byte,
            4,
        )?));
        class.set_object(Some(mirror))?;

        let owner = Arc::new(CompiledClassOwner {
            class: Arc::clone(&class),
            class_file: Arc::new(cf),
            mh_thunk: None,
        });
        let owner_ptr = Arc::as_ptr(&owner) as usize;

        // Include one valid inline frame (id=1 -> parent=99 which exercises the out-of-range break).
        let ic_table = Arc::new(ristretto_jit::fast::FastIcTable::new(
            0,
            0,
            0,
            0,
            0,
            0,
            vec![InlineFrameEntry {
                parent: 99,
                caller_bci: 0,
                class_ptr: owner_ptr,
                method_ptr: 0,
            }],
        ));
        let shadow = FastShadowFrame {
            prev: std::ptr::null(),
            count: 0,
            slots: std::ptr::null_mut(),
            class_ptr: owner_ptr,
            method_ptr: 0,
            ic_table_ptr: Arc::as_ptr(&ic_table) as usize,
            current_bci: 0,
            inline_frame_id: 1,
        };

        let mut visited = Vec::new();
        visit_fast_shadow_frame_class_mirrors(
            std::ptr::from_ref(&shadow).cast::<ShadowFrame>(),
            &mut |hdr| {
                visited.push(hdr);
            },
        );
        // Visits both mirror and loader header from outer frame AND inline frame.
        assert!(visited.len() >= 4);

        // Also verify `pinned_frame_class_ptrs` on `ic_table` are visited even when
        // `inline_frame_id == 0` (e.g. a permanent outer frame stopped outside an inlined weak
        // hidden method).
        let mut hidden_pool = ConstantPool::default();
        let hidden_this = hidden_pool.add_class("PinnedWeakHidden")?;
        let hidden_class = Class::from_hidden_with_options(
            None,
            ClassFile {
                constant_pool: hidden_pool,
                access_flags: ClassAccessFlags::PUBLIC,
                this_class: hidden_this,
                ..Default::default()
            },
            42,
            false,
        )?;
        let hidden_mirror_obj = GcObject::try_new_primitive_array(&gc, &BaseType::Byte, 4)?;
        let hidden_mirror_hdr = hidden_mirror_obj.header_ptr();
        hidden_class.set_object(Some(Value::Object(Some(hidden_mirror_obj))))?;

        let mut perm_pool = ConstantPool::default();
        let perm_this = perm_pool.add_class("PermOuterHost")?;
        let perm_cf = ClassFile {
            constant_pool: perm_pool,
            access_flags: ClassAccessFlags::PUBLIC,
            this_class: perm_this,
            ..Default::default()
        };
        let perm_class = Class::from(None, perm_cf.clone())?;
        let perm_owner = Arc::new(CompiledClassOwner {
            class: perm_class,
            class_file: Arc::new(perm_cf),
            mh_thunk: None,
        });
        let pinned_ic = Arc::new(ristretto_jit::fast::FastIcTable::new(
            0,
            0,
            0,
            0,
            0,
            0,
            Vec::new(),
        ));
        let hidden_ptr = Arc::as_ptr(&hidden_class) as usize;
        pinned_ic.retain_owner(Arc::new(vec![Arc::clone(&hidden_class)]));
        pinned_ic.set_pinned_frame_class_ptrs(vec![hidden_ptr].into_boxed_slice());

        let outer_shadow = FastShadowFrame {
            prev: std::ptr::null(),
            count: 0,
            slots: std::ptr::null_mut(),
            class_ptr: Arc::as_ptr(&perm_owner) as usize,
            method_ptr: 0,
            ic_table_ptr: Arc::as_ptr(&pinned_ic) as usize,
            current_bci: 0,
            inline_frame_id: 0,
        };
        let mut pinned_visited = Vec::new();
        visit_fast_shadow_frame_class_mirrors(
            std::ptr::from_ref(&outer_shadow).cast::<ShadowFrame>(),
            &mut |hdr| pinned_visited.push(hdr),
        );
        assert_eq!(pinned_visited, vec![hidden_mirror_hdr]);
        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "covers encode/decode helpers across all FastValueKind and FieldType variants"
    )]
    #[test]
    fn test_value_encoding_decoding_flat_kind_and_guard_ffi() -> Result<()> {
        let gc = GarbageCollector::new();
        let arr = GcObject::try_new_primitive_array(&gc, &BaseType::Int, 2)?;
        let raw_ptr = arr.header_ptr() as usize as u64;

        // encode_value: all 6 valid combinations + mismatch error
        assert_eq!(
            encode_value(&Value::Int(-7), FastValueKind::Int)?,
            (-7i64) as u64
        );
        assert_eq!(encode_value(&Value::Long(99), FastValueKind::Long)?, 99u64);
        assert_eq!(
            encode_value(&Value::Float(1.5), FastValueKind::Float)?,
            u64::from(1.5f32.to_bits())
        );
        assert_eq!(
            encode_value(&Value::Double(2.25), FastValueKind::Double)?,
            2.25f64.to_bits()
        );
        assert_eq!(
            encode_value(&Value::Object(None), FastValueKind::Object)?,
            0
        );
        assert_eq!(
            encode_value(&Value::Object(Some(arr.clone())), FastValueKind::Object)?,
            raw_ptr
        );
        assert!(encode_value(&Value::Long(1), FastValueKind::Int).is_err());

        // decode_return_value: all 6 FastValueKind variants
        assert!(decode_return_value(&gc, FastValueKind::Void, 0).is_none());
        assert_eq!(
            decode_return_value(&gc, FastValueKind::Int, (-5i64) as u64),
            Some(Value::Int(-5))
        );
        assert_eq!(
            decode_return_value(&gc, FastValueKind::Long, 12345),
            Some(Value::Long(12345))
        );
        assert_eq!(
            decode_return_value(&gc, FastValueKind::Float, u64::from(3.25f32.to_bits())),
            Some(Value::Float(3.25))
        );
        assert_eq!(
            decode_return_value(&gc, FastValueKind::Double, 4.5f64.to_bits()),
            Some(Value::Double(4.5))
        );
        assert!(matches!(
            decode_return_value(&gc, FastValueKind::Object, 0),
            Some(Value::Object(None))
        ));
        assert!(matches!(
            decode_return_value(&gc, FastValueKind::Object, raw_ptr),
            Some(Value::Object(Some(_)))
        ));

        // encode_opt_value across all FieldType kinds
        assert_eq!(
            encode_opt_value(
                Some(Value::Long(77)),
                Some(&FieldType::Base(BaseType::Long))
            ),
            77
        );
        assert_eq!(
            encode_opt_value(
                Some(Value::Double(6.5)),
                Some(&FieldType::Base(BaseType::Double))
            ),
            6.5f64.to_bits()
        );
        assert_eq!(
            encode_opt_value(
                Some(Value::Float(2.5)),
                Some(&FieldType::Base(BaseType::Float))
            ),
            u64::from(2.5f32.to_bits())
        );
        assert_eq!(
            encode_opt_value(Some(Value::Int(-3)), Some(&FieldType::Base(BaseType::Int))),
            (-3i64) as u64
        );
        let obj_ft = FieldType::Object(ristretto_classfile::JavaString::from("java/lang/Object"));
        assert_eq!(
            encode_opt_value(Some(Value::Object(Some(arr))), Some(&obj_ft)),
            raw_ptr
        );
        assert_eq!(encode_opt_value(None, None), 0);

        // decode_field_bits across all FieldType kinds
        assert_eq!(
            decode_field_bits(&gc, &FieldType::Base(BaseType::Long), 88),
            Value::Long(88)
        );
        assert_eq!(
            decode_field_bits(
                &gc,
                &FieldType::Base(BaseType::Double),
                1.5f64.to_bits() as i64
            ),
            Value::Double(1.5)
        );
        assert_eq!(
            decode_field_bits(
                &gc,
                &FieldType::Base(BaseType::Float),
                i64::from(2.5f32.to_bits())
            ),
            Value::Float(2.5)
        );
        assert_eq!(
            decode_field_bits(&gc, &FieldType::Base(BaseType::Int), -9),
            Value::Int(-9)
        );
        assert!(matches!(
            decode_field_bits(&gc, &obj_ft, 0),
            Value::Object(None)
        ));
        assert!(matches!(
            decode_field_bits(&gc, &obj_ft, raw_ptr as i64),
            Value::Object(Some(_))
        ));

        // flat_kind_to_fast: all 9 variants
        for (flat, fast) in [
            (FlatFieldKind::Boolean, FastFieldKind::Boolean),
            (FlatFieldKind::Byte, FastFieldKind::Byte),
            (FlatFieldKind::Char, FastFieldKind::Char),
            (FlatFieldKind::Short, FastFieldKind::Short),
            (FlatFieldKind::Int, FastFieldKind::Int),
            (FlatFieldKind::Long, FastFieldKind::Long),
            (FlatFieldKind::Float, FastFieldKind::Float),
            (FlatFieldKind::Double, FastFieldKind::Double),
            (FlatFieldKind::Reference, FastFieldKind::Reference),
        ] {
            assert_eq!(flat_kind_to_fast(flat), fast);
        }

        // guard_ffi normal and panic-catching with null ctx (wasm builds with panic=abort)
        assert_eq!(guard_ffi(std::ptr::null_mut(), "ok_test", || 42i64), 42);
        #[cfg(not(target_family = "wasm"))]
        {
            let panicked: i64 = guard_ffi(std::ptr::null_mut(), "panic_test", || {
                panic!("synthetic ffi panic")
            });
            assert_eq!(panicked, 0);
        }
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fast_jit_card_mark_guard_ffi_nonnull_arg_mismatch_and_exceptions() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let gc_ctx = thread.gc_context().expect("gc context");
        let obj_cls = thread.class("java/lang/Object").await?;
        let obj_val = Value::from_object(gc, ristretto_classloader::Object::new(obj_cls.clone())?);
        let Value::Object(Some(gc_obj)) = &obj_val else {
            panic!("expected object");
        };
        let hdr_addr = gc_obj.header_ptr() as usize as i64;

        let mut vm_ctx = FastVmContext {
            gc,
            gc_ctx,
            vm: &vm,
            thread: &thread,
            entry_shadow_frame_top: std::ptr::null(),
            pending_exception_root: None,
            pending_host_error: None,
            #[cfg(not(target_family = "wasm"))]
            fast_jni_pin: None,
        };
        let mut jit_ctx = FastJitContext {
            tlab_cursor: std::ptr::null_mut(),
            tlab_limit: std::ptr::null_mut(),
            tlab_span_start: std::ptr::null_mut(),
            alloc_mark_word: 0,
            local_alloc_objects: 0,
            safepoint_flag: std::ptr::null(),
            satb_active: std::ptr::null(),
            card_table_bias: std::ptr::null_mut(),
            arena_base: 0,
            arena_len: 0,
            shadow_frame_top: std::ptr::null(),
            pending_exception: 0,
            vm_ctx: (&raw mut vm_ctx).cast::<u8>(),
            object_array_type_id: 0,
            call_depth: 0,
            vector_tids: std::ptr::from_ref(vm.vector_type_ids()),
            thin_lock_obj: 0,
            thin_lock_depth: 0,
            thin_lock_prev_len: 0,
            thin_lock_prev_objs: [0; FastJitContext::THIN_LOCK_PREV_SLOTS],
            thin_lock_prev_depths: [0; FastJitContext::THIN_LOCK_PREV_SLOTS],
            thin_lock_pad: 0,
            jit_stack_ptr: std::ptr::null_mut(),
            coop_budget: 0,
            coop_yield_pending: 0,
            bias_mark_pattern: 0,
            class_mirrors: std::ptr::null(),
            native_mem_occupancy: std::ptr::null(),
            cached_jni_env: std::ptr::null_mut(),
            gc_slot_state: std::ptr::null_mut(),
            gc_slot_shadow_frame_top: std::ptr::null_mut(),
            gc_slot_tlab_epoch: std::ptr::null(),
            instance_meta: std::ptr::null(),
            primary_displays: std::ptr::null(),
            native_mem_regions: std::ptr::null(),
            copy_memory_fast: std::ptr::null(),
            native_mem_last_slot: 0,
        };
        let ctx_ptr: *mut FastJitContext = &raw mut jit_ctx;

        // 1. `jit_fast_card_mark_slow` marks card dirty without error.
        jit_fast_card_mark_slow(ctx_ptr, hdr_addr, hdr_addr + 8);
        assert_eq!(jit_ctx.pending_exception, 0);

        // 2. `guard_ffi` with non-null ctx catches panic and sets HOST_ERROR_SENTINEL.
        let res: i64 = guard_ffi(ctx_ptr, "panic_nonnull", || panic!("boom"));
        assert_eq!(res, 0);
        assert_eq!(
            jit_ctx.pending_exception,
            FastJitContext::HOST_ERROR_SENTINEL
        );
        assert!(vm_ctx.pending_host_error.is_some());

        // 3. `jit_fast_exception_matches` and `jit_fast_take_exception` with HOST_ERROR_SENTINEL
        //    and with zero pending exception.
        assert_eq!(
            exceptions::jit_fast_exception_matches(ctx_ptr, std::ptr::null(), 0),
            -1
        );
        assert_eq!(exceptions::jit_fast_take_exception(ctx_ptr), 0);
        // SAFETY: `ctx_ptr` points to `jit_ctx` on this stack frame.
        unsafe {
            (*ctx_ptr).pending_exception = 0;
        }
        vm_ctx.pending_host_error = None;
        assert_eq!(
            exceptions::jit_fast_exception_matches(ctx_ptr, std::ptr::null(), 0),
            0
        );
        // Catch-all (`catch_type_idx == 0`) with live exception returns 1.
        // SAFETY: `ctx_ptr` points to `jit_ctx` on this stack frame.
        unsafe {
            (*ctx_ptr).pending_exception = hdr_addr as u64;
        }
        assert_eq!(
            exceptions::jit_fast_exception_matches(ctx_ptr, std::ptr::null(), 0),
            1
        );
        assert_eq!(exceptions::jit_fast_take_exception(ctx_ptr), hdr_addr);

        // 4. `execute_fast` argument count mismatch returns InternalError.
        let compiler = vm.compiler().expect("JIT compiler enabled");
        let str_cls = thread.class("java/lang/String").await?;
        let len_m = str_cls.try_get_method("length", "()I")?;
        if let Some(len_fn) = compiler
            .compile_fast_eager(&vm, &thread, &str_cls, &len_m)
            .await
        {
            assert!(execute_fast(&len_fn, &[], gc, &vm, &thread).await.is_err());
        }
        Ok(())
    }

    #[test]
    fn target_safe_for_caller_ic_prevents_pinning_weak_hidden_classes() -> Result<()> {
        use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, JAVA_21};
        use ristretto_classloader::{Class, ClassLoader, ClassPath};

        let make_cf = |name: &str| -> Result<ClassFile<'static>> {
            let mut pool = ConstantPool::default();
            let this_class = pool.add_class(name)?;
            Ok(ClassFile {
                version: JAVA_21,
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                constant_pool: pool,
                this_class,
                ..Default::default()
            })
        };

        let perm_caller = Class::from(None, make_cf("test/PermCaller")?)?;
        let perm_strong_hidden =
            Class::from_hidden_with_options(None, make_cf("test/PermStrongHidden")?, 1, true)?;
        let perm_weak_hidden =
            Class::from_hidden_with_options(None, make_cf("test/PermWeakHidden")?, 2, false)?;

        let loader_a = ClassLoader::new_custom("custom_a", ClassPath::new(Vec::new()));
        let loader_b = ClassLoader::new_custom("custom_b", ClassPath::new(Vec::new()));
        let custom_a1 = Class::from(Some(Arc::downgrade(&loader_a)), make_cf("test/CustomA1")?)?;
        let custom_a2 = Class::from(Some(Arc::downgrade(&loader_a)), make_cf("test/CustomA2")?)?;
        let custom_a_strong_hidden = Class::from_hidden_with_options(
            Some(Arc::downgrade(&loader_a)),
            make_cf("test/CustomAStrongHidden")?,
            3,
            true,
        )?;
        let custom_a_weak_hidden = Class::from_hidden_with_options(
            Some(Arc::downgrade(&loader_a)),
            make_cf("test/CustomAWeakHidden")?,
            4,
            false,
        )?;
        let custom_b = Class::from(Some(Arc::downgrade(&loader_b)), make_cf("test/CustomB")?)?;

        // Permanent callers can cache permanent regular and STRONG hidden classes, never weak hidden or custom classes.
        assert!(target_safe_for_caller_ic(&perm_caller, &perm_strong_hidden));
        assert!(!target_safe_for_caller_ic(&perm_caller, &perm_weak_hidden));
        assert!(!target_safe_for_caller_ic(&perm_caller, &custom_a1));

        // Custom-loader callers can cache permanent classes, same-loader regular/STRONG hidden classes,
        // never weak hidden classes (even in the same loader) and never unrelated custom loaders.
        assert!(target_safe_for_caller_ic(&custom_a1, &perm_caller));
        assert!(target_safe_for_caller_ic(&custom_a1, &perm_strong_hidden));
        assert!(target_safe_for_caller_ic(&custom_a1, &custom_a2));
        assert!(target_safe_for_caller_ic(
            &custom_a1,
            &custom_a_strong_hidden
        ));
        assert!(!target_safe_for_caller_ic(
            &custom_a1,
            &custom_a_weak_hidden
        ));
        assert!(!target_safe_for_caller_ic(&custom_a1, &perm_weak_hidden));
        assert!(!target_safe_for_caller_ic(&custom_a1, &custom_b));

        // Weak hidden class targeting itself or its own defining loader's non-weak classes is safe.
        assert!(target_safe_for_caller_ic(
            &perm_weak_hidden,
            &perm_weak_hidden
        ));
        assert!(target_safe_for_caller_ic(&custom_a_weak_hidden, &custom_a1));
        assert!(target_safe_for_caller_ic(
            &custom_a_weak_hidden,
            &custom_a_weak_hidden
        ));
        Ok(())
    }
}
