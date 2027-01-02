use super::FastVmContext;
#[cfg(not(target_family = "wasm"))]
use super::exceptions::FastStackSyncGuard;
#[cfg(target_family = "wasm")]
use super::exceptions::OwnedFastStackSyncGuard;
use super::monitor;
#[cfg(target_family = "wasm")]
use super::wasm_rt;
#[cfg(target_family = "wasm")]
use crate::Error::InternalError;
use crate::Result;
use crate::Thread;
use ristretto_classloader::Value;
#[cfg(target_family = "wasm")]
use ristretto_gc::GarbageCollector;
use ristretto_jit::fast::{FastJitContext, FastShadowFrame};
use std::future::Future;
#[cfg(target_family = "wasm")]
use std::sync::Arc;
#[cfg(not(target_family = "wasm"))]
use tokio::runtime::Handle;

#[cfg(target_family = "wasm")]
pub(super) enum CoopResume {
    /// Slow-path bytecode operation completed; push optional result and advance innermost PC past
    /// the completed instruction.
    AdvancePc(Option<Value>),
    /// Entry prologue operation (e.g. `ACC_SYNCHRONIZED` monitor acquisition) completed; resume at
    /// the current PC (`0`) without advancing.
    AtCurrentPc,
}

#[cfg(target_family = "wasm")]
pub(super) type PendingCoopFuture =
    std::pin::Pin<Box<dyn Future<Output = Result<CoopResume>> + 'static>>;

#[cfg(target_family = "wasm")]
pub(super) enum WasmCoopResumePlan {
    /// Pending cooperative operation completed the entire compiled call with no frames left.
    Finished(Result<Option<Value>>),
    /// Reconstructed outer->inner Java frames (with held `ACC_SYNCHRONIZED` monitors attached)
    /// ready to resume in the Register-VM interpreter.
    ResumeFrames {
        frames: Vec<crate::thread::DeoptFrameInput>,
        initial_error: Option<crate::Error>,
    },
}

#[cfg(target_family = "wasm")]
pub(super) async fn prepare_wasm_coop_resume(
    mut coop_frames: Vec<crate::thread::DeoptFrameInput>,
    pending_coop_future: Option<PendingCoopFuture>,
    gc: &Arc<GarbageCollector>,
    thread: &Arc<Thread>,
) -> WasmCoopResumePlan {
    coop_frames.reverse();
    let mut initial_error: Option<crate::Error> = None;
    wasm_rt::clear_slice_deadline();
    if let Some(fut) = pending_coop_future {
        let outcome = fut.await;
        wasm_rt::clear_slice_deadline();
        match outcome {
            Ok(CoopResume::AdvancePc(opt_val)) => {
                if coop_frames.is_empty() {
                    return WasmCoopResumePlan::Finished(Ok(opt_val));
                }
                if let Some(inner) = coop_frames.last_mut() {
                    if let Some(val) = opt_val {
                        inner.stack.push(val);
                    }
                    if let Some(next_bci) = inner.method.next_offset(inner.bci) {
                        inner.bci = next_bci;
                    } else {
                        return WasmCoopResumePlan::Finished(Err(InternalError(format!(
                            "Cannot advance cooperative PC past end of {}.{}{} (bci={})",
                            inner.class.name(),
                            inner.method.name(),
                            inner.method.descriptor(),
                            inner.bci,
                        ))));
                    }
                }
            }
            Ok(CoopResume::AtCurrentPc) => {
                if coop_frames.is_empty() {
                    return WasmCoopResumePlan::Finished(Ok(None));
                }
            }
            Err(err) => {
                if coop_frames.is_empty() {
                    return WasmCoopResumePlan::Finished(Err(err));
                }
                initial_error = Some(err);
            }
        }
    } else {
        let peer_yield_us = if wasm_rt::is_coop_yield_suppressed() {
            0
        } else {
            wasm_rt::coop_yield_fair(thread.id()).await
        };
        wasm_rt::step_gc_coop_slice_with_peer_us(gc, peer_yield_us);
    }

    // Re-attach any held `ACC_SYNCHRONIZED` monitors from `thread.explicit_monitors` onto the
    // reconstructed frames so `run_interpreter` releases them automatically on normal/exception exit.
    for frame in &mut coop_frames {
        if frame
            .method
            .access_flags()
            .contains(ristretto_classfile::MethodAccessFlags::SYNCHRONIZED)
        {
            let lock_obj = if frame.method.is_static() {
                frame.class.object().ok().flatten().and_then(|v| match v {
                    Value::Object(Some(obj)) => Some(obj),
                    _ => None,
                })
            } else {
                // Prefer the dedicated `u16::MAX` sentinel emitted by `snapshot_deopt_locals`
                // whenever slot 0 was overwritten or unavailable; fall back to slot 0 (`this`).
                let mon = frame
                    .locals
                    .iter()
                    .find_map(|(slot, val)| {
                        if *slot == u16::MAX
                            && let Value::Object(Some(obj)) = val
                        {
                            Some(obj.clone())
                        } else {
                            None
                        }
                    })
                    .or_else(|| {
                        frame.locals.iter().find_map(|(slot, val)| {
                            if *slot == 0
                                && let Value::Object(Some(obj)) = val
                            {
                                Some(obj.clone())
                            } else {
                                None
                            }
                        })
                    });
                frame.locals.retain(|(slot, _)| *slot != u16::MAX);
                mon
            };
            if let Some(obj) = lock_obj {
                frame.sync_monitor = thread.take_explicit_monitor_as_guard(&obj, gc);
            }
        }
    }

    WasmCoopResumePlan::ResumeFrames {
        frames: coop_frames,
        initial_error,
    }
}

