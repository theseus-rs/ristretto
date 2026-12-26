//! Value extraction, narrowing, inline-call eligibility, stack materialization, and cold
//! execution helpers for the Register-Based Bytecode VM.

use super::super::ir::{InvokeOpKind, RegCallSite, RegProgram, ReturnNarrow, SyncSlot};
use super::super::{CachedRegMethod, RegCallIcTarget, RegFrameEntry};
use super::RegBatchOutcome;
use crate::Error::{InternalError, InvalidOperand};
use crate::JavaError::NullPointerException;
use crate::flat_fast;
use crate::frame::BatchExit;
use crate::intrinsic_methods::BoundIntrinsic;
use crate::local_variables::FrameValue;
use crate::method_ref_cache::InvokeKind;
use crate::thread::{JavaStack, Thread};
use crate::{Result, VM};
use ristretto_classfile::attributes::Instruction;
use ristretto_classfile::{BaseType, FieldType, MethodAccessFlags, ReferenceKind};
use ristretto_classloader::{Class, FastArrayAccess, Method, Value};
use ristretto_gc::{GarbageCollector, HeapRef};
use ristretto_intrinsics::java::lang::invoke::methodhandlenatives::MemberNameFlags;
use ristretto_types::ClassRegistry;
use std::sync::Arc;

