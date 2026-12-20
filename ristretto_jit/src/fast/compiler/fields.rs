//! Instance/static field access, type check (`checkcast`/`instanceof`), and `ldc` emitters.

use super::dispatch::{pop_field_value, push_field_bits, stack_live_refs};
use super::{EmitCtx, i32_to_ptr_unsigned, i64_to_ptr, ptr_to_i64};
use crate::Result;
use crate::fast::abi::{FastFieldKind, FieldIc, StaticIc, TYPE_CHECK_CACHE_LEN, TypeCheckIc};
use crate::instruction::{FieldKind, resolve_field_descriptor};
use crate::local_variables::LocalVariables;
use crate::operand_stack::OperandStack;
use cranelift::codegen::ir::{BlockArg, MemFlagsData};
use cranelift::prelude::*;
use ristretto_classfile::Constant;

fn emit_plain_field_load(
    builder: &mut FunctionBuilder<'_>,
    ptr_type: Type,
    base: Value,
    offset: i32,
    field_byte: u8,
    readonly: bool,
) -> Value {
    let flags = if readonly {
        MemFlagsData::trusted().with_readonly(true)
    } else {
        MemFlagsData::trusted()
    };
    match field_byte {
        b'Z' | b'B' => {
            let v = builder.ins().sload8(types::I32, flags, base, offset);
            builder.ins().sextend(types::I64, v)
        }
        b'C' => {
            let v = builder.ins().uload16(types::I32, flags, base, offset);
            builder.ins().uextend(types::I64, v)
        }
        b'S' => {
            let v = builder.ins().sload16(types::I32, flags, base, offset);
            builder.ins().sextend(types::I64, v)
        }
        b'I' => {
            let v = builder.ins().load(types::I32, flags, base, offset);
            builder.ins().sextend(types::I64, v)
        }
        b'F' => {
            let v = builder.ins().load(types::I32, flags, base, offset);
            builder.ins().uextend(types::I64, v)
        }
        b'L' | b'[' => {
            let v = builder.ins().load(ptr_type, flags, base, offset);
            ptr_to_i64(builder, ptr_type, v)
        }
        _ => builder.ins().load(types::I64, flags, base, offset),
    }
}

fn emit_volatile_field_load(
    builder: &mut FunctionBuilder<'_>,
    ptr_type: Type,
    addr: Value,
    field_byte: u8,
) -> Value {
    match field_byte {
        b'Z' | b'B' => {
            let v = builder
                .ins()
                .atomic_load(types::I8, MemFlagsData::trusted(), addr);
            builder.ins().sextend(types::I64, v)
        }
        b'C' => {
            let v = builder
                .ins()
                .atomic_load(types::I16, MemFlagsData::trusted(), addr);
            builder.ins().uextend(types::I64, v)
        }
        b'S' => {
            let v = builder
                .ins()
                .atomic_load(types::I16, MemFlagsData::trusted(), addr);
            builder.ins().sextend(types::I64, v)
        }
        b'I' => {
            let v = builder
                .ins()
                .atomic_load(types::I32, MemFlagsData::trusted(), addr);
            builder.ins().sextend(types::I64, v)
        }
        b'F' => {
            let v = builder
                .ins()
                .atomic_load(types::I32, MemFlagsData::trusted(), addr);
            builder.ins().uextend(types::I64, v)
        }
        b'L' | b'[' => {
            let v = builder
                .ins()
                .atomic_load(ptr_type, MemFlagsData::trusted(), addr);
            ptr_to_i64(builder, ptr_type, v)
        }
        _ => builder
            .ins()
            .atomic_load(types::I64, MemFlagsData::trusted(), addr),
    }
}

fn emit_plain_field_store(
    builder: &mut FunctionBuilder<'_>,
    base: Value,
    offset: i32,
    val: Value,
    field_byte: u8,
) {
    match field_byte {
        b'Z' => {
            let b = builder.ins().band_imm_s(val, 1);
            builder
                .ins()
                .istore8(MemFlagsData::trusted(), b, base, offset);
        }
        b'B' => {
            builder
                .ins()
                .istore8(MemFlagsData::trusted(), val, base, offset);
        }
        b'C' | b'S' => {
            builder
                .ins()
                .istore16(MemFlagsData::trusted(), val, base, offset);
        }
        _ => {
            builder
                .ins()
                .store(MemFlagsData::trusted(), val, base, offset);
        }
    }
}

fn emit_volatile_field_store(
    builder: &mut FunctionBuilder<'_>,
    addr: Value,
    val: Value,
    field_byte: u8,
) {
    match field_byte {
        b'Z' => {
            let b = builder.ins().band_imm_s(val, 1);
            let b8 = builder.ins().ireduce(types::I8, b);
            builder
                .ins()
                .atomic_store(MemFlagsData::trusted(), b8, addr);
        }
        b'B' => {
            let b8 = builder.ins().ireduce(types::I8, val);
            builder
                .ins()
                .atomic_store(MemFlagsData::trusted(), b8, addr);
        }
        b'C' | b'S' => {
            let s16 = builder.ins().ireduce(types::I16, val);
            builder
                .ins()
                .atomic_store(MemFlagsData::trusted(), s16, addr);
        }
        b'F' => {
            let bits = builder.ins().bitcast(types::I32, MemFlagsData::new(), val);
            builder
                .ins()
                .atomic_store(MemFlagsData::trusted(), bits, addr);
        }
        b'D' => {
            let bits = builder.ins().bitcast(types::I64, MemFlagsData::new(), val);
            builder
                .ins()
                .atomic_store(MemFlagsData::trusted(), bits, addr);
        }
        _ => {
            builder
                .ins()
                .atomic_store(MemFlagsData::trusted(), val, addr);
        }
    }
}

