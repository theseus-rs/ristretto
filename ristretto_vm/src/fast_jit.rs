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

use crate::Error::InternalError;
use crate::JavaError::{
    ArithmeticException, ArrayIndexOutOfBoundsException, ClassCastException,
    NegativeArraySizeException, NullPointerException, StackOverflowError,
};
use crate::instruction::method_resolver::resolve_method_ref_for_class_file;
use crate::instruction::{
    check_new_target, convert_error_to_throwable, create_multidimensional_array, is_instance_of,
    resolve_reference_constant_in_class_file, resolve_symbolic_class,
    select_interface_target_for_thread, select_virtual_target_for_thread, store_reference_array,
};
use crate::method_ref_cache::InvokeKind;
use crate::{Result, Thread, VM};
use ristretto_classfile::{BaseType, ClassAccessFlags, FieldType, JavaStr};
use ristretto_classloader::gc_object::{flat_array_alloc_size, primitive_array_type_info};
use ristretto_classloader::{Class, FlatFieldKind, FlatReference, GcObject, Value};
use ristretto_gc::{
    ExecutionContext, GarbageCollector, HeapRef, IS_REFERENCE_BIT, ObjectHeader, ShadowFrame,
    TYPE_ID_BOOLEAN_ARRAY, TYPE_ID_BYTE_ARRAY, TYPE_ID_CHAR_ARRAY, TYPE_ID_DOUBLE_ARRAY,
    TYPE_ID_FLOAT_ARRAY, TYPE_ID_INT_ARRAY, TYPE_ID_LONG_ARRAY, TYPE_ID_SHORT_ARRAY,
};
use ristretto_jit::fast::{
    AllocIc, CallIc, FAST_INVOKE_INTERFACE, FAST_INVOKE_SPECIAL, FAST_INVOKE_STATIC,
    FAST_INVOKE_VIRTUAL, FastFieldKind, FastFunction, FastIcTable, FastJitContext, FastShadowFrame,
    FastValueKind, FieldIc, FlatHeapAbi, StaticIc, TypeCheckIc, symbols,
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

/// Returns the flat Immix heap geometry constants for [`ristretto_jit::fast::FastCompiler`].
#[must_use]
pub(crate) const fn flat_heap_abi() -> FlatHeapAbi {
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
        arena_always_contiguous: cfg!(all(unix, target_pointer_width = "64", not(miri))),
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
            jit_fast_alloc_object_slow as *const u8,
        ),
        (symbols::NEWARRAY_SLOW, jit_fast_newarray_slow as *const u8),
        (
            symbols::ANEWARRAY_SLOW,
            jit_fast_anewarray_slow as *const u8,
        ),
        (
            symbols::MULTIANEWARRAY_SLOW,
            jit_fast_multianewarray_slow as *const u8,
        ),
        (symbols::GETFIELD_SLOW, jit_fast_getfield_slow as *const u8),
        (symbols::PUTFIELD_SLOW, jit_fast_putfield_slow as *const u8),
        (
            symbols::GETSTATIC_SLOW,
            jit_fast_getstatic_slow as *const u8,
        ),
        (
            symbols::PUTSTATIC_SLOW,
            jit_fast_putstatic_slow as *const u8,
        ),
        (symbols::AASTORE_SLOW, jit_fast_aastore_slow as *const u8),
        (
            symbols::CHECKCAST_SLOW,
            jit_fast_checkcast_slow as *const u8,
        ),
        (
            symbols::INSTANCEOF_SLOW,
            jit_fast_instanceof_slow as *const u8,
        ),
        (symbols::LDC_SLOW, jit_fast_ldc_slow as *const u8),
        (symbols::INVOKE_SLOW, jit_fast_invoke_slow as *const u8),
        (symbols::THROW_NPE, jit_fast_throw_npe as *const u8),
        (symbols::THROW_AIOOBE, jit_fast_throw_aioobe as *const u8),
        (symbols::THROW_ARITH, jit_fast_throw_arith as *const u8),
        (
            symbols::THROW_STACK_OVERFLOW,
            jit_fast_throw_stack_overflow as *const u8,
        ),
        (symbols::ATHROW, jit_fast_athrow as *const u8),
        (
            symbols::EXCEPTION_MATCHES,
            jit_fast_exception_matches as *const u8,
        ),
        (
            symbols::TAKE_EXCEPTION,
            jit_fast_take_exception as *const u8,
        ),
        (symbols::NANO_TIME, jit_fast_nano_time as *const u8),
    ]
}

