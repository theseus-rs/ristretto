use super::exceptions::record_error;
use super::{
    arc_owner_from_ptr, ctx_and_vm, decode_field_bits, encode_opt_value, flat_kind_to_fast,
    guard_ffi, run_async_gc_safe_coop,
};
use crate::Error::InternalError;
use crate::JavaError::{
    ArrayIndexOutOfBoundsException, ArrayStoreException, ClassCastException, NullPointerException,
};
use crate::instruction::{
    is_instance_of, resolve_reference_constant_in_class_file, resolve_symbolic_class,
    store_reference_array,
};
use ristretto_classfile::{ClassAccessFlags, ClassFile, FieldType};
use ristretto_classloader::{BorrowedObject, Class, FlatReference, GcObject, Value};
use ristretto_gc::{GarbageCollector, HeapRef, ObjectHeader};
use ristretto_jit::fast::{
    AastoreIc, FastIcTable, FastJitContext, FieldIc, LdcIc, StaticIc, TypeCheckIc,
};
use ristretto_types::is_assignable_from_sync;
use std::sync::Arc;
use std::sync::atomic::Ordering;

fn pre_root_field_value_if_ref(
    gc: &Arc<GarbageCollector>,
    caller_cf: &ClassFile<'_>,
    cp_idx: i32,
    val_bits: i64,
) -> Option<GcObject> {
    let idx = u16::try_from(cp_idx).ok()?;
    let (_, nat_idx) = caller_cf.constant_pool.try_get_field_ref(idx).ok()?;
    let (_, desc_idx) = caller_cf
        .constant_pool
        .try_get_name_and_type(*nat_idx)
        .ok()?;
    let desc = caller_cf.constant_pool.try_get_utf8(*desc_idx).ok()?;
    if matches!(desc.as_bytes().first(), Some(b'L' | b'[')) {
        GcObject::from_heap_ref_rooted(gc, HeapRef(val_bits as usize as *mut ObjectHeader))
    } else {
        None
    }
}

pub(super) extern "C" fn jit_fast_getfield_slow(
    ctx: *mut FastJitContext,
    bci: i32,
    class_ptr: *const u8,
    cp_idx: i32,
    obj: i64,
    ic_ptr: *const FieldIc,
    ic_table_ptr: *const FastIcTable,
) -> i64 {
    guard_ffi(
        ctx,
        "jit_fast_getfield_slow",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            // SAFETY: `class_ptr` is an `Arc<CompiledClassOwner>` pointer retained by the compiled function's IC table.
            let owner = unsafe { arc_owner_from_ptr(class_ptr) };
            let caller_class = owner.class.clone();
            let caller_cf = owner.class_file.clone();
            let mh_thunk = owner.mh_thunk.clone();
            // SAFETY: `ic_ptr` points to a pinned `FieldIc` owned by the compiled function's IC table.
            let ic = unsafe { &*ic_ptr };
            // SAFETY: `ic_table_ptr` points to the compiled function's pinned `FastIcTable`.
            let ic_table = unsafe { &*ic_table_ptr };
            let thread = vm_ctx.thread.clone();
            let gc = vm_ctx.gc.clone();
            let obj_rooted =
                GcObject::from_heap_ref_rooted(&gc, HeapRef(obj as usize as *mut ObjectHeader));

            let Some(res) = run_async_gc_safe_coop(
                jit_ctx,
                vm_ctx,
                async move {
                    let cp_index = u16::try_from(cp_idx)?;
                    let resolved = if let Some(thunk) = &mh_thunk
                        && let Some((declaring_class, field)) = thunk.fields_by_cp.get(&cp_index)
                    {
                        crate::field_ref_cache::ResolvedFieldRef::from_pre_resolved(
                            declaring_class.clone(),
                            field.clone(),
                        )?
                    } else {
                        let vm = thread.vm()?;
                        let field_refs = vm
                            .field_ref_cache()
                            .for_class_file(&caller_class, Some(&caller_cf));
                        let Some(entry) = field_refs.get(cp_index) else {
                            return Err(ristretto_classfile::Error::InvalidConstantPoolIndex(
                                cp_index,
                            )
                            .into());
                        };
                        crate::field_ref_cache::resolve_field_reference_in_class_file(
                            &thread,
                            &caller_class,
                            &caller_cf,
                            entry,
                            cp_index,
                        )
                        .await?
                    };
                    resolved.check_kind(false)?;
                    let Some(owner) = obj_rooted else {
                        return Err(NullPointerException(None).into());
                    };
                    let guard = owner.as_reference()?;
                    let FlatReference::Object(view) = &guard else {
                        return Err(InternalError("getfield: expected object".to_owned()));
                    };
                    let val = resolved.get(view)?;
                    Ok::<_, crate::Error>((resolved, val))
                },
                |(_, val)| Some(val),
            ) else {
                return 0;
            };

            let (resolved, val) = match res {
                Ok(pair) => pair,
                Err(err) => {
                    record_error(jit_ctx, vm_ctx, bci, err);
                    return 0;
                }
            };

            if ic.state.load(Ordering::Acquire) == FieldIc::UNRESOLVED
                && let Some((byte_offset, kind, is_volatile, is_referent)) =
                    resolved.raw_instance_layout()
            {
                if !resolved.has_protected_receiver() && !is_referent {
                    ic_table.retain_owner(resolved.declaring_class.clone());
                    ic.byte_offset.store(byte_offset, Ordering::Relaxed);
                    ic.field_kind
                        .store(flat_kind_to_fast(kind) as u32, Ordering::Relaxed);
                    let st = if is_volatile {
                        FieldIc::READY_VOLATILE
                    } else {
                        FieldIc::READY
                    };
                    ic.state.store(st, Ordering::Release);
                } else {
                    ic.state.store(FieldIc::ALWAYS_SLOW, Ordering::Release);
                }
            }

            encode_opt_value(Some(val), Some(resolved.field_type())) as i64
        }),
    )
}

