use super::exceptions::record_error;
use super::{
    arc_owner_from_ptr, ctx_and_vm, decode_field_bits, encode_opt_value, guard_ffi,
    refresh_vector_type_ids, run_async_gc_safe, with_fast_jit_stack,
};
use crate::Error::InternalError;
use crate::instruction::method_resolver::resolve_method_ref_for_class_file;
use crate::instruction::{select_interface_target_for_thread, select_virtual_target_for_thread};
use crate::intrinsic_methods::IntrinsicMethod;
use crate::method_ref_cache::InvokeKind;
use ristretto_classfile::{ClassAccessFlags, FieldType, JavaStr, MethodAccessFlags};
use ristretto_classloader::{GcObject, Value};
use ristretto_gc::{HeapRef, ObjectHeader};
use ristretto_jit::fast::{
    CallIc, CallIcTarget, FAST_INVOKE_INTERFACE, FAST_INVOKE_SPECIAL, FAST_INVOKE_STATIC,
    FAST_INVOKE_VIRTUAL, FastFunction, FastIcTable, FastJitContext,
};
use std::sync::Arc;
use std::sync::atomic::Ordering;

#[expect(
    clippy::too_many_lines,
    reason = "unified invoke slow path resolving static/special/virtual/interface targets and populating CallIc"
)]
pub(super) extern "C" fn jit_fast_invoke_slow(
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
            // SAFETY: `ic_ptr` points to a pinned `CallIc` owned by the compiled function's IC table.
            let ic = unsafe { &*ic_ptr };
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
            if ic.state.load(Ordering::Acquire) == CallIc::MEGAMORPHIC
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
            let raw_args = raw_args_slice.to_vec();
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

            let caller_final_non_finalizable = vm
                .compiler()
                .is_some_and(|c| c.can_elide_object_init(&vm, &caller_class));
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

                let devirtualizable = invoke_kind == InvokeKind::Virtual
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

                let sync_intrinsic_eligible = !vm.is_debug_active()
                    && !thread.has_mounted_continuation()
                    && !resolved.is_polymorphic
                    && !resolved.has_call_site_type();
                if sync_intrinsic_eligible
                    && let Some(
                        intr @ (IntrinsicMethod::Sync(_) | IntrinsicMethod::FastSync { .. }),
                    ) = intrinsic
                    && let Some(c) = vm.compiler()
                    && let Some(callee_fn) =
                        c.compile_sync_intrinsic(&thread, &target_class, &target_method, intr)
                {
                    return Ok::<_, crate::Error>(InvokeSlowOutcome::FastDirect {
                        callee_fn,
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
                    ret_type,
                    promoted_callee,
                    recv_tid,
                    devirtualizable,
                    mark_slow_only: cache_target_in_ic
                        && matches!(invoke_kind, InvokeKind::Static | InvokeKind::Special)
                        && permanently_slow,
                })
            });

            match resolved_res {
                Ok(InvokeSlowOutcome::NoopInit) => {
                    let _ = ic_table.try_populate_call(ic, call_epoch, CallIcTarget::NoopInit);
                    0
                }
                Ok(InvokeSlowOutcome::FastDirect {
                    callee_fn,
                    recv_tid,
                    cache_in_ic,
                    devirtualizable,
                }) => {
                    // Populate CallIc atomically under its epoch-checked writer lock so concurrent
                    // resolvers never publish torn `(pic_type_ids[i], pic_fn_ptrs[i])` pairs and a
                    // concurrent class redefinition (`FastIcTable::reset_calls`) never gets
                    // overwritten with a stale target.
                    if cache_in_ic {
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
                            let _ = ic_table.try_populate_call(ic, call_epoch, target);
                        }
                        if recv_tid != 0
                            && !devirtualizable
                            && matches!(invoke_kind, InvokeKind::Virtual | InvokeKind::Interface)
                            && ic.state.load(Ordering::Acquire) == CallIc::MEGAMORPHIC
                        {
                            let _ = ic_table.insert_megamorphic(
                                call_epoch,
                                ic_ptr as usize,
                                recv_tid,
                                callee_fn.entry_point_addr(),
                                callee_fn.clone(),
                            );
                        }
                    }
                    // Immediately invoke the compiled callee directly on this thread!
                    let ret = with_fast_jit_stack(|| {
                        // SAFETY: `jit_ctx` is live and synced in, and caller's ShadowFrame roots args.
                        unsafe { callee_fn.call_raw(jit_ctx, &raw_args) }
                    });
                    ret as i64
                }
                Ok(InvokeSlowOutcome::Executed {
                    result,
                    ret_type,
                    promoted_callee,
                    recv_tid,
                    devirtualizable,
                    mark_slow_only,
                }) => {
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
                            let _ = ic_table.try_populate_call(ic, call_epoch, target);
                        }
                        if recv_tid != 0
                            && !devirtualizable
                            && matches!(invoke_kind, InvokeKind::Virtual | InvokeKind::Interface)
                            && ic.state.load(Ordering::Acquire) == CallIc::MEGAMORPHIC
                        {
                            let _ = ic_table.insert_megamorphic(
                                call_epoch,
                                ic_ptr as usize,
                                recv_tid,
                                fn_ptr,
                                callee_fn,
                            );
                        }
                    } else if mark_slow_only {
                        let _ = ic_table.try_populate_call(ic, call_epoch, CallIcTarget::SlowOnly);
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
    NoopInit,
    FastDirect {
        callee_fn: Arc<FastFunction>,
        recv_tid: u32,
        cache_in_ic: bool,
        devirtualizable: bool,
    },
    Executed {
        result: Option<Value>,
        ret_type: Option<FieldType>,
        promoted_callee: Option<Arc<FastFunction>>,
        recv_tid: u32,
        devirtualizable: bool,
        mark_slow_only: bool,
    },
}
