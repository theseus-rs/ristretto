//! Value extraction, narrowing, inline-call eligibility, stack materialization, and cold
//! execution helpers for the Register-Based Bytecode VM.

use super::super::ir::{InvokeOpKind, RegCallSite, ReturnNarrow, SyncSlot};
#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
))]
use super::super::ir::{
    JIT_STATE_COMPILED, JIT_STATE_ENQUEUED, JIT_STATE_MISSING, JIT_STATE_REJECTED, RegProgram,
};
use super::super::{CachedRegMethod, RegFrameEntry};
#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
))]
use super::super::{JIT_FLAG_CLINIT, JIT_FLAG_JDK, JIT_FLAG_STAY_INLINE, JIT_FLAG_VECTOR_SUPPORT};
use super::RegBatchOutcome;
use crate::Error::{InternalError, InvalidOperand};
use crate::JavaError::NullPointerException;
use crate::field_ref_cache::{FieldRefEntry, ResolvedFieldRef};
use crate::flat_fast::{self, AllocRefEntry};
use crate::frame::{BatchExit, CallParameters, ExecutionResult, IntrinsicBinding, MethodCall};
use crate::intrinsic_methods::{BoundIntrinsic, IntrinsicMethod};
use crate::local_variables::FrameValue;
use crate::method_ref_cache::{InvokeKind, MethodRefEntry, ReceiverTarget, ResolvedMethodRef};
use crate::reference_cache::ClassReferences;
use crate::thread::{JavaStack, Thread};
use crate::{Result, VM};
use ristretto_classfile::attributes::Instruction;
use ristretto_classfile::{BaseType, FieldType, MethodAccessFlags, ReferenceKind};
use ristretto_classloader::{Class, FastArrayAccess, Method, Value};
use ristretto_gc::{GarbageCollector, HeapRef};
use ristretto_intrinsics::java::lang::invoke::methodhandlenatives::MemberNameFlags;
use ristretto_types::ClassRegistry;
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};

/// Resolved call target returned by [`resolve_invoke_ic_miss`].
pub(super) struct ResolvedRegInvoke {
    pub(super) class: Arc<Class>,
    pub(super) method: Arc<Method>,
    pub(super) intrinsic: Option<BoundIntrinsic>,
    pub(super) fast_intrinsic: Option<ristretto_types::FastIntrinsicMethod<Thread>>,
    pub(super) callee: Option<Arc<CachedRegMethod>>,
    pub(super) is_object_init: bool,
}

/// Polymorphic `MethodHandle` entry kind eligible for synchronous in-loop Register-VM dispatch.
#[derive(Clone, Copy)]
pub(super) enum PolyMhKind {
    InvokeBasic,
    LinkToStatic,
    LinkToSpecial,
    LinkToVirtual,
    LinkToInterface,
}

/// Outcome of a Register-VM call-site IC miss lookup.
pub(super) enum RegInvokeMiss {
    Resolved(ResolvedRegInvoke),
    PolymorphicMh(PolyMhKind),
    ExitAsync,
}

/// Synchronous in-loop dispatch action for a polymorphic `MethodHandle.invokeBasic` or `linkTo*`
/// call site inside the Register-VM.
pub(super) enum RegPolyMhAction {
    PushFrame {
        class: Arc<Class>,
        method: Arc<Method>,
        callee: Arc<CachedRegMethod>,
        arg_skip_first: bool,
        arg_drop_last: bool,
    },
    Immediate(FrameValue),
    NullPointer,
}

#[inline]
pub(super) fn frame_value_kind(v: FrameValue) -> &'static str {
    match v {
        FrameValue::Unused => "unused",
        FrameValue::Int(_) => "int",
        FrameValue::Long(_) => "long",
        FrameValue::Float(_) => "float",
        FrameValue::Double(_) => "double",
        FrameValue::Object(_) => "reference",
    }
}

#[inline]
pub(super) fn expect_int(v: FrameValue) -> Result<i32> {
    match v {
        FrameValue::Int(i) => Ok(i),
        other => Err(InvalidOperand {
            expected: "int".to_owned(),
            actual: frame_value_kind(other).to_owned(),
        }),
    }
}

#[inline]
pub(super) fn expect_long(v: FrameValue) -> Result<i64> {
    match v {
        FrameValue::Long(l) => Ok(l),
        other => Err(InvalidOperand {
            expected: "long".to_owned(),
            actual: frame_value_kind(other).to_owned(),
        }),
    }
}

#[inline]
pub(super) fn expect_float(v: FrameValue) -> Result<f32> {
    match v {
        FrameValue::Float(f) => Ok(f),
        other => Err(InvalidOperand {
            expected: "float".to_owned(),
            actual: frame_value_kind(other).to_owned(),
        }),
    }
}

#[inline]
pub(super) fn expect_double(v: FrameValue) -> Result<f64> {
    match v {
        FrameValue::Double(d) => Ok(d),
        other => Err(InvalidOperand {
            expected: "double".to_owned(),
            actual: frame_value_kind(other).to_owned(),
        }),
    }
}

#[inline]
pub(super) fn expect_obj(v: FrameValue) -> Result<HeapRef> {
    match v {
        FrameValue::Object(href) => Ok(href),
        other => Err(InvalidOperand {
            expected: "reference".to_owned(),
            actual: frame_value_kind(other).to_owned(),
        }),
    }
}

#[inline]
pub(super) fn narrow_int(val: i32, narrow: ReturnNarrow) -> i32 {
    match narrow {
        ReturnNarrow::None => val,
        ReturnNarrow::Boolean => val & 1,
        ReturnNarrow::Byte => i32::from(val.to_le_bytes()[0].cast_signed()),
        ReturnNarrow::Char => i32::from(u16::from_le_bytes([
            val.to_le_bytes()[0],
            val.to_le_bytes()[1],
        ])),
        ReturnNarrow::Short => i32::from(i16::from_le_bytes([
            val.to_le_bytes()[0],
            val.to_le_bytes()[1],
        ])),
    }
}

#[inline]
pub(super) fn array_type_from_code(code: u8) -> Option<BaseType> {
    match code {
        4 => Some(BaseType::Boolean),
        5 => Some(BaseType::Char),
        6 => Some(BaseType::Float),
        7 => Some(BaseType::Double),
        8 => Some(BaseType::Byte),
        9 => Some(BaseType::Short),
        10 => Some(BaseType::Int),
        11 => Some(BaseType::Long),
        _ => None,
    }
}

#[inline]
pub(super) fn fcmp(a: f32, b: f32, nan_val: i32) -> i32 {
    if a.is_nan() || b.is_nan() {
        nan_val
    } else if a > b {
        1
    } else if a < b {
        -1
    } else {
        0
    }
}

#[inline]
pub(super) fn dcmp(a: f64, b: f64, nan_val: i32) -> i32 {
    if a.is_nan() || b.is_nan() {
        nan_val
    } else if a > b {
        1
    } else if a < b {
        -1
    } else {
        0
    }
}

/// Synchronously resolves a cached or cold single-slot `ldc`/`ldc_w` constant without
/// materializing the Register-VM stack or pinning `ActiveFrame`.
#[cold]
#[inline(never)]
#[expect(
    clippy::too_many_lines,
    reason = "handles cached ldc hits plus synchronous cold String/Class mirror lookups"
)]
pub(super) fn try_resolve_ldc_sync(
    vm: &VM,
    caller: &Arc<Class>,
    method: &Method,
    cached: &CachedRegMethod,
    cp_idx: u16,
) -> Option<(FrameValue, Option<Value>)> {
    if cached.invalidated.load(Ordering::Acquire) {
        return None;
    }
    let cf_owned;
    let cf = if let Some(shared) = method.class_file() {
        shared.as_ref()
    } else {
        cf_owned = caller.current_class_file();
        cf_owned.as_ref()
    };
    if matches!(
        cf.constant_pool.get(cp_idx),
        Some(ristretto_classfile::Constant::Dynamic { .. })
    ) {
        // Dynamic constants store boxed values in `resolved_constants` and require descriptor-based
        // unboxing in `ldc.rs` for primitive types.
        return None;
    }

    let table = if let Some(table) = cached.resolved_constants.get() {
        if table.is_invalidated() {
            return None;
        }
        Some(table)
    } else {
        vm.resolved_constants
            .try_for_class_file(caller, method.class_file())
            .filter(|table| !table.is_invalidated())
            .map(|table| cached.resolved_constants.get_or_init(|| table))
            .filter(|table| !table.is_invalidated())
    };
    if let Some(table) = table
        && let Some(entry) = table.get(cp_idx).and_then(OnceLock::get)
        && let Ok(chv) = entry.as_ref()
    {
        if let ristretto_classloader::ClassHeapValue::Strong(Value::Object(Some(obj))) = chv {
            return Some((FrameValue::Object(obj.heap_ref()), None));
        }
        let val = chv.to_value()?;
        let fv = FrameValue::from_value(&val);
        return Some((fv, Some(val)));
    }

    if caller.has_constant_pool_patches() {
        return None;
    }
    match cf.constant_pool.get(cp_idx) {
        Some(ristretto_classfile::Constant::Integer(v)) => Some((FrameValue::Int(*v), None)),
        Some(ristretto_classfile::Constant::Float(v)) => Some((FrameValue::Float(*v), None)),
        Some(ristretto_classfile::Constant::String(utf8_idx)) => {
            let utf8 = cf.constant_pool.try_get_utf8(*utf8_idx).ok()?;
            let value = vm.string_pool().try_intern_java_str_sync(vm, utf8)?;
            let Value::Object(Some(obj)) = &value else {
                return None;
            };
            let href = obj.heap_ref();
            let table = cached.resolved_constants.get_or_init(|| {
                vm.resolved_constants
                    .for_class_file(caller, method.class_file())
            });
            if table.is_invalidated() {
                return None;
            }
            let unloadable = caller.is_unloadable();
            let keep_alive = unloadable.then(|| value.clone());
            if let Some(entry) = table.get(cp_idx) {
                let _ = entry.get_or_init(|| {
                    Box::new(Ok(ristretto_classloader::ClassHeapValue::from_value(
                        unloadable, value,
                    )))
                });
            }
            Some((FrameValue::Object(href), keep_alive))
        }
        Some(ristretto_classfile::Constant::Class(cls_idx)) => {
            let class_name = cf.constant_pool.try_get_utf8(*cls_idx).ok()?;
            let target = crate::instruction::method_resolver::try_resolve_symbolic_class_sync(
                vm, caller, class_name,
            )?;
            if !target.is_mirror_registered() {
                return None;
            }
            let value = target.object().ok()??;
            let Value::Object(Some(mirror)) = &value else {
                return None;
            };
            if *vm.java_class_file_version() > ristretto_classfile::JAVA_8 {
                let expected = target.canonical_module_header();
                if expected.is_null() {
                    return None;
                }
                let view = value.as_object_ref().ok()?;
                let mod_slot = vm.class_module_slot(view.class())?;
                let Value::Object(Some(current_mod)) = view.value_at_slot(mod_slot).ok()? else {
                    return None;
                };
                if current_mod.header_ptr() != expected {
                    return None;
                }
            }
            let href = mirror.heap_ref();
            let keep_alive = if vm.is_initializing() {
                Some(value)
            } else {
                let table = cached.resolved_constants.get_or_init(|| {
                    vm.resolved_constants
                        .for_class_file(caller, method.class_file())
                });
                if table.is_invalidated() {
                    return None;
                }
                let unloadable = caller.is_unloadable();
                let keep = unloadable.then(|| value.clone());
                if let Some(entry) = table.get(cp_idx) {
                    let _ = entry.get_or_init(|| {
                        Box::new(Ok(ristretto_classloader::ClassHeapValue::from_value(
                            unloadable, value,
                        )))
                    });
                }
                keep
            };
            Some((FrameValue::Object(href), keep_alive))
        }
        _ => None,
    }
}