#[expect(
    clippy::too_many_lines,
    reason = "resolves putfield IC slow path including synthetic MH thunks, access checks, and GC write barriers"
)]
pub(super) extern "C" fn jit_fast_putfield_slow(
    ctx: *mut FastJitContext,
    bci: i32,
    class_ptr: *const u8,
    cp_idx: i32,
    obj: i64,
    val_bits: i64,
    ic_ptr: *const FieldIc,
    ic_table_ptr: *const FastIcTable,
) {
    guard_ffi(
        ctx,
        "jit_fast_putfield_slow",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            // SAFETY: `class_ptr` is an `Arc<CompiledClassOwner>` pointer retained by the compiled function's IC table.
            let owner = unsafe { arc_owner_from_ptr(class_ptr) };
            let caller_class = owner.class.clone();
            let caller_cf = owner.class_file.clone();
            let mh_thunk = owner.mh_thunk.clone();
            // SAFETY: `ic_ptr` points to a pinned `FieldIc` owned by the compiled function's IC table.
            let ic = unsafe { &*ic_ptr };
            // SAFETY: `ic_table_ptr` points to the compiled function's pinned `FastIcTable`.
            let ic_table = unsafe { &*ic_table_ptr };
            let thread = vm_ctx.thread.clone();
            let gc = vm_ctx.gc.clone();
            let method_hint = if (bci & (1 << 30)) != 0 {
                Some("<init>")
            } else if (bci & (1 << 29)) != 0 {
                Some("<clinit>")
            } else {
                Some("")
            };
            let obj_rooted =
                GcObject::from_heap_ref_rooted(&gc, HeapRef(obj as usize as *mut ObjectHeader));
            let val_rooted = pre_root_field_value_if_ref(&gc, &caller_cf, cp_idx, val_bits);

            let Some(res) = run_async_gc_safe_coop(
                jit_ctx,
                vm_ctx,
                async move {
                    let cp_index = u16::try_from(cp_idx)?;
                    let resolved = if let Some(thunk) = &mh_thunk
                        && let Some((declaring_class, field)) = thunk.fields_by_cp.get(&cp_index)
                    {
                        crate::field_ref_cache::ResolvedFieldRef::from_pre_resolved(
                            declaring_class.clone(),
                            field.clone(),
                        )?
                    } else {
                        let vm = thread.vm()?;
                        let field_refs = vm
                            .field_ref_cache()
                            .for_class_file(&caller_class, Some(&caller_cf));
                        let Some(entry) = field_refs.get(cp_index) else {
                            return Err(ristretto_classfile::Error::InvalidConstantPoolIndex(
                                cp_index,
                            )
                            .into());
                        };
                        let resolved =
                            crate::field_ref_cache::resolve_field_reference_in_class_file(
                                &thread,
                                &caller_class,
                                &caller_cf,
                                entry,
                                cp_index,
                            )
                            .await?;
                        resolved.check_write_from(&caller_class, method_hint)?;
                        resolved
                    };
                    resolved.check_kind(false)?;
                    let Some(owner) = obj_rooted else {
                        return Err(NullPointerException(None).into());
                    };
                    let value = match resolved.field_type() {
                        FieldType::Object(_) | FieldType::Array(_) => Value::Object(val_rooted),
                        ft @ FieldType::Base(_) => decode_field_bits(&gc, ft, val_bits),
                    };
                    let mut guard = owner.as_reference_mut()?;
                    resolved.put(&mut guard, value)?;
                    Ok::<_, crate::Error>(resolved)
                },
                |_| None,
            ) else {
                return;
            };

            let resolved = match res {
                Ok(r) => r,
                Err(err) => {
                    record_error(jit_ctx, vm_ctx, bci, err);
                    return;
                }
            };

            if ic.state.load(Ordering::Acquire) == FieldIc::UNRESOLVED
                && let Some((byte_offset, kind, is_volatile, is_referent)) =
                    resolved.raw_instance_layout()
            {
                if !resolved.has_protected_receiver() && !is_referent {
                    ic_table.retain_owner(resolved.declaring_class.clone());
                    ic.byte_offset.store(byte_offset, Ordering::Relaxed);
                    ic.field_kind
                        .store(flat_kind_to_fast(kind) as u32, Ordering::Relaxed);
                    let st = if is_volatile {
                        FieldIc::READY_VOLATILE
                    } else {
                        FieldIc::READY
                    };
                    ic.state.store(st, Ordering::Release);
                } else {
                    ic.state.store(FieldIc::ALWAYS_SLOW, Ordering::Release);
                }
            }
        }),
    );
}

