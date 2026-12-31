use super::exceptions::{FastStackSyncGuard, record_error};
use super::monitor::inflate_current_thread_thin_lock;
use super::{
    FastVmContext, ctx_and_vm, encode_opt_value, guard_ffi, run_async_gc_safe_coop, tlab_sync_in,
};
use crate::intrinsic_methods::{IntrinsicMethod, SyncCustomHandler, validate_custom_return_kind};
use ristretto_classfile::FieldType;
use ristretto_classloader::{BorrowedObject, BorrowedReturn, BorrowedValue, GcObject, Value};
use ristretto_gc::{GarbageCollector, HeapRef, ObjectHeader};
use ristretto_jit::fast::{FastJitContext, FastShadowFrame, FastValueKind};
use ristretto_types::Parameters;
#[cfg(not(target_family = "wasm"))]
use ristretto_types::VM as _;
use std::sync::Arc;

/// Resolved intrinsic or native JNI target pinned inside a compiled Fast-JIT sync trampoline.
pub(crate) enum SyncTrampolineIntrinsic {
    Builtin(IntrinsicMethod),
    CustomSync(SyncCustomHandler),
    #[cfg(not(target_family = "wasm"))]
    JniSync {
        class: Arc<ristretto_classloader::Class>,
        method: Arc<ristretto_classloader::Method>,
        native_fn_ptr: usize,
        static_class_mirror: Option<Value>,
    },
}

/// Pinned descriptor for a Fast-JIT sync-intrinsic trampoline, retained inside the trampoline's
/// `FastIcTable` for as long as the compiled `FastFunction` remains reachable.
pub(crate) struct SyncIntrinsicDesc {
    pub(crate) intrinsic: SyncTrampolineIntrinsic,
    pub(crate) arg_kinds: Box<[FastValueKind]>,
    pub(crate) ret_type: Option<FieldType>,
    /// True for all custom handlers and built-ins that may observe or mutate JVM monitor
    /// ownership (e.g. `Object.notify*`, `Thread.holdsLock`, `Unsafe.monitor*`).
    /// Pure intrinsics such as `System.nanoTime` or `System.arraycopy` do not need to inflate
    /// active per-thread thin locks.
    pub(crate) may_touch_monitors: bool,
    /// True for pure leaf intrinsics (`System.currentTimeMillis`, `System.nanoTime`, `Math.*`,
    /// `Float.*`, `Double.*`) that never allocate, never touch GC/TLAB state, and never call back
    /// into Java, allowing direct invocation without lazy TLAB flush or mark-word reload checks.
    pub(crate) pure_no_gc: bool,
    /// True for synchronous fast-path intrinsics that inspect the calling thread's Java call stack
    /// (e.g. `Throwable.fillInStackTrace`), requiring an active [`FastStackSyncGuard`] before
    /// invoking `try_fast`.
    pub(crate) needs_stack_sync: bool,
    #[cfg(target_family = "wasm")]
    pub(crate) debug_name: String,
}

/// Packs up to 8 raw Fast-JIT arguments into zero-refcount [`BorrowedValue`] cells.
#[inline]
fn decode_borrowed_args<'a>(
    gc: &'a Arc<GarbageCollector>,
    arg_kinds: &[FastValueKind],
    raw_args: &[u64],
    buf: &mut [BorrowedValue<'a>; 8],
) -> Option<usize> {
    if arg_kinds.len() > buf.len() {
        return None;
    }
    let mut len = 0usize;
    for (&kind, &raw) in arg_kinds.iter().zip(raw_args) {
        let cell = match kind {
            FastValueKind::Int => BorrowedValue::Int(raw as i32),
            FastValueKind::Long => BorrowedValue::Long(raw as i64),
            FastValueKind::Float => BorrowedValue::Float(f32::from_bits(raw as u32)),
            FastValueKind::Double => BorrowedValue::Double(f64::from_bits(raw)),
            FastValueKind::Object => {
                let ptr = raw as usize as *mut ObjectHeader;
                // SAFETY: caller's `FastShadowFrame` keeps all live object arguments rooted
                // throughout this synchronous FFI call.
                BorrowedValue::Object(unsafe { BorrowedObject::from_heap_ref(gc, HeapRef(ptr)) })
            }
            FastValueKind::Void => continue,
        };
        if let Some(slot) = buf.get_mut(len) {
            *slot = cell;
            len += 1;
        }
    }
    Some(len)
}

