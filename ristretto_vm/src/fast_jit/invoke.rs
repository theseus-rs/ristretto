use super::exceptions::record_error;
use super::{
    arc_method_from_ptr, arc_owner_from_ptr, ctx_and_vm, decode_field_bits, guard_ffi,
    refresh_vector_type_ids, run_async_gc_safe_coop_then, with_fast_jit_stack,
};
use crate::Error::InternalError;
use crate::instruction::method_resolver::resolve_method_ref_for_class_file;
use crate::instruction::{select_interface_target_for_thread, select_virtual_target_for_thread};
use crate::intrinsic_methods::{BoundIntrinsic, IntrinsicMethod};
use crate::method_ref_cache::InvokeKind;
use ristretto_classfile::{ClassAccessFlags, FieldType, JavaStr, MethodAccessFlags};
use ristretto_classloader::{Class, GcObject, Method, Value};
use ristretto_gc::{HeapRef, ObjectHeader};
use ristretto_jit::fast::{
    CallIc, CallIcTarget, FAST_INVOKE_INTERFACE, FAST_INVOKE_SPECIAL, FAST_INVOKE_STATIC,
    FAST_INVOKE_VIRTUAL, FastFunction, FastIcTable, FastJitContext, InvokeSlowSite,
};
use std::sync::Arc;
use std::sync::atomic::Ordering;

