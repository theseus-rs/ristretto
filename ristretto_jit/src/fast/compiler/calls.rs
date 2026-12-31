//! Method invocation, `invokedynamic`, and shared direct-call return lowering.

mod ic_dispatch;
mod inlining;
mod intrinsics;
mod jdk_intrinsics;
mod speculative;
pub(super) mod unsafe_intrinsics;

#[cfg(all(
    test,
    not(any(
        target_family = "wasm",
        target_arch = "powerpc64",
        all(target_arch = "mips", target_endian = "little")
    ))
))]
pub(super) use ic_dispatch::build_tid_hash_table;

use ic_dispatch::{emit_call_ic_dispatch, emit_slow_invoke};
use intrinsics::{
    emit_string_latin1_equals, emit_string_latin1_hash_code, emit_system_arraycopy_fast_path,
};
use jdk_intrinsics::{
    emit_integer_value_of_fast_path, emit_reference_refers_to0_fast_path, emit_string_equals,
    emit_string_hash_code_fast_path, emit_string_substring_fast_path,
};
use speculative::try_emit_planned_invoke;

use super::dispatch::{
    encode_stack_value_to_u64, field_type_to_stack_type, field_type_to_value_kind,
    pop_value_by_kind, push_value_by_kind, stack_live_refs,
};
use super::{
    ActiveDeoptParent, EmitCtx, IndyPlanEntry, KnownIntrinsic, PendingExceptionDispatch,
    SharedThrowBlocks, ThrowPolicy, call_target_info, classify_intrinsic, i32_to_ptr_unsigned,
    i64_to_ptr, ptr_to_i64,
};
use crate::Error::{InternalError, UnsupportedMethod};
use crate::Result;
use crate::control_flow_graph::StackType;
use crate::fast::abi::{CallIc, FastFieldKind, FastValueKind, IndyIc, MAX_REG_ARGS};
use crate::instruction::{CallTarget, call_signature};
use crate::local_variables::LocalVariables;
use crate::operand_stack::OperandStack;
use cranelift::codegen::ir::{BlockArg, FuncRef, MemFlagsData};
use cranelift::prelude::*;
use ristretto_classfile::FieldType;

