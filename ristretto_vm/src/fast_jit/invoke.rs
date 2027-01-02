use super::exceptions::record_error;
use super::mh_compile::{self, LoweredMh};
use super::{
    arc_method_from_ptr, arc_owner_from_ptr, ctx_and_vm, decode_field_bits, encode_opt_value,
    field_type_to_fast_kind, guard_ffi, refresh_vector_type_ids, run_async_gc_safe_coop_then,
    with_fast_jit_reentry_stack,
};
use crate::Error::InternalError;
use crate::instruction::method_resolver::resolve_method_ref_for_class_file;
use crate::instruction::{select_interface_target_for_thread, select_virtual_target_for_thread};
use crate::intrinsic_methods::{BoundIntrinsic, IntrinsicMethod};
use crate::method_ref_cache::InvokeKind;
use ristretto_classfile::{ClassAccessFlags, FieldType, JavaStr, MethodAccessFlags, ReferenceKind};
use ristretto_classloader::{Class, GcObject, Method, Value};
use ristretto_gc::{HeapRef, ObjectHeader};
use ristretto_jit::fast::{
    CallIc, CallIcTarget, FAST_INVOKE_INTERFACE, FAST_INVOKE_SPECIAL, FAST_INVOKE_STATIC,
    FAST_INVOKE_VIRTUAL, FastFunction, FastIcTable, FastJitContext, FastValueKind, InvokeSlowSite,
    MhDispatchEntry, MhDispatchTable,
};
use ristretto_types::Assignable;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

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

            // Fast lock-free synchronous dispatch for polymorphic `MethodHandle` call sites
            // (`invokeExact`, `invokeBasic`, `invoke`, `linkTo*`, and `MutableCallSite.dynamicInvoker()`).
            if let Some(ic) = ic_opt
                && ic.state.load(Ordering::Acquire) == CallIc::MH_FAST
                && !raw_args_slice.is_empty()
                && let Some(tbl) = ic_table.lookup_mh_dispatch(ic)
            {
                for entry in tbl.entries.iter().take(tbl.len) {
                    let key_is_last = (entry.flags & MhDispatchEntry::FLAG_KEY_IS_LAST) != 0;
                    let raw_key = if key_is_last {
                        *raw_args_slice.last().unwrap_or(&0)
                    } else {
                        *raw_args_slice.first().unwrap_or(&0)
                    };
                    if raw_key as usize != entry.key_ptr {
                        continue;
                    }
                    if entry.call_site_ptr != 0 {
                        // SAFETY: `call_site_ptr` is rooted in `ic_table.owners` and
                        // `target_field_offset` is the validated flat offset of `CallSite.target`.
                        let cur_target = unsafe {
                            let field_ptr = (entry.call_site_ptr as *const u8)
                                .add(entry.target_field_offset as usize)
                                .cast::<AtomicUsize>();
                            (*field_ptr).load(Ordering::SeqCst)
                        };
                        if cur_target != entry.expected_target_ptr {
                            break;
                        }
                    }
                    let forwarded = if key_is_last {
                        let Some(prefix) = raw_args_slice
                            .len()
                            .checked_sub(1)
                            .and_then(|n| raw_args_slice.get(..n))
                        else {
                            break;
                        };
                        prefix
                    } else if (entry.flags & MhDispatchEntry::FLAG_DROP_FIRST) != 0 {
                        let Some(rest) = raw_args_slice.get(1..) else {
                            break;
                        };
                        rest
                    } else {
                        raw_args_slice
                    };
                    if entry.expected_recv_tid != 0 {
                        let Some(&raw_recv) = forwarded.first() else {
                            break;
                        };
                        if raw_recv == 0 {
                            break;
                        }
                        // SAFETY: receiver is non-null and rooted by caller's ShadowFrame.
                        let recv_tid =
                            unsafe { (*(raw_recv as usize as *const ObjectHeader)).type_id };
                        if recv_tid != entry.expected_recv_tid {
                            continue;
                        }
                    } else if (entry.flags & MhDispatchEntry::FLAG_NULL_CHECK_ARG0) != 0
                        && forwarded.first().copied().unwrap_or(0) == 0
                    {
                        break;
                    }
                    if (entry.flags & MhDispatchEntry::FLAG_IS_CONSTANT) != 0 {
                        return entry.constant_bits as i64;
                    }
                    // SAFETY: `entry.fn_ptr` is retained in `ic_table.owners` for the caller's
                    // lifetime, `jit_ctx` is live and exclusively accessible, and the caller's
                    // ShadowFrame roots args.
                    let ret = unsafe {
                        with_fast_jit_reentry_stack(jit_ctx, vm_ctx.thread, |ctx| {
                            FastFunction::call_raw_addr(entry.fn_ptr, ctx, forwarded)
                        })
                    };
                    return ret as i64;
                }
            }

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
                    // SAFETY: `fn_ptr` is retained in `ic_table.owners` for the caller's
                    // lifetime, `jit_ctx` is live and exclusively accessible, and the caller's
                    // ShadowFrame roots args.
                    let ret = unsafe {
                        with_fast_jit_reentry_stack(jit_ctx, vm_ctx.thread, |ctx| {
                            FastFunction::call_raw_addr(fn_ptr, ctx, raw_args_slice)
                        })
                    };
                    return ret as i64;
                }
            }

            // SAFETY: `class_ptr` is an `Arc<CompiledClassOwner>` pointer retained by the compiled function's IC table.
            let owner = unsafe { arc_owner_from_ptr(class_ptr) };
            let caller_class = owner.class.clone();
            let caller_cf = owner.class_file.clone();
            let mh_thunk = owner.mh_thunk.clone();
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
            // Snapshot `CallIc::MH_FAST` capacity before entering the async block so saturated
            // polymorphic `MethodHandle` sites skip lowering/Cranelift compilation completely.
            let mh_dispatch_snapshot = ic_opt.and_then(|ic| ic_table.mh_dispatch_snapshot(ic));
            let Some(resolved_res) = run_async_gc_safe_coop_then(
                jit_ctx,
                vm_ctx,
                async move {
                    let cp_index = u16::try_from(cp_idx)?;
                    let resolved = if let Some(thunk) = &mh_thunk
                        && let Some((referenced_class, declaring_class, method)) =
                            thunk.methods_by_cp.get(&cp_index)
                    {
                        let intrinsic =
                            vm.method_registry().bind(declaring_class.name(), method)?;
                        Arc::new(crate::method_ref_cache::ResolvedMethodRef::new(
                            referenced_class.clone(),
                            declaring_class.clone(),
                            method.clone(),
                            invoke_kind,
                            method.descriptor(),
                            intrinsic,
                        ))
                    } else {
                        resolve_method_ref_for_class_file(
                            &thread,
                            &caller_class,
                            Some(&caller_cf),
                            cp_index,
                            invoke_kind,
                        )
                        .await?
                    };
                    let (parameters, ret_tag, recv_tid) = if let Some(pre) = pre_rooted {
                        pre
                    } else {
                        let desc = JavaStr::cow_from_str(resolved.method_descriptor());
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
                            if mh_thunk.is_some() {
                                (
                                    resolved.declaring_class.clone(),
                                    resolved.method.clone(),
                                    resolved.intrinsic,
                                )
                            } else {
                                let (target, intr) =
                                    resolved.select_special(&caller_class, vm.method_registry())?;
                                (target.declaring_class, target.method, intr)
                            }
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
                            .is_some_and(|c| !super::target_safe_for_caller_ic(&caller_class, &c));
                    let static_uninitialized = invoke_kind == InvokeKind::Static
                        && !matches!(target_class.is_initialized(), Ok(true));
                    let cross_loader_unloadable = !caller_class.is_unloadable()
                        && (!super::target_safe_for_caller_ic(&caller_class, &target_class)
                            || recv_unloadable);
                    // Allow permanent callers (e.g. `java.util.stream`, `ForkJoinTask`, `HashMap`)
                    // to cache unloadable virtual/interface receivers in `CallIc` (`PolymorphicFast`
                    // / `MEGAMORPHIC` keyed by `recv_tid`, never `DirectFast`): `CallIc` retains
                    // only `Arc<FastFunction>` (zero strong `GcObject` roots), and
                    // `Compiler::on_classes_unloaded` resets all `CallIc` slots referencing any
                    // unloaded `type_id` or evicted entry point before recycling `TypeTable` IDs.
                    let cache_target_in_ic = !static_uninitialized
                        && (!cross_loader_unloadable
                            || (recv_tid != 0
                                && matches!(
                                    invoke_kind,
                                    InvokeKind::Virtual | InvokeKind::Interface
                                )));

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
                    let devirtualizable = (static_devirt || cha_devirt) && !cross_loader_unloadable;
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

                    #[cfg(not(target_family = "wasm"))]
                    if sync_intrinsic_eligible
                        && intrinsic.is_none()
                        && target_method.is_native()
                        && !target_method
                            .access_flags()
                            .contains(MethodAccessFlags::SYNCHRONIZED)
                        && let Some(c) = vm.compiler()
                    {
                        let jni_epoch = vm.jni_runtime().native_cache_epoch();
                        let native_fn_ptr = crate::jni::dispatch::resolve_jni_target(
                            &vm,
                            &thread,
                            &target_class,
                            &target_method,
                        )
                        .await?;
                        let static_mirror = if target_method.is_static() {
                            Some(if let Some(m) = target_class.object()? {
                                m
                            } else {
                                use crate::java_object::JavaObject;
                                target_class.to_object(thread.as_ref()).await?
                            })
                        } else {
                            None
                        };
                        if let Some(callee_fn) = c.compile_jni_trampoline(
                            &vm,
                            &thread,
                            &target_class,
                            &target_method,
                            native_fn_ptr,
                            static_mirror,
                            jni_epoch,
                        ) {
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
                    }

                    let direct_jit_eligible = !vm.is_debug_active()
                        && !thread.has_mounted_continuation()
                        && intrinsic.is_none()
                        && !resolved.is_polymorphic
                        && !resolved.has_call_site_type()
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
                            vm.mark_vector_type_ids_dirty();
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

                    // Polymorphic `MethodHandle` (`invokeExact`, `invokeBasic`, `invoke`, `linkTo*`)
                    // and `VarHandle` access-mode unified Fast-JIT lowering and lock-free
                    // `CallIc::MH_FAST` dispatch (inline monomorphic in Cranelift IR, 4-entry table
                    // in `jit_fast_invoke_slow`).
                    let is_poly_mh = resolved.is_polymorphic
                        && target_class.name() == "java/lang/invoke/MethodHandle";
                    let is_poly_varhandle = resolved.is_polymorphic
                        && target_class.name() == "java/lang/invoke/VarHandle";
                    let call_site = resolved.call_site_info();
                    let call_site_mt = match &call_site {
                        Some(crate::frame::PolymorphicSite::MethodType(v)) => Some(v),
                        _ => None,
                    };
                    if (is_poly_mh || is_poly_varhandle)
                        && let Some(mh_dispatch_tbl) = mh_dispatch_snapshot
                        && !vm.is_debug_active()
                        && !thread.has_mounted_continuation()
                        && let Some(compiler) = vm.compiler()
                    {
                        let resolved_fast = if is_poly_mh {
                            try_resolve_poly_mh_fast(
                                &vm,
                                &thread,
                                &gc,
                                compiler,
                                &caller_class,
                                target_method.name(),
                                resolved.method_descriptor(),
                                call_site_mt,
                                &parameters,
                                &mh_dispatch_tbl,
                            )
                            .await?
                        } else {
                            try_resolve_poly_varhandle_fast(
                                &vm,
                                &thread,
                                compiler,
                                &caller_class,
                                target_method.name(),
                                resolved.method_descriptor(),
                                call_site.as_ref(),
                                &parameters,
                                &mh_dispatch_tbl,
                            )
                            .await?
                        };
                        if let Some(mh_fast) = resolved_fast {
                            return Ok::<_, crate::Error>(InvokeSlowOutcome::MhFast {
                                entry: mh_fast.entry,
                                owner: mh_fast.owner,
                                callee_fn: mh_fast.callee_fn,
                                target_class,
                                target_method,
                                parameters,
                                call_site,
                            });
                        }
                    }

                    // Execute via normal VM dispatch (tiered compilation/interpreter, intrinsics,
                    // native, `@CallerSensitive`, etc.). `FastStackSyncGuard` (acquired by
                    // `run_async_gc_safe`) has already mirrored the full active Fast-JIT / inlined
                    // frame chain onto `thread.stack`.
                    #[cfg(not(target_family = "wasm"))]
                    if direct_jit_eligible
                        && let Some(c) = vm.compiler()
                        && c.record_jit_slow_call_and_should_compile_eager(
                            &vm,
                            &target_class,
                            &target_method,
                        )
                        && let Some(callee_fn) = c
                            .compile_fast_eager(&vm, &thread, &target_class, &target_method)
                            .await
                    {
                        if target_class.name().starts_with("jdk/incubator/vector/")
                            || target_class.name() == "jdk/internal/vm/vector/VectorSupport"
                        {
                            vm.mark_vector_type_ids_dirty();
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
                    let result = thread
                        .execute_from_fast_jit(&target_class, &target_method, parameters, call_site)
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
                            && !is_poly_mh
                            && !is_poly_varhandle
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
                                    parameters,
                                    None,
                                )
                                .await
                        }
                        InvokeSlowOutcome::MhFast {
                            target_class,
                            target_method,
                            parameters,
                            call_site,
                            ..
                        } => {
                            thread_fin
                                .execute_from_fast_jit(
                                    &target_class,
                                    &target_method,
                                    parameters,
                                    call_site,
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
                        let callee_addr = callee_fn.entry_point_addr();
                        if let Some(target) = ic_target {
                            let populated = ic_table.try_populate_call(ic, call_epoch, target);
                            if populated && let Some(compiler) = vm_ctx.vm.compiler() {
                                compiler.record_ic_callee_edge(callee_addr, ic_table);
                            }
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
                                    site_method_ptr,
                                );
                            }
                        }
                        if recv_tid != 0
                            && !devirtualizable
                            && matches!(invoke_kind, InvokeKind::Virtual | InvokeKind::Interface)
                            && ic.state.load(Ordering::Acquire) == CallIc::MEGAMORPHIC
                        {
                            let inserted = ic_table.insert_megamorphic(
                                call_epoch,
                                ic,
                                recv_tid,
                                callee_addr,
                                callee_fn.clone(),
                            );
                            if inserted && let Some(compiler) = vm_ctx.vm.compiler() {
                                compiler.record_ic_callee_edge(callee_addr, ic_table);
                            }
                            notify_call_ic_population(
                                vm_ctx.vm,
                                ic_table,
                                ic,
                                false,
                                root_caller_class_ptr,
                                root_caller_method_ptr,
                                site_method_ptr,
                            );
                        }
                    }
                    // Immediately invoke the compiled callee directly on this thread!
                    // SAFETY: `jit_ctx` is live and synced in, and caller's ShadowFrame roots args.
                    let ret = unsafe {
                        with_fast_jit_reentry_stack(jit_ctx, vm_ctx.thread, |ctx| {
                            callee_fn.call_raw(ctx, raw_args_slice)
                        })
                    };
                    ret as i64
                }
                Ok(InvokeSlowOutcome::MhFast {
                    entry,
                    owner,
                    callee_fn,
                    ..
                }) => {
                    if let Some(ic) = ic_opt {
                        let upserted = ic_table.upsert_mh_dispatch(call_epoch, ic, entry, owner);
                        if upserted
                            && entry.fn_ptr != 0
                            && let Some(compiler) = vm_ctx.vm.compiler()
                        {
                            compiler.record_ic_callee_edge(entry.fn_ptr, ic_table);
                        }
                    }
                    if (entry.flags & MhDispatchEntry::FLAG_IS_CONSTANT) != 0 {
                        return entry.constant_bits as i64;
                    }
                    let forwarded = if (entry.flags & MhDispatchEntry::FLAG_KEY_IS_LAST) != 0 {
                        raw_args_slice
                            .get(..raw_args_slice.len().saturating_sub(1))
                            .unwrap_or(&[])
                    } else if (entry.flags & MhDispatchEntry::FLAG_DROP_FIRST) != 0 {
                        raw_args_slice.get(1..).unwrap_or(&[])
                    } else {
                        raw_args_slice
                    };
                    let Some(callee_fn) = callee_fn else {
                        return 0;
                    };
                    // SAFETY: `jit_ctx` is live and synced in, and caller's ShadowFrame roots args.
                    let ret = unsafe {
                        with_fast_jit_reentry_stack(jit_ctx, vm_ctx.thread, |ctx| {
                            callee_fn.call_raw(ctx, forwarded)
                        })
                    };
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
                                if populated && let Some(compiler) = vm_ctx.vm.compiler() {
                                    compiler.record_ic_callee_edge(fn_ptr, ic_table);
                                }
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
                                        site_method_ptr,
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
                                let inserted = ic_table.insert_megamorphic(
                                    call_epoch, ic, recv_tid, fn_ptr, callee_fn,
                                );
                                if inserted && let Some(compiler) = vm_ctx.vm.compiler() {
                                    compiler.record_ic_callee_edge(fn_ptr, ic_table);
                                }
                                notify_call_ic_population(
                                    vm_ctx.vm,
                                    ic_table,
                                    ic,
                                    false,
                                    root_caller_class_ptr,
                                    root_caller_method_ptr,
                                    site_method_ptr,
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
    ic_table: &FastIcTable,
    ic: &CallIc,
    populated: bool,
    root_caller_class_ptr: usize,
    root_caller_method_ptr: usize,
    site_method_ptr: usize,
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
    if root_owner.mh_thunk.is_some() {
        return;
    }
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
            let has_effective_loop = ic_table.has_loops()
                || ristretto_jit::fast::FastCompiler::has_loop(root_method.definition())
                || (site_method_ptr != 0
                    && site_method_ptr != root_caller_method_ptr
                    && ristretto_jit::fast::FastCompiler::has_loop(
                        // SAFETY: `site_method_ptr` comes from `ic_table.inline_frames` and
                        // is retained by `ic_table.owners`.
                        unsafe { arc_method_from_ptr(site_method_ptr) }.definition(),
                    ));
            let promote_compact_loop_now = !cfg!(target_family = "wasm")
                && has_effective_loop
                && root_method.code().len() <= 200
                && !crate::jit::is_jdk_class_name(root_owner.class.name());
            if (vm.configuration().batch_compilation() && !promote_compact_loop_now)
                || (!cfg!(target_family = "wasm") && !has_effective_loop)
            {
                // Defer Tier-1 -> Tier-2 promotion until the function crosses its compiled
                // invocation/backedge threshold (`T1_PROMOTE_THRESHOLD` /
                // `T1_PROMOTE_LOOP_THRESHOLD` / `T1_PROMOTE_NATIVE_LOOP_BACKEDGE_THRESHOLD`),
                // preventing cold 1-shot setup/merge methods from burning Tier-2 compile time
                // while still promoting compact hot app loops promptly during short warmups.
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
    MhFast {
        entry: MhDispatchEntry,
        owner: Arc<dyn std::any::Any + Send + Sync>,
        callee_fn: Option<Arc<FastFunction>>,
        target_class: Arc<Class>,
        target_method: Arc<Method>,
        parameters: Vec<Value>,
        call_site: Option<crate::frame::PolymorphicSite>,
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

struct ResolvedPolyMhFast {
    entry: MhDispatchEntry,
    owner: Arc<dyn std::any::Any + Send + Sync>,
    callee_fn: Option<Arc<FastFunction>>,
}

/// Maps a `java.lang.invoke.VarHandle` access-mode method name to `(AccessMode.ordinal,
/// AccessType.ordinal)` matching `OpenJDK` 11–25's fixed `VarHandle$AccessMode` enum layout.
fn varhandle_access_mode_ordinals(method_name: &str) -> Option<(i32, usize)> {
    Some(match method_name {
        "get" => (0, 0),
        "set" => (1, 1),
        "getVolatile" => (2, 0),
        "setVolatile" => (3, 1),
        "getAcquire" => (4, 0),
        "setRelease" => (5, 1),
        "getOpaque" => (6, 0),
        "setOpaque" => (7, 1),
        "compareAndSet" => (8, 2),
        "compareAndExchange" => (9, 3),
        "compareAndExchangeAcquire" => (10, 3),
        "compareAndExchangeRelease" => (11, 3),
        "weakCompareAndSetPlain" => (12, 2),
        "weakCompareAndSet" => (13, 2),
        "weakCompareAndSetAcquire" => (14, 2),
        "weakCompareAndSetRelease" => (15, 2),
        "getAndSet" => (16, 4),
        "getAndSetAcquire" => (17, 4),
        "getAndSetRelease" => (18, 4),
        "getAndAdd" => (19, 4),
        "getAndAddAcquire" => (20, 4),
        "getAndAddRelease" => (21, 4),
        "getAndBitwiseOr" => (22, 4),
        "getAndBitwiseOrRelease" => (23, 4),
        "getAndBitwiseOrAcquire" => (24, 4),
        "getAndBitwiseAnd" => (25, 4),
        "getAndBitwiseAndRelease" => (26, 4),
        "getAndBitwiseAndAcquire" => (27, 4),
        "getAndBitwiseXor" => (28, 4),
        "getAndBitwiseXorRelease" => (29, 4),
        "getAndBitwiseXorAcquire" => (30, 4),
        _ => return None,
    })
}

fn read_non_null_array_elem(table: &Value, index: usize) -> Option<Value> {
    let Value::Object(Some(obj)) = table else {
        return None;
    };
    let len = obj.array_len()?;
    if index >= len {
        return None;
    }
    let elem = obj.array_get_ordered(index, Ordering::Acquire).ok()?;
    (!elem.is_null()).then_some(elem)
}

/// Resolves a direct `VarHandle` access-mode call site into a compiled `VarForm` static
/// `FastFunction` installed into `CallIc::MH_FAST` (for zero-FFI inline monomorphic dispatch in
/// Cranelift IR and lock-free polymorphic dispatch in `jit_fast_invoke_slow`).
#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "verifies VarHandle call-site compatibility, resolves VarForm MemberName, and compiles the static accessor"
)]
async fn try_resolve_poly_varhandle_fast(
    vm: &Arc<crate::VM>,
    thread: &Arc<crate::Thread>,
    compiler: &crate::jit::Compiler,
    caller_class: &Arc<Class>,
    method_name: &str,
    call_site_desc: &str,
    call_site: Option<&crate::frame::PolymorphicSite>,
    parameters: &[Value],
    mh_dispatch_tbl: &MhDispatchTable,
) -> crate::Result<Option<ResolvedPolyMhFast>> {
    let caller_unloadable = caller_class.is_unloadable();
    let Some((mode_ordinal, access_type_ordinal)) = varhandle_access_mode_ordinals(method_name)
    else {
        return Ok(None);
    };
    let Some(vh_val) = parameters.first() else {
        return Ok(None);
    };
    let Value::Object(Some(vh_gc)) = vh_val else {
        return Ok(None);
    };
    let vh_ptr = vh_gc.header_ptr() as usize;
    if !mh_dispatch_tbl.can_accept(vh_ptr, 0) {
        return Ok(None);
    }
    let Ok(vh_class) = vh_gc.object_class() else {
        return Ok(None);
    };
    if vh_class.is_unloadable()
        || matches!(
            vh_class.name(),
            "java/lang/invoke/IndirectVarHandle" | "java/lang/invoke/LazyInitializingVarHandle"
        )
    {
        return Ok(None);
    }

    let desc_java = JavaStr::cow_from_str(call_site_desc);
    let Ok((param_types, ret_type)) = FieldType::parse_method_descriptor(&desc_java) else {
        return Ok(None);
    };
    let expected_ret_kind = ret_type
        .as_ref()
        .map_or(FastValueKind::Void, field_type_to_fast_kind);

    let (vform, exact_behavior, cached_mt) = {
        let Ok(vh_obj) = vh_val.as_object_ref() else {
            return Ok(None);
        };
        let Ok(vform) = vh_obj.value("vform") else {
            return Ok(None);
        };
        if vform.is_null() {
            return Ok(None);
        }
        let exact = vh_obj
            .value("exact")
            .ok()
            .and_then(|v| v.as_bool().ok())
            .unwrap_or(false);
        let mt_table = vh_obj.value("methodTypeTable").ok().or_else(|| {
            let inv = vh_obj
                .value("typesAndInvokers")
                .ok()
                .filter(|v| !v.is_null())?;
            inv.as_object_ref().ok()?.value("methodType_table").ok()
        });
        let cached_mt =
            mt_table.and_then(|tbl| read_non_null_array_elem(&tbl, access_type_ordinal));
        (vform, exact, cached_mt)
    };

    let target_mt = if let Some(mt) = cached_mt {
        mt
    } else {
        let Ok(am_cls) = thread.class("java/lang/invoke/VarHandle$AccessMode").await else {
            return Ok(None);
        };
        let Ok(values_arr) = am_cls.static_value("$VALUES") else {
            return Ok(None);
        };
        let Some(am_val) = usize::try_from(mode_ordinal)
            .ok()
            .and_then(|idx| read_non_null_array_elem(&values_arr, idx))
        else {
            return Ok(None);
        };
        let Ok(resolved_mt) = thread
            .try_invoke(
                "java/lang/invoke/VarHandle",
                "accessModeType(Ljava/lang/invoke/VarHandle$AccessMode;)Ljava/lang/invoke/MethodType;",
                &[vh_val.clone(), am_val],
            )
            .await
        else {
            return Ok(None);
        };
        resolved_mt
    };

    if mh_compile::method_type_references_unloadable(thread, &target_mt).await {
        return Ok(None);
    }

    // Verify call-site compatibility against `CallSiteSignature`: exact type match, or safe
    // non-exact widening-upcast / void-discard match needing zero runtime casts or boxing. Fail
    // closed if call-site metadata is absent so incompatible invocations fall back cleanly.
    let Some(crate::frame::PolymorphicSite::Signature(sig)) = call_site else {
        return Ok(None);
    };
    let (tgt_ptypes, tgt_rtype) = {
        let Ok(obj) = target_mt.as_object_ref() else {
            return Ok(None);
        };
        let Ok(pt) = obj.value("ptypes") else {
            return Ok(None);
        };
        let Ok(rt) = obj.value("rtype") else {
            return Ok(None);
        };
        let Ok(arr) = pt.as_reference() else {
            return Ok(None);
        };
        let Ok((_, vec)) = arr.as_class_vec_ref() else {
            return Ok(None);
        };
        (vec, rt)
    };
    if sig.parameter_types.len() != tgt_ptypes.len() {
        return Ok(None);
    }
    for (src_cls, dst_m) in sig.parameter_types.iter().zip(tgt_ptypes.iter()) {
        let Ok(dst_cls) =
            ristretto_intrinsics::java::lang::class::get_class_no_init(&**thread, dst_m).await
        else {
            return Ok(None);
        };
        let same_param = Arc::ptr_eq(src_cls, &dst_cls)
            || (src_cls.is_primitive()
                && dst_cls.is_primitive()
                && src_cls.name() == dst_cls.name());
        if !same_param
            && (exact_behavior
                || src_cls.is_primitive()
                || dst_cls.is_primitive()
                || !dst_cls.is_assignable_from(&**thread, src_cls).await?)
        {
            return Ok(None);
        }
    }
    let Ok(tgt_ret_cls) =
        ristretto_intrinsics::java::lang::class::get_class_no_init(&**thread, &tgt_rtype).await
    else {
        return Ok(None);
    };
    let same_ret = Arc::ptr_eq(&sig.return_type, &tgt_ret_cls)
        || (sig.return_type.is_primitive()
            && tgt_ret_cls.is_primitive()
            && sig.return_type.name() == tgt_ret_cls.name());
    if !same_ret
        && (exact_behavior
            || (sig.return_type.name() != "void"
                && (sig.return_type.is_primitive()
                    || tgt_ret_cls.is_primitive()
                    || !sig
                        .return_type
                        .is_assignable_from(&**thread, &tgt_ret_cls)
                        .await?)))
    {
        return Ok(None);
    }

    // Resolve the static JDK accessor method from `VarForm.memberName_table[mode_ordinal]`.
    let cached_member = vform
        .as_object_ref()
        .ok()
        .and_then(|o| o.value("memberName_table").ok())
        .and_then(|tbl| {
            let idx = usize::try_from(mode_ordinal).ok()?;
            read_non_null_array_elem(&tbl, idx)
        });
    let member_val = if let Some(member) = cached_member {
        member
    } else {
        let Ok(resolved_member) = thread
            .try_invoke(
                "java/lang/invoke/VarForm",
                "getMemberName(I)Ljava/lang/invoke/MemberName;",
                &[vform, Value::Int(mode_ordinal)],
            )
            .await
        else {
            return Ok(None);
        };
        if resolved_member.is_null() {
            return Ok(None);
        }
        resolved_member
    };

    let Some((ref_class, mname, mdesc, ref_kind)) =
        mh_compile::extract_member_info(thread, &member_val).await
    else {
        return Ok(None);
    };
    if ref_kind != ReferenceKind::InvokeStatic || ref_class.is_unloadable() {
        return Ok(None);
    }
    let Ok(resolved_m) = ref_class.resolve_method(&mname, &mdesc) else {
        return Ok(None);
    };
    let target_class = resolved_m.declaring_class;
    let target_method = resolved_m.method;
    if !target_method.is_static()
        || target_method.is_native()
        || target_method.is_abstract()
        || target_class.is_unloadable()
    {
        return Ok(None);
    }
    if !target_class.is_initialized()? {
        thread.initialize_class(&target_class).await?;
    }

    let callee_fn = if let Some(existing) = compiler.lookup_fast_compiled(&target_method) {
        existing
    } else {
        thread.verify_class_if_needed(vm, &target_class).await?;
        let Some(target_fn) = compiler
            .compile_fast_eager(vm, thread, &target_class, &target_method)
            .await
        else {
            return Ok(None);
        };
        target_fn
    };

    // `VarForm` static methods accept `(VarHandle, ...erased_args...)` — exact match with
    // `raw_args` when `FLAG_DROP_FIRST == 0`.
    if callee_fn.arg_kinds().len() != 1 + param_types.len()
        || callee_fn.arg_kinds().first().copied() != Some(FastValueKind::Object)
        || !callee_fn
            .arg_kinds()
            .iter()
            .skip(1)
            .zip(param_types.iter())
            .all(|(&ak, ft)| ak == field_type_to_fast_kind(ft))
        || (expected_ret_kind != FastValueKind::Void
            && callee_fn.return_kind() != expected_ret_kind)
    {
        return Ok(None);
    }

    if !sig
        .parameter_types
        .iter()
        .all(|cls| super::target_safe_for_caller_ic(caller_class, cls))
        || !super::target_safe_for_caller_ic(caller_class, &sig.return_type)
    {
        return Ok(None);
    }

    let fn_ptr = callee_fn.entry_point_addr();
    let owner: Arc<dyn std::any::Any + Send + Sync> = if caller_unloadable {
        if !compiler.register_unloadable_ic_ref(
            Arc::as_ptr(caller_class) as usize,
            Value::Object(Some(vh_gc.clone())),
        ) {
            return Ok(None);
        }
        Arc::new(callee_fn.clone())
    } else {
        Arc::new((callee_fn.clone(), vh_gc.clone()))
    };
    Ok(Some(ResolvedPolyMhFast {
        entry: MhDispatchEntry {
            key_ptr: vh_ptr,
            fn_ptr,
            constant_bits: 0,
            call_site_ptr: 0,
            expected_target_ptr: 0,
            target_field_offset: 0,
            expected_recv_tid: 0,
            flags: 0,
        },
        owner,
        callee_fn: Some(callee_fn),
    }))
}

#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "resolves polymorphic MethodHandle.invokeExact/invokeBasic/invoke/linkTo* targets for CallIc::MH_FAST"
)]
async fn try_resolve_poly_mh_fast(
    vm: &Arc<crate::VM>,
    thread: &Arc<crate::Thread>,
    gc: &Arc<ristretto_gc::GarbageCollector>,
    compiler: &crate::jit::Compiler,
    caller_class: &Arc<Class>,
    method_name: &str,
    call_site_desc: &str,
    call_site_type: Option<&Value>,
    parameters: &[Value],
    mh_dispatch_tbl: &MhDispatchTable,
) -> crate::Result<Option<ResolvedPolyMhFast>> {
    let desc_java = JavaStr::cow_from_str(call_site_desc);
    let Ok((param_types, ret_type)) = FieldType::parse_method_descriptor(&desc_java) else {
        return Ok(None);
    };
    let expected_ret_kind = ret_type
        .as_ref()
        .map_or(FastValueKind::Void, field_type_to_fast_kind);
    let caller_unloadable = caller_class.is_unloadable();
    let caller_cls_ptr = Arc::as_ptr(caller_class) as usize;

    match method_name {
        "invokeExact" | "invokeBasic" | "invoke" => {
            let Some(mh_val) = parameters.first() else {
                return Ok(None);
            };
            let Value::Object(Some(mh_gc)) = mh_val else {
                return Ok(None);
            };
            let mh_ptr = mh_gc.header_ptr() as usize;
            if !mh_dispatch_tbl.can_accept(mh_ptr, 0) {
                return Ok(None);
            }
            let actual_mt_val = {
                let Ok(mh_obj) = mh_val.as_object_ref() else {
                    return Ok(None);
                };
                mh_obj.value("type").ok().filter(|v| !v.is_null())
            };
            if matches!(method_name, "invokeExact" | "invoke") {
                let Some(Value::Object(Some(cs_mt))) = call_site_type else {
                    return Ok(None);
                };
                let Some(Value::Object(Some(type_gc))) = &actual_mt_val else {
                    return Ok(None);
                };
                if type_gc.header_ptr() != cs_mt.header_ptr() {
                    return Ok(None);
                }
            }
            if !mh_gc
                .object_class()
                .is_ok_and(|c| super::target_safe_for_caller_ic(caller_class, &c))
            {
                return Ok(None);
            }
            if let Some(mt) = &actual_mt_val
                && !mh_compile::method_type_safe_for_caller_ic(thread, caller_class, mt).await
            {
                return Ok(None);
            }

            let dyn_cs = mh_compile::try_extract_dynamic_invoker_call_site(mh_val);
            let (effective_mh, cs_guard_info): (Value, Option<(GcObject, u32, GcObject)>) =
                if let Some((cs_val, target_off, cur_target)) = dyn_cs {
                    let (Value::Object(Some(cs_gc)), Value::Object(Some(target_gc))) =
                        (cs_val, cur_target.clone())
                    else {
                        return Ok(None);
                    };
                    if !cs_gc
                        .object_class()
                        .is_ok_and(|c| super::target_safe_for_caller_ic(caller_class, &c))
                        || !target_gc
                            .object_class()
                            .is_ok_and(|c| super::target_safe_for_caller_ic(caller_class, &c))
                    {
                        return Ok(None);
                    }
                    (cur_target, Some((cs_gc, target_off, target_gc)))
                } else {
                    (mh_val.clone(), None)
                };

            let Some(lowered) = mh_compile::lower_method_handle_for_invoke(
                thread,
                gc,
                caller_class,
                caller_unloadable,
                &effective_mh,
                call_site_desc,
                &param_types,
                ret_type.as_ref(),
            )
            .await?
            else {
                return Ok(None);
            };

            let (call_site_ptr, target_field_offset, expected_target_ptr, cs_owner_pair) =
                if let Some((cs_gc, off, target_gc)) = cs_guard_info {
                    (
                        cs_gc.header_ptr() as usize,
                        off,
                        target_gc.header_ptr() as usize,
                        Some((cs_gc, target_gc)),
                    )
                } else {
                    (0usize, 0u32, 0usize, None)
                };

            let register_unloadable_mh_refs = |extra_obj: Option<&GcObject>,
                                               thunk: Option<&Arc<mh_compile::MhThunkContext>>|
             -> bool {
                if !compiler
                    .register_unloadable_ic_ref(caller_cls_ptr, Value::Object(Some(mh_gc.clone())))
                {
                    return false;
                }
                if let Some((cs_gc, target_gc)) = &cs_owner_pair
                    && (!compiler.register_unloadable_ic_ref(
                        caller_cls_ptr,
                        Value::Object(Some(cs_gc.clone())),
                    ) || !compiler.register_unloadable_ic_ref(
                        caller_cls_ptr,
                        Value::Object(Some(target_gc.clone())),
                    ))
                {
                    return false;
                }
                if let Some(obj) = extra_obj
                    && !compiler.register_unloadable_ic_ref(
                        caller_cls_ptr,
                        Value::Object(Some(obj.clone())),
                    )
                {
                    return false;
                }
                if let Some(thunk) = thunk {
                    for (chv, _) in thunk.const_objects.values() {
                        if !compiler.register_unloadable_ic_chv(caller_cls_ptr, chv.clone()) {
                            return false;
                        }
                    }
                }
                true
            };

            match lowered {
                LoweredMh::Constant { value } => {
                    let encoded = encode_opt_value(Some(value.clone()), ret_type.as_ref());
                    let const_gc = match value {
                        Value::Object(Some(obj)) => {
                            if !obj
                                .object_class()
                                .is_ok_and(|c| super::target_safe_for_caller_ic(caller_class, &c))
                            {
                                return Ok(None);
                            }
                            Some(obj)
                        }
                        _ => None,
                    };
                    let owner: Arc<dyn std::any::Any + Send + Sync> = if caller_unloadable {
                        if !register_unloadable_mh_refs(const_gc.as_ref(), None) {
                            return Ok(None);
                        }
                        Arc::new(())
                    } else {
                        Arc::new((mh_gc.clone(), cs_owner_pair, const_gc))
                    };
                    Ok(Some(ResolvedPolyMhFast {
                        entry: MhDispatchEntry {
                            key_ptr: mh_ptr,
                            fn_ptr: 0,
                            constant_bits: encoded,
                            call_site_ptr,
                            expected_target_ptr,
                            target_field_offset,
                            expected_recv_tid: 0,
                            flags: MhDispatchEntry::FLAG_DROP_FIRST
                                | MhDispatchEntry::FLAG_IS_CONSTANT,
                        },
                        owner,
                        callee_fn: None,
                    }))
                }
                LoweredMh::DirectMethod {
                    target_class,
                    target_method,
                    has_receiver_null_check,
                } => {
                    if has_receiver_null_check
                        && matches!(parameters.get(1), None | Some(Value::Object(None)))
                    {
                        return Ok(None);
                    }
                    if !super::target_safe_for_caller_ic(caller_class, &target_class) {
                        return Ok(None);
                    }
                    let intrinsic = vm
                        .method_registry()
                        .bind(target_class.name(), &target_method)?;
                    let callee_fn = if let Some(intr) = intrinsic {
                        compiler.compile_sync_intrinsic(thread, &target_class, &target_method, intr)
                    } else {
                        thread.verify_class_if_needed(vm, &target_class).await?;
                        compiler
                            .compile_fast_eager(vm, thread, &target_class, &target_method)
                            .await
                    };
                    let Some(callee_fn) = callee_fn else {
                        return Ok(None);
                    };
                    if callee_fn.arg_kinds().len() != param_types.len()
                        || callee_fn.return_kind() != expected_ret_kind
                        || !callee_fn
                            .arg_kinds()
                            .iter()
                            .zip(param_types.iter())
                            .all(|(&ak, ft)| ak == field_type_to_fast_kind(ft))
                    {
                        return Ok(None);
                    }
                    let mut flags = MhDispatchEntry::FLAG_DROP_FIRST;
                    if has_receiver_null_check {
                        flags |= MhDispatchEntry::FLAG_NULL_CHECK_ARG0;
                    }
                    let fn_ptr = callee_fn.entry_point_addr();
                    let owner: Arc<dyn std::any::Any + Send + Sync> = if caller_unloadable {
                        if !register_unloadable_mh_refs(None, None) {
                            return Ok(None);
                        }
                        Arc::new(callee_fn.clone())
                    } else {
                        Arc::new((callee_fn.clone(), mh_gc.clone(), cs_owner_pair))
                    };
                    Ok(Some(ResolvedPolyMhFast {
                        entry: MhDispatchEntry {
                            key_ptr: mh_ptr,
                            fn_ptr,
                            constant_bits: 0,
                            call_site_ptr,
                            expected_target_ptr,
                            target_field_offset,
                            expected_recv_tid: 0,
                            flags,
                        },
                        owner,
                        callee_fn: Some(callee_fn),
                    }))
                }
                LoweredMh::SyntheticThunk {
                    owner: thunk_owner,
                    method: thunk_method,
                } => {
                    if thunk_owner.mh_thunk.as_ref().is_some_and(|t| {
                        t.referenced_classes
                            .iter()
                            .any(|c| !super::target_safe_for_caller_ic(caller_class, c))
                    }) {
                        return Ok(None);
                    }
                    if thunk_method.parameters().len() != param_types.len()
                        || thunk_method
                            .return_type()
                            .map_or(FastValueKind::Void, field_type_to_fast_kind)
                            != expected_ret_kind
                        || !thunk_method
                            .parameters()
                            .iter()
                            .zip(param_types.iter())
                            .all(|(tp, ft)| {
                                field_type_to_fast_kind(tp) == field_type_to_fast_kind(ft)
                            })
                    {
                        return Ok(None);
                    }
                    let Some(callee_fn) = compiler
                        .compile_mh_thunk(vm, thread, &thunk_owner, &thunk_method)
                        .await
                    else {
                        return Ok(None);
                    };
                    if callee_fn.arg_kinds().len() != param_types.len()
                        || callee_fn.return_kind() != expected_ret_kind
                        || !callee_fn
                            .arg_kinds()
                            .iter()
                            .zip(param_types.iter())
                            .all(|(&ak, ft)| ak == field_type_to_fast_kind(ft))
                    {
                        return Ok(None);
                    }
                    let fn_ptr = callee_fn.entry_point_addr();
                    let owner: Arc<dyn std::any::Any + Send + Sync> = if caller_unloadable {
                        if !register_unloadable_mh_refs(None, thunk_owner.mh_thunk.as_ref()) {
                            return Ok(None);
                        }
                        Arc::new(callee_fn.clone())
                    } else {
                        Arc::new((callee_fn.clone(), mh_gc.clone(), cs_owner_pair))
                    };
                    Ok(Some(ResolvedPolyMhFast {
                        entry: MhDispatchEntry {
                            key_ptr: mh_ptr,
                            fn_ptr,
                            constant_bits: 0,
                            call_site_ptr,
                            expected_target_ptr,
                            target_field_offset,
                            expected_recv_tid: 0,
                            flags: MhDispatchEntry::FLAG_DROP_FIRST,
                        },
                        owner,
                        callee_fn: Some(callee_fn),
                    }))
                }
                LoweredMh::Constructor { .. } => Ok(None),
            }
        }
        "linkToStatic" | "linkToSpecial" | "linkToVirtual" | "linkToInterface" => {
            if parameters.is_empty() || param_types.is_empty() {
                return Ok(None);
            }
            let Some(member_val) = parameters.last() else {
                return Ok(None);
            };
            let Value::Object(Some(member_gc)) = member_val else {
                return Ok(None);
            };
            let member_ptr = member_gc.header_ptr() as usize;
            if member_ptr == 0 {
                return Ok(None);
            }
            if matches!(method_name, "linkToStatic" | "linkToSpecial")
                && !mh_dispatch_tbl.can_accept(member_ptr, 0)
            {
                return Ok(None);
            }
            let Some((ref_class, mname, mdesc, ref_kind)) =
                mh_compile::extract_member_info(thread, member_val).await
            else {
                return Ok(None);
            };
            if mname.starts_with("interpret_")
                || !super::target_safe_for_caller_ic(caller_class, &ref_class)
            {
                return Ok(None);
            }
            let member_type = member_val
                .as_object_ref()
                .ok()
                .and_then(|o| o.value("type").ok())
                .filter(|v| !v.is_null());
            if let Some(member_type) = &member_type
                && !mh_compile::member_type_safe_for_caller_ic(thread, caller_class, member_type)
                    .await
            {
                return Ok(None);
            }
            let Some(forwarded_param_types) = param_types
                .len()
                .checked_sub(1)
                .and_then(|n| param_types.get(..n))
            else {
                return Ok(None);
            };
            let (target_class, target_method, expected_recv_tid, null_check_arg0) =
                match method_name {
                    "linkToStatic" => {
                        if ref_kind != ReferenceKind::InvokeStatic {
                            return Ok(None);
                        }
                        let Ok(resolved_m) = ref_class.resolve_method(&mname, &mdesc) else {
                            return Ok(None);
                        };
                        if !resolved_m.method.is_static()
                            || !matches!(resolved_m.declaring_class.is_initialized(), Ok(true))
                        {
                            return Ok(None);
                        }
                        (resolved_m.declaring_class, resolved_m.method, 0u32, false)
                    }
                    "linkToSpecial" => {
                        if !matches!(
                            ref_kind,
                            ReferenceKind::InvokeSpecial
                                | ReferenceKind::InvokeVirtual
                                | ReferenceKind::InvokeInterface
                        ) {
                            return Ok(None);
                        }
                        if matches!(parameters.first(), None | Some(Value::Object(None))) {
                            return Ok(None);
                        }
                        let Ok(resolved_m) = ref_class.resolve_method(&mname, &mdesc) else {
                            return Ok(None);
                        };
                        let Ok(selected) = ref_class.select_special_method(&ref_class, &resolved_m)
                        else {
                            return Ok(None);
                        };
                        if selected.method.is_static() {
                            return Ok(None);
                        }
                        (selected.declaring_class, selected.method, 0u32, true)
                    }
                    "linkToVirtual" | "linkToInterface" => {
                        let expected_kind_ok = if method_name == "linkToInterface" {
                            ref_kind == ReferenceKind::InvokeInterface
                        } else {
                            matches!(
                                ref_kind,
                                ReferenceKind::InvokeVirtual | ReferenceKind::InvokeInterface
                            )
                        };
                        if !expected_kind_ok {
                            return Ok(None);
                        }
                        let Some(Value::Object(Some(recv_gc))) = parameters.first() else {
                            return Ok(None);
                        };
                        let Ok(recv_cls) = recv_gc.object_class() else {
                            return Ok(None);
                        };
                        if !super::target_safe_for_caller_ic(caller_class, &recv_cls) {
                            return Ok(None);
                        }
                        if !ref_class.is_assignable_from(&**thread, &recv_cls).await? {
                            return Ok(None);
                        }
                        // SAFETY: `recv_gc` is a live rooted `GcObject`.
                        let rtid = unsafe { (*recv_gc.header_ptr()).type_id };
                        if rtid == 0 || !mh_dispatch_tbl.can_accept(member_ptr, rtid) {
                            return Ok(None);
                        }
                        let resolved_m = if method_name == "linkToInterface" {
                            ref_class.resolve_interface_method(&mname, &mdesc)
                        } else {
                            ref_class.resolve_method(&mname, &mdesc)
                        };
                        let Ok(resolved_m) = resolved_m else {
                            return Ok(None);
                        };
                        let Ok(selected) = recv_cls.select_concrete_method(&resolved_m) else {
                            return Ok(None);
                        };
                        if method_name == "linkToInterface"
                            && !selected.method.is_public()
                            && !selected.method.is_private()
                        {
                            return Ok(None);
                        }
                        (selected.declaring_class, selected.method, rtid, true)
                    }
                    _ => return Ok(None),
                };

            if !super::target_safe_for_caller_ic(caller_class, &target_class) {
                return Ok(None);
            }
            let intrinsic = vm
                .method_registry()
                .bind(target_class.name(), &target_method)?;
            let callee_fn = if let Some(intr) = intrinsic {
                compiler.compile_sync_intrinsic(thread, &target_class, &target_method, intr)
            } else {
                #[cfg(not(target_family = "wasm"))]
                {
                    if let Some(existing) = compiler.lookup_fast_compiled(&target_method) {
                        Some(existing)
                    } else if compiler.record_jit_slow_call_and_should_compile_eager(
                        vm,
                        &target_class,
                        &target_method,
                    ) {
                        thread.verify_class_if_needed(vm, &target_class).await?;
                        compiler
                            .compile_fast_eager(vm, thread, &target_class, &target_method)
                            .await
                    } else {
                        None
                    }
                }
                #[cfg(target_family = "wasm")]
                {
                    compiler.lookup_fast_compiled(&target_method)
                }
            };
            let Some(callee_fn) = callee_fn else {
                return Ok(None);
            };
            if callee_fn.arg_kinds().len() != forwarded_param_types.len()
                || callee_fn.return_kind() != expected_ret_kind
                || !callee_fn
                    .arg_kinds()
                    .iter()
                    .zip(forwarded_param_types.iter())
                    .all(|(&ak, ft)| ak == field_type_to_fast_kind(ft))
            {
                return Ok(None);
            }
            let mut flags = MhDispatchEntry::FLAG_KEY_IS_LAST;
            if null_check_arg0 {
                flags |= MhDispatchEntry::FLAG_NULL_CHECK_ARG0;
            }
            let fn_ptr = callee_fn.entry_point_addr();
            let owner: Arc<dyn std::any::Any + Send + Sync> = if caller_unloadable {
                if !compiler.register_unloadable_ic_ref(
                    caller_cls_ptr,
                    Value::Object(Some(member_gc.clone())),
                ) {
                    return Ok(None);
                }
                Arc::new(callee_fn.clone())
            } else {
                Arc::new((callee_fn.clone(), member_gc.clone()))
            };
            Ok(Some(ResolvedPolyMhFast {
                entry: MhDispatchEntry {
                    key_ptr: member_ptr,
                    fn_ptr,
                    constant_bits: 0,
                    call_site_ptr: 0,
                    expected_target_ptr: 0,
                    target_field_offset: 0,
                    expected_recv_tid,
                    flags,
                },
                owner,
                callee_fn: Some(callee_fn),
            }))
        }
        _ => Ok(None),
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod poly_mh_tests {
    use super::*;
    use crate::JavaObject;
    use ristretto_classfile::attributes::{Attribute, Instruction};
    use ristretto_classfile::{
        BaseType, ClassAccessFlags, ClassFile, ConstantPool, FieldType, JAVA_8, Method,
        MethodAccessFlags,
    };
    use ristretto_classloader::{Class, Object};

    #[expect(
        clippy::too_many_lines,
        reason = "exercises try_resolve_poly_mh_fast across linkToStatic, linkToSpecial, linkToVirtual, and linkToInterface"
    )]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn try_resolve_poly_mh_fast_covers_link_to_variants() -> crate::Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let compiler = vm
            .compiler()
            .expect("JIT compiler must be enabled on multi_thread runtime");
        let gc = vm.garbage_collector();
        let object_cls = thread.class("java/lang/Object").await?;

        let make_const_int_method = |pool: &mut ConstantPool<'static>,
                                     flags: MethodAccessFlags,
                                     name: &str,
                                     ret_val: i8|
         -> crate::Result<Method> {
            let code_idx = pool.add_utf8("Code")?;
            let name_idx = pool.add_utf8(name)?;
            let desc_idx = pool.add_utf8("()I")?;
            Ok(Method {
                access_flags: flags,
                name_index: name_idx,
                descriptor_index: desc_idx,
                attributes: vec![Attribute::Code {
                    name_index: code_idx,
                    max_stack: 1,
                    max_locals: u16::from(!flags.contains(MethodAccessFlags::STATIC)),
                    code: vec![Instruction::Bipush(ret_val), Instruction::Ireturn],
                    exception_table: Vec::new(),
                    attributes: Vec::new(),
                }],
            })
        };

        let iface_cls = {
            let mut pool = ConstantPool::default();
            let this_cls = pool.add_class("PolyFastIface")?;
            let obj_ref = pool.add_class("java/lang/Object")?;
            let m = make_const_int_method(&mut pool, MethodAccessFlags::PUBLIC, "id", 1)?;
            let cls = Class::from(
                None,
                ClassFile {
                    version: JAVA_8,
                    constant_pool: pool,
                    access_flags: ClassAccessFlags::PUBLIC
                        | ClassAccessFlags::INTERFACE
                        | ClassAccessFlags::ABSTRACT,
                    this_class: this_cls,
                    super_class: obj_ref,
                    methods: vec![m],
                    ..Default::default()
                },
            )?;
            cls.set_parent(Some(object_cls.clone()))?;
            cls.finalize_field_layout()?;
            thread.register_class(cls.clone()).await?;
            cls.begin_initialization(thread.logical_thread_id())?;
            cls.complete_initialization()?;
            cls
        };

        let impl_cls = {
            let mut pool = ConstantPool::default();
            let this_cls = pool.add_class("PolyFastImpl")?;
            let obj_ref = pool.add_class("java/lang/Object")?;
            let iface_ref = pool.add_class("PolyFastIface")?;
            let m_id = make_const_int_method(&mut pool, MethodAccessFlags::PUBLIC, "id", 2)?;
            let m_stat = make_const_int_method(
                &mut pool,
                MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                "stat",
                3,
            )?;
            let cls = Class::from(
                None,
                ClassFile {
                    version: JAVA_8,
                    constant_pool: pool,
                    access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                    this_class: this_cls,
                    super_class: obj_ref,
                    interfaces: vec![iface_ref],
                    methods: vec![m_id, m_stat],
                    ..Default::default()
                },
            )?;
            cls.set_parent(Some(object_cls.clone()))?;
            cls.set_interfaces(vec![iface_cls.clone()])?;
            cls.finalize_field_layout()?;
            thread.register_class(cls.clone()).await?;
            cls.begin_initialization(thread.logical_thread_id())?;
            cls.complete_initialization()?;
            cls
        };

        // Pre-compile methods so `lookup_fast_compiled` hits immediately.
        let iface_id_m = iface_cls.try_get_method("id", "()I")?;
        let impl_id_m = impl_cls.try_get_method("id", "()I")?;
        let impl_stat_m = impl_cls.try_get_method("stat", "()I")?;
        let _ = compiler
            .compile_fast_eager(&vm, &thread, &iface_cls, &iface_id_m)
            .await;
        let _ = compiler
            .compile_fast_eager(&vm, &thread, &impl_cls, &impl_id_m)
            .await;
        let _ = compiler
            .compile_fast_eager(&vm, &thread, &impl_cls, &impl_stat_m)
            .await;

        let lookup_cls = thread
            .class("java/lang/invoke/MethodHandles$Lookup")
            .await?;
        let impl_lookup = lookup_cls.static_value("IMPL_LOOKUP")?;
        let int_mirror = thread.class("int").await?.to_object(&thread).await?;
        let mt_void_int = thread
            .try_invoke(
                "java/lang/invoke/MethodType",
                "methodType(Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
                std::slice::from_ref(&int_mirror),
            )
            .await?;
        let impl_mirror = impl_cls.to_object(&thread).await?;
        let iface_mirror = iface_cls.to_object(&thread).await?;

        let dmh_stat = thread
            .try_invoke(
                lookup_cls.name(),
                "findStatic(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup.clone(),
                    impl_mirror.clone(),
                    "stat".to_object(&thread).await?,
                    mt_void_int.clone(),
                ],
            )
            .await?;
        let dmh_virt = thread
            .try_invoke(
                lookup_cls.name(),
                "findVirtual(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup.clone(),
                    impl_mirror.clone(),
                    "id".to_object(&thread).await?,
                    mt_void_int.clone(),
                ],
            )
            .await?;
        let dmh_iface = thread
            .try_invoke(
                lookup_cls.name(),
                "findVirtual(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup,
                    iface_mirror,
                    "id".to_object(&thread).await?,
                    mt_void_int,
                ],
            )
            .await?;

        let mn_stat = dmh_stat.as_object_ref()?.value("member")?;
        let mn_virt = dmh_virt.as_object_ref()?.value("member")?;
        let mn_iface = dmh_iface.as_object_ref()?.value("member")?;
        let recv_obj =
            Value::try_from_object_async(gc, Object::new_in_async(gc, impl_cls.clone()).await?)
                .await?;
        let empty_tbl = MhDispatchTable::default();

        // 1. linkToStatic
        let res_stat = try_resolve_poly_mh_fast(
            &vm,
            &thread,
            gc,
            compiler,
            &object_cls,
            "linkToStatic",
            "(Ljava/lang/Object;)I",
            None,
            std::slice::from_ref(&mn_stat),
            &empty_tbl,
        )
        .await?;
        assert!(res_stat.is_some());

        // 2. linkToSpecial (with InvokeVirtual MemberName, non-null receiver, and null receiver -> None)
        let res_spec = try_resolve_poly_mh_fast(
            &vm,
            &thread,
            gc,
            compiler,
            &object_cls,
            "linkToSpecial",
            "(LPolyFastImpl;Ljava/lang/Object;)I",
            None,
            &[recv_obj.clone(), mn_virt.clone()],
            &empty_tbl,
        )
        .await?;
        assert!(res_spec.is_some());
        assert!(
            try_resolve_poly_mh_fast(
                &vm,
                &thread,
                gc,
                compiler,
                &object_cls,
                "linkToSpecial",
                "(LPolyFastImpl;Ljava/lang/Object;)I",
                None,
                &[Value::Object(None), mn_virt.clone()],
                &empty_tbl,
            )
            .await?
            .is_none()
        );
        // Mismatched ref_kind (InvokeStatic on linkToSpecial) -> None
        assert!(
            try_resolve_poly_mh_fast(
                &vm,
                &thread,
                gc,
                compiler,
                &object_cls,
                "linkToSpecial",
                "(LPolyFastImpl;Ljava/lang/Object;)I",
                None,
                &[recv_obj.clone(), mn_stat.clone()],
                &empty_tbl,
            )
            .await?
            .is_none()
        );

        // 3. linkToVirtual
        let res_virt = try_resolve_poly_mh_fast(
            &vm,
            &thread,
            gc,
            compiler,
            &object_cls,
            "linkToVirtual",
            "(LPolyFastImpl;Ljava/lang/Object;)I",
            None,
            &[recv_obj.clone(), mn_virt.clone()],
            &empty_tbl,
        )
        .await?;
        assert!(res_virt.is_some());

        // 4. linkToInterface (valid + mismatched ref_kind + wrong receiver type -> None)
        let res_iface = try_resolve_poly_mh_fast(
            &vm,
            &thread,
            gc,
            compiler,
            &object_cls,
            "linkToInterface",
            "(LPolyFastIface;Ljava/lang/Object;)I",
            None,
            &[recv_obj.clone(), mn_iface.clone()],
            &empty_tbl,
        )
        .await?;
        assert!(res_iface.is_some());
        assert!(
            try_resolve_poly_mh_fast(
                &vm,
                &thread,
                gc,
                compiler,
                &object_cls,
                "linkToInterface",
                "(LPolyFastIface;Ljava/lang/Object;)I",
                None,
                &[recv_obj, mn_virt],
                &empty_tbl,
            )
            .await?
            .is_none()
        );
        let wrong_recv = "nope".to_object(&thread).await?;
        assert!(
            try_resolve_poly_mh_fast(
                &vm,
                &thread,
                gc,
                compiler,
                &object_cls,
                "linkToInterface",
                "(LPolyFastIface;Ljava/lang/Object;)I",
                None,
                &[wrong_recv, mn_iface],
                &empty_tbl,
            )
            .await?
            .is_none()
        );
        // Unknown polymorphic method name -> None
        assert!(
            try_resolve_poly_mh_fast(
                &vm,
                &thread,
                gc,
                compiler,
                &object_cls,
                "unknownPoly",
                "()I",
                None,
                &[],
                &empty_tbl,
            )
            .await?
            .is_none()
        );
        let _ = (BaseType::Int, FieldType::Base(BaseType::Int));
        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        clippy::similar_names,
        reason = "exercises try_resolve_poly_varhandle_fast exact/widened/mismatch/IndirectVarHandle and try_resolve_poly_mh_fast dynamicInvoker paths"
    )]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn poly_varhandle_and_dynamic_invoker_mh_fast_paths() -> crate::Result<()> {
        use crate::frame::PolymorphicSite;
        use ristretto_classfile::{
            ClassAccessFlags, ClassFile, ConstantPool, Field, FieldAccessFlags, JAVA_17,
        };
        use ristretto_classloader::Class;
        use ristretto_types::CallSiteSignature;

        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let compiler = vm.compiler().expect("JIT compiler enabled");
        let obj_cls = thread.class("java/lang/Object").await?;
        let str_cls = thread.class("java/lang/String").await?;
        let cs_cls = thread.class("java/lang/CharSequence").await?;
        let int_cls = thread.class("int").await?;
        let void_cls = thread.class("void").await?;

        // Synthetic box with `public int iv;` and `public CharSequence cv;`
        let box_cls = {
            let mut cp = ConstantPool::default();
            let this_cls = cp.add_class("PolyVhBox")?;
            let super_cls = cp.add_class("java/lang/Object")?;
            let f_iv = cp.add_utf8("iv")?;
            let d_iv = cp.add_utf8("I")?;
            let f_cv = cp.add_utf8("cv")?;
            let d_cv = cp.add_utf8("Ljava/lang/CharSequence;")?;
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
                            name_index: f_iv,
                            descriptor_index: d_iv,
                            field_type: FieldType::Base(BaseType::Int),
                            attributes: Vec::new(),
                        },
                        Field {
                            access_flags: FieldAccessFlags::PUBLIC,
                            name_index: f_cv,
                            descriptor_index: d_cv,
                            field_type: FieldType::Object(
                                JavaStr::cow_from_str("java/lang/CharSequence").into_owned(),
                            ),
                            attributes: Vec::new(),
                        },
                    ],
                    ..Default::default()
                },
            )?;
            cls.set_parent(Some(obj_cls.clone()))?;
            cls.finalize_field_layout()?;
            thread.register_class(cls.clone()).await?;
            cls
        };

        let lookup_cls = thread
            .class("java/lang/invoke/MethodHandles$Lookup")
            .await?;
        let impl_lookup = lookup_cls.static_value("IMPL_LOOKUP")?;
        let box_m = box_cls.to_object(&thread).await?;
        let cs_m = cs_cls.to_object(&thread).await?;
        let int_m = int_cls.to_object(&thread).await?;
        let str_m = str_cls.to_object(&thread).await?;

        let vh_cv = thread
            .try_invoke(
                lookup_cls.name(),
                "findVarHandle(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/Class;)Ljava/lang/invoke/VarHandle;",
                &[impl_lookup.clone(), box_m.clone(), "cv".to_object(&thread).await?, cs_m],
            )
            .await?;
        let vh_cv_exact = thread
            .try_invoke(
                "java/lang/invoke/VarHandle",
                "withInvokeExactBehavior()Ljava/lang/invoke/VarHandle;",
                std::slice::from_ref(&vh_cv),
            )
            .await?;
        let vh_iv = thread
            .try_invoke(
                lookup_cls.name(),
                "findVarHandle(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/Class;)Ljava/lang/invoke/VarHandle;",
                &[impl_lookup.clone(), box_m, "iv".to_object(&thread).await?, int_m.clone()],
            )
            .await?;
        let id_int = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "identity(Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
                std::slice::from_ref(&int_m),
            )
            .await?;
        let indirect_vh = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "filterValue(Ljava/lang/invoke/VarHandle;Ljava/lang/invoke/MethodHandle;Ljava/lang/invoke/MethodHandle;)Ljava/lang/invoke/VarHandle;",
                &[vh_iv.clone(), id_int.clone(), id_int],
            )
            .await?;

        let empty_tbl = MhDispatchTable::default();
        // 1. Exact/widened/void-discard/mismatched VarHandle calls!
        let sig_widened_get = PolymorphicSite::Signature(Arc::new(CallSiteSignature {
            parameter_types: vec![box_cls.clone()].into(),
            return_type: obj_cls.clone(),
        }));
        assert!(
            try_resolve_poly_varhandle_fast(
                &vm,
                &thread,
                compiler,
                &obj_cls,
                "get",
                "(LPolyVhBox;)Ljava/lang/Object;",
                Some(&sig_widened_get),
                std::slice::from_ref(&vh_cv),
                &empty_tbl,
            )
            .await?
            .is_some()
        );
        // Exact behavior rejects widened return type (`Object` vs `CharSequence`).
        assert!(
            try_resolve_poly_varhandle_fast(
                &vm,
                &thread,
                compiler,
                &obj_cls,
                "get",
                "(LPolyVhBox;)Ljava/lang/Object;",
                Some(&sig_widened_get),
                std::slice::from_ref(&vh_cv_exact),
                &empty_tbl,
            )
            .await?
            .is_none()
        );
        // Narrowing return (`String` for `CharSequence`) rejected; void discard accepted.
        let sig_narrow_get = PolymorphicSite::Signature(Arc::new(CallSiteSignature {
            parameter_types: vec![box_cls.clone()].into(),
            return_type: str_cls.clone(),
        }));
        assert!(
            try_resolve_poly_varhandle_fast(
                &vm,
                &thread,
                compiler,
                &obj_cls,
                "get",
                "(LPolyVhBox;)Ljava/lang/String;",
                Some(&sig_narrow_get),
                std::slice::from_ref(&vh_cv),
                &empty_tbl,
            )
            .await?
            .is_none()
        );
        let sig_void_get = PolymorphicSite::Signature(Arc::new(CallSiteSignature {
            parameter_types: vec![box_cls.clone()].into(),
            return_type: void_cls.clone(),
        }));
        let _ = try_resolve_poly_varhandle_fast(
            &vm,
            &thread,
            compiler,
            &obj_cls,
            "get",
            "(LPolyVhBox;)V",
            Some(&sig_void_get),
            std::slice::from_ref(&vh_cv),
            &empty_tbl,
        )
        .await?;
        // Widened param (`String` -> `CharSequence`) for `set` accepted; mismatched param rejected.
        let sig_set_str = PolymorphicSite::Signature(Arc::new(CallSiteSignature {
            parameter_types: vec![box_cls.clone(), str_cls.clone()].into(),
            return_type: void_cls.clone(),
        }));
        assert!(
            try_resolve_poly_varhandle_fast(
                &vm,
                &thread,
                compiler,
                &obj_cls,
                "set",
                "(LPolyVhBox;Ljava/lang/String;)V",
                Some(&sig_set_str),
                std::slice::from_ref(&vh_cv),
                &empty_tbl,
            )
            .await?
            .is_some()
        );
        // IndirectVarHandle, unknown mode, missing call_site, null receiver -> None.
        assert!(
            try_resolve_poly_varhandle_fast(
                &vm,
                &thread,
                compiler,
                &obj_cls,
                "get",
                "(LPolyVhBox;)I",
                Some(&sig_widened_get),
                std::slice::from_ref(&indirect_vh),
                &empty_tbl,
            )
            .await?
            .is_none()
        );
        assert!(
            try_resolve_poly_varhandle_fast(
                &vm,
                &thread,
                compiler,
                &obj_cls,
                "notAMode",
                "()V",
                None,
                std::slice::from_ref(&vh_iv),
                &empty_tbl,
            )
            .await?
            .is_none()
        );
        assert!(
            try_resolve_poly_varhandle_fast(
                &vm,
                &thread,
                compiler,
                &obj_cls,
                "get",
                "(LPolyVhBox;)I",
                None,
                std::slice::from_ref(&vh_iv),
                &empty_tbl,
            )
            .await?
            .is_none()
        );

        // 2. `try_resolve_poly_mh_fast` with `MutableCallSite.dynamicInvoker()` and
        //    `VolatileCallSite.dynamicInvoker()` + `invokeExact` MethodType mismatch!
        let mt_len = thread
            .try_invoke(
                "java/lang/invoke/MethodType",
                "methodType(Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
                std::slice::from_ref(&int_m),
            )
            .await?;
        let len_mh = thread
            .try_invoke(
                lookup_cls.name(),
                "findVirtual(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[impl_lookup, str_m, "length".to_object(&thread).await?, mt_len.clone()],
            )
            .await?;
        let mcs = thread
            .object(
                "java/lang/invoke/MutableCallSite",
                "Ljava/lang/invoke/MethodHandle;",
                std::slice::from_ref(&len_mh),
            )
            .await?;
        let mcs_dyn = thread
            .try_invoke(
                "java/lang/invoke/CallSite",
                "dynamicInvoker()Ljava/lang/invoke/MethodHandle;",
                std::slice::from_ref(&mcs),
            )
            .await?;
        let mcs_dyn_mt = mcs_dyn.as_object_ref()?.value("type")?;
        let res_dyn = try_resolve_poly_mh_fast(
            &vm,
            &thread,
            gc,
            compiler,
            &obj_cls,
            "invokeExact",
            "(Ljava/lang/String;)I",
            Some(&mcs_dyn_mt),
            &[mcs_dyn.clone(), "abc".to_object(&thread).await?],
            &empty_tbl,
        )
        .await?;
        assert!(res_dyn.is_some());
        // Wrong call-site MethodType -> None.
        assert!(
            try_resolve_poly_mh_fast(
                &vm,
                &thread,
                gc,
                compiler,
                &obj_cls,
                "invokeExact",
                "(Ljava/lang/String;)I",
                Some(&mt_len),
                std::slice::from_ref(&mcs_dyn),
                &empty_tbl,
            )
            .await?
            .is_none()
        );
        // `decode_raw_args_and_ret_tag` edge cases (all primitive tags + array + malformed).
        let _ = decode_raw_args_and_ret_tag(
            gc,
            b"(ZBSCIJFD[ILjava/lang/String;)D",
            false,
            &[1, 2, 3, 4, 5, 6, 7, 8, 0, 0],
        );
        assert!(decode_raw_args_and_ret_tag(gc, b"invalid", false, &[]).is_none());
        Ok(())
    }
}