#[expect(
    clippy::too_many_lines,
    reason = "unified invoke slow path resolving static/special/virtual/interface targets and populating CallIc"
)]
pub(super) extern "C" fn jit_fast_invoke_slow(
    ctx: *mut FastJitContext,
    site_ptr: *const InvokeSlowSite,
    args_ptr: *const u64,
) -> i64 {
    guard_ffi(
        ctx,
        "jit_fast_invoke_slow",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: `site_ptr` points to an immutable `InvokeSlowSite` pinned in `ic_table`.
            let site = unsafe { *site_ptr };
            let bci = site.bci;
            let class_ptr = site.class_ptr as *const u8;
            let kind_code = site.kind_code;
            let cp_idx = site.cp_idx;
            let ic_ptr = site.ic_ptr as *const CallIc;
            let ic_table_ptr = site.ic_table_ptr as *const FastIcTable;
            let nargs = site.nargs;
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            // SAFETY: when non-null, `ic_ptr` points to a pinned `CallIc` owned by `ic_table`
            // (null is passed by compact cold-bytecode slow calls that skip `CallIc` allocation).
            let ic_opt = (!ic_ptr.is_null()).then(|| unsafe { &*ic_ptr });
            // SAFETY: `ic_table_ptr` points to the compiled function's pinned `FastIcTable`.
            let ic_table = unsafe { &*ic_table_ptr };
            let raw_args_slice = if nargs > 0 {
                // SAFETY: `nargs > 0` and JIT passes a valid stack buffer of `nargs` initialized `u64` words.
                unsafe { std::slice::from_raw_parts(args_ptr, nargs as usize) }
            } else {
                &[]
            };

            // Fast synchronous dispatch for `CallIc::MEGAMORPHIC` virtual/interface sites (>4
            // receiver classes): looks up `(ic_addr, recv_tid) -> fn_ptr` directly without
            // entering `run_async_gc_safe`, `block_in_place`, or `FastStackSyncGuard`.
            if let Some(ic) = ic_opt
                && ic.state.load(Ordering::Acquire) == CallIc::MEGAMORPHIC
                && let Some(&raw_recv) = raw_args_slice.first()
                && raw_recv != 0
            {
                // SAFETY: receiver is non-null and rooted by the caller's ShadowFrame.
                let recv_tid = unsafe { (*(raw_recv as usize as *const ObjectHeader)).type_id };
                if recv_tid != 0
                    && let Some(fn_ptr) = ic_table.lookup_megamorphic(ic_ptr as usize, recv_tid)
                {
                    let ret = with_fast_jit_stack(|| {
                        // SAFETY: `fn_ptr` is retained in `ic_table.owners` for the caller's
                        // lifetime, `jit_ctx` is live, and the caller's ShadowFrame roots args.
                        unsafe { FastFunction::call_raw_addr(fn_ptr, jit_ctx, raw_args_slice) }
                    });
                    return ret as i64;
                }
            }

            // SAFETY: `class_ptr` is an `Arc<CompiledClassOwner>` pointer retained by the compiled function's IC table.
            let owner = unsafe { arc_owner_from_ptr(class_ptr) };
            let caller_class = owner.class.clone();
            let caller_cf = owner.class_file.clone();
            // Capture the call-site invalidation epoch BEFORE resolving the target so a
            // concurrent class redefinition (`FastIcTable::reset_calls`) prevents publishing a
            // stale pre-redefinition `fn_ptr` or `SLOW_ONLY` state afterwards.
            let call_epoch = ic_table.call_epoch();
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

            // Identify the active root compiled method (and current logical method if inside an
            // inlined frame) from `FastShadowFrame` so Tier-2 profiling accumulates exact receiver
            // `type_id`s per `(method_ptr, bci)` and can promote hot callers with populated PICs.
            let (root_caller_class_ptr, root_caller_method_ptr, site_method_ptr) =
                if !jit_ctx.shadow_frame_top.is_null()
                    && jit_ctx.shadow_frame_top != vm_ctx.entry_shadow_frame_top
                {
                    // SAFETY: `shadow_frame_top` points to the live top `FastShadowFrame`.
                    let sf = unsafe {
                        &*jit_ctx
                            .shadow_frame_top
                            .cast::<ristretto_jit::fast::FastShadowFrame>()
                    };
                    let site_m = if sf.inline_frame_id != 0
                        && let Some(entry) = ic_table
                            .inline_frames
                            .get((sf.inline_frame_id - 1) as usize)
                    {
                        entry.method_ptr
                    } else {
                        sf.method_ptr
                    };
                    (sf.class_ptr, sf.method_ptr, site_m)
                } else {
                    (0usize, 0usize, 0usize)
                };

            let thread = vm_ctx.thread.clone();
            let vm = vm_ctx.vm.clone();
            let gc = vm_ctx.gc.clone();
            let has_recv = invoke_kind != InvokeKind::Static;
            // Synchronously parse the symbolic method descriptor directly from raw UTF-8 bytes
            // (zero `FieldType` / `String` / `Vec` allocations) and root every reference argument
            // (including receiver) BEFORE entering the async future so cooperative `wasm32`
            // suspension never leaves raw `ObjectHeader` pointers unrooted across `.await`.
            let pre_rooted: Option<(Vec<Value>, u8, u32)> = u16::try_from(cp_idx)
                .ok()
                .and_then(|cp_index| {
                    caller_cf
                        .constant_pool
                        .try_get_method_ref(cp_index)
                        .or_else(|_| {
                            caller_cf
                                .constant_pool
                                .try_get_interface_method_ref(cp_index)
                        })
                        .ok()
                })
                .and_then(|(_, nat_idx)| {
                    caller_cf.constant_pool.try_get_name_and_type(*nat_idx).ok()
                })
                .and_then(|(_, desc_idx)| caller_cf.constant_pool.try_get_utf8(*desc_idx).ok())
                .and_then(|desc| {
                    decode_raw_args_and_ret_tag(&gc, desc.as_bytes(), has_recv, raw_args_slice)
                });
            let raw_args_for_async = if pre_rooted.is_some() {
                Vec::new()
            } else {
                raw_args_slice.to_vec()
            };
            let thread_fin = thread.clone();

            let caller_final_non_finalizable = vm
                .compiler()
                .is_some_and(|c| c.can_elide_object_init(&vm, &caller_class));
            let Some(resolved_res) = run_async_gc_safe_coop_then(
                jit_ctx,
                vm_ctx,
                async move {
                    let cp_index = u16::try_from(cp_idx)?;
                    let resolved = resolve_method_ref_for_class_file(
                        &thread,
                        &caller_class,
                        Some(&caller_cf),
                        cp_index,
                        invoke_kind,
                    )
                    .await?;
                    let (parameters, ret_tag, recv_tid) = if let Some(pre) = pre_rooted {
                        pre
                    } else {
                        let desc = JavaStr::cow_from_str(&resolved.method_descriptor);
                        if let Some(parsed) = decode_raw_args_and_ret_tag(
                            &gc,
                            desc.as_bytes(),
                            has_recv,
                            &raw_args_for_async,
                        ) {
                            parsed
                        } else {
                            let (param_types, ret_type) =
                                FieldType::parse_method_descriptor(&desc)?;
                            let mut parameters = Vec::with_capacity(raw_args_for_async.len());
                            let mut arg_iter = raw_args_for_async.iter().copied();
                            let recv_tid = if has_recv {
                                let raw_recv = arg_iter.next().unwrap_or(0);
                                let recv_ptr = raw_recv as usize as *mut ObjectHeader;
                                let tid = if recv_ptr.is_null() {
                                    0
                                } else {
                                    // SAFETY: fallback only reached when CP lookup failed synchronously.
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
                            let ret_tag = match ret_type {
                                None => b'V',
                                Some(FieldType::Base(ristretto_classfile::BaseType::Long)) => b'J',
                                Some(FieldType::Base(ristretto_classfile::BaseType::Double)) => {
                                    b'D'
                                }
                                Some(FieldType::Base(ristretto_classfile::BaseType::Float)) => b'F',
                                Some(FieldType::Base(_)) => b'I',
                                Some(FieldType::Object(_) | FieldType::Array(_)) => b'L',
                            };
                            (parameters, ret_tag, recv_tid)
                        }
                    };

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
                                return Err(InternalError(
                                    "missing invokespecial receiver".to_owned(),
                                ));
                            };
                            crate::instruction::receiver_class(recv)?;
                            let (target, intr) =
                                resolved.select_special(&caller_class, vm.method_registry())?;
                            (target.declaring_class, target.method, intr)
                        }
                        InvokeKind::Virtual => {
                            let Some(recv) = parameters.first() else {
                                return Err(InternalError(
                                    "missing invokevirtual receiver".to_owned(),
                                ));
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
                                select_interface_target_for_thread(&thread, &resolved, recv)
                                    .await?;
                            (target.declaring_class, target.method, intr)
                        }
                    };

                    if intrinsic.is_none() && !target_method.is_native() {
                        thread.verify_class_if_needed(&vm, &target_class).await?;
                    }

                    if invoke_kind == InvokeKind::Special
                        && target_class.name() == "java/lang/Object"
                        && target_method.name() == "<init>"
                        && caller_final_non_finalizable
                    {
                        return Ok::<_, crate::Error>(InvokeSlowOutcome::NoopInit);
                    }

                    let recv_unloadable = has_recv
                        && parameters
                            .first()
                            .and_then(|v| match v {
                                Value::Object(Some(obj)) => obj.object_class().ok(),
                                _ => None,
                            })
                            .is_some_and(|c| c.is_unloadable());
                    let cache_target_in_ic = caller_class.is_unloadable()
                        || (!target_class.is_unloadable() && !recv_unloadable);

                    let static_devirt = invoke_kind == InvokeKind::Virtual
                        && (resolved
                            .declaring_class
                            .class_file()
                            .access_flags
                            .contains(ClassAccessFlags::FINAL)
                            || resolved
                                .method
                                .access_flags()
                                .contains(MethodAccessFlags::FINAL)
                            || resolved.method.is_private())
                        && Arc::ptr_eq(&target_class, &resolved.declaring_class)
                        && Arc::ptr_eq(&target_method, &resolved.method);
                    let ic_already_multi = ic_opt.is_some_and(|ic| {
                        matches!(
                            ic.state.load(Ordering::Relaxed),
                            CallIc::POLYMORPHIC_FAST | CallIc::MEGAMORPHIC
                        )
                    });
                    let cha_devirt = !static_devirt
                        && !ic_already_multi
                        && root_caller_method_ptr != 0
                        && matches!(invoke_kind, InvokeKind::Virtual | InvokeKind::Interface)
                        && vm.compiler().is_some_and(|c| {
                            let rm = ristretto_classloader::ResolvedMethod {
                                declaring_class: resolved.declaring_class.clone(),
                                method: resolved.method.clone(),
                            };
                            let unique = if invoke_kind == InvokeKind::Virtual {
                                c.cha_single_virtual_target(
                                    &resolved.referenced_class,
                                    &rm,
                                    root_caller_method_ptr,
                                    0,
                                )
                            } else {
                                c.cha_single_interface_target(
                                    &resolved.referenced_class,
                                    &rm,
                                    root_caller_method_ptr,
                                    0,
                                )
                            };
                            unique.is_some_and(|u| {
                                Arc::ptr_eq(&u.declaring_class, &target_class)
                                    && Arc::ptr_eq(&u.method, &target_method)
                            })
                        });
                    let devirtualizable = static_devirt || cha_devirt;
                    let ic_is_guarded_miss = ic_opt.is_some_and(CallIc::is_guarded_miss);

                    if recv_tid != 0
                        && (!devirtualizable || ic_is_guarded_miss)
                        && site_method_ptr != 0
                        && matches!(invoke_kind, InvokeKind::Virtual | InvokeKind::Interface)
                        && let Some(c) = vm.compiler()
                    {
                        c.record_call_receiver(
                            site_method_ptr,
                            u32::try_from(bci).unwrap_or(0),
                            recv_tid,
                        );
                    }

                    let sync_intrinsic_eligible = !vm.is_debug_active()
                        && !thread.has_mounted_continuation()
                        && !resolved.is_polymorphic
                        && !resolved.has_call_site_type();
                    if sync_intrinsic_eligible
                        && let Some(
                            intr @ (BoundIntrinsic::Builtin(
                                IntrinsicMethod::Sync(_)
                                | IntrinsicMethod::SyncFast { .. }
                                | IntrinsicMethod::AsyncFast { .. },
                            )
                            | BoundIntrinsic::CustomSync(_)),
                        ) = intrinsic
                        && let Some(c) = vm.compiler()
                        && let Some(callee_fn) =
                            c.compile_sync_intrinsic(&thread, &target_class, &target_method, intr)
                    {
                        return Ok::<_, crate::Error>(InvokeSlowOutcome::FastDirect {
                            callee_fn,
                            target_class,
                            target_method,
                            parameters,
                            recv_tid,
                            cache_in_ic: cache_target_in_ic,
                            devirtualizable,
                        });
                    }

                    let direct_jit_eligible = !vm.is_debug_active()
                        && !thread.has_mounted_continuation()
                        && intrinsic.is_none()
                        && !resolved.is_polymorphic
                        && resolved.call_site_type.is_none()
                        && !target_method.is_native();

                    // Reuse an already-compiled fast callee immediately without re-entering the
                    // interpreter, while letting cold callees warm up under `compile_fast`'s tiered
                    // invocation threshold instead of eagerly compiling the entire transitive JDK.
                    if direct_jit_eligible
                        && let Some(c) = vm.compiler()
                        && let Some(callee_fn) = c.lookup_fast_compiled(&target_method)
                    {
                        if target_class.name().starts_with("jdk/incubator/vector/")
                            || target_class.name() == "jdk/internal/vm/vector/VectorSupport"
                        {
                            refresh_vector_type_ids(&vm, &gc).await;
                        }
                        return Ok::<_, crate::Error>(InvokeSlowOutcome::FastDirect {
                            callee_fn,
                            target_class,
                            target_method,
                            parameters,
                            recv_tid,
                            cache_in_ic: cache_target_in_ic,
                            devirtualizable,
                        });
                    }

                    // Execute via normal VM dispatch (tiered compilation/interpreter, intrinsics,
                    // native, `@CallerSensitive`, etc.). `FastStackSyncGuard` (acquired by
                    // `run_async_gc_safe`) has already mirrored the full active Fast-JIT / inlined
                    // frame chain onto `thread.stack`.
                    let call_site_type = resolved.call_site_type_value();
                    let result = thread
                        .execute_from_fast_jit(
                            &target_class,
                            &target_method,
                            &parameters,
                            call_site_type.as_ref(),
                        )
                        .await?;
                    if target_class.name().starts_with("jdk/incubator/vector/")
                        || target_class.name() == "jdk/internal/vm/vector/VectorSupport"
                    {
                        refresh_vector_type_ids(&vm, &gc).await;
                    }
                    let promoted_callee = if direct_jit_eligible && cache_target_in_ic {
                        vm.compiler()
                            .and_then(|c| c.lookup_fast_compiled(&target_method))
                    } else {
                        None
                    };
                    let permanently_slow = !direct_jit_eligible
                        || vm
                            .compiler()
                            .is_none_or(|c| c.is_fast_rejected(&target_class, &target_method));
                    Ok(InvokeSlowOutcome::Executed {
                        result,
                        ret_tag,
                        promoted_callee,
                        recv_tid,
                        devirtualizable,
                        mark_slow_only: cache_target_in_ic
                            && matches!(invoke_kind, InvokeKind::Static | InvokeKind::Special)
                            && permanently_slow,
                    })
                },
                move |outcome| async move {
                    match outcome {
                        InvokeSlowOutcome::NoopInit => Ok(None),
                        InvokeSlowOutcome::Executed { result, .. } => Ok(result),
                        InvokeSlowOutcome::FastDirect {
                            target_class,
                            target_method,
                            parameters,
                            ..
                        } => {
                            thread_fin
                                .execute_from_fast_jit(
                                    &target_class,
                                    &target_method,
                                    &parameters,
                                    None,
                                )
                                .await
                        }
                    }
                },
            ) else {
                return 0;
            };

            match resolved_res {
                Ok(InvokeSlowOutcome::NoopInit) => {
                    if let Some(ic) = ic_opt {
                        let _ = ic_table.try_populate_call(ic, call_epoch, CallIcTarget::NoopInit);
                    }
                    0
                }
                Ok(InvokeSlowOutcome::FastDirect {
                    callee_fn,
                    recv_tid,
                    cache_in_ic,
                    devirtualizable,
                    ..
                }) => {
                    // Populate CallIc atomically under its epoch-checked writer lock so concurrent
                    // resolvers never publish torn `(pic_type_ids[i], pic_fn_ptrs[i])` pairs and a
                    // concurrent class redefinition (`FastIcTable::reset_calls`) never gets
                    // overwritten with a stale target.
                    if cache_in_ic && let Some(ic) = ic_opt {
                        let ic_target =
                            if matches!(invoke_kind, InvokeKind::Static | InvokeKind::Special)
                                || devirtualizable
                            {
                                Some(CallIcTarget::DirectFast {
                                    fn_ptr: callee_fn.entry_point_addr(),
                                    owner: callee_fn.clone(),
                                })
                            } else if recv_tid != 0 {
                                Some(CallIcTarget::PolymorphicFast {
                                    expected_type_id: recv_tid,
                                    fn_ptr: callee_fn.entry_point_addr(),
                                    owner: callee_fn.clone(),
                                })
                            } else {
                                None
                            };
                        if let Some(target) = ic_target {
                            let populated = ic_table.try_populate_call(ic, call_epoch, target);
                            if (!devirtualizable || ic.is_guarded_miss())
                                && recv_tid != 0
                                && matches!(
                                    invoke_kind,
                                    InvokeKind::Virtual | InvokeKind::Interface
                                )
                            {
                                notify_call_ic_population(
                                    vm_ctx.vm,
                                    ic_table,
                                    ic,
                                    populated,
                                    root_caller_class_ptr,
                                    root_caller_method_ptr,
                                );
                            }
                        }
                        if recv_tid != 0
                            && !devirtualizable
                            && matches!(invoke_kind, InvokeKind::Virtual | InvokeKind::Interface)
                            && ic.state.load(Ordering::Acquire) == CallIc::MEGAMORPHIC
                        {
                            let _ = ic_table.insert_megamorphic(
                                call_epoch,
                                ic,
                                recv_tid,
                                callee_fn.entry_point_addr(),
                                callee_fn.clone(),
                            );
                            notify_call_ic_population(
                                vm_ctx.vm,
                                ic_table,
                                ic,
                                false,
                                root_caller_class_ptr,
                                root_caller_method_ptr,
                            );
                        }
                    }
                    // Immediately invoke the compiled callee directly on this thread!
                    let ret = with_fast_jit_stack(|| {
                        // SAFETY: `jit_ctx` is live and synced in, and caller's ShadowFrame roots args.
                        unsafe { callee_fn.call_raw(jit_ctx, raw_args_slice) }
                    });
                    ret as i64
                }
                Ok(InvokeSlowOutcome::Executed {
                    result,
                    ret_tag,
                    promoted_callee,
                    recv_tid,
                    devirtualizable,
                    mark_slow_only,
                }) => {
                    if let Some(ic) = ic_opt {
                        if let Some(callee_fn) = promoted_callee {
                            let fn_ptr = callee_fn.entry_point_addr();
                            let ic_target =
                                if matches!(invoke_kind, InvokeKind::Static | InvokeKind::Special)
                                    || devirtualizable
                                {
                                    Some(CallIcTarget::DirectFast {
                                        fn_ptr,
                                        owner: callee_fn.clone(),
                                    })
                                } else if recv_tid != 0 {
                                    Some(CallIcTarget::PolymorphicFast {
                                        expected_type_id: recv_tid,
                                        fn_ptr,
                                        owner: callee_fn.clone(),
                                    })
                                } else {
                                    None
                                };
                            if let Some(target) = ic_target {
                                let populated = ic_table.try_populate_call(ic, call_epoch, target);
                                if (!devirtualizable || ic.is_guarded_miss())
                                    && recv_tid != 0
                                    && matches!(
                                        invoke_kind,
                                        InvokeKind::Virtual | InvokeKind::Interface
                                    )
                                {
                                    notify_call_ic_population(
                                        vm_ctx.vm,
                                        ic_table,
                                        ic,
                                        populated,
                                        root_caller_class_ptr,
                                        root_caller_method_ptr,
                                    );
                                }
                            }
                            if recv_tid != 0
                                && !devirtualizable
                                && matches!(
                                    invoke_kind,
                                    InvokeKind::Virtual | InvokeKind::Interface
                                )
                                && ic.state.load(Ordering::Acquire) == CallIc::MEGAMORPHIC
                            {
                                let _ = ic_table.insert_megamorphic(
                                    call_epoch, ic, recv_tid, fn_ptr, callee_fn,
                                );
                                notify_call_ic_population(
                                    vm_ctx.vm,
                                    ic_table,
                                    ic,
                                    false,
                                    root_caller_class_ptr,
                                    root_caller_method_ptr,
                                );
                            }
                        } else if mark_slow_only {
                            let _ =
                                ic_table.try_populate_call(ic, call_epoch, CallIcTarget::SlowOnly);
                        }
                    }
                    encode_opt_value_tag(result, ret_tag) as i64
                }
                Err(err) => {
                    record_error(jit_ctx, vm_ctx, bci, err);
                    0
                }
            }
        }),
    )
}