pub(super) extern "C" fn jit_fast_getstatic_slow(
    ctx: *mut FastJitContext,
    bci: i32,
    class_ptr: *const u8,
    cp_idx: i32,
    ic_ptr: *const StaticIc,
    ic_table_ptr: *const FastIcTable,
) -> i64 {
    guard_ffi(
        ctx,
        "jit_fast_getstatic_slow",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            // SAFETY: `class_ptr` is an `Arc<CompiledClassOwner>` pointer retained by the compiled function's IC table.
            let owner = unsafe { arc_owner_from_ptr(class_ptr) };
            let caller_class = owner.class.clone();
            let caller_cf = owner.class_file.clone();
            let mh_thunk = owner.mh_thunk.clone();
            // SAFETY: `ic_ptr` points to a pinned `StaticIc` owned by the compiled function's IC table.
            let ic = unsafe { &*ic_ptr };
            // SAFETY: `ic_table_ptr` points to the compiled function's pinned `FastIcTable`.
            let ic_table = unsafe { &*ic_table_ptr };
            let thread = vm_ctx.thread.clone();

            let Some(res) = run_async_gc_safe_coop(
                jit_ctx,
                vm_ctx,
                async move {
                    let cp_index = u16::try_from(cp_idx)?;
                    let resolved = if let Some(thunk) = &mh_thunk
                        && let Some((declaring_class, field)) = thunk.fields_by_cp.get(&cp_index)
                    {
                        crate::field_ref_cache::ResolvedFieldRef::from_pre_resolved(
                            declaring_class.clone(),
                            field.clone(),
                        )?
                    } else {
                        let vm = thread.vm()?;
                        let field_refs = vm
                            .field_ref_cache()
                            .for_class_file(&caller_class, Some(&caller_cf));
                        let Some(entry) = field_refs.get(cp_index) else {
                            return Err(ristretto_classfile::Error::InvalidConstantPoolIndex(
                                cp_index,
                            )
                            .into());
                        };
                        crate::field_ref_cache::resolve_field_reference_in_class_file(
                            &thread,
                            &caller_class,
                            &caller_cf,
                            entry,
                            cp_index,
                        )
                        .await?
                    };
                    resolved.check_kind(true)?;
                    if !resolved.declaring_class.is_initialized()? {
                        thread.initialize_class(&resolved.declaring_class).await?;
                    }
                    let val = resolved.get_static()?;
                    Ok::<_, crate::Error>((resolved, val))
                },
                |(_, val)| Some(val),
            ) else {
                return 0;
            };

            let (resolved, val) = match res {
                Ok(pair) => pair,
                Err(err) => {
                    record_error(jit_ctx, vm_ctx, bci, err);
                    return 0;
                }
            };

            if ic.state.load(Ordering::Acquire) == StaticIc::UNRESOLVED
                && matches!(resolved.declaring_class.is_initialized(), Ok(true))
                && let Some(storage) = resolved.static_storage_arc()
            {
                let cell_ptr = storage.raw_cell_ptr() as usize;
                ic_table.retain_owner(storage);
                ic_table.retain_owner(resolved.declaring_class.clone());
                ic.volatile
                    .store(u32::from(resolved.is_volatile()), Ordering::Relaxed);
                ic.cell_ptr.store(cell_ptr, Ordering::Relaxed);
                ic.state.store(StaticIc::READY, Ordering::Release);
            }

            encode_opt_value(Some(val), Some(resolved.field_type())) as i64
        }),
    )
}