/// Synchronously resolves a cold field reference when the declaring class is already loaded and
/// accessible, populating `field_refs` in place.
#[cold]
#[inline(never)]
pub(super) fn try_resolve_field_sync<'a>(
    vm: &VM,
    caller: &Arc<Class>,
    method: &Method,
    field_refs: &'a ClassReferences<FieldRefEntry>,
    cp: u16,
    is_static: bool,
) -> Option<&'a Arc<ResolvedFieldRef>> {
    if crate::jvmti::any_field_watches_active() || field_refs.is_invalidated() {
        return None;
    }
    let entry = field_refs.get(cp)?;
    if let Some(existing) = entry.get() {
        return existing.check_kind(is_static).is_ok().then_some(existing);
    }
    let cf_owned;
    let cf = if let Some(shared) = method.class_file() {
        shared.as_ref()
    } else {
        cf_owned = caller.current_class_file();
        cf_owned.as_ref()
    };
    let _ = crate::field_ref_cache::try_resolve_field_ref_sync(vm, caller, cf, entry, cp)?;
    let resolved = entry.get()?;
    resolved.check_kind(is_static).is_ok().then_some(resolved)
}

/// Synchronously resolves a cold `new` target class when already loaded and initialized.
#[cold]
#[inline(never)]
pub(super) fn try_resolve_new_sync(
    vm: &VM,
    gc: &Arc<GarbageCollector>,
    caller: &Arc<Class>,
    method: &Method,
    alloc_refs: &ClassReferences<AllocRefEntry>,
    cp: u16,
) -> Option<(u32, usize, u64)> {
    if alloc_refs.is_invalidated() {
        return None;
    }
    let entry = alloc_refs.get(cp)?;
    if entry.instance().is_some() {
        return None;
    }
    let cf_owned;
    let cf = if let Some(shared) = method.class_file() {
        shared.as_ref()
    } else {
        cf_owned = caller.current_class_file();
        cf_owned.as_ref()
    };
    let name = cf.constant_pool.try_get_class(cp).ok()?;
    let class =
        crate::instruction::method_resolver::try_resolve_symbolic_class_sync(vm, caller, name)?;
    if crate::instruction::check_new_target(&class).is_err()
        || !matches!(class.is_initialized(), Ok(true))
    {
        return None;
    }
    let (Ok(type_id), Ok(layout)) = (class.gc_type_id(gc), class.instance_layout()) else {
        return None;
    };
    let size = layout.instance_size as usize;
    let extra_flags = if layout.reference_kind.is_some() {
        ristretto_gc::IS_REFERENCE_BIT
    } else {
        0
    };
    entry.set_instance((type_id, size, extra_flags, class));
    (extra_flags == 0 && size <= ristretto_gc::arena::MAX_IMMIX_OBJECT_SIZE).then_some((
        type_id,
        size,
        extra_flags,
    ))
}

/// Synchronously resolves a cold `anewarray` target array class when already loaded.
#[cold]
#[inline(never)]
pub(super) fn try_resolve_anewarray_sync(
    vm: &VM,
    gc: &Arc<GarbageCollector>,
    caller: &Arc<Class>,
    method: &Method,
    alloc_refs: &ClassReferences<AllocRefEntry>,
    cp: u16,
) -> Option<u32> {
    if alloc_refs.is_invalidated() {
        return None;
    }
    let entry = alloc_refs.get(cp)?;
    if entry.ref_array().is_some() {
        return None;
    }
    let cf_owned;
    let cf = if let Some(shared) = method.class_file() {
        shared.as_ref()
    } else {
        cf_owned = caller.current_class_file();
        cf_owned.as_ref()
    };
    let name = cf.constant_pool.try_get_class(cp).ok()?;
    let component =
        crate::instruction::method_resolver::try_resolve_symbolic_class_sync(vm, caller, name)?;
    let array_name_str = if component.is_array() {
        ["[", component.name()].concat()
    } else {
        ["[L", component.name(), ";"].concat()
    };
    let array_name = ristretto_classfile::JavaStr::try_from_str(&array_name_str).ok()?;
    let array_class = match component.class_loader() {
        Ok(Some(loader)) => loader.find_loaded_local_sync(array_name),
        Ok(None) => vm.root_class_loader().find_loaded_local_sync(array_name),
        Err(_) => return None,
    }?;
    if !array_class.is_linked() {
        return None;
    }
    let type_id = array_class.gc_type_id(gc).ok()?;
    entry.set_ref_array((type_id, array_class));
    Some(type_id)
}

/// Synchronously resolves and evaluates a `checkcast` or `instanceof` subtype check (including
/// interfaces and non-final superclasses) without leaving `execute_reg_batch`.
#[cold]
#[inline(never)]
pub(super) fn try_check_type_sync(
    vm: &VM,
    gc: &Arc<GarbageCollector>,
    caller: &Arc<Class>,
    method: &Method,
    alloc_refs: &ClassReferences<AllocRefEntry>,
    cp: u16,
    href: HeapRef,
) -> Option<bool> {
    let cf_owned;
    let cf = if let Some(shared) = method.class_file() {
        shared.as_ref()
    } else {
        cf_owned = caller.current_class_file();
        cf_owned.as_ref()
    };
    let name = cf.constant_pool.try_get_class(cp).ok()?;
    let target =
        crate::instruction::method_resolver::try_resolve_symbolic_class_sync(vm, caller, name)?;
    if !alloc_refs.is_invalidated()
        && let Some(entry) = alloc_refs.get(cp)
        && entry.type_check().is_none()
    {
        crate::instruction::cache_type_check_entry(entry, &target, gc);
    }
    let obj_class = flat_fast::header_class(gc, href)?;
    ristretto_types::is_assignable_from_sync(&target, &obj_class)
        .ok()
        .flatten()
}

/// Synchronously resolves a cold method reference in `method_refs`.
#[cold]
#[inline(never)]
fn try_resolve_method_ref_sync_reg(
    vm: &VM,
    caller: &Arc<Class>,
    method: &Method,
    method_refs: &ClassReferences<MethodRefEntry>,
    cp: u16,
    kind: InvokeKind,
) -> Option<Arc<ResolvedMethodRef>> {
    if method_refs.is_invalidated() {
        return None;
    }
    let entry = method_refs.get(cp)?;
    if let Some(existing) = entry.get(kind) {
        return Some(existing.clone());
    }
    let cf_owned;
    let cf = if let Some(shared) = method.class_file() {
        shared.as_ref()
    } else {
        cf_owned = caller.current_class_file();
        cf_owned.as_ref()
    };
    crate::instruction::method_resolver::try_resolve_method_ref_sync(
        vm, caller, cf, entry, cp, kind,
    )
}

/// Synchronously selects and caches a virtual/interface receiver target when `dispatch` misses.
#[cold]
#[inline(never)]
fn try_resolve_receiver_target_sync(
    vm: &VM,
    gc: &Arc<GarbageCollector>,
    resolved: &ResolvedMethodRef,
    recv_href: HeapRef,
    kind: InvokeKind,
) -> Option<(Arc<Class>, Arc<Method>, Option<BoundIntrinsic>)> {
    let tid = flat_fast::header_type_id(recv_href);
    let receiver_class = flat_fast::header_class(gc, recv_href)?;
    if receiver_class.is_interface() {
        return None;
    }
    if kind == InvokeKind::Interface
        && !matches!(
            ristretto_types::is_assignable_from_sync(&resolved.referenced_class, &receiver_class),
            Ok(Some(true))
        )
    {
        return None;
    }
    let target_desc = ristretto_classloader::ResolvedMethod {
        declaring_class: resolved.declaring_class.clone(),
        method: resolved.method.clone(),
    };
    let selected = receiver_class.select_method(&target_desc).ok()?;
    if selected.method.is_static() || selected.method.is_abstract() {
        return None;
    }
    if kind == InvokeKind::Interface
        && !selected.method.is_public()
        && !selected.method.is_private()
    {
        return None;
    }
    let intrinsic = vm
        .method_registry()
        .bind(selected.declaring_class.name(), &selected.method)
        .ok()?;
    let can_inline_interpret =
        crate::method_ref_cache::method_can_inline_interpret(&selected.method, intrinsic);
    let ret = (
        selected.declaring_class.clone(),
        selected.method.clone(),
        intrinsic,
    );
    resolved.dispatch.store(ReceiverTarget {
        receiver_type_id: tid,
        receiver_class,
        class: selected.declaring_class,
        method: selected.method,
        intrinsic,
        can_inline_interpret,
    });
    Some(ret)
}