/// Lazily populates [`FastVectorTypeIds`] from already-loaded `jdk.incubator.vector` and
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
    };

    // Keep TLAB flushed and restore any enclosing outer `ShadowFrame` chain on exit even if unwinding occurs.
    let raw_ret = {
        struct SyncOutGuard<'a, 'b> {
            jit_ctx: &'a mut FastJitContext,
            gc_ctx: &'b ExecutionContext,
            prev_shadow_frame_top: *const ShadowFrame,
        }
        impl Drop for SyncOutGuard<'_, '_> {
            fn drop(&mut self) {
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
        // SAFETY: `ctx_ptr` is initialized, `parameters` keep all object args rooted across the
        // call, and `guard` flushes TLAB state back into `gc_ctx` on return.
        unsafe { function.call_raw(ctx_ptr, &raw_args) }
    };

    // Wrap any returned HeapRef BEFORE dropping `parameters` or checking further!
    let return_val = if jit_ctx.pending_exception == 0 {
        decode_return_value(gc, function.return_kind(), raw_ret)
    } else {
        None
    };

    if jit_ctx.pending_exception != 0 {
        if let Some(host_err) = vm_ctx.pending_host_error.take() {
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
    let _stack_sync = FastStackSyncGuard::enter(jit_ctx, vm_ctx);
    tlab_sync_out(jit_ctx, vm_ctx);
    let gc_ctx = vm_ctx.gc_ctx;
    let out = gc_ctx.detach_while(|| {
        tokio::task::block_in_place(|| {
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

type SyncedFastFrame = (Arc<Class>, Arc<ristretto_classloader::Method>, usize);

fn expand_inline_frames(sf: &FastShadowFrame) -> (usize, Vec<SyncedFastFrame>) {
    let cur_bci = sf.current_bci as usize;
    if sf.inline_frame_id == 0 || sf.ic_table_ptr == 0 {
        return (cur_bci, Vec::new());
    }
    // SAFETY: `ic_table_ptr` points to the pinned `FastIcTable` owned by the active `FastFunction`.
    let ic_table = unsafe { &*(sf.ic_table_ptr as *const FastIcTable) };
    let mut chain = Vec::new();
    let mut id = sf.inline_frame_id;
    let mut depth = 0usize;
    while id != 0 && depth < 16 {
        let Some(entry) = ic_table.inline_frames.get((id - 1) as usize) else {
            break;
        };
        chain.push(*entry);
        id = entry.parent;
        depth += 1;
    }
    chain.reverse();
    let Some(first) = chain.first() else {
        return (cur_bci, Vec::new());
    };
    let outer_bci = first.caller_bci as usize;
    let mut frames = Vec::with_capacity(chain.len());
    for (i, entry) in chain.iter().enumerate() {
        if entry.class_ptr == 0 || entry.method_ptr == 0 {
            continue;
        }
        let next_bci = chain
            .get(i + 1)
            .map_or(cur_bci, |child| child.caller_bci as usize);
        // SAFETY: `class_ptr` is retained in `ic_table.owners`.
        let class = unsafe { arc_owner_from_ptr(entry.class_ptr as *const u8) }
            .class
            .clone();
        // SAFETY: `method_ptr` is retained in `ic_table.owners`.
        let method = unsafe { arc_method_from_ptr(entry.method_ptr) };
        frames.push((class, method, next_bci));
    }
    (outer_bci, frames)
}

/// RAII guard mirroring active direct-JIT and inlined `FastShadowFrame`s onto `thread.stack`
/// for the duration of an async VM slow-path call, popping them cleanly on drop.
struct FastStackSyncGuard<'a> {
    thread: &'a Thread,
    pushed: usize,
}

impl<'a> FastStackSyncGuard<'a> {
    fn enter(jit_ctx: &FastJitContext, vm_ctx: &FastVmContext<'a>) -> Self {
        let mut raw_frames: Vec<&FastShadowFrame> = Vec::new();
        let mut cur = jit_ctx.shadow_frame_top;
        let cap = (ristretto_jit::fast::MAX_FAST_CALL_DEPTH as usize) + 64;
        while !cur.is_null() && cur != vm_ctx.entry_shadow_frame_top && raw_frames.len() < cap {
            // SAFETY: every node between `shadow_frame_top` and `entry_shadow_frame_top` is a
            // live stack-allocated `FastShadowFrame` on this thread's native call stack.
            let sf = unsafe { &*cur.cast::<FastShadowFrame>() };
            raw_frames.push(sf);
            cur = sf.prev;
        }
        raw_frames.reverse();

        let mut entry_bci: Option<usize> = None;
        let mut extra_frames: Vec<(Arc<Class>, Arc<ristretto_classloader::Method>, usize)> =
            Vec::new();
        for (idx, sf) in raw_frames.into_iter().enumerate() {
            if sf.class_ptr == 0 || sf.method_ptr == 0 {
                continue;
            }
            let (outer_bci, inlined) = expand_inline_frames(sf);
            if idx == 0 {
                entry_bci = Some(outer_bci);
            } else {
                // SAFETY: `class_ptr` is retained in `FastIcTable` for the lifetime of the active `FastFunction`.
                let class = unsafe { arc_owner_from_ptr(sf.class_ptr as *const u8) }
                    .class
                    .clone();
                // SAFETY: `method_ptr` is retained in `FastIcTable` for the lifetime of the active `FastFunction`.
                let method = unsafe { arc_method_from_ptr(sf.method_ptr) };
                extra_frames.push((class, method, outer_bci));
            }
            extra_frames.extend(inlined);
        }

        let pushed = vm_ctx
            .thread
            .sync_fast_shadow_frames(entry_bci, &extra_frames);
        Self {
            thread: vm_ctx.thread,
            pushed,
        }
    }
}

impl Drop for FastStackSyncGuard<'_> {
    fn drop(&mut self) {
        self.thread.unsync_fast_shadow_frames(self.pushed);
    }
}

/// Converts a VM error into a rooted Java throwable and installs it in `jit_ctx.pending_exception`.
fn record_error(
    jit_ctx: &mut FastJitContext,
    vm_ctx: &mut FastVmContext<'_>,
    bci: i32,
    err: crate::Error,
) {
    if matches!(
        err,
        crate::Error::Exit(_)
            | crate::Error::ContinuationYield
            | crate::Error::ContinuationPreempt { .. }
    ) {
        jit_ctx.pending_exception = FastJitContext::HOST_ERROR_SENTINEL;
        vm_ctx.pending_exception_root = None;
        vm_ctx.pending_host_error = Some(err);
        return;
    }
    // Only set the entry frame PC directly if no FastShadowFrame has been linked yet (e.g. early
    // prologue failure); otherwise `FastStackSyncGuard` inside `run_async_gc_safe` syncs exact
    // PCs for the entire direct-JIT and inlined call chain.
    if jit_ctx.shadow_frame_top == vm_ctx.entry_shadow_frame_top {
        let raw_bci = usize::try_from(bci & 0x1FFF_FFFF).unwrap_or(0);
        if let Ok(frame) = vm_ctx.thread.current_frame() {
            frame.set_program_counter(raw_bci);
        }
    }
    let thread = vm_ctx.thread.clone();
    let throwable_res = run_async_gc_safe(jit_ctx, vm_ctx, async move {
        let _reserve = thread.stack_overflow_reserve();
        convert_error_to_throwable(&thread, err).await
    });
    match throwable_res {
        Ok(Value::Object(Some(obj))) => {
            jit_ctx.pending_exception = obj.header_ptr() as usize as u64;
            vm_ctx.pending_exception_root = Some(obj);
            vm_ctx.pending_host_error = None;
        }
        Ok(_) => {
            jit_ctx.pending_exception = FastJitContext::HOST_ERROR_SENTINEL;
            vm_ctx.pending_exception_root = None;
            vm_ctx.pending_host_error = Some(InternalError(
                "throwable conversion returned non-object".to_owned(),
            ));
        }
        Err(host_err) => {
            jit_ctx.pending_exception = FastJitContext::HOST_ERROR_SENTINEL;
            vm_ctx.pending_exception_root = None;
            vm_ctx.pending_host_error = Some(host_err);
        }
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
// Cold `extern "C"` Runtime Helpers
// ---------------------------------------------------------------------------

extern "C" fn jit_fast_nano_time() -> i64 {
    ristretto_gc::clock::monotonic_time_ns()
        .unwrap_or(0)
        .cast_signed()
}

extern "C" fn jit_fast_safepoint_poll(ctx: *mut FastJitContext) {
    guard_ffi(
        ctx,
        "jit_fast_safepoint_poll",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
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

#[expect(
    clippy::too_many_lines,
    reason = "FFI slow path handles IC resolution, initialization, TLAB refill, and LOS allocation inline"
)]
extern "C" fn jit_fast_alloc_object_slow(
    ctx: *mut FastJitContext,
    bci: i32,
    class_ptr: *const u8,
    cp_idx: i32,
    ic_ptr: *const AllocIc,
    ic_table_ptr: *const FastIcTable,
) -> i64 {
    guard_ffi(
        ctx,
        "jit_fast_alloc_object_slow",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            // SAFETY: `ic_ptr` points to a pinned `AllocIc` owned by the compiled function's IC table.
            let ic = unsafe { &*ic_ptr };
            let state = ic.state.load(Ordering::Acquire);

            // Fast synchronous TLAB refill when IC is already resolved!
            if state == AllocIc::READY {
                let type_id = ic.type_id.load(Ordering::Relaxed);
                let size = ic.alloc_size.load(Ordering::Relaxed) as usize;
                let extra = u64::from(ic.extra_flags.load(Ordering::Relaxed));
                match vm_ctx.gc_ctx.jit_alloc_flat_slow(
                    jit_ctx.tlab_cursor,
                    jit_ctx.tlab_span_start,
                    jit_ctx.local_alloc_objects,
                    jit_ctx.shadow_frame_top.cast(),
                    size,
                    type_id,
                    0,
                    extra,
                ) {
                    Ok((href, cur, lim, mw)) => {
                        jit_ctx.tlab_cursor = cur;
                        jit_ctx.tlab_limit = lim;
                        jit_ctx.tlab_span_start = cur;
                        jit_ctx.alloc_mark_word = mw;
                        jit_ctx.local_alloc_objects = 0;
                        return href.0 as usize as i64;
                    }
                    Err(err) => {
                        record_error(jit_ctx, vm_ctx, bci, err.into());
                        return 0;
                    }
                }
            }

            // First-time resolution & initialization (or `Reference` subclass / large instance).
            // SAFETY: `class_ptr` is an `Arc<CompiledClassOwner>` pointer retained by the compiled function's IC table.
            let owner = unsafe { arc_owner_from_ptr(class_ptr) };
            let caller_class = owner.class.clone();
            let caller_cf = owner.class_file.clone();
            // SAFETY: `ic_table_ptr` points to the compiled function's pinned `FastIcTable`.
            let ic_table = unsafe { &*ic_table_ptr };
            let thread = vm_ctx.thread.clone();
            let gc = vm_ctx.gc.clone();
            let res = run_async_gc_safe(jit_ctx, vm_ctx, async move {
                let cp_index = u16::try_from(cp_idx)?;
                let class_name = caller_cf.constant_pool.try_get_class(cp_index)?;
                let target = resolve_symbolic_class(&thread, &caller_class, class_name).await?;
                check_new_target(&target)?;
                if !target.is_initialized()? {
                    thread.initialize_class(&target).await?;
                }
                let type_id = target.gc_type_id(&gc)?;
                let layout = target.instance_layout()?;
                let size = layout.instance_size as usize;
                let extra = if layout.reference_kind.is_some() {
                    IS_REFERENCE_BIT
                } else {
                    0
                };
                Ok::<_, crate::Error>((target, type_id, size, extra))
            });

            let (target, type_id, size, extra) = match res {
                Ok(tuple) => tuple,
                Err(err) => {
                    record_error(jit_ctx, vm_ctx, bci, err);
                    return 0;
                }
            };

            if state == AllocIc::UNRESOLVED {
                ic_table.retain_owner(target);
                ic.type_id.store(type_id, Ordering::Relaxed);
                ic.alloc_size.store(size as u32, Ordering::Relaxed);
                ic.extra_flags.store(extra as u32, Ordering::Relaxed);
                let next_state = if extra == 0 && size <= ristretto_gc::arena::MAX_IMMIX_OBJECT_SIZE
                {
                    AllocIc::READY
                } else {
                    AllocIc::ALWAYS_SLOW
                };
                ic.state.store(next_state, Ordering::Release);
            }

            match vm_ctx.gc_ctx.jit_alloc_flat_slow(
                jit_ctx.tlab_cursor,
                jit_ctx.tlab_span_start,
                jit_ctx.local_alloc_objects,
                jit_ctx.shadow_frame_top.cast(),
                size,
                type_id,
                0,
                extra,
            ) {
                Ok((href, cur, lim, mw)) => {
                    jit_ctx.tlab_cursor = cur;
                    jit_ctx.tlab_limit = lim;
                    jit_ctx.tlab_span_start = cur;
                    jit_ctx.alloc_mark_word = mw;
                    jit_ctx.local_alloc_objects = 0;
                    href.0 as usize as i64
                }
                Err(err) => {
                    record_error(jit_ctx, vm_ctx, bci, err.into());
                    0
                }
            }
        }),
    )
}

extern "C" fn jit_fast_newarray_slow(
    ctx: *mut FastJitContext,
    bci: i32,
    atype_code: i32,
    count: i32,
) -> i64 {
    guard_ffi(
        ctx,
        "jit_fast_newarray_slow",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            if count < 0 {
                record_error(
                    jit_ctx,
                    vm_ctx,
                    bci,
                    NegativeArraySizeException(count.to_string()).into(),
                );
                return 0;
            }
            let base_type = match atype_code {
                4 => BaseType::Boolean,
                5 => BaseType::Char,
                6 => BaseType::Float,
                7 => BaseType::Double,
                8 => BaseType::Byte,
                9 => BaseType::Short,
                10 => BaseType::Int,
                11 => BaseType::Long,
                _ => {
                    record_error(
                        jit_ctx,
                        vm_ctx,
                        bci,
                        InternalError(format!("invalid newarray atype {atype_code}")),
                    );
                    return 0;
                }
            };
            let (type_id, elem_size) = primitive_array_type_info(&base_type);
            let len = count as usize;
            let (total_size, aux) = match flat_array_alloc_size(len, elem_size) {
                Ok(v) => v,
                Err(err) => {
                    record_error(jit_ctx, vm_ctx, bci, err.into());
                    return 0;
                }
            };
            if let Some(los_res) = vm_ctx
                .gc_ctx
                .jit_try_alloc_los_flat(total_size, type_id, aux, 0)
            {
                return match los_res {
                    Ok((href, mw)) => {
                        jit_ctx.alloc_mark_word = mw;
                        href.0 as usize as i64
                    }
                    Err(err) => {
                        record_error(jit_ctx, vm_ctx, bci, err.into());
                        0
                    }
                };
            }
            match vm_ctx.gc_ctx.jit_alloc_flat_slow(
                jit_ctx.tlab_cursor,
                jit_ctx.tlab_span_start,
                jit_ctx.local_alloc_objects,
                jit_ctx.shadow_frame_top.cast(),
                total_size,
                type_id,
                aux,
                0,
            ) {
                Ok((href, cur, lim, mw)) => {
                    jit_ctx.tlab_cursor = cur;
                    jit_ctx.tlab_limit = lim;
                    jit_ctx.tlab_span_start = cur;
                    jit_ctx.alloc_mark_word = mw;
                    jit_ctx.local_alloc_objects = 0;
                    href.0 as usize as i64
                }
                Err(err) => {
                    record_error(jit_ctx, vm_ctx, bci, err.into());
                    0
                }
            }
        }),
    )
}

extern "C" fn jit_fast_anewarray_slow(
    ctx: *mut FastJitContext,
    bci: i32,
    class_ptr: *const u8,
    cp_idx: i32,
    count: i32,
    ic_ptr: *const AllocIc,
    ic_table_ptr: *const FastIcTable,
) -> i64 {
    guard_ffi(
        ctx,
        "jit_fast_anewarray_slow",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            // SAFETY: `ic_ptr` points to a pinned `AllocIc` owned by the compiled function's IC table.
            let ic = unsafe { &*ic_ptr };
            let mut type_id = if ic.state.load(Ordering::Acquire) == AllocIc::READY {
                ic.type_id.load(Ordering::Relaxed)
            } else {
                0
            };

            // Resolve array class FIRST (JVMS: resolution errors precede NegativeArraySizeException?
            // Actually JVMS §6.5.anewarray resolves class or checks count; resolving first populates IC).
            if type_id == 0 {
                // SAFETY: `class_ptr` is an `Arc<CompiledClassOwner>` pointer retained by the compiled function's IC table.
                let owner = unsafe { arc_owner_from_ptr(class_ptr) };
                let caller_class = owner.class.clone();
                let caller_cf = owner.class_file.clone();
                // SAFETY: `ic_table_ptr` points to the compiled function's pinned `FastIcTable`.
                let ic_table = unsafe { &*ic_table_ptr };
                let thread = vm_ctx.thread.clone();
                let gc = vm_ctx.gc.clone();
                let res = run_async_gc_safe(jit_ctx, vm_ctx, async move {
                    let cp_index = u16::try_from(cp_idx)?;
                    let class_name = caller_cf.constant_pool.try_get_class(cp_index)?;
                    let component =
                        resolve_symbolic_class(&thread, &caller_class, class_name).await?;
                    let array_class = thread.array_class(&component, 1).await?;
                    let tid = array_class.gc_type_id(&gc)?;
                    Ok::<_, crate::Error>((array_class, tid))
                });
                match res {
                    Ok((array_class, tid)) => {
                        ic_table.retain_owner(array_class);
                        ic.type_id.store(tid, Ordering::Relaxed);
                        ic.state.store(AllocIc::READY, Ordering::Release);
                        type_id = tid;
                    }
                    Err(err) => {
                        record_error(jit_ctx, vm_ctx, bci, err);
                        return 0;
                    }
                }
            }

            if count < 0 {
                record_error(
                    jit_ctx,
                    vm_ctx,
                    bci,
                    NegativeArraySizeException(count.to_string()).into(),
                );
                return 0;
            }
            let (total_size, aux) =
                match flat_array_alloc_size(count as usize, size_of::<HeapRef>()) {
                    Ok(v) => v,
                    Err(err) => {
                        record_error(jit_ctx, vm_ctx, bci, err.into());
                        return 0;
                    }
                };
            if let Some(los_res) = vm_ctx
                .gc_ctx
                .jit_try_alloc_los_flat(total_size, type_id, aux, 0)
            {
                return match los_res {
                    Ok((href, mw)) => {
                        jit_ctx.alloc_mark_word = mw;
                        href.0 as usize as i64
                    }
                    Err(err) => {
                        record_error(jit_ctx, vm_ctx, bci, err.into());
                        0
                    }
                };
            }
            match vm_ctx.gc_ctx.jit_alloc_flat_slow(
                jit_ctx.tlab_cursor,
                jit_ctx.tlab_span_start,
                jit_ctx.local_alloc_objects,
                jit_ctx.shadow_frame_top.cast(),
                total_size,
                type_id,
                aux,
                0,
            ) {
                Ok((href, cur, lim, mw)) => {
                    jit_ctx.tlab_cursor = cur;
                    jit_ctx.tlab_limit = lim;
                    jit_ctx.tlab_span_start = cur;
                    jit_ctx.alloc_mark_word = mw;
                    jit_ctx.local_alloc_objects = 0;
                    href.0 as usize as i64
                }
                Err(err) => {
                    record_error(jit_ctx, vm_ctx, bci, err.into());
                    0
                }
            }
        }),
    )
}

extern "C" fn jit_fast_multianewarray_slow(
    ctx: *mut FastJitContext,
    bci: i32,
    class_ptr: *const u8,
    cp_idx: i32,
    dims_ptr: *const i32,
    dims_len: i32,
) -> i64 {
    guard_ffi(
        ctx,
        "jit_fast_multianewarray_slow",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            // SAFETY: JIT stack-allocates `dims_len` initialized `i32` counts live for this copy.
            let dims = unsafe { std::slice::from_raw_parts(dims_ptr, dims_len as usize) }.to_vec();
            // SAFETY: `class_ptr` is an `Arc<CompiledClassOwner>` pointer retained by the compiled function's IC table.
            let owner = unsafe { arc_owner_from_ptr(class_ptr) };
            let caller_class = owner.class.clone();
            let caller_cf = owner.class_file.clone();
            let thread = vm_ctx.thread.clone();
            let res = run_async_gc_safe(jit_ctx, vm_ctx, async move {
                let cp_index = u16::try_from(cp_idx)?;
                let class_name = caller_cf.constant_pool.try_get_class(cp_index)?;
                let array_class =
                    resolve_symbolic_class(&thread, &caller_class, class_name).await?;
                let mut sizes = Vec::with_capacity(dims.len());
                for d in dims {
                    if d < 0 {
                        return Err(NegativeArraySizeException(d.to_string()).into());
                    }
                    sizes.push(d as usize);
                }
                create_multidimensional_array(&thread, array_class, &sizes, 0).await
            });
            match res {
                Ok(Value::Object(Some(obj))) => obj.header_ptr() as usize as i64,
                Ok(_) => 0,
                Err(err) => {
                    record_error(jit_ctx, vm_ctx, bci, err);
                    0
                }
            }
        }),
    )
}

