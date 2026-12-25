use super::exceptions::record_error;
use super::{
    arc_owner_from_ptr, ctx_and_vm, guard_ffi, root_thin_lock, run_async_gc_safe_coop,
    run_async_gc_safe_coop_then,
};
use crate::Error::InternalError;
use crate::JavaError::NegativeArraySizeException;
use crate::instruction::{check_new_target, create_multidimensional_array, resolve_symbolic_class};
use ristretto_classfile::BaseType;
use ristretto_classloader::gc_object::{flat_array_alloc_size, primitive_array_type_info};
use ristretto_classloader::{GcObject, Value};
use ristretto_gc::{HeapRef, IS_REFERENCE_BIT};
use ristretto_jit::fast::{AllocIc, FastIcTable, FastJitContext};
use ristretto_types::array::validate_multianewarray_dimensions;
use std::sync::atomic::Ordering;

/// Performs a synchronous TLAB refill or LOS allocation via raw `ctx` so no `&mut FastJitContext`
/// or `&mut FastVmContext` is held across `jit_alloc_flat_slow` (which may invoke safepoint hooks).
///
/// # Safety
/// `ctx` must point to the live `FastJitContext` pinned on `execute_fast`'s stack, with no active
/// `&mut FastJitContext` or `&mut FastVmContext` references live in the caller.
pub(super) unsafe fn alloc_flat_slow_raw(
    ctx: *mut FastJitContext,
    size: usize,
    type_id: u32,
    aux: u32,
    extra: u64,
) -> ristretto_gc::Result<HeapRef> {
    let (gc_ctx, cursor, span_start, local_alloc_objects, shadow_frame_top, thin_lock_root) = {
        // SAFETY: caller guarantees `ctx` is live and unaliased.
        let jit_ctx = unsafe { &*ctx };
        // SAFETY: `vm_ctx` outlives `jit_ctx`.
        let vm_ctx = unsafe { &*jit_ctx.vm_ctx.cast::<super::FastVmContext<'_>>() };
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
    let res = gc_ctx.jit_alloc_flat_slow(
        cursor,
        span_start,
        local_alloc_objects,
        shadow_frame_top,
        size,
        type_id,
        aux,
        extra,
    );
    drop(thin_lock_root);
    match res {
        Ok((href, cur, lim, mw)) => {
            // SAFETY: `jit_alloc_flat_slow` has returned; safe to write updated TLAB fields.
            let jit_ctx = unsafe { &mut *ctx };
            jit_ctx.tlab_cursor = cur;
            jit_ctx.tlab_limit = lim;
            jit_ctx.tlab_span_start = cur;
            jit_ctx.alloc_mark_word = mw;
            jit_ctx.local_alloc_objects = 0;
            Ok(href)
        }
        Err(err) => Err(err),
    }
}

pub(super) extern "C" fn jit_fast_alloc_object_slow(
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
            // SAFETY: `ic_ptr` points to a pinned `AllocIc` owned by the compiled function's IC table.
            let ic = unsafe { &*ic_ptr };
            let state = ic.state.load(Ordering::Acquire);

            // Fast synchronous TLAB refill when IC is already resolved!
            if state == AllocIc::READY {
                let type_id = ic.type_id.load(Ordering::Relaxed);
                let size = ic.alloc_size.load(Ordering::Relaxed) as usize;
                let extra = u64::from(ic.extra_flags.load(Ordering::Relaxed));
                // SAFETY: `ctx` is live and no `&mut FastJitContext`/`&mut FastVmContext` is active.
                return match unsafe { alloc_flat_slow_raw(ctx, size, type_id, 0, extra) } {
                    Ok(href) => href.0 as usize as i64,
                    Err(err) => {
                        // SAFETY: `alloc_flat_slow_raw` has returned.
                        let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
                        record_error(jit_ctx, vm_ctx, bci, err.into());
                        0
                    }
                };
            }

            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };

            // First-time resolution & initialization (or `Reference` subclass / large instance).
            // SAFETY: `class_ptr` is an `Arc<CompiledClassOwner>` pointer retained by the compiled function's IC table.
            let owner = unsafe { arc_owner_from_ptr(class_ptr) };
            let caller_class = owner.class.clone();
            let caller_cf = owner.class_file.clone();
            let mh_thunk = owner.mh_thunk.clone();
            // SAFETY: `ic_table_ptr` points to the compiled function's pinned `FastIcTable`.
            let ic_table = unsafe { &*ic_table_ptr };
            let thread = vm_ctx.thread.clone();
            let gc = vm_ctx.gc.clone();
            let gc_fin = gc.clone();
            let Some(res) = run_async_gc_safe_coop_then(
                jit_ctx,
                vm_ctx,
                async move {
                    let cp_index = u16::try_from(cp_idx)?;
                    let target = if let Some(thunk) = &mh_thunk
                        && let Some(cls) = thunk.classes_by_cp.get(&cp_index)
                    {
                        cls.clone()
                    } else {
                        let class_name = caller_cf.constant_pool.try_get_class(cp_index)?;
                        resolve_symbolic_class(&thread, &caller_class, class_name).await?
                    };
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
                },
                move |(target, _, _, _)| async move {
                    let obj = GcObject::try_new_instance_async(&gc_fin, &target).await?;
                    Ok(Some(Value::Object(Some(obj))))
                },
            ) else {
                return 0;
            };

            let (target, type_id, size, extra) = match res {
                Ok(tuple) => tuple,
                Err(err) => {
                    record_error(jit_ctx, vm_ctx, bci, err);
                    return 0;
                }
            };

            if state == AllocIc::UNRESOLVED && matches!(target.is_initialized(), Ok(true)) {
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

            // Drop `&mut FastJitContext`/`&mut FastVmContext` before calling `alloc_flat_slow_raw`.
            let _ = (jit_ctx, vm_ctx);
            // SAFETY: `ctx` is live and no `&mut FastJitContext`/`&mut FastVmContext` is active.
            match unsafe { alloc_flat_slow_raw(ctx, size, type_id, 0, extra) } {
                Ok(href) => href.0 as usize as i64,
                Err(err) => {
                    // SAFETY: `alloc_flat_slow_raw` has returned.
                    let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
                    record_error(jit_ctx, vm_ctx, bci, err.into());
                    0
                }
            }
        }),
    )
}

