use super::alloc::alloc_flat_slow_raw;
use super::exceptions::record_error;
use super::mh_compile::{self, LoweredMh};
use super::{
    CompiledClassOwner, arc_method_from_ptr, arc_owner_from_ptr, ctx_and_vm, decode_field_bits,
    encode_opt_value, field_type_to_fast_kind, guard_ffi, run_async_gc_safe_coop_then,
    with_fast_jit_reentry_stack,
};
use crate::JavaError::NullPointerException;
use crate::Thread;
use crate::VM;
use crate::call_site_cache::ResolvedCallSite;
#[cfg(all(test, not(target_family = "wasm")))]
use crate::instruction::check_new_target;
use crate::instruction::{
    invoke_method_handle_for_indy, resolve_call_site_for_class_file, try_extract_constant_value,
};
use ristretto_classfile::FieldType;
#[cfg(all(test, not(target_family = "wasm")))]
use ristretto_classfile::{ClassAccessFlags, JavaStr, MethodAccessFlags, ReferenceKind};
use ristretto_classloader::{Class, GcObject, Method, Value};
#[cfg(all(test, not(target_family = "wasm")))]
use ristretto_intrinsics::java::lang::invoke::methodhandlenatives::MemberNameFlags;
use ristretto_jit::fast::{FastFunction, FastIcTable, FastJitContext, FastValueKind, IndyIc};
#[cfg(all(test, not(target_family = "wasm")))]
use ristretto_types::Assignable;
use std::sync::Arc;
use std::sync::atomic::Ordering;

async fn compile_or_lookup_fast(
    vm: &Arc<VM>,
    thread: &Arc<Thread>,
    compiler: &crate::jit::Compiler,
    target_class: &Arc<Class>,
    target_method: &Arc<Method>,
) -> Option<Arc<FastFunction>> {
    compiler
        .compile_fast_eager(vm, thread, target_class, target_method)
        .await
        .or_else(|| compiler.lookup_fast_compiled(target_method))
}