extern "C" fn jit_fast_getfield_slow(
    ctx: *mut FastJitContext,
    bci: i32,
    class_ptr: *const u8,
    cp_idx: i32,
    obj: i64,
    ic_ptr: *const FieldIc,
    ic_table_ptr: *const FastIcTable,
) -> i64 {
    guard_ffi(
        ctx,
        "jit_fast_getfield_slow",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            // SAFETY: `class_ptr` is an `Arc<CompiledClassOwner>` pointer retained by the compiled function's IC table.
            let owner = unsafe { arc_owner_from_ptr(class_ptr) };
            let caller_class = owner.class.clone();
            let caller_cf = owner.class_file.clone();
            // SAFETY: `ic_ptr` points to a pinned `FieldIc` owned by the compiled function's IC table.
            let ic = unsafe { &*ic_ptr };
            // SAFETY: `ic_table_ptr` points to the compiled function's pinned `FastIcTable`.
            let ic_table = unsafe { &*ic_table_ptr };
            let thread = vm_ctx.thread.clone();
            let gc = vm_ctx.gc.clone();
            let obj_rooted =
                GcObject::from_heap_ref_rooted(&gc, HeapRef(obj as usize as *mut ObjectHeader));

            let res = run_async_gc_safe(jit_ctx, vm_ctx, async move {
                let cp_index = u16::try_from(cp_idx)?;
                let vm = thread.vm()?;
                let field_refs = vm
                    .field_ref_cache()
                    .for_class_file(&caller_class, Some(&caller_cf));
                let entry = field_refs.get(cp_index).ok_or(
                    ristretto_classfile::Error::InvalidConstantPoolIndex(cp_index),
                )?;
                let resolved = crate::field_ref_cache::resolve_field_reference_in_class_file(
                    &thread,
                    &caller_class,
                    &caller_cf,
                    entry,
                    cp_index,
                )
                .await?;
                resolved.check_kind(false)?;
                let Some(owner) = obj_rooted else {
                    return Err(NullPointerException(None).into());
                };
                let guard = owner.as_reference()?;
                let FlatReference::Object(view) = &guard else {
                    return Err(InternalError("getfield: expected object".to_owned()));
                };
                let val = resolved.get(view)?;
                Ok::<_, crate::Error>((resolved, val))
            });

            let (resolved, val) = match res {
                Ok(pair) => pair,
                Err(err) => {
                    record_error(jit_ctx, vm_ctx, bci, err);
                    return 0;
                }
            };

            if ic.state.load(Ordering::Acquire) == FieldIc::UNRESOLVED
                && let Some((byte_offset, kind, is_volatile, is_referent)) =
                    resolved.raw_instance_layout()
            {
                if !resolved.has_protected_receiver() && !is_referent {
                    ic_table.retain_owner(resolved.declaring_class.clone());
                    ic.byte_offset.store(byte_offset, Ordering::Relaxed);
                    ic.field_kind
                        .store(flat_kind_to_fast(kind) as u32, Ordering::Relaxed);
                    let st = if is_volatile {
                        FieldIc::READY_VOLATILE
                    } else {
                        FieldIc::READY
                    };
                    ic.state.store(st, Ordering::Release);
                } else {
                    ic.state.store(FieldIc::ALWAYS_SLOW, Ordering::Release);
                }
            }

            encode_opt_value(Some(val), Some(resolved.field_type())) as i64
        }),
    )
}