#[cfg(target_family = "wasm")]
pub(super) async fn resume_wasm_coop_yield(
    coop_frames: Vec<crate::thread::DeoptFrameInput>,
    pending_coop_future: Option<PendingCoopFuture>,
    gc: &Arc<GarbageCollector>,
    thread: &Arc<Thread>,
) -> Result<Option<Value>> {
    match prepare_wasm_coop_resume(coop_frames, pending_coop_future, gc, thread).await {
        WasmCoopResumePlan::Finished(res) => res,
        WasmCoopResumePlan::ResumeFrames {
            frames,
            initial_error,
        } => {
            thread
                .execute_deopt_frames_with_error(frames, true, initial_error)
                .await
        }
    }
}

#[inline]
pub(super) fn tlab_sync_out(jit_ctx: &mut FastJitContext, vm_ctx: &FastVmContext<'_>) {
    tlab_sync_out_inner(jit_ctx, vm_ctx, false);
}

#[inline]
fn tlab_sync_out_inner(
    jit_ctx: &mut FastJitContext,
    vm_ctx: &FastVmContext<'_>,
    exclude_top_frame: bool,
) {
    let shadow_top = if exclude_top_frame
        && !jit_ctx.shadow_frame_top.is_null()
        && jit_ctx.shadow_frame_top != vm_ctx.entry_shadow_frame_top
    {
        // SAFETY: `shadow_frame_top` points to the live top `FastShadowFrame` pushed since
        // `execute_fast` entry (`entry_shadow_frame_top`). During deoptimization, the top frame's
        // live references are already rooted in the reconstructed interpreter frames, so publishing
        // `top_sf.prev` prevents stale spilled slots in the dead JIT frame from pinning unreachable
        // objects across GC.
        unsafe { (*jit_ctx.shadow_frame_top.cast::<FastShadowFrame>()).prev }
    } else {
        jit_ctx.shadow_frame_top
    };
    vm_ctx.gc_ctx.jit_tlab_sync_out(
        jit_ctx.tlab_cursor,
        jit_ctx.tlab_span_start,
        jit_ctx.local_alloc_objects,
        shadow_top.cast(),
    );
    jit_ctx.tlab_span_start = jit_ctx.tlab_cursor;
    jit_ctx.local_alloc_objects = 0;
}