fn emit_normalize_static_primitive(
    builder: &mut FunctionBuilder<'_>,
    field_byte: u8,
    kind: FieldKind,
    val: Value,
) -> Value {
    match field_byte {
        b'Z' => {
            let b = builder.ins().band_imm_s(val, 1);
            builder.ins().sextend(types::I64, b)
        }
        b'B' => {
            let b = builder.ins().ireduce(types::I8, val);
            builder.ins().sextend(types::I64, b)
        }
        b'C' => {
            let c = builder.ins().band_imm_s(val, 0xFFFF);
            builder.ins().uextend(types::I64, c)
        }
        b'S' => {
            let s = builder.ins().ireduce(types::I16, val);
            builder.ins().sextend(types::I64, s)
        }
        _ => kind.bits(builder, val),
    }
}

pub(super) fn emit_getfield(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    bci: usize,
    cp_idx: u16,
) -> Result<()> {
    let descriptor = resolve_field_descriptor(emit.constant_pool, cp_idx)?;
    let kind = FieldKind::from_descriptor(descriptor)?;
    let field_byte = descriptor.as_bytes().first().copied().unwrap_or(b'I');
    let obj = stack.pop_object(builder)?;
    let refs = stack_live_refs(stack);

    // Escape Analysis Scalar Replacement: read directly from Cranelift SSA variable!
    if let Some((alloc_key, byte_offset, _)) = emit.ea_plan.scalar_field(emit.scope_id, bci)
        && let Some(vobj) = emit.virtual_objs.get(&alloc_key)
        && let Some(&(var, fkind)) = vobj.fields.get(&byte_offset)
    {
        let v = builder.use_var(var);
        return match fkind {
            FastFieldKind::Boolean
            | FastFieldKind::Byte
            | FastFieldKind::Char
            | FastFieldKind::Short
            | FastFieldKind::Int => stack.push_int(builder, v),
            FastFieldKind::Long => stack.push_long(builder, v),
            FastFieldKind::Float => stack.push_float(builder, v),
            FastFieldKind::Double => stack.push_double(builder, v),
            FastFieldKind::Reference => stack.push_object(builder, v),
        };
    }

    // Compile-time constant field folding (eliminates FieldIc loads, branches, and slow path).
    if let Some(resolved) = emit
        .inliner
        .resolve_instance_field(emit.declaring_class_ptr, cp_idx)
    {
        if let Some(owner) = resolved.owner {
            emit.ic_table.retain_owner(owner);
        }
        emit.emit_null_check(builder, locals, &refs, obj, bci)?;
        emit.barrier_elision.record_non_null(obj);
        let field_off = resolved.byte_offset as i32;
        if !resolved.is_volatile
            && let Some(cached) = emit.barrier_elision.known_field_load(obj, field_off)
        {
            let expected_ty = match kind {
                FieldKind::Int => types::I32,
                FieldKind::Long => types::I64,
                FieldKind::Float => types::F32,
                FieldKind::Double => types::F64,
                FieldKind::Object => emit.ptr_type,
            };
            if builder.func.dfg.value_type(cached) == expected_ty {
                match kind {
                    FieldKind::Int => stack.push_int(builder, cached)?,
                    FieldKind::Long => stack.push_long(builder, cached)?,
                    FieldKind::Float => stack.push_float(builder, cached)?,
                    FieldKind::Double => stack.push_double(builder, cached)?,
                    FieldKind::Object => stack.push_object(builder, cached)?,
                }
                return Ok(());
            }
        }
        let is_readonly =
            resolved.is_final && !emit.has_calls && emit.method_kind_flags != (1 << 30);
        let bits = if resolved.is_volatile {
            let addr = builder
                .ins()
                .iadd_imm_s(obj, i64::from(resolved.byte_offset));
            emit_volatile_field_load(builder, emit.ptr_type, addr, field_byte)
        } else {
            emit_plain_field_load(
                builder,
                emit.ptr_type,
                obj,
                field_off,
                field_byte,
                is_readonly,
            )
        };
        let pushed = push_field_bits(builder, stack, kind, bits)?;
        if !resolved.is_volatile {
            emit.barrier_elision
                .record_field_load(obj, field_off, pushed);
        }
        if descriptor.as_bytes() == b"[B" {
            emit.barrier_elision
                .record_type_id(pushed, emit.heap.type_id_byte_array);
        } else if descriptor.as_bytes() == b"[Z" {
            emit.barrier_elision
                .record_type_id(pushed, emit.heap.type_id_boolean_array);
        }
        return Ok(());
    }

    let ic_ptr = emit.next_field_ic(builder)?;
    if emit.in_throw_only_bytecode {
        let leaf_prev = emit
            .shadow
            .spill_and_link(builder, locals, &refs, &[obj], bci)?;
        let bci_v = builder.ins().iconst(types::I32, bci as i64);
        let cp_v = builder.ins().iconst(types::I32, i64::from(cp_idx));
        let obj64 = ptr_to_i64(builder, emit.ptr_type, obj);
        let call = builder.ins().call(
            emit.helpers.getfield_slow,
            &[
                emit.ctx_ptr,
                bci_v,
                emit.class_ptr,
                cp_v,
                obj64,
                ic_ptr,
                emit.ic_table_ptr,
            ],
        );
        emit.shadow.unlink_if_leaf(builder, leaf_prev);
        let slow_bits = builder.inst_results(call)[0];
        emit.emit_pending_exception_check_coop(builder, locals, stack, bci);
        emit.barrier_elision.on_safepoint_or_call();
        emit.barrier_elision.record_non_null(obj);
        let _ = push_field_bits(builder, stack, kind, slow_bits)?;
        return Ok(());
    }

    let state = builder
        .ins()
        .atomic_load(types::I32, MemFlagsData::trusted(), ic_ptr);
    // `state == 1` (normal) or `state == 2` (volatile); `0` (unresolved) and `3` (slow) bail out.
    let state_m1 = builder.ins().iadd_imm_s(state, -1);
    let fast_ok = builder
        .ins()
        .icmp_imm_s(IntCC::UnsignedLessThanOrEqual, state_m1, 1);
    let fast_block = builder.create_block();
    let slow_block = builder.create_block();
    let done_block = builder.create_block();
    builder.set_cold_block(slow_block);
    builder.append_block_param(done_block, types::I64);
    builder
        .ins()
        .brif(fast_ok, fast_block, &[], slow_block, &[]);
    builder.seal_block(fast_block);
    builder.seal_block(slow_block);

    builder.switch_to_block(fast_block);
    emit.emit_null_check(builder, locals, &refs, obj, bci)?;
    let off32 = builder.ins().load(
        types::I32,
        MemFlagsData::trusted(),
        ic_ptr,
        FieldIc::BYTE_OFFSET_OFFSET,
    );
    let off_ptr = i32_to_ptr_unsigned(builder, emit.ptr_type, off32);
    let addr = builder.ins().iadd(obj, off_ptr);
    let is_vol = builder
        .ins()
        .icmp_imm_s(IntCC::Equal, state, i64::from(FieldIc::READY_VOLATILE));
    let plain_load_block = builder.create_block();
    let vol_load_block = builder.create_block();
    builder
        .ins()
        .brif(is_vol, vol_load_block, &[], plain_load_block, &[]);

    builder.switch_to_block(plain_load_block);
    let plain_bits = emit_plain_field_load(builder, emit.ptr_type, addr, 0, field_byte, false);
    builder
        .ins()
        .jump(done_block, &[BlockArg::Value(plain_bits)]);

    builder.switch_to_block(vol_load_block);
    let vol_bits = emit_volatile_field_load(builder, emit.ptr_type, addr, field_byte);
    builder.ins().jump(done_block, &[BlockArg::Value(vol_bits)]);

    builder.switch_to_block(slow_block);
    let leaf_prev = emit
        .shadow
        .spill_and_link(builder, locals, &refs, &[obj], bci)?;
    let bci_v = builder.ins().iconst(types::I32, bci as i64);
    let cp_v = builder.ins().iconst(types::I32, i64::from(cp_idx));
    let obj64 = ptr_to_i64(builder, emit.ptr_type, obj);
    let call = builder.ins().call(
        emit.helpers.getfield_slow,
        &[
            emit.ctx_ptr,
            bci_v,
            emit.class_ptr,
            cp_v,
            obj64,
            ic_ptr,
            emit.ic_table_ptr,
        ],
    );
    emit.shadow.unlink_if_leaf(builder, leaf_prev);
    let slow_bits = builder.inst_results(call)[0];
    emit.emit_pending_exception_check_coop(builder, locals, stack, bci);
    builder
        .ins()
        .jump(done_block, &[BlockArg::Value(slow_bits)]);

    builder.switch_to_block(done_block);
    emit.barrier_elision.on_safepoint_or_call();
    emit.barrier_elision.record_non_null(obj);
    let bits = builder.block_params(done_block)[0];
    let pushed = push_field_bits(builder, stack, kind, bits)?;
    if descriptor.as_bytes() == b"[B" {
        emit.barrier_elision
            .record_type_id(pushed, emit.heap.type_id_byte_array);
    } else if descriptor.as_bytes() == b"[Z" {
        emit.barrier_elision
            .record_type_id(pushed, emit.heap.type_id_boolean_array);
    }
    Ok(())
}