/// Cold slow-path refreshing a method's packed `(fast_cache_epoch << 2) | jit_state` entry after
/// `Compiler::fast_cache` mutates.
#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
))]
#[cold]
#[inline(never)]
fn refresh_reg_jit_state(
    compiler: &crate::jit::Compiler,
    class: &Class,
    method: &Arc<Method>,
    program: &RegProgram,
    epoch: u32,
) -> u32 {
    let fresh = match compiler.fast_cache_state(class, method) {
        crate::jit::FastCacheState::Missing => {
            if compiler.is_tier1_in_flight(method) {
                JIT_STATE_ENQUEUED
            } else {
                JIT_STATE_MISSING
            }
        }
        crate::jit::FastCacheState::Compiled => JIT_STATE_COMPILED,
        crate::jit::FastCacheState::Rejected => JIT_STATE_REJECTED,
    };
    program
        .profile
        .jit_state_epoch
        .store((epoch << 2) | fresh, Ordering::Release);
    fresh
}

/// JIT-mode eligibility check for pushing `method` onto the in-loop Register-VM stack.
#[cfg(all(
    not(target_family = "wasm"),
    any(
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    )
))]
#[inline]
fn record_and_enqueue_reg_vm_tier1(
    vm: &VM,
    compiler: &crate::jit::Compiler,
    cached: &CachedRegMethod,
    threshold: u32,
) {
    let profile = &cached.program.profile;
    let epoch = compiler.fast_cache_epoch();
    let enqueued_tag = (epoch << 2) | JIT_STATE_ENQUEUED;
    if profile.jit_state_epoch.load(Ordering::Acquire) == enqueued_tag {
        return;
    }
    let inv = profile.invocations.load(Ordering::Relaxed);
    let next = inv.saturating_add(1);
    if next >= threshold {
        if compiler.enqueue_tier1(vm, &cached.class, &cached.method) {
            profile.invocations.store(next, Ordering::Relaxed);
            profile
                .jit_state_epoch
                .store(enqueued_tag, Ordering::Release);
        } else {
            // Back off briefly on transient queue saturation so subsequent calls retry
            // instead of permanently suppressing Tier-1 compilation.
            profile
                .invocations
                .store(threshold.saturating_sub(16), Ordering::Relaxed);
        }
    } else {
        profile.invocations.store(next, Ordering::Relaxed);
    }
}

#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
))]
#[inline]
fn can_inline_call_in_reg_vm_jit(vm: &VM, cached: &CachedRegMethod) -> bool {
    let Some(compiler) = vm.compiler() else {
        return true;
    };
    if compiler.is_bootstrapping() {
        return true;
    }
    let program = &cached.program;
    let flags = cached.jit_flags;
    let stay_inline = (flags & JIT_FLAG_STAY_INLINE) != 0;
    #[cfg(not(target_family = "wasm"))]
    let async_batch =
        vm.configuration().batch_compilation() && !crate::jit::policy::can_redefine_classes(vm);
    #[cfg(target_family = "wasm")]
    let async_batch = vm.configuration().batch_compilation();
    #[cfg(not(target_family = "wasm"))]
    if async_batch {
        let threshold = cached.jit_batch_threshold;
        if threshold == u32::MAX && stay_inline {
            // Tiny loop-free JDK leaves and short `<clinit>` methods never tier up from `reg_vm`
            // and always remain inline even if compiled elsewhere.
            return true;
        }
        if threshold == 0 {
            return false;
        }
        if !compiler.has_fast_cache_entries() {
            if threshold != u32::MAX {
                record_and_enqueue_reg_vm_tier1(vm, compiler, cached, threshold);
            }
            return true;
        }
    }
    let epoch = compiler.fast_cache_epoch();
    let packed = program.profile.jit_state_epoch.load(Ordering::Acquire);
    let state = if (packed >> 2) == epoch {
        packed & 3
    } else {
        refresh_reg_jit_state(compiler, &cached.class, &cached.method, program, epoch)
    };
    match state {
        JIT_STATE_REJECTED | JIT_STATE_ENQUEUED => return true,
        // Never pay a ~5us `reg_vm -> ActiveFrame -> async -> JIT` boundary bounce for tiny
        // call-free loop-free JDK leaf helpers; JIT-compiled callers invoke them natively.
        // All call-making, recursive, or loop-bearing compiled callees exit `reg_vm` immediately
        // to execute compiled code.
        JIT_STATE_COMPILED => return stay_inline,
        _ => {}
    }
    if (flags & JIT_FLAG_VECTOR_SUPPORT) != 0 {
        return false;
    }
    #[cfg(not(target_family = "wasm"))]
    if async_batch {
        let threshold = cached.jit_batch_threshold;
        if threshold != u32::MAX {
            record_and_enqueue_reg_vm_tier1(vm, compiler, cached, threshold);
        }
        return true;
    }
    let is_jdk = (flags & JIT_FLAG_JDK) != 0;
    let is_clinit = (flags & JIT_FLAG_CLINIT) != 0;
    if !is_jdk && !is_clinit && (!async_batch || program.has_loop) {
        return false;
    }
    let threshold = if cfg!(target_family = "wasm") && is_jdk {
        #[cfg(target_family = "wasm")]
        {
            if crate::fast_jit::wasm_rt::has_active_peer_threads() {
                2
            } else {
                128
            }
        }
        #[cfg(not(target_family = "wasm"))]
        {
            128
        }
    } else if is_jdk {
        if program.has_loop { 64 } else { 256 }
    } else {
        16
    };
    let prev = program.profile.invocations.load(Ordering::Relaxed);
    let next = prev.wrapping_add(1);
    program.profile.invocations.store(next, Ordering::Relaxed);
    if next >= threshold {
        return compiler.should_stay_in_reg_vm_on_warm_call(&cached.method);
    }
    true
}

/// Fast JIT-only check for a pre-validated monomorphic IC callee whose static metadata
/// (`!native && !abstract && !scoped && !synchronized && verified`) was already confirmed at IC
/// population time and whose invalidation is guarded by the batch-level invalidation epoch.
#[inline]
pub(super) fn can_inline_ic_callee_in_reg_vm(
    vm: &VM,
    cached: &CachedRegMethod,
    in_continuation: bool,
    track_jit: bool,
) -> bool {
    if track_jit && !in_continuation {
        #[cfg(any(
            target_family = "wasm",
            all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
            all(target_arch = "mips", target_endian = "little", target_os = "linux"),
            all(
                target_endian = "little",
                target_pointer_width = "64",
                not(any(
                    target_arch = "mips",
                    target_arch = "mips64",
                    target_os = "dragonfly",
                    target_os = "solaris"
                ))
            )
        ))]
        return can_inline_call_in_reg_vm_jit(vm, cached);
        #[cfg(not(any(
            target_family = "wasm",
            all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
            all(target_arch = "mips", target_endian = "little", target_os = "linux"),
            all(
                target_endian = "little",
                target_pointer_width = "64",
                not(any(
                    target_arch = "mips",
                    target_arch = "mips64",
                    target_os = "dragonfly",
                    target_os = "solaris"
                ))
            )
        )))]
        {
            let _ = (vm, cached);
        }
    }
    true
}

/// Checks if `cached` is eligible to be pushed directly onto the in-loop Register-VM stack
/// without leaving `run_sync_interpreter`.
#[inline]
pub(super) fn can_inline_call_in_reg_vm(
    vm: &VM,
    cached: &CachedRegMethod,
    in_continuation: bool,
    track_jit: bool,
) -> bool {
    let method = &cached.method;
    if cached.invalidated.load(Ordering::Acquire)
        || method.is_native()
        || method.is_abstract()
        || method.is_scoped_memory_access()
        || method
            .access_flags()
            .contains(MethodAccessFlags::SYNCHRONIZED)
        || (!cached.class.is_verified_ok() && Thread::should_verify_class(vm, &cached.class))
    {
        return false;
    }
    if track_jit && !in_continuation {
        #[cfg(any(
            target_family = "wasm",
            all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
            all(target_arch = "mips", target_endian = "little", target_os = "linux"),
            all(
                target_endian = "little",
                target_pointer_width = "64",
                not(any(
                    target_arch = "mips",
                    target_arch = "mips64",
                    target_os = "dragonfly",
                    target_os = "solaris"
                ))
            )
        ))]
        return can_inline_call_in_reg_vm_jit(vm, cached);
        #[cfg(not(any(
            target_family = "wasm",
            all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
            all(target_arch = "mips", target_endian = "little", target_os = "linux"),
            all(
                target_endian = "little",
                target_pointer_width = "64",
                not(any(
                    target_arch = "mips",
                    target_arch = "mips64",
                    target_os = "dragonfly",
                    target_os = "solaris"
                ))
            )
        )))]
        {
            let _ = (vm, cached);
        }
    }
    true
}

/// Reconstructs one frame's canonical operand stack from its `SyncSlot` slice into `out`.
pub(super) fn collect_sync_stack(
    regs: &[FrameValue],
    reg_base: usize,
    sync_slots: &[SyncSlot],
    out: &mut Vec<FrameValue>,
) {
    out.clear();
    out.reserve(sync_slots.len());
    for &slot in sync_slots {
        let fv = match slot {
            SyncSlot::Reg(r) => regs
                .get(reg_base + usize::from(r))
                .copied()
                .unwrap_or(FrameValue::Unused),
            SyncSlot::ConstI32(v) => FrameValue::Int(v),
        };
        out.push(fv);
    }
}

/// Materializes all active Register-VM frames back into `stack.entries` (preserving exact JVM
/// instruction indices, locals, operand stacks, and `used_slots` accounting) and clears
/// `stack.reg_window`.
pub(super) fn materialize_to_java_stack(
    thread: &Thread,
    vm: &VM,
    stack: &mut JavaStack,
    top_pc: usize,
    pop_top_stack_count: usize,
) -> Result<()> {
    materialize_to_java_stack_with_osr(thread, vm, stack, top_pc, pop_top_stack_count, None)
}