pub(super) extern "C" fn jit_fast_newarray_slow(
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
            // Drop `&mut FastJitContext`/`&mut FastVmContext` before calling `alloc_flat_slow_raw`.
            let _ = (jit_ctx, vm_ctx);
            // SAFETY: `ctx` is live and no `&mut FastJitContext`/`&mut FastVmContext` is active.
            match unsafe { alloc_flat_slow_raw(ctx, total_size, type_id, aux, 0) } {
                Ok(href) => href.0 as usize as i64,
                Err(err) => {
                    // SAFETY: `alloc_flat_slow_raw` has returned.
                    let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
                    record_error(jit_ctx, vm_ctx, bci, err.into());
                    0
                }
            }
        }),
    )
}

#[expect(
    clippy::too_many_lines,
    reason = "anewarray slow path handles resolution, array class loading, IC population, and allocation"
)]
pub(super) extern "C" fn jit_fast_anewarray_slow(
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
                let gc_fin = gc.clone();
                let Some(res) = run_async_gc_safe_coop_then(
                    jit_ctx,
                    vm_ctx,
                    async move {
                        let cp_index = u16::try_from(cp_idx)?;
                        let class_name = caller_cf.constant_pool.try_get_class(cp_index)?;
                        let component =
                            resolve_symbolic_class(&thread, &caller_class, class_name).await?;
                        let array_class = thread.array_class(&component, 1).await?;
                        let tid = array_class.gc_type_id(&gc)?;
                        Ok::<_, crate::Error>((array_class, tid))
                    },
                    move |(array_class, _)| async move {
                        if count < 0 {
                            return Err(NegativeArraySizeException(count.to_string()).into());
                        }
                        let arr = Value::try_new_reference_array_async(
                            &gc_fin,
                            &array_class,
                            count as usize,
                        )
                        .await?;
                        Ok(Some(arr))
                    },
                ) else {
                    return 0;
                };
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
            // Drop `&mut FastJitContext`/`&mut FastVmContext` before calling `alloc_flat_slow_raw`.
            let _ = (jit_ctx, vm_ctx);
            // SAFETY: `ctx` is live and no `&mut FastJitContext`/`&mut FastVmContext` is active.
            match unsafe { alloc_flat_slow_raw(ctx, total_size, type_id, aux, 0) } {
                Ok(href) => href.0 as usize as i64,
                Err(err) => {
                    // SAFETY: `alloc_flat_slow_raw` has returned.
                    let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
                    record_error(jit_ctx, vm_ctx, bci, err.into());
                    0
                }
            }
        }),
    )
}

pub(super) extern "C" fn jit_fast_multianewarray_slow(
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
            let Some(res) = run_async_gc_safe_coop(
                jit_ctx,
                vm_ctx,
                async move {
                    let cp_index = u16::try_from(cp_idx)?;
                    let class_name = caller_cf.constant_pool.try_get_class(cp_index)?;
                    let array_class =
                        resolve_symbolic_class(&thread, &caller_class, class_name).await?;
                    let sizes = validate_multianewarray_dimensions(&dims)?;
                    create_multidimensional_array(&thread, array_class, &sizes, 0).await
                },
                Some,
            ) else {
                return 0;
            };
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