extern "C" fn jit_fast_putfield_slow(
    ctx: *mut FastJitContext,
    bci: i32,
    class_ptr: *const u8,
    cp_idx: i32,
    obj: i64,
    val_bits: i64,
    ic_ptr: *const FieldIc,
    ic_table_ptr: *const FastIcTable,
) {
    guard_ffi(
        ctx,
        "jit_fast_putfield_slow",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            // SAFETY: `class_ptr` is an `Arc<CompiledClassOwner>` pointer retained by the compiled function's IC table.
            let owner = unsafe { arc_owner_from_ptr(class_ptr) };
            let caller_class = owner.class.clone();
            let caller_cf = owner.class_file.clone();
            // SAFETY: `ic_ptr` points to a pinned `FieldIc` owned by the compiled function's IC table.
            let ic = unsafe { &*ic_ptr };
            // SAFETY: `ic_table_ptr` points to the compiled function's pinned `FastIcTable`.
            let ic_table = unsafe { &*ic_table_ptr };
            let thread = vm_ctx.thread.clone();
            let gc = vm_ctx.gc.clone();
            let method_hint = if (bci & (1 << 30)) != 0 {
                Some("<init>")
            } else if (bci & (1 << 29)) != 0 {
                Some("<clinit>")
            } else {
                Some("")
            };
            let obj_rooted =
                GcObject::from_heap_ref_rooted(&gc, HeapRef(obj as usize as *mut ObjectHeader));

            let res = run_async_gc_safe(jit_ctx, vm_ctx, async move {
                let cp_index = u16::try_from(cp_idx)?;
                let vm = thread.vm()?;
                let field_refs = vm
                    .field_ref_cache()
                    .for_class_file(&caller_class, Some(&caller_cf));
                let entry = field_refs.get(cp_index).ok_or(
                    ristretto_classfile::Error::InvalidConstantPoolIndex(cp_index),
                )?;
                let resolved = crate::field_ref_cache::resolve_field_reference_in_class_file(
                    &thread,
                    &caller_class,
                    &caller_cf,
                    entry,
                    cp_index,
                )
                .await?;
                resolved.check_kind(false)?;
                resolved.check_write_from(&caller_class, method_hint)?;
                let Some(owner) = obj_rooted else {
                    return Err(NullPointerException(None).into());
                };
                let value = decode_field_bits(&gc, resolved.field_type(), val_bits);
                let mut guard = owner.as_reference_mut()?;
                resolved.put(&mut guard, value)?;
                Ok::<_, crate::Error>(resolved)
            });

            let resolved = match res {
                Ok(r) => r,
                Err(err) => {
                    record_error(jit_ctx, vm_ctx, bci, err);
                    return;
                }
            };

            if ic.state.load(Ordering::Acquire) == FieldIc::UNRESOLVED
                && let Some((byte_offset, kind, is_volatile, is_referent)) =
                    resolved.raw_instance_layout()
            {
                if !resolved.has_protected_receiver() && !is_referent {
                    ic_table.retain_owner(resolved.declaring_class.clone());
                    ic.byte_offset.store(byte_offset, Ordering::Relaxed);
                    ic.field_kind
                        .store(flat_kind_to_fast(kind) as u32, Ordering::Relaxed);
                    let st = if is_volatile {
                        FieldIc::READY_VOLATILE
                    } else {
                        FieldIc::READY
                    };
                    ic.state.store(st, Ordering::Release);
                } else {
                    ic.state.store(FieldIc::ALWAYS_SLOW, Ordering::Release);
                }
            }
        }),
    );
}