#[inline]
pub(super) fn tlab_sync_in(jit_ctx: &mut FastJitContext, vm_ctx: &FastVmContext<'_>) {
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
/// Sized above the maximum bounded direct-JIT recursion footprint (`MAX_FAST_CALL_DEPTH = 1536`
/// with frame-weighted depth costs) so Windows' 1 MiB main-thread and 2 MiB worker-thread stacks
/// transparently grow to a fresh 6 MiB fiber segment rather than hitting `STATUS_STACK_OVERFLOW`.
///
/// On MIPS32 (`target_arch = "mips"`), `psm 0.1.32` links `mips_eabi.s` (whose `rust_psm_on_stack`
/// omits the 16-byte Linux O32 outgoing argument home area) and threads run on a 2 MiB PS2 RAM
/// budget. Instead of switching stacks via `stacker::maybe_grow`, MIPS32 executes on the current
/// thread stack and dynamically bounds `FastJitContext::call_depth` via
/// [`initial_fast_call_depth`] and [`with_fast_jit_reentry_stack`].
#[cfg(all(not(target_family = "wasm"), not(target_arch = "mips")))]
const FAST_JIT_RED_ZONE: usize = 3 * 1024 * 1024 + 512 * 1024;
#[cfg(all(not(target_family = "wasm"), not(target_arch = "mips")))]
const FAST_JIT_STACK_BYTES: usize = 6 * 1024 * 1024;
#[cfg(all(not(target_family = "wasm"), not(target_arch = "mips")))]
const FAST_JIT_LEAF_RED_ZONE: usize = 768 * 1024;
#[cfg(all(not(target_family = "wasm"), not(target_arch = "mips")))]
const FAST_JIT_LEAF_STACK_BYTES: usize = 2 * 1024 * 1024;

/// Computes the minimum `FastJitContext::call_depth` required on MIPS32 so direct JIT recursion
/// throws `StackOverflowError` well before exhausting the current thread's native stack.
///
/// Mirrors `Thread::check_native_stack`: reserves `512 KiB` during normal execution and lowers
/// the reserve to `128 KiB` while `in_overflow_reserve` is active so compiled `Throwable`/`Error`
/// constructors can run when constructing `StackOverflowError` on the remaining stack.
#[cfg(any(test, target_arch = "mips"))]
#[must_use]
pub(super) fn mips_min_call_depth_for_remaining_stack(
    remaining_bytes: Option<usize>,
    in_overflow_reserve: bool,
) -> u32 {
    use ristretto_jit::fast::MAX_FAST_CALL_DEPTH;

    // Match `NATIVE_STACK_RED_ZONE` (512 KiB) during normal execution and
    // `NATIVE_STACK_RESERVE_RED_ZONE` (128 KiB) while constructing/unwinding `StackOverflowError`.
    const NORMAL_STACK_RESERVE_BYTES: usize = 512 * 1024;
    const OVERFLOW_STACK_RESERVE_BYTES: usize = 128 * 1024;
    // Conservative per-depth-unit native stack footprint on MIPS32 O32: `frame_depth_cost`
    // charges 1 unit per 2 KiB of frame slots, plus saved GPRs, spills, and O32 outgoing args.
    const BYTES_PER_DEPTH_UNIT: usize = if cfg!(debug_assertions) { 8192 } else { 4096 };
    // Fallback thread stack size when `stacker::remaining_stack()` returns `None` (2 MiB PS2 stack).
    const FALLBACK_STACK_BYTES: usize = 2 * 1024 * 1024;

    let reserve = if in_overflow_reserve {
        OVERFLOW_STACK_RESERVE_BYTES
    } else {
        NORMAL_STACK_RESERVE_BYTES
    };
    let usable = remaining_bytes
        .unwrap_or(FALLBACK_STACK_BYTES)
        .saturating_sub(reserve);
    let allowed = u32::try_from(usable / BYTES_PER_DEPTH_UNIT).unwrap_or(MAX_FAST_CALL_DEPTH);
    MAX_FAST_CALL_DEPTH.saturating_sub(allowed.min(MAX_FAST_CALL_DEPTH))
}

/// Returns the initial `FastJitContext::call_depth` for a fresh JIT or OSR entry on the current
/// thread.
#[inline]
#[must_use]
pub(super) fn initial_fast_call_depth(thread: &Thread) -> u32 {
    #[cfg(target_arch = "mips")]
    {
        mips_min_call_depth_for_remaining_stack(
            stacker::remaining_stack(),
            thread.in_stack_overflow_reserve(),
        )
    }
    #[cfg(not(target_arch = "mips"))]
    {
        let _ = thread;
        0
    }
}

#[cfg(all(not(target_family = "wasm"), not(target_arch = "mips")))]
#[inline]
pub(super) fn with_fast_jit_stack<R>(f: impl FnOnce() -> R) -> R {
    stacker::maybe_grow(FAST_JIT_RED_ZONE, FAST_JIT_STACK_BYTES, f)
}

#[cfg(any(target_family = "wasm", target_arch = "mips"))]
#[inline]
pub(super) fn with_fast_jit_stack<R>(f: impl FnOnce() -> R) -> R {
    f()
}

/// Executes a nested fast-JIT callee invoked from a Rust slow-path helper (`invoke`/`indy`).
///
/// On non-MIPS targets, delegates to [`with_fast_jit_stack`]. On MIPS32 (no segmented stack
/// growth), raises `jit_ctx.call_depth` to at least the floor required by the current remaining
/// native stack for the duration of the call and restores the prior depth on return.
///
/// # Safety
/// `jit_ctx` must point to a valid, exclusively accessible [`FastJitContext`] for the duration of
/// the call.
#[inline]
pub(super) unsafe fn with_fast_jit_reentry_stack<R>(
    jit_ctx: *mut FastJitContext,
    thread: &Thread,
    f: impl FnOnce(*mut FastJitContext) -> R,
) -> R {
    #[cfg(target_arch = "mips")]
    {
        struct DepthRestoreGuard {
            jit_ctx: *mut FastJitContext,
            prev_depth: u32,
        }
        impl Drop for DepthRestoreGuard {
            fn drop(&mut self) {
                // SAFETY: `jit_ctx` outlives `DepthRestoreGuard` per caller contract and `f` returned.
                unsafe {
                    (*self.jit_ctx).call_depth = self.prev_depth;
                }
            }
        }
        // SAFETY: caller guarantees exclusive access to `jit_ctx` before invoking `f`.
        let prev_depth = unsafe { (*jit_ctx).call_depth };
        let floor = mips_min_call_depth_for_remaining_stack(
            stacker::remaining_stack(),
            thread.in_stack_overflow_reserve(),
        );
        if floor > prev_depth {
            // SAFETY: exclusive access before `f` runs.
            unsafe {
                (*jit_ctx).call_depth = floor;
            }
        }
        let _restore = DepthRestoreGuard {
            jit_ctx,
            prev_depth,
        };
        f(jit_ctx)
    }
    #[cfg(not(target_arch = "mips"))]
    {
        let _ = thread;
        with_fast_jit_stack(|| f(jit_ctx))
    }
}

/// Lighter stack-growth guard for leaf compiled functions (zero outgoing call/indy sites) and
/// async host slow-path re-entries that cannot recurse `MAX_FAST_CALL_DEPTH` native JIT frames.
#[cfg(all(not(target_family = "wasm"), not(target_arch = "mips")))]
#[inline]
pub(super) fn with_fast_jit_leaf_stack<R>(f: impl FnOnce() -> R) -> R {
    stacker::maybe_grow(FAST_JIT_LEAF_RED_ZONE, FAST_JIT_LEAF_STACK_BYTES, f)
}

#[cfg(any(target_family = "wasm", target_arch = "mips"))]
#[inline]
pub(super) fn with_fast_jit_leaf_stack<R>(f: impl FnOnce() -> R) -> R {
    f()
}

/// Runs an async VM slow-path future synchronously on non-wasm targets.
#[cfg(not(target_family = "wasm"))]
pub(super) fn run_async_gc_safe<F, T>(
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

/// Runs an async VM slow-path future synchronously on `wasm32` (for non-blocking helpers such as
/// exception construction or catch-type resolution).
#[cfg(target_family = "wasm")]
pub(super) fn run_async_gc_safe<F, T>(
    jit_ctx: &mut FastJitContext,
    vm_ctx: &FastVmContext<'_>,
    future: F,
) -> Result<T>
where
    F: Future<Output = Result<T>> + 'static,
    T: 'static,
{
    // Drive synchronously with unconstrained polling + immediate re-wakes (these internal
    // helpers never wait on user sleeps or contended monitors).
    match poll_wasm_future_sync(jit_ctx, vm_ctx, future, false, true) {
        WasmPollSync::Ready(res) => res,
        WasmPollSync::Pending(_) => Err(InternalError(
            "synchronous fast JIT helper unexpectedly suspended on wasm32".to_owned(),
        )),
    }
}

/// Runs an async slow-path future with `wasm32` cooperative suspension support: on native targets,
/// runs synchronously via `block_in_place` + `Handle::block_on`.
#[cfg(not(target_family = "wasm"))]
#[expect(
    clippy::needless_pass_by_ref_mut,
    clippy::unnecessary_wraps,
    reason = "matches wasm32 signature which mutates vm_ctx.pending_coop_future and returns None on yield"
)]
pub(super) fn run_async_gc_safe_coop<F, T, M>(
    jit_ctx: &mut FastJitContext,
    vm_ctx: &mut FastVmContext<'_>,
    future: F,
    _map_on_coop: M,
) -> Option<Result<T>>
where
    F: Future<Output = Result<T>> + Send,
    T: Send,
    M: FnOnce(T) -> Option<Value>,
{
    Some(run_async_gc_safe_inner(jit_ctx, vm_ctx, future, false))
}

