//! Exact Register-VM deoptimization handler (`jit_fast_deopt_trap`) for Tier-2 speculative JIT.
//!
//! Reconstructs the exact outer→inner JVM frame chain (locals, operand stack, and bytecode PC)
//! from a [`DeoptSite`](ristretto_jit::fast::DeoptSite), roots all managed object references
//! before crossing any GC safepoint, invalidates the deoptimized compiled function, and resumes
//! execution to completion in the Stage-3 Register-Based Bytecode VM.

use super::exceptions::record_error;
use super::{
    arc_method_from_ptr, arc_owner_from_ptr, ctx_and_vm, encode_opt_value, guard_ffi,
    run_async_gc_safe_deopt_coop,
};
use crate::Error::InternalError;
use crate::thread::DeoptFrameInput;
use ristretto_classloader::{GcObject, Value};
use ristretto_gc::{GarbageCollector, HeapRef, ObjectHeader};
use ristretto_jit::fast::{DeoptReason, DeoptTrapSite, FastIcTable, FastJitContext, FastValueKind};
use std::sync::Arc;

#[inline]
fn decode_deopt_value(gc: &Arc<GarbageCollector>, kind: FastValueKind, raw: u64) -> Value {
    match kind {
        FastValueKind::Void => Value::Unused,
        FastValueKind::Int => Value::Int(raw as i32),
        FastValueKind::Long => Value::Long(raw as i64),
        FastValueKind::Float => Value::Float(f32::from_bits(raw as u32)),
        FastValueKind::Double => Value::Double(f64::from_bits(raw)),
        FastValueKind::Object => {
            let ptr = raw as usize as *mut ObjectHeader;
            Value::Object(GcObject::from_heap_ref_rooted(gc, HeapRef(ptr)))
        }
    }
}