extern "C" fn jit_fast_getstatic_slow(
    ctx: *mut FastJitContext,
    bci: i32,
    class_ptr: *const u8,
    cp_idx: i32,
    ic_ptr: *const StaticIc,
    ic_table_ptr: *const FastIcTable,
) -> i64 {
    guard_ffi(
        ctx,
        "jit_fast_getstatic_slow",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            // SAFETY: `class_ptr` is an `Arc<CompiledClassOwner>` pointer retained by the compiled function's IC table.
            let owner = unsafe { arc_owner_from_ptr(class_ptr) };
            let caller_class = owner.class.clone();
            let caller_cf = owner.class_file.clone();
            // SAFETY: `ic_ptr` points to a pinned `StaticIc` owned by the compiled function's IC table.
            let ic = unsafe { &*ic_ptr };
            // SAFETY: `ic_table_ptr` points to the compiled function's pinned `FastIcTable`.
            let ic_table = unsafe { &*ic_table_ptr };
            let thread = vm_ctx.thread.clone();

            let res = run_async_gc_safe(jit_ctx, vm_ctx, async move {
                let cp_index = u16::try_from(cp_idx)?;
                let vm = thread.vm()?;
                let field_refs = vm
                    .field_ref_cache()
                    .for_class_file(&caller_class, Some(&caller_cf));
                let entry = field_refs.get(cp_index).ok_or(
                    ristretto_classfile::Error::InvalidConstantPoolIndex(cp_index),
                )?;
                let resolved = crate::field_ref_cache::resolve_field_reference_in_class_file(
                    &thread,
                    &caller_class,
                    &caller_cf,
                    entry,
                    cp_index,
                )
                .await?;
                resolved.check_kind(true)?;
                if !resolved.declaring_class.is_initialized()? {
                    thread.initialize_class(&resolved.declaring_class).await?;
                }
                let val = resolved.get_static()?;
                Ok::<_, crate::Error>((resolved, val))
            });

            let (resolved, val) = match res {
                Ok(pair) => pair,
                Err(err) => {
                    record_error(jit_ctx, vm_ctx, bci, err);
                    return 0;
                }
            };

            if ic.state.load(Ordering::Acquire) == StaticIc::UNRESOLVED
                && matches!(resolved.declaring_class.is_initialized(), Ok(true))
                && let Some(storage) = resolved.static_storage_arc()
            {
                let cell_ptr = storage.raw_cell_ptr() as usize;
                ic_table.retain_owner(storage);
                ic_table.retain_owner(resolved.declaring_class.clone());
                ic.volatile
                    .store(u32::from(resolved.is_volatile()), Ordering::Relaxed);
                ic.cell_ptr.store(cell_ptr, Ordering::Relaxed);
                ic.state.store(StaticIc::READY, Ordering::Release);
            }

            encode_opt_value(Some(val), Some(resolved.field_type())) as i64
        }),
    )
}

extern "C" fn jit_fast_putstatic_slow(
    ctx: *mut FastJitContext,
    bci: i32,
    class_ptr: *const u8,
    cp_idx: i32,
    val_bits: i64,
    ic_ptr: *const StaticIc,
    ic_table_ptr: *const FastIcTable,
) {
    guard_ffi(
        ctx,
        "jit_fast_putstatic_slow",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            // SAFETY: `class_ptr` is an `Arc<CompiledClassOwner>` pointer retained by the compiled function's IC table.
            let owner = unsafe { arc_owner_from_ptr(class_ptr) };
            let caller_class = owner.class.clone();
            let caller_cf = owner.class_file.clone();
            // SAFETY: `ic_ptr` points to a pinned `StaticIc` owned by the compiled function's IC table.
            let ic = unsafe { &*ic_ptr };
            // SAFETY: `ic_table_ptr` points to the compiled function's pinned `FastIcTable`.
            let ic_table = unsafe { &*ic_table_ptr };
            let thread = vm_ctx.thread.clone();
            let gc = vm_ctx.gc.clone();
            let method_hint = if (bci & (1 << 30)) != 0 {
                Some("<init>")
            } else if (bci & (1 << 29)) != 0 {
                Some("<clinit>")
            } else {
                Some("")
            };

            let res = run_async_gc_safe(jit_ctx, vm_ctx, async move {
                let cp_index = u16::try_from(cp_idx)?;
                let vm = thread.vm()?;
                let field_refs = vm
                    .field_ref_cache()
                    .for_class_file(&caller_class, Some(&caller_cf));
                let entry = field_refs.get(cp_index).ok_or(
                    ristretto_classfile::Error::InvalidConstantPoolIndex(cp_index),
                )?;
                let resolved = crate::field_ref_cache::resolve_field_reference_in_class_file(
                    &thread,
                    &caller_class,
                    &caller_cf,
                    entry,
                    cp_index,
                )
                .await?;
                resolved.check_kind(true)?;
                resolved.check_write_from(&caller_class, method_hint)?;
                if !resolved.declaring_class.is_initialized()? {
                    thread.initialize_class(&resolved.declaring_class).await?;
                }
                let value = decode_field_bits(&gc, resolved.field_type(), val_bits);
                resolved.put_static(value)?;
                Ok::<_, crate::Error>(resolved)
            });

            let resolved = match res {
                Ok(r) => r,
                Err(err) => {
                    record_error(jit_ctx, vm_ctx, bci, err);
                    return;
                }
            };

            if ic.state.load(Ordering::Acquire) == StaticIc::UNRESOLVED
                && matches!(resolved.declaring_class.is_initialized(), Ok(true))
                && let Some(storage) = resolved.static_storage_arc()
            {
                let cell_ptr = storage.raw_cell_ptr() as usize;
                ic_table.retain_owner(storage);
                ic_table.retain_owner(resolved.declaring_class.clone());
                ic.volatile
                    .store(u32::from(resolved.is_volatile()), Ordering::Relaxed);
                ic.cell_ptr.store(cell_ptr, Ordering::Relaxed);
                ic.state.store(StaticIc::READY, Ordering::Release);
            }
        }),
    );
}