pub(super) extern "C" fn jit_fast_putstatic_slow(
    ctx: *mut FastJitContext,
    bci: i32,
    class_ptr: *const u8,
    cp_idx: i32,
    val_bits: i64,
    ic_ptr: *const StaticIc,
    ic_table_ptr: *const FastIcTable,
) {
    guard_ffi(
        ctx,
        "jit_fast_putstatic_slow",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            // SAFETY: `class_ptr` is an `Arc<CompiledClassOwner>` pointer retained by the compiled function's IC table.
            let owner = unsafe { arc_owner_from_ptr(class_ptr) };
            let caller_class = owner.class.clone();
            let caller_cf = owner.class_file.clone();
            let mh_thunk = owner.mh_thunk.clone();
            // SAFETY: `ic_ptr` points to a pinned `StaticIc` owned by the compiled function's IC table.
            let ic = unsafe { &*ic_ptr };
            // SAFETY: `ic_table_ptr` points to the compiled function's pinned `FastIcTable`.
            let ic_table = unsafe { &*ic_table_ptr };
            let thread = vm_ctx.thread.clone();
            let gc = vm_ctx.gc.clone();
            let method_hint = if (bci & (1 << 30)) != 0 {
                Some("<init>")
            } else if (bci & (1 << 29)) != 0 {
                Some("<clinit>")
            } else {
                Some("")
            };

            let val_rooted = pre_root_field_value_if_ref(&gc, &caller_cf, cp_idx, val_bits);

            let Some(res) = run_async_gc_safe_coop(
                jit_ctx,
                vm_ctx,
                async move {
                    let cp_index = u16::try_from(cp_idx)?;
                    let resolved = if let Some(thunk) = &mh_thunk
                        && let Some((declaring_class, field)) = thunk.fields_by_cp.get(&cp_index)
                    {
                        crate::field_ref_cache::ResolvedFieldRef::from_pre_resolved(
                            declaring_class.clone(),
                            field.clone(),
                        )?
                    } else {
                        let vm = thread.vm()?;
                        let field_refs = vm
                            .field_ref_cache()
                            .for_class_file(&caller_class, Some(&caller_cf));
                        let Some(entry) = field_refs.get(cp_index) else {
                            return Err(ristretto_classfile::Error::InvalidConstantPoolIndex(
                                cp_index,
                            )
                            .into());
                        };
                        let resolved =
                            crate::field_ref_cache::resolve_field_reference_in_class_file(
                                &thread,
                                &caller_class,
                                &caller_cf,
                                entry,
                                cp_index,
                            )
                            .await?;
                        resolved.check_write_from(&caller_class, method_hint)?;
                        resolved
                    };
                    resolved.check_kind(true)?;
                    if !resolved.declaring_class.is_initialized()? {
                        thread.initialize_class(&resolved.declaring_class).await?;
                    }
                    let value = match resolved.field_type() {
                        FieldType::Object(_) | FieldType::Array(_) => Value::Object(val_rooted),
                        ft @ FieldType::Base(_) => decode_field_bits(&gc, ft, val_bits),
                    };
                    resolved.put_static(value)?;
                    Ok::<_, crate::Error>(resolved)
                },
                |_| None,
            ) else {
                return;
            };

            let resolved = match res {
                Ok(r) => r,
                Err(err) => {
                    record_error(jit_ctx, vm_ctx, bci, err);
                    return;
                }
            };

            if ic.state.load(Ordering::Acquire) == StaticIc::UNRESOLVED
                && matches!(resolved.declaring_class.is_initialized(), Ok(true))
                && let Some(storage) = resolved.static_storage_arc()
            {
                let cell_ptr = storage.raw_cell_ptr() as usize;
                ic_table.retain_owner(storage);
                ic_table.retain_owner(resolved.declaring_class.clone());
                ic.volatile
                    .store(u32::from(resolved.is_volatile()), Ordering::Relaxed);
                ic.cell_ptr.store(cell_ptr, Ordering::Relaxed);
                ic.state.store(StaticIc::READY, Ordering::Release);
            }
        }),
    );
}