pub(super) fn emit_putfield(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    bci: usize,
    cp_idx: u16,
) -> Result<()> {
    let descriptor = resolve_field_descriptor(emit.constant_pool, cp_idx)?;
    let kind = FieldKind::from_descriptor(descriptor)?;
    let field_byte = descriptor.as_bytes().first().copied().unwrap_or(b'I');
    let val = pop_field_value(builder, stack, kind)?;
    let obj = stack.pop_object(builder)?;
    let refs = stack_live_refs(stack);

    // Escape Analysis Scalar Replacement: write directly into Cranelift SSA variable with
    // exact JVM sub-int narrowing and zero memory/barrier traffic!
    if let Some((alloc_key, byte_offset, _)) = emit.ea_plan.scalar_field(emit.scope_id, bci)
        && let Some(vobj) = emit.virtual_objs.get(&alloc_key)
        && let Some(&(var, fkind)) = vobj.fields.get(&byte_offset)
    {
        let stored = match fkind {
            FastFieldKind::Boolean => builder.ins().band_imm_s(val, 1),
            FastFieldKind::Byte => {
                let b = builder.ins().ireduce(types::I8, val);
                builder.ins().sextend(types::I32, b)
            }
            FastFieldKind::Char => builder.ins().band_imm_s(val, 0xFFFF),
            FastFieldKind::Short => {
                let s = builder.ins().ireduce(types::I16, val);
                builder.ins().sextend(types::I32, s)
            }
            _ => val,
        };
        builder.def_var(var, stored);
        return Ok(());
    }

    // Compile-time constant field folding (preserves JVMS final-field write checks).
    if let Some(resolved) = emit
        .inliner
        .resolve_instance_field(emit.declaring_class_ptr, cp_idx)
        && (!resolved.is_final
            || (emit.method_kind_flags == (1 << 30)
                && emit.declaring_class_ptr == resolved.declaring_class_ptr))
    {
        if let Some(owner) = resolved.owner {
            emit.ic_table.retain_owner(owner);
        }
        let extra_for_npe: &[Value] = if matches!(kind, FieldKind::Object) {
            &[val]
        } else {
            &[]
        };
        let mut npe_refs = refs.clone();
        npe_refs.extend_from_slice(extra_for_npe);
        emit.emit_null_check(builder, locals, &npe_refs, obj, bci)?;
        emit.barrier_elision.record_non_null(obj);
        let field_off = resolved.byte_offset as i32;
        if matches!(kind, FieldKind::Object) {
            let addr = builder
                .ins()
                .iadd_imm_s(obj, i64::from(resolved.byte_offset));
            emit.emit_ref_store_with_barrier(
                builder,
                locals,
                &refs,
                &[obj, val],
                obj,
                addr,
                Some(resolved.byte_offset),
                val,
                bci,
                resolved.is_volatile,
                resolved.in_arena,
            )?;
        } else if resolved.is_volatile {
            let addr = builder
                .ins()
                .iadd_imm_s(obj, i64::from(resolved.byte_offset));
            emit_volatile_field_store(builder, addr, val, field_byte);
        } else {
            emit_plain_field_store(builder, obj, field_off, val, field_byte);
        }
        emit.barrier_elision.invalidate_field_offset(field_off);
        if !resolved.is_volatile && matches!(field_byte, b'I' | b'J' | b'F' | b'D' | b'L' | b'[') {
            emit.barrier_elision.record_field_load(obj, field_off, val);
        }
        return Ok(());
    }

    let ic_ptr = emit.next_field_ic(builder)?;

    let state = builder
        .ins()
        .atomic_load(types::I32, MemFlagsData::trusted(), ic_ptr);
    let state_m1 = builder.ins().iadd_imm_s(state, -1);
    let fast_ok = builder
        .ins()
        .icmp_imm_s(IntCC::UnsignedLessThanOrEqual, state_m1, 1);
    let fast_block = builder.create_block();
    let slow_block = builder.create_block();
    let done_block = builder.create_block();
    builder.set_cold_block(slow_block);
    builder
        .ins()
        .brif(fast_ok, fast_block, &[], slow_block, &[]);

    builder.switch_to_block(fast_block);
    let extra_for_npe: &[Value] = if matches!(kind, FieldKind::Object) {
        &[val]
    } else {
        &[]
    };
    let mut npe_refs = refs.clone();
    npe_refs.extend_from_slice(extra_for_npe);
    emit.emit_null_check(builder, locals, &npe_refs, obj, bci)?;
    let off32 = builder.ins().load(
        types::I32,
        MemFlagsData::trusted(),
        ic_ptr,
        FieldIc::BYTE_OFFSET_OFFSET,
    );
    let off_ptr = i32_to_ptr_unsigned(builder, emit.ptr_type, off32);
    let addr = builder.ins().iadd(obj, off_ptr);
    let is_vol = builder
        .ins()
        .icmp_imm_s(IntCC::Equal, state, i64::from(FieldIc::READY_VOLATILE));

    if matches!(kind, FieldKind::Object) {
        let vol_block = builder.create_block();
        let plain_block = builder.create_block();
        builder.ins().brif(is_vol, vol_block, &[], plain_block, &[]);

        builder.switch_to_block(plain_block);
        emit.emit_ref_store_with_barrier(
            builder,
            locals,
            &refs,
            &[obj, val],
            obj,
            addr,
            None,
            val,
            bci,
            false,
            false,
        )?;
        builder.ins().jump(done_block, &[]);

        builder.switch_to_block(vol_block);
        emit.emit_ref_store_with_barrier(
            builder,
            locals,
            &refs,
            &[obj, val],
            obj,
            addr,
            None,
            val,
            bci,
            true,
            false,
        )?;
    } else {
        let vol_store_block = builder.create_block();
        let plain_store_block = builder.create_block();
        builder
            .ins()
            .brif(is_vol, vol_store_block, &[], plain_store_block, &[]);

        builder.switch_to_block(plain_store_block);
        emit_plain_field_store(builder, addr, 0, val, field_byte);
        builder.ins().jump(done_block, &[]);

        builder.switch_to_block(vol_store_block);
        emit_volatile_field_store(builder, addr, val, field_byte);
    }
    builder.ins().jump(done_block, &[]);

    builder.switch_to_block(slow_block);
    let extra_slow: &[Value] = if matches!(kind, FieldKind::Object) {
        &[obj, val]
    } else {
        &[obj]
    };
    let leaf_prev = emit
        .shadow
        .spill_and_link(builder, locals, &refs, extra_slow, bci)?;
    let bci_v = builder
        .ins()
        .iconst(types::I32, i64::from((bci as i32) | emit.method_kind_flags));
    let cp_v = builder.ins().iconst(types::I32, i64::from(cp_idx));
    let val_bits = kind.bits(builder, val);
    let obj64 = ptr_to_i64(builder, emit.ptr_type, obj);
    builder.ins().call(
        emit.helpers.putfield_slow,
        &[
            emit.ctx_ptr,
            bci_v,
            emit.class_ptr,
            cp_v,
            obj64,
            val_bits,
            ic_ptr,
            emit.ic_table_ptr,
        ],
    );
    emit.shadow.unlink_if_leaf(builder, leaf_prev);
    emit.emit_pending_exception_check_coop(builder, locals, stack, bci);
    builder.ins().jump(done_block, &[]);

    builder.switch_to_block(done_block);
    emit.barrier_elision.on_safepoint_or_call();
    emit.barrier_elision.record_non_null(obj);
    Ok(())
}