/// Variant of [`run_async_gc_safe_coop`] for synchronized method entry prologues where the
/// resumed frame must begin execution at BCI `0` rather than advancing past instruction `0`.
#[cfg(not(target_family = "wasm"))]
#[expect(
    clippy::needless_pass_by_ref_mut,
    clippy::unnecessary_wraps,
    reason = "matches wasm32 signature which mutates vm_ctx.pending_coop_future and returns None on yield"
)]
pub(super) fn run_async_gc_safe_coop_prologue<F, T>(
    jit_ctx: &mut FastJitContext,
    vm_ctx: &mut FastVmContext<'_>,
    future: F,
) -> Option<Result<T>>
where
    F: Future<Output = Result<T>> + Send,
    T: Send,
{
    Some(run_async_gc_safe_inner(jit_ctx, vm_ctx, future, false))
}

/// Variant of [`run_async_gc_safe_coop`] for synchronized method entry prologues where the
/// resumed frame must begin execution at BCI `0` rather than advancing past instruction `0`.
#[cfg(target_family = "wasm")]
pub(super) fn run_async_gc_safe_coop_prologue<F, T>(
    jit_ctx: &mut FastJitContext,
    vm_ctx: &mut FastVmContext<'_>,
    future: F,
) -> Option<Result<T>>
where
    F: Future<Output = Result<T>> + 'static,
    T: 'static,
{
    match poll_wasm_future_sync(jit_ctx, vm_ctx, future, false, false) {
        WasmPollSync::Ready(res) => Some(res),
        WasmPollSync::Pending(pinned) => {
            vm_ctx.pending_coop_future = Some(Box::pin(async move {
                let _ = pinned.await?;
                Ok(CoopResume::AtCurrentPc)
            }));
            jit_ctx.pending_exception = FastJitContext::COOP_YIELD_SENTINEL;
            None
        }
    }
}