#[expect(
    clippy::too_many_lines,
    reason = "synchronous zero-rooting aastore fast path plus async fallback kept together"
)]
pub(super) extern "C" fn jit_fast_aastore_slow(
    ctx: *mut FastJitContext,
    bci: i32,
    arr: i64,
    index: i32,
    val: i64,
    ic_ptr: *const AastoreIc,
) {
    guard_ffi(
        ctx,
        "jit_fast_aastore_slow",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            let gc = vm_ctx.gc;
            let arr_ptr = arr as usize as *mut ObjectHeader;
            if arr_ptr.is_null() {
                record_error(jit_ctx, vm_ctx, bci, NullPointerException(None).into());
                return;
            }
            let val_ptr = val as usize as *mut ObjectHeader;
            // SAFETY: caller's active `FastShadowFrame` keeps `arr` and `val` rooted for this FFI call.
            if let Some(arr_b) = unsafe { BorrowedObject::from_heap_ref(gc, HeapRef(arr_ptr)) }
                && arr_b.is_reference_array()
            {
                let length = arr_b.array_length();
                let Some(slot) = usize::try_from(index).ok().filter(|&i| i < length) else {
                    record_error(
                        jit_ctx,
                        vm_ctx,
                        bci,
                        ArrayIndexOutOfBoundsException { index, length }.into(),
                    );
                    return;
                };
                if val_ptr.is_null() {
                    let _ = arr_b.write_ref_array_elem_ordered(slot, None, Ordering::Relaxed);
                    return;
                }
                // SAFETY: `val_ptr` is non-null and rooted by the caller's `FastShadowFrame`.
                if let Some(val_b) = unsafe { BorrowedObject::from_heap_ref(gc, HeapRef(val_ptr)) }
                    && let Some(arr_cls) = arr_b.object_class_ref()
                {
                    let sync_ok = if arr_cls.name() == "[Ljava/lang/Object;" {
                        Some(true)
                    } else if arr_cls.array_dimensions() == 1
                        && let Some(elem_cls) = arr_cls.array_base_class()
                        && elem_cls.is_linked()
                        && let Some(val_cls) = val_b.object_class_ref()
                    {
                        is_assignable_from_sync(elem_cls, val_cls).ok().flatten()
                    } else {
                        None
                    };
                    match sync_ok {
                        Some(true) => {
                            let arr_tid = arr_b.type_id();
                            let val_tid = val_b.type_id();
                            let _ = arr_b.write_ref_array_elem_ordered(
                                slot,
                                Some(val_b),
                                Ordering::Relaxed,
                            );
                            if val_tid != 0 && !ic_ptr.is_null() {
                                // SAFETY: `ic_ptr` points to a pinned `AastoreIc` in `FastIcTable`.
                                unsafe {
                                    (*ic_ptr).record_valid_pair(arr_tid, val_tid);
                                }
                            }
                            return;
                        }
                        Some(false) => {
                            let val_name = val_b
                                .object_class_ref()
                                .map_or_else(String::new, |c| c.name().replace('/', "."));
                            record_error(
                                jit_ctx,
                                vm_ctx,
                                bci,
                                ArrayStoreException(val_name).into(),
                            );
                            return;
                        }
                        None => {}
                    }
                }
            }

            let gc = vm_ctx.gc.clone();
            let Some(arr_obj) = GcObject::from_heap_ref_rooted(&gc, HeapRef(arr_ptr)) else {
                record_error(jit_ctx, vm_ctx, bci, NullPointerException(None).into());
                return;
            };
            let arr_tid = arr_obj.type_id();
            let val_obj = GcObject::from_heap_ref_rooted(&gc, HeapRef(val_ptr));
            let val_tid = val_obj.as_ref().map_or(0, GcObject::type_id);
            let thread = vm_ctx.thread.clone();
            let Some(res) = run_async_gc_safe_coop(
                jit_ctx,
                vm_ctx,
                async move { store_reference_array(&thread, &arr_obj, index, val_obj).await },
                |()| None,
            ) else {
                return;
            };
            match res {
                Ok(()) => {
                    if val_tid != 0 && !ic_ptr.is_null() {
                        // SAFETY: `ic_ptr` points to a pinned `AastoreIc` in the caller's `FastIcTable`.
                        unsafe {
                            (*ic_ptr).record_valid_pair(arr_tid, val_tid);
                        }
                    }
                }
                Err(err) => {
                    record_error(jit_ctx, vm_ctx, bci, err);
                }
            }
        }),
    );
}

#[expect(
    clippy::too_many_lines,
    reason = "handles synchronous assignability, async target resolution, TypeCheckIc population, and ClassCastException formatting"
)]
pub(super) extern "C" fn jit_fast_checkcast_slow(
    ctx: *mut FastJitContext,
    bci: i32,
    class_ptr: *const u8,
    cp_idx: i32,
    obj: i64,
    ic_ptr: *const TypeCheckIc,
    ic_table_ptr: *const FastIcTable,
) {
    guard_ffi(
        ctx,
        "jit_fast_checkcast_slow",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            let obj_ptr = obj as usize as *mut ObjectHeader;
            if obj_ptr.is_null() {
                return;
            }
            // Zero-rooting synchronous fast path when `TypeCheckIc` already resolved `target`.
            if !ic_ptr.is_null() {
                // SAFETY: non-null `ic_ptr` points to a pinned `TypeCheckIc` in `ic_table`.
                let ic = unsafe { &*ic_ptr };
                let target_ptr = ic.target_class_ptr.load(Ordering::Acquire);
                if target_ptr != 0 {
                    // SAFETY: `target_ptr` is an `Arc<Class>` retained in `ic_table.owners` before publish.
                    let target = unsafe { &*(target_ptr as *const Class) };
                    // SAFETY: caller's `FastShadowFrame` keeps `obj_ptr` rooted for this FFI call.
                    let obj_b =
                        unsafe { BorrowedObject::from_heap_ref(vm_ctx.gc, HeapRef(obj_ptr)) };
                    if let Some(obj_b) = obj_b
                        && let Some(obj_cls) = obj_b.object_class_ref()
                        && let Ok(Some(ok)) = is_assignable_from_sync(target, obj_cls)
                    {
                        if ok {
                            let obj_tid = obj_b.type_id();
                            if obj_tid != 0 && obj_tid != ic.target_type_id.load(Ordering::Relaxed)
                            {
                                ic.record_positive_tid(obj_tid);
                            }
                            return;
                        }
                        let source_class_name = obj_cls.name().replace('/', ".");
                        let target_class_name = target.name().replace('/', ".");
                        record_error(
                            jit_ctx,
                            vm_ctx,
                            bci,
                            ClassCastException {
                                source_class_name,
                                target_class_name,
                            }
                            .into(),
                        );
                        return;
                    }
                }
            }
            let gc = vm_ctx.gc.clone();
            let Some(obj_rooted) = GcObject::from_heap_ref_rooted(&gc, HeapRef(obj_ptr)) else {
                return;
            };
            // SAFETY: `class_ptr` is an `Arc<CompiledClassOwner>` pointer retained by the compiled function's IC table.
            let owner = unsafe { arc_owner_from_ptr(class_ptr) };
            let caller_class = owner.class.clone();
            let caller_cf = owner.class_file.clone();
            let mh_thunk = owner.mh_thunk.clone();
            // SAFETY: `ic_table_ptr` points to the compiled function's pinned `FastIcTable`.
            let ic_table = unsafe { &*ic_table_ptr };
            let obj_tid = obj_rooted.type_id();
            let obj_for_coop = obj_rooted.clone();
            let thread = vm_ctx.thread.clone();
            let Some(res) = run_async_gc_safe_coop(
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
                    let ok = is_instance_of(&thread, &obj_rooted, &target).await?;
                    if !ok {
                        let source_class_name = obj_rooted.class_name()?.replace('/', ".");
                        let target_class_name = target.name().replace('/', ".");
                        return Err(ClassCastException {
                            source_class_name,
                            target_class_name,
                        }
                        .into());
                    }
                    Ok::<_, crate::Error>(target)
                },
                move |_| Some(Value::Object(Some(obj_for_coop))),
            ) else {
                return;
            };
            match res {
                Ok(target) => {
                    if !ic_ptr.is_null() {
                        // SAFETY: non-null `ic_ptr` points to a pinned `TypeCheckIc` in `ic_table`.
                        let ic = unsafe { &*ic_ptr };
                        populate_type_check_ic(ic, ic_table, &target, &gc);
                        if obj_tid != 0 && obj_tid != ic.target_type_id.load(Ordering::Relaxed) {
                            ic.record_positive_tid(obj_tid);
                        }
                    }
                }
                Err(err) => {
                    record_error(jit_ctx, vm_ctx, bci, err);
                }
            }
        }),
    );
}