pub(super) fn emit_invoke(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    bci: usize,
    target: CallTarget,
) -> Result<()> {
    // 1. Inline compile-time recognized intrinsics!
    if let Some(intrinsic) = classify_intrinsic(
        emit.constant_pool,
        target,
        emit.inliner.is_object_init_noop(emit.declaring_class_ptr),
        emit.isa.has_native_fma(),
        emit.inliner.resolve_string_layout().is_some(),
    ) {
        match intrinsic {
            KnownIntrinsic::LongNumberOfLeadingZeros => {
                let v = stack.pop_long(builder)?;
                let lz64 = builder.ins().clz(v);
                let lz32 = builder.ins().ireduce(types::I32, lz64);
                return stack.push_int(builder, lz32);
            }
            KnownIntrinsic::IntNumberOfLeadingZeros => {
                let v = stack.pop_int(builder)?;
                let lz = builder.ins().clz(v);
                return stack.push_int(builder, lz);
            }
            KnownIntrinsic::LongNumberOfTrailingZeros => {
                let v = stack.pop_long(builder)?;
                let tz64 = builder.ins().ctz(v);
                let tz32 = builder.ins().ireduce(types::I32, tz64);
                return stack.push_int(builder, tz32);
            }
            KnownIntrinsic::IntNumberOfTrailingZeros => {
                let v = stack.pop_int(builder)?;
                let tz = builder.ins().ctz(v);
                return stack.push_int(builder, tz);
            }
            KnownIntrinsic::LongBitCount => {
                let v = stack.pop_long(builder)?;
                let bc64 = builder.ins().popcnt(v);
                let bc32 = builder.ins().ireduce(types::I32, bc64);
                return stack.push_int(builder, bc32);
            }
            KnownIntrinsic::IntBitCount => {
                let v = stack.pop_int(builder)?;
                let bc = builder.ins().popcnt(v);
                return stack.push_int(builder, bc);
            }
            KnownIntrinsic::MathMinInt => {
                let b = stack.pop_int(builder)?;
                let a = stack.pop_int(builder)?;
                let m = builder.ins().smin(a, b);
                return stack.push_int(builder, m);
            }
            KnownIntrinsic::MathMaxInt => {
                let b = stack.pop_int(builder)?;
                let a = stack.pop_int(builder)?;
                let m = builder.ins().smax(a, b);
                return stack.push_int(builder, m);
            }
            KnownIntrinsic::MathMinLong => {
                let b = stack.pop_long(builder)?;
                let a = stack.pop_long(builder)?;
                let m = builder.ins().smin(a, b);
                return stack.push_long(builder, m);
            }
            KnownIntrinsic::MathMaxLong => {
                let b = stack.pop_long(builder)?;
                let a = stack.pop_long(builder)?;
                let m = builder.ins().smax(a, b);
                return stack.push_long(builder, m);
            }
            KnownIntrinsic::MathAbsInt => {
                let v = stack.pop_int(builder)?;
                let a = builder.ins().iabs(v);
                return stack.push_int(builder, a);
            }
            KnownIntrinsic::MathAbsLong => {
                let v = stack.pop_long(builder)?;
                let a = builder.ins().iabs(v);
                return stack.push_long(builder, a);
            }
            KnownIntrinsic::MathAbsFloat => {
                let v = stack.pop_float(builder)?;
                let a = builder.ins().fabs(v);
                return stack.push_float(builder, a);
            }
            KnownIntrinsic::MathAbsDouble => {
                let v = stack.pop_double(builder)?;
                let a = builder.ins().fabs(v);
                return stack.push_double(builder, a);
            }
            KnownIntrinsic::MathSqrt => {
                let v = stack.pop_double(builder)?;
                let r = builder.ins().sqrt(v);
                return stack.push_double(builder, r);
            }
            KnownIntrinsic::MathSin => {
                let v = stack.pop_double(builder)?;
                let call = builder.ins().call(emit.helpers.sin, &[v]);
                let r = builder.inst_results(call)[0];
                return stack.push_double(builder, r);
            }
            KnownIntrinsic::MathCos => {
                let v = stack.pop_double(builder)?;
                let call = builder.ins().call(emit.helpers.cos, &[v]);
                let r = builder.inst_results(call)[0];
                return stack.push_double(builder, r);
            }
            KnownIntrinsic::MathFmaDouble => {
                let c = stack.pop_double(builder)?;
                let b = stack.pop_double(builder)?;
                let a = stack.pop_double(builder)?;
                let r = builder.ins().fma(a, b, c);
                return stack.push_double(builder, r);
            }
            KnownIntrinsic::DoubleToRawLongBits => {
                let v = stack.pop_double(builder)?;
                let bits = builder.ins().bitcast(types::I64, MemFlagsData::new(), v);
                return stack.push_long(builder, bits);
            }
            KnownIntrinsic::DoubleLongBitsToDouble => {
                let bits = stack.pop_long(builder)?;
                let v = builder.ins().bitcast(types::F64, MemFlagsData::new(), bits);
                return stack.push_double(builder, v);
            }
            KnownIntrinsic::FloatToRawIntBits => {
                let v = stack.pop_float(builder)?;
                let bits = builder.ins().bitcast(types::I32, MemFlagsData::new(), v);
                return stack.push_int(builder, bits);
            }
            KnownIntrinsic::FloatIntBitsToFloat => {
                let bits = stack.pop_int(builder)?;
                let v = builder.ins().bitcast(types::F32, MemFlagsData::new(), bits);
                return stack.push_float(builder, v);
            }
            KnownIntrinsic::StringLatin1Equals => {
                return emit_string_latin1_equals(emit, builder, locals, stack, bci);
            }
            KnownIntrinsic::StringLatin1HashCode => {
                return emit_string_latin1_hash_code(emit, builder, locals, stack, bci);
            }
            KnownIntrinsic::StringEquals => {
                if let Some(sl) = emit.inliner.resolve_string_layout() {
                    return emit_string_equals(emit, builder, locals, stack, bci, sl);
                }
            }
            KnownIntrinsic::ObjectInit => {
                let recv = stack.pop_object(builder)?;
                if !emit
                    .ea_plan
                    .scalar_non_null_calls
                    .contains(&(emit.scope_id, bci))
                {
                    let refs = stack_live_refs(stack);
                    emit.emit_null_check(builder, locals, &refs, recv, bci)?;
                }
                emit.barrier_elision.record_non_null(recv);
                return Ok(());
            }
            KnownIntrinsic::ReferenceReachabilityFence => {
                // `Reference.reachabilityFence(Object)` is a static no-op that keeps its operand
                // live through prior safepoints (guaranteed because liveness treats this call's
                // operand as a use at `bci`).
                let _ = stack.pop_object(builder)?;
                return Ok(());
            }
            KnownIntrinsic::VarHandleAcquireOrReleaseFence | KnownIntrinsic::VarHandleFullFence => {
                emit.barrier_elision.invalidate_all_fields();
                builder.ins().fence();
                return Ok(());
            }
            KnownIntrinsic::UnsafeLoadFence
            | KnownIntrinsic::UnsafeStoreFence
            | KnownIntrinsic::UnsafeFullFence => {
                let recv = stack.pop_object(builder)?;
                let refs = stack_live_refs(stack);
                emit.emit_null_check(builder, locals, &refs, recv, bci)?;
                emit.barrier_elision.record_non_null(recv);
                emit.barrier_elision.invalidate_all_fields();
                builder.ins().fence();
                return Ok(());
            }
        }
    }

    // 2. Inline planned hot callees directly into the caller's Cranelift CFG.
    let (cp_idx, has_recv, kind_code) = call_target_info(target);
    let (param_types, ret_type) = call_signature(emit.constant_pool, target)?;

    // 2a. Tail Self-Recursion Elimination (TCE): lower provably direct tail self-calls into a
    // direct jump back to `block_zero` with a bounded depth guard (`StackOverflowError`-safe) and
    // cooperative GC safepoint poll.
    if emit
        .tail_call
        .as_ref()
        .is_some_and(|tc| tc.tail_bcis.contains(&bci))
    {
        let total_args = param_types.len() + usize::from(has_recv);
        if stack.len() == total_args {
            let (loop_block, param_slots, depth_var) = {
                let tc = emit
                    .tail_call
                    .as_ref()
                    .ok_or_else(|| InternalError("missing tail call target".to_owned()))?;
                (tc.loop_block, tc.param_slots.clone(), tc.depth_var)
            };
            let mut typed_args: Vec<(StackType, Value)> = Vec::with_capacity(total_args);
            let mut ref_args: Vec<Value> = Vec::new();
            for ft in param_types.iter().rev() {
                let vk = field_type_to_value_kind(ft);
                let st = field_type_to_stack_type(ft);
                let val = pop_value_by_kind(builder, stack, vk)?;
                if vk == FastValueKind::Object {
                    ref_args.push(val);
                }
                typed_args.push((st, val));
            }
            let recv_val = if has_recv {
                let r = stack.pop_object(builder)?;
                ref_args.push(r);
                typed_args.push((StackType::Reference, r));
                Some(r)
            } else {
                None
            };
            typed_args.reverse();
            if let Some(recv) = recv_val {
                emit.emit_null_check(builder, locals, &[], recv, bci)?;
            }
            for (&(slot, slot_ty), &(_, val)) in param_slots.iter().zip(typed_args.iter()) {
                locals.set_by_stack_type(builder, slot, slot_ty, val)?;
            }
            let prev_d = builder.use_var(depth_var);
            let next_d = builder.ins().iadd_imm_s(prev_d, 1);
            builder.def_var(depth_var, next_d);
            let overflowed =
                builder
                    .ins()
                    .icmp_imm_u(IntCC::UnsignedGreaterThanOrEqual, next_d, 4096);
            let overflow_blk = builder.create_block();
            let poll_blk = builder.create_block();
            builder.set_cold_block(overflow_blk);
            builder
                .ins()
                .brif(overflowed, overflow_blk, &[], poll_blk, &[]);

            builder.switch_to_block(overflow_blk);
            emit.shadow.spill_inherited_and_extra(builder, &[], bci);
            let bci_v = builder.ins().iconst(types::I32, bci as i64);
            builder
                .ins()
                .call(emit.helpers.throw_stack_overflow, &[emit.ctx_ptr, bci_v]);
            emit.jump_to_throw(builder, bci);

            builder.switch_to_block(poll_blk);
            let cold_poll = builder.create_block();
            builder.set_cold_block(cold_poll);
            if emit.abi.is_wasm32 {
                let budget = builder.ins().load(
                    types::I32,
                    MemFlagsData::trusted(),
                    emit.ctx_ptr,
                    emit.abi.ctx_coop_budget,
                );
                let next_budget_raw = builder.ins().iadd_imm_s(budget, -1);
                let zero_b = builder.ins().iconst(types::I32, 0);
                let next_budget = builder.ins().smax(next_budget_raw, zero_b);
                builder.ins().store(
                    MemFlagsData::trusted(),
                    next_budget,
                    emit.ctx_ptr,
                    emit.abi.ctx_coop_budget,
                );
                let expired = builder.ins().icmp_imm_s(IntCC::Equal, next_budget, 0);
                builder.ins().brif(expired, cold_poll, &[], loop_block, &[]);
            } else {
                let sp_flag_ptr = emit.safepoint_flag_ptr.unwrap_or_else(|| {
                    builder.ins().load(
                        emit.ptr_type,
                        MemFlagsData::trusted().with_readonly(true),
                        emit.ctx_ptr,
                        emit.abi.ctx_safepoint_flag,
                    )
                });
                let flag = builder.ins().load(
                    types::I8,
                    MemFlagsData::trusted().with_volatile(true),
                    sp_flag_ptr,
                    0,
                );
                builder.ins().brif(flag, cold_poll, &[], loop_block, &[]);
            }

            builder.switch_to_block(cold_poll);
            emit.shadow.spill_inherited_and_extra(builder, &ref_args, 0);
            builder
                .ins()
                .call(emit.helpers.safepoint_poll, &[emit.ctx_ptr]);
            if emit.abi.is_wasm32 {
                let pend = builder.ins().load(
                    types::I64,
                    MemFlagsData::trusted(),
                    emit.ctx_ptr,
                    emit.abi.ctx_pending_exception,
                );
                let unwind_blk = builder.create_block();
                builder.set_cold_block(unwind_blk);
                builder.ins().brif(pend, unwind_blk, &[], loop_block, &[]);
                builder.seal_block(unwind_blk);
                builder.switch_to_block(unwind_blk);
                emit.emit_coop_backedge_capture(builder, locals, &[], 0);
            } else {
                builder.ins().jump(loop_block, &[]);
            }

            emit.block_terminated_override = true;
            return Ok(());
        }
    }

    let unsafe_op = unsafe_intrinsics::classify_unsafe_op(emit.constant_pool, target);
    if unsafe_op.is_none()
        && try_emit_planned_invoke(
            emit,
            builder,
            locals,
            stack,
            bci,
            target,
            cp_idx,
            has_recv,
            kind_code,
            &param_types,
            ret_type.as_ref(),
        )?
    {
        return Ok(());
    }

    // 3. General call via per-site CallIc (direct register call_indirect on fast path!).
    let total_args = param_types.len() + usize::from(has_recv);
    let mut raw_args = vec![builder.ins().iconst(types::I64, 0); total_args];
    let mut ref_args = Vec::new();
    for (pos, ft) in param_types.iter().enumerate().rev() {
        let vk = field_type_to_value_kind(ft);
        let val = pop_value_by_kind(builder, stack, vk)?;
        let encoded = encode_stack_value_to_u64(builder, vk, val);
        if let Some(slot) = raw_args.get_mut(pos + usize::from(has_recv)) {
            *slot = encoded;
        }
        if vk == FastValueKind::Object {
            ref_args.push(val);
        }
    }
    let recv_val = if has_recv {
        let r = stack.pop_object(builder)?;
        let r64 = ptr_to_i64(builder, emit.ptr_type, r);
        if let Some(slot) = raw_args.first_mut() {
            *slot = r64;
        }
        ref_args.push(r);
        Some(r)
    } else {
        None
    };

    let refs = stack_live_refs(stack);

    // `athrow`-only error tails (`!reaches_return`) emit a compact ~35-byte direct slow call with
    // a null `CallIc` instead of ~750 bytes of `DIRECT`/`PIC`/`MEGA` inline-cache machinery, while
    // recoverable `catch` handlers keep full `CallIc` dispatch with cold block layout. Keep normal
    // `CallIc` dispatch for `invokestatic` calls (such as singleton exception factories like
    // `NotFoundException.getNotFoundInstance()`) so exception-driven control flow dispatches
    // directly without trapping to async `jit_fast_invoke_slow`.
    if emit.in_throw_only_bytecode && !matches!(target, CallTarget::Static(_)) {
        let call_state = emit.spill_and_link_for_call(builder, locals, &refs, &ref_args, bci)?;
        emit.begin_coop_site(builder);
        let slow_ret = emit_slow_invoke(emit, builder, bci, target, 0, &raw_args, call_state);
        let ok_blk = builder.create_block();
        builder.ins().jump(ok_blk, &[]);
        emit.finish_coop_site(builder, locals, stack, bci);
        builder.seal_block(ok_blk);
        builder.switch_to_block(ok_blk);
        emit.barrier_elision.on_safepoint_or_call();
        if let Some(recv) = recv_val {
            emit.barrier_elision.record_non_null(recv);
        }
        if let Some(rt) = ret_type {
            let vk = field_type_to_value_kind(&rt);
            push_value_by_kind(builder, stack, vk, slow_ret)?;
        }
        return Ok(());
    }

    // Direct intra-function native self-call (`call rel32`): bypasses `CallIc` allocation,
    // atomic `fn_ptr` load, null check, cold slow-invoke block, and indirect jump while
    // preserving exact JVM call frames, stack depth checks, and GC root spilling.
    if let Some(self_ref) = emit.self_call_ref
        && emit
            .inliner
            .is_statically_bound_self_call(emit.declaring_class_ptr, kind_code, cp_idx)
    {
        if let Some(recv) = recv_val {
            emit.emit_null_check(builder, locals, &refs, recv, bci)?;
        }
        let call_state = emit.spill_and_link_for_call(builder, locals, &refs, &ref_args, bci)?;
        let ret = emit_direct_call(emit, builder, self_ref, &raw_args)?;
        emit.shadow.unlink_for_call(builder, call_state);
        emit.emit_pending_exception_check(builder, bci);
        emit.barrier_elision.on_safepoint_or_call();
        if let Some(recv) = recv_val {
            emit.barrier_elision.record_non_null(recv);
        }
        if let Some(rt) = ret_type {
            let vk = field_type_to_value_kind(&rt);
            push_value_by_kind(builder, stack, vk, ret)?;
        }
        return Ok(());
    }

    let (ic_ptr, ic_addr) = emit.next_call_ic_with_addr(builder, CallIc::UNRESOLVED, bci, false)?;

    let done_block = builder.create_block();
    builder.append_block_param(done_block, types::I64);

    // Tier 2 inline 128-bit SIMD fast path for hot `jdk/incubator/vector/*Vector` calls,
    // falling back cleanly to normal `CallIc` dispatch on any guard miss.
    if crate::fast::simd::supports_simd_128(emit.isa)
        && let Some(vec_op) = crate::fast::simd::classify_vector_inline_op(
            emit.constant_pool,
            target,
            emit.isa.has_native_fma(),
        )
    {
        let call_ic_fallback = builder.create_block();
        builder.set_cold_block(call_ic_fallback);
        crate::fast::simd::emit_vector_inline_fast_path(
            builder,
            emit.isa,
            &emit.heap,
            emit.ctx_ptr,
            vec_op,
            &raw_args,
            call_ic_fallback,
            done_block,
        );
        builder.seal_block(call_ic_fallback);
        builder.switch_to_block(call_ic_fallback);
    }

    // Inline fast path for `java/lang/Object.getClass()Ljava/lang/Class;`:
    // Null-check receiver, look up `ctx.class_mirrors[type_id]`, and return directly with zero
    // FFI / shadow-frame spills / `GlobalRoots`, falling back cleanly to the cold `CallIc` only
    // when the mirror has not yet been materialized or `type_id >= FAST_CLASS_MIRROR_SLOTS`.
    let is_object_get_class = super::is_object_get_class_call(
        emit.constant_pool,
        target,
        emit.inliner,
        emit.declaring_class_ptr,
    );
    if is_object_get_class && let Some(recv) = recv_val {
        let mut npe_refs = refs.clone();
        npe_refs.push(recv);
        emit.emit_null_check(builder, locals, &npe_refs, recv, bci)?;
        let call_ic_fallback = builder.create_block();
        builder.set_cold_block(call_ic_fallback);
        let mirrors_ptr = builder.ins().load(
            emit.ptr_type,
            MemFlagsData::trusted().with_readonly(true),
            emit.ctx_ptr,
            emit.abi.ctx_class_mirrors,
        );
        let has_table = builder.create_block();
        builder
            .ins()
            .brif(mirrors_ptr, has_table, &[], call_ic_fallback, &[]);
        builder.seal_block(has_table);
        builder.switch_to_block(has_table);
        let tid = if let Some(known) = emit.barrier_elision.known_type_id(recv) {
            builder.ins().iconst(types::I32, i64::from(known))
        } else {
            builder.ins().load(
                types::I32,
                MemFlagsData::trusted().with_readonly(true),
                recv,
                emit.heap.type_id_offset as i32,
            )
        };
        let in_bounds = builder.ins().icmp_imm_u(
            IntCC::UnsignedLessThan,
            tid,
            crate::fast::abi::FAST_CLASS_MIRROR_SLOTS as i64,
        );
        let load_mirror = builder.create_block();
        builder
            .ins()
            .brif(in_bounds, load_mirror, &[], call_ic_fallback, &[]);
        builder.seal_block(load_mirror);
        builder.switch_to_block(load_mirror);
        let tid_ptr = i32_to_ptr_unsigned(builder, emit.ptr_type, tid);
        let off = builder
            .ins()
            .ishl_imm_s(tid_ptr, i64::from(emit.abi.ref_shift));
        let slot_addr = builder.ins().iadd(mirrors_ptr, off);
        let mirror = builder
            .ins()
            .load(emit.ptr_type, MemFlagsData::trusted(), slot_addr, 0);
        let mirror64 = ptr_to_i64(builder, emit.ptr_type, mirror);
        builder.ins().brif(
            mirror,
            done_block,
            &[BlockArg::Value(mirror64)],
            call_ic_fallback,
            &[],
        );
        builder.seal_block(call_ic_fallback);
        builder.switch_to_block(call_ic_fallback);
    }

    // Inline fast path for `java/lang/System.identityHashCode(Ljava/lang/Object;)I`:
    // `null -> 0`, otherwise read the cached 36-bit identity ID directly from `ObjectHeader::mark_word`
    // whenever `HASH_BIT` is already set, falling back to `CallIc` only on first hash allocation.
    if super::is_system_identity_hash_code_call(emit.constant_pool, target)
        && let Some(&obj_raw) = raw_args.first()
    {
        let zero64 = builder.ins().iconst(types::I64, 0);
        let non_null_blk = builder.create_block();
        let hash_ready_blk = builder.create_block();
        let call_ic_fallback = builder.create_block();
        builder.set_cold_block(call_ic_fallback);
        builder.ins().brif(
            obj_raw,
            non_null_blk,
            &[],
            done_block,
            &[BlockArg::Value(zero64)],
        );
        builder.seal_block(non_null_blk);
        builder.switch_to_block(non_null_blk);
        let obj_ptr = if emit.ptr_type == types::I32 {
            builder.ins().ireduce(types::I32, obj_raw)
        } else {
            obj_raw
        };
        let mark_word = if emit.ptr_type == types::I32 && !emit.abi.is_wasm32 {
            // On 32-bit native targets (e.g. MIPS32/R5900), `ObjectHeader::mark_word` is a
            // `portable_atomic::AtomicU64`; a non-atomic `I64` load lowers to two 32-bit `lw`
            // instructions and can tear between `HASH_BIT` and upper `ObjectId` bits.
            builder
                .ins()
                .atomic_load(types::I64, MemFlagsData::trusted(), obj_ptr)
        } else {
            builder
                .ins()
                .load(types::I64, MemFlagsData::trusted(), obj_ptr, 0)
        };
        let hash_bit = builder
            .ins()
            .band_imm_u(mark_word, crate::fast::abi::header_bits::HASH_BIT as i64);
        builder
            .ins()
            .brif(hash_bit, hash_ready_blk, &[], call_ic_fallback, &[]);
        builder.seal_block(hash_ready_blk);
        builder.switch_to_block(hash_ready_blk);
        let shifted = builder.ins().ushr_imm_u(
            mark_word,
            i64::from(crate::fast::abi::header_bits::ID_HASH_SHIFT),
        );
        let mask = builder.ins().iconst(types::I64, ((1u64 << 36) - 1) as i64);
        let id = builder.ins().band(shifted, mask);
        let hi = builder.ins().ushr_imm_u(id, 32);
        let xored = builder.ins().bxor(id, hi);
        let hash32 = builder.ins().ireduce(types::I32, xored);
        let hash64 = builder.ins().sextend(types::I64, hash32);
        builder.ins().jump(done_block, &[BlockArg::Value(hash64)]);
        builder.seal_block(call_ic_fallback);
        builder.switch_to_block(call_ic_fallback);
    }

    // Inline fast path for `java/lang/System.arraycopy(Object, int, Object, int, int)`.
    let mut has_jdk_fast_path = false;
    let mut proven_ret_tid: Option<u32> = None;
    if super::is_system_arraycopy_call(emit.constant_pool, target) && raw_args.len() == 5 {
        has_jdk_fast_path = true;
        let dst_fresh = ref_args
            .first()
            .is_some_and(|&v| emit.barrier_elision.is_fresh_young(v));
        let call_ic_fallback = builder.create_block();
        builder.set_cold_block(call_ic_fallback);
        emit_system_arraycopy_fast_path(
            emit,
            builder,
            &raw_args,
            dst_fresh,
            call_ic_fallback,
            done_block,
        );
        builder.seal_block(call_ic_fallback);
        builder.switch_to_block(call_ic_fallback);
    } else if super::is_string_hash_code_call(emit.constant_pool, target)
        && raw_args.len() == 1
        && let Some(sl) = emit.inliner.resolve_string_layout()
    {
        has_jdk_fast_path = true;
        let call_ic_fallback = builder.create_block();
        builder.set_cold_block(call_ic_fallback);
        emit_string_hash_code_fast_path(emit, builder, &raw_args, sl, call_ic_fallback, done_block);
        builder.seal_block(call_ic_fallback);
        builder.switch_to_block(call_ic_fallback);
    } else if super::is_string_substring_call(emit.constant_pool, target)
        && raw_args.len() == 3
        && let Some(sl) = emit.inliner.resolve_string_layout()
        && sl.compact_strings
    {
        has_jdk_fast_path = true;
        proven_ret_tid = Some(sl.type_id);
        let call_ic_fallback = builder.create_block();
        builder.set_cold_block(call_ic_fallback);
        emit_string_substring_fast_path(emit, builder, &raw_args, sl, call_ic_fallback, done_block);
        builder.seal_block(call_ic_fallback);
        builder.switch_to_block(call_ic_fallback);
    } else if super::is_integer_value_of_call(emit.constant_pool, target)
        && raw_args.len() == 1
        && let Some(il) = emit.inliner.resolve_integer_layout()
    {
        has_jdk_fast_path = true;
        proven_ret_tid = Some(il.type_id);
        let call_ic_fallback = builder.create_block();
        builder.set_cold_block(call_ic_fallback);
        emit_integer_value_of_fast_path(emit, builder, &raw_args, il, call_ic_fallback, done_block);
        builder.seal_block(call_ic_fallback);
        builder.switch_to_block(call_ic_fallback);
    } else if super::is_reference_refers_to_call(
        emit.constant_pool,
        target,
        emit.inliner,
        emit.declaring_class_ptr,
    ) && raw_args.len() == 2
        && let Some(referent_off) = emit.inliner.resolve_reference_referent_offset()
    {
        has_jdk_fast_path = true;
        let call_ic_fallback = builder.create_block();
        builder.set_cold_block(call_ic_fallback);
        emit_reference_refers_to0_fast_path(
            emit,
            builder,
            &raw_args,
            referent_off,
            call_ic_fallback,
            done_block,
        );
        builder.seal_block(call_ic_fallback);
        builder.switch_to_block(call_ic_fallback);
    } else if let Some(op) = unsafe_op
        && raw_args.len() == op.expected_raw_args()
    {
        has_jdk_fast_path = true;
        let call_ic_fallback = builder.create_block();
        builder.set_cold_block(call_ic_fallback);
        unsafe_intrinsics::emit_unsafe_inline_fast_path(
            emit,
            builder,
            op,
            &raw_args,
            call_ic_fallback,
            done_block,
        );
        builder.seal_block(call_ic_fallback);
        builder.switch_to_block(call_ic_fallback);
    }

    // Spill live refs + call ref arguments ONCE before calling (covers both direct & slow paths!).
    if emit.shadow.leaf_meta.is_none() {
        emit.shadow.spill(builder, locals, &refs, &ref_args, bci)?;
    }

    emit.begin_coop_site(builder);
    emit_call_ic_dispatch(
        emit,
        builder,
        locals,
        &refs,
        &ref_args,
        bci,
        target,
        ic_ptr,
        ic_addr,
        recv_val,
        None,
        &raw_args,
        done_block,
        emit.in_cold_bytecode || is_object_get_class || has_jdk_fast_path,
    )?;
    emit.finish_coop_site(builder, locals, stack, bci);

    builder.seal_block(done_block);
    builder.switch_to_block(done_block);
    emit.barrier_elision.on_safepoint_or_call();
    if let Some(recv) = recv_val {
        emit.barrier_elision.record_non_null(recv);
    }
    let result_bits = builder.block_params(done_block)[0];
    if let Some(rt) = ret_type {
        let vk = field_type_to_value_kind(&rt);
        push_value_by_kind(builder, stack, vk, result_bits)?;
        if let Some(tid) = proven_ret_tid
            && vk == FastValueKind::Object
            && let Some(ret_obj) = stack.as_slice().last().copied()
        {
            emit.barrier_elision.record_non_null(ret_obj);
            emit.barrier_elision.record_type_id(ret_obj, tid);
        }
    }
    Ok(())
}