/// Like [`materialize_to_java_stack`], but when `top_osr_jvm_idx` is `Some(jvm_idx)`, materializes
/// the top frame at the exact empty-stack OSR loop header `jvm_idx` (undoing any leading pure
/// virtual loads/constants fused onto the first `RegOp` of the loop header).
pub(super) fn materialize_to_java_stack_with_osr(
    thread: &Thread,
    vm: &VM,
    stack: &mut JavaStack,
    top_pc: usize,
    pop_top_stack_count: usize,
    top_osr_jvm_idx: Option<usize>,
) -> Result<()> {
    // Validate the root JavaStack entry before taking `reg_window.frames` so that if
    // materialization fails, the caller's error cleanup still sees every nested `RegFrameEntry`
    // and refunds their `used_slots` cleanly.
    if !stack.reg_window.frames.is_empty() {
        let Some(entry0) = stack.entries.last() else {
            return Err(InternalError(
                "Interpreter stack unexpectedly empty during reg_vm sync".to_owned(),
            ));
        };
        if entry0.state.is_none() {
            return Err(InternalError(
                "Interpreter frame state is already in use".to_owned(),
            ));
        }
    }
    let mut frames = std::mem::take(&mut stack.reg_window.frames);
    let regs = std::mem::take(&mut stack.reg_window.regs);
    let mut tmp_stack = Vec::with_capacity(16);

    if let Some(last) = frames.last_mut() {
        last.pc = top_pc;
        last.pending_call_args = 0;
    }

    let gc = vm.garbage_collector();
    let frame_count = frames.len();
    for (idx, frame_entry) in frames.drain(..).enumerate() {
        let prog = &frame_entry.cached.program;
        let max_locals = usize::from(prog.max_locals);
        let locals_slice = regs
            .get(frame_entry.reg_base..frame_entry.reg_base + max_locals)
            .unwrap_or(&[]);
        let (jvm_idx, use_empty_osr_stack) = if idx + 1 == frame_count
            && let Some(osr_idx) = top_osr_jvm_idx
        {
            (osr_idx, true)
        } else {
            (prog.jvm_idx_at(frame_entry.pc), false)
        };
        if use_empty_osr_stack {
            tmp_stack.clear();
        } else {
            let sync_slots = prog.sync_slots_at(frame_entry.pc);
            let live_slots = if idx + 1 < frame_count {
                let trimmed = sync_slots
                    .len()
                    .saturating_sub(usize::from(frame_entry.pending_call_args));
                sync_slots.get(..trimmed).unwrap_or(&[])
            } else {
                sync_slots
            };
            collect_sync_stack(&regs, frame_entry.reg_base, live_slots, &mut tmp_stack);
        }

        if idx == 0 {
            let entry0 = stack.entries.last_mut().ok_or_else(|| {
                InternalError("Interpreter stack unexpectedly empty during reg_vm sync".to_owned())
            })?;
            let state0 = entry0.state.as_mut().ok_or_else(|| {
                InternalError("Interpreter frame state is already in use".to_owned())
            })?;
            state0.locals.overwrite_from_frame_slice(locals_slice);
            state0.stack.overwrite_from_frame_slice(&tmp_stack);
            entry0.frame.set_instruction_index(jvm_idx);
        } else {
            let mut state = stack.take_state();
            if thread.gc_context().is_some() {
                let _ = state.unpin_for_sync(gc);
            }
            state.stack.reset(frame_entry.cached.method.max_stack());
            state.locals.overwrite_from_frame_slice(locals_slice);
            state.stack.overwrite_from_frame_slice(&tmp_stack);
            let frame = stack.take_frame(
                thread.weak_self(),
                &frame_entry.cached.class,
                &frame_entry.cached.method,
            );
            frame.set_instruction_index(jvm_idx);
            stack.push_materialized_reg_frame(
                frame,
                state,
                frame_entry.slots,
                frame_entry.has_return_type,
            );
        }
    }

    if pop_top_stack_count > 0
        && let Some(top_entry) = stack.entries.last_mut()
        && let Some(top_state) = top_entry.state.as_mut()
    {
        top_state.stack.discard(pop_top_stack_count);
    }

    // Retain allocated backing buffers inside `reg_window` (empty, zero live roots) for reuse.
    let mut empty_regs = regs;
    empty_regs.clear();
    stack.reg_window.regs = empty_regs;
    stack.reg_window.frames = frames;
    Ok(())
}

/// Validates Register-VM eligibility for the top `StackEntry` and seeds `stack.reg_window` with
/// its locals and operand stack, returning `start_pc` on success.
pub(super) fn init_reg_batch(vm: &VM, stack: &mut JavaStack) -> Option<usize> {
    let reg_cache = vm.reg_vm_cache();
    let (root_cached, start_pc) = {
        let entry = stack.entries.last()?;
        let state = entry.state.as_ref()?;
        if !state.stack.is_unpinned_sync() {
            return None;
        }
        let cached = reg_cache.get_or_lower(vm, entry.frame.class(), entry.frame.method())?;
        let cur_jvm_idx = entry.frame.instruction_index_raw();
        let cur_sp = state.stack.as_frame_slice().len();
        let start_pc = cached.program.entry_pc(cur_jvm_idx, cur_sp)?;
        (cached, start_pc)
    };

    // Load root frame's locals and operand stack into `stack.reg_window.regs[0..num_regs]`.
    let num_regs = usize::from(root_cached.program.num_regs);
    let max_locals = usize::from(root_cached.program.max_locals);
    stack.reg_window.regs.clear();
    stack.reg_window.regs.resize(num_regs, FrameValue::Unused);
    if let Some(entry) = stack.entries.last()
        && let Some(state) = entry.state.as_ref()
    {
        let locals_in = state.locals.as_frame_slice();
        let copy_l = locals_in.len().min(max_locals);
        if let (Some(dst), Some(src)) = (
            stack.reg_window.regs.get_mut(..copy_l),
            locals_in.get(..copy_l),
        ) {
            dst.copy_from_slice(src);
        }
        let stack_in = state.stack.as_frame_slice();
        let copy_s = stack_in.len().min(num_regs.saturating_sub(max_locals));
        if let (Some(dst), Some(src)) = (
            stack
                .reg_window
                .regs
                .get_mut(max_locals..max_locals + copy_s),
            stack_in.get(..copy_s),
        ) {
            dst.copy_from_slice(src);
        }
    }
    stack.reg_window.frames.clear();
    stack.reg_window.frames.push(RegFrameEntry {
        cached: root_cached,
        reg_base: 0,
        pc: start_pc,
        pending_call_args: 0,
        caller_ret_dst: None,
        has_return_type: false,
        slots: 0,
    });
    Some(start_pc)
}

/// Cold path for a Register-VM call-site inline-cache miss: resolves the cached method reference,
/// lazily lowers eligible ordinary Java callees, and populates the per-site monomorphic IC.
#[cold]
#[inline(never)]
#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "cold IC-miss resolver takes receiver metadata and site index without boxing"
)]
pub(super) fn resolve_invoke_ic_miss(
    vm: &VM,
    gc: &Arc<GarbageCollector>,
    cur_cached: &CachedRegMethod,
    kind: InvokeOpKind,
    cp: u16,
    site_usize: usize,
    arg_len: usize,
    recv_tid: u32,
    recv_href_opt: Option<HeapRef>,
) -> RegInvokeMiss {
    if cur_cached.method_refs.is_invalidated() || cur_cached.invalidated.load(Ordering::Acquire) {
        return RegInvokeMiss::ExitAsync;
    }
    let invoke_kind = match kind {
        InvokeOpKind::Static => InvokeKind::Static,
        InvokeOpKind::Special => InvokeKind::Special,
        InvokeOpKind::Virtual => InvokeKind::Virtual,
        InvokeOpKind::Interface => InvokeKind::Interface,
    };
    let Some(resolved) = cur_cached
        .method_refs
        .get(cp)
        .and_then(|e| e.get(invoke_kind))
        .cloned()
        .or_else(|| {
            try_resolve_method_ref_sync_reg(
                vm,
                &cur_cached.class,
                &cur_cached.method,
                &cur_cached.method_refs,
                cp,
                invoke_kind,
            )
        })
    else {
        return RegInvokeMiss::ExitAsync;
    };
    if resolved.is_polymorphic {
        if resolved.declaring_class.name() == "java/lang/invoke/MethodHandle" {
            let poly = match resolved.method.name() {
                "invokeBasic" => Some(PolyMhKind::InvokeBasic),
                "linkToStatic" => Some(PolyMhKind::LinkToStatic),
                "linkToSpecial" => Some(PolyMhKind::LinkToSpecial),
                "linkToVirtual" => Some(PolyMhKind::LinkToVirtual),
                "linkToInterface" => Some(PolyMhKind::LinkToInterface),
                _ => None,
            };
            if let Some(poly_kind) = poly {
                return RegInvokeMiss::PolymorphicMh(poly_kind);
            }
        }
        return RegInvokeMiss::ExitAsync;
    }
    if resolved.has_call_site_type() {
        return RegInvokeMiss::ExitAsync;
    }
    let mut is_object_init = false;
    let mut recv_is_unloadable = false;
    let target = match kind {
        InvokeOpKind::Static => {
            matches!(resolved.declaring_class.is_initialized(), Ok(true)).then(|| {
                (
                    resolved.declaring_class.clone(),
                    resolved.method.clone(),
                    resolved.intrinsic,
                )
            })
        }
        InvokeOpKind::Special => {
            let sp_target = if let Some(cached) = resolved.special_target_fast() {
                Some(cached)
            } else {
                resolved
                    .select_special_ref(&cur_cached.class, vm.method_registry())
                    .ok()
            };
            sp_target.map(|t| {
                is_object_init = t.is_object_init;
                (t.class.clone(), t.method.clone(), t.intrinsic)
            })
        }
        InvokeOpKind::Virtual | InvokeOpKind::Interface => recv_href_opt.and_then(|recv_href| {
            let recv_cls = flat_fast::header_class_ref(gc, recv_href)?;
            recv_is_unloadable = recv_cls.is_unloadable();
            if kind == InvokeOpKind::Virtual && resolved.method.is_private() {
                Some((
                    resolved.declaring_class.clone(),
                    resolved.method.clone(),
                    resolved.intrinsic,
                ))
            } else if let Some(t) = resolved.dispatch.get_by_ref(recv_cls) {
                Some((t.class.clone(), t.method.clone(), t.intrinsic))
            } else {
                try_resolve_receiver_target_sync(vm, gc, &resolved, recv_href, invoke_kind)
            }
        }),
    };
    let Some((tc, tm, intr)) = target else {
        return RegInvokeMiss::ExitAsync;
    };
    let fast_intrinsic = if let Some(BoundIntrinsic::Builtin(
        IntrinsicMethod::SyncFast { try_fast, .. } | IntrinsicMethod::AsyncFast { try_fast, .. },
    )) = intr
        && !tm.access_flags().contains(MethodAccessFlags::SYNCHRONIZED)
        && !tm.is_scoped_memory_access()
        && !(tc.name() == "java/lang/Throwable" && tm.name() == "fillInStackTrace")
        && arg_len <= 8
    {
        Some(try_fast)
    } else {
        None
    };
    let callee = if !is_object_init
        && intr.is_none()
        && !tm.is_native()
        && !tm.is_abstract()
        && !tm.is_scoped_memory_access()
        && !tm.access_flags().contains(MethodAccessFlags::SYNCHRONIZED)
    {
        vm.reg_vm_cache().get_or_lower(vm, &tc, &tm)
    } else {
        None
    };
    // Match `ReceiverCache::store`: never pin unloadable receiver or target classes (or a zero
    // receiver `type_id` on virtual/interface invokes) in a `OnceLock` monomorphic IC slot, so
    // `TypeTable` `type_id` recycling after class unloading can never alias a stale target.
    let can_cache_ic = !recv_is_unloadable
        && !tc.is_unloadable()
        && (!matches!(kind, InvokeOpKind::Virtual | InvokeOpKind::Interface) || recv_tid != 0);
    if can_cache_ic && let Some(cell) = cur_cached.call_ics.get(site_usize) {
        let callee_inline_ready = callee.as_ref().is_some_and(|c| {
            c.class.is_verified_ok() || !Thread::should_verify_class(vm, &c.class)
        });
        vm.reg_vm_cache().populate_ic_target(
            cur_cached,
            cell,
            recv_tid,
            tc.clone(),
            tm.clone(),
            intr,
            fast_intrinsic,
            callee.as_ref(),
            callee_inline_ready,
            is_object_init,
        );
    }
    RegInvokeMiss::Resolved(ResolvedRegInvoke {
        class: tc,
        method: tm,
        intrinsic: intr,
        fast_intrinsic,
        callee,
        is_object_init,
    })
}

