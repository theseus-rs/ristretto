use super::{
    FastVmContext, arc_method_from_ptr, arc_owner_from_ptr, ctx_and_vm, guard_ffi,
    run_async_gc_safe,
};
use crate::Error::InternalError;
use crate::JavaError::{
    ArithmeticException, ArrayIndexOutOfBoundsException, NullPointerException, StackOverflowError,
};
use crate::Thread;
use crate::instruction::{convert_error_to_throwable, is_instance_of, resolve_symbolic_class};
use ristretto_classloader::{Class, GcObject, Value};
use ristretto_gc::{HeapRef, ObjectHeader};
use ristretto_jit::fast::{FastIcTable, FastJitContext, FastShadowFrame};
use std::sync::Arc;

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
pub(super) struct FastStackSyncGuard<'a> {
    thread: &'a Thread,
    pushed: usize,
}

impl<'a> FastStackSyncGuard<'a> {
    pub(super) fn enter(jit_ctx: &FastJitContext, vm_ctx: &FastVmContext<'a>) -> Self {
        Self::enter_inner(jit_ctx, vm_ctx, false)
    }

    pub(super) fn enter_excluding_top(
        jit_ctx: &FastJitContext,
        vm_ctx: &FastVmContext<'a>,
    ) -> Self {
        Self::enter_inner(jit_ctx, vm_ctx, true)
    }

    fn enter_inner(
        jit_ctx: &FastJitContext,
        vm_ctx: &FastVmContext<'a>,
        exclude_top_frame: bool,
    ) -> Self {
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
        if exclude_top_frame {
            raw_frames.pop();
        }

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
pub(super) fn record_error(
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

pub(super) extern "C" fn jit_fast_throw_npe(ctx: *mut FastJitContext, bci: i32) {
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

pub(super) extern "C" fn jit_fast_throw_aioobe(
    ctx: *mut FastJitContext,
    bci: i32,
    index: i32,
    length: i32,
) {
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

pub(super) extern "C" fn jit_fast_throw_arith(ctx: *mut FastJitContext, bci: i32) {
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

pub(super) extern "C" fn jit_fast_throw_stack_overflow(ctx: *mut FastJitContext, bci: i32) {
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

pub(super) extern "C" fn jit_fast_athrow(ctx: *mut FastJitContext, bci: i32, exc: i64) {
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

pub(super) extern "C" fn jit_fast_exception_matches(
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
            if vm_ctx.pending_host_error.is_some()
                || jit_ctx.pending_exception == FastJitContext::HOST_ERROR_SENTINEL
            {
                return -1;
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
                let catch_class =
                    resolve_symbolic_class(&thread, &caller_class, class_name).await?;
                let ok = is_instance_of(&thread, &exc_obj, &catch_class).await?;
                Ok::<_, crate::Error>(i32::from(ok))
            });
            match res {
                Ok(matched) => matched,
                Err(err) => {
                    record_error(jit_ctx, vm_ctx, 0, err);
                    -1
                }
            }
        }),
    )
}

pub(super) extern "C" fn jit_fast_take_exception(ctx: *mut FastJitContext) -> i64 {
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
