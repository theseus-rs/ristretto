//! Value extraction, narrowing, inline-call eligibility, stack materialization, and cold
//! execution helpers for the Register-Based Bytecode VM.

use super::super::ir::{InvokeOpKind, RegProgram, ReturnNarrow, SyncSlot};
use super::super::{CachedRegMethod, RegCallIcTarget, RegFrameEntry};
use super::RegBatchOutcome;
use crate::Error::{InternalError, InvalidOperand};
use crate::JavaError::NullPointerException;
use crate::frame::BatchExit;
use crate::intrinsic_methods::BoundIntrinsic;
use crate::local_variables::FrameValue;
use crate::method_ref_cache::InvokeKind;
use crate::thread::{JavaStack, Thread};
use crate::{Result, VM};
use ristretto_classfile::attributes::Instruction;
use ristretto_classfile::{BaseType, MethodAccessFlags};
use ristretto_classloader::{Class, Method};
use ristretto_gc::HeapRef;
use std::sync::Arc;

/// Resolved call target returned by [`resolve_invoke_ic_miss`].
pub(super) struct ResolvedRegInvoke {
    pub(super) class: Arc<Class>,
    pub(super) method: Arc<Method>,
    pub(super) intrinsic: Option<BoundIntrinsic>,
    pub(super) callee: Option<Arc<CachedRegMethod>>,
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
            if let Some(is_compiled) = compiler.fast_cache_state(class, method) {
                if !is_compiled {
                    return true;
                }
                // Executing a tiny straight-line method (<= 48 instructions) inline inside the
                // register VM (~50-100 ns) avoids the much heavier `reg_vm -> Thread::execute ->
                // execute_fast` stack-materialization boundary (~4-5 us), while larger methods
                // (which often hold monitors or call into large JIT bodies) transition to JIT.
                if !program.has_loop && method.code().len() <= 48 {
                    return true;
                }
                return false;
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
            if !is_jdk
                && method.name() != "<clinit>"
                && (!vm.configuration().batch_compilation() || program.has_loop)
            {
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
            if prev + 1 >= threshold {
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
) -> Option<ResolvedRegInvoke> {
    let invoke_kind = match kind {
        InvokeOpKind::Static => InvokeKind::Static,
        InvokeOpKind::Special => InvokeKind::Special,
        InvokeOpKind::Virtual => InvokeKind::Virtual,
        InvokeOpKind::Interface => InvokeKind::Interface,
    };
    let resolved = cur_cached
        .method_refs
        .get(cp)
        .and_then(|e| e.get(invoke_kind))
        .cloned()?;
    if resolved.is_polymorphic {
        return None;
    }
    let (tc, tm, intr) = match kind {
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
    }?;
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
    Some(ResolvedRegInvoke {
        class: tc,
        method: tm,
        intrinsic: intr,
        callee,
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
            crate::Error::Throwable(ristretto_classloader::Value::Object(Some(obj))),
        )));
    }
    materialize_to_java_stack(thread, vm, stack, pc, 0)?;
    Ok(RegBatchOutcome::Exit(BatchExit::Async(ins)))
}