#[inline]
fn notify_call_ic_population(
    vm: &crate::VM,
    _ic_table: &FastIcTable,
    ic: &CallIc,
    populated: bool,
    root_caller_class_ptr: usize,
    root_caller_method_ptr: usize,
) {
    if root_caller_class_ptr == 0 || root_caller_method_ptr == 0 {
        return;
    }
    let Some(compiler) = vm.compiler() else {
        return;
    };
    let state = ic.state.load(Ordering::Acquire);
    if !populated && state != CallIc::MEGAMORPHIC {
        return;
    }
    // SAFETY: `root_caller_class_ptr` and `root_caller_method_ptr` live in the active
    // `FastShadowFrame` and are retained by `ic_table.owners`.
    let root_owner = unsafe { arc_owner_from_ptr(root_caller_class_ptr as *const u8) };
    // SAFETY: retained by `ic_table.owners`.
    let root_method = unsafe { arc_method_from_ptr(root_caller_method_ptr) };
    if state == CallIc::MEGAMORPHIC {
        if !cfg!(target_family = "wasm") || !crate::jit::is_jdk_class_name(root_owner.class.name())
        {
            compiler.register_reopt_candidate(&root_owner.class, &root_method);
        }
        return;
    }
    if populated {
        if ic.is_guarded_miss()
            && (!cfg!(target_family = "wasm")
                || !crate::jit::is_jdk_class_name(root_owner.class.name()))
        {
            // Register any Tier-1/Tier-2 function whose speculatively guarded inline misses on the
            // reopt watchlist; `pic_miss_reopt_ready` itself is only set by compiled `miss_block`
            // code once runtime guard misses cross `GUARDED_MISS_REOPT_THRESHOLD`.
            compiler.register_reopt_candidate(&root_owner.class, &root_method);
        } else if compiler.compiled_tier(&root_method).is_some_and(|t| t >= 2) {
            // Non-guarded-miss Tier-2+ call sites do not trigger PIC-heal recompilation.
        } else if !cfg!(target_family = "wasm")
            || (!crate::jit::is_jdk_class_name(root_owner.class.name())
                && root_method.name() != "<init>"
                && (root_method.code().len() <= 640
                    || ristretto_jit::fast::FastCompiler::has_loop(root_method.definition())))
        {
            if (cfg!(target_family = "wasm") && vm.configuration().batch_compilation())
                || (!cfg!(target_family = "wasm")
                    && !ristretto_jit::fast::FastCompiler::has_loop(root_method.definition()))
            {
                // Defer loop-free Tier-1 -> Tier-2 promotion until the function crosses
                // `FastIcTable::T1_PROMOTE_THRESHOLD` invocations (preventing cold 1-shot
                // constructors/helpers from burning Tier-2 compile time while still promoting
                // every hot Tier-1 method).
                compiler.register_reopt_candidate(&root_owner.class, &root_method);
            } else {
                compiler.maybe_enqueue_tier2_from_ic(vm, &root_owner.class, &root_method);
            }
        }
    }
}