pub(super) extern "C" fn jit_fast_instanceof_slow(
    ctx: *mut FastJitContext,
    bci: i32,
    class_ptr: *const u8,
    cp_idx: i32,
    obj: i64,
    ic_ptr: *const TypeCheckIc,
    ic_table_ptr: *const FastIcTable,
) -> i32 {
    guard_ffi(
        ctx,
        "jit_fast_instanceof_slow",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            let obj_ptr = obj as usize as *mut ObjectHeader;
            if obj_ptr.is_null() {
                return 0;
            }
            // Zero-rooting synchronous fast path when `TypeCheckIc` already resolved `target`.
            if !ic_ptr.is_null() {
                // SAFETY: non-null `ic_ptr` points to a pinned `TypeCheckIc` in `ic_table`.
                let ic = unsafe { &*ic_ptr };
                let target_ptr = ic.target_class_ptr.load(Ordering::Acquire);
                if target_ptr != 0 {
                    // SAFETY: `target_ptr` is an `Arc<Class>` retained in `ic_table.owners` before publish.
                    let target = unsafe { &*(target_ptr as *const Class) };
                    // SAFETY: caller's `FastShadowFrame` keeps `obj_ptr` rooted for this FFI call.
                    let obj_b =
                        unsafe { BorrowedObject::from_heap_ref(vm_ctx.gc, HeapRef(obj_ptr)) };
                    if let Some(obj_b) = obj_b
                        && let Some(obj_cls) = obj_b.object_class_ref()
                        && let Ok(Some(ok)) = is_assignable_from_sync(target, obj_cls)
                    {
                        let obj_tid = obj_b.type_id();
                        if obj_tid != 0 && obj_tid != ic.target_type_id.load(Ordering::Relaxed) {
                            if ok {
                                ic.record_positive_tid(obj_tid);
                            } else {
                                ic.record_negative_tid(obj_tid);
                            }
                        }
                        return i32::from(ok);
                    }
                }
            }
            let gc = vm_ctx.gc.clone();
            let Some(obj_rooted) = GcObject::from_heap_ref_rooted(&gc, HeapRef(obj_ptr)) else {
                return 0;
            };
            // SAFETY: `class_ptr` is an `Arc<CompiledClassOwner>` pointer retained by the compiled function's IC table.
            let owner = unsafe { arc_owner_from_ptr(class_ptr) };
            let caller_class = owner.class.clone();
            let caller_cf = owner.class_file.clone();
            let mh_thunk = owner.mh_thunk.clone();
            // SAFETY: `ic_table_ptr` points to the compiled function's pinned `FastIcTable`.
            let ic_table = unsafe { &*ic_table_ptr };
            let obj_tid = obj_rooted.type_id();
            let thread = vm_ctx.thread.clone();
            let Some(res) = run_async_gc_safe_coop(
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
                    let ok = is_instance_of(&thread, &obj_rooted, &target).await?;
                    Ok::<_, crate::Error>((target, ok))
                },
                |(_, ok)| Some(Value::Int(i32::from(ok))),
            ) else {
                return 0;
            };
            match res {
                Ok((target, ok)) => {
                    if !ic_ptr.is_null() {
                        // SAFETY: non-null `ic_ptr` points to a pinned `TypeCheckIc` in `ic_table`.
                        let ic = unsafe { &*ic_ptr };
                        populate_type_check_ic(ic, ic_table, &target, &gc);
                        if obj_tid != 0 && obj_tid != ic.target_type_id.load(Ordering::Relaxed) {
                            if ok {
                                ic.record_positive_tid(obj_tid);
                            } else {
                                ic.record_negative_tid(obj_tid);
                            }
                        }
                    }
                    i32::from(ok)
                }
                Err(err) => {
                    record_error(jit_ctx, vm_ctx, bci, err);
                    0
                }
            }
        }),
    )
}