fn push_bytes(buf: &mut [u8], pos: &mut usize, bytes: &[u8]) -> Option<()> {
    let end = pos.checked_add(bytes.len())?;
    buf.get_mut(*pos..end)?.copy_from_slice(bytes);
    *pos = end;
    Some(())
}

fn append_mirror_descriptor(
    gc: &GarbageCollector,
    registry: &ClassRegistry,
    mirror_href: HeapRef,
    buf: &mut [u8],
    pos: &mut usize,
) -> Option<()> {
    if mirror_href.is_null() {
        return None;
    }
    let cls = registry.class_by_identity(flat_fast::object_identity(gc, mirror_href))?;
    let name = cls.name();
    match name {
        "boolean" => push_bytes(buf, pos, b"Z"),
        "byte" => push_bytes(buf, pos, b"B"),
        "char" => push_bytes(buf, pos, b"C"),
        "short" => push_bytes(buf, pos, b"S"),
        "int" => push_bytes(buf, pos, b"I"),
        "long" => push_bytes(buf, pos, b"J"),
        "float" => push_bytes(buf, pos, b"F"),
        "double" => push_bytes(buf, pos, b"D"),
        "void" => push_bytes(buf, pos, b"V"),
        _ if name.starts_with('[') => push_bytes(buf, pos, name.as_bytes()),
        _ => {
            push_bytes(buf, pos, b"L")?;
            push_bytes(buf, pos, name.as_bytes())?;
            push_bytes(buf, pos, b";")
        }
    }
}

pub(super) fn read_member_descriptor_to_buf(
    gc: &GarbageCollector,
    registry: &ClassRegistry,
    member_href: HeapRef,
    buf: &mut [u8],
) -> Option<usize> {
    if let Some(FrameValue::Object(type_href)) =
        flat_fast::read_named_field_sync(gc, member_href, "type")
        && !type_href.is_null()
        && let Some(type_cls) = flat_fast::header_class_ref(gc, type_href)
    {
        let tname = type_cls.name();
        if tname == "java/lang/invoke/MethodType" {
            if let Some(FrameValue::Object(desc_href)) =
                flat_fast::read_named_field_sync(gc, type_href, "methodDescriptor")
                && !desc_href.is_null()
                && let Some(s) = flat_fast::read_ascii_string_to_buf(gc, desc_href, buf)
            {
                return Some(s.len());
            }
            let FrameValue::Object(rtype_href) =
                flat_fast::read_named_field_sync(gc, type_href, "rtype")?
            else {
                return None;
            };
            let mut pos = 0usize;
            push_bytes(buf, &mut pos, b"(")?;
            if let Some(FrameValue::Object(ptypes_href)) =
                flat_fast::read_named_field_sync(gc, type_href, "ptypes")
                && !ptypes_href.is_null()
            {
                let plen = flat_fast::array_length(gc, ptypes_href)?;
                for i in 0..plen {
                    let idx = i32::try_from(i).ok()?;
                    let FastArrayAccess::Ok(elem_href) =
                        flat_fast::read_ref_elem(gc, ptypes_href, idx)
                    else {
                        return None;
                    };
                    append_mirror_descriptor(gc, registry, elem_href, buf, &mut pos)?;
                }
            }
            push_bytes(buf, &mut pos, b")")?;
            append_mirror_descriptor(gc, registry, rtype_href, buf, &mut pos)?;
            return Some(pos);
        }
        if tname == "java/lang/String" {
            return flat_fast::read_ascii_string_to_buf(gc, type_href, buf).map(str::len);
        }
        if tname.starts_with('[') {
            let len = flat_fast::array_length(gc, type_href)?;
            if len == 0 {
                return None;
            }
            let FastArrayAccess::Ok(rtype_href) = flat_fast::read_ref_elem(gc, type_href, 0) else {
                return None;
            };
            let mut pos = 0usize;
            push_bytes(buf, &mut pos, b"(")?;
            if len == 2
                && let FastArrayAccess::Ok(second_href) = flat_fast::read_ref_elem(gc, type_href, 1)
                && !second_href.is_null()
                && flat_fast::header_class_ref(gc, second_href)
                    .is_some_and(|c| c.name().starts_with('['))
            {
                let plen = flat_fast::array_length(gc, second_href)?;
                for i in 0..plen {
                    let idx = i32::try_from(i).ok()?;
                    let FastArrayAccess::Ok(elem_href) =
                        flat_fast::read_ref_elem(gc, second_href, idx)
                    else {
                        return None;
                    };
                    append_mirror_descriptor(gc, registry, elem_href, buf, &mut pos)?;
                }
            } else {
                for i in 1..len {
                    let idx = i32::try_from(i).ok()?;
                    let FastArrayAccess::Ok(elem_href) =
                        flat_fast::read_ref_elem(gc, type_href, idx)
                    else {
                        return None;
                    };
                    append_mirror_descriptor(gc, registry, elem_href, buf, &mut pos)?;
                }
            }
            push_bytes(buf, &mut pos, b")")?;
            append_mirror_descriptor(gc, registry, rtype_href, buf, &mut pos)?;
            return Some(pos);
        }
    }
    if let Some(FrameValue::Object(desc_href)) =
        flat_fast::read_named_field_sync(gc, member_href, "descriptor")
        && !desc_href.is_null()
    {
        return flat_fast::read_ascii_string_to_buf(gc, desc_href, buf).map(str::len);
    }
    None
}

fn reg_args_match_method(
    regs: &[FrameValue],
    cur_base: usize,
    fwd_regs: &[u8],
    method: &Method,
) -> bool {
    let idx = if method.is_static() {
        0usize
    } else {
        let Some(&r) = fwd_regs.first() else {
            return false;
        };
        if !matches!(
            regs.get(cur_base + usize::from(r)),
            Some(FrameValue::Object(_))
        ) {
            return false;
        }
        1usize
    };
    let params = method.parameters();
    if fwd_regs.len() != idx + params.len() {
        return false;
    }
    for (&r, ft) in fwd_regs.iter().skip(idx).zip(params.iter()) {
        let Some(&fv) = regs.get(cur_base + usize::from(r)) else {
            return false;
        };
        let ok = match ft {
            FieldType::Base(BaseType::Long) => matches!(fv, FrameValue::Long(_)),
            FieldType::Base(BaseType::Float) => matches!(fv, FrameValue::Float(_)),
            FieldType::Base(BaseType::Double) => matches!(fv, FrameValue::Double(_)),
            FieldType::Base(_) => matches!(fv, FrameValue::Int(_)),
            FieldType::Object(_) | FieldType::Array(_) => matches!(fv, FrameValue::Object(_)),
        };
        if !ok {
            return false;
        }
    }
    true
}