enum InvokeSlowOutcome {
    NoopInit,
    FastDirect {
        callee_fn: Arc<FastFunction>,
        target_class: Arc<Class>,
        target_method: Arc<Method>,
        parameters: Vec<Value>,
        recv_tid: u32,
        cache_in_ic: bool,
        devirtualizable: bool,
    },
    Executed {
        result: Option<Value>,
        ret_tag: u8,
        promoted_callee: Option<Arc<FastFunction>>,
        recv_tid: u32,
        devirtualizable: bool,
        mark_slow_only: bool,
    },
}

/// Zero-allocation JVM method descriptor byte scanner that decodes `raw_args` into rooted
/// `Value`s and returns the return-type descriptor tag byte (`b'V'`, `b'J'`, `b'D'`, `b'F'`,
/// `b'I'`, `b'L'`, etc.) along with the receiver's `type_id` (or `0`).
#[inline]
#[expect(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
fn decode_raw_args_and_ret_tag(
    gc: &Arc<ristretto_gc::GarbageCollector>,
    desc: &[u8],
    has_recv: bool,
    raw_args: &[u64],
) -> Option<(Vec<Value>, u8, u32)> {
    if desc.first().copied() != Some(b'(') {
        return None;
    }
    let mut parameters = Vec::with_capacity(raw_args.len());
    let mut arg_idx = 0usize;
    let recv_tid = if has_recv {
        let raw_recv = *raw_args.get(arg_idx)?;
        arg_idx += 1;
        let recv_ptr = raw_recv as usize as *mut ObjectHeader;
        let tid = if recv_ptr.is_null() {
            0
        } else {
            // SAFETY: receiver is live and rooted by caller's ShadowFrame.
            unsafe { (*recv_ptr).type_id }
        };
        parameters.push(Value::Object(GcObject::from_heap_ref_rooted(
            gc,
            HeapRef(recv_ptr),
        )));
        tid
    } else {
        0
    };
    let mut i = 1usize;
    while let Some(&b) = desc.get(i) {
        if b == b')' {
            let ret_tag = *desc.get(i + 1)?;
            if arg_idx != raw_args.len() {
                return None;
            }
            return Some((parameters, ret_tag, recv_tid));
        }
        let raw = *raw_args.get(arg_idx)?;
        arg_idx += 1;
        match b {
            b'B' | b'C' | b'I' | b'S' | b'Z' => {
                parameters.push(Value::Int(raw as i32));
                i += 1;
            }
            b'J' => {
                parameters.push(Value::Long(raw as i64));
                i += 1;
            }
            b'F' => {
                parameters.push(Value::Float(f32::from_bits(raw as u32)));
                i += 1;
            }
            b'D' => {
                parameters.push(Value::Double(f64::from_bits(raw)));
                i += 1;
            }
            b'L' => {
                let semi = desc.get(i + 1..)?.iter().position(|&c| c == b';')?;
                i += semi + 2;
                parameters.push(Value::Object(GcObject::from_heap_ref_rooted(
                    gc,
                    HeapRef(raw as usize as *mut ObjectHeader),
                )));
            }
            b'[' => {
                i += 1;
                while desc.get(i) == Some(&b'[') {
                    i += 1;
                }
                match desc.get(i).copied()? {
                    b'L' => {
                        let semi = desc.get(i + 1..)?.iter().position(|&c| c == b';')?;
                        i += semi + 2;
                    }
                    b'B' | b'C' | b'D' | b'F' | b'I' | b'J' | b'S' | b'Z' => {
                        i += 1;
                    }
                    _ => return None,
                }
                parameters.push(Value::Object(GcObject::from_heap_ref_rooted(
                    gc,
                    HeapRef(raw as usize as *mut ObjectHeader),
                )));
            }
            _ => return None,
        }
    }
    None
}

#[inline]
#[expect(clippy::cast_sign_loss)]
fn encode_opt_value_tag(val: Option<Value>, ret_tag: u8) -> u64 {
    match (ret_tag, val) {
        (b'J', Some(Value::Long(v))) => v as u64,
        (b'D', Some(Value::Double(v))) => v.to_bits(),
        (b'F', Some(Value::Float(v))) => u64::from(v.to_bits()),
        (b'B' | b'C' | b'I' | b'S' | b'Z', Some(Value::Int(v))) => i64::from(v) as u64,
        (b'L' | b'[', Some(Value::Object(Some(obj)))) => obj.header_ptr() as usize as u64,
        _ => 0,
    }
}
