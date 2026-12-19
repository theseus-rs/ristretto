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
mod deopt;
mod exceptions;
mod fields;
mod indy;
mod intrinsics;
mod invoke;
mod monitor;

pub(crate) use intrinsics::SyncIntrinsicDesc;

use crate::Error::InternalError;
use crate::{Result, Thread, VM};
use exceptions::FastStackSyncGuard;
use ristretto_classfile::{BaseType, FieldType, JavaStr};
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
use std::future::Future;
use std::mem::offset_of;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use tokio::runtime::Handle;

// Compile-time ABI contract checks between `ristretto_gc::ShadowFrame` and `FastShadowFrame`.
// `FastShadowFrame` shares the exact leading 3-field prefix of `ShadowFrame` (`prev`, `count`,
// `slots`) followed by call-frame metadata (`class_ptr`, `method_ptr`, `ic_table_ptr`, `current_bci`,
// `inline_frame_id`).
const _: () = assert!(size_of::<FastShadowFrame>() >= size_of::<ShadowFrame>());
const _: () = assert!(FastShadowFrame::PREV_OFFSET as usize == offset_of!(ShadowFrame, prev));
const _: () = assert!(FastShadowFrame::COUNT_OFFSET as usize == offset_of!(ShadowFrame, count));
const _: () = assert!(FastShadowFrame::SLOTS_OFFSET as usize == offset_of!(ShadowFrame, slots));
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
        if sf.inline_frame_id != 0 && sf.ic_table_ptr != 0 {
            // SAFETY: `sf.ic_table_ptr` points to the active function's pinned `FastIcTable`.
            let ic_table =
                unsafe { &*(sf.ic_table_ptr as *const ristretto_jit::fast::FastIcTable) };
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
#[must_use]
pub(crate) const fn flat_heap_abi(arena_always_contiguous: bool) -> FlatHeapAbi {
    FlatHeapAbi {
        header_size: ristretto_gc::HEADER_SIZE as u32,
        mark_word_offset: ristretto_gc::header::MARK_WORD_OFFSET as u32,
        type_id_offset: ristretto_gc::header::TYPE_ID_OFFSET as u32,
        aux_offset: ristretto_gc::header::AUX_OFFSET as u32,
        block_mask: ristretto_gc::arena::BLOCK_MASK as u64,
        obj_start_bitmap_offset: ristretto_gc::arena::OBJ_START_BITMAP_OFFSET as u32,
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

/// Lazily populates `FastVectorTypeIds` from already-loaded `jdk.incubator.vector` and
/// `jdk.internal.vm.vector.VectorSupport` classes without triggering premature class loads.
#[expect(
    clippy::too_many_lines,
    reason = "populates all 18 128-bit Vector/Mask/Species type IDs and payload/species offsets in one pass"
)]
async fn refresh_vector_type_ids(vm: &VM, gc: &GarbageCollector) {
    let tids = vm.vector_type_ids();
    // Fast skip when `VectorSupport` has not been loaded yet (most non-vector programs).
    let loader = vm.class_loader().read().await.clone();
    let Some(vs_class) = loader
        .find_loaded(JavaStr::cow_from_str("jdk/internal/vm/vector/VectorSupport").as_ref())
        .await
    else {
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
    let mut raw_args = Vec::with_capacity(parameters.len());
    for (val, &kind) in parameters.iter().zip(arg_kinds) {
        raw_args.push(encode_value(val, kind)?);
    }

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
    };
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
        call_depth: 0,
        vector_tids,
        thin_lock_obj: 0,
        thin_lock_depth: 0,
        thin_lock_prev_len: 0,
        thin_lock_prev_objs: [0; FastJitContext::THIN_LOCK_PREV_SLOTS],
        thin_lock_prev_depths: [0; FastJitContext::THIN_LOCK_PREV_SLOTS],
        thin_lock_pad: 0,
    };

    let entry_monitor_checkpoint = thread.explicit_monitors_checkpoint();

    // Keep TLAB flushed and restore any enclosing outer `ShadowFrame` chain on exit even if unwinding occurs.
    let raw_ret = {
        struct SyncOutGuard<'a, 'b> {
            jit_ctx: &'a mut FastJitContext,
            gc_ctx: &'b ExecutionContext,
            prev_shadow_frame_top: *const ShadowFrame,
        }
        impl Drop for SyncOutGuard<'_, '_> {
            fn drop(&mut self) {
                if self.jit_ctx.thin_lock_obj != 0 {
                    // SAFETY: `vm_ctx` lives on `execute_fast`'s stack until after `SyncOutGuard` drops.
                    let vm_ctx = unsafe { &*self.jit_ctx.vm_ctx.cast::<FastVmContext<'_>>() };
                    monitor::inflate_current_thread_thin_lock(self.jit_ctx, vm_ctx);
                }
                self.gc_ctx.jit_tlab_sync_out(
                    self.jit_ctx.tlab_cursor,
                    self.jit_ctx.tlab_span_start,
                    self.jit_ctx.local_alloc_objects,
                    self.prev_shadow_frame_top,
                );
            }
        }
        let guard = SyncOutGuard {
            jit_ctx: &mut jit_ctx,
            gc_ctx,
            prev_shadow_frame_top,
        };
        let ctx_ptr: *mut FastJitContext = guard.jit_ctx;
        with_fast_jit_stack(|| {
            // SAFETY: `ctx_ptr` is initialized, `parameters` keep all object args rooted across
            // the call, and `guard` flushes TLAB state back into `gc_ctx` on return.
            unsafe { function.call_raw(ctx_ptr, &raw_args) }
        })
    };

    // Wrap any returned HeapRef BEFORE dropping `parameters` or checking further!
    let return_val = if jit_ctx.pending_exception == 0 {
        decode_return_value(gc, function.return_kind(), raw_ret)
    } else {
        None
    };

    if jit_ctx.pending_exception != 0 {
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

    Ok(return_val)
}

/// Executes an OSR-compiled [`FastFunction`] (`FastCompiler::compile_osr`) starting directly at
/// a hot loop header using the thread's live JVM local variable buffer (`raw_locals`), keeping
/// all live managed references rooted via `rooted_refs`.
#[expect(
    clippy::too_many_lines,
    reason = "top-level OSR entry marshalling TLAB sync, rooted locals, and exception unwind"
)]
pub(crate) async fn execute_fast_osr(
    function: &Arc<FastFunction>,
    raw_locals: &[u64],
    rooted_refs: &[GcObject],
    gc: &Arc<GarbageCollector>,
    vm: &Arc<VM>,
    thread: &Arc<Thread>,
) -> Result<Option<Value>> {
    let Some(gc_ctx) = thread.gc_context() else {
        return Err(InternalError(
            "fast JIT OSR execution requires an attached ExecutionContext".to_owned(),
        ));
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
    };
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
        call_depth: 0,
        vector_tids,
        thin_lock_obj: 0,
        thin_lock_depth: 0,
        thin_lock_prev_len: 0,
        thin_lock_prev_objs: [0; FastJitContext::THIN_LOCK_PREV_SLOTS],
        thin_lock_prev_depths: [0; FastJitContext::THIN_LOCK_PREV_SLOTS],
        thin_lock_pad: 0,
    };

    let entry_monitor_checkpoint = thread.explicit_monitors_checkpoint();

    let raw_ret = {
        struct SyncOutGuard<'a, 'b> {
            jit_ctx: &'a mut FastJitContext,
            gc_ctx: &'b ExecutionContext,
            prev_shadow_frame_top: *const ShadowFrame,
        }
        impl Drop for SyncOutGuard<'_, '_> {
            fn drop(&mut self) {
                if self.jit_ctx.thin_lock_obj != 0 {
                    // SAFETY: `vm_ctx` lives on `execute_fast_osr`'s stack until after `SyncOutGuard` drops.
                    let vm_ctx = unsafe { &*self.jit_ctx.vm_ctx.cast::<FastVmContext<'_>>() };
                    monitor::inflate_current_thread_thin_lock(self.jit_ctx, vm_ctx);
                }
                self.gc_ctx.jit_tlab_sync_out(
                    self.jit_ctx.tlab_cursor,
                    self.jit_ctx.tlab_span_start,
                    self.jit_ctx.local_alloc_objects,
                    self.prev_shadow_frame_top,
                );
            }
        }
        let guard = SyncOutGuard {
            jit_ctx: &mut jit_ctx,
            gc_ctx,
            prev_shadow_frame_top,
        };
        let ctx_ptr: *mut FastJitContext = guard.jit_ctx;
        let locals_ptr = raw_locals.as_ptr();
        with_fast_jit_stack(|| {
            // SAFETY: `ctx_ptr` is initialized, `rooted_refs` keep all live object locals rooted
            // across entry, and `guard` flushes TLAB state back into `gc_ctx` on return.
            unsafe { function.call_osr(ctx_ptr, locals_ptr) }
        })
    };
    let _ = rooted_refs;

    let return_val = if jit_ctx.pending_exception == 0 {
        decode_return_value(gc, function.return_kind(), raw_ret)
    } else {
        None
    };

    if jit_ctx.pending_exception != 0 {
        if let Some(host_err) = vm_ctx.pending_host_error.take() {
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
            "fast JIT OSR threw an unrooted exception".to_owned(),
        ));
    }

    Ok(return_val)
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