/// Uncommon-trap entry point called by compiled Tier-2 fast-JIT code when a speculative assumption
/// fails and execution must continue in the Stage-3 Register VM.
///
/// Always returns the final encoded return value of the deoptimized method (or records a pending
/// exception into `ctx.pending_exception`), after which the compiled function jumps directly to
/// its epilogue.
#[expect(
    clippy::too_many_lines,
    reason = "deoptimization trap reconstructs the full inline frame chain and handles cooperative yields"
)]
pub(super) extern "C" fn jit_fast_deopt_trap(
    ctx: *mut FastJitContext,
    desc_ptr: *const DeoptTrapSite,
    vals_ptr: *const u64,
) -> i64 {
    guard_ffi(
        ctx,
        "jit_fast_deopt_trap",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: `desc_ptr` points to an immutable `DeoptTrapSite` pinned in `ic_table`.
            let desc = unsafe { *desc_ptr };
            let site_id = desc.site_id;
            let ic_table_ptr = desc.ic_table_ptr as *const FastIcTable;
            let nvals = desc.nvals;
            // SAFETY: JIT passes the live pinned `FastJitContext` from `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            // SAFETY: `ic_table_ptr` points to the active compiled function's pinned `FastIcTable`.
            let ic_table = unsafe { &*ic_table_ptr };
            let site_idx = usize::try_from(site_id).unwrap_or(usize::MAX);
            let Some(site) = ic_table.deopt_site(site_idx) else {
                record_error(
                    jit_ctx,
                    vm_ctx,
                    0,
                    InternalError(format!("missing fast-JIT deopt site {site_id}")),
                );
                return 0;
            };
            if !matches!(site.reason, DeoptReason::CoopYield | DeoptReason::ColdThrow) {
                let _deopt_count = ic_table.record_deopt();
            }

            let raw_vals = if nvals > 0 && !vals_ptr.is_null() {
                // SAFETY: JIT packs `nvals` initialized 64-bit value words into `vals_ptr`.
                unsafe { std::slice::from_raw_parts(vals_ptr, nvals as usize) }
            } else {
                &[]
            };

            // Root every managed object in `raw_vals` immediately BEFORE crossing any GC safepoint
            // or async boundary.
            let gc = vm_ctx.gc;
            let mut cursor = 0usize;
            let mut frames = Vec::with_capacity(site.frames.len());
            for desc in &site.frames {
                // SAFETY: `class_ptr` and `method_ptr` are retained in `ic_table.owners`.
                let owner = unsafe { arc_owner_from_ptr(desc.class_ptr as *const u8) };
                // SAFETY: `method_ptr` is retained in `ic_table.owners`.
                let method = unsafe { arc_method_from_ptr(desc.method_ptr) };
                let mut locals = Vec::with_capacity(desc.locals.len());
                for &(slot, kind) in &desc.locals {
                    let raw = raw_vals.get(cursor).copied().unwrap_or(0);
                    cursor += 1;
                    locals.push((slot, decode_deopt_value(gc, kind, raw)));
                }
                let mut stack = Vec::with_capacity(desc.stack.len());
                for &kind in &desc.stack {
                    let raw = raw_vals.get(cursor).copied().unwrap_or(0);
                    cursor += 1;
                    stack.push(decode_deopt_value(gc, kind, raw));
                }
                frames.push(DeoptFrameInput {
                    class: owner.class.clone(),
                    method,
                    bci: desc.bci as usize,
                    locals,
                    stack,
                    has_return_type: desc.has_return_type,
                    #[cfg(target_family = "wasm")]
                    sync_monitor: None,
                });
            }

            // Single-threaded `wasm32` cooperative yield: push captured continuation frames onto
            // `vm_ctx.coop_frames` without invalidating compiled code, and unwind directly to the
            // enclosing async `execute_fast` / `execute_fast_osr`.
            #[cfg(target_family = "wasm")]
            if site.reason == DeoptReason::CoopYield {
                for frame in frames.into_iter().rev() {
                    vm_ctx.coop_frames.push(frame);
                }
                return 0;
            }
            #[cfg(not(target_family = "wasm"))]
            let _ = (DeoptReason::CoopYield, DeoptReason::ColdThrow);

            let Some(root_frame) = frames.first() else {
                record_error(
                    jit_ctx,
                    vm_ctx,
                    0,
                    InternalError(format!("empty frame list at deopt site {site_id}")),
                );
                return 0;
            };
            let root_bci = root_frame.bci as i32;
            let root_ret_type = root_frame.method.return_type().cloned();

            // Notify compiler to evict the deoptimized compiled function so subsequent calls either
            // recompile with updated profiles or stay on the Register VM if deopts repeat.
            // For `DeoptReason::ColdThrow`, keep the existing compiled function active on the
            // first few hits (rare error tails), and once a native method crosses the hot-throw
            // threshold (4 hits) recompile it in the background with `ColdThrow` cutting disabled
            // so exception-driven control flow stays inside compiled native code.
            if let Some(compiler) = vm_ctx.vm.compiler() {
                if site.reason == DeoptReason::ColdThrow {
                    #[cfg(not(target_family = "wasm"))]
                    {
                        let hits = ic_table.record_cold_throw_deopt();
                        if hits == 1 || hits == 32 {
                            let inner_methods: Vec<Arc<ristretto_classloader::Method>> = frames
                                .iter()
                                .skip(1)
                                .map(|f| Arc::clone(&f.method))
                                .collect();
                            compiler.on_hot_cold_throw(
                                vm_ctx.vm,
                                &root_frame.class,
                                &root_frame.method,
                                &inner_methods,
                            );
                        }
                    }
                } else {
                    compiler.on_deopt(&root_frame.class, &root_frame.method);
                }
            }

            // Detect whether this deoptimizing frame is the top-level `execute_fast` frame (in which
            // case its `is_jit` `StackEntry` on `thread.stack` is temporarily hidden while the
            // reconstructed interpreter frames run so stack traces have zero duplicates).
            let is_root_jit_frame = if jit_ctx.shadow_frame_top.is_null()
                || jit_ctx.shadow_frame_top == vm_ctx.entry_shadow_frame_top
            {
                true
            } else {
                // SAFETY: `shadow_frame_top` points to the live top `FastShadowFrame`.
                let top_sf = unsafe {
                    &*jit_ctx
                        .shadow_frame_top
                        .cast::<ristretto_jit::fast::FastShadowFrame>()
                };
                top_sf.prev == vm_ctx.entry_shadow_frame_top
            };

            let thread = vm_ctx.thread.clone();
            let Some(outcome) = run_async_gc_safe_deopt_coop(
                jit_ctx,
                vm_ctx,
                async move { thread.execute_deopt_frames(frames, is_root_jit_frame).await },
                |res| res,
            ) else {
                return 0;
            };

            match outcome {
                Ok(result) => encode_opt_value(result, root_ret_type.as_ref()) as i64,
                Err(err) => {
                    record_error(jit_ctx, vm_ctx, root_bci, err);
                    0
                }
            }
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classloader::Reference;

    #[test]
    fn decode_deopt_value_covers_all_kinds() {
        let gc = Arc::new(GarbageCollector::new());
        assert_eq!(
            decode_deopt_value(&gc, FastValueKind::Void, 0),
            Value::Unused
        );
        assert_eq!(
            decode_deopt_value(&gc, FastValueKind::Int, 42),
            Value::Int(42)
        );
        assert_eq!(
            decode_deopt_value(&gc, FastValueKind::Long, 123_456_789),
            Value::Long(123_456_789)
        );
        assert_eq!(
            decode_deopt_value(&gc, FastValueKind::Float, u64::from(1.5f32.to_bits())),
            Value::Float(1.5)
        );
        assert_eq!(
            decode_deopt_value(&gc, FastValueKind::Double, 2.5f64.to_bits()),
            Value::Double(2.5)
        );
        assert_eq!(
            decode_deopt_value(&gc, FastValueKind::Object, 0),
            Value::Object(None)
        );
        let obj = Value::new_object(&gc, Reference::from(vec![1i8]));
        if let Value::Object(Some(gc_obj)) = &obj {
            let decoded = decode_deopt_value(
                &gc,
                FastValueKind::Object,
                gc_obj.header_ptr() as usize as u64,
            );
            assert!(!decoded.is_null());
        }
    }
}