#[expect(
    clippy::too_many_lines,
    reason = "resolves invokedynamic CallSite, detects constant/direct ConstantCallSite fast paths, and dispatches dynamic targets"
)]
pub(super) extern "C" fn jit_fast_invokedynamic_slow(
    ctx: *mut FastJitContext,
    bci: i32,
    class_ptr: *const u8,
    method_ptr: *const u8,
    cp_idx: i32,
    ic_ptr: *const IndyIc,
    ic_table_ptr: *const FastIcTable,
    args_ptr: *const u64,
    nargs: i32,
) -> i64 {
    guard_ffi(
        ctx,
        "jit_fast_invokedynamic_slow",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: `ic_ptr` points to a pinned `IndyIc` owned by the compiled function's IC table.
            let ic = unsafe { &*ic_ptr };
            let raw_args_slice = if nargs > 0 {
                // SAFETY: `nargs > 0` and JIT passes a valid stack buffer of `nargs` initialized `u64` words.
                unsafe { std::slice::from_raw_parts(args_ptr, nargs as usize) }
            } else {
                &[]
            };

            // Fast synchronous TLAB-refill path when `IndyIc::CONSTRUCT_FAST` is already resolved:
            // avoids `run_async_gc_safe` / `block_in_place` whenever inline TLAB allocation misses.
            if ic.state.load(Ordering::Acquire) == IndyIc::CONSTRUCT_FAST {
                let epoch0 = ic.epoch.load(Ordering::Acquire);
                let ctor_fn_addr = ic.fn_ptr.load(Ordering::Acquire);
                let payload = ic.payload.load(Ordering::Acquire);
                let epoch1 = ic.epoch.load(Ordering::Acquire);
                if epoch0 == epoch1 && (epoch0 & 1) == 0 && ctor_fn_addr != 0 {
                    #[expect(
                        clippy::cast_possible_truncation,
                        reason = "lower 32 bits of IndyIc payload store the 32-bit GC type_id"
                    )]
                    let type_id = payload as u32;
                    let alloc_size = (payload >> 32) as usize;
                    // SAFETY: `ctx` is live and no `&mut FastJitContext`/`&mut FastVmContext` is active.
                    return unsafe {
                        execute_construct_fast(
                            ctx,
                            bci,
                            type_id,
                            alloc_size,
                            ctor_fn_addr,
                            raw_args_slice,
                        )
                    };
                }
            }

            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };

            // SAFETY: `class_ptr` is an `Arc<CompiledClassOwner>` pointer retained by `FastIcTable`.
            let owner = unsafe { arc_owner_from_ptr(class_ptr) };
            let caller_class = owner.class.clone();
            let caller_cf = owner.class_file.clone();
            // SAFETY: `method_ptr` is an `Arc<Method>` pointer retained by `FastIcTable`.
            let caller_method = unsafe { arc_method_from_ptr(method_ptr as usize) };
            // SAFETY: `ic_table_ptr` points to the compiled function's pinned `FastIcTable`.
            let ic_table = unsafe { &*ic_table_ptr };
            let call_epoch = ic_table.call_epoch();
            let raw_args = raw_args_slice.to_vec();

            let thread = vm_ctx.thread.clone();
            let vm = vm_ctx.vm.clone();
            let gc = vm_ctx.gc.clone();
            let pre_rooted_params: Option<Vec<Value>> = u16::try_from(cp_idx)
                .ok()
                .and_then(|cp_index| {
                    caller_cf
                        .constant_pool
                        .try_get_invoke_dynamic(cp_index)
                        .ok()
                })
                .and_then(|(_, nat_idx)| {
                    caller_cf.constant_pool.try_get_name_and_type(*nat_idx).ok()
                })
                .and_then(|(_, desc_idx)| caller_cf.constant_pool.try_get_utf8(*desc_idx).ok())
                .and_then(|desc| FieldType::parse_method_descriptor(desc).ok())
                .map(|(param_types, _)| {
                    param_types
                        .iter()
                        .zip(raw_args.iter().copied())
                        .map(|(ft, raw)| decode_field_bits(&gc, ft, raw as i64))
                        .collect()
                });
            let raw_args_for_async = raw_args.clone();
            let thread_fin = thread.clone();
            let gc_fin = gc.clone();
            let site_bci = usize::try_from(bci).unwrap_or(0);

            let caller_unloadable = caller_class.is_unloadable();
            let (root_caller_class_ptr, root_caller_method_ptr) =
                if !jit_ctx.shadow_frame_top.is_null()
                    && jit_ctx.shadow_frame_top != vm_ctx.entry_shadow_frame_top
                {
                    // SAFETY: `shadow_frame_top` points to the live top `FastShadowFrame`.
                    let sf = unsafe {
                        &*jit_ctx
                            .shadow_frame_top
                            .cast::<ristretto_jit::fast::FastShadowFrame>()
                    };
                    (sf.class_ptr, sf.method_ptr)
                } else {
                    (0usize, 0usize)
                };
            let ic_state = ic.state.load(Ordering::Acquire);
            let cold_indy_call_count = if ic_state == IndyIc::UNRESOLVED {
                ic.cold_hits
                    .fetch_add(1, Ordering::Relaxed)
                    .saturating_add(1)
            } else {
                0
            };
            let caller_class_notify = caller_class.clone();
            let caller_method_notify = caller_method.clone();
            let Some(outcome) = run_async_gc_safe_coop_then(
                jit_ctx,
                vm_ctx,
                async move {
                    let cp_index = u16::try_from(cp_idx)?;
                    let (_, nat_idx) = caller_cf.constant_pool.try_get_invoke_dynamic(cp_index)?;
                    let (_, desc_idx) = caller_cf.constant_pool.try_get_name_and_type(*nat_idx)?;
                    let desc = caller_cf.constant_pool.try_get_utf8(*desc_idx)?;
                    let indy_desc_str = desc.to_str_lossy().into_owned();
                    let (param_types, ret_type) = FieldType::parse_method_descriptor(desc)?;

                    let resolved_site = resolve_call_site_for_class_file(
                        &thread,
                        &caller_class,
                        &caller_method,
                        &caller_cf,
                        site_bci,
                        cp_index,
                    )
                    .await?;

                    let parameters = if let Some(pre) = pre_rooted_params {
                        pre
                    } else {
                        let mut p = Vec::with_capacity(param_types.len());
                        for (ft, raw) in param_types.iter().zip(raw_args_for_async.iter().copied())
                        {
                            p.push(decode_field_bits(&gc, ft, raw as i64));
                        }
                        p
                    };

                    let mut transient_compile_miss = false;
                    let call_site = match resolved_site {
                        ResolvedCallSite::ConstantValue { value, .. } => {
                            return Ok::<_, crate::Error>(IndySlowOutcome::Constant {
                                value,
                                ret_type,
                            });
                        }
                        ResolvedCallSite::DirectConstructor { call_site, plan } => {
                            if ic_state == IndyIc::UNRESOLVED
                                && let Some(compiler) = vm.compiler()
                            {
                                if !plan.target_class.is_initialized()? {
                                    thread.initialize_class(&plan.target_class).await?;
                                }
                                if plan.target_class.is_initialized()? {
                                    thread
                                        .verify_class_if_needed(&vm, &plan.target_class)
                                        .await?;
                                    let ctor_fn_opt = match compiler
                                        .compile_fast_eager(
                                            &vm,
                                            &thread,
                                            &plan.target_class,
                                            &plan.ctor_method,
                                        )
                                        .await
                                    {
                                        Some(f) => Some(f),
                                        None => compiler.lookup_fast_compiled(&plan.ctor_method),
                                    };
                                    if let Some(ctor_fn) = ctor_fn_opt
                                        && ctor_fn.return_kind() == FastValueKind::Void
                                        && ctor_fn.arg_kinds().len() == param_types.len() + 1
                                        && ctor_fn.arg_kinds().first()
                                            == Some(&FastValueKind::Object)
                                        && ctor_fn
                                            .arg_kinds()
                                            .iter()
                                            .skip(1)
                                            .zip(param_types.iter())
                                            .all(|(&ak, ft)| ak == field_type_to_fast_kind(ft))
                                    {
                                        return Ok(IndySlowOutcome::ConstructFast {
                                            target_class: Arc::clone(&plan.target_class),
                                            ctor_method: Arc::clone(&plan.ctor_method),
                                            type_id: plan.type_id,
                                            alloc_size: plan.alloc_size,
                                            ctor_fn,
                                            parameters,
                                        });
                                    }
                                    if (plan.ctor_method.jit_gate_flags()
                                        & Method::JIT_GATE_FAST_REJECTED)
                                        == 0
                                    {
                                        transient_compile_miss = true;
                                    }
                                }
                            }
                            call_site
                        }
                        ResolvedCallSite::JavaCallSite(call_site) => call_site,
                    };

                    let is_frozen_constant_call_site = is_frozen_constant_call_site(&call_site);

                    let target_method_handle =
                        if let Some(target) = try_read_standard_call_site_target(&call_site) {
                            target
                        } else {
                            thread
                                .try_invoke(
                                    "java/lang/invoke/CallSite",
                                    "getTarget()Ljava/lang/invoke/MethodHandle;",
                                    std::slice::from_ref(&call_site),
                                )
                                .await?
                        };

                    if ic_state == IndyIc::UNRESOLVED && is_frozen_constant_call_site {
                        if let Some(const_val) = try_extract_constant_value(
                            &target_method_handle,
                            &param_types,
                            ret_type.as_ref(),
                        ) {
                            return Ok::<_, crate::Error>(IndySlowOutcome::Constant {
                                value: const_val,
                                ret_type,
                            });
                        }

                        if let Some(lowered) = mh_compile::lower_method_handle(
                            &thread,
                            &gc,
                            &caller_class,
                            // A frozen ConstantCallSite is permanently bound to this caller's
                            // invokedynamic site for the caller's entire lifetime, so any hidden
                            // helper classes (e.g. JDK 25 String$$StringConcat) reachable from
                            // target_mh are already pinned by the caller's CallSiteCache entry.
                            true,
                            &target_method_handle,
                            &indy_desc_str,
                            &param_types,
                            ret_type.as_ref(),
                        )
                        .await?
                        {
                            match lowered {
                                LoweredMh::Constant { value } => {
                                    return Ok(IndySlowOutcome::Constant { value, ret_type });
                                }
                                LoweredMh::Constructor {
                                    target_class,
                                    ctor_method,
                                    type_id,
                                    alloc_size,
                                } => {
                                    if !vm.method_registry().has_any_entry(
                                        target_class.name(),
                                        ctor_method.name(),
                                        ctor_method.descriptor(),
                                    ) && let Some(compiler) = vm.compiler()
                                    {
                                        thread.verify_class_if_needed(&vm, &target_class).await?;
                                        let ctor_fn_opt = compile_or_lookup_fast(
                                            &vm,
                                            &thread,
                                            compiler,
                                            &target_class,
                                            &ctor_method,
                                        )
                                        .await;
                                        if let Some(ctor_fn) = ctor_fn_opt
                                            && ctor_fn.return_kind() == FastValueKind::Void
                                            && ctor_fn.arg_kinds().len() == param_types.len() + 1
                                            && ctor_fn.arg_kinds().first()
                                                == Some(&FastValueKind::Object)
                                            && ctor_fn
                                                .arg_kinds()
                                                .iter()
                                                .skip(1)
                                                .zip(param_types.iter())
                                                .all(|(&ak, ft)| ak == field_type_to_fast_kind(ft))
                                        {
                                            return Ok(IndySlowOutcome::ConstructFast {
                                                target_class,
                                                ctor_method,
                                                type_id,
                                                alloc_size,
                                                ctor_fn,
                                                parameters,
                                            });
                                        }
                                        if (ctor_method.jit_gate_flags()
                                            & Method::JIT_GATE_FAST_REJECTED)
                                            == 0
                                        {
                                            transient_compile_miss = true;
                                        }
                                    }
                                }
                                LoweredMh::DirectMethod {
                                    target_class,
                                    target_method,
                                    has_receiver_null_check,
                                } => {
                                    if let Some(compiler) = vm.compiler() {
                                        let is_intrinsic = vm
                                            .method_registry()
                                            .bind(target_class.name(), &target_method)?;
                                        let callee_fn = if let Some(intrinsic) = is_intrinsic {
                                            compiler.compile_sync_intrinsic(
                                                &thread,
                                                &target_class,
                                                &target_method,
                                                intrinsic,
                                            )
                                        } else {
                                            thread
                                                .verify_class_if_needed(&vm, &target_class)
                                                .await?;
                                            let found = compile_or_lookup_fast(
                                                &vm,
                                                &thread,
                                                compiler,
                                                &target_class,
                                                &target_method,
                                            )
                                            .await;
                                            transient_compile_miss |= found.is_none()
                                                && (target_method.jit_gate_flags()
                                                    & Method::JIT_GATE_FAST_REJECTED)
                                                    == 0;
                                            found
                                        };
                                        let expected_ret_kind = ret_type
                                            .as_ref()
                                            .map_or(FastValueKind::Void, field_type_to_fast_kind);
                                        if let Some(callee_fn) = callee_fn
                                            && callee_fn.arg_kinds().len() == param_types.len()
                                            && callee_fn.return_kind() == expected_ret_kind
                                            && callee_fn
                                                .arg_kinds()
                                                .iter()
                                                .zip(param_types.iter())
                                                .all(|(&ak, ft)| ak == field_type_to_fast_kind(ft))
                                        {
                                            let inline_owner = direct_inline_owner(
                                                &caller_class,
                                                &target_class,
                                                &target_method,
                                                is_intrinsic.is_some(),
                                            );
                                            return Ok(IndySlowOutcome::FastDirect {
                                                target_class,
                                                target_method,
                                                inline_owner,
                                                callee_fn,
                                                has_receiver_null_check,
                                                is_mh_thunk: false,
                                                fallback_mh: Some(target_method_handle),
                                                parameters,
                                            });
                                        }
                                    }
                                }
                                LoweredMh::SyntheticThunk {
                                    owner: thunk_owner,
                                    method: thunk_method,
                                } => {
                                    // Defer Cranelift compilation of complex synthetic thunks on
                                    // the very first execution so 1-shot cold sites never pay
                                    // compile latency; call #2 compiles and populates IndyIc.
                                    let thunk_cross_loader_unsafe = caller_unloadable
                                        && thunk_owner.mh_thunk.as_ref().is_some_and(|t| {
                                            t.referenced_classes.iter().any(|c| {
                                                !(super::target_safe_for_caller_ic(
                                                    &caller_class,
                                                    c,
                                                ) || (c.is_hidden()
                                                    && super::is_bootstrap_loader(c)))
                                            })
                                        });
                                    if thunk_cross_loader_unsafe
                                        || (cold_indy_call_count < 2
                                            && vm.configuration().batch_compilation())
                                    {
                                        let result = invoke_method_handle_for_indy(
                                            &thread,
                                            &target_method_handle,
                                            parameters,
                                        )
                                        .await?;
                                        return Ok(IndySlowOutcome::Executed {
                                            result,
                                            ret_type,
                                            mark_slow_only: thunk_cross_loader_unsafe,
                                        });
                                    }
                                    let expected_ret_kind = ret_type
                                        .as_ref()
                                        .map_or(FastValueKind::Void, field_type_to_fast_kind);
                                    let sig_matches = thunk_method.parameters().len()
                                        == param_types.len()
                                        && thunk_method
                                            .return_type()
                                            .map_or(FastValueKind::Void, field_type_to_fast_kind)
                                            == expected_ret_kind
                                        && thunk_method
                                            .parameters()
                                            .iter()
                                            .zip(param_types.iter())
                                            .all(|(tp, ft)| {
                                                field_type_to_fast_kind(tp)
                                                    == field_type_to_fast_kind(ft)
                                            });
                                    if sig_matches && let Some(compiler) = vm.compiler() {
                                        let compiled = compiler
                                            .compile_mh_thunk(
                                                &vm,
                                                &thread,
                                                &thunk_owner,
                                                &thunk_method,
                                            )
                                            .await;
                                        let compile_none = compiled.is_none();
                                        if let Some(callee_fn) = compiled
                                            && callee_fn.arg_kinds().len() == param_types.len()
                                            && callee_fn.return_kind() == expected_ret_kind
                                            && callee_fn
                                                .arg_kinds()
                                                .iter()
                                                .zip(param_types.iter())
                                                .all(|(&ak, ft)| ak == field_type_to_fast_kind(ft))
                                        {
                                            let record_inline =
                                                thunk_owner_can_inline(&caller_class, &thunk_owner);
                                            return Ok(IndySlowOutcome::FastDirect {
                                                target_class: thunk_owner.class.clone(),
                                                target_method: thunk_method,
                                                inline_owner: record_inline.then_some(thunk_owner),
                                                callee_fn,
                                                has_receiver_null_check: false,
                                                is_mh_thunk: true,
                                                fallback_mh: Some(target_method_handle),
                                                parameters,
                                            });
                                        }
                                        if compile_none
                                            && (thunk_method.jit_gate_flags()
                                                & Method::JIT_GATE_FAST_REJECTED)
                                                == 0
                                        {
                                            transient_compile_miss = true;
                                        }
                                    }
                                }
                            }
                        }
                    }

                    let result =
                        invoke_method_handle_for_indy(&thread, &target_method_handle, parameters)
                            .await?;
                    Ok(IndySlowOutcome::Executed {
                        result,
                        ret_type,
                        mark_slow_only: ic_state == IndyIc::UNRESOLVED && !transient_compile_miss,
                    })
                },
                move |out| async move {
                    match out {
                        IndySlowOutcome::Constant { value, .. } => Ok(Some(value)),
                        IndySlowOutcome::Executed { result, .. } => Ok(Some(result)),
                        IndySlowOutcome::FastDirect {
                            target_class,
                            target_method,
                            has_receiver_null_check,
                            is_mh_thunk,
                            fallback_mh,
                            parameters,
                            ..
                        } => {
                            if is_mh_thunk && let Some(mh) = fallback_mh {
                                let res =
                                    invoke_method_handle_for_indy(&thread_fin, &mh, parameters)
                                        .await?;
                                return Ok(Some(res));
                            }
                            if has_receiver_null_check
                                && matches!(parameters.first(), None | Some(Value::Object(None)))
                            {
                                return Err(NullPointerException(None).into());
                            }
                            thread_fin
                                .execute_from_fast_jit(
                                    &target_class,
                                    &target_method,
                                    parameters,
                                    None,
                                )
                                .await
                        }
                        IndySlowOutcome::ConstructFast {
                            target_class,
                            ctor_method,
                            parameters,
                            ..
                        } => {
                            let obj =
                                GcObject::try_new_instance_async(&gc_fin, &target_class).await?;
                            let new_val = Value::Object(Some(obj));
                            let mut ctor_params = Vec::with_capacity(parameters.len() + 1);
                            ctor_params.push(new_val.clone());
                            ctor_params.extend(parameters);
                            let _ = thread_fin
                                .execute_from_fast_jit(
                                    &target_class,
                                    &ctor_method,
                                    ctor_params,
                                    None,
                                )
                                .await?;
                            Ok(Some(new_val))
                        }
                    }
                },
            ) else {
                return 0;
            };

            // Always key unrooted IC refs under the unloadable `caller_class_notify` (never under
            // a permanent root class when an unloadable class is inlined into a permanent caller,
            // since `ClassRegistry::trace_marked_full` only traces unloadable classes).
            let ic_owner_class_ptr = if caller_unloadable {
                Arc::as_ptr(&caller_class_notify) as usize
            } else {
                0
            };

            match outcome {
                Ok(IndySlowOutcome::Constant { value, ret_type }) => {
                    let encoded = encode_opt_value(Some(value.clone()), ret_type.as_ref());
                    let object_owner = match value {
                        Value::Object(Some(obj)) => Some(obj),
                        _ => None,
                    };
                    let can_cache_const = object_owner.as_ref().is_none_or(|obj| {
                        obj.object_class().is_ok_and(|c| {
                            super::target_safe_for_caller_ic(&caller_class_notify, &c)
                        })
                    });
                    if can_cache_const {
                        let unrooted_const = caller_unloadable && object_owner.is_some();
                        let mut registered_unrooted = !unrooted_const;
                        if let Some(obj) = &object_owner
                            && let Some(compiler) = vm_ctx.vm.compiler()
                        {
                            if unrooted_const {
                                registered_unrooted = compiler.register_unloadable_ic_ref(
                                    ic_owner_class_ptr,
                                    Value::Object(Some(obj.clone())),
                                );
                            }
                            if registered_unrooted
                                && let Ok(target_class) = obj.object_class()
                                && super::target_safe_for_caller_ic(
                                    &caller_class_notify,
                                    &target_class,
                                )
                                && let Ok(type_id) = target_class.gc_type_id(vm_ctx.gc)
                                && type_id != 0
                            {
                                compiler.record_indy_constant_object(
                                    method_ptr as usize,
                                    site_bci,
                                    target_class,
                                    type_id,
                                    obj.clone(),
                                    encoded,
                                    unrooted_const,
                                    ic_owner_class_ptr,
                                );
                            }
                        }
                        if registered_unrooted {
                            let ic_strong_owner = if unrooted_const { None } else { object_owner };
                            populate_indy_constant(
                                ic,
                                ic_table,
                                call_epoch,
                                encoded,
                                ic_strong_owner,
                            );
                            notify_indy_ic_population(
                                vm_ctx.vm,
                                ic_table,
                                &caller_class_notify,
                                &caller_method_notify,
                                root_caller_class_ptr,
                                root_caller_method_ptr,
                            );
                        }
                    } else {
                        if let Some(obj) = &object_owner {
                            vm_ctx.gc.shade_flat_header(obj.header_ptr());
                        }
                        populate_indy_slow_only(ic, ic_table, call_epoch);
                    }
                    encoded as i64
                }
                Ok(IndySlowOutcome::ConstructFast {
                    target_class,
                    ctor_method,
                    type_id,
                    alloc_size,
                    ctor_fn,
                    ..
                }) => {
                    if super::target_safe_for_caller_ic(&caller_class_notify, &target_class)
                        && let Some(compiler) = vm_ctx.vm.compiler()
                    {
                        compiler.record_indy_construct(
                            method_ptr as usize,
                            site_bci,
                            target_class.clone(),
                            ctor_method,
                            type_id,
                            alloc_size,
                        );
                    }
                    let ctor_fn_addr = ctor_fn.entry_point_addr();
                    populate_indy_construct(
                        ic,
                        ic_table,
                        call_epoch,
                        target_class,
                        type_id,
                        alloc_size,
                        &ctor_fn,
                    );
                    if let Some(compiler) = vm_ctx.vm.compiler() {
                        compiler.record_ic_callee_edge(ctor_fn_addr, ic_table);
                    }
                    notify_indy_ic_population(
                        vm_ctx.vm,
                        ic_table,
                        &caller_class_notify,
                        &caller_method_notify,
                        root_caller_class_ptr,
                        root_caller_method_ptr,
                    );
                    let _ = (jit_ctx, vm_ctx);
                    // SAFETY: `ctx` is live and `&mut FastJitContext`/`&mut FastVmContext` were dropped.
                    unsafe {
                        execute_construct_fast(
                            ctx,
                            bci,
                            type_id,
                            alloc_size as usize,
                            ctor_fn_addr,
                            &raw_args,
                        )
                    }
                }
                Ok(IndySlowOutcome::FastDirect {
                    target_method,
                    inline_owner,
                    callee_fn,
                    has_receiver_null_check,
                    ..
                }) => {
                    let mut thunk_consts_live = true;
                    if let Some(target_owner) = inline_owner
                        && let Some(compiler) = vm_ctx.vm.compiler()
                    {
                        if caller_unloadable && let Some(thunk) = &target_owner.mh_thunk {
                            for (chv, _) in thunk.const_objects.values() {
                                if !compiler
                                    .register_unloadable_ic_chv(ic_owner_class_ptr, chv.clone())
                                {
                                    thunk_consts_live = false;
                                    break;
                                }
                            }
                        }
                        if thunk_consts_live {
                            compiler.record_indy_direct_call(
                                method_ptr as usize,
                                site_bci,
                                target_owner,
                                target_method,
                                has_receiver_null_check,
                            );
                        }
                    }
                    let callee_fn_addr = callee_fn.entry_point_addr();
                    if thunk_consts_live {
                        populate_indy_direct(
                            ic,
                            ic_table,
                            call_epoch,
                            &callee_fn,
                            has_receiver_null_check,
                        );
                        if let Some(compiler) = vm_ctx.vm.compiler() {
                            compiler.record_ic_callee_edge(callee_fn_addr, ic_table);
                        }
                        notify_indy_ic_population(
                            vm_ctx.vm,
                            ic_table,
                            &caller_class_notify,
                            &caller_method_notify,
                            root_caller_class_ptr,
                            root_caller_method_ptr,
                        );
                    }
                    if has_receiver_null_check && raw_args.first().copied().unwrap_or(0) == 0 {
                        record_error(jit_ctx, vm_ctx, bci, NullPointerException(None).into());
                        return 0;
                    }
                    // SAFETY: `jit_ctx` is live and synced in, and caller's ShadowFrame roots args.
                    let ret = unsafe {
                        with_fast_jit_reentry_stack(jit_ctx, vm_ctx.thread, |ctx| {
                            callee_fn.call_raw(ctx, &raw_args)
                        })
                    };
                    ret as i64
                }
                Ok(IndySlowOutcome::Executed {
                    result,
                    ret_type,
                    mark_slow_only,
                }) => {
                    if mark_slow_only {
                        populate_indy_slow_only(ic, ic_table, call_epoch);
                    }
                    encode_opt_value(Some(result), ret_type.as_ref()) as i64
                }
                Err(err) => {
                    record_error(jit_ctx, vm_ctx, bci, err);
                    0
                }
            }
        }),
    )
}

