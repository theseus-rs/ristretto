use super::exceptions::record_error;
use super::{
    arc_method_from_ptr, arc_owner_from_ptr, ctx_and_vm, decode_field_bits, encode_opt_value,
    guard_ffi, run_async_gc_safe, with_fast_jit_stack,
};
use crate::JavaError::NullPointerException;
use crate::instruction::{invoke_method_handle_for_indy, resolve_call_site_for_class_file};
use crate::{Thread, VM};
use ristretto_classfile::{
    BaseType, ClassAccessFlags, FieldType, JavaStr, MethodAccessFlags, ReferenceKind,
};
use ristretto_classloader::{GcObject, Value};
use ristretto_intrinsics::java::lang::invoke::methodhandlenatives::MemberNameFlags;
use ristretto_jit::fast::{FastFunction, FastIcTable, FastJitContext, FastValueKind, IndyIc};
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
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            // SAFETY: `class_ptr` is an `Arc<CompiledClassOwner>` pointer retained by `FastIcTable`.
            let owner = unsafe { arc_owner_from_ptr(class_ptr) };
            let caller_class = owner.class.clone();
            let caller_cf = owner.class_file.clone();
            // SAFETY: `method_ptr` is an `Arc<Method>` pointer retained by `FastIcTable`.
            let caller_method = unsafe { arc_method_from_ptr(method_ptr as usize) };
            // SAFETY: `ic_ptr` points to a pinned `IndyIc` owned by the compiled function's IC table.
            let ic = unsafe { &*ic_ptr };
            // SAFETY: `ic_table_ptr` points to the compiled function's pinned `FastIcTable`.
            let ic_table = unsafe { &*ic_table_ptr };
            let call_epoch = ic_table.call_epoch();
            let raw_args = if nargs > 0 {
                // SAFETY: `nargs > 0` and JIT passes a valid stack buffer of `nargs` initialized `u64` words.
                unsafe { std::slice::from_raw_parts(args_ptr, nargs as usize) }.to_vec()
            } else {
                Vec::new()
            };

            let thread = vm_ctx.thread.clone();
            let vm = vm_ctx.vm.clone();
            let gc = vm_ctx.gc.clone();
            let raw_args_for_async = raw_args.clone();
            let site_bci = usize::try_from(bci).unwrap_or(0);

            let caller_unloadable = caller_class.is_unloadable();
            let outcome = run_async_gc_safe(jit_ctx, vm_ctx, async move {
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

                    if let Some((callee_fn, has_receiver_null_check)) = try_resolve_direct_fast(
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
                            callee_fn,
                            has_receiver_null_check,
                        });
                    }
                }

                let mut parameters = Vec::with_capacity(param_types.len());
                for (ft, raw) in param_types.iter().zip(raw_args_for_async.iter().copied()) {
                    parameters.push(decode_field_bits(&gc, ft, raw as i64));
                }

                let result =
                    invoke_method_handle_for_indy(&thread, &target_method_handle, parameters)
                        .await?;
                Ok(IndySlowOutcome::Executed { result, ret_type })
            });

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
                        populate_indy_constant(ic, ic_table, call_epoch, encoded, object_owner);
                    }
                    encoded as i64
                }
                Ok(IndySlowOutcome::FastDirect {
                    callee_fn,
                    has_receiver_null_check,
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
    FastDirect {
        callee_fn: Arc<FastFunction>,
        has_receiver_null_check: bool,
    },
    Executed {
        result: Value,
        ret_type: Option<FieldType>,
    },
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

fn field_type_to_fast_kind(ft: &FieldType) -> FastValueKind {
    match ft {
        FieldType::Base(
            BaseType::Boolean | BaseType::Byte | BaseType::Char | BaseType::Short | BaseType::Int,
        ) => FastValueKind::Int,
        FieldType::Base(BaseType::Long) => FastValueKind::Long,
        FieldType::Base(BaseType::Float) => FastValueKind::Float,
        FieldType::Base(BaseType::Double) => FastValueKind::Double,
        FieldType::Object(_) | FieldType::Array(_) => FastValueKind::Object,
    }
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
) -> crate::Result<Option<(Arc<FastFunction>, bool)>> {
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

    let member_descriptor = if let Some(type_val) = member_type_val
        && !type_val.is_null()
        && type_val
            .as_object_ref()
            .is_ok_and(|o| o.class().name() == "java/lang/invoke/MethodType")
    {
        match thread
            .try_invoke(
                "java/lang/invoke/MethodType",
                "toMethodDescriptorString()Ljava/lang/String;",
                &[type_val],
            )
            .await
        {
            Ok(v) => match v.as_string() {
                Ok(s) => s,
                Err(_) => return Ok(None),
            },
            Err(_) => return Ok(None),
        }
    } else if let Some(desc_val) = member_desc_val
        && let Ok(s) = desc_val.as_string()
    {
        s
    } else {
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

    if vm
        .method_registry()
        .method(
            resolved.declaring_class.name(),
            resolved.method.name(),
            resolved.method.descriptor(),
        )
        .is_some()
    {
        return Ok(None);
    }

    let Some(compiler) = vm.compiler() else {
        return Ok(None);
    };
    let Some(callee_fn) = compiler
        .compile_fast_eager(vm, thread, &resolved.declaring_class, &resolved.method)
        .await
    else {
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

    Ok(Some((callee_fn, has_receiver_null_check)))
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