/// Runs an async slow-path future with `wasm32` cooperative suspension support: if the future
/// cannot complete synchronously, stashes it into `vm_ctx.pending_coop_future` mapped through
/// `map_on_coop` to produce the JVM operand-stack value on resume, sets `COOP_YIELD_SENTINEL`,
/// and returns `None`.
#[cfg(target_family = "wasm")]
pub(super) fn run_async_gc_safe_coop<F, T, M>(
    jit_ctx: &mut FastJitContext,
    vm_ctx: &mut FastVmContext<'_>,
    future: F,
    map_on_coop: M,
) -> Option<Result<T>>
where
    F: Future<Output = Result<T>> + 'static,
    T: 'static,
    M: FnOnce(T) -> Option<Value> + 'static,
{
    match poll_wasm_future_sync(jit_ctx, vm_ctx, future, false, false) {
        WasmPollSync::Ready(res) => Some(res),
        WasmPollSync::Pending(pinned) => {
            vm_ctx.pending_coop_future = Some(Box::pin(async move {
                let res = pinned.await?;
                Ok(CoopResume::AdvancePc(map_on_coop(res)))
            }));
            jit_ctx.pending_exception = FastJitContext::COOP_YIELD_SENTINEL;
            None
        }
    }
}

/// Variant of [`run_async_gc_safe_coop`] for deoptimization traps (`exclude_top_frame = true`).
#[cfg(not(target_family = "wasm"))]
#[expect(
    clippy::needless_pass_by_ref_mut,
    clippy::unnecessary_wraps,
    reason = "matches wasm32 signature which mutates vm_ctx.pending_coop_future and returns None on yield"
)]
pub(super) fn run_async_gc_safe_deopt_coop<F, T, M>(
    jit_ctx: &mut FastJitContext,
    vm_ctx: &mut FastVmContext<'_>,
    future: F,
    _map_on_coop: M,
) -> Option<Result<T>>
where
    F: Future<Output = Result<T>> + Send,
    T: Send,
    M: FnOnce(T) -> Option<Value>,
{
    Some(run_async_gc_safe_inner(jit_ctx, vm_ctx, future, true))
}