fn populate_type_check_ic(
    ic: &TypeCheckIc,
    ic_table: &FastIcTable,
    target: &Arc<Class>,
    gc: &GarbageCollector,
) {
    if ic.state.load(Ordering::Acquire) != TypeCheckIc::UNRESOLVED {
        return;
    }
    ic_table.retain_owner(target.clone());
    ic.target_class_ptr
        .store(Arc::as_ptr(target) as usize, Ordering::Release);
    if target.name() == "java/lang/Object" {
        ic.state.store(TypeCheckIc::ANY_OBJECT, Ordering::Release);
    } else if target.is_array()
        && matches!(
            target.name(),
            "[Z" | "[B" | "[C" | "[S" | "[I" | "[J" | "[F" | "[D"
        )
    {
        if let Ok(tid) = target.gc_type_id(gc) {
            ic.target_type_id.store(tid, Ordering::Relaxed);
            ic.state
                .store(TypeCheckIc::EXACT_IFF_PRIM_ARRAY, Ordering::Release);
        }
    } else if !target.is_interface()
        && !target
            .class_file()
            .access_flags
            .contains(ClassAccessFlags::ABSTRACT)
        && let Ok(tid) = target.gc_type_id(gc)
    {
        ic.target_type_id.store(tid, Ordering::Relaxed);
        let state = if !target.is_array()
            && target
                .class_file()
                .access_flags
                .contains(ClassAccessFlags::FINAL)
        {
            TypeCheckIc::EXACT_IFF_FINAL
        } else {
            TypeCheckIc::EXACT_MATCH_ONLY
        };
        ic.state.store(state, Ordering::Release);
    } else {
        // Interface or abstract class: cache verified positive concrete `type_id`s in `pos_tids`.
        ic.state
            .store(TypeCheckIc::SUBTYPE_CACHE, Ordering::Release);
    }
}

