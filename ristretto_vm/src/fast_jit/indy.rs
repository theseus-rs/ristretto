use super::alloc::alloc_flat_slow_raw;
use super::exceptions::record_error;
use super::{
    arc_method_from_ptr, arc_owner_from_ptr, ctx_and_vm, decode_field_bits, encode_opt_value,
    field_type_to_fast_kind, guard_ffi, run_async_gc_safe_coop_then, with_fast_jit_stack,
};
use crate::JavaError::NullPointerException;
use crate::instruction::{
    check_new_target, invoke_method_handle_for_indy, resolve_call_site_for_class_file,
};
use crate::{Thread, VM};
use ristretto_classfile::{
    BaseType, ClassAccessFlags, FieldType, JavaStr, MethodAccessFlags, ReferenceKind,
};
use ristretto_classloader::{Class, GcObject, Method, Value};
use ristretto_intrinsics::java::lang::invoke::methodhandlenatives::MemberNameFlags;
use ristretto_jit::fast::{FastFunction, FastIcTable, FastJitContext, FastValueKind, IndyIc};
use ristretto_types::Assignable;
use std::sync::Arc;
use std::sync::atomic::Ordering;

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

                    let call_site = resolve_call_site_for_class_file(
                        &thread,
                        &caller_class,
                        &caller_method,
                        &caller_cf,
                        site_bci,
                        cp_index,
                    )
                    .await?;

                    let is_frozen_constant_call_site = is_frozen_constant_call_site(&call_site);

                    let target_method_handle = thread
                        .try_invoke(
                            "java/lang/invoke/CallSite",
                            "getTarget()Ljava/lang/invoke/MethodHandle;",
                            std::slice::from_ref(&call_site),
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

                    if is_frozen_constant_call_site {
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

                        if let Some((target_class, ctor_method, type_id, alloc_size, ctor_fn)) =
                            try_resolve_constructor_fast(
                                &vm,
                                &thread,
                                &gc,
                                &target_method_handle,
                                &param_types,
                                ret_type.as_ref(),
                            )
                            .await?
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

                        if let Some((
                            target_class,
                            target_method,
                            callee_fn,
                            has_receiver_null_check,
                        )) = try_resolve_direct_fast(
                            &vm,
                            &thread,
                            &target_method_handle,
                            &indy_desc_str,
                            &param_types,
                            ret_type.as_ref(),
                            caller_unloadable,
                        )
                        .await?
                        {
                            return Ok(IndySlowOutcome::FastDirect {
                                target_class,
                                target_method,
                                callee_fn,
                                has_receiver_null_check,
                                parameters,
                            });
                        }
                    }

                    let result =
                        invoke_method_handle_for_indy(&thread, &target_method_handle, parameters)
                            .await?;
                    Ok(IndySlowOutcome::Executed { result, ret_type })
                },
                move |out| async move {
                    match out {
                        IndySlowOutcome::Constant { value, .. } => Ok(Some(value)),
                        IndySlowOutcome::Executed { result, .. } => Ok(Some(result)),
                        IndySlowOutcome::FastDirect {
                            target_class,
                            target_method,
                            has_receiver_null_check,
                            parameters,
                            ..
                        } => {
                            if has_receiver_null_check
                                && matches!(parameters.first(), None | Some(Value::Object(None)))
                            {
                                return Err(NullPointerException(None).into());
                            }
                            thread_fin
                                .execute_from_fast_jit(
                                    &target_class,
                                    &target_method,
                                    &parameters,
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
                                    &ctor_params,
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

            match outcome {
                Ok(IndySlowOutcome::Constant { value, ret_type }) => {
                    let encoded = encode_opt_value(Some(value.clone()), ret_type.as_ref());
                    let object_owner = match value {
                        Value::Object(Some(obj)) => Some(obj),
                        _ => None,
                    };
                    let skip_strong_owner = object_owner.as_ref().is_some_and(|obj| {
                        caller_unloadable || obj.object_class().is_ok_and(|c| c.is_unloadable())
                    });
                    if skip_strong_owner {
                        if let Some(obj) = &object_owner {
                            vm_ctx.gc.shade_flat_header(obj.header_ptr());
                        }
                        populate_indy_slow_only(ic, ic_table, call_epoch);
                    } else {
                        if let Some(obj) = &object_owner
                            && let Ok(target_class) = obj.object_class()
                            && !target_class.is_unloadable()
                            && let Ok(type_id) = target_class.gc_type_id(vm_ctx.gc)
                            && type_id != 0
                            && let Some(compiler) = vm_ctx.vm.compiler()
                        {
                            compiler.record_indy_constant_object(
                                method_ptr as usize,
                                site_bci,
                                target_class,
                                type_id,
                                obj.clone(),
                                encoded,
                            );
                        }
                        populate_indy_constant(ic, ic_table, call_epoch, encoded, object_owner);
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
                    if !caller_unloadable
                        && !target_class.is_unloadable()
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
                    callee_fn,
                    has_receiver_null_check,
                    ..
                }) => {
                    populate_indy_direct(
                        ic,
                        ic_table,
                        call_epoch,
                        &callee_fn,
                        has_receiver_null_check,
                    );
                    if has_receiver_null_check && raw_args.first().copied().unwrap_or(0) == 0 {
                        record_error(jit_ctx, vm_ctx, bci, NullPointerException(None).into());
                        return 0;
                    }
                    let ret = with_fast_jit_stack(|| {
                        // SAFETY: `jit_ctx` is live and synced in, and caller's ShadowFrame roots args.
                        unsafe { callee_fn.call_raw(jit_ctx, &raw_args) }
                    });
                    ret as i64
                }
                Ok(IndySlowOutcome::Executed { result, ret_type }) => {
                    populate_indy_slow_only(ic, ic_table, call_epoch);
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
        callee_fn: Arc<FastFunction>,
        has_receiver_null_check: bool,
        parameters: Vec<Value>,
    },
    Executed {
        result: Value,
        ret_type: Option<FieldType>,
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
    let new_obj_root = {
        // SAFETY: `vm_ctx` outlives `jit_ctx` and we take only a shared reference to clone `gc`.
        let vm_ctx = unsafe { &*(*ctx).vm_ctx.cast::<super::FastVmContext<'_>>() };
        GcObject::from_live_header_rooted(vm_ctx.gc, href.0)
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

    let _ = with_fast_jit_stack(|| {
        // SAFETY: `ctor_fn_addr` is owned by `ic_table` (or the caller's `Arc<FastFunction>`),
        // `ctx` is live and synced in, `new_obj_root` roots `this`, and the caller's
        // `ShadowFrame` roots all reference entries in `raw_args`.
        unsafe { FastFunction::call_raw_addr(ctor_fn_addr, ctx, ctor_args) }
    });
    // SAFETY: `call_raw_addr` has returned.
    let result = if unsafe { (*ctx).pending_exception } != 0 {
        0
    } else {
        new_obj_bits as i64
    };
    drop(new_obj_root);
    result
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

fn try_extract_constant_value(
    target_mh: &Value,
    param_types: &[FieldType],
    ret_type: Option<&FieldType>,
) -> Option<Value> {
    if !param_types.is_empty() {
        return None;
    }
    let rt = ret_type?;
    let mh_obj = target_mh.as_object_ref().ok()?;
    let mh_class = mh_obj.class().name();
    if !mh_class.starts_with("java/lang/invoke/BoundMethodHandle") {
        return None;
    }
    let form = mh_obj.value("form").ok().filter(|v| !v.is_null())?;
    let vmentry = form
        .as_object_ref()
        .ok()?
        .value("vmentry")
        .ok()
        .filter(|v| !v.is_null())?;
    let vmentry_name = vmentry
        .as_object_ref()
        .ok()?
        .value("name")
        .ok()?
        .as_string()
        .ok()?;

    let (field_name, expected_kind) = match (vmentry_name.as_str(), rt) {
        ("constant_L" | "identity_L", FieldType::Object(_) | FieldType::Array(_)) => {
            ("argL0", FastValueKind::Object)
        }
        (
            "constant_I" | "identity_I",
            FieldType::Base(
                BaseType::Boolean
                | BaseType::Byte
                | BaseType::Char
                | BaseType::Short
                | BaseType::Int,
            ),
        ) => ("argI0", FastValueKind::Int),
        ("constant_J" | "identity_J", FieldType::Base(BaseType::Long)) => {
            ("argJ0", FastValueKind::Long)
        }
        ("constant_F" | "identity_F", FieldType::Base(BaseType::Float)) => {
            ("argF0", FastValueKind::Float)
        }
        ("constant_D" | "identity_D", FieldType::Base(BaseType::Double)) => {
            ("argD0", FastValueKind::Double)
        }
        _ => return None,
    };

    // For `identity_*` bound carriers, confirm the species carries exactly one bound field and
    // no extra adapters.
    let val = mh_obj.value(field_name).ok()?;
    match (expected_kind, &val) {
        (FastValueKind::Int, Value::Int(v)) => {
            let narrowed = match rt {
                FieldType::Base(BaseType::Boolean) => v & 1,
                FieldType::Base(BaseType::Byte) => i32::from(*v as i8),
                FieldType::Base(BaseType::Char) => i32::from(*v as u16),
                FieldType::Base(BaseType::Short) => i32::from(*v as i16),
                _ => *v,
            };
            Some(Value::Int(narrowed))
        }
        (FastValueKind::Object, Value::Object(_))
        | (FastValueKind::Long, Value::Long(_))
        | (FastValueKind::Float, Value::Float(_))
        | (FastValueKind::Double, Value::Double(_)) => Some(val),
        _ => None,
    }
}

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
    if is_holder_class(target_class.name()) || check_new_target(&target_class).is_err() {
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
                let Ok(mp_cls) = thread.class(&mp_name).await else {
                    return Ok(None);
                };
                let Ok(ip_cls) = thread.class(&ip_name).await else {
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
}