/// Variant of [`run_async_gc_safe_coop`] for deoptimization traps (`exclude_top_frame = true`).
#[cfg(target_family = "wasm")]
pub(super) fn run_async_gc_safe_deopt_coop<F, T, M>(
    jit_ctx: &mut FastJitContext,
    vm_ctx: &mut FastVmContext<'_>,
    future: F,
    map_on_coop: M,
) -> Option<Result<T>>
where
    F: Future<Output = Result<T>> + 'static,
    T: 'static,
    M: FnOnce(T) -> Option<Value> + 'static,
{
    match poll_wasm_future_sync(jit_ctx, vm_ctx, future, true, false) {
        WasmPollSync::Ready(res) => Some(res),
        WasmPollSync::Pending(pinned) => {
            vm_ctx.pending_coop_future = Some(Box::pin(async move {
                let res = pinned.await?;
                Ok(CoopResume::AdvancePc(map_on_coop(res)))
            }));
            jit_ctx.pending_exception = FastJitContext::COOP_YIELD_SENTINEL;
            None
        }
    }
}

/// Variant of [`run_async_gc_safe_coop`] whose cooperative completion runs an async finisher
/// (used by `invoke_slow` / `invokedynamic_slow` / `alloc_slow` when `<clinit>` or BSM suspends).
#[cfg(not(target_family = "wasm"))]
#[expect(
    clippy::needless_pass_by_ref_mut,
    clippy::unnecessary_wraps,
    reason = "matches wasm32 signature which mutates vm_ctx.pending_coop_future and returns None on yield"
)]
pub(super) fn run_async_gc_safe_coop_then<F, T, M, MF>(
    jit_ctx: &mut FastJitContext,
    vm_ctx: &mut FastVmContext<'_>,
    future: F,
    _finish_on_coop: M,
) -> Option<Result<T>>
where
    F: Future<Output = Result<T>> + Send,
    T: Send,
    M: FnOnce(T) -> MF,
    MF: Future<Output = Result<Option<Value>>>,
{
    Some(run_async_gc_safe_inner(jit_ctx, vm_ctx, future, false))
}