pub(super) fn emit_getstatic(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    bci: usize,
    cp_idx: u16,
) -> Result<()> {
    let descriptor = resolve_field_descriptor(emit.constant_pool, cp_idx)?;
    let kind = FieldKind::from_descriptor(descriptor)?;
    let refs = stack_live_refs(stack);

    if let Some(resolved) = emit
        .inliner
        .resolve_static_field(emit.declaring_class_ptr, cp_idx)
    {
        if let Some(owner) = resolved.owner {
            emit.ic_table.retain_owner(owner);
        }
        if let Some(const_bits) = resolved.constant_bits {
            let bits = builder.ins().iconst(types::I64, const_bits as i64);
            let pushed = push_field_bits(builder, stack, kind, bits)?;
            if matches!(kind, FieldKind::Object) && const_bits != 0 {
                emit.barrier_elision.record_non_null(pushed);
            }
            return Ok(());
        }
        let cell_ptr = builder
            .ins()
            .iconst(emit.ptr_type, resolved.cell_ptr as i64);
        let static_flags =
            if resolved.is_final && !resolved.is_volatile && emit.method_kind_flags != (1 << 29) {
                MemFlagsData::trusted().with_readonly(true)
            } else {
                MemFlagsData::trusted()
            };
        let bits = if resolved.is_volatile {
            builder
                .ins()
                .atomic_load(types::I64, MemFlagsData::trusted(), cell_ptr)
        } else {
            builder.ins().load(types::I64, static_flags, cell_ptr, 0)
        };
        let pushed = push_field_bits(builder, stack, kind, bits)?;
        if descriptor.as_bytes() == b"[B" {
            emit.barrier_elision
                .record_type_id(pushed, emit.heap.type_id_byte_array);
        } else if descriptor.as_bytes() == b"[Z" {
            emit.barrier_elision
                .record_type_id(pushed, emit.heap.type_id_boolean_array);
        }
        return Ok(());
    }

    let ic_ptr = emit.next_static_ic(builder)?;
    if emit.in_throw_only_bytecode {
        let leaf_prev = emit
            .shadow
            .spill_and_link(builder, locals, &refs, &[], bci)?;
        let bci_v = builder.ins().iconst(types::I32, bci as i64);
        let cp_v = builder.ins().iconst(types::I32, i64::from(cp_idx));
        let call = builder.ins().call(
            emit.helpers.getstatic_slow,
            &[
                emit.ctx_ptr,
                bci_v,
                emit.class_ptr,
                cp_v,
                ic_ptr,
                emit.ic_table_ptr,
            ],
        );
        emit.shadow.unlink_if_leaf(builder, leaf_prev);
        let slow_bits = builder.inst_results(call)[0];
        emit.emit_pending_exception_check_coop(builder, locals, stack, bci);
        emit.barrier_elision.on_safepoint_or_call();
        let _ = push_field_bits(builder, stack, kind, slow_bits)?;
        return Ok(());
    }

    let state = builder
        .ins()
        .atomic_load(types::I32, MemFlagsData::trusted(), ic_ptr);
    let ready = builder
        .ins()
        .icmp_imm_s(IntCC::Equal, state, i64::from(StaticIc::READY));
    let fast_block = builder.create_block();
    let slow_block = builder.create_block();
    let done_block = builder.create_block();
    builder.set_cold_block(slow_block);
    builder.append_block_param(done_block, types::I64);
    builder.ins().brif(ready, fast_block, &[], slow_block, &[]);
    builder.seal_block(fast_block);
    builder.seal_block(slow_block);

    builder.switch_to_block(fast_block);
    let cell_ptr = builder.ins().load(
        emit.ptr_type,
        MemFlagsData::trusted(),
        ic_ptr,
        emit.abi.static_ic_cell_ptr,
    );
    let is_vol = builder.ins().load(
        types::I32,
        MemFlagsData::trusted(),
        ic_ptr,
        StaticIc::VOLATILE_OFFSET,
    );
    let vol_load = builder.create_block();
    let plain_load = builder.create_block();
    builder.ins().brif(is_vol, vol_load, &[], plain_load, &[]);
    builder.switch_to_block(plain_load);
    let plain_bits = builder
        .ins()
        .load(types::I64, MemFlagsData::trusted(), cell_ptr, 0);
    builder
        .ins()
        .jump(done_block, &[BlockArg::Value(plain_bits)]);
    builder.switch_to_block(vol_load);
    let vol_bits = builder
        .ins()
        .atomic_load(types::I64, MemFlagsData::trusted(), cell_ptr);
    builder.ins().jump(done_block, &[BlockArg::Value(vol_bits)]);

    builder.switch_to_block(slow_block);
    let leaf_prev = emit
        .shadow
        .spill_and_link(builder, locals, &refs, &[], bci)?;
    let bci_v = builder.ins().iconst(types::I32, bci as i64);
    let cp_v = builder.ins().iconst(types::I32, i64::from(cp_idx));
    let call = builder.ins().call(
        emit.helpers.getstatic_slow,
        &[
            emit.ctx_ptr,
            bci_v,
            emit.class_ptr,
            cp_v,
            ic_ptr,
            emit.ic_table_ptr,
        ],
    );
    emit.shadow.unlink_if_leaf(builder, leaf_prev);
    let slow_bits = builder.inst_results(call)[0];
    emit.emit_pending_exception_check_coop(builder, locals, stack, bci);
    builder
        .ins()
        .jump(done_block, &[BlockArg::Value(slow_bits)]);

    builder.switch_to_block(done_block);
    emit.barrier_elision.on_safepoint_or_call();
    let bits = builder.block_params(done_block)[0];
    let _ = push_field_bits(builder, stack, kind, bits)?;
    Ok(())
}