/// Synchronously resolves a polymorphic `MethodHandle.invokeBasic` or `linkTo*` call site inside
/// the Register-VM so cold `java.lang.invoke` bootstrap chains execute in-loop without stack
/// materialization, `Vec<Value>` allocation, or async round-trips.
#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "synchronous in-loop MethodHandle invokeBasic/linkTo* fast path for Register-VM"
)]
pub(super) fn try_resolve_reg_poly_mh(
    vm: &VM,
    gc: &GarbageCollector,
    poly_kind: PolyMhKind,
    regs: &[FrameValue],
    cur_base: usize,
    arg_regs: &[u8],
    site_info: &RegCallSite,
    in_continuation: bool,
    is_interpreted: bool,
) -> Option<RegPolyMhAction> {
    if arg_regs.is_empty() || vm.is_debug_active() {
        return None;
    }
    let registry = ClassRegistry::for_vm(vm).ok()?;

    let mut special_caller_cls: Option<Arc<Class>> = None;
    let (member_href, arg_skip_first, arg_drop_last) = match poly_kind {
        PolyMhKind::InvokeBasic => {
            let FrameValue::Object(mh_href) =
                *regs.get(cur_base + usize::from(*arg_regs.first()?))?
            else {
                return None;
            };
            if mh_href.is_null() {
                return Some(RegPolyMhAction::NullPointer);
            }
            let mh_cls = flat_fast::header_class_ref(gc, mh_href)?;
            let cname = mh_cls.name();
            if matches!(
                cname,
                "java/lang/invoke/DirectMethodHandle"
                    | "java/lang/invoke/DirectMethodHandle$Special"
                    | "java/lang/invoke/DirectMethodHandle$EnsureInitialized"
            ) || (cname == "java/lang/invoke/DirectMethodHandle$Accessor" && arg_regs.len() == 2)
                || (cname == "java/lang/invoke/DirectMethodHandle$StaticAccessor"
                    && arg_regs.len() == 1)
            {
                if cname == "java/lang/invoke/DirectMethodHandle$Special" {
                    let FrameValue::Object(caller_href) =
                        flat_fast::read_named_field_sync(gc, mh_href, "caller")?
                    else {
                        return None;
                    };
                    if caller_href.is_null() {
                        return None;
                    }
                    let caller_cls =
                        registry.class_by_identity(flat_fast::object_identity(gc, caller_href))?;
                    // Interface `DirectMethodHandle$Special` requires `checkReceiver`
                    // (`NullPointerException` / `IncompatibleClassChangeError` per JVMS §4.10.1.2).
                    if caller_cls.is_interface() {
                        return None;
                    }
                    special_caller_cls = Some(caller_cls);
                }
                let FrameValue::Object(member_ref) =
                    flat_fast::read_named_field_sync(gc, mh_href, "member")?
                else {
                    return None;
                };
                if member_ref.is_null() {
                    return None;
                }
                (member_ref, true, false)
            } else if cname == "java/lang/invoke/DirectMethodHandle$Constructor" {
                return None;
            } else {
                let FrameValue::Object(form_href) =
                    flat_fast::read_named_field_sync(gc, mh_href, "form")?
                else {
                    return None;
                };
                if form_href.is_null() {
                    return None;
                }
                let FrameValue::Object(vmentry_href) =
                    flat_fast::read_named_field_sync(gc, form_href, "vmentry")?
                else {
                    return None;
                };
                if vmentry_href.is_null() {
                    return None;
                }
                (vmentry_href, false, false)
            }
        }
        PolyMhKind::LinkToStatic
        | PolyMhKind::LinkToSpecial
        | PolyMhKind::LinkToVirtual
        | PolyMhKind::LinkToInterface => {
            let FrameValue::Object(m_href) =
                *regs.get(cur_base + usize::from(*arg_regs.last()?))?
            else {
                return None;
            };
            if m_href.is_null() {
                return None;
            }
            (m_href, false, true)
        }
    };

    let fwd_start = usize::from(arg_skip_first);
    let fwd_end = arg_regs.len().checked_sub(usize::from(arg_drop_last))?;
    let fwd_regs = arg_regs.get(fwd_start..fwd_end)?;

    let FrameValue::Int(flags) = flat_fast::read_named_field_sync(gc, member_href, "flags")? else {
        return None;
    };
    let ref_kind_bits = (flags
        & (MemberNameFlags::REFERENCE_KIND_MASK.bits()
            << MemberNameFlags::REFERENCE_KIND_SHIFT.bits()))
        >> MemberNameFlags::REFERENCE_KIND_SHIFT.bits();
    let ref_kind = ReferenceKind::try_from(u8::try_from(ref_kind_bits).ok()?).ok()?;

    let FrameValue::Object(clazz_href) =
        flat_fast::read_named_field_sync(gc, member_href, "clazz")?
    else {
        return None;
    };
    if clazz_href.is_null() {
        return None;
    }
    let target_class = registry.class_by_identity(flat_fast::object_identity(gc, clazz_href))?;

    // Fast synchronous field getter reads (`GetField` / `GetStatic`) are only permitted for
    // `MethodHandle.invokeBasic` (`DirectMethodHandle$Accessor` / `$StaticAccessor`).
    if matches!(poly_kind, PolyMhKind::InvokeBasic)
        && matches!(ref_kind, ReferenceKind::GetField | ReferenceKind::GetStatic)
    {
        if !site_info.has_return {
            return None;
        }
        let FrameValue::Object(vmindex_href) =
            flat_fast::read_named_field_sync(gc, member_href, "vmindex")?
        else {
            return None;
        };
        let FrameValue::Long(slot_i64) =
            flat_fast::read_named_field_sync(gc, vmindex_href, "value")?
        else {
            return None;
        };
        let slot = usize::try_from(slot_i64).ok()?;
        if ref_kind == ReferenceKind::GetStatic {
            if !fwd_regs.is_empty() || !matches!(target_class.is_initialized(), Ok(true)) {
                return None;
            }
            let fv = match target_class.static_value(slot).ok()? {
                Value::Int(i) => FrameValue::Int(i),
                Value::Long(l) => FrameValue::Long(l),
                Value::Float(f) => FrameValue::Float(f),
                Value::Double(d) => FrameValue::Double(d),
                Value::Object(None) => FrameValue::Object(HeapRef::NULL),
                Value::Object(Some(obj)) => FrameValue::Object(obj.heap_ref()),
                _ => return None,
            };
            if !site_info.return_kind.matches_frame_value(fv) {
                return None;
            }
            return Some(RegPolyMhAction::Immediate(fv));
        }
        if fwd_regs.len() != 1 {
            return None;
        }
        let FrameValue::Object(recv_href) =
            *regs.get(cur_base + usize::from(*fwd_regs.first()?))?
        else {
            return None;
        };
        if recv_href.is_null() {
            return Some(RegPolyMhAction::NullPointer);
        }
        let recv_cls = flat_fast::header_class_ref(gc, recv_href)?;
        if target_class.is_array()
            || !flat_fast::is_non_array_assignable_sync(&target_class, recv_cls)
        {
            return None;
        }
        let field_slot = recv_cls
            .instance_layout()
            .ok()?
            .slot_for_byte_offset(slot)?;
        let fv = flat_fast::read_slot_field_sync(gc, recv_href, field_slot)?;
        if !site_info.return_kind.matches_frame_value(fv) {
            return None;
        }
        return Some(RegPolyMhAction::Immediate(fv));
    }

    // Validate `(poly_kind, ref_kind)` and derive the effective dispatch semantics matching
    // `MethodHandle.linkTo*` / `invokeBasic` (notably `linkToSpecial` accepts `MemberName`s
    // flagged `InvokeSpecial`, `InvokeVirtual`, or `InvokeInterface` and always performs
    // non-virtual special dispatch).
    let dispatch_kind = match (poly_kind, ref_kind) {
        (
            PolyMhKind::InvokeBasic,
            ReferenceKind::InvokeStatic
            | ReferenceKind::InvokeSpecial
            | ReferenceKind::InvokeVirtual
            | ReferenceKind::InvokeInterface,
        ) => {
            if special_caller_cls.is_some() {
                if matches!(ref_kind, ReferenceKind::InvokeStatic) {
                    return None;
                }
                ReferenceKind::InvokeSpecial
            } else {
                ref_kind
            }
        }
        (PolyMhKind::LinkToStatic, ReferenceKind::InvokeStatic) => ReferenceKind::InvokeStatic,
        (
            PolyMhKind::LinkToSpecial,
            ReferenceKind::InvokeSpecial
            | ReferenceKind::InvokeVirtual
            | ReferenceKind::InvokeInterface,
        ) => ReferenceKind::InvokeSpecial,
        (
            PolyMhKind::LinkToVirtual,
            ReferenceKind::InvokeVirtual | ReferenceKind::InvokeInterface,
        ) => ReferenceKind::InvokeVirtual,
        (PolyMhKind::LinkToInterface, ReferenceKind::InvokeInterface) => {
            ReferenceKind::InvokeInterface
        }
        _ => return None,
    };

    let FrameValue::Object(name_href) = flat_fast::read_named_field_sync(gc, member_href, "name")?
    else {
        return None;
    };
    let mut name_buf = [0u8; 128];
    let member_name = flat_fast::read_ascii_string_to_buf(gc, name_href, &mut name_buf)?;
    if member_name.starts_with("interpret_") {
        return None;
    }

    let mut desc_buf = [0u8; 384];
    let desc_len = read_member_descriptor_to_buf(gc, &registry, member_href, &mut desc_buf)?;
    let member_desc = std::str::from_utf8(desc_buf.get(..desc_len)?).ok()?;

    let resolved_target = match dispatch_kind {
        ReferenceKind::InvokeStatic => {
            if !matches!(target_class.is_initialized(), Ok(true)) {
                return None;
            }
            let t = target_class.resolve_method(member_name, member_desc).ok()?;
            if !t.method.is_static() {
                return None;
            }
            t
        }
        ReferenceKind::InvokeSpecial => {
            let FrameValue::Object(recv_href) =
                *regs.get(cur_base + usize::from(*fwd_regs.first()?))?
            else {
                return None;
            };
            if recv_href.is_null() {
                return Some(RegPolyMhAction::NullPointer);
            }
            let recv_cls = flat_fast::header_class_ref(gc, recv_href)?;
            if target_class.is_array()
                || !flat_fast::is_non_array_assignable_sync(&target_class, recv_cls)
            {
                return None;
            }
            if let Some(caller_cls) = &special_caller_cls
                && !flat_fast::is_non_array_assignable_sync(caller_cls, recv_cls)
            {
                return None;
            }
            let sym = target_class.resolve_method(member_name, member_desc).ok()?;
            let selected = target_class
                .select_special_method(&target_class, &sym)
                .ok()?;
            if selected.method.is_static() {
                return None;
            }
            selected
        }
        ReferenceKind::InvokeVirtual | ReferenceKind::InvokeInterface => {
            if dispatch_kind == ReferenceKind::InvokeInterface && !target_class.is_interface() {
                return None;
            }
            let FrameValue::Object(recv_href) =
                *regs.get(cur_base + usize::from(*fwd_regs.first()?))?
            else {
                return None;
            };
            if recv_href.is_null() {
                return Some(RegPolyMhAction::NullPointer);
            }
            let recv_cls = flat_fast::header_class_arc(gc, recv_href)?;
            if target_class.is_array()
                || !flat_fast::is_non_array_assignable_sync(&target_class, &recv_cls)
            {
                return None;
            }
            let sym = if dispatch_kind == ReferenceKind::InvokeInterface {
                target_class
                    .resolve_interface_method(member_name, member_desc)
                    .ok()?
            } else {
                target_class.resolve_method(member_name, member_desc).ok()?
            };
            let selected = recv_cls.select_concrete_method(&sym).ok()?;
            if dispatch_kind == ReferenceKind::InvokeInterface
                && !selected.method.is_public()
                && !selected.method.is_private()
            {
                return None;
            }
            selected
        }
        _ => return None,
    };

    let tc = resolved_target.declaring_class;
    let tm = resolved_target.method;
    if tm.is_native()
        || tm.is_abstract()
        || tm.is_scoped_memory_access()
        || tm.access_flags().contains(MethodAccessFlags::SYNCHRONIZED)
        || site_info.has_return != tm.return_type().is_some()
        || crate::reg_vm::ir::RegReturnKind::from_opt_field_type(tm.return_type())
            != site_info.return_kind
    {
        return None;
    }
    if !tc.is_verified_ok() && Thread::should_verify_class(vm, &tc) {
        return None;
    }
    if vm
        .method_registry()
        .bind(tc.name(), &tm)
        .ok()
        .is_none_or(|b| b.is_some())
    {
        return None;
    }
    if !reg_args_match_method(regs, cur_base, fwd_regs, &tm) {
        return None;
    }
    let callee = vm.reg_vm_cache().get_or_lower(vm, &tc, &tm)?;
    if callee.program.param_local_slots.len() != fwd_regs.len()
        || !can_inline_call_in_reg_vm(vm, &callee, in_continuation, !is_interpreted)
    {
        return None;
    }
    Some(RegPolyMhAction::PushFrame {
        class: tc,
        method: tm,
        callee,
        arg_skip_first,
        arg_drop_last,
    })
}