pub(super) extern "C" fn jit_fast_ldc_slow(
    ctx: *mut FastJitContext,
    bci: i32,
    class_ptr: *const u8,
    cp_idx: i32,
    ic_ptr: *const LdcIc,
    ic_table_ptr: *const FastIcTable,
) -> i64 {
    guard_ffi(
        ctx,
        "jit_fast_ldc_slow",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            // SAFETY: `class_ptr` is an `Arc<CompiledClassOwner>` pointer retained by the compiled function's IC table.
            let owner = unsafe { arc_owner_from_ptr(class_ptr) };
            if let Some(thunk) = &owner.mh_thunk
                && let Ok(cp_index) = u16::try_from(cp_idx)
                && let Some((chv, _)) = thunk.const_objects.get(&cp_index)
            {
                let addr = chv.raw_header() as usize as u64;
                if addr != 0 && !ic_ptr.is_null() && !ic_table_ptr.is_null() {
                    // SAFETY: `ic_ptr` and `ic_table_ptr` point to the caller's pinned `FastIcTable`.
                    let (ic, ic_table) = unsafe { (&*ic_ptr, &*ic_table_ptr) };
                    if ic.value.load(Ordering::Acquire) == 0 {
                        if owner.class.is_unloadable() {
                            if let Some(compiler) = vm_ctx.vm.compiler() {
                                let owner_cls_ptr = Arc::as_ptr(&owner.class) as usize;
                                compiler.register_unloadable_ic_chv(owner_cls_ptr, chv.clone());
                                ic.value.store(addr, Ordering::Release);
                            }
                        } else if let Some(Value::Object(Some(obj))) = chv.to_value() {
                            ic_table.retain_owner(Arc::new(obj));
                            ic.value.store(addr, Ordering::Release);
                        }
                    }
                }
                return addr as i64;
            }
            let caller_class = owner.class.clone();
            let caller_cf = owner.class_file.clone();
            let thread = vm_ctx.thread.clone();
            let Some(res) = run_async_gc_safe_coop(
                jit_ctx,
                vm_ctx,
                async move {
                    let cp_index = u16::try_from(cp_idx)?;
                    resolve_reference_constant_in_class_file(
                        &thread,
                        &caller_class,
                        &caller_cf,
                        cp_index,
                    )
                    .await
                },
                Some,
            ) else {
                return 0;
            };
            match res {
                Ok(Value::Object(Some(obj))) => {
                    let addr = obj.header_ptr() as usize as u64;
                    if addr != 0 && !ic_ptr.is_null() && !ic_table_ptr.is_null() {
                        // SAFETY: `ic_ptr` and `ic_table_ptr` point to the caller's pinned `FastIcTable`.
                        let (ic, ic_table) = unsafe { (&*ic_ptr, &*ic_table_ptr) };
                        if ic.value.load(Ordering::Acquire) == 0 {
                            if owner.class.is_unloadable() {
                                if let Some(compiler) = vm_ctx.vm.compiler() {
                                    let top_class_ptr = (!jit_ctx.shadow_frame_top.is_null()
                                        && jit_ctx.shadow_frame_top
                                            != vm_ctx.entry_shadow_frame_top)
                                        .then(|| {
                                            // SAFETY: `shadow_frame_top` points to the live top `FastShadowFrame`.
                                            unsafe {
                                                (*jit_ctx
                                                    .shadow_frame_top
                                                    .cast::<ristretto_jit::fast::FastShadowFrame>())
                                                .class_ptr
                                            }
                                        })
                                        .filter(|&ptr| ptr != 0);
                                    let owner_cls_ptr = top_class_ptr.map_or_else(
                                        || Arc::as_ptr(&owner.class) as usize,
                                        |ptr| {
                                            // SAFETY: `ptr` is retained by `ic_table.owners`.
                                            let root_owner =
                                                unsafe { arc_owner_from_ptr(ptr as *const u8) };
                                            Arc::as_ptr(&root_owner.class) as usize
                                        },
                                    );
                                    compiler.register_unloadable_ic_ref(
                                        owner_cls_ptr,
                                        Value::Object(Some(obj)),
                                    );
                                    ic.value.store(addr, Ordering::Release);
                                }
                            } else {
                                ic_table.retain_owner(Arc::new(obj));
                                ic.value.store(addr, Ordering::Release);
                            }
                        }
                    }
                    addr as i64
                }
                Ok(_) => 0,
                Err(err) => {
                    record_error(jit_ctx, vm_ctx, bci, err);
                    0
                }
            }
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn populate_type_check_ic_covers_all_target_shapes() -> crate::Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let ic_table = FastIcTable::new(0, 0, 0, 0, 0, 0, Vec::new());

        // 1. java/lang/Object -> ANY_OBJECT
        let obj_cls = thread.class("java/lang/Object").await?;
        let ic_obj = TypeCheckIc::default();
        populate_type_check_ic(&ic_obj, &ic_table, &obj_cls, gc);
        assert_eq!(
            ic_obj.state.load(Ordering::Acquire),
            TypeCheckIc::ANY_OBJECT
        );
        // Second call is a no-op because state != UNRESOLVED.
        populate_type_check_ic(&ic_obj, &ic_table, &obj_cls, gc);
        assert_eq!(
            ic_obj.state.load(Ordering::Acquire),
            TypeCheckIc::ANY_OBJECT
        );

        // 2. Primitive array -> EXACT_IFF_PRIM_ARRAY
        let int_arr_cls = thread.class("[I").await?;
        let ic_prim = TypeCheckIc::default();
        populate_type_check_ic(&ic_prim, &ic_table, &int_arr_cls, gc);
        assert_eq!(
            ic_prim.state.load(Ordering::Acquire),
            TypeCheckIc::EXACT_IFF_PRIM_ARRAY
        );
        assert_ne!(ic_prim.target_type_id.load(Ordering::Relaxed), 0);

        // 3. Final non-array class -> EXACT_IFF_FINAL
        let str_cls = thread.class("java/lang/String").await?;
        let ic_final = TypeCheckIc::default();
        populate_type_check_ic(&ic_final, &ic_table, &str_cls, gc);
        assert_eq!(
            ic_final.state.load(Ordering::Acquire),
            TypeCheckIc::EXACT_IFF_FINAL
        );

        // 4. Non-final concrete class and object array -> EXACT_MATCH_ONLY
        let list_cls = thread.class("java/util/ArrayList").await?;
        let ic_concrete = TypeCheckIc::default();
        populate_type_check_ic(&ic_concrete, &ic_table, &list_cls, gc);
        assert_eq!(
            ic_concrete.state.load(Ordering::Acquire),
            TypeCheckIc::EXACT_MATCH_ONLY
        );
        let str_arr_cls = thread.class("[Ljava/lang/String;").await?;
        let ic_obj_arr = TypeCheckIc::default();
        populate_type_check_ic(&ic_obj_arr, &ic_table, &str_arr_cls, gc);
        assert_eq!(
            ic_obj_arr.state.load(Ordering::Acquire),
            TypeCheckIc::SUBTYPE_CACHE
        );

        // 5. Interface and abstract class -> SUBTYPE_CACHE
        let iface_cls = thread.class("java/lang/Comparable").await?;
        let ic_iface = TypeCheckIc::default();
        populate_type_check_ic(&ic_iface, &ic_table, &iface_cls, gc);
        assert_eq!(
            ic_iface.state.load(Ordering::Acquire),
            TypeCheckIc::SUBTYPE_CACHE
        );
        let abstract_cls = thread.class("java/lang/Number").await?;
        let ic_abs = TypeCheckIc::default();
        populate_type_check_ic(&ic_abs, &ic_table, &abstract_cls, gc);
        assert_eq!(
            ic_abs.state.load(Ordering::Acquire),
            TypeCheckIc::SUBTYPE_CACHE
        );

        Ok(())
    }
}