pub(super) fn emit_putstatic(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    bci: usize,
    cp_idx: u16,
) -> Result<()> {
    let descriptor = resolve_field_descriptor(emit.constant_pool, cp_idx)?;
    let kind = FieldKind::from_descriptor(descriptor)?;
    let field_byte = descriptor.as_bytes().first().copied().unwrap_or(b'I');
    let val = pop_field_value(builder, stack, kind)?;
    let refs = stack_live_refs(stack);

    if !matches!(kind, FieldKind::Object)
        && let Some(resolved) = emit
            .inliner
            .resolve_static_field(emit.declaring_class_ptr, cp_idx)
        && (!resolved.is_final
            || (emit.method_kind_flags == (1 << 29)
                && emit.declaring_class_ptr == resolved.declaring_class_ptr))
    {
        if let Some(owner) = resolved.owner {
            emit.ic_table.retain_owner(owner);
        }
        let normalized = emit_normalize_static_primitive(builder, field_byte, kind, val);
        let cell_ptr = builder
            .ins()
            .iconst(emit.ptr_type, resolved.cell_ptr as i64);
        if resolved.is_volatile {
            builder
                .ins()
                .atomic_store(MemFlagsData::trusted(), normalized, cell_ptr);
        } else {
            builder
                .ins()
                .store(MemFlagsData::trusted(), normalized, cell_ptr, 0);
        }
        return Ok(());
    }

    let ic_ptr = emit.next_static_ic(builder)?;

    if matches!(kind, FieldKind::Object) {
        // Static reference stores update rooted `StaticFieldStorage::value` + `raw` mirror.
        let leaf_prev = emit
            .shadow
            .spill_and_link(builder, locals, &refs, &[val], bci)?;
        let bci_v = builder
            .ins()
            .iconst(types::I32, i64::from((bci as i32) | emit.method_kind_flags));
        let cp_v = builder.ins().iconst(types::I32, i64::from(cp_idx));
        let val64 = ptr_to_i64(builder, emit.ptr_type, val);
        builder.ins().call(
            emit.helpers.putstatic_slow,
            &[
                emit.ctx_ptr,
                bci_v,
                emit.class_ptr,
                cp_v,
                val64,
                ic_ptr,
                emit.ic_table_ptr,
            ],
        );
        emit.shadow.unlink_if_leaf(builder, leaf_prev);
        emit.emit_pending_exception_check_coop(builder, locals, stack, bci);
        emit.barrier_elision.on_safepoint_or_call();
        return Ok(());
    }

    let state = builder
        .ins()
        .atomic_load(types::I32, MemFlagsData::trusted(), ic_ptr);
    let ready = builder
        .ins()
        .icmp_imm_s(IntCC::Equal, state, i64::from(StaticIc::READY));
    let fast_block = builder.create_block();
    let slow_block = builder.create_block();
    let done_block = builder.create_block();
    builder.set_cold_block(slow_block);
    builder.ins().brif(ready, fast_block, &[], slow_block, &[]);

    builder.switch_to_block(fast_block);
    let normalized = emit_normalize_static_primitive(builder, field_byte, kind, val);
    let cell_ptr = builder.ins().load(
        emit.ptr_type,
        MemFlagsData::trusted(),
        ic_ptr,
        emit.abi.static_ic_cell_ptr,
    );
    let is_vol = builder.ins().load(
        types::I32,
        MemFlagsData::trusted(),
        ic_ptr,
        StaticIc::VOLATILE_OFFSET,
    );
    let vol_store = builder.create_block();
    let plain_store = builder.create_block();
    builder.ins().brif(is_vol, vol_store, &[], plain_store, &[]);
    builder.switch_to_block(plain_store);
    builder
        .ins()
        .store(MemFlagsData::trusted(), normalized, cell_ptr, 0);
    builder.ins().jump(done_block, &[]);

    builder.switch_to_block(vol_store);
    builder
        .ins()
        .atomic_store(MemFlagsData::trusted(), normalized, cell_ptr);
    builder.ins().jump(done_block, &[]);

    builder.switch_to_block(slow_block);
    let leaf_prev = emit
        .shadow
        .spill_and_link(builder, locals, &refs, &[], bci)?;
    let bci_v = builder
        .ins()
        .iconst(types::I32, i64::from((bci as i32) | emit.method_kind_flags));
    let cp_v = builder.ins().iconst(types::I32, i64::from(cp_idx));
    let val_bits = kind.bits(builder, val);
    builder.ins().call(
        emit.helpers.putstatic_slow,
        &[
            emit.ctx_ptr,
            bci_v,
            emit.class_ptr,
            cp_v,
            val_bits,
            ic_ptr,
            emit.ic_table_ptr,
        ],
    );
    emit.shadow.unlink_if_leaf(builder, leaf_prev);
    emit.emit_pending_exception_check_coop(builder, locals, stack, bci);
    builder.ins().jump(done_block, &[]);

    builder.switch_to_block(done_block);
    emit.barrier_elision.on_safepoint_or_call();
    Ok(())
}