fn direct_inline_owner(
    caller_class: &Arc<Class>,
    target_class: &Arc<Class>,
    target_method: &Arc<Method>,
    is_intrinsic: bool,
) -> Option<Arc<CompiledClassOwner>> {
    if is_intrinsic
        || target_method.is_native()
        || (!super::target_safe_for_caller_ic(caller_class, target_class)
            && !target_class.is_hidden())
    {
        return None;
    }
    Some(Arc::new(CompiledClassOwner {
        class: target_class.clone(),
        class_file: target_method
            .class_file()
            .cloned()
            .unwrap_or_else(|| target_class.current_class_file()),
        mh_thunk: None,
    }))
}

fn thunk_owner_can_inline(caller_class: &Arc<Class>, thunk_owner: &CompiledClassOwner) -> bool {
    let Some(thunk) = thunk_owner.mh_thunk.as_ref() else {
        return true;
    };
    !thunk.has_unloadable_refs
        || thunk
            .referenced_classes
            .iter()
            .all(|c| super::target_safe_for_caller_ic(caller_class, c) || c.is_hidden())
}

fn notify_indy_ic_population(
    vm: &VM,
    ic_table: &FastIcTable,
    caller_class: &Arc<Class>,
    caller_method: &Arc<Method>,
    root_caller_class_ptr: usize,
    root_caller_method_ptr: usize,
) {
    let Some(compiler) = vm.compiler() else {
        return;
    };
    let caller_has_loop = ristretto_jit::fast::FastCompiler::has_loop(caller_method.definition());
    if root_caller_class_ptr != 0 && root_caller_method_ptr != 0 {
        // SAFETY: `root_caller_class_ptr` and `root_caller_method_ptr` live in the active
        // `FastShadowFrame` and are retained by `ic_table.owners`.
        let root_owner = unsafe { arc_owner_from_ptr(root_caller_class_ptr as *const u8) };
        if root_owner.mh_thunk.is_none() {
            // SAFETY: retained by `ic_table.owners`.
            let root_method = unsafe { arc_method_from_ptr(root_caller_method_ptr) };
            let root_has_loop = ic_table.has_loops()
                || caller_has_loop
                || ristretto_jit::fast::FastCompiler::has_loop(root_method.definition());
            let promote_compact_loop_now = !cfg!(target_family = "wasm")
                && root_has_loop
                && root_method.code().len() <= 200
                && !crate::jit::is_jdk_class_name(root_owner.class.name());
            if (!vm.configuration().batch_compilation() && root_has_loop)
                || promote_compact_loop_now
            {
                compiler.maybe_enqueue_tier2_from_ic(vm, &root_owner.class, &root_method);
            } else {
                compiler.register_reopt_candidate(&root_owner.class, &root_method);
            }
        }
    }
    if root_caller_method_ptr != Arc::as_ptr(caller_method) as usize {
        let promote_compact_caller = !cfg!(target_family = "wasm")
            && caller_has_loop
            && caller_method.code().len() <= 200
            && !crate::jit::is_jdk_class_name(caller_class.name());
        if (!vm.configuration().batch_compilation() && caller_has_loop) || promote_compact_caller {
            compiler.maybe_enqueue_tier2_from_ic(vm, caller_class, caller_method);
        } else {
            compiler.register_reopt_candidate(caller_class, caller_method);
        }
    }
}