/// Variant of [`run_async_gc_safe_coop`] whose cooperative completion runs an async finisher
/// (used by `invoke_slow` / `invokedynamic_slow` / `alloc_slow` when `<clinit>` or BSM suspends).
#[cfg(target_family = "wasm")]
pub(super) fn run_async_gc_safe_coop_then<F, T, M, MF>(
    jit_ctx: &mut FastJitContext,
    vm_ctx: &mut FastVmContext<'_>,
    future: F,
    finish_on_coop: M,
) -> Option<Result<T>>
where
    F: Future<Output = Result<T>> + 'static,
    T: 'static,
    M: FnOnce(T) -> MF + 'static,
    MF: Future<Output = Result<Option<Value>>> + 'static,
{
    match poll_wasm_future_sync(jit_ctx, vm_ctx, future, false, false) {
        WasmPollSync::Ready(res) => Some(res),
        WasmPollSync::Pending(pinned) => {
            vm_ctx.pending_coop_future = Some(Box::pin(async move {
                let out = pinned.await?;
                Ok(CoopResume::AdvancePc(finish_on_coop(out).await?))
            }));
            jit_ctx.pending_exception = FastJitContext::COOP_YIELD_SENTINEL;
            None
        }
    }
}

#[cfg(target_family = "wasm")]
enum WasmPollSync<T> {
    Ready(Result<T>),
    Pending(std::pin::Pin<Box<dyn Future<Output = Result<T>> + 'static>>),
}

#[cfg(target_family = "wasm")]
fn poll_wasm_future_sync<F, T>(
    jit_ctx: &mut FastJitContext,
    vm_ctx: &FastVmContext<'_>,
    future: F,
    exclude_top_frame: bool,
    ignore_deadline: bool,
) -> WasmPollSync<T>
where
    F: Future<Output = Result<T>> + 'static,
    T: 'static,
{
    use std::task::{Context, Poll};

    monitor::inflate_current_thread_thin_lock(jit_ctx, vm_ctx);
    let _suspend_hooks = ristretto_gc::handshake::SafepointHookGuard::suspend();
    let exit_state = vm_ctx.vm.cached_exit_state().cloned();
    let thread_id = vm_ctx.thread.id();
    if let Some(state) = &exit_state
        && state.is_shutting_down_for(thread_id)
    {
        return WasmPollSync::Ready(Err(crate::Error::Exit(state.exit_code().unwrap_or(0))));
    }

    let stack_sync = OwnedFastStackSyncGuard::enter(jit_ctx, vm_ctx, exclude_top_frame);
    tlab_sync_out_inner(jit_ctx, vm_ctx, exclude_top_frame);

    // Wrap the entire `async move` block (including `tokio::select!`) in `coop::unconstrained` so
    // `tokio::select!`'s own cooperative budget check never returns spurious `Poll::Pending` when
    // the enclosing Tokio task entered Fast-JIT with an exhausted coop budget.
    let mut wrapped: std::pin::Pin<Box<dyn Future<Output = Result<T>> + 'static>> =
        Box::pin(tokio::task::coop::unconstrained(async move {
            let _sync = stack_sync;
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
        }));

    let suppress = ignore_deadline || wasm_rt::is_coop_yield_suppressed();
    let _suppress_coop = ignore_deadline.then(wasm_rt::SuppressCoopYieldGuard::enter);
    let rewake_guard = wasm_rt::RewakeWakerGuard::acquire();
    let flag = rewake_guard.flag();
    let mut cx = Context::from_waker(rewake_guard.waker());
    let max_rewakes: usize = if suppress { 1024 } else { 32 };
    let mut deferred_polls: usize = 0;
    let mut outcome: Option<Result<T>> = None;
    for attempt in 0..=max_rewakes {
        let _ = flag.take();
        match wrapped.as_mut().poll(&mut cx) {
            Poll::Ready(res) => {
                outcome = Some(res);
                break;
            }
            Poll::Pending => {
                let rewake = flag.take();
                if rewake {
                    deferred_polls = 0;
                } else if suppress && deferred_polls < 256 {
                    // Tokio's `yield_now()` defers its waker on the runtime context rather than
                    // invoking `wake_by_ref()` synchronously; step cooperative GC and re-poll so
                    // strictly synchronous helpers (`convert_error_to_throwable`, class loading,
                    // GC allocation recovery) complete without spurious suspension.
                    deferred_polls += 1;
                    vm_ctx.gc.step();
                } else {
                    break;
                }
                if attempt == max_rewakes || (!suppress && wasm_rt::coop_turn_expired()) {
                    break;
                }
            }
        }
    }
    tlab_sync_in(jit_ctx, vm_ctx);
    match outcome {
        Some(res) => WasmPollSync::Ready(res),
        None => WasmPollSync::Pending(wrapped),
    }
}

#[cfg(not(target_family = "wasm"))]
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
    if jit_ctx.thin_lock_obj != 0 {
        monitor::inflate_current_thread_thin_lock(jit_ctx, vm_ctx);
    }
    let _suspend_hooks = ristretto_gc::handshake::SafepointHookGuard::suspend();
    let exit_state = vm_ctx.vm.cached_exit_state().cloned();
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
    tlab_sync_out_inner(jit_ctx, vm_ctx, exclude_top_frame);
    let gc_ctx = vm_ctx.gc_ctx;