pub(super) fn emit_checkcast(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    bci: usize,
    cp_idx: u16,
) -> Result<()> {
    let obj = stack.pop_object(builder)?;
    let refs = stack_live_refs(stack);
    let ic_ptr = emit.next_type_check_ic(builder)?;
    if emit.in_throw_only_bytecode {
        let leaf_prev = emit
            .shadow
            .spill_and_link(builder, locals, &refs, &[obj], bci)?;
        let bci_v = builder.ins().iconst(types::I32, bci as i64);
        let cp_v = builder.ins().iconst(types::I32, i64::from(cp_idx));
        let obj64 = ptr_to_i64(builder, emit.ptr_type, obj);
        builder.ins().call(
            emit.helpers.checkcast_slow,
            &[
                emit.ctx_ptr,
                bci_v,
                emit.class_ptr,
                cp_v,
                obj64,
                ic_ptr,
                emit.ic_table_ptr,
            ],
        );
        emit.shadow.unlink_if_leaf(builder, leaf_prev);
        emit.emit_pending_exception_check_coop(builder, locals, stack, bci);
        emit.barrier_elision.on_safepoint_or_call();
        return stack.push_object(builder, obj);
    }

    let non_null = builder.create_block();
    let slow_block = builder.create_block();
    let done_block = builder.create_block();
    builder.set_cold_block(slow_block);
    builder.ins().brif(obj, non_null, &[], done_block, &[]);
    builder.seal_block(non_null);

    builder.switch_to_block(non_null);
    let state = builder
        .ins()
        .atomic_load(types::I32, MemFlagsData::trusted(), ic_ptr);
    let is_any = builder
        .ins()
        .icmp_imm_s(IntCC::Equal, state, i64::from(TypeCheckIc::ANY_OBJECT));
    let check_tid = builder.create_block();
    builder.ins().brif(is_any, done_block, &[], check_tid, &[]);

    builder.switch_to_block(check_tid);
    let resolved =
        builder
            .ins()
            .icmp_imm_s(IntCC::NotEqual, state, i64::from(TypeCheckIc::UNRESOLVED));
    let cmp_block = builder.create_block();
    builder
        .ins()
        .brif(resolved, cmp_block, &[], slow_block, &[]);

    builder.switch_to_block(cmp_block);
    let actual_tid = builder.ins().load(
        types::I32,
        MemFlagsData::trusted().with_readonly(true),
        obj,
        emit.heap.type_id_offset as i32,
    );
    let target_tid = builder.ins().load(
        types::I32,
        MemFlagsData::trusted(),
        ic_ptr,
        TypeCheckIc::TARGET_TYPE_ID_OFFSET,
    );
    let eq = builder.ins().icmp(IntCC::Equal, actual_tid, target_tid);
    let probe_entry = builder.create_block();
    builder.ins().brif(eq, done_block, &[], probe_entry, &[]);

    // Probe positive subtype cache (`pos_tids[0..TYPE_CHECK_CACHE_LEN]`) for interfaces,
    // abstract classes, and concrete superclasses. Slots fill contiguously; 0 means stop.
    let mut cur_probe = probe_entry;
    for slot in 0..TYPE_CHECK_CACHE_LEN {
        builder.switch_to_block(cur_probe);
        let pos_addr = builder
            .ins()
            .iadd_imm_s(ic_ptr, i64::from(TypeCheckIc::pos_tid_offset(slot)));
        let cached_tid = builder
            .ins()
            .atomic_load(types::I32, MemFlagsData::trusted(), pos_addr);
        let pos_eq = builder.ins().icmp(IntCC::Equal, actual_tid, cached_tid);
        if slot + 1 < TYPE_CHECK_CACHE_LEN {
            let miss_block = builder.create_block();
            builder.ins().brif(pos_eq, done_block, &[], miss_block, &[]);
            builder.switch_to_block(miss_block);
            let next_probe = builder.create_block();
            builder
                .ins()
                .brif(cached_tid, next_probe, &[], slow_block, &[]);
            cur_probe = next_probe;
        } else {
            builder.ins().brif(pos_eq, done_block, &[], slow_block, &[]);
        }
    }

    builder.switch_to_block(slow_block);
    let leaf_prev = emit
        .shadow
        .spill_and_link(builder, locals, &refs, &[obj], bci)?;
    let bci_v = builder.ins().iconst(types::I32, bci as i64);
    let cp_v = builder.ins().iconst(types::I32, i64::from(cp_idx));
    let obj64 = ptr_to_i64(builder, emit.ptr_type, obj);
    builder.ins().call(
        emit.helpers.checkcast_slow,
        &[
            emit.ctx_ptr,
            bci_v,
            emit.class_ptr,
            cp_v,
            obj64,
            ic_ptr,
            emit.ic_table_ptr,
        ],
    );
    emit.shadow.unlink_if_leaf(builder, leaf_prev);
    emit.emit_pending_exception_check_coop(builder, locals, stack, bci);
    builder.ins().jump(done_block, &[]);

    builder.seal_block(done_block);
    builder.switch_to_block(done_block);
    emit.barrier_elision.on_safepoint_or_call();
    stack.push_object(builder, obj)
}