/// Cold path for `RegOp::Fallback` (explicit `athrow` and async/rare bytecode exits).
#[cold]
#[inline(never)]
pub(super) fn exec_fallback(
    thread: &Thread,
    vm: &VM,
    stack: &mut JavaStack,
    pc: usize,
    cur_base: usize,
    jvm_idx: u32,
) -> Result<RegBatchOutcome> {
    let (ins, top_slot) = {
        let frame = stack.reg_window.frames.last().ok_or_else(|| {
            InternalError("Register VM frame stack unexpectedly empty".to_owned())
        })?;
        let ins = frame.cached.method.code().get(jvm_idx as usize).cloned();
        let top_slot = frame.cached.program.sync_slots_at(pc).last().copied();
        (ins, top_slot)
    };
    let Some(ins) = ins else {
        materialize_to_java_stack(thread, vm, stack, pc, 0)?;
        return Ok(RegBatchOutcome::Exit(BatchExit::Fault(InternalError(
            format!("Missing fallback JVM op at {jvm_idx}"),
        ))));
    };
    if matches!(ins, Instruction::Athrow) {
        // `athrow` pops the throwable from the operand stack before throwing!
        let exc_href = match top_slot {
            Some(SyncSlot::Reg(r)) => {
                let Some(&fv) = stack.reg_window.regs.get(cur_base + usize::from(r)) else {
                    materialize_to_java_stack(thread, vm, stack, pc, 0)?;
                    return Ok(RegBatchOutcome::Exit(BatchExit::Fault(InternalError(
                        format!("Register index out of bounds: {r}"),
                    ))));
                };
                match expect_obj(fv) {
                    Ok(href) => href,
                    Err(err) => {
                        materialize_to_java_stack(thread, vm, stack, pc, 0)?;
                        return Ok(RegBatchOutcome::Exit(BatchExit::Fault(err)));
                    }
                }
            }
            Some(SyncSlot::ConstI32(v)) => match expect_obj(FrameValue::Int(v)) {
                Ok(href) => href,
                Err(err) => {
                    materialize_to_java_stack(thread, vm, stack, pc, 0)?;
                    return Ok(RegBatchOutcome::Exit(BatchExit::Fault(err)));
                }
            },
            None => HeapRef::NULL,
        };
        materialize_to_java_stack(thread, vm, stack, pc, 1)?;
        if exc_href.is_null() {
            return Ok(RegBatchOutcome::Exit(BatchExit::Fault(
                NullPointerException(None).into(),
            )));
        }
        let gc = vm.garbage_collector();
        let Some(obj) = ristretto_classloader::GcObject::from_heap_ref_rooted(gc, exc_href) else {
            return Ok(RegBatchOutcome::Exit(BatchExit::Fault(
                NullPointerException(None).into(),
            )));
        };
        return Ok(RegBatchOutcome::Exit(BatchExit::Fault(
            crate::Error::Throwable(Value::Object(Some(obj))),
        )));
    }
    materialize_to_java_stack(thread, vm, stack, pc, 0)?;
    Ok(RegBatchOutcome::Exit(BatchExit::Async(ins)))
}

/// Outcome of the cold Register-VM invoke miss / polymorphic `MethodHandle` handler.
pub(super) enum ColdInvokeOutcome {
    /// Advance caller `pc += 1` (e.g. `Object.<init>`, `FastIntrinsic`, or immediate `PolyMh`).
    NextPc,
    /// Pushed a callee frame onto `stack.reg_window.frames`; switch to `(callee_base, pc = 0)`.
    PushedFrame { callee_base: usize },
    /// Exit the Register-VM batch with `outcome` (boxed to keep `execute_reg_batch_inner`'s stack
    /// frame compact).
    Exit(Box<RegBatchOutcome>),
}

/// Cold boundary handler for a monomorphic IC hit that cannot stay in the Register-VM loop
/// (non-fast `Sync` intrinsic, `SyncFast` fallback, synchronized/native method, or compiled JIT).
#[cold]
#[inline(never)]
#[expect(
    clippy::too_many_arguments,
    reason = "cold IC-hit slow boundary keeps sync-intrinsic and MethodCall setup out of execute_reg_batch_inner"
)]
pub(super) fn exec_ic_hit_cold(
    thread: &Thread,
    vm: &VM,
    stack: &mut JavaStack,
    pc: usize,
    arg_len: usize,
    caller_has_return: bool,
    in_continuation: bool,
    target_class: Arc<Class>,
    target_method: Arc<Method>,
    intrinsic: Option<BoundIntrinsic>,
) -> Result<RegBatchOutcome> {
    if let Some(BoundIntrinsic::Builtin(
        IntrinsicMethod::Sync(func) | IntrinsicMethod::SyncFast { fallback: func, .. },
    )) = intrinsic
        && !in_continuation
        && !target_method
            .access_flags()
            .contains(MethodAccessFlags::SYNCHRONIZED)
        && !target_method.is_scoped_memory_access()
    {
        materialize_to_java_stack(thread, vm, stack, pc, 0)?;
        let params = if arg_len == 0 {
            crate::Parameters::default()
        } else {
            let Some(state) = stack.entries.last_mut().and_then(|e| e.state.as_mut()) else {
                return Err(InternalError(
                    "Missing frame state after reg_vm sync materialization".to_owned(),
                ));
            };
            match state.stack.drain_values(arg_len) {
                Ok(drained) => drained.collect(),
                Err(err) => return Ok(RegBatchOutcome::Exit(BatchExit::Fault(err))),
            }
        };
        return Ok(RegBatchOutcome::InlineSyncIntrinsic {
            func,
            params,
            has_return_type: caller_has_return,
            class: target_class,
            method: target_method,
        });
    }
    materialize_to_java_stack(thread, vm, stack, pc, 0)?;
    Ok(RegBatchOutcome::Exit(BatchExit::Complete(
        ExecutionResult::Call(MethodCall {
            class: target_class,
            method: target_method,
            intrinsic: IntrinsicBinding::Resolved(intrinsic),
            parameters: CallParameters::Stack(arg_len),
            has_return_type: caller_has_return,
        }),
    )))
}