fn build_owned_parameters(
    gc: &Arc<GarbageCollector>,
    arg_kinds: &[FastValueKind],
    raw_args: &[u64],
) -> Parameters {
    let mut params = Parameters::default();
    for (&kind, &raw) in arg_kinds.iter().zip(raw_args) {
        let val = match kind {
            FastValueKind::Int => Value::Int(raw as i32),
            FastValueKind::Long => Value::Long(raw as i64),
            FastValueKind::Float => Value::Float(f32::from_bits(raw as u32)),
            FastValueKind::Double => Value::Double(f64::from_bits(raw)),
            FastValueKind::Object => {
                let ptr = raw as usize as *mut ObjectHeader;
                Value::Object(GcObject::from_heap_ref_rooted(gc, HeapRef(ptr)))
            }
            FastValueKind::Void => continue,
        };
        params.push(val);
    }
    params
}

#[cold]
fn record_intrinsic_error(
    jit_ctx: &mut FastJitContext,
    vm_ctx: &mut FastVmContext<'_>,
    err: crate::Error,
) -> i64 {
    let bci = if jit_ctx.shadow_frame_top.is_null() {
        0
    } else {
        // SAFETY: `shadow_frame_top` points to the caller's live `FastShadowFrame`.
        unsafe { (*jit_ctx.shadow_frame_top.cast::<FastShadowFrame>()).current_bci as i32 }
    };
    record_error(jit_ctx, vm_ctx, bci, err);
    0
}