/// Resolved call target returned by [`resolve_invoke_ic_miss`].
pub(super) struct ResolvedRegInvoke {
    pub(super) class: Arc<Class>,
    pub(super) method: Arc<Method>,
    pub(super) intrinsic: Option<BoundIntrinsic>,
    pub(super) callee: Option<Arc<CachedRegMethod>>,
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

/// Checks if `target_method` is eligible to be pushed directly onto the in-loop Register-VM stack
/// without leaving `run_sync_interpreter`.
#[inline]
#[expect(
    clippy::too_many_lines,
    reason = "evaluates Register-VM inline eligibility, JIT handoff thresholds, and background Tier-1 enqueue"
)]
pub(super) fn can_inline_call_in_reg_vm(
    vm: &VM,
    class: &Arc<Class>,
    method: &Arc<Method>,
    in_continuation: bool,
    is_interpreted: bool,
    program: &RegProgram,
) -> bool {
    if method.is_native()
        || method.is_abstract()
        || method.is_scoped_memory_access()
        || method
            .access_flags()
            .contains(MethodAccessFlags::SYNCHRONIZED)
    {
        return false;
    }
    if !is_interpreted && !in_continuation {
        // In Native JIT mode, respect tiered JIT compilation triggers:
        // - If already JIT-compiled, exit so JIT executes it!
        // - If non-JDK with a loop (or `-Xbatch`), or past threshold, exit so JIT compiles it!
        #[cfg(any(
            target_family = "wasm",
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
        if let Some(compiler) = vm.compiler() {
            if compiler.is_bootstrapping() {
                return true;
            }
            let cname = class.name();
            if cname == "jdk/internal/vm/vector/VectorSupport" {
                return false;
            }
            let is_jdk = cname.starts_with("java/")
                || cname.starts_with("javax/")
                || cname.starts_with("jdk/")
                || cname.starts_with("sun/")
                || cname.starts_with("com/sun/");
            let batch = vm.configuration().batch_compilation();

            // On native with tiered batch compilation, executing a straight-line (loop-free)
            // method (`<= 384` bytecode instructions) inline inside `reg_vm` (~100-500 ns) is
            // far cheaper than exiting `reg_vm` -> `materialize_to_java_stack` -> `Thread::execute`
            // -> `execute_fast` -> `init_reg_batch` (~8-10 us). Skip the per-call `fast_cache`
            // DashMap lookup altogether and enqueue background Tier-1 compilation in place once
            // hot so compiled JIT callers still get `CallIc::DIRECT_FAST`.
            #[cfg(not(target_family = "wasm"))]
            if batch && !program.has_loop && method.code().len() <= 384 {
                let threshold = if is_jdk { 64 } else { 16 };
                let cur = program
                    .profile
                    .invocations
                    .load(std::sync::atomic::Ordering::Relaxed);
                let prev = if cur <= threshold {
                    program
                        .profile
                        .invocations
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                } else {
                    cur
                };
                if prev.saturating_add(1) == threshold {
                    compiler.enqueue_tier1_background(vm, class, method);
                }
                if method.code().len() <= 64 || prev < threshold {
                    return true;
                }
                return compiler.fast_cache_state(class, method) != Some(true);
            }

            if let Some(is_compiled) = compiler.fast_cache_state(class, method) {
                if !is_compiled {
                    return true;
                }
                // Executing a tiny straight-line method (<= 48 instructions), or a tiny guarded
                // loop (<= 24 instructions) whose loop has taken zero backedges (e.g.,
                // `ReferencedKeyMap.removeStaleReferences` with an empty reference queue), inline
                // inside the register VM (~50-100 ns) avoids the much heavier `reg_vm ->
                // Thread::execute -> execute_fast` stack-materialization boundary (~1.2-5 us).
                if (!program.has_loop && method.code().len() <= 48)
                    || (method.code().len() <= 24
                        && program
                            .profile
                            .backedges
                            .load(std::sync::atomic::Ordering::Relaxed)
                            == 0)
                {
                    return true;
                }
                return false;
            }
            if !is_jdk && method.name() != "<clinit>" && (!batch || program.has_loop) {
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
                if program.has_loop { 32 } else { 128 }
            } else {
                16
            };
            let prev = program
                .profile
                .invocations
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if prev.saturating_add(1) >= threshold {
                #[cfg(not(target_family = "wasm"))]
                if batch && is_jdk {
                    if prev.saturating_add(1) == threshold {
                        compiler.enqueue_tier1_background(vm, class, method);
                    }
                    // Keep running in `reg_vm` while the background worker compiles the method
                    // instead of exiting on every call before `fast_cache` is populated.
                    return true;
                }
                return compiler.should_stay_in_reg_vm_on_warm_call(method);
            }
        }
        #[cfg(not(any(
            target_family = "wasm",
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
            let _ = (vm, class, program);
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
            state.stack.reset(frame_entry.method.max_stack());
            state.locals.overwrite_from_frame_slice(locals_slice);
            state.stack.overwrite_from_frame_slice(&tmp_stack);
            let frame =
                stack.take_frame(thread.weak_self(), &frame_entry.class, &frame_entry.method);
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
/// its locals and operand stack, returning `(root_cached, start_pc)` on success.
pub(super) fn init_reg_batch(
    vm: &VM,
    stack: &mut JavaStack,
) -> Option<(Arc<CachedRegMethod>, usize)> {
    let reg_cache = vm.reg_vm_cache();
    let (root_class, root_method, root_cached, start_pc) = {
        let entry = stack.entries.last()?;
        let state = entry.state.as_ref()?;
        if !state.stack.is_unpinned_sync() {
            return None;
        }
        let cached = reg_cache.get_or_lower(vm, entry.frame.class(), entry.frame.method())?;
        let cur_jvm_idx = entry.frame.instruction_index_raw();
        let cur_sp = state.stack.as_frame_slice().len();
        let start_pc = cached.program.entry_pc(cur_jvm_idx, cur_sp)?;
        (
            entry.frame.class().clone(),
            entry.frame.method().clone(),
            cached,
            start_pc,
        )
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
        class: root_class,
        method: root_method,
        cached: Arc::clone(&root_cached),
        reg_base: 0,
        pc: start_pc,
        pending_call_args: 0,
        caller_ret_dst: None,
        has_return_type: false,
        slots: 0,
    });
    Some((root_cached, start_pc))
}

/// Cold path for a Register-VM call-site inline-cache miss: resolves the cached method reference,
/// lazily lowers eligible ordinary Java callees, and populates the per-site monomorphic IC.
#[cold]
#[inline(never)]
pub(super) fn resolve_invoke_ic_miss(
    vm: &VM,
    cur_cached: &CachedRegMethod,
    kind: InvokeOpKind,
    cp: u16,
    site_usize: usize,
    recv_cls_opt: Option<&Class>,
) -> RegInvokeMiss {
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
        InvokeOpKind::Special => resolved
            .special_target_fast()
            .map(|t| (t.class.clone(), t.method.clone(), t.intrinsic)),
        InvokeOpKind::Virtual if resolved.method.is_private() && !resolved.has_call_site_type() => {
            // Per JVMS §6.5 `invokevirtual` (Java 11+ JEP 181 nestmates), private virtual targets
            // bind directly to the resolved method without dynamic dispatch (and
            // `select_virtual_target` does not populate `resolved.dispatch` for them).
            Some((
                resolved.declaring_class.clone(),
                resolved.method.clone(),
                resolved.intrinsic,
            ))
        }
        InvokeOpKind::Virtual | InvokeOpKind::Interface => recv_cls_opt
            .and_then(|recv_cls| resolved.dispatch.get_by_ref(recv_cls))
            .map(|t| (t.class.clone(), t.method.clone(), t.intrinsic)),
    };
    let Some((tc, tm, intr)) = target else {
        return RegInvokeMiss::ExitAsync;
    };
    let callee = if intr.is_none()
        && !tm.is_native()
        && !tm.is_abstract()
        && !tm.is_scoped_memory_access()
        && !tm.access_flags().contains(MethodAccessFlags::SYNCHRONIZED)
    {
        vm.reg_vm_cache().get_or_lower(vm, &tc, &tm)
    } else {
        None
    };
    let recv_cls_ptr = recv_cls_opt.map_or(0usize, |c| std::ptr::from_ref(c) as usize);
    if let Some(cell) = cur_cached.call_ics.get(site_usize) {
        let _ = cell.set(RegCallIcTarget {
            receiver_class_ptr: recv_cls_ptr,
            target_class: tc.clone(),
            target_method: tm.clone(),
            intrinsic: intr,
            callee: callee.clone(),
        });
    }
    RegInvokeMiss::Resolved(ResolvedRegInvoke {
        class: tc,
        method: tm,
        intrinsic: intr,
        callee,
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
    if vm.configuration().verify_mode() == crate::VerifyMode::All && !tc.is_verified() {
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
        || !can_inline_call_in_reg_vm(
            vm,
            &tc,
            &tm,
            in_continuation,
            is_interpreted,
            &callee.program,
        )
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
    let (ins, top_reg) = {
        let frame = stack.reg_window.frames.last().ok_or_else(|| {
            InternalError("Register VM frame stack unexpectedly empty".to_owned())
        })?;
        let ins = frame
            .method
            .code()
            .get(jvm_idx as usize)
            .cloned()
            .ok_or_else(|| InternalError(format!("Missing fallback JVM op at {jvm_idx}")))?;
        let top_reg = frame
            .cached
            .program
            .sync_slots_at(pc)
            .last()
            .copied()
            .and_then(|s| match s {
                SyncSlot::Reg(r) => Some(r),
                SyncSlot::ConstI32(_) => None,
            });
        (ins, top_reg)
    };
    if matches!(ins, Instruction::Athrow) {
        // `athrow` pops the throwable from the operand stack before throwing!
        let exc_href = match top_reg {
            Some(r) => {
                let fv = *stack
                    .reg_window
                    .regs
                    .get(cur_base + usize::from(r))
                    .ok_or_else(|| InternalError(format!("Register index out of bounds: {r}")))?;
                expect_obj(fv)?
            }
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