extern "C" fn jit_fast_aastore_slow(
    ctx: *mut FastJitContext,
    bci: i32,
    arr: i64,
    index: i32,
    val: i64,
) {
    guard_ffi(
        ctx,
        "jit_fast_aastore_slow",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            let gc = vm_ctx.gc.clone();
            let Some(arr_obj) =
                GcObject::from_heap_ref_rooted(&gc, HeapRef(arr as usize as *mut ObjectHeader))
            else {
                record_error(jit_ctx, vm_ctx, bci, NullPointerException(None).into());
                return;
            };
            let val_obj =
                GcObject::from_heap_ref_rooted(&gc, HeapRef(val as usize as *mut ObjectHeader));
            let thread = vm_ctx.thread.clone();
            let res = run_async_gc_safe(jit_ctx, vm_ctx, async move {
                store_reference_array(&thread, &arr_obj, index, val_obj).await
            });
            if let Err(err) = res {
                record_error(jit_ctx, vm_ctx, bci, err);
            }
        }),
    );
}

extern "C" fn jit_fast_checkcast_slow(
    ctx: *mut FastJitContext,
    bci: i32,
    class_ptr: *const u8,
    cp_idx: i32,
    obj: i64,
    ic_ptr: *const TypeCheckIc,
    ic_table_ptr: *const FastIcTable,
) {
    guard_ffi(
        ctx,
        "jit_fast_checkcast_slow",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            let gc = vm_ctx.gc.clone();
            let Some(obj_rooted) =
                GcObject::from_heap_ref_rooted(&gc, HeapRef(obj as usize as *mut ObjectHeader))
            else {
                return;
            };
            // SAFETY: `class_ptr` is an `Arc<CompiledClassOwner>` pointer retained by the compiled function's IC table.
            let owner = unsafe { arc_owner_from_ptr(class_ptr) };
            let caller_class = owner.class.clone();
            let caller_cf = owner.class_file.clone();
            // SAFETY: `ic_ptr` points to a pinned `TypeCheckIc` owned by the compiled function's IC table.
            let ic = unsafe { &*ic_ptr };
            // SAFETY: `ic_table_ptr` points to the compiled function's pinned `FastIcTable`.
            let ic_table = unsafe { &*ic_table_ptr };
            let thread = vm_ctx.thread.clone();
            let res = run_async_gc_safe(jit_ctx, vm_ctx, async move {
                let cp_index = u16::try_from(cp_idx)?;
                let class_name = caller_cf.constant_pool.try_get_class(cp_index)?;
                let target = resolve_symbolic_class(&thread, &caller_class, class_name).await?;
                populate_type_check_ic(ic, ic_table, &target, &gc);
                if !is_instance_of(&thread, &obj_rooted, &target).await? {
                    let source_class_name = obj_rooted.class_name()?.replace('/', ".");
                    let target_class_name = class_name.to_rust_string().replace('/', ".");
                    return Err(ClassCastException {
                        source_class_name,
                        target_class_name,
                    }
                    .into());
                }
                Ok::<_, crate::Error>(())
            });
            if let Err(err) = res {
                record_error(jit_ctx, vm_ctx, bci, err);
            }
        }),
    );
}

extern "C" fn jit_fast_instanceof_slow(
    ctx: *mut FastJitContext,
    bci: i32,
    class_ptr: *const u8,
    cp_idx: i32,
    obj: i64,
    ic_ptr: *const TypeCheckIc,
    ic_table_ptr: *const FastIcTable,
) -> i32 {
    guard_ffi(
        ctx,
        "jit_fast_instanceof_slow",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            let gc = vm_ctx.gc.clone();
            let Some(obj_rooted) =
                GcObject::from_heap_ref_rooted(&gc, HeapRef(obj as usize as *mut ObjectHeader))
            else {
                return 0;
            };
            // SAFETY: `class_ptr` is an `Arc<CompiledClassOwner>` pointer retained by the compiled function's IC table.
            let owner = unsafe { arc_owner_from_ptr(class_ptr) };
            let caller_class = owner.class.clone();
            let caller_cf = owner.class_file.clone();
            // SAFETY: `ic_ptr` points to a pinned `TypeCheckIc` owned by the compiled function's IC table.
            let ic = unsafe { &*ic_ptr };
            // SAFETY: `ic_table_ptr` points to the compiled function's pinned `FastIcTable`.
            let ic_table = unsafe { &*ic_table_ptr };
            let thread = vm_ctx.thread.clone();
            let res = run_async_gc_safe(jit_ctx, vm_ctx, async move {
                let cp_index = u16::try_from(cp_idx)?;
                let class_name = caller_cf.constant_pool.try_get_class(cp_index)?;
                let target = resolve_symbolic_class(&thread, &caller_class, class_name).await?;
                populate_type_check_ic(ic, ic_table, &target, &gc);
                let ok = is_instance_of(&thread, &obj_rooted, &target).await?;
                Ok::<_, crate::Error>(i32::from(ok))
            });
            match res {
                Ok(v) => v,
                Err(err) => {
                    record_error(jit_ctx, vm_ctx, bci, err);
                    0
                }
            }
        }),
    )
}

fn populate_type_check_ic(
    ic: &TypeCheckIc,
    ic_table: &FastIcTable,
    target: &Arc<Class>,
    gc: &GarbageCollector,
) {
    if ic.state.load(Ordering::Acquire) != TypeCheckIc::UNRESOLVED {
        return;
    }
    if target.name() == "java/lang/Object" {
        ic.state.store(TypeCheckIc::ANY_OBJECT, Ordering::Release);
    } else if target.is_array()
        && matches!(
            target.name(),
            "[Z" | "[B" | "[C" | "[S" | "[I" | "[J" | "[F" | "[D"
        )
    {
        if let Ok(tid) = target.gc_type_id(gc) {
            ic.target_type_id.store(tid, Ordering::Relaxed);
            ic.state
                .store(TypeCheckIc::EXACT_IFF_PRIM_ARRAY, Ordering::Release);
        }
    } else if !target.is_interface()
        && !target
            .class_file()
            .access_flags
            .contains(ClassAccessFlags::ABSTRACT)
        && let Ok(tid) = target.gc_type_id(gc)
    {
        ic_table.retain_owner(target.clone());
        ic.target_type_id.store(tid, Ordering::Relaxed);
        let state = if !target.is_array()
            && target
                .class_file()
                .access_flags
                .contains(ClassAccessFlags::FINAL)
        {
            TypeCheckIc::EXACT_IFF_FINAL
        } else {
            TypeCheckIc::EXACT_MATCH_ONLY
        };
        ic.state.store(state, Ordering::Release);
    }
}