pub(super) fn emit_instanceof(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    bci: usize,
    cp_idx: u16,
) -> Result<()> {
    let obj = stack.pop_object(builder)?;
    let refs = stack_live_refs(stack);
    let ic_ptr = emit.next_type_check_ic(builder)?;
    if emit.in_throw_only_bytecode {
        let leaf_prev = emit
            .shadow
            .spill_and_link(builder, locals, &refs, &[obj], bci)?;
        let bci_v = builder.ins().iconst(types::I32, bci as i64);
        let cp_v = builder.ins().iconst(types::I32, i64::from(cp_idx));
        let obj64 = ptr_to_i64(builder, emit.ptr_type, obj);
        let call = builder.ins().call(
            emit.helpers.instanceof_slow,
            &[
                emit.ctx_ptr,
                bci_v,
                emit.class_ptr,
                cp_v,
                obj64,
                ic_ptr,
                emit.ic_table_ptr,
            ],
        );
        let slow_val = builder.inst_results(call)[0];
        emit.shadow.unlink_if_leaf(builder, leaf_prev);
        emit.emit_pending_exception_check_coop(builder, locals, stack, bci);
        emit.barrier_elision.on_safepoint_or_call();
        return stack.push_int(builder, slow_val);
    }

    let non_null = builder.create_block();
    let slow_block = builder.create_block();
    let done_block = builder.create_block();
    builder.set_cold_block(slow_block);
    builder.append_block_param(done_block, types::I32);

    let zero32 = builder.ins().iconst(types::I32, 0);
    builder
        .ins()
        .brif(obj, non_null, &[], done_block, &[BlockArg::Value(zero32)]);

    builder.switch_to_block(non_null);
    let state = builder
        .ins()
        .atomic_load(types::I32, MemFlagsData::trusted(), ic_ptr);
    let one32 = builder.ins().iconst(types::I32, 1);
    let is_any = builder
        .ins()
        .icmp_imm_s(IntCC::Equal, state, i64::from(TypeCheckIc::ANY_OBJECT));
    let check_tid = builder.create_block();
    builder.ins().brif(
        is_any,
        done_block,
        &[BlockArg::Value(one32)],
        check_tid,
        &[],
    );

    builder.switch_to_block(check_tid);
    let resolved =
        builder
            .ins()
            .icmp_imm_s(IntCC::NotEqual, state, i64::from(TypeCheckIc::UNRESOLVED));
    let cmp_block = builder.create_block();
    builder
        .ins()
        .brif(resolved, cmp_block, &[], slow_block, &[]);

    builder.switch_to_block(cmp_block);
    let actual_tid = builder.ins().load(
        types::I32,
        MemFlagsData::trusted().with_readonly(true),
        obj,
        emit.heap.type_id_offset as i32,
    );
    let target_tid = builder.ins().load(
        types::I32,
        MemFlagsData::trusted(),
        ic_ptr,
        TypeCheckIc::TARGET_TYPE_ID_OFFSET,
    );
    let eq = builder.ins().icmp(IntCC::Equal, actual_tid, target_tid);
    let mismatch = builder.create_block();
    builder
        .ins()
        .brif(eq, done_block, &[BlockArg::Value(one32)], mismatch, &[]);

    builder.switch_to_block(mismatch);
    // Exact iff states (3 = primitive array, 4 = final non-array class) definitely return 0.
    let state_m3 = builder
        .ins()
        .iadd_imm_s(state, -i64::from(TypeCheckIc::EXACT_IFF_PRIM_ARRAY));
    let is_iff = builder
        .ins()
        .icmp_imm_u(IntCC::UnsignedLessThanOrEqual, state_m3, 1);
    let probe_entry = builder.create_block();
    builder.ins().brif(
        is_iff,
        done_block,
        &[BlockArg::Value(zero32)],
        probe_entry,
        &[],
    );

    let mut cur_probe = probe_entry;
    for slot in 0..TYPE_CHECK_CACHE_LEN {
        builder.switch_to_block(cur_probe);
        let pos_addr = builder
            .ins()
            .iadd_imm_s(ic_ptr, i64::from(TypeCheckIc::pos_tid_offset(slot)));
        let cached_tid = builder
            .ins()
            .atomic_load(types::I32, MemFlagsData::trusted(), pos_addr);
        let pos_eq = builder.ins().icmp(IntCC::Equal, actual_tid, cached_tid);
        if slot + 1 < TYPE_CHECK_CACHE_LEN {
            let miss_block = builder.create_block();
            builder.ins().brif(
                pos_eq,
                done_block,
                &[BlockArg::Value(one32)],
                miss_block,
                &[],
            );
            builder.switch_to_block(miss_block);
            let next_probe = builder.create_block();
            builder
                .ins()
                .brif(cached_tid, next_probe, &[], slow_block, &[]);
            cur_probe = next_probe;
        } else {
            builder.ins().brif(
                pos_eq,
                done_block,
                &[BlockArg::Value(one32)],
                slow_block,
                &[],
            );
        }
    }

    builder.switch_to_block(slow_block);
    let leaf_prev = emit
        .shadow
        .spill_and_link(builder, locals, &refs, &[obj], bci)?;
    let bci_v = builder.ins().iconst(types::I32, bci as i64);
    let cp_v = builder.ins().iconst(types::I32, i64::from(cp_idx));
    let obj64 = ptr_to_i64(builder, emit.ptr_type, obj);
    let call = builder.ins().call(
        emit.helpers.instanceof_slow,
        &[
            emit.ctx_ptr,
            bci_v,
            emit.class_ptr,
            cp_v,
            obj64,
            ic_ptr,
            emit.ic_table_ptr,
        ],
    );
    let slow_val = builder.inst_results(call)[0];
    emit.shadow.unlink_if_leaf(builder, leaf_prev);
    emit.emit_pending_exception_check_coop(builder, locals, stack, bci);
    builder.ins().jump(done_block, &[BlockArg::Value(slow_val)]);

    builder.seal_block(done_block);
    builder.switch_to_block(done_block);
    emit.barrier_elision.on_safepoint_or_call();
    let result = builder.block_params(done_block)[0];
    stack.push_int(builder, result)
}