/// Cold IC-miss and polymorphic `MethodHandle` invoke handler kept out-of-line from
/// `execute_reg_batch_inner` to preserve hot-loop I-cache footprint and register allocation.
#[cold]
#[inline(never)]
#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    clippy::fn_params_excessive_bools,
    reason = "cold IC-miss and polymorphic MethodHandle dispatch kept out of execute_reg_batch_inner hot loop"
)]
pub(super) fn exec_invoke_miss_cold(
    thread: &Thread,
    vm: &VM,
    gc: &Arc<GarbageCollector>,
    stack: &mut JavaStack,
    pc: usize,
    cur_base: usize,
    kind: InvokeOpKind,
    cp: u16,
    site_usize: usize,
    recv_tid: u32,
    recv_href_opt: Option<HeapRef>,
    ticks_remaining: &mut usize,
    cached_thread_arc: &mut Option<Arc<Thread>>,
    in_continuation: bool,
    is_interpreted: bool,
    track_jit: bool,
    finalization_enabled: bool,
) -> Result<ColdInvokeOutcome> {
    let cur_cached = Arc::clone(
        &stack
            .reg_window
            .frames
            .last()
            .ok_or_else(|| InternalError("Register VM frame stack unexpectedly empty".to_owned()))?
            .cached,
    );
    let cur_prog = &cur_cached.program;
    let Some(site_info) = cur_prog.call_sites.get(site_usize) else {
        materialize_to_java_stack(thread, vm, stack, pc, 0)?;
        return Ok(ColdInvokeOutcome::Exit(Box::new(RegBatchOutcome::Exit(
            BatchExit::Fault(InternalError("Invalid Register-VM call site".to_owned())),
        ))));
    };
    let arg_start = site_info.arg_start as usize;
    let arg_len = usize::from(site_info.arg_len);
    let caller_arg_len = site_info.arg_len;
    let caller_dst = site_info.dst;
    let caller_has_return = site_info.has_return;
    let Some(arg_regs) = cur_prog.call_arg_regs.get(arg_start..arg_start + arg_len) else {
        materialize_to_java_stack(thread, vm, stack, pc, 0)?;
        return Ok(ColdInvokeOutcome::Exit(Box::new(RegBatchOutcome::Exit(
            BatchExit::Fault(InternalError("Invalid call argument slice".to_owned())),
        ))));
    };

    let ResolvedRegInvoke {
        class: target_class,
        method: target_method,
        intrinsic,
        fast_intrinsic,
        callee: prelowered_callee,
        is_object_init,
    } = match resolve_invoke_ic_miss(
        vm,
        gc,
        &cur_cached,
        kind,
        cp,
        site_usize,
        arg_len,
        recv_tid,
        recv_href_opt,
    ) {
        RegInvokeMiss::Resolved(resolved) => resolved,
        RegInvokeMiss::PolymorphicMh(poly_kind) => {
            if let Some(action) = try_resolve_reg_poly_mh(
                vm,
                gc,
                poly_kind,
                &stack.reg_window.regs,
                cur_base,
                arg_regs,
                site_info,
                in_continuation,
                is_interpreted,
            ) {
                match action {
                    RegPolyMhAction::NullPointer => {
                        materialize_to_java_stack(thread, vm, stack, pc, 0)?;
                        return Ok(ColdInvokeOutcome::Exit(Box::new(RegBatchOutcome::Exit(
                            BatchExit::Fault(NullPointerException(None).into()),
                        ))));
                    }
                    RegPolyMhAction::Immediate(ret_fv) => {
                        if let Some(dst) = caller_dst
                            && let Some(slot) =
                                stack.reg_window.regs.get_mut(cur_base + usize::from(dst))
                        {
                            *slot = ret_fv;
                        }
                        return Ok(ColdInvokeOutcome::NextPc);
                    }
                    RegPolyMhAction::PushFrame {
                        class: target_class,
                        method: target_method,
                        callee: callee_cached,
                        arg_skip_first,
                        arg_drop_last,
                    } => {
                        *ticks_remaining = ticks_remaining.saturating_sub(1);
                        if *ticks_remaining == 0 {
                            materialize_to_java_stack(thread, vm, stack, pc, 0)?;
                            return Ok(ColdInvokeOutcome::Exit(Box::new(RegBatchOutcome::Exit(
                                BatchExit::Yield,
                            ))));
                        }
                        if thread.has_thread_control_event()
                            || thread
                                .gc_context()
                                .is_some_and(ristretto_gc::ExecutionContext::safepoint_requested)
                        {
                            materialize_to_java_stack(thread, vm, stack, pc, 0)?;
                            return Ok(ColdInvokeOutcome::Exit(Box::new(RegBatchOutcome::Exit(
                                BatchExit::Complete(ExecutionResult::Continue),
                            ))));
                        }
                        let callee_slots = callee_cached.stack_slots;
                        let new_used = match stack.checked_used_slots(
                            callee_slots,
                            &target_class,
                            &target_method,
                        ) {
                            Ok(u) => u,
                            Err(err) => {
                                materialize_to_java_stack(thread, vm, stack, pc, 0)?;
                                return Ok(ColdInvokeOutcome::Exit(Box::new(
                                    RegBatchOutcome::Exit(BatchExit::Fault(err)),
                                )));
                            }
                        };
                        stack.used_slots = new_used;
                        let fwd_start = usize::from(arg_skip_first);
                        let fwd_end = arg_len.saturating_sub(usize::from(arg_drop_last));
                        let fwd_regs = arg_regs.get(fwd_start..fwd_end).unwrap_or(&[]);
                        let callee_base = stack.reg_window.regs.len();
                        let callee_num_regs = usize::from(callee_cached.program.num_regs);
                        stack
                            .reg_window
                            .regs
                            .resize(callee_base + callee_num_regs, FrameValue::Unused);
                        let regs_slice = stack.reg_window.regs.as_mut_slice();
                        for (&src_r, &dst_local) in fwd_regs
                            .iter()
                            .zip(callee_cached.program.param_local_slots.iter())
                        {
                            let v = regs_slice
                                .get(cur_base + usize::from(src_r))
                                .copied()
                                .unwrap_or(FrameValue::Unused);
                            if let Some(dst_slot) =
                                regs_slice.get_mut(callee_base + usize::from(dst_local))
                            {
                                *dst_slot = v;
                            }
                        }
                        if let Some(caller) = stack.reg_window.frames.last_mut() {
                            caller.pc = pc;
                            caller.pending_call_args = caller_arg_len;
                        }
                        stack.reg_window.frames.push(RegFrameEntry {
                            cached: callee_cached,
                            reg_base: callee_base,
                            pc: 0,
                            pending_call_args: 0,
                            caller_ret_dst: caller_dst,
                            has_return_type: caller_has_return,
                            slots: callee_slots,
                        });
                        return Ok(ColdInvokeOutcome::PushedFrame { callee_base });
                    }
                }
            }
            return Ok(ColdInvokeOutcome::Exit(Box::new(super::exit_async_cold(
                thread, vm, stack, pc,
            )?)));
        }
        RegInvokeMiss::ExitAsync => {
            return Ok(ColdInvokeOutcome::Exit(Box::new(super::exit_async_cold(
                thread, vm, stack, pc,
            )?)));
        }
    };

    #[cfg(feature = "execution-profile")]
    let _ = (is_object_init, finalization_enabled);
    #[cfg(not(feature = "execution-profile"))]
    if is_object_init
        && !in_continuation
        && let Some(recv_href) = recv_href_opt
        && (!finalization_enabled
            || flat_fast::header_class_ref(gc, recv_href).and_then(Class::has_finalizer_fast)
                == Some(false))
    {
        return Ok(ColdInvokeOutcome::NextPc);
    }

    // Fast Path 1 (IC miss): Zero-refcount borrowed `SyncFast` / `AsyncFast` intrinsic!
    if let Some(try_fast) = fast_intrinsic
        && let Some(thread_arc) = {
            if cached_thread_arc.is_none() {
                *cached_thread_arc = thread.weak_self().upgrade();
            }
            cached_thread_arc.as_ref()
        }
    {
        let regs = stack.reg_window.regs.as_mut_slice();
        let mut arg_vals = [FrameValue::Unused; 8];
        for (slot, &r) in arg_vals.iter_mut().zip(arg_regs.iter()) {
            *slot = *regs
                .get(cur_base + usize::from(r))
                .unwrap_or(&FrameValue::Unused);
        }
        let slice = arg_vals.get(..arg_len).unwrap_or(&[]);
        match flat_fast::try_call_fast_intrinsic_raw(gc, thread_arc, try_fast, slice) {
            Ok(Some(ret_fv)) => {
                #[cfg(feature = "execution-profile")]
                vm.execution_recorder
                    .intrinsic(&target_class, &target_method);
                if let Some(dst) = caller_dst
                    && let Some(slot) = regs.get_mut(cur_base + usize::from(dst))
                {
                    *slot = ret_fv;
                }
                return Ok(ColdInvokeOutcome::NextPc);
            }
            Ok(None) => {}
            Err(err) => {
                materialize_to_java_stack(thread, vm, stack, pc, 0)?;
                return Ok(ColdInvokeOutcome::Exit(Box::new(RegBatchOutcome::Exit(
                    BatchExit::Fault(err),
                ))));
            }
        }
    }

    // Fast Path 2 (IC miss): Synchronous in-loop Java-to-Java Register-VM frame push!
    if intrinsic.is_none()
        && let Some(callee_cached) = prelowered_callee
        && can_inline_call_in_reg_vm(vm, &callee_cached, in_continuation, track_jit)
        && callee_cached.program.param_local_slots.len() == arg_len
    {
        *ticks_remaining = ticks_remaining.saturating_sub(1);
        if *ticks_remaining == 0 {
            materialize_to_java_stack(thread, vm, stack, pc, 0)?;
            return Ok(ColdInvokeOutcome::Exit(Box::new(RegBatchOutcome::Exit(
                BatchExit::Yield,
            ))));
        }
        if thread.has_thread_control_event()
            || thread
                .gc_context()
                .is_some_and(ristretto_gc::ExecutionContext::safepoint_requested)
        {
            materialize_to_java_stack(thread, vm, stack, pc, 0)?;
            return Ok(ColdInvokeOutcome::Exit(Box::new(RegBatchOutcome::Exit(
                BatchExit::Complete(ExecutionResult::Continue),
            ))));
        }

        let callee_slots = callee_cached.stack_slots;
        let new_used = match stack.checked_used_slots(callee_slots, &target_class, &target_method) {
            Ok(u) => u,
            Err(err) => {
                materialize_to_java_stack(thread, vm, stack, pc, 0)?;
                return Ok(ColdInvokeOutcome::Exit(Box::new(RegBatchOutcome::Exit(
                    BatchExit::Fault(err),
                ))));
            }
        };
        stack.used_slots = new_used;

        let callee_base = stack.reg_window.regs.len();
        let callee_num_regs = usize::from(callee_cached.program.num_regs);
        stack
            .reg_window
            .regs
            .resize(callee_base + callee_num_regs, FrameValue::Unused);
        let regs_slice = stack.reg_window.regs.as_mut_slice();
        for (&src_r, &dst_local) in arg_regs
            .iter()
            .zip(callee_cached.program.param_local_slots.iter())
        {
            let v = regs_slice
                .get(cur_base + usize::from(src_r))
                .copied()
                .unwrap_or(FrameValue::Unused);
            if let Some(dst_slot) = regs_slice.get_mut(callee_base + usize::from(dst_local)) {
                *dst_slot = v;
            }
        }

        if let Some(caller) = stack.reg_window.frames.last_mut() {
            caller.pc = pc;
            caller.pending_call_args = caller_arg_len;
        }
        stack.reg_window.frames.push(RegFrameEntry {
            cached: callee_cached,
            reg_base: callee_base,
            pc: 0,
            pending_call_args: 0,
            caller_ret_dst: caller_dst,
            has_return_type: caller_has_return,
            slots: callee_slots,
        });
        return Ok(ColdInvokeOutcome::PushedFrame { callee_base });
    }

    Ok(ColdInvokeOutcome::Exit(Box::new(exec_ic_hit_cold(
        thread,
        vm,
        stack,
        pc,
        arg_len,
        caller_has_return,
        in_continuation,
        target_class,
        target_method,
        intrinsic,
    )?)))
}