/// Runs `f` via `with_lazy_jit_tlab_flush` without holding `&mut FastJitContext` or
/// `&mut FastVmContext` across `f` (so safepoint/detach hooks triggered inside synchronous
/// intrinsics never alias an active mutable borrow).
///
/// # Safety
/// `ctx` must point to the live `FastJitContext` pinned on `execute_fast`'s stack, with no active
/// `&mut FastJitContext` or `&mut FastVmContext` references live in the caller.
#[inline]
unsafe fn run_with_lazy_tlab_flush_raw<R>(ctx: *mut FastJitContext, f: impl FnOnce() -> R) -> R {
    let (gc_ctx, gc, cursor, span_start, local_alloc_objects, shadow_frame_top, alloc_mw) = {
        // SAFETY: caller guarantees `ctx` is live and unaliased.
        let jit_ctx = unsafe { &*ctx };
        // SAFETY: `vm_ctx` outlives `jit_ctx`.
        let vm_ctx = unsafe { &*jit_ctx.vm_ctx.cast::<FastVmContext<'_>>() };
        (
            vm_ctx.gc_ctx,
            vm_ctx.gc,
            jit_ctx.tlab_cursor,
            jit_ctx.tlab_span_start,
            jit_ctx.local_alloc_objects,
            jit_ctx.shadow_frame_top.cast(),
            jit_ctx.alloc_mark_word,
        )
    };
    let (res, tlab_mutated) = gc_ctx.with_lazy_jit_tlab_flush(
        cursor,
        span_start,
        local_alloc_objects,
        shadow_frame_top,
        f,
    );
    if tlab_mutated || gc.current_alloc_mark_word() != alloc_mw {
        // SAFETY: `f` has returned; safe to reborrow `&mut FastJitContext` to sync TLAB in.
        let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
        tlab_sync_in(jit_ctx, vm_ctx);
    }
    res
}

/// # Safety
/// `ctx` must point to the live `FastJitContext` pinned on `execute_fast`'s stack, with no active
/// `&mut FastJitContext` or `&mut FastVmContext` references live in the caller.
unsafe fn dispatch_trampoline_intrinsic(
    ctx: *mut FastJitContext,
    desc: &SyncIntrinsicDesc,
    params: Parameters,
) -> Option<crate::Result<Option<Value>>> {
    match &desc.intrinsic {
        SyncTrampolineIntrinsic::Builtin(
            IntrinsicMethod::Sync(func) | IntrinsicMethod::SyncFast { fallback: func, .. },
        ) => {
            // SAFETY: `vm_ctx` outlives `ctx`; take only a shared reference.
            let thread = unsafe { (*(*ctx).vm_ctx.cast::<FastVmContext<'_>>()).thread.clone() };
            // SAFETY: caller guarantees no `&mut FastJitContext`/`&mut FastVmContext` is active.
            Some(unsafe { run_with_lazy_tlab_flush_raw(ctx, || func(thread, params)) })
        }
        SyncTrampolineIntrinsic::Builtin(
            IntrinsicMethod::Async(async_fn)
            | IntrinsicMethod::AsyncFast {
                async_fallback: async_fn,
                ..
            },
        ) => {
            // SAFETY: caller guarantees `ctx` is live and unaliased.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            let async_fn = *async_fn;
            let thread = vm_ctx.thread.clone();
            run_async_gc_safe_coop(
                jit_ctx,
                vm_ctx,
                async move { async_fn(thread, params).await },
                |opt_val| opt_val,
            )
        }
        SyncTrampolineIntrinsic::CustomSync(handler) => {
            // SAFETY: take shared references only for stack sync and thread cloning.
            let (_stack_sync, thread) = unsafe {
                let jit_ctx = &*ctx;
                let vm_ctx = &*jit_ctx.vm_ctx.cast::<FastVmContext<'_>>();
                (
                    FastStackSyncGuard::enter(jit_ctx, vm_ctx),
                    vm_ctx.thread.clone(),
                )
            };
            // SAFETY: caller guarantees no `&mut FastJitContext`/`&mut FastVmContext` is active.
            Some(unsafe {
                run_with_lazy_tlab_flush_raw(ctx, || {
                    validate_custom_return_kind(desc.ret_type.as_ref(), handler(thread, params)?)
                })
            })
        }
        #[cfg(not(target_family = "wasm"))]
        SyncTrampolineIntrinsic::JniSync {
            class,
            method,
            native_fn_ptr,
            static_class_mirror,
        } => {
            // SAFETY: extract shared VM/thread handles before running JNI synchronously.
            let (vm, thread) = unsafe {
                let vm_ctx = &*(*ctx).vm_ctx.cast::<FastVmContext<'_>>();
                (vm_ctx.vm.clone(), vm_ctx.thread.clone())
            };
            let param_slice = params.into_vec();
            let class_or_this = static_class_mirror
                .as_ref()
                .or_else(|| param_slice.first())
                .cloned()
                .unwrap_or_else(Value::null);
            // SAFETY: caller guarantees no `&mut FastJitContext`/`&mut FastVmContext` is active.
            Some(unsafe {
                run_with_lazy_tlab_flush_raw(ctx, || {
                    crate::jni::dispatch::invoke_jni_resolved_sync(
                        &vm,
                        &thread,
                        class,
                        method,
                        *native_fn_ptr,
                        &class_or_this,
                        &param_slice,
                    )
                })
            })
        }
    }
}

/// Unified C-ABI runtime bridge for all compiled Fast-JIT sync-intrinsic trampolines.
///
/// Dispatches [`IntrinsicMethod::SyncFast`] and [`IntrinsicMethod::AsyncFast`] directly via
/// zero-refcount [`BorrowedValue`] slices with zero `Arc` clones, zero `GlobalRoots` updates, and
/// zero `Parameters` materialization on the hot path, and supports all [`IntrinsicMethod::Sync`]
/// and synchronous custom intrinsic methods directly on the attached mutator thread while lazily
/// flushing JIT TLAB state on demand.
pub(super) extern "C" fn jit_fast_call_sync_intrinsic(
    ctx: *mut FastJitContext,
    desc_ptr: *const u8,
    args_ptr: *const u64,
) -> i64 {
    guard_ffi(
        ctx,
        "jit_fast_call_sync_intrinsic",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: `desc_ptr` points to an `Arc<SyncIntrinsicDesc>` pinned by the trampoline's `FastIcTable`.
            let desc = unsafe { &*desc_ptr.cast::<SyncIntrinsicDesc>() };

            // Inflate active thin locks only for intrinsics that may query or mutate monitor
            // ownership (`Object.notify*`, `Thread.holdsLock`, `Unsafe.monitor*`, etc.); pure
            // intrinsics like `System.nanoTime` or `System.arraycopy` leave thin locks intact.
            // SAFETY: `ctx` is live; inflate inside a short borrow before any intrinsic runs.
            unsafe {
                if desc.may_touch_monitors && (*ctx).thin_lock_obj != 0 {
                    let (jit_ctx, vm_ctx) = ctx_and_vm(ctx);
                    inflate_current_thread_thin_lock(jit_ctx, vm_ctx);
                }
            }

            let raw_args = if desc.arg_kinds.is_empty() {
                &[]
            } else {
                // SAFETY: trampoline passes a valid contiguous buffer of `desc.arg_kinds.len()`
                // raw 64-bit JVM argument cells.
                unsafe { std::slice::from_raw_parts(args_ptr, desc.arg_kinds.len()) }
            };

            // SAFETY: shared reference to `vm_ctx` (never mutated until error recording).
            let vm_ctx_ref = unsafe { &*(*ctx).vm_ctx.cast::<FastVmContext<'_>>() };

            // Ultra-fast direct path for pure non-allocating leaf intrinsics (`currentTimeMillis`,
            // `nanoTime`, `Math.*`, `Float.*`, `Double.*`): skip TLAB flush, mark-word check, and
            // monitor inflation completely.
            if desc.pure_no_gc
                && let SyncTrampolineIntrinsic::Builtin(
                    IntrinsicMethod::SyncFast { try_fast, .. }
                    | IntrinsicMethod::AsyncFast { try_fast, .. },
                ) = desc.intrinsic
            {
                let fast_res = if desc.arg_kinds.is_empty() {
                    Some(try_fast(vm_ctx_ref.thread, &[]))
                } else {
                    let mut borrowed_buf = [BorrowedValue::Int(0); 8];
                    decode_borrowed_args(
                        vm_ctx_ref.gc,
                        &desc.arg_kinds,
                        raw_args,
                        &mut borrowed_buf,
                    )
                    .and_then(|n| borrowed_buf.get(..n))
                    .map(|borrowed_args| try_fast(vm_ctx_ref.thread, borrowed_args))
                };
                if let Some(res) = fast_res {
                    match res {
                        Ok(Some(ret)) => return BorrowedReturn::into_raw_bits(ret) as i64,
                        Err(err) => {
                            // SAFETY: `try_fast` has returned.
                            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
                            return record_intrinsic_error(jit_ctx, vm_ctx, err);
                        }
                        Ok(None) => {}
                    }
                }
            }

            // Zero-refcount borrowed fast path for `SyncFast` and `AsyncFast`.
            if let SyncTrampolineIntrinsic::Builtin(
                IntrinsicMethod::SyncFast { try_fast, .. }
                | IntrinsicMethod::AsyncFast { try_fast, .. },
            ) = desc.intrinsic
            {
                let mut borrowed_buf = [BorrowedValue::Int(0); 8];
                if let Some(n) = decode_borrowed_args(
                    vm_ctx_ref.gc,
                    &desc.arg_kinds,
                    raw_args,
                    &mut borrowed_buf,
                ) && let Some(borrowed_args) = borrowed_buf.get(..n)
                {
                    let thread = vm_ctx_ref.thread;
                    let stack_sync = desc.needs_stack_sync.then(|| {
                        // SAFETY: `ctx` is live and no mutable borrow of `ctx` or `vm_ctx` is
                        // active during `try_fast`; guard is dropped before inspecting `fast_res`.
                        unsafe { FastStackSyncGuard::enter(&*ctx, vm_ctx_ref) }
                    });
                    // SAFETY: no `&mut FastJitContext` or `&mut FastVmContext` is active.
                    let fast_res = unsafe {
                        run_with_lazy_tlab_flush_raw(ctx, || try_fast(thread, borrowed_args))
                    };
                    drop(stack_sync);
                    match fast_res {
                        Ok(Some(ret)) => return BorrowedReturn::into_raw_bits(ret) as i64,
                        Err(err) => {
                            // SAFETY: `try_fast` has returned.
                            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
                            return record_intrinsic_error(jit_ctx, vm_ctx, err);
                        }
                        Ok(None) => {}
                    }
                }
            }

            let params = build_owned_parameters(vm_ctx_ref.gc, &desc.arg_kinds, raw_args);
            // SAFETY: no `&mut FastJitContext` or `&mut FastVmContext` is active.
            let Some(result) = (unsafe { dispatch_trampoline_intrinsic(ctx, desc, params) }) else {
                return 0;
            };

            match result {
                Ok(opt_val) => encode_opt_value(opt_val, desc.ret_type.as_ref()) as i64,
                Err(err) => {
                    // SAFETY: `dispatch_trampoline_intrinsic` has returned.
                    let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
                    record_intrinsic_error(jit_ctx, vm_ctx, err)
                }
            }
        }),
    )
}

/// Lock-free C-ABI fast path for `Unsafe.copyMemory` and `ScopedMemoryAccess.copyMemory`
/// (with verified sessions), handling native-to-native, native-to-primitive-array,
/// primitive-array-to-native, and primitive-array-to-primitive-array copies without allocating,
/// locking `NativeMemory`, or touching GC roots. Returns `1` if handled, or `0` to fall back
/// cleanly to `CallIc`.
#[cfg(not(target_family = "wasm"))]
pub(super) extern "C" fn jit_fast_copy_memory(
    ctx: *mut FastJitContext,
    src_base: u64,
    src_off: i64,
    dst_base: u64,
    dst_off: i64,
    bytes: i64,
) -> i32 {
    const MAX_FAST_COPY_BYTES: i64 = 1 << 20;
    const MIN_FOREIGN_HOST_ADDRESS: i64 = 0x1_0000;
    const PRIM_SHIFTS: [u32; 9] = [0, 0, 0, 1, 1, 2, 3, 2, 3];

    if !(1..=MAX_FAST_COPY_BYTES).contains(&bytes) || ctx.is_null() {
        return 0;
    }
    let Ok(len) = usize::try_from(bytes) else {
        return 0;
    };

    // SAFETY: `ctx` is a valid live `FastJitContext` pinned on `execute_fast`'s stack; this leaf
    // helper never allocates, never polls safepoints, and never calls back into the VM.
    let jit_ctx = unsafe { &mut *ctx };
    if jit_ctx.vm_ctx.is_null() {
        return 0;
    }
    // SAFETY: `vm_ctx` outlives `jit_ctx`.
    let vm_ctx = unsafe { &*jit_ctx.vm_ctx.cast::<FastVmContext<'_>>() };
    let native_mem = vm_ctx.vm.native_memory();
    let mut fast_regions_safe: Option<bool> = None;

    let mut resolve_endpoint =
        |base: u64, off: i64, need_write: bool, last_slot: &mut u64| -> Option<*const u8> {
            if base != 0 {
                if off < 0 {
                    return None;
                }
                let off_usize = usize::try_from(off).ok()?;
                let end = off_usize.checked_add(len)?;
                let hdr_ptr = base as usize as *const ObjectHeader;
                // SAFETY: non-null `base` is a live managed `HeapRef` rooted by the JIT caller.
                let (tid, aux) = unsafe { ((*hdr_ptr).type_id, (*hdr_ptr).aux) };
                let &shift = PRIM_SHIFTS.get(usize::try_from(tid).ok()?)?;
                if tid == 0 || tid > 8 {
                    return None;
                }
                let byte_len = (aux as usize).checked_shl(shift)?;
                if end > byte_len {
                    return None;
                }
                Some(
                    hdr_ptr
                        .cast::<u8>()
                        .wrapping_add(ristretto_gc::HEADER_SIZE + off_usize),
                )
            } else {
                let can_use_fast_regions = *fast_regions_safe.get_or_insert_with(|| {
                    native_mem.has_unmap_barrier()
                        && vm_ctx.vm.garbage_collector().is_current_thread_attached()
                });
                if (can_use_fast_regions
                    && native_mem
                        .fast_regions()
                        .contains(off, len, need_write, last_slot))
                    || (!jit_ctx.native_mem_occupancy.is_null()
                        && off >= MIN_FOREIGN_HOST_ADDRESS
                        && native_mem.is_definitely_unmanaged(off, len))
                {
                    Some(usize::try_from(off).ok()? as *const u8)
                } else {
                    None
                }
            }
        };

    let Some(src_ptr) =
        resolve_endpoint(src_base, src_off, false, &mut jit_ctx.native_mem_last_slot)
    else {
        return 0;
    };
    let Some(dst_ptr) =
        resolve_endpoint(dst_base, dst_off, true, &mut jit_ctx.native_mem_last_slot)
    else {
        return 0;
    };

    let src_addr = src_ptr as usize;
    let dst_addr = dst_ptr as usize;
    if src_addr == dst_addr {
        return 1;
    }
    // Preserve OpenJDK `Unsafe.copyMemory` unit-copy atomicity (up to 8 bytes based on common
    // alignment of `src`, `dst`, and `len`) and avoid non-atomic Rust data-race UB on shared
    // live Immix primitive arrays and off-heap buffers.
    let align_bits = src_addr | dst_addr | len;
    let elem_size = 1usize << align_bits.trailing_zeros().min(3);
    let copy_backward = dst_addr > src_addr && dst_addr < src_addr.saturating_add(len);

    // SAFETY: Both `[src_ptr, src_ptr + len)` and `[dst_ptr, dst_ptr + len)` are bounds-checked
    // against live primitive heap arrays or live `FastNativeRegionTable` / authorized foreign host
    // ranges, with `dst_ptr` verified writable; `src_addr`, `dst_addr`, and `len` are all multiples
    // of `elem_size`, `copy_backward` handles overlapping ranges with `dst > src`, and this thread
    // remains attached (`MUTATOR_ATTACHED`) without polling safepoints so concurrent
    // `NativeMemory::free` / `closeScope0` fence handshakes cannot unmap either endpoint before
    // this copy completes.
    unsafe {
        ristretto_classloader::gc_object::atomic_copy_prim_bytes_relaxed(
            src_ptr,
            dst_ptr.cast_mut(),
            len,
            elem_size,
            copy_backward,
        );
    }
    1
}