extern "C" fn jit_fast_ldc_slow(
    ctx: *mut FastJitContext,
    bci: i32,
    class_ptr: *const u8,
    cp_idx: i32,
) -> i64 {
    guard_ffi(
        ctx,
        "jit_fast_ldc_slow",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            // SAFETY: `class_ptr` is an `Arc<CompiledClassOwner>` pointer retained by the compiled function's IC table.
            let owner = unsafe { arc_owner_from_ptr(class_ptr) };
            let caller_class = owner.class.clone();
            let caller_cf = owner.class_file.clone();
            let thread = vm_ctx.thread.clone();
            let res = run_async_gc_safe(jit_ctx, vm_ctx, async move {
                let cp_index = u16::try_from(cp_idx)?;
                resolve_reference_constant_in_class_file(
                    &thread,
                    &caller_class,
                    &caller_cf,
                    cp_index,
                )
                .await
            });
            match res {
                Ok(Value::Object(Some(obj))) => obj.header_ptr() as usize as i64,
                Ok(_) => 0,
                Err(err) => {
                    record_error(jit_ctx, vm_ctx, bci, err);
                    0
                }
            }
        }),
    )
}

#[expect(
    clippy::too_many_lines,
    reason = "unified invoke slow path resolving static/special/virtual/interface targets and populating CallIc"
)]
extern "C" fn jit_fast_invoke_slow(
    ctx: *mut FastJitContext,
    bci: i32,
    class_ptr: *const u8,
    kind_code: i32,
    cp_idx: i32,
    ic_ptr: *const CallIc,
    ic_table_ptr: *const FastIcTable,
    args_ptr: *const u64,
    nargs: i32,
) -> i64 {
    guard_ffi(
        ctx,
        "jit_fast_invoke_slow",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            // SAFETY: `class_ptr` is an `Arc<CompiledClassOwner>` pointer retained by the compiled function's IC table.
            let owner = unsafe { arc_owner_from_ptr(class_ptr) };
            let caller_class = owner.class.clone();
            let caller_cf = owner.class_file.clone();
            // SAFETY: `ic_ptr` points to a pinned `CallIc` owned by the compiled function's IC table.
            let ic = unsafe { &*ic_ptr };
            // SAFETY: `ic_table_ptr` points to the compiled function's pinned `FastIcTable`.
            let ic_table = unsafe { &*ic_table_ptr };
            let raw_args = if nargs > 0 {
                // SAFETY: `nargs > 0` and JIT passes a valid stack buffer of `nargs` initialized `u64` words.
                unsafe { std::slice::from_raw_parts(args_ptr, nargs as usize) }.to_vec()
            } else {
                Vec::new()
            };
            let invoke_kind = match kind_code as u32 {
                FAST_INVOKE_STATIC => InvokeKind::Static,
                FAST_INVOKE_SPECIAL => InvokeKind::Special,
                FAST_INVOKE_VIRTUAL => InvokeKind::Virtual,
                FAST_INVOKE_INTERFACE => InvokeKind::Interface,
                _ => {
                    record_error(
                        jit_ctx,
                        vm_ctx,
                        bci,
                        InternalError(format!("invalid fast invoke kind {kind_code}")),
                    );
                    return 0;
                }
            };

            let thread = vm_ctx.thread.clone();
            let vm = vm_ctx.vm.clone();
            let gc = vm_ctx.gc.clone();
            let raw_args_for_async = raw_args.clone();

            let caller_final_non_finalizable = caller_class
                .class_file()
                .access_flags
                .contains(ClassAccessFlags::FINAL)
                && caller_class
                    .resolve_method("finalize", "()V")
                    .is_ok_and(|r| r.declaring_class.name() == "java/lang/Object");
            let resolved_res = run_async_gc_safe(jit_ctx, vm_ctx, async move {
                let cp_index = u16::try_from(cp_idx)?;
                let resolved = resolve_method_ref_for_class_file(
                    &thread,
                    &caller_class,
                    Some(&caller_cf),
                    cp_index,
                    invoke_kind,
                )
                .await?;
                let desc = JavaStr::cow_from_str(&resolved.method_descriptor);
                let (param_types, ret_type) = FieldType::parse_method_descriptor(&desc)?;
                let has_recv = invoke_kind != InvokeKind::Static;
                let mut parameters = Vec::with_capacity(raw_args_for_async.len());
                let mut arg_iter = raw_args_for_async.iter().copied();
                let recv_tid = if has_recv {
                    let raw_recv = arg_iter.next().unwrap_or(0);
                    let recv_ptr = raw_recv as usize as *mut ObjectHeader;
                    let tid = if recv_ptr.is_null() {
                        0
                    } else {
                        // SAFETY: receiver is live and rooted by caller's ShadowFrame.
                        unsafe { (*recv_ptr).type_id }
                    };
                    parameters.push(Value::Object(GcObject::from_heap_ref_rooted(
                        &gc,
                        HeapRef(recv_ptr),
                    )));
                    tid
                } else {
                    0
                };
                for (ft, raw) in param_types.iter().zip(arg_iter) {
                    parameters.push(decode_field_bits(&gc, ft, raw as i64));
                }

                let (target_class, target_method, intrinsic) = match invoke_kind {
                    InvokeKind::Static => {
                        if !resolved.declaring_class.is_initialized()? {
                            thread.initialize_class(&resolved.declaring_class).await?;
                        }
                        (
                            resolved.declaring_class.clone(),
                            resolved.method.clone(),
                            resolved.intrinsic,
                        )
                    }
                    InvokeKind::Special => {
                        let Some(recv) = parameters.first() else {
                            return Err(InternalError("missing invokespecial receiver".to_owned()));
                        };
                        crate::instruction::receiver_class(recv)?;
                        let (target, intr) =
                            resolved.select_special(&caller_class, vm.method_registry())?;
                        (target.declaring_class, target.method, intr)
                    }
                    InvokeKind::Virtual => {
                        let Some(recv) = parameters.first() else {
                            return Err(InternalError("missing invokevirtual receiver".to_owned()));
                        };
                        let (target, intr) =
                            select_virtual_target_for_thread(&thread, &resolved, recv).await?;
                        (target.declaring_class, target.method, intr)
                    }
                    InvokeKind::Interface => {
                        let Some(recv) = parameters.first() else {
                            return Err(InternalError(
                                "missing invokeinterface receiver".to_owned(),
                            ));
                        };
                        let (target, intr) =
                            select_interface_target_for_thread(&thread, &resolved, recv).await?;
                        (target.declaring_class, target.method, intr)
                    }
                };

                // Try to compile callee into a direct `FastFunction` if it's a normal Java method!
                let fast_callee = if intrinsic.is_none()
                    && !resolved.is_polymorphic
                    && resolved.call_site_type.is_none()
                {
                    if let Some(c) = vm.compiler() {
                        c.compile_fast_eager(&vm, &thread, &target_class, &target_method)
                            .await
                    } else {
                        None
                    }
                } else {
                    None
                };

                if let Some(callee_fn) = fast_callee {
                    if target_class.name().starts_with("jdk/incubator/vector/")
                        || target_class.name() == "jdk/internal/vm/vector/VectorSupport"
                    {
                        refresh_vector_type_ids(&vm, &gc).await;
                    }
                    return Ok::<_, crate::Error>(InvokeSlowOutcome::FastDirect {
                        callee_fn,
                        target_class,
                        target_method,
                        recv_tid,
                    });
                }

                // Otherwise execute via normal VM dispatch (intrinsics, native, synchronized,
                // `@CallerSensitive`, etc.). `FastStackSyncGuard` (acquired by `run_async_gc_safe`)
                // has already mirrored the full active Fast-JIT / inlined frame chain onto
                // `thread.stack`.
                let result = thread
                    .execute_from_fast_jit(
                        &target_class,
                        &target_method,
                        &parameters,
                        resolved.call_site_type.as_ref(),
                    )
                    .await?;
                if target_class.name().starts_with("jdk/incubator/vector/")
                    || target_class.name() == "jdk/internal/vm/vector/VectorSupport"
                {
                    refresh_vector_type_ids(&vm, &gc).await;
                }
                Ok(InvokeSlowOutcome::Executed {
                    result,
                    ret_type,
                    is_static_or_special: matches!(
                        invoke_kind,
                        InvokeKind::Static | InvokeKind::Special
                    ),
                })
            });

            match resolved_res {
                Ok(InvokeSlowOutcome::FastDirect {
                    callee_fn,
                    target_class,
                    target_method,
                    recv_tid,
                }) => {
                    // Populate CallIc atomically via CAS (`UNRESOLVED -> POPULATING -> target`)
                    // so concurrent threads calling the same site with different receiver types
                    // never publish a torn `(expected_type_id, fn_ptr)` pair.
                    if ic
                        .state
                        .compare_exchange(
                            CallIc::UNRESOLVED,
                            CallIc::POPULATING,
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        )
                        .is_ok()
                    {
                        let next_state = if invoke_kind == InvokeKind::Special
                            && target_class.name() == "java/lang/Object"
                            && target_method.name() == "<init>"
                            && caller_final_non_finalizable
                        {
                            CallIc::NOOP_INIT
                        } else if matches!(invoke_kind, InvokeKind::Static | InvokeKind::Special) {
                            ic_table.retain_owner(callee_fn.clone());
                            ic.fn_ptr
                                .store(callee_fn.entry_point_addr(), Ordering::Relaxed);
                            CallIc::DIRECT_FAST
                        } else if recv_tid != 0 {
                            ic_table.retain_owner(callee_fn.clone());
                            ic.expected_type_id.store(recv_tid, Ordering::Relaxed);
                            ic.fn_ptr
                                .store(callee_fn.entry_point_addr(), Ordering::Relaxed);
                            CallIc::MONOMORPHIC_FAST
                        } else {
                            CallIc::UNRESOLVED
                        };
                        ic.state.store(next_state, Ordering::Release);
                    }
                    // Immediately invoke the freshly compiled callee directly on this thread!
                    // SAFETY: `jit_ctx` is live and synced in, and caller's ShadowFrame roots args.
                    let ret = unsafe { callee_fn.call_raw(jit_ctx, &raw_args) };
                    ret as i64
                }
                Ok(InvokeSlowOutcome::Executed {
                    result,
                    ret_type,
                    is_static_or_special,
                }) => {
                    if is_static_or_special {
                        let _ = ic.state.compare_exchange(
                            CallIc::UNRESOLVED,
                            CallIc::SLOW_ONLY,
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        );
                    }
                    encode_opt_value(result, ret_type.as_ref()) as i64
                }
                Err(err) => {
                    record_error(jit_ctx, vm_ctx, bci, err);
                    0
                }
            }
        }),
    )
}