pub(super) fn emit_invokedynamic(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    bci: usize,
    cp_idx: u16,
) -> Result<()> {
    let (_, nat_idx) = emit.constant_pool.try_get_invoke_dynamic(cp_idx)?;
    let (_, desc_idx) = emit.constant_pool.try_get_name_and_type(*nat_idx)?;
    let desc = emit.constant_pool.try_get_utf8(*desc_idx)?;
    let (param_types, ret_type) = FieldType::parse_method_descriptor(desc)?;

    if let Some(planned) = emit.indy_plan.get(&(emit.scope_id, bci)).cloned() {
        match planned {
            IndyPlanEntry::ConstantObject {
                type_id,
                encoded_ptr,
            } => {
                for ft in param_types.iter().rev() {
                    let vk = field_type_to_value_kind(ft);
                    let _ = pop_value_by_kind(builder, stack, vk)?;
                }
                if ret_type.is_some() {
                    let obj = builder.ins().iconst(emit.ptr_type, encoded_ptr as i64);
                    emit.barrier_elision.record_non_null(obj);
                    if type_id != 0 {
                        emit.barrier_elision.record_type_id(obj, type_id);
                    }
                    stack.push_object(builder, obj)?;
                }
                return Ok(());
            }
            IndyPlanEntry::Construct {
                alloc_info,
                ctor_class_ptr,
                ctor_method_ptr,
                child_scope_id,
                child_inline_frame_id,
            } => {
                let mut typed_args: Vec<(StackType, Value)> =
                    Vec::with_capacity(param_types.len() + 1);
                let mut arg_ref_vals: Vec<Value> = Vec::new();
                for ft in param_types.iter().rev() {
                    let vk = field_type_to_value_kind(ft);
                    let st = field_type_to_stack_type(ft);
                    let val = pop_value_by_kind(builder, stack, vk)?;
                    if vk == FastValueKind::Object {
                        arg_ref_vals.push(val);
                    }
                    typed_args.push((st, val));
                }
                typed_args.reverse();
                let remaining_refs = stack_live_refs(stack);

                let (new_obj, is_scalar) = if let Some(vobj) =
                    emit.virtual_objs.get(&(emit.scope_id, bci))
                {
                    for &(var, fkind) in vobj.fields.values() {
                        let zero = match fkind {
                            FastFieldKind::Boolean
                            | FastFieldKind::Byte
                            | FastFieldKind::Char
                            | FastFieldKind::Short
                            | FastFieldKind::Int => builder.ins().iconst(types::I32, 0),
                            FastFieldKind::Long => builder.ins().iconst(types::I64, 0),
                            FastFieldKind::Reference => builder.ins().iconst(emit.ptr_type, 0),
                            FastFieldKind::Float => builder.ins().f32const(0.0),
                            FastFieldKind::Double => builder.ins().f64const(0.0),
                        };
                        builder.def_var(var, zero);
                    }
                    let dummy = builder.ins().iconst(emit.ptr_type, 0);
                    emit.barrier_elision
                        .clear_vobj_facts_for(emit.ea_plan.canonical_alloc((emit.scope_id, bci)));
                    emit.barrier_elision.record_non_null(dummy);
                    (dummy, true)
                } else {
                    let slow_block = builder.create_block();
                    let alloc_done_block = builder.create_block();
                    builder.set_cold_block(slow_block);
                    builder.append_block_param(alloc_done_block, emit.ptr_type);

                    let tid_val = builder
                        .ins()
                        .iconst(types::I32, i64::from(alloc_info.type_id));
                    let size_ptr = builder
                        .ins()
                        .iconst(emit.ptr_type, i64::from(alloc_info.alloc_size));
                    let aux_zero = builder.ins().iconst(types::I32, 0);
                    emit.emit_inline_tlab_alloc(
                        builder,
                        size_ptr,
                        Some(alloc_info.alloc_size as usize),
                        tid_val,
                        aux_zero,
                        slow_block,
                        alloc_done_block,
                    );

                    builder.switch_to_block(slow_block);
                    let ready_ic_addr = emit
                        .ic_table
                        .alloc_ready_alloc_ic(alloc_info.type_id, alloc_info.alloc_size);
                    let leaf_prev = emit.shadow.spill_and_link(
                        builder,
                        locals,
                        &remaining_refs,
                        &arg_ref_vals,
                        bci,
                    )?;
                    let bci_v = builder.ins().iconst(types::I32, bci as i64);
                    let zero_cp = builder.ins().iconst(types::I32, 0);
                    let ready_ic_v = builder.ins().iconst(emit.ptr_type, ready_ic_addr as i64);
                    let call = builder.ins().call(
                        emit.helpers.alloc_object_slow,
                        &[
                            emit.ctx_ptr,
                            bci_v,
                            emit.class_ptr,
                            zero_cp,
                            ready_ic_v,
                            emit.ic_table_ptr,
                        ],
                    );
                    let raw_obj = builder.inst_results(call)[0];
                    let slow_obj = i64_to_ptr(builder, emit.ptr_type, raw_obj);
                    emit.shadow.unlink_if_leaf(builder, leaf_prev);
                    emit.emit_pending_exception_check_coop(builder, locals, stack, bci);
                    builder
                        .ins()
                        .jump(alloc_done_block, &[BlockArg::Value(slow_obj)]);

                    builder.seal_block(alloc_done_block);
                    builder.switch_to_block(alloc_done_block);
                    let allocated = builder.block_params(alloc_done_block)[0];
                    emit.barrier_elision.on_safepoint_or_call();
                    emit.barrier_elision.record_fresh_young(allocated);
                    emit.barrier_elision
                        .record_type_id(allocated, alloc_info.type_id);
                    (allocated, false)
                };

                typed_args.insert(0, (StackType::Reference, new_obj));
                let mut caller_live_roots = emit.shadow.inherited_roots.clone();
                for local_idx in emit.shadow.liveness.at(bci)? {
                    let v = locals.get_object(builder, local_idx)?;
                    if !caller_live_roots.contains(&v) {
                        caller_live_roots.push(v);
                    }
                }
                for &v in &remaining_refs {
                    if !caller_live_roots.contains(&v) {
                        caller_live_roots.push(v);
                    }
                }
                if !is_scalar && !caller_live_roots.contains(&new_obj) {
                    caller_live_roots.push(new_obj);
                }

                let inline_done_block = builder.create_block();
                let caller_has_handler = matches!(emit.throw_policy, ThrowPolicy::Local { .. })
                    && {
                        let pc_u16 = u16::try_from(bci).unwrap_or(u16::MAX);
                        emit.exception_table
                            .iter()
                            .any(|e| e.range_pc.contains(&pc_u16))
                    };
                let mut local_lazy_dispatch: Option<Block> = None;
                let local_lazy_throws = SharedThrowBlocks::default();
                let (child_lazy_throws, child_lazy_caught) = match &emit.throw_policy {
                    ThrowPolicy::LazyDispatch(_) => {
                        (emit.lazy_shared_throws, emit.lazy_caught_builtins)
                    }
                    ThrowPolicy::Local { .. } if caller_has_handler => {
                        if emit.abi.is_wasm32 && !emit.has_monitors {
                            (Some(&local_lazy_throws), 0u8)
                        } else {
                            (None, 0b111u8)
                        }
                    }
                    ThrowPolicy::Local { fallback: Some(_) } => (
                        emit.lazy_shared_throws,
                        emit.lazy_caught_builtins | emit.local_caught_builtins_at(bci),
                    ),
                    ThrowPolicy::Local { fallback: None } | ThrowPolicy::DirectEpilogue => {
                        (None, 0b111u8)
                    }
                };
                let mut child_deopt_chain_vec: Vec<ActiveDeoptParent> = Vec::new();
                let track_deopt_chain = emit.abi.is_wasm32
                    || (!emit.has_monitors && emit.ea_plan.scalar_allocs.is_empty());
                if track_deopt_chain {
                    child_deopt_chain_vec.extend_from_slice(emit.deopt_chain);
                    let parent_locals = emit.snapshot_deopt_locals_raw(builder, locals, bci, bci);
                    let parent_stack = stack.snapshot_typed(builder);
                    child_deopt_chain_vec.push(ActiveDeoptParent {
                        class_ptr: emit.declaring_class_ptr,
                        method_ptr: emit.declaring_method_ptr,
                        caller_bci: bci as u32,
                        locals: parent_locals,
                        stack: parent_stack,
                        has_return_type: emit.has_return_type,
                    });
                }
                let child_deopt_chain: &[ActiveDeoptParent] = if track_deopt_chain {
                    &child_deopt_chain_vec
                } else {
                    emit.deopt_chain
                };
                let inliner = emit.inliner;
                let inline_plan = emit.inline_plan;
                let indy_plan = emit.indy_plan;
                let scope_analyses = emit.scope_analyses;
                let ea_plan = emit.ea_plan;
                let virtual_objs = emit.virtual_objs;
                let parent_has_monitors = emit.has_monitors;
                let outer_direct_npe = emit.direct_npe_handler(bci);
                let outer_direct_aioobe = emit.direct_aioobe_handler(bci);
                let child_outer_caught_builtins =
                    emit.outer_caught_builtins | emit.local_caught_builtins_at(bci);
                let mut child_elision = Some(emit.barrier_elision.seed_for_inline(&typed_args));
                let mut emitted_return = false;
                let mut child_had_call = true;
                let mut ctor_exit_facts: Option<super::ImmutableFacts> = None;
                let mut inline_err: Option<crate::Error> = None;
                let found = inliner.with_indy_ctor(
                    ctor_class_ptr,
                    ctor_method_ptr,
                    &mut |callee_cf, callee_method, callee_class_ptr, callee_method_ptr, _, _| {
                        let child_policy = match &mut emit.throw_policy {
                            ThrowPolicy::LazyDispatch(parent_slot) => {
                                ThrowPolicy::LazyDispatch(parent_slot)
                            }
                            ThrowPolicy::Local { .. } if caller_has_handler => {
                                ThrowPolicy::LazyDispatch(&mut local_lazy_dispatch)
                            }
                            ThrowPolicy::Local {
                                fallback: Some(parent_fallback),
                            } => ThrowPolicy::LazyDispatch(parent_fallback),
                            ThrowPolicy::Local { fallback: None } | ThrowPolicy::DirectEpilogue => {
                                ThrowPolicy::DirectEpilogue
                            }
                        };
                        match inlining::emit_inlined_callee(
                            emit.isa,
                            emit.heap,
                            emit.helpers,
                            emit.shadow,
                            emit.ctx_ptr,
                            emit.ic_table_ptr,
                            emit.safepoint_flag_ptr,
                            emit.native_sp_countdown,
                            emit.wasm_coop_chunk,
                            emit.satb_active_ptr,
                            emit.card_table_bias,
                            emit.arena_base,
                            emit.arena_len,
                            emit.has_calls,
                            emit.has_allocs,
                            emit.has_hot_allocs,
                            emit.in_init_method,
                            emit.in_synthetic_thunk,
                            parent_has_monitors,
                            outer_direct_npe,
                            outer_direct_aioobe,
                            child_outer_caught_builtins,
                            child_lazy_throws,
                            child_lazy_caught,
                            emit.epilogue_block,
                            emit.epilogue_no_unlock_block,
                            inline_done_block,
                            emit.call_args_slot,
                            emit.deopt_vals_slot,
                            emit.direct_sigs,
                            emit.self_call_ref,
                            emit.bundled_func_refs,
                            emit.fast_leaf_map,
                            emit.bundled_call_sites,
                            emit.pending_dispatches,
                            child_policy,
                            emit.ic_table,
                            emit.cha_valid_ptr,
                            child_scope_id,
                            child_inline_frame_id,
                            emit.cursors,
                            emit.call_site_locations,
                            emit.deopt_sites,
                            child_deopt_chain,
                            inliner,
                            inline_plan,
                            indy_plan,
                            scope_analyses,
                            ea_plan,
                            virtual_objs,
                            child_elision.take().unwrap_or_default(),
                            false,
                            builder,
                            callee_cf,
                            callee_method,
                            callee_class_ptr,
                            callee_method_ptr,
                            &typed_args,
                            std::mem::take(&mut caller_live_roots),
                        ) {
                            Ok(outcome) => {
                                emitted_return = outcome.return_emitted;
                                child_had_call = outcome.had_call;
                                ctor_exit_facts = outcome.exit_facts;
                            }
                            Err(err) => inline_err = Some(err),
                        }
                    },
                );
                if let Some(err) = inline_err {
                    return Err(err);
                }
                if !found {
                    return Err(InternalError(
                        "planned indy constructor unavailable during codegen".to_owned(),
                    ));
                }
                let lazy_npe = local_lazy_throws.npe.get();
                let lazy_aioobe = local_lazy_throws.aioobe.get();
                let lazy_arith = local_lazy_throws.arith.get();
                if lazy_npe.is_some() || lazy_aioobe.is_some() || lazy_arith.is_some() {
                    let _ = local_lazy_dispatch.get_or_insert_with(|| builder.create_block());
                }
                if let Some(dispatch_block) = local_lazy_dispatch {
                    emit.pending_dispatches.push(PendingExceptionDispatch {
                        dispatch_block,
                        bci,
                        matching_entries: None,
                        lazy_npe,
                        lazy_aioobe,
                        lazy_arith,
                    });
                }
                if !emitted_return {
                    return Err(UnsupportedMethod(
                        "inlined indy constructor has no reachable return".to_owned(),
                    ));
                }
                builder.seal_block(inline_done_block);
                builder.switch_to_block(inline_done_block);
                if child_had_call {
                    emit.barrier_elision.on_safepoint_or_call();
                } else {
                    emit.barrier_elision.invalidate_all_fields();
                }
                emit.barrier_elision.record_non_null(new_obj);
                if let Some(exit_facts) = &ctor_exit_facts {
                    emit.barrier_elision
                        .merge_inlined_exit_facts(exit_facts, &typed_args, None);
                }
                if !is_scalar {
                    emit.barrier_elision
                        .record_type_id(new_obj, alloc_info.type_id);
                    if !child_had_call {
                        emit.barrier_elision.record_fresh_young(new_obj);
                    }
                }
                if ret_type.is_some() {
                    stack.push_object(builder, new_obj)?;
                }
                return Ok(());
            }
            IndyPlanEntry::DirectCall {
                target_class_ptr,
                target_method_ptr,
                has_receiver_null_check,
                child_scope_id,
                child_inline_frame_id,
            } => {
                let mut typed_args: Vec<(StackType, Value)> = Vec::with_capacity(param_types.len());
                for ft in param_types.iter().rev() {
                    let vk = field_type_to_value_kind(ft);
                    let st = field_type_to_stack_type(ft);
                    let val = pop_value_by_kind(builder, stack, vk)?;
                    typed_args.push((st, val));
                }
                typed_args.reverse();
                let remaining_refs = stack_live_refs(stack);
                if has_receiver_null_check
                    && let Some(&(StackType::Reference, recv)) = typed_args.first()
                {
                    if !emit
                        .ea_plan
                        .scalar_non_null_calls
                        .contains(&(emit.scope_id, bci))
                    {
                        let extra_refs: Vec<Value> = typed_args
                            .iter()
                            .skip(1)
                            .filter_map(|&(st, v)| (st == StackType::Reference).then_some(v))
                            .collect();
                        let mut npe_refs = remaining_refs.clone();
                        npe_refs.extend(extra_refs);
                        emit.emit_null_check(builder, locals, &npe_refs, recv, bci)?;
                    }
                    emit.barrier_elision.record_non_null(recv);
                }

                let mut caller_live_roots = emit.shadow.inherited_roots.clone();
                for local_idx in emit.shadow.liveness.at(bci)? {
                    let v = locals.get_object(builder, local_idx)?;
                    if !caller_live_roots.contains(&v) {
                        caller_live_roots.push(v);
                    }
                }
                for &v in &remaining_refs {
                    if !caller_live_roots.contains(&v) {
                        caller_live_roots.push(v);
                    }
                }

                let ret_kind = ret_type
                    .as_ref()
                    .map_or(FastValueKind::Void, field_type_to_value_kind);
                let inline_done_param_ty = native_return_param_type(ret_kind, emit.ptr_type);
                let inline_done_block = builder.create_block();
                if let Some(ty) = inline_done_param_ty {
                    builder.append_block_param(inline_done_block, ty);
                }

                let caller_has_handler = matches!(emit.throw_policy, ThrowPolicy::Local { .. })
                    && {
                        let pc_u16 = u16::try_from(bci).unwrap_or(u16::MAX);
                        emit.exception_table
                            .iter()
                            .any(|e| e.range_pc.contains(&pc_u16))
                    };
                let mut local_lazy_dispatch: Option<Block> = None;
                let local_lazy_throws = SharedThrowBlocks::default();
                let (child_lazy_throws, child_lazy_caught) = match &emit.throw_policy {
                    ThrowPolicy::LazyDispatch(_) => {
                        (emit.lazy_shared_throws, emit.lazy_caught_builtins)
                    }
                    ThrowPolicy::Local { .. } if caller_has_handler => {
                        if emit.abi.is_wasm32 && !emit.has_monitors {
                            (Some(&local_lazy_throws), 0u8)
                        } else {
                            (None, 0b111u8)
                        }
                    }
                    ThrowPolicy::Local { fallback: Some(_) } => (
                        emit.lazy_shared_throws,
                        emit.lazy_caught_builtins | emit.local_caught_builtins_at(bci),
                    ),
                    ThrowPolicy::Local { fallback: None } | ThrowPolicy::DirectEpilogue => {
                        (None, 0b111u8)
                    }
                };
                let mut child_deopt_chain_vec: Vec<ActiveDeoptParent> = Vec::new();
                let target_is_synthetic =
                    emit.in_synthetic_thunk || emit.inliner.is_synthetic_thunk(target_class_ptr);
                let track_deopt_chain = !target_is_synthetic
                    && (emit.abi.is_wasm32
                        || (!emit.has_monitors && emit.ea_plan.scalar_allocs.is_empty()));
                if track_deopt_chain {
                    child_deopt_chain_vec.extend_from_slice(emit.deopt_chain);
                    let parent_locals = emit.snapshot_deopt_locals_raw(builder, locals, bci, bci);
                    let parent_stack = stack.snapshot_typed(builder);
                    child_deopt_chain_vec.push(ActiveDeoptParent {
                        class_ptr: emit.declaring_class_ptr,
                        method_ptr: emit.declaring_method_ptr,
                        caller_bci: bci as u32,
                        locals: parent_locals,
                        stack: parent_stack,
                        has_return_type: emit.has_return_type,
                    });
                }
                let child_deopt_chain: &[ActiveDeoptParent] = if track_deopt_chain {
                    &child_deopt_chain_vec
                } else {
                    emit.deopt_chain
                };
                let inliner = emit.inliner;
                let inline_plan = emit.inline_plan;
                let indy_plan = emit.indy_plan;
                let scope_analyses = emit.scope_analyses;
                let ea_plan = emit.ea_plan;
                let virtual_objs = emit.virtual_objs;
                let parent_has_monitors = emit.has_monitors;
                let outer_direct_npe = emit.direct_npe_handler(bci);
                let outer_direct_aioobe = emit.direct_aioobe_handler(bci);
                let child_outer_caught_builtins =
                    emit.outer_caught_builtins | emit.local_caught_builtins_at(bci);
                let mut child_elision = Some(emit.barrier_elision.seed_for_inline(&typed_args));
                let mut emitted_return = false;
                let mut child_had_call = true;
                let mut direct_exit_facts: Option<super::ImmutableFacts> = None;
                let mut direct_ret_val_fact: Option<super::VobjRefFact> = None;
                let mut inline_err: Option<crate::Error> = None;
                let found = inliner.with_indy_direct(
                    target_class_ptr,
                    target_method_ptr,
                    &mut |callee_cf, callee_method, callee_class_ptr, callee_method_ptr, _, _| {
                        let child_policy = match &mut emit.throw_policy {
                            ThrowPolicy::LazyDispatch(parent_slot) => {
                                ThrowPolicy::LazyDispatch(parent_slot)
                            }
                            ThrowPolicy::Local { .. } if caller_has_handler => {
                                ThrowPolicy::LazyDispatch(&mut local_lazy_dispatch)
                            }
                            ThrowPolicy::Local {
                                fallback: Some(parent_fallback),
                            } => ThrowPolicy::LazyDispatch(parent_fallback),
                            ThrowPolicy::Local { fallback: None } | ThrowPolicy::DirectEpilogue => {
                                ThrowPolicy::DirectEpilogue
                            }
                        };
                        match inlining::emit_inlined_callee(
                            emit.isa,
                            emit.heap,
                            emit.helpers,
                            emit.shadow,
                            emit.ctx_ptr,
                            emit.ic_table_ptr,
                            emit.safepoint_flag_ptr,
                            emit.native_sp_countdown,
                            emit.wasm_coop_chunk,
                            emit.satb_active_ptr,
                            emit.card_table_bias,
                            emit.arena_base,
                            emit.arena_len,
                            emit.has_calls,
                            emit.has_allocs,
                            emit.has_hot_allocs,
                            emit.in_init_method,
                            emit.in_synthetic_thunk,
                            parent_has_monitors,
                            outer_direct_npe,
                            outer_direct_aioobe,
                            child_outer_caught_builtins,
                            child_lazy_throws,
                            child_lazy_caught,
                            emit.epilogue_block,
                            emit.epilogue_no_unlock_block,
                            inline_done_block,
                            emit.call_args_slot,
                            emit.deopt_vals_slot,
                            emit.direct_sigs,
                            emit.self_call_ref,
                            emit.bundled_func_refs,
                            emit.fast_leaf_map,
                            emit.bundled_call_sites,
                            emit.pending_dispatches,
                            child_policy,
                            emit.ic_table,
                            emit.cha_valid_ptr,
                            child_scope_id,
                            child_inline_frame_id,
                            emit.cursors,
                            emit.call_site_locations,
                            emit.deopt_sites,
                            child_deopt_chain,
                            inliner,
                            inline_plan,
                            indy_plan,
                            scope_analyses,
                            ea_plan,
                            virtual_objs,
                            child_elision.take().unwrap_or_default(),
                            false,
                            builder,
                            callee_cf,
                            callee_method,
                            callee_class_ptr,
                            callee_method_ptr,
                            &typed_args,
                            std::mem::take(&mut caller_live_roots),
                        ) {
                            Ok(outcome) => {
                                emitted_return = outcome.return_emitted;
                                child_had_call = outcome.had_call;
                                direct_exit_facts = outcome.exit_facts;
                                direct_ret_val_fact = outcome.ret_val_fact;
                            }
                            Err(err) => inline_err = Some(err),
                        }
                    },
                );
                if let Some(err) = inline_err {
                    return Err(err);
                }
                if !found {
                    return Err(InternalError(
                        "planned indy direct target unavailable during codegen".to_owned(),
                    ));
                }
                let lazy_npe = local_lazy_throws.npe.get();
                let lazy_aioobe = local_lazy_throws.aioobe.get();
                let lazy_arith = local_lazy_throws.arith.get();
                if lazy_npe.is_some() || lazy_aioobe.is_some() || lazy_arith.is_some() {
                    let _ = local_lazy_dispatch.get_or_insert_with(|| builder.create_block());
                }
                if let Some(dispatch_block) = local_lazy_dispatch {
                    emit.pending_dispatches.push(PendingExceptionDispatch {
                        dispatch_block,
                        bci,
                        matching_entries: None,
                        lazy_npe,
                        lazy_aioobe,
                        lazy_arith,
                    });
                }
                if !emitted_return {
                    return Err(UnsupportedMethod(
                        "inlined indy direct target has no reachable return".to_owned(),
                    ));
                }
                builder.seal_block(inline_done_block);
                builder.switch_to_block(inline_done_block);
                if child_had_call {
                    emit.barrier_elision.on_safepoint_or_call();
                } else {
                    emit.barrier_elision.invalidate_all_fields();
                }
                let pushed_obj_ret = match ret_kind {
                    FastValueKind::Void => None,
                    FastValueKind::Int => {
                        stack.push_int(builder, builder.block_params(inline_done_block)[0])?;
                        None
                    }
                    FastValueKind::Long => {
                        stack.push_long(builder, builder.block_params(inline_done_block)[0])?;
                        None
                    }
                    FastValueKind::Float => {
                        stack.push_float(builder, builder.block_params(inline_done_block)[0])?;
                        None
                    }
                    FastValueKind::Double => {
                        stack.push_double(builder, builder.block_params(inline_done_block)[0])?;
                        None
                    }
                    FastValueKind::Object => {
                        let rv = builder.block_params(inline_done_block)[0];
                        stack.push_object(builder, rv)?;
                        Some(rv)
                    }
                };
                if let Some(exit_facts) = &direct_exit_facts {
                    let ret_pair = pushed_obj_ret.zip(direct_ret_val_fact);
                    emit.barrier_elision.merge_inlined_exit_facts(
                        exit_facts,
                        &typed_args,
                        ret_pair,
                    );
                } else if let Some((rv, rf)) = pushed_obj_ret.zip(direct_ret_val_fact) {
                    emit.barrier_elision.apply_ref_fact(rv, rf);
                }
                return Ok(());
            }
        }
    }

    let mut raw_args = vec![builder.ins().iconst(types::I64, 0); param_types.len()];
    let mut ref_args = Vec::new();
    for (pos, ft) in param_types.iter().enumerate().rev() {
        let vk = field_type_to_value_kind(ft);
        let val = pop_value_by_kind(builder, stack, vk)?;
        let encoded = encode_stack_value_to_u64(builder, vk, val);
        if let Some(slot) = raw_args.get_mut(pos) {
            *slot = encoded;
        }
        if vk == FastValueKind::Object {
            ref_args.push(val);
        }
    }

    let refs = stack_live_refs(stack);
    let ic_ptr = emit.next_indy_ic(builder)?;
    let done_block = builder.create_block();
    builder.append_block_param(done_block, types::I64);

    // Spill live refs and indy reference arguments once for both fast and slow paths.
    emit.shadow.spill(builder, locals, &refs, &ref_args, bci)?;

    let state = builder
        .ins()
        .atomic_load(types::I32, MemFlagsData::trusted(), ic_ptr);
    let epoch_addr = builder
        .ins()
        .iadd_imm_s(ic_ptr, i64::from(IndyIc::EPOCH_OFFSET));
    let epoch0 = builder
        .ins()
        .atomic_load(types::I32, MemFlagsData::trusted(), epoch_addr);

    let slow_block = builder.create_block();
    builder.set_cold_block(slow_block);
    emit.begin_coop_site(builder);

    let can_constant_value = param_types.is_empty() && ret_type.is_some();
    let can_receiver_fast = matches!(
        param_types.first(),
        Some(FieldType::Object(_) | FieldType::Array(_))
    );
    let can_construct_fast = matches!(ret_type, Some(FieldType::Object(_)));

    if can_constant_value {
        let const_block = builder.create_block();
        let next_check = builder.create_block();
        let is_const =
            builder
                .ins()
                .icmp_imm_s(IntCC::Equal, state, i64::from(IndyIc::CONSTANT_VALUE));
        builder
            .ins()
            .brif(is_const, const_block, &[], next_check, &[]);

        builder.switch_to_block(const_block);
        let payload_addr = builder
            .ins()
            .iadd_imm_s(ic_ptr, i64::from(emit.abi.indy_ic_payload));
        let payload = builder
            .ins()
            .atomic_load(types::I64, MemFlagsData::trusted(), payload_addr);
        let epoch1 = builder
            .ins()
            .atomic_load(types::I32, MemFlagsData::trusted(), epoch_addr);
        let changed = builder.ins().bxor(epoch0, epoch1);
        let odd = builder.ins().band_imm_s(epoch0, 1);
        let epoch_invalid = builder.ins().bor(changed, odd);
        builder.ins().brif(
            epoch_invalid,
            slow_block,
            &[],
            done_block,
            &[BlockArg::Value(payload)],
        );

        builder.switch_to_block(next_check);
    }

    if can_construct_fast {
        let construct_check_block = builder.create_block();
        let after_construct_check = builder.create_block();
        let is_construct =
            builder
                .ins()
                .icmp_imm_s(IntCC::Equal, state, i64::from(IndyIc::CONSTRUCT_FAST));
        builder.ins().brif(
            is_construct,
            construct_check_block,
            &[],
            after_construct_check,
            &[],
        );

        builder.switch_to_block(construct_check_block);
        let ctor_fn_addr = builder
            .ins()
            .iadd_imm_s(ic_ptr, i64::from(emit.abi.indy_ic_fn_ptr));
        let ctor_fn_ptr =
            builder
                .ins()
                .atomic_load(emit.ptr_type, MemFlagsData::trusted(), ctor_fn_addr);
        let payload_addr = builder
            .ins()
            .iadd_imm_s(ic_ptr, i64::from(emit.abi.indy_ic_payload));
        let payload = builder
            .ins()
            .atomic_load(types::I64, MemFlagsData::trusted(), payload_addr);
        let c_epoch1 = builder
            .ins()
            .atomic_load(types::I32, MemFlagsData::trusted(), epoch_addr);
        let c_changed = builder.ins().bxor(epoch0, c_epoch1);
        let c_odd = builder.ins().band_imm_s(epoch0, 1);
        let c_stale = builder.ins().bor(c_changed, c_odd);
        let construct_alloc_block = builder.create_block();
        builder
            .ins()
            .brif(c_stale, slow_block, &[], construct_alloc_block, &[]);

        builder.switch_to_block(construct_alloc_block);
        let type_id = builder.ins().ireduce(types::I32, payload);
        let size64 = builder.ins().ushr_imm_s(payload, 32);
        let size_ptr = i64_to_ptr(builder, emit.ptr_type, size64);
        let aux_zero = builder.ins().iconst(types::I32, 0);
        let construct_init_block = builder.create_block();
        builder.append_block_param(construct_init_block, emit.ptr_type);
        emit.emit_inline_tlab_alloc(
            builder,
            size_ptr,
            None,
            type_id,
            aux_zero,
            slow_block,
            construct_init_block,
        );

        builder.switch_to_block(construct_init_block);
        let new_obj = builder.block_params(construct_init_block)[0];
        let new_obj64 = ptr_to_i64(builder, emit.ptr_type, new_obj);
        let mut ctor_args = Vec::with_capacity(raw_args.len() + 1);
        ctor_args.push(new_obj64);
        ctor_args.extend_from_slice(&raw_args);
        let mut ctor_ref_args = Vec::with_capacity(ref_args.len() + 1);
        ctor_ref_args.push(new_obj);
        ctor_ref_args.extend_from_slice(&ref_args);
        emit.shadow
            .spill(builder, locals, &refs, &ctor_ref_args, bci)?;
        let _ = emit_direct_call_indirect(emit, builder, ctor_fn_ptr, &ctor_args)?;
        emit.emit_pending_exception_check(builder, bci);
        builder
            .ins()
            .jump(done_block, &[BlockArg::Value(new_obj64)]);

        builder.switch_to_block(after_construct_check);
    }

    let direct_static_block = builder.create_block();
    let after_static_check = if can_receiver_fast {
        builder.create_block()
    } else {
        slow_block
    };
    let is_direct_static =
        builder
            .ins()
            .icmp_imm_s(IntCC::Equal, state, i64::from(IndyIc::DIRECT_STATIC_FAST));
    builder.ins().brif(
        is_direct_static,
        direct_static_block,
        &[],
        after_static_check,
        &[],
    );

    builder.switch_to_block(direct_static_block);
    let fn_addr = builder
        .ins()
        .iadd_imm_s(ic_ptr, i64::from(emit.abi.indy_ic_fn_ptr));
    let fn_ptr = builder
        .ins()
        .atomic_load(emit.ptr_type, MemFlagsData::trusted(), fn_addr);
    let epoch1 = builder
        .ins()
        .atomic_load(types::I32, MemFlagsData::trusted(), epoch_addr);
    let changed = builder.ins().bxor(epoch0, epoch1);
    let odd = builder.ins().band_imm_s(epoch0, 1);
    let epoch_invalid = builder.ins().bor(changed, odd);
    let static_call_block = builder.create_block();
    builder
        .ins()
        .brif(epoch_invalid, slow_block, &[], static_call_block, &[]);

    builder.switch_to_block(static_call_block);
    let ret = emit_direct_call_indirect(emit, builder, fn_ptr, &raw_args)?;
    emit.emit_pending_exception_check(builder, bci);
    builder.ins().jump(done_block, &[BlockArg::Value(ret)]);

    if can_receiver_fast {
        builder.switch_to_block(after_static_check);
        let direct_recv_block = builder.create_block();
        let is_direct_recv =
            builder
                .ins()
                .icmp_imm_s(IntCC::Equal, state, i64::from(IndyIc::DIRECT_RECEIVER_FAST));
        builder
            .ins()
            .brif(is_direct_recv, direct_recv_block, &[], slow_block, &[]);

        builder.switch_to_block(direct_recv_block);
        let recv_fn_addr = builder
            .ins()
            .iadd_imm_s(ic_ptr, i64::from(emit.abi.indy_ic_fn_ptr));
        let recv_fn_ptr =
            builder
                .ins()
                .atomic_load(emit.ptr_type, MemFlagsData::trusted(), recv_fn_addr);
        let recv_epoch1 =
            builder
                .ins()
                .atomic_load(types::I32, MemFlagsData::trusted(), epoch_addr);
        let recv_changed = builder.ins().bxor(epoch0, recv_epoch1);
        let recv_odd = builder.ins().band_imm_s(epoch0, 1);
        let recv_stale = builder.ins().bor(recv_changed, recv_odd);
        let recv_call_block = builder.create_block();
        builder
            .ins()
            .brif(recv_stale, slow_block, &[], recv_call_block, &[]);

        builder.switch_to_block(recv_call_block);
        let recv = i64_to_ptr(builder, emit.ptr_type, raw_args[0]);
        emit.emit_null_check(builder, locals, &refs, recv, bci)?;
        let ret = emit_direct_call_indirect(emit, builder, recv_fn_ptr, &raw_args)?;
        emit.emit_pending_exception_check(builder, bci);
        builder.ins().jump(done_block, &[BlockArg::Value(ret)]);
    }

    builder.switch_to_block(slow_block);
    let ptr_type = builder.func.dfg.value_type(emit.ctx_ptr);
    let args_ptr = if let Some(slot) = emit.call_args_slot {
        for (i, &arg) in raw_args.iter().enumerate() {
            builder
                .ins()
                .stack_store(ptr_type, arg, slot, (i * 8) as i32);
        }
        builder.ins().stack_addr(ptr_type, slot, 0)
    } else {
        builder.ins().iconst(ptr_type, 0)
    };
    let bci_v = builder.ins().iconst(types::I32, bci as i64);
    let cp_v = builder.ins().iconst(types::I32, i64::from(cp_idx));
    let nargs_v = builder.ins().iconst(types::I32, raw_args.len() as i64);
    let call = builder.ins().call(
        emit.helpers.invokedynamic_slow,
        &[
            emit.ctx_ptr,
            bci_v,
            emit.class_ptr,
            emit.method_ptr,
            cp_v,
            ic_ptr,
            emit.ic_table_ptr,
            args_ptr,
            nargs_v,
        ],
    );
    let slow_ret = builder.inst_results(call)[0];
    emit.emit_pending_exception_check(builder, bci);
    builder.ins().jump(done_block, &[BlockArg::Value(slow_ret)]);
    emit.finish_coop_site(builder, locals, stack, bci);

    builder.switch_to_block(done_block);
    emit.barrier_elision.on_safepoint_or_call();
    let result_bits = builder.block_params(done_block)[0];
    if let Some(rt) = ret_type {
        let vk = field_type_to_value_kind(&rt);
        push_value_by_kind(builder, stack, vk, result_bits)?;
    }
    Ok(())
}