#[inline]
fn tlab_sync_out(jit_ctx: &mut FastJitContext, vm_ctx: &FastVmContext<'_>) {
    vm_ctx.gc_ctx.jit_tlab_sync_out(
        jit_ctx.tlab_cursor,
        jit_ctx.tlab_span_start,
        jit_ctx.local_alloc_objects,
        jit_ctx.shadow_frame_top.cast(),
    );
    jit_ctx.tlab_span_start = jit_ctx.tlab_cursor;
    jit_ctx.local_alloc_objects = 0;
}

#[inline]
fn tlab_sync_in(jit_ctx: &mut FastJitContext, vm_ctx: &FastVmContext<'_>) {
    let (cur, lim, mw) = vm_ctx.gc_ctx.jit_tlab_sync_in();
    jit_ctx.tlab_cursor = cur;
    jit_ctx.tlab_limit = lim;
    jit_ctx.tlab_span_start = cur;
    jit_ctx.alloc_mark_word = mw;
    jit_ctx.local_alloc_objects = 0;
}

/// Minimum remaining native stack required before entering or re-entering compiled fast-JIT code
/// or bridging into async slow-path resolution/compilation from an active JIT frame.
///
/// Sized above the maximum bounded direct-JIT recursion footprint (`MAX_FAST_CALL_DEPTH = 512`
/// with frame-weighted depth costs) so Windows' 1 MiB main-thread and 2 MiB worker-thread stacks
/// transparently grow to a fresh 2 MiB fiber segment rather than hitting `STATUS_STACK_OVERFLOW`.
const FAST_JIT_RED_ZONE: usize = 1024 * 1024;
const FAST_JIT_STACK_BYTES: usize = 2 * 1024 * 1024;