enum InvokeSlowOutcome {
    FastDirect {
        callee_fn: Arc<FastFunction>,
        target_class: Arc<Class>,
        target_method: Arc<ristretto_classloader::Method>,
        recv_tid: u32,
    },
    Executed {
        result: Option<Value>,
        ret_type: Option<FieldType>,
        is_static_or_special: bool,
    },
}

extern "C" fn jit_fast_throw_npe(ctx: *mut FastJitContext, bci: i32) {
    guard_ffi(
        ctx,
        "jit_fast_throw_npe",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            record_error(jit_ctx, vm_ctx, bci, NullPointerException(None).into());
        }),
    );
}

extern "C" fn jit_fast_throw_aioobe(ctx: *mut FastJitContext, bci: i32, index: i32, length: i32) {
    guard_ffi(
        ctx,
        "jit_fast_throw_aioobe",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            record_error(
                jit_ctx,
                vm_ctx,
                bci,
                ArrayIndexOutOfBoundsException {
                    index,
                    length: length.max(0) as usize,
                }
                .into(),
            );
        }),
    );
}

extern "C" fn jit_fast_throw_arith(ctx: *mut FastJitContext, bci: i32) {
    guard_ffi(
        ctx,
        "jit_fast_throw_arith",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            record_error(
                jit_ctx,
                vm_ctx,
                bci,
                ArithmeticException("/ by zero".to_owned()).into(),
            );
        }),
    );
}

extern "C" fn jit_fast_throw_stack_overflow(ctx: *mut FastJitContext, bci: i32) {
    guard_ffi(
        ctx,
        "jit_fast_throw_stack_overflow",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            record_error(
                jit_ctx,
                vm_ctx,
                bci,
                StackOverflowError("native call depth limit exceeded".to_owned()).into(),
            );
        }),
    );
}

extern "C" fn jit_fast_athrow(ctx: *mut FastJitContext, bci: i32, exc: i64) {
    guard_ffi(
        ctx,
        "jit_fast_athrow",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            let gc = vm_ctx.gc.clone();
            let exc_addr = exc as usize;
            if exc_addr >= align_of::<ObjectHeader>()
                && exc_addr.is_multiple_of(align_of::<ObjectHeader>())
                && let Some(exc_obj) =
                    GcObject::from_heap_ref_rooted(&gc, HeapRef(exc_addr as *mut ObjectHeader))
            {
                jit_ctx.pending_exception = exc as u64;
                vm_ctx.pending_exception_root = Some(exc_obj);
                vm_ctx.pending_host_error = None;
            } else {
                record_error(jit_ctx, vm_ctx, bci, NullPointerException(None).into());
            }
        }),
    );
}

extern "C" fn jit_fast_exception_matches(
    ctx: *mut FastJitContext,
    class_ptr: *const u8,
    catch_type_idx: i32,
) -> i32 {
    guard_ffi(
        ctx,
        "jit_fast_exception_matches",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            if vm_ctx.pending_host_error.is_some() {
                return 0;
            }
            let Some(exc_obj) = vm_ctx.pending_exception_root.clone() else {
                return 0;
            };
            // SAFETY: `class_ptr` is an `Arc<CompiledClassOwner>` pointer retained by the compiled function's IC table.
            let owner = unsafe { arc_owner_from_ptr(class_ptr) };
            let caller_class = owner.class.clone();
            let caller_cf = owner.class_file.clone();
            let thread = vm_ctx.thread.clone();
            let res = run_async_gc_safe(jit_ctx, vm_ctx, async move {
                let cp_index = u16::try_from(catch_type_idx)?;
                let class_name = caller_cf.constant_pool.try_get_class(cp_index)?;
                let catch_class = thread
                    .load_referenced_class(&caller_class, class_name)
                    .await?;
                let ok = is_instance_of(&thread, &exc_obj, &catch_class).await?;
                Ok::<_, crate::Error>(i32::from(ok))
            });
            res.unwrap_or(0)
        }),
    )
}

extern "C" fn jit_fast_take_exception(ctx: *mut FastJitContext) -> i64 {
    guard_ffi(
        ctx,
        "jit_fast_take_exception",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            if vm_ctx.pending_host_error.is_some()
                || jit_ctx.pending_exception == FastJitContext::HOST_ERROR_SENTINEL
            {
                return 0;
            }
            let exc = jit_ctx.pending_exception as i64;
            jit_ctx.pending_exception = 0;
            let _ = vm_ctx.pending_exception_root.take();
            let _ = vm_ctx.pending_host_error.take();
            exc
        }),
    )
}

fn flat_kind_to_fast(kind: FlatFieldKind) -> FastFieldKind {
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