    // Fast synchronous first-poll: most VM slow-path futures (cached class/method/field lookups,
    // non-blocking calls, allocations) complete without suspending. Polling once with
    // `Waker::noop()` avoids `detach_while`, `tokio::task::block_in_place`, `Handle::block_on`,
    // and `tokio::select!` (`Notify` + `RngSeedGenerator`). Keep `NATIVE_FAST_JIT_DEPTH` active
    // during this synchronous poll and only suspend it if we fall through to `block_in_place`.
    let mut future = std::pin::pin!(future);
    let sync_poll = with_fast_jit_leaf_stack(|| {
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        gc_ctx.with(|| {
            let mut unconstrained = std::pin::pin!(tokio::task::coop::unconstrained(
                std::future::poll_fn(|inner_cx| future.as_mut().poll(inner_cx))
            ));
            unconstrained.as_mut().poll(&mut cx)
        })
    });
    let out = match sync_poll {
        std::task::Poll::Ready(res) => res,
        std::task::Poll::Pending => gc_ctx.detach_while(|| {
            tokio::task::block_in_place(|| {
                with_fast_jit_leaf_stack(|| {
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
        }),
    };
    tlab_sync_in(jit_ctx, vm_ctx);
    out
}

#[cfg(test)]
mod tests {
    use super::mips_min_call_depth_for_remaining_stack;
    use ristretto_jit::fast::MAX_FAST_CALL_DEPTH;

    #[test]
    fn mips_call_depth_budget_bounds_recursion_inside_two_mib_stack() {
        let low = mips_min_call_depth_for_remaining_stack(Some(512 * 1024), false);
        assert_eq!(low, MAX_FAST_CALL_DEPTH);
        assert_eq!(
            mips_min_call_depth_for_remaining_stack(Some(0), false),
            MAX_FAST_CALL_DEPTH
        );

        // Inside the overflow reserve (constructing `StackOverflowError` on remaining stack),
        // compiled `Throwable`/`Error` constructors must still be allowed between 128 KiB and 512 KiB,
        // while `<= 128 KiB` saturates at `MAX_FAST_CALL_DEPTH`.
        let reserve_384 = mips_min_call_depth_for_remaining_stack(Some(384 * 1024), true);
        assert!(reserve_384 < MAX_FAST_CALL_DEPTH);
        assert_eq!(
            mips_min_call_depth_for_remaining_stack(Some(128 * 1024), true),
            MAX_FAST_CALL_DEPTH
        );

        let two_mib = mips_min_call_depth_for_remaining_stack(Some(2 * 1024 * 1024), false);
        let one_mib = mips_min_call_depth_for_remaining_stack(Some(1024 * 1024), false);
        assert!(two_mib < one_mib);
        assert!(one_mib < MAX_FAST_CALL_DEPTH);
        // Remaining budget on a 2 MiB stack must stay well below full 64-bit `MAX_FAST_CALL_DEPTH`.
        let allowed_on_two_mib = MAX_FAST_CALL_DEPTH - two_mib;
        assert!((128..=512).contains(&allowed_on_two_mib));

        // Fallback (`None`) assumes a 2 MiB stack.
        assert_eq!(
            mips_min_call_depth_for_remaining_stack(None, false),
            two_mib
        );

        // Very large stacks saturate at 0 (full `MAX_FAST_CALL_DEPTH` available).
        assert_eq!(
            mips_min_call_depth_for_remaining_stack(Some(32 * 1024 * 1024), false),
            0
        );
    }
}
