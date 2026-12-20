use super::exceptions::{FastStackSyncGuard, record_error};
use super::monitor::inflate_current_thread_thin_lock;
use super::{ctx_and_vm, encode_opt_value, guard_ffi, run_async_gc_safe_coop, tlab_sync_in};
use crate::intrinsic_methods::{IntrinsicMethod, SyncCustomHandler, validate_custom_return_kind};
use ristretto_classfile::FieldType;
use ristretto_classloader::{BorrowedObject, BorrowedReturn, BorrowedValue, GcObject, Value};
use ristretto_gc::{GarbageCollector, HeapRef, ObjectHeader};
use ristretto_jit::fast::{FastJitContext, FastShadowFrame, FastValueKind};
use ristretto_types::Parameters;
use std::sync::Arc;

/// Resolved intrinsic target pinned inside a compiled Fast-JIT sync-intrinsic trampoline.
pub(crate) enum SyncTrampolineIntrinsic {
    Builtin(IntrinsicMethod),
    CustomSync(SyncCustomHandler),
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
    vm_ctx: &mut super::FastVmContext<'_>,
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

fn run_sync_with_lazy_tlab_flush(
    jit_ctx: &mut FastJitContext,
    vm_ctx: &super::FastVmContext<'_>,
    call: impl FnOnce() -> crate::Result<Option<Value>>,
) -> crate::Result<Option<Value>> {
    let (sync_res, tlab_mutated) = vm_ctx.gc_ctx.with_lazy_jit_tlab_flush(
        jit_ctx.tlab_cursor,
        jit_ctx.tlab_span_start,
        jit_ctx.local_alloc_objects,
        jit_ctx.shadow_frame_top.cast(),
        call,
    );
    if tlab_mutated || vm_ctx.gc.current_alloc_mark_word() != jit_ctx.alloc_mark_word {
        tlab_sync_in(jit_ctx, vm_ctx);
    }
    sync_res
}

fn dispatch_trampoline_intrinsic(
    jit_ctx: &mut FastJitContext,
    vm_ctx: &mut super::FastVmContext<'_>,
    desc: &SyncIntrinsicDesc,
    params: Parameters,
) -> Option<crate::Result<Option<Value>>> {
    match &desc.intrinsic {
        SyncTrampolineIntrinsic::Builtin(
            IntrinsicMethod::Sync(func) | IntrinsicMethod::SyncFast { fallback: func, .. },
        ) => {
            let thread = vm_ctx.thread.clone();
            Some(run_sync_with_lazy_tlab_flush(jit_ctx, vm_ctx, || {
                func(thread, params)
            }))
        }
        SyncTrampolineIntrinsic::Builtin(
            IntrinsicMethod::Async(async_fn)
            | IntrinsicMethod::AsyncFast {
                async_fallback: async_fn,
                ..
            },
        ) => {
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
            let _stack_sync = FastStackSyncGuard::enter(jit_ctx, vm_ctx);
            let thread = vm_ctx.thread.clone();
            Some(run_sync_with_lazy_tlab_flush(jit_ctx, vm_ctx, || {
                validate_custom_return_kind(desc.ret_type.as_ref(), handler(thread, params)?)
            }))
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
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            // SAFETY: `desc_ptr` points to an `Arc<SyncIntrinsicDesc>` pinned by the trampoline's `FastIcTable`.
            let desc = unsafe { &*desc_ptr.cast::<SyncIntrinsicDesc>() };

            // Inflate active thin locks only for intrinsics that may query or mutate monitor
            // ownership (`Object.notify*`, `Thread.holdsLock`, `Unsafe.monitor*`, etc.); pure
            // intrinsics like `System.nanoTime` or `System.arraycopy` leave thin locks intact.
            if desc.may_touch_monitors && jit_ctx.thin_lock_obj != 0 {
                inflate_current_thread_thin_lock(jit_ctx, vm_ctx);
            }

            let raw_args = if desc.arg_kinds.is_empty() {
                &[]
            } else {
                // SAFETY: trampoline passes a valid contiguous buffer of `desc.arg_kinds.len()`
                // raw 64-bit JVM argument cells.
                unsafe { std::slice::from_raw_parts(args_ptr, desc.arg_kinds.len()) }
            };

            // Ultra-fast direct path for pure non-allocating leaf intrinsics (`currentTimeMillis`,
            // `nanoTime`, `Math.*`, `Float.*`, `Double.*`): skip TLAB flush, mark-word check, and
            // monitor inflation completely.
            if desc.pure_no_gc
                && let SyncTrampolineIntrinsic::Builtin(IntrinsicMethod::SyncFast {
                    try_fast, ..
                }) = desc.intrinsic
            {
                let fast_res = if desc.arg_kinds.is_empty() {
                    Some(try_fast(vm_ctx.thread, &[]))
                } else {
                    let mut borrowed_buf = [BorrowedValue::Int(0); 8];
                    decode_borrowed_args(vm_ctx.gc, &desc.arg_kinds, raw_args, &mut borrowed_buf)
                        .and_then(|n| borrowed_buf.get(..n))
                        .map(|borrowed_args| try_fast(vm_ctx.thread, borrowed_args))
                };
                if let Some(res) = fast_res {
                    match res {
                        Ok(Some(ret)) => return BorrowedReturn::into_raw_bits(ret) as i64,
                        Err(err) => return record_intrinsic_error(jit_ctx, vm_ctx, err),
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
                if let Some(n) =
                    decode_borrowed_args(vm_ctx.gc, &desc.arg_kinds, raw_args, &mut borrowed_buf)
                    && let Some(borrowed_args) = borrowed_buf.get(..n)
                {
                    let (fast_res, tlab_mutated) = vm_ctx.gc_ctx.with_lazy_jit_tlab_flush(
                        jit_ctx.tlab_cursor,
                        jit_ctx.tlab_span_start,
                        jit_ctx.local_alloc_objects,
                        jit_ctx.shadow_frame_top.cast(),
                        || try_fast(vm_ctx.thread, borrowed_args),
                    );
                    if tlab_mutated
                        || vm_ctx.gc.current_alloc_mark_word() != jit_ctx.alloc_mark_word
                    {
                        tlab_sync_in(jit_ctx, vm_ctx);
                    }
                    match fast_res {
                        Ok(Some(ret)) => return BorrowedReturn::into_raw_bits(ret) as i64,
                        Err(err) => return record_intrinsic_error(jit_ctx, vm_ctx, err),
                        Ok(None) => {}
                    }
                }
            }

            let params = build_owned_parameters(vm_ctx.gc, &desc.arg_kinds, raw_args);
            let Some(result) = dispatch_trampoline_intrinsic(jit_ctx, vm_ctx, desc, params) else {
                return 0;
            };

            match result {
                Ok(opt_val) => encode_opt_value(opt_val, desc.ret_type.as_ref()) as i64,
                Err(err) => record_intrinsic_error(jit_ctx, vm_ctx, err),
            }
        }),
    )
}