#[inline]
pub(super) fn with_fast_jit_stack<R>(f: impl FnOnce() -> R) -> R {
    stacker::maybe_grow(FAST_JIT_RED_ZONE, FAST_JIT_STACK_BYTES, f)
}

/// Runs an async VM slow-path future while detached from the outer `ExecutionContext` scope
/// so any `.await` (e.g. `Thread.sleep`, class loading, monitor wait) never stalls zero-STW GC,
/// mirrors all active direct-JIT / inlined [`FastShadowFrame`]s onto `thread`'s Java call
/// stack so `Throwable.fillInStackTrace()`, `StackWalker`, and `@CallerSensitive` observe exact
/// frames, and cooperatively cancels when the VM halts or tears down daemon threads.
fn run_async_gc_safe<F, T>(
    jit_ctx: &mut FastJitContext,
    vm_ctx: &FastVmContext<'_>,
    future: F,
) -> Result<T>
where
    F: Future<Output = Result<T>> + Send,
    T: Send,
{
    run_async_gc_safe_inner(jit_ctx, vm_ctx, future, false)
}

fn run_async_gc_safe_deopt<F, T>(
    jit_ctx: &mut FastJitContext,
    vm_ctx: &FastVmContext<'_>,
    future: F,
) -> Result<T>
where
    F: Future<Output = Result<T>> + Send,
    T: Send,
{
    run_async_gc_safe_inner(jit_ctx, vm_ctx, future, true)
}