enum IndySlowOutcome {
    Constant {
        value: Value,
        ret_type: Option<FieldType>,
    },
    ConstructFast {
        target_class: Arc<Class>,
        ctor_method: Arc<Method>,
        type_id: u32,
        alloc_size: u32,
        ctor_fn: Arc<FastFunction>,
        parameters: Vec<Value>,
    },
    FastDirect {
        target_class: Arc<Class>,
        target_method: Arc<Method>,
        inline_owner: Option<Arc<CompiledClassOwner>>,
        callee_fn: Arc<FastFunction>,
        has_receiver_null_check: bool,
        is_mh_thunk: bool,
        fallback_mh: Option<Value>,
        parameters: Vec<Value>,
    },
    Executed {
        result: Value,
        ret_type: Option<FieldType>,
        mark_slow_only: bool,
    },
}

/// # Safety
/// `ctx` must point to the live `FastJitContext` pinned on `execute_fast`'s stack, with no active
/// `&mut FastJitContext` or `&mut FastVmContext` references live in the caller.
unsafe fn execute_construct_fast(
    ctx: *mut FastJitContext,
    bci: i32,
    type_id: u32,
    alloc_size: usize,
    ctor_fn_addr: usize,
    raw_args: &[u64],
) -> i64 {
    // SAFETY: caller guarantees `ctx` is live and unaliased.
    let href = match unsafe { alloc_flat_slow_raw(ctx, alloc_size, type_id, 0, 0) } {
        Ok(href) => href,
        Err(err) => {
            // SAFETY: `alloc_flat_slow_raw` has returned.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            record_error(jit_ctx, vm_ctx, bci, err.into());
            return 0;
        }
    };

    // Root the newly allocated instance across the constructor call in case `<init>` triggers GC.
    let (new_obj_root, thread) = {
        // SAFETY: `vm_ctx` outlives `jit_ctx` and we take only a shared reference to clone `gc`.
        let vm_ctx = unsafe { &*(*ctx).vm_ctx.cast::<super::FastVmContext<'_>>() };
        (
            GcObject::from_live_header_rooted(vm_ctx.gc, href.0),
            vm_ctx.thread,
        )
    };
    let new_obj_bits = href.0 as usize as u64;
    let mut stack_buf = [0u64; 8];
    let mut heap_buf = Vec::new();
    let ctor_args: &[u64] = if let Some((first, tail)) = stack_buf.split_first_mut()
        && let Some(rest) = tail.get_mut(..raw_args.len())
    {
        *first = new_obj_bits;
        rest.copy_from_slice(raw_args);
        stack_buf.get(..=raw_args.len()).unwrap_or(&[])
    } else {
        heap_buf.reserve(raw_args.len() + 1);
        heap_buf.push(new_obj_bits);
        heap_buf.extend_from_slice(raw_args);
        &heap_buf
    };

    // SAFETY: `ctor_fn_addr` is owned by `ic_table` (or the caller's `Arc<FastFunction>`),
    // `ctx` is live and synced in, `new_obj_root` roots `this`, and the caller's
    // `ShadowFrame` roots all reference entries in `raw_args`.
    let _ = unsafe {
        with_fast_jit_reentry_stack(ctx, thread, |jit_ctx| {
            FastFunction::call_raw_addr(ctor_fn_addr, jit_ctx, ctor_args)
        })
    };
    // SAFETY: `call_raw_addr` has returned.
    let result = if unsafe { (*ctx).pending_exception } != 0 {
        0
    } else {
        new_obj_bits as i64
    };
    drop(new_obj_root);
    result
}

fn try_read_standard_call_site_target(call_site: &Value) -> Option<Value> {
    let obj = call_site.as_object_ref().ok()?;
    let cls_name = obj.class().name();
    match cls_name {
        "java/lang/invoke/ConstantCallSite" => {
            let is_frozen = obj
                .value("isFrozen")
                .ok()
                .and_then(|v| v.as_bool().ok())
                .unwrap_or(false);
            if !is_frozen {
                return None;
            }
            obj.value("target").ok().filter(|v| !v.is_null())
        }
        "java/lang/invoke/MutableCallSite" => obj.value("target").ok().filter(|v| !v.is_null()),
        "java/lang/invoke/VolatileCallSite" => {
            let slot = obj.class().object_field_offset("target").ok()?;
            obj.value_at_slot_ordered(slot, Ordering::SeqCst)
                .ok()
                .filter(|v| !v.is_null())
        }
        _ => None,
    }
}

fn is_frozen_constant_call_site(call_site: &Value) -> bool {
    let Ok(obj) = call_site.as_object_ref() else {
        return false;
    };
    if obj.class().name() != "java/lang/invoke/ConstantCallSite" {
        return false;
    }
    obj.value("isFrozen")
        .ok()
        .and_then(|v| v.as_bool().ok())
        .unwrap_or(false)
}

#[cfg(all(test, not(target_family = "wasm")))]
fn is_holder_class(class_name: &str) -> bool {
    let normalized = class_name.replace('.', "/");
    matches!(
        normalized.as_str(),
        "java/lang/invoke/DirectMethodHandle$Holder"
            | "java/lang/invoke/DelegatingMethodHandle$Holder"
            | "java/lang/invoke/Invokers$Holder"
            | "java/lang/invoke/LambdaForm$Holder"
            | "java/lang/invoke/MethodHandle"
    ) || normalized.starts_with("java/lang/invoke/LambdaForm$")
}

#[cfg(all(test, not(target_family = "wasm")))]
async fn resolve_member_descriptor(
    thread: &Arc<Thread>,
    member_type_val: Option<Value>,
    member_desc_val: Option<Value>,
) -> Option<String> {
    if let Some(type_val) = member_type_val
        && !type_val.is_null()
    {
        if let Ok(s) = type_val.as_string() {
            return Some(s);
        }
        if type_val
            .as_object_ref()
            .is_ok_and(|o| o.class().name() == "java/lang/invoke/MethodType")
        {
            return match thread
                .try_invoke(
                    "java/lang/invoke/MethodType",
                    "toMethodDescriptorString()Ljava/lang/String;",
                    &[type_val],
                )
                .await
            {
                Ok(v) => v.as_string().ok(),
                Err(_) => None,
            };
        }
    }
    if let Some(desc_val) = member_desc_val
        && let Ok(s) = desc_val.as_string()
    {
        Some(s)
    } else {
        None
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
#[expect(
    clippy::too_many_lines,
    reason = "validates DirectMethodHandle$Constructor target class, layout, exact constructor signature, and compiles <init>"
)]
async fn try_resolve_constructor_fast(
    vm: &Arc<VM>,
    thread: &Arc<Thread>,
    gc: &Arc<ristretto_gc::GarbageCollector>,
    target_mh: &Value,
    param_types: &[FieldType],
    ret_type: Option<&FieldType>,
) -> crate::Result<Option<(Arc<Class>, Arc<Method>, u32, u32, Arc<FastFunction>)>> {
    if !matches!(ret_type, Some(FieldType::Object(_))) {
        return Ok(None);
    }

    let (instance_class_val, init_name, init_type_val, init_desc_val) = {
        let Ok(mh_obj) = target_mh.as_object_ref() else {
            return Ok(None);
        };
        if mh_obj.class().name() != "java/lang/invoke/DirectMethodHandle$Constructor" {
            return Ok(None);
        }
        let Ok(instance_class_val) = mh_obj.value("instanceClass") else {
            return Ok(None);
        };
        if instance_class_val.is_null() {
            return Ok(None);
        }
        let Ok(init_val) = mh_obj.value("initMethod") else {
            return Ok(None);
        };
        if init_val.is_null() {
            return Ok(None);
        }
        let Ok(init_member) = init_val.as_object_ref() else {
            return Ok(None);
        };
        let Ok(name) = init_member.value("name").and_then(|v| v.as_string()) else {
            return Ok(None);
        };
        let init_type = init_member.value("type").ok();
        let init_desc = init_member.value("descriptor").ok();
        (instance_class_val, name, init_type, init_desc)
    };

    if init_name != "<init>" {
        return Ok(None);
    }

    let Ok(target_class) =
        ristretto_intrinsics::java::lang::class::get_class_no_init(&**thread, &instance_class_val)
            .await
    else {
        return Ok(None);
    };
    if mh_compile::is_holder_class(target_class.name()) || check_new_target(&target_class).is_err()
    {
        return Ok(None);
    }
    if !target_class.is_initialized()? {
        thread.initialize_class(&target_class).await?;
    }

    let layout = target_class.instance_layout()?;
    let instance_size = layout.instance_size;
    if layout.reference_kind.is_some()
        || (instance_size as usize) > ristretto_gc::arena::MAX_IMMIX_OBJECT_SIZE
    {
        return Ok(None);
    }

    let Some(member_descriptor) =
        resolve_member_descriptor(thread, init_type_val, init_desc_val).await
    else {
        return Ok(None);
    };
    let member_desc_java = JavaStr::cow_from_str(&member_descriptor);
    let Ok((m_params, m_ret)) = FieldType::parse_method_descriptor(&member_desc_java) else {
        return Ok(None);
    };
    if m_ret.is_some() || m_params.len() != param_types.len() {
        return Ok(None);
    }
    for (mp, ip) in m_params.iter().zip(param_types.iter()) {
        if mp != ip {
            // Only accept widening reference conversions (e.g. `DirectMethodHandle$Constructor`
            // after `asType` narrowing a parameter to a subtype of the constructor's parameter).
            let (
                FieldType::Object(_) | FieldType::Array(_),
                FieldType::Object(_) | FieldType::Array(_),
            ) = (mp, ip)
            else {
                return Ok(None);
            };
            let mp_name = match mp {
                FieldType::Object(n) => n.to_str_lossy().into_owned(),
                FieldType::Array(_) => mp.descriptor(),
                FieldType::Base(_) => return Ok(None),
            };
            if mp_name != "java/lang/Object" {
                let ip_name = match ip {
                    FieldType::Object(n) => n.to_str_lossy().into_owned(),
                    FieldType::Array(_) => ip.descriptor(),
                    FieldType::Base(_) => return Ok(None),
                };
                let mp_jstr = JavaStr::cow_from_str(&mp_name);
                let Ok(mp_cls) = thread.load_referenced_class(&target_class, &mp_jstr).await else {
                    return Ok(None);
                };
                let ip_jstr = JavaStr::cow_from_str(&ip_name);
                let Ok(ip_cls) = thread.load_referenced_class(&target_class, &ip_jstr).await else {
                    return Ok(None);
                };
                if !mp_cls.is_assignable_from(&**thread, &ip_cls).await? {
                    return Ok(None);
                }
            }
        }
    }

    let Ok(resolved) = target_class.resolve_method("<init>", &member_descriptor) else {
        return Ok(None);
    };
    if resolved.method.is_static() || resolved.declaring_class.name() != target_class.name() {
        return Ok(None);
    }
    if vm.method_registry().has_any_entry(
        resolved.declaring_class.name(),
        resolved.method.name(),
        resolved.method.descriptor(),
    ) {
        return Ok(None);
    }

    let Some(compiler) = vm.compiler() else {
        return Ok(None);
    };
    let Some(ctor_fn) = compiler
        .compile_fast_eager(vm, thread, &resolved.declaring_class, &resolved.method)
        .await
    else {
        return Ok(None);
    };

    if ctor_fn.return_kind() != FastValueKind::Void
        || ctor_fn.arg_kinds().len() != param_types.len() + 1
        || ctor_fn.arg_kinds().first() != Some(&FastValueKind::Object)
    {
        return Ok(None);
    }
    for (&actual_kind, ft) in ctor_fn.arg_kinds().iter().skip(1).zip(param_types.iter()) {
        if actual_kind != field_type_to_fast_kind(ft) {
            return Ok(None);
        }
    }

    let type_id = target_class.gc_type_id(gc)?;
    Ok(Some((
        target_class,
        resolved.method,
        type_id,
        instance_size,
        ctor_fn,
    )))
}

#[cfg(all(test, not(target_family = "wasm")))]
#[expect(
    clippy::too_many_lines,
    reason = "validates DirectMethodHandle target kind, class initialization, exact signature, and compiles FastFunction"
)]
async fn try_resolve_direct_fast(
    vm: &Arc<VM>,
    thread: &Arc<Thread>,
    target_mh: &Value,
    indy_desc_str: &str,
    param_types: &[FieldType],
    ret_type: Option<&FieldType>,
    caller_unloadable: bool,
) -> crate::Result<Option<(Arc<Class>, Arc<Method>, Arc<FastFunction>, bool)>> {
    let (mh_class, member_class_val, member_type_val, member_name, member_desc_val, flags) = {
        let Ok(mh_obj) = target_mh.as_object_ref() else {
            return Ok(None);
        };
        let mh_class = mh_obj.class().name().to_owned();
        if !matches!(
            mh_class.as_str(),
            "java/lang/invoke/DirectMethodHandle"
                | "java/lang/invoke/DirectMethodHandle$Special"
                | "java/lang/invoke/DirectMethodHandle$EnsureInitialized"
        ) {
            return Ok(None);
        }
        let Ok(member_val) = mh_obj.value("member") else {
            return Ok(None);
        };
        if member_val.is_null() {
            return Ok(None);
        }
        let Ok(member) = member_val.as_object_ref() else {
            return Ok(None);
        };
        let Ok(clazz) = member.value("clazz") else {
            return Ok(None);
        };
        let member_type = member.value("type").ok();
        let Ok(name) = member.value("name").and_then(|v| v.as_string()) else {
            return Ok(None);
        };
        let member_desc = member.value("descriptor").ok();
        let Ok(flags) = member.value("flags").and_then(|v| v.as_i32()) else {
            return Ok(None);
        };
        (mh_class, clazz, member_type, name, member_desc, flags)
    };
    let _ = mh_class;

    let ref_kind_bits = (flags
        & (MemberNameFlags::REFERENCE_KIND_MASK.bits()
            << MemberNameFlags::REFERENCE_KIND_SHIFT.bits()))
        >> MemberNameFlags::REFERENCE_KIND_SHIFT.bits();
    let Ok(ref_kind_u8) = u8::try_from(ref_kind_bits) else {
        return Ok(None);
    };
    let Ok(ref_kind) = ReferenceKind::try_from(ref_kind_u8) else {
        return Ok(None);
    };
    if !matches!(
        ref_kind,
        ReferenceKind::InvokeStatic | ReferenceKind::InvokeSpecial | ReferenceKind::InvokeVirtual
    ) {
        return Ok(None);
    }

    let Ok(target_class) =
        ristretto_intrinsics::java::lang::class::get_class_no_init(&**thread, &member_class_val)
            .await
    else {
        return Ok(None);
    };
    if is_holder_class(target_class.name()) {
        return Ok(None);
    }

    let Some(member_descriptor) =
        resolve_member_descriptor(thread, member_type_val, member_desc_val).await
    else {
        return Ok(None);
    };

    let (resolved, has_receiver_null_check) = match ref_kind {
        ReferenceKind::InvokeStatic => {
            if member_descriptor != indy_desc_str {
                return Ok(None);
            }
            let Ok(resolved) = target_class.resolve_method(&member_name, &member_descriptor) else {
                return Ok(None);
            };
            if !resolved.method.is_static() {
                return Ok(None);
            }
            if !resolved.declaring_class.is_initialized()? {
                thread.initialize_class(&resolved.declaring_class).await?;
            }
            (resolved, false)
        }
        ReferenceKind::InvokeSpecial | ReferenceKind::InvokeVirtual => {
            if member_name == "<init>" {
                return Ok(None);
            }
            let Some(FieldType::Object(recv_name)) = param_types.first() else {
                return Ok(None);
            };
            if recv_name.as_str() != Some(target_class.name()) {
                return Ok(None);
            }
            let member_desc_java = JavaStr::cow_from_str(&member_descriptor);
            let Ok((m_params, m_ret)) = FieldType::parse_method_descriptor(&member_desc_java)
            else {
                return Ok(None);
            };
            if param_types.get(1..) != Some(m_params.as_slice()) || m_ret.as_ref() != ret_type {
                return Ok(None);
            }
            let Ok(resolved) = target_class.resolve_method(&member_name, &member_descriptor) else {
                return Ok(None);
            };
            if resolved.method.is_static() {
                return Ok(None);
            }
            if ref_kind == ReferenceKind::InvokeVirtual {
                let class_final = target_class
                    .class_file()
                    .access_flags
                    .contains(ClassAccessFlags::FINAL);
                let method_final = resolved
                    .method
                    .access_flags()
                    .contains(MethodAccessFlags::FINAL);
                if !(class_final || method_final || resolved.method.is_private()) {
                    return Ok(None);
                }
            }
            (resolved, true)
        }
        _ => return Ok(None),
    };

    if !caller_unloadable && resolved.declaring_class.is_unloadable() {
        return Ok(None);
    }
    let Some(compiler) = vm.compiler() else {
        return Ok(None);
    };
    let callee_fn = if let Some(intrinsic) = vm
        .method_registry()
        .bind(resolved.declaring_class.name(), &resolved.method)?
    {
        compiler.compile_sync_intrinsic(
            thread,
            &resolved.declaring_class,
            &resolved.method,
            intrinsic,
        )
    } else {
        compiler
            .compile_fast_eager(vm, thread, &resolved.declaring_class, &resolved.method)
            .await
    };
    let Some(callee_fn) = callee_fn else {
        return Ok(None);
    };

    let expected_ret_kind = ret_type.map_or(FastValueKind::Void, field_type_to_fast_kind);
    if callee_fn.arg_kinds().len() != param_types.len()
        || callee_fn.return_kind() != expected_ret_kind
    {
        return Ok(None);
    }
    for (&actual_kind, ft) in callee_fn.arg_kinds().iter().zip(param_types.iter()) {
        if actual_kind != field_type_to_fast_kind(ft) {
            return Ok(None);
        }
    }

    Ok(Some((
        resolved.declaring_class,
        resolved.method,
        callee_fn,
        has_receiver_null_check,
    )))
}