const fn native_return_param_type(ret_kind: FastValueKind, ptr_type: Type) -> Option<Type> {
    match ret_kind {
        FastValueKind::Void => None,
        FastValueKind::Int => Some(types::I32),
        FastValueKind::Long => Some(types::I64),
        FastValueKind::Float => Some(types::F32),
        FastValueKind::Double => Some(types::F64),
        FastValueKind::Object => Some(ptr_type),
    }
}

fn decode_raw_i64_to_native(
    builder: &mut FunctionBuilder<'_>,
    ret_kind: FastValueKind,
    ptr_type: Type,
    raw: Value,
) -> Option<Value> {
    match ret_kind {
        FastValueKind::Void => None,
        FastValueKind::Int => Some(builder.ins().ireduce(types::I32, raw)),
        FastValueKind::Long => Some(raw),
        FastValueKind::Float => {
            let i = builder.ins().ireduce(types::I32, raw);
            Some(builder.ins().bitcast(types::F32, MemFlagsData::new(), i))
        }
        FastValueKind::Double => Some(builder.ins().bitcast(types::F64, MemFlagsData::new(), raw)),
        FastValueKind::Object => Some(i64_to_ptr(builder, ptr_type, raw)),
    }
}

fn jump_with_decoded_raw_ret(
    builder: &mut FunctionBuilder<'_>,
    ret_kind: FastValueKind,
    ptr_type: Type,
    raw: Value,
    done_block: Block,
) {
    if let Some(v) = decode_raw_i64_to_native(builder, ret_kind, ptr_type, raw) {
        builder.ins().jump(done_block, &[BlockArg::Value(v)]);
    } else {
        builder.ins().jump(done_block, &[]);
    }
}