fn run_async_gc_safe_inner<F, T>(
    jit_ctx: &mut FastJitContext,
    vm_ctx: &FastVmContext<'_>,
    future: F,
    exclude_top_frame: bool,
) -> Result<T>
where
    F: Future<Output = Result<T>> + Send,
    T: Send,
{
    monitor::inflate_current_thread_thin_lock(jit_ctx, vm_ctx);
    let exit_state = vm_ctx
        .thread
        .vm()
        .ok()
        .and_then(|vm| ristretto_types::VmExitState::for_vm(&*vm).ok());
    let thread_id = vm_ctx.thread.id();
    if let Some(state) = &exit_state
        && state.is_shutting_down_for(thread_id)
    {
        return Err(crate::Error::Exit(state.exit_code().unwrap_or(0)));
    }
    let _stack_sync = if exclude_top_frame {
        FastStackSyncGuard::enter_excluding_top(jit_ctx, vm_ctx)
    } else {
        FastStackSyncGuard::enter(jit_ctx, vm_ctx)
    };
    tlab_sync_out(jit_ctx, vm_ctx);
    let gc_ctx = vm_ctx.gc_ctx;
    let out = gc_ctx.detach_while(|| {
        tokio::task::block_in_place(|| {
            with_fast_jit_stack(|| {
                Handle::current().block_on(gc_ctx.scope(async move {
                    if let Some(state) = exit_state {
                        tokio::select! {
                            biased;
                            () = state.notified_shutdown_for(thread_id) => {
                                Err(crate::Error::Exit(state.exit_code().unwrap_or(0)))
                            }
                            res = future => res,
                        }
                    } else {
                        future.await
                    }
                }))
            })
        })
    });
    tlab_sync_in(jit_ctx, vm_ctx);
    out
}

/// Retains both the declaring `Class` and the exact `ClassFile` version compiled into a
/// `FastFunction` (or an inlined callee) so slow-path constant-pool resolution stays EMCP-safe
/// even if the class is concurrently redefined while an older compiled frame is on stack.
#[derive(Debug)]
pub(crate) struct CompiledClassOwner {
    pub(crate) class: Arc<Class>,
    pub(crate) class_file: Arc<ristretto_classfile::ClassFile<'static>>,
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

/// Temporarily roots the current thread's active thin-locked monitor object (if any) across
/// synchronous GC safepoint polls or slow-path allocations so unstructured `monitorenter` blocks
/// that overwrite their Java local never allow the locked object to be collected.
#[inline]
pub(super) fn root_thin_lock(
    jit_ctx: &FastJitContext,
    gc: &Arc<GarbageCollector>,
) -> Option<GcObject> {
    (jit_ctx.thin_lock_obj != 0).then(|| {
        GcObject::from_live_header_rooted(gc, jit_ctx.thin_lock_obj as usize as *mut ObjectHeader)
    })
}

extern "C" fn jit_fast_safepoint_poll(ctx: *mut FastJitContext) {
    guard_ffi(
        ctx,
        "jit_fast_safepoint_poll",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            let _thin_lock_root = root_thin_lock(jit_ctx, vm_ctx.gc);
            let (cur, lim, mw) = vm_ctx.gc_ctx.jit_poll_safepoint(
                jit_ctx.tlab_cursor,
                jit_ctx.tlab_span_start,
                jit_ctx.local_alloc_objects,
                jit_ctx.shadow_frame_top.cast(),
            );
            jit_ctx.tlab_cursor = cur;
            jit_ctx.tlab_limit = lim;
            jit_ctx.tlab_span_start = cur;
            jit_ctx.alloc_mark_word = mw;
            jit_ctx.local_alloc_objects = 0;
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
        Ok(())
    }
}