pub(super) fn emit_ldc(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    bci: usize,
    cp_idx: u16,
) -> Result<()> {
    match emit.constant_pool.try_get(cp_idx)? {
        Constant::Integer(v) => {
            let c = builder.ins().iconst(types::I32, i64::from(*v));
            stack.push_int(builder, c)
        }
        Constant::Float(v) => {
            let c = builder.ins().f32const(*v);
            stack.push_float(builder, c)
        }
        Constant::Long(v) => {
            let c = builder.ins().iconst(types::I64, *v);
            stack.push_long(builder, c)
        }
        Constant::Double(v) => {
            let c = builder.ins().f64const(*v);
            stack.push_double(builder, c)
        }
        _ => {
            let refs = stack_live_refs(stack);
            let ic_ptr = emit.next_ldc_ic(builder)?;
            if emit.in_throw_only_bytecode {
                let leaf_prev = emit
                    .shadow
                    .spill_and_link(builder, locals, &refs, &[], bci)?;
                let bci_v = builder.ins().iconst(types::I32, bci as i64);
                let cp_v = builder.ins().iconst(types::I32, i64::from(cp_idx));
                let call = builder.ins().call(
                    emit.helpers.ldc_slow,
                    &[
                        emit.ctx_ptr,
                        bci_v,
                        emit.class_ptr,
                        cp_v,
                        ic_ptr,
                        emit.ic_table_ptr,
                    ],
                );
                let slow_obj = i64_to_ptr(builder, emit.ptr_type, builder.inst_results(call)[0]);
                emit.shadow.unlink_if_leaf(builder, leaf_prev);
                emit.emit_pending_exception_check_coop(builder, locals, stack, bci);
                emit.barrier_elision.on_safepoint_or_call();
                return stack.push_object(builder, slow_obj);
            }
            let cached = builder
                .ins()
                .atomic_load(types::I64, MemFlagsData::trusted(), ic_ptr);
            let slow_block = builder.create_block();
            builder.set_cold_block(slow_block);
            let done_block = builder.create_block();
            builder.append_block_param(done_block, types::I64);
            builder.ins().brif(
                cached,
                done_block,
                &[BlockArg::Value(cached)],
                slow_block,
                &[],
            );
            builder.seal_block(slow_block);

            builder.switch_to_block(slow_block);
            let leaf_prev = emit
                .shadow
                .spill_and_link(builder, locals, &refs, &[], bci)?;
            let bci_v = builder.ins().iconst(types::I32, bci as i64);
            let cp_v = builder.ins().iconst(types::I32, i64::from(cp_idx));
            let call = builder.ins().call(
                emit.helpers.ldc_slow,
                &[
                    emit.ctx_ptr,
                    bci_v,
                    emit.class_ptr,
                    cp_v,
                    ic_ptr,
                    emit.ic_table_ptr,
                ],
            );
            let slow_obj = builder.inst_results(call)[0];
            emit.shadow.unlink_if_leaf(builder, leaf_prev);
            emit.emit_pending_exception_check_coop(builder, locals, stack, bci);
            builder.ins().jump(done_block, &[BlockArg::Value(slow_obj)]);

            builder.seal_block(done_block);
            builder.switch_to_block(done_block);
            emit.barrier_elision.on_safepoint_or_call();
            let raw_obj = builder.block_params(done_block)[0];
            let obj = i64_to_ptr(builder, emit.ptr_type, raw_obj);
            stack.push_object(builder, obj)
        }
    }
}