fn emit_direct_call(
    emit: &EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    callee: FuncRef,
    raw_args: &[Value],
) -> Result<Value> {
    if raw_args.len() <= MAX_REG_ARGS {
        let mut call_args = Vec::with_capacity(raw_args.len() + 1);
        call_args.push(emit.ctx_ptr);
        call_args.extend_from_slice(raw_args);
        let call = builder.ins().call(callee, &call_args);
        Ok(builder.inst_results(call)[0])
    } else {
        let slot = emit
            .call_args_slot
            .ok_or_else(|| InternalError("missing wide call args slot".to_owned()))?;
        let ptr_type = builder.func.dfg.value_type(emit.ctx_ptr);
        for (i, &arg) in raw_args.iter().enumerate() {
            builder
                .ins()
                .stack_store(ptr_type, arg, slot, (i * 8) as i32);
        }
        let args_ptr = builder.ins().stack_addr(ptr_type, slot, 0);
        let call = builder.ins().call(callee, &[emit.ctx_ptr, args_ptr]);
        Ok(builder.inst_results(call)[0])
    }
}

fn emit_direct_call_indirect(
    emit: &EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    fn_ptr: Value,
    raw_args: &[Value],
) -> Result<Value> {
    if raw_args.len() <= MAX_REG_ARGS {
        let sig = *emit
            .direct_sigs
            .get(raw_args.len())
            .ok_or_else(|| InternalError("invalid register arity".to_owned()))?;
        let mut call_args = Vec::with_capacity(raw_args.len() + 1);
        call_args.push(emit.ctx_ptr);
        call_args.extend_from_slice(raw_args);
        let call = builder.ins().call_indirect(sig, fn_ptr, &call_args);
        Ok(builder.inst_results(call)[0])
    } else {
        let slot = emit
            .call_args_slot
            .ok_or_else(|| InternalError("missing wide call args slot".to_owned()))?;
        let ptr_type = builder.func.dfg.value_type(emit.ctx_ptr);
        for (i, &arg) in raw_args.iter().enumerate() {
            builder
                .ins()
                .stack_store(ptr_type, arg, slot, (i * 8) as i32);
        }
        let args_ptr = builder.ins().stack_addr(ptr_type, slot, 0);
        let sig = emit.direct_sigs[MAX_REG_ARGS + 1];
        let call = builder
            .ins()
            .call_indirect(sig, fn_ptr, &[emit.ctx_ptr, args_ptr]);
        Ok(builder.inst_results(call)[0])
    }
}