fn populate_indy_constant(
    ic: &IndyIc,
    ic_table: &FastIcTable,
    call_epoch: u64,
    payload: u64,
    object_owner: Option<GcObject>,
) {
    if ic_table.call_epoch() != call_epoch {
        return;
    }
    if ic
        .lock
        .compare_exchange(0, 1, Ordering::SeqCst, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    if ic_table.call_epoch() == call_epoch && ic.state.load(Ordering::Acquire) == IndyIc::UNRESOLVED
    {
        if let Some(obj) = object_owner {
            ic_table.retain_owner(Arc::new(obj));
        }
        ic.payload.store(payload, Ordering::Release);
        ic.state.store(IndyIc::CONSTANT_VALUE, Ordering::Release);
    }
    ic.lock.store(0, Ordering::Release);
}

fn populate_indy_construct(
    ic: &IndyIc,
    ic_table: &FastIcTable,
    call_epoch: u64,
    target_class: Arc<Class>,
    type_id: u32,
    alloc_size: u32,
    ctor_fn: &Arc<FastFunction>,
) {
    if ic_table.call_epoch() != call_epoch {
        return;
    }
    if ic
        .lock
        .compare_exchange(0, 1, Ordering::SeqCst, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    if ic_table.call_epoch() == call_epoch && ic.state.load(Ordering::Acquire) == IndyIc::UNRESOLVED
    {
        ic_table.retain_owner(target_class);
        ic_table.retain_owner(ctor_fn.clone());
        let packed = u64::from(type_id) | (u64::from(alloc_size) << 32);
        ic.fn_ptr
            .store(ctor_fn.entry_point_addr(), Ordering::Release);
        ic.payload.store(packed, Ordering::Release);
        ic.state.store(IndyIc::CONSTRUCT_FAST, Ordering::Release);
    }
    ic.lock.store(0, Ordering::Release);
}

fn populate_indy_direct(
    ic: &IndyIc,
    ic_table: &FastIcTable,
    call_epoch: u64,
    callee_fn: &Arc<FastFunction>,
    has_receiver_null_check: bool,
) {
    if ic_table.call_epoch() != call_epoch {
        return;
    }
    if ic
        .lock
        .compare_exchange(0, 1, Ordering::SeqCst, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    if ic_table.call_epoch() == call_epoch && ic.state.load(Ordering::Acquire) == IndyIc::UNRESOLVED
    {
        ic_table.retain_owner(callee_fn.clone());
        ic.fn_ptr
            .store(callee_fn.entry_point_addr(), Ordering::Release);
        let state = if has_receiver_null_check {
            IndyIc::DIRECT_RECEIVER_FAST
        } else {
            IndyIc::DIRECT_STATIC_FAST
        };
        ic.state.store(state, Ordering::Release);
    }
    ic.lock.store(0, Ordering::Release);
}

fn populate_indy_slow_only(ic: &IndyIc, ic_table: &FastIcTable, call_epoch: u64) {
    if ic_table.call_epoch() != call_epoch {
        return;
    }
    if ic
        .lock
        .compare_exchange(0, 1, Ordering::SeqCst, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    if ic_table.call_epoch() == call_epoch && ic.state.load(Ordering::Acquire) == IndyIc::UNRESOLVED
    {
        ic.state.store(IndyIc::SLOW_ONLY, Ordering::Release);
    }
    ic.lock.store(0, Ordering::Release);
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;
    use crate::JavaObject;
    use ristretto_classfile::BaseType;
    use ristretto_types::Thread as _;

    #[expect(
        clippy::too_many_lines,
        reason = "exercises member descriptor and direct-fast indy resolution branches"
    )]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn indy_member_descriptor_and_direct_fast_resolution_paths() -> crate::Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();

        // 1. resolve_member_descriptor across String type, MethodType, fallback descriptor, and None.
        let str_desc = "(I)I".to_object(&thread).await?;
        assert_eq!(
            resolve_member_descriptor(&thread, Some(str_desc.clone()), None).await,
            Some("(I)I".to_owned())
        );
        assert_eq!(
            resolve_member_descriptor(&thread, None, Some(str_desc)).await,
            Some("(I)I".to_owned())
        );
        assert_eq!(resolve_member_descriptor(&thread, None, None).await, None);

        let int_cls = thread.class("int").await?.to_object(&thread).await?;
        let zero_arg_int_mt = thread
            .try_invoke(
                "java/lang/invoke/MethodType",
                "methodType(Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
                std::slice::from_ref(&int_cls),
            )
            .await?;
        assert_eq!(
            resolve_member_descriptor(&thread, Some(zero_arg_int_mt.clone()), None).await,
            Some("()I".to_owned())
        );

        let lookup = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "publicLookup()Ljava/lang/invoke/MethodHandles$Lookup;",
                &[] as &[Value],
            )
            .await?;

        // 2. try_resolve_direct_fast with InvokeVirtual on final class (`String.length()I`)
        //    -> compiles with receiver null-check (`has_receiver_null_check == true`).
        let str_cls = thread
            .class("java/lang/String")
            .await?
            .to_object(&thread)
            .await?;
        let len_name = "length".to_object(&thread).await?;
        let len_mh = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles$Lookup",
                "findVirtual(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[lookup.clone(), str_cls.clone(), len_name, zero_arg_int_mt.clone()],
            )
            .await?;
        let str_ft = FieldType::Object(JavaStr::cow_from_str("java/lang/String").into_owned());
        let int_ft = FieldType::Base(BaseType::Int);
        let direct_virt = try_resolve_direct_fast(
            &vm,
            &thread,
            &len_mh,
            "(Ljava/lang/String;)I",
            std::slice::from_ref(&str_ft),
            Some(&int_ft),
            false,
        )
        .await?;
        assert!(matches!(direct_virt, Some((_, _, _, true))));

        // Mismatched receiver class or param arity returns Ok(None).
        let obj_ft = FieldType::Object(JavaStr::cow_from_str("java/lang/Object").into_owned());
        assert!(
            try_resolve_direct_fast(
                &vm,
                &thread,
                &len_mh,
                "(Ljava/lang/Object;)I",
                std::slice::from_ref(&obj_ft),
                Some(&int_ft),
                false,
            )
            .await?
            .is_none()
        );
        assert!(
            try_resolve_direct_fast(&vm, &thread, &len_mh, "()I", &[], Some(&int_ft), false)
                .await?
                .is_none()
        );

        // 3. try_resolve_direct_fast with non-final virtual method (`Object.hashCode()I`) -> None.
        let obj_cls = thread
            .class("java/lang/Object")
            .await?
            .to_object(&thread)
            .await?;
        let hash_name = "hashCode".to_object(&thread).await?;
        let hash_mh = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles$Lookup",
                "findVirtual(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[lookup.clone(), obj_cls, hash_name, zero_arg_int_mt],
            )
            .await?;
        assert!(
            try_resolve_direct_fast(
                &vm,
                &thread,
                &hash_mh,
                "(Ljava/lang/Object;)I",
                std::slice::from_ref(&obj_ft),
                Some(&int_ft),
                false,
            )
            .await?
            .is_none()
        );

        // 4. try_resolve_direct_fast with InvokeStatic sync intrinsic (`Float.floatToRawIntBits(F)I`).
        let float_cls = thread.class("float").await?.to_object(&thread).await?;
        let float_to_int_mt = thread
            .try_invoke(
                "java/lang/invoke/MethodType",
                "methodType(Ljava/lang/Class;Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
                &[int_cls, float_cls],
            )
            .await?;
        let jfloat_cls = thread
            .class("java/lang/Float")
            .await?
            .to_object(&thread)
            .await?;
        let raw_bits_name = "floatToRawIntBits".to_object(&thread).await?;
        let raw_bits_mh = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles$Lookup",
                "findStatic(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[lookup, jfloat_cls, raw_bits_name, float_to_int_mt],
            )
            .await?;
        let float_ft = FieldType::Base(BaseType::Float);
        let direct_intrinsic = try_resolve_direct_fast(
            &vm,
            &thread,
            &raw_bits_mh,
            "(F)I",
            std::slice::from_ref(&float_ft),
            Some(&int_ft),
            false,
        )
        .await?;
        assert!(matches!(direct_intrinsic, Some((_, _, _, false))));

        // 5. Non-DirectMethodHandle / non-object return rejections.
        assert!(
            try_resolve_direct_fast(&vm, &thread, &Value::Object(None), "()V", &[], None, false)
                .await?
                .is_none()
        );
        assert!(
            try_resolve_direct_fast(&vm, &thread, &str_cls, "()V", &[], None, false)
                .await?
                .is_none()
        );
        assert!(
            try_resolve_constructor_fast(&vm, &thread, gc, &len_mh, &[], None)
                .await?
                .is_none()
        );
        assert!(
            try_resolve_constructor_fast(&vm, &thread, gc, &len_mh, &[], Some(&str_ft))
                .await?
                .is_none()
        );
        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        clippy::similar_names,
        reason = "exercises try_resolve_constructor_fast, VolatileCallSite, populate_indy_constant/slow_only"
    )]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn indy_constructor_fast_volatile_callsite_and_ic_population() -> crate::Result<()> {
        use ristretto_classfile::attributes::Attribute;
        use ristretto_classfile::{
            ClassAccessFlags, ClassFile, ConstantPool, Field, FieldAccessFlags, JAVA_17, Method,
            MethodAccessFlags,
        };
        use ristretto_classloader::{Class, Reference};

        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let object_cls = thread.class("java/lang/Object").await?;

        // Class with non-trivial constructor `(CharSequence, [Ljava/lang/Object;, I)V`.
        let ctor_box = {
            let mut cp = ConstantPool::default();
            let this_cls = cp.add_class("FastIndyCtorBox")?;
            let super_cls = cp.add_class("java/lang/Object")?;
            let obj_init = cp.add_method_ref(super_cls, "<init>", "()V")?;
            let f_cs = cp.add_utf8("cs")?;
            let d_cs = cp.add_utf8("Ljava/lang/CharSequence;")?;
            let f_arr = cp.add_utf8("arr")?;
            let d_arr = cp.add_utf8("[Ljava/lang/Object;")?;
            let f_n = cp.add_utf8("n")?;
            let d_n = cp.add_utf8("I")?;
            let fr_cs = cp.add_field_ref(this_cls, "cs", "Ljava/lang/CharSequence;")?;
            let fr_arr = cp.add_field_ref(this_cls, "arr", "[Ljava/lang/Object;")?;
            let fr_n = cp.add_field_ref(this_cls, "n", "I")?;
            let init_name = cp.add_utf8("<init>")?;
            let init_desc = cp.add_utf8("(Ljava/lang/CharSequence;[Ljava/lang/Object;I)V")?;
            let code_utf8 = cp.add_utf8("Code")?;
            let cls = Class::from(
                None,
                ClassFile {
                    version: JAVA_17,
                    constant_pool: cp,
                    access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                    this_class: this_cls,
                    super_class: super_cls,
                    fields: vec![
                        Field {
                            access_flags: FieldAccessFlags::PUBLIC,
                            name_index: f_cs,
                            descriptor_index: d_cs,
                            field_type: FieldType::Object(
                                JavaStr::cow_from_str("java/lang/CharSequence").into_owned(),
                            ),
                            attributes: Vec::new(),
                        },
                        Field {
                            access_flags: FieldAccessFlags::PUBLIC,
                            name_index: f_arr,
                            descriptor_index: d_arr,
                            field_type: FieldType::Array(Box::new(FieldType::Object(
                                JavaStr::cow_from_str("java/lang/Object").into_owned(),
                            ))),
                            attributes: Vec::new(),
                        },
                        Field {
                            access_flags: FieldAccessFlags::PUBLIC,
                            name_index: f_n,
                            descriptor_index: d_n,
                            field_type: FieldType::Base(BaseType::Int),
                            attributes: Vec::new(),
                        },
                    ],
                    methods: vec![Method {
                        access_flags: MethodAccessFlags::PUBLIC,
                        name_index: init_name,
                        descriptor_index: init_desc,
                        attributes: vec![Attribute::Code {
                            name_index: code_utf8,
                            max_stack: 4,
                            max_locals: 4,
                            code: vec![
                                ristretto_classfile::attributes::Instruction::Aload_0,
                                ristretto_classfile::attributes::Instruction::Invokespecial(
                                    obj_init,
                                ),
                                ristretto_classfile::attributes::Instruction::Aload_0,
                                ristretto_classfile::attributes::Instruction::Aload_1,
                                ristretto_classfile::attributes::Instruction::Putfield(fr_cs),
                                ristretto_classfile::attributes::Instruction::Aload_0,
                                ristretto_classfile::attributes::Instruction::Aload_2,
                                ristretto_classfile::attributes::Instruction::Putfield(fr_arr),
                                ristretto_classfile::attributes::Instruction::Iinc(3, 2),
                                ristretto_classfile::attributes::Instruction::Aload_0,
                                ristretto_classfile::attributes::Instruction::Iload_3,
                                ristretto_classfile::attributes::Instruction::Putfield(fr_n),
                                ristretto_classfile::attributes::Instruction::Return,
                            ],
                            exception_table: Vec::new(),
                            attributes: Vec::new(),
                        }],
                    }],
                    ..Default::default()
                },
            )?;
            cls.set_parent(Some(object_cls.clone()))?;
            cls.finalize_field_layout()?;
            thread.register_class(cls.clone()).await?;
            cls
        };

        let lookup_cls = thread
            .class("java/lang/invoke/MethodHandles$Lookup")
            .await?;
        let impl_lookup = lookup_cls.static_value("IMPL_LOOKUP")?;
        let cls_arr_cls = thread.class("[Ljava/lang/Class;").await?;
        let void_m = thread.class("void").await?.to_object(&thread).await?;
        let cs_m = thread
            .class("java/lang/CharSequence")
            .await?
            .to_object(&thread)
            .await?;
        let obj_arr_m = thread
            .class("[Ljava/lang/Object;")
            .await?
            .to_object(&thread)
            .await?;
        let int_m = thread.class("int").await?.to_object(&thread).await?;
        let p_arr = Value::new_object(
            gc,
            Reference::try_from((cls_arr_cls, vec![cs_m, obj_arr_m, int_m]))?,
        );
        let ctor_mt = thread
            .try_invoke(
                "java/lang/invoke/MethodType",
                "methodType(Ljava/lang/Class;[Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
                &[void_m, p_arr],
            )
            .await?;
        let ctor_mh = thread
            .try_invoke(
                lookup_cls.name(),
                "findConstructor(Ljava/lang/Class;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[impl_lookup, ctor_box.to_object(&thread).await?, ctor_mt],
            )
            .await?;

        let str_ft = FieldType::Object(JavaStr::cow_from_str("java/lang/String").into_owned());
        let str_arr_ft = FieldType::Array(Box::new(str_ft.clone()));
        let int_ft = FieldType::Base(BaseType::Int);
        let box_ft = FieldType::Object(JavaStr::cow_from_str("FastIndyCtorBox").into_owned());

        // 1. Happy path: subtype `String` -> `CharSequence`, `[String` -> `[Object`, `int`.
        let resolved = try_resolve_constructor_fast(
            &vm,
            &thread,
            gc,
            &ctor_mh,
            &[str_ft.clone(), str_arr_ft.clone(), int_ft.clone()],
            Some(&box_ft),
        )
        .await?;
        assert!(resolved.is_some());

        // 2. Rejections: wrong arity, primitive where ref expected, incompatible ref (`Integer`).
        assert!(
            try_resolve_constructor_fast(
                &vm,
                &thread,
                gc,
                &ctor_mh,
                std::slice::from_ref(&str_ft),
                Some(&box_ft),
            )
            .await?
            .is_none()
        );
        assert!(
            try_resolve_constructor_fast(
                &vm,
                &thread,
                gc,
                &ctor_mh,
                &[int_ft.clone(), str_arr_ft.clone(), int_ft.clone()],
                Some(&box_ft),
            )
            .await?
            .is_none()
        );
        let integer_ft = FieldType::Object(JavaStr::cow_from_str("java/lang/Integer").into_owned());
        assert!(
            try_resolve_constructor_fast(
                &vm,
                &thread,
                gc,
                &ctor_mh,
                &[integer_ft, str_arr_ft, int_ft],
                Some(&box_ft),
            )
            .await?
            .is_none()
        );

        // 3. `try_read_standard_call_site_target` for `VolatileCallSite` and non-CallSite object.
        let vcs = thread
            .object(
                "java/lang/invoke/VolatileCallSite",
                "Ljava/lang/invoke/MethodHandle;",
                std::slice::from_ref(&ctor_mh),
            )
            .await?;
        assert!(try_read_standard_call_site_target(&vcs).is_some());
        assert!(try_read_standard_call_site_target(&Value::Object(None)).is_none());
        let plain_obj = Value::from_object(gc, ristretto_classloader::Object::new(object_cls)?);
        assert!(try_read_standard_call_site_target(&plain_obj).is_none());

        // 4. `populate_indy_constant` & `populate_indy_slow_only`
        let ic_table = FastIcTable::new(0, 0, 0, 0, 0, 1, Vec::new());
        let ic = ic_table.indys.first().expect("indy ic");
        let str_val = "const-indy".to_object(&thread).await?;
        let Value::Object(Some(str_gc)) = str_val else {
            panic!("expected String");
        };
        let payload = str_gc.header_ptr() as usize as u64;
        let epoch = ic_table.call_epoch();
        populate_indy_constant(ic, &ic_table, epoch.wrapping_add(1), payload, None);
        populate_indy_constant(ic, &ic_table, epoch, payload, Some(str_gc));
        assert_eq!(ic.state_value(), IndyIc::CONSTANT_VALUE);
        // Second call hits already-populated branch.
        populate_indy_constant(ic, &ic_table, epoch, payload, None);

        let ic_table2 = FastIcTable::new(0, 0, 0, 0, 0, 1, Vec::new());
        let ic2 = ic_table2.indys.first().expect("indy ic 2");
        let epoch2 = ic_table2.call_epoch();
        populate_indy_slow_only(ic2, &ic_table2, epoch2.wrapping_add(1));
        populate_indy_slow_only(ic2, &ic_table2, epoch2);
        assert_eq!(ic2.state_value(), IndyIc::SLOW_ONLY);
        // Second call hits already-populated branch.
        populate_indy_slow_only(ic2, &ic_table2, epoch2);
        Ok(())
    }
}
