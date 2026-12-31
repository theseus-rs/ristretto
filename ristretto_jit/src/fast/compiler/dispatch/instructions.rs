//! Single-bytecode JVM instruction lowering and guarded integer/long division emitters.

use super::super::array_alloc::{
    ArrayElemKind, emit_aastore, emit_anewarray, emit_array_load, emit_arraylength,
    emit_multianewarray, emit_new, emit_newarray, emit_prim_array_store,
};
use super::super::calls::{emit_invoke, emit_invokedynamic};
use super::super::fields::{
    emit_checkcast, emit_getfield, emit_getstatic, emit_instanceof, emit_ldc, emit_putfield,
    emit_putstatic,
};
use super::super::{
    EmitCtx, emit_inline_thin_monitorenter, emit_inline_thin_monitorexit, ptr_to_i64,
};
use super::stack_live_refs;
use crate::Error::{InvalidBlockAddress, UnsupportedInstruction};
use crate::Result;
use crate::instruction::{
    CallTarget, aconst_null, aload_ref, aload_ref_0, aload_ref_1, aload_ref_2, aload_ref_3,
    aload_ref_w, astore_ref, astore_ref_0, astore_ref_1, astore_ref_2, astore_ref_3, astore_ref_w,
    bipush, breakpoint, d2f, d2i, d2l, dadd, dcmpg, dcmpl, dconst_0, dconst_1, ddiv, dload,
    dload_0, dload_1, dload_2, dload_3, dload_w, dmul, dneg, dstore, dstore_0, dstore_1, dstore_2,
    dstore_3, dstore_w, dsub, dup, dup_x1, dup_x2, dup2, dup2_x1, dup2_x2, f2d, f2i, f2l, fadd,
    fcmpg, fcmpl, fconst_0, fconst_1, fconst_2, fdiv, fload, fload_0, fload_1, fload_2, fload_3,
    fload_w, fmul, fneg, fstore, fstore_0, fstore_1, fstore_2, fstore_3, fstore_w, fsub, goto,
    goto_w, i2b, i2c, i2d, i2f, i2l, i2s, iadd, iand, iconst_0, iconst_1, iconst_2, iconst_3,
    iconst_4, iconst_5, iconst_m1, if_acmpeq, if_acmpne, if_icmpeq, if_icmpge, if_icmpgt,
    if_icmple, if_icmplt, if_icmpne, ifeq, ifge, ifgt, ifle, iflt, ifne, ifnonnull, ifnull, iinc,
    iinc_w, iload, iload_0, iload_1, iload_2, iload_3, iload_w, impdep1, impdep2, imul, ineg, ior,
    ishl, ishr, istore, istore_0, istore_1, istore_2, istore_3, istore_w, isub, iushr, ixor, l2d,
    l2f, l2i, ladd, land, lcmp, lconst_0, lconst_1, lload, lload_0, lload_1, lload_2, lload_3,
    lload_w, lmul, lneg, lookupswitch, lor, lshl, lshr, lstore, lstore_0, lstore_1, lstore_2,
    lstore_3, lstore_w, lsub, lushr, lxor, nop, pop, pop2, sipush, swap, tableswitch, wide,
};
use crate::local_variables::LocalVariables;
use crate::operand_stack::OperandStack;
use ahash::AHashMap;
use cranelift::codegen::ir::{BlockArg, InstructionData, MemFlagsData, Opcode, ValueDef};
use cranelift::prelude::*;
use ristretto_classfile::BaseType;
use ristretto_classfile::attributes::Instruction;

pub(super) fn emit_instruction(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    blocks: &AHashMap<usize, Block>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    bci: usize,
    instruction: &Instruction,
) -> Result<()> {
    match instruction {
        Instruction::Nop => nop(),
        Instruction::Aconst_null => {
            aconst_null(builder, stack)?;
            if let Some(&null_val) = stack.as_slice().last() {
                emit.barrier_elision.record_known_null(null_val);
            }
        }
        Instruction::Iconst_m1 => iconst_m1(builder, stack)?,
        Instruction::Iconst_0 => iconst_0(builder, stack)?,
        Instruction::Iconst_1 => iconst_1(builder, stack)?,
        Instruction::Iconst_2 => iconst_2(builder, stack)?,
        Instruction::Iconst_3 => iconst_3(builder, stack)?,
        Instruction::Iconst_4 => iconst_4(builder, stack)?,
        Instruction::Iconst_5 => iconst_5(builder, stack)?,
        Instruction::Lconst_0 => lconst_0(builder, stack)?,
        Instruction::Lconst_1 => lconst_1(builder, stack)?,
        Instruction::Fconst_0 => fconst_0(builder, stack)?,
        Instruction::Fconst_1 => fconst_1(builder, stack)?,
        Instruction::Fconst_2 => fconst_2(builder, stack)?,
        Instruction::Dconst_0 => dconst_0(builder, stack)?,
        Instruction::Dconst_1 => dconst_1(builder, stack)?,
        Instruction::Bipush(v) => bipush(builder, stack, *v)?,
        Instruction::Sipush(v) => sipush(builder, stack, *v)?,
        Instruction::Ldc(idx) => emit_ldc(emit, builder, locals, stack, bci, u16::from(*idx))?,
        Instruction::Ldc_w(idx) | Instruction::Ldc2_w(idx) => {
            emit_ldc(emit, builder, locals, stack, bci, *idx)?;
        }
        Instruction::Iload(i) => iload(builder, locals, stack, *i)?,
        Instruction::Lload(i) => lload(builder, locals, stack, *i)?,
        Instruction::Fload(i) => fload(builder, locals, stack, *i)?,
        Instruction::Dload(i) => dload(builder, locals, stack, *i)?,
        Instruction::Aload(i) => {
            aload_ref(builder, locals, stack, *i)?;
            if let Some(&v) = stack.as_slice().last() {
                emit.barrier_elision.record_aload(usize::from(*i), v);
            }
        }
        Instruction::Iload_0 => iload_0(builder, locals, stack)?,
        Instruction::Iload_1 => iload_1(builder, locals, stack)?,
        Instruction::Iload_2 => iload_2(builder, locals, stack)?,
        Instruction::Iload_3 => iload_3(builder, locals, stack)?,
        Instruction::Lload_0 => lload_0(builder, locals, stack)?,
        Instruction::Lload_1 => lload_1(builder, locals, stack)?,
        Instruction::Lload_2 => lload_2(builder, locals, stack)?,
        Instruction::Lload_3 => lload_3(builder, locals, stack)?,
        Instruction::Fload_0 => fload_0(builder, locals, stack)?,
        Instruction::Fload_1 => fload_1(builder, locals, stack)?,
        Instruction::Fload_2 => fload_2(builder, locals, stack)?,
        Instruction::Fload_3 => fload_3(builder, locals, stack)?,
        Instruction::Dload_0 => dload_0(builder, locals, stack)?,
        Instruction::Dload_1 => dload_1(builder, locals, stack)?,
        Instruction::Dload_2 => dload_2(builder, locals, stack)?,
        Instruction::Dload_3 => dload_3(builder, locals, stack)?,
        Instruction::Aload_0 => {
            aload_ref_0(builder, locals, stack)?;
            if let Some(&v) = stack.as_slice().last() {
                emit.barrier_elision.record_aload(0, v);
            }
        }
        Instruction::Aload_1 => {
            aload_ref_1(builder, locals, stack)?;
            if let Some(&v) = stack.as_slice().last() {
                emit.barrier_elision.record_aload(1, v);
            }
        }
        Instruction::Aload_2 => {
            aload_ref_2(builder, locals, stack)?;
            if let Some(&v) = stack.as_slice().last() {
                emit.barrier_elision.record_aload(2, v);
            }
        }
        Instruction::Aload_3 => {
            aload_ref_3(builder, locals, stack)?;
            if let Some(&v) = stack.as_slice().last() {
                emit.barrier_elision.record_aload(3, v);
            }
        }
        Instruction::Iload_w(i) => iload_w(builder, locals, stack, *i)?,
        Instruction::Lload_w(i) => lload_w(builder, locals, stack, *i)?,
        Instruction::Fload_w(i) => fload_w(builder, locals, stack, *i)?,
        Instruction::Dload_w(i) => dload_w(builder, locals, stack, *i)?,
        Instruction::Aload_w(i) => {
            aload_ref_w(builder, locals, stack, *i)?;
            if let Some(&v) = stack.as_slice().last() {
                emit.barrier_elision.record_aload(usize::from(*i), v);
            }
        }

        // Inline flat array loads
        Instruction::Iaload => {
            emit_array_load(emit, builder, locals, stack, bci, ArrayElemKind::Int)?;
        }
        Instruction::Laload => {
            emit_array_load(emit, builder, locals, stack, bci, ArrayElemKind::Long)?;
        }
        Instruction::Faload => {
            emit_array_load(emit, builder, locals, stack, bci, ArrayElemKind::Float)?;
        }
        Instruction::Daload => {
            emit_array_load(emit, builder, locals, stack, bci, ArrayElemKind::Double)?;
        }
        Instruction::Aaload => {
            emit_array_load(emit, builder, locals, stack, bci, ArrayElemKind::Object)?;
        }
        Instruction::Baload => {
            emit_array_load(emit, builder, locals, stack, bci, ArrayElemKind::Byte)?;
        }
        Instruction::Caload => {
            emit_array_load(emit, builder, locals, stack, bci, ArrayElemKind::Char)?;
        }
        Instruction::Saload => {
            emit_array_load(emit, builder, locals, stack, bci, ArrayElemKind::Short)?;
        }

        Instruction::Istore(i) => istore(builder, locals, stack, *i)?,
        Instruction::Lstore(i) => lstore(builder, locals, stack, *i)?,
        Instruction::Fstore(i) => fstore(builder, locals, stack, *i)?,
        Instruction::Dstore(i) => dstore(builder, locals, stack, *i)?,
        Instruction::Astore(i) => {
            if let Some(&v) = stack.as_slice().last() {
                emit.barrier_elision.record_astore(usize::from(*i), v);
            }
            astore_ref(builder, locals, stack, *i)?;
        }
        Instruction::Istore_0 => istore_0(builder, locals, stack)?,
        Instruction::Istore_1 => istore_1(builder, locals, stack)?,
        Instruction::Istore_2 => istore_2(builder, locals, stack)?,
        Instruction::Istore_3 => istore_3(builder, locals, stack)?,
        Instruction::Lstore_0 => lstore_0(builder, locals, stack)?,
        Instruction::Lstore_1 => lstore_1(builder, locals, stack)?,
        Instruction::Lstore_2 => lstore_2(builder, locals, stack)?,
        Instruction::Lstore_3 => lstore_3(builder, locals, stack)?,
        Instruction::Fstore_0 => fstore_0(builder, locals, stack)?,
        Instruction::Fstore_1 => fstore_1(builder, locals, stack)?,
        Instruction::Fstore_2 => fstore_2(builder, locals, stack)?,
        Instruction::Fstore_3 => fstore_3(builder, locals, stack)?,
        Instruction::Dstore_0 => dstore_0(builder, locals, stack)?,
        Instruction::Dstore_1 => dstore_1(builder, locals, stack)?,
        Instruction::Dstore_2 => dstore_2(builder, locals, stack)?,
        Instruction::Dstore_3 => dstore_3(builder, locals, stack)?,
        Instruction::Astore_0 => {
            if let Some(&v) = stack.as_slice().last() {
                emit.barrier_elision.record_astore(0, v);
            }
            astore_ref_0(builder, locals, stack)?;
        }
        Instruction::Astore_1 => {
            if let Some(&v) = stack.as_slice().last() {
                emit.barrier_elision.record_astore(1, v);
            }
            astore_ref_1(builder, locals, stack)?;
        }
        Instruction::Astore_2 => {
            if let Some(&v) = stack.as_slice().last() {
                emit.barrier_elision.record_astore(2, v);
            }
            astore_ref_2(builder, locals, stack)?;
        }
        Instruction::Astore_3 => {
            if let Some(&v) = stack.as_slice().last() {
                emit.barrier_elision.record_astore(3, v);
            }
            astore_ref_3(builder, locals, stack)?;
        }
        Instruction::Istore_w(i) => istore_w(builder, locals, stack, *i)?,
        Instruction::Lstore_w(i) => lstore_w(builder, locals, stack, *i)?,
        Instruction::Fstore_w(i) => fstore_w(builder, locals, stack, *i)?,
        Instruction::Dstore_w(i) => dstore_w(builder, locals, stack, *i)?,
        Instruction::Astore_w(i) => {
            if let Some(&v) = stack.as_slice().last() {
                emit.barrier_elision.record_astore(usize::from(*i), v);
            }
            astore_ref_w(builder, locals, stack, *i)?;
        }

        // Inline flat array stores
        Instruction::Iastore => {
            emit_prim_array_store(emit, builder, locals, stack, bci, ArrayElemKind::Int)?;
        }
        Instruction::Lastore => {
            emit_prim_array_store(emit, builder, locals, stack, bci, ArrayElemKind::Long)?;
        }
        Instruction::Fastore => {
            emit_prim_array_store(emit, builder, locals, stack, bci, ArrayElemKind::Float)?;
        }
        Instruction::Dastore => {
            emit_prim_array_store(emit, builder, locals, stack, bci, ArrayElemKind::Double)?;
        }
        Instruction::Bastore => {
            emit_prim_array_store(emit, builder, locals, stack, bci, ArrayElemKind::Byte)?;
        }
        Instruction::Castore => {
            emit_prim_array_store(emit, builder, locals, stack, bci, ArrayElemKind::Char)?;
        }
        Instruction::Sastore => {
            emit_prim_array_store(emit, builder, locals, stack, bci, ArrayElemKind::Short)?;
        }
        Instruction::Aastore => emit_aastore(emit, builder, locals, stack, bci)?,

        Instruction::Pop => pop(stack)?,
        Instruction::Pop2 => pop2(builder, stack)?,
        Instruction::Dup => dup(stack)?,
        Instruction::Dup_x1 => dup_x1(stack)?,
        Instruction::Dup_x2 => dup_x2(builder, stack)?,
        Instruction::Dup2 => dup2(builder, stack)?,
        Instruction::Dup2_x1 => dup2_x1(builder, stack)?,
        Instruction::Dup2_x2 => dup2_x2(builder, stack)?,
        Instruction::Swap => swap(stack)?,

        Instruction::Iadd => iadd(builder, stack)?,
        Instruction::Ladd => ladd(builder, stack)?,
        Instruction::Fadd => fadd(builder, stack)?,
        Instruction::Dadd => dadd(builder, stack)?,
        Instruction::Isub => isub(builder, stack)?,
        Instruction::Lsub => lsub(builder, stack)?,
        Instruction::Fsub => fsub(builder, stack)?,
        Instruction::Dsub => dsub(builder, stack)?,
        Instruction::Imul => imul(builder, stack)?,
        Instruction::Lmul => lmul(builder, stack)?,
        Instruction::Fmul => fmul(builder, stack)?,
        Instruction::Dmul => dmul(builder, stack)?,
        Instruction::Idiv => emit_int_div_rem(emit, builder, locals, stack, bci, false)?,
        Instruction::Irem => emit_int_div_rem(emit, builder, locals, stack, bci, true)?,
        Instruction::Ldiv => emit_long_div_rem(emit, builder, locals, stack, bci, false)?,
        Instruction::Lrem => emit_long_div_rem(emit, builder, locals, stack, bci, true)?,
        Instruction::Fdiv => fdiv(builder, stack)?,
        Instruction::Ddiv => ddiv(builder, stack)?,
        Instruction::Frem => {
            let rhs = stack.pop_float(builder)?;
            let lhs = stack.pop_float(builder)?;
            let call = builder.ins().call(emit.helpers.frem, &[lhs, rhs]);
            let res = builder.inst_results(call)[0];
            stack.push_float(builder, res)?;
        }
        Instruction::Drem => {
            let rhs = stack.pop_double(builder)?;
            let lhs = stack.pop_double(builder)?;
            let call = builder.ins().call(emit.helpers.drem, &[lhs, rhs]);
            let res = builder.inst_results(call)[0];
            stack.push_double(builder, res)?;
        }
        Instruction::Ineg => ineg(builder, stack)?,
        Instruction::Lneg => lneg(builder, stack)?,
        Instruction::Fneg => fneg(builder, stack)?,
        Instruction::Dneg => dneg(builder, stack)?,
        Instruction::Ishl => ishl(builder, stack)?,
        Instruction::Lshl => lshl(builder, stack)?,
        Instruction::Ishr => ishr(builder, stack)?,
        Instruction::Lshr => lshr(builder, stack)?,
        Instruction::Iushr => {
            let shift_const = stack
                .as_slice()
                .last()
                .and_then(|&v| const_i64_value(builder.func, v));
            iushr(builder, stack)?;
            if let Some(s) = shift_const
                && let shift = (s as u32) & 31
                && shift >= 1
                && let Some(&res) = stack.as_slice().last()
            {
                emit.barrier_elision
                    .record_uint_upper_bound(res, u32::MAX >> shift);
            }
        }
        Instruction::Lushr => lushr(builder, stack)?,
        Instruction::Iand => {
            let slice = stack.as_slice();
            let and_bound = if slice.len() >= 2 {
                let a = slice[slice.len() - 2];
                let b = slice[slice.len() - 1];
                let ba = const_i64_value(builder.func, a)
                    .and_then(|c| u32::try_from(c).ok())
                    .or_else(|| emit.barrier_elision.known_uint_upper_bound(a));
                let bb = const_i64_value(builder.func, b)
                    .and_then(|c| u32::try_from(c).ok())
                    .or_else(|| emit.barrier_elision.known_uint_upper_bound(b));
                match (ba, bb) {
                    (Some(x), Some(y)) => Some(x.min(y)),
                    (Some(x), None) | (None, Some(x)) => Some(x),
                    (None, None) => None,
                }
            } else {
                None
            };
            iand(builder, stack)?;
            if let Some(ub) = and_bound
                && let Some(&res) = stack.as_slice().last()
            {
                emit.barrier_elision.record_uint_upper_bound(res, ub);
            }
        }
        Instruction::Land => land(builder, stack)?,
        Instruction::Ior => ior(builder, stack)?,
        Instruction::Lor => lor(builder, stack)?,
        Instruction::Ixor => ixor(builder, stack)?,
        Instruction::Lxor => lxor(builder, stack)?,
        Instruction::Iinc(idx, c) => iinc(builder, locals, *idx, *c)?,
        Instruction::Iinc_w(idx, c) => iinc_w(builder, locals, *idx, *c)?,

        Instruction::I2l => i2l(builder, stack)?,
        Instruction::I2f => i2f(builder, stack)?,
        Instruction::I2d => i2d(builder, stack)?,
        Instruction::L2i => l2i(builder, stack)?,
        Instruction::L2f => l2f(builder, stack)?,
        Instruction::L2d => l2d(builder, stack)?,
        Instruction::F2i => f2i(builder, stack)?,
        Instruction::F2l => f2l(builder, stack)?,
        Instruction::F2d => f2d(builder, stack)?,
        Instruction::D2i => d2i(builder, stack)?,
        Instruction::D2l => d2l(builder, stack)?,
        Instruction::D2f => d2f(builder, stack)?,
        Instruction::I2b => i2b(builder, stack)?,
        Instruction::I2c => {
            i2c(builder, stack)?;
            if let Some(&res) = stack.as_slice().last() {
                emit.barrier_elision
                    .record_uint_upper_bound(res, u32::from(u16::MAX));
            }
        }
        Instruction::I2s => i2s(builder, stack)?,

        Instruction::Lcmp => lcmp(builder, stack)?,
        Instruction::Fcmpl => fcmpl(builder, stack)?,
        Instruction::Fcmpg => fcmpg(builder, stack)?,
        Instruction::Dcmpl => dcmpl(builder, stack)?,
        Instruction::Dcmpg => dcmpg(builder, stack)?,

        Instruction::Ifeq(a) => ifeq(builder, blocks, stack, bci, *a)?,
        Instruction::Ifne(a) => ifne(builder, blocks, stack, bci, *a)?,
        Instruction::Iflt(a) => iflt(builder, blocks, stack, bci, *a)?,
        Instruction::Ifge(a) => ifge(builder, blocks, stack, bci, *a)?,
        Instruction::Ifgt(a) => ifgt(builder, blocks, stack, bci, *a)?,
        Instruction::Ifle(a) => ifle(builder, blocks, stack, bci, *a)?,
        Instruction::If_icmpeq(a) => if_icmpeq(builder, blocks, stack, bci, *a)?,
        Instruction::If_icmpne(a) => if_icmpne(builder, blocks, stack, bci, *a)?,
        Instruction::If_icmplt(a) => if_icmplt(builder, blocks, stack, bci, *a)?,
        Instruction::If_icmpge(a) => if_icmpge(builder, blocks, stack, bci, *a)?,
        Instruction::If_icmpgt(a) => if_icmpgt(builder, blocks, stack, bci, *a)?,
        Instruction::If_icmple(a) => if_icmple(builder, blocks, stack, bci, *a)?,
        Instruction::If_acmpeq(a) => if_acmpeq(builder, blocks, stack, bci, *a)?,
        Instruction::If_acmpne(a) => if_acmpne(builder, blocks, stack, bci, *a)?,
        Instruction::Goto(a) => goto(builder, blocks, stack, bci, *a)?,
        Instruction::Goto_w(a) => goto_w(builder, blocks, stack, bci, *a)?,
        Instruction::Ifnull(a) => {
            if emit
                .ea_plan
                .scalar_non_null_branches
                .contains(&(emit.scope_id, bci))
            {
                let _ = stack.pop_object(builder)?;
                // Scalar-replaced object is provably non-null; `ifnull` is never taken.
                let next_pc = bci + instruction.byte_len(bci);
                if let Some(&fallthrough_block) = blocks.get(&next_pc) {
                    let args = stack.as_block_arguments();
                    builder.ins().jump(fallthrough_block, &args);
                }
            } else {
                ifnull(builder, blocks, stack, bci, *a)?;
            }
        }
        Instruction::Ifnonnull(a) => {
            if emit
                .ea_plan
                .scalar_non_null_branches
                .contains(&(emit.scope_id, bci))
            {
                let _ = stack.pop_object(builder)?;
                // Scalar-replaced object is provably non-null; `ifnonnull` is always taken.
                let target_pc = usize::try_from(i64::try_from(bci)? + i64::from(*a))?;
                let target_block = *blocks
                    .get(&target_pc)
                    .ok_or(InvalidBlockAddress(target_pc))?;
                let args = stack.as_block_arguments();
                builder.ins().jump(target_block, &args);
            } else {
                ifnonnull(builder, blocks, stack, bci, *a)?;
            }
        }
        Instruction::Tableswitch(ts) => tableswitch(builder, blocks, stack, bci, ts)?,
        Instruction::Lookupswitch(ls) => lookupswitch(builder, blocks, stack, bci, ls)?,

        Instruction::Ireturn => {
            let v = stack.pop_int(builder)?;
            // JVMS §6.5.ireturn: narrow sub-int return values according to method descriptor.
            let narrowed = match emit.return_base_type {
                Some(BaseType::Boolean) => builder.ins().band_imm_s(v, 1),
                Some(BaseType::Byte) => {
                    let b = builder.ins().ireduce(types::I8, v);
                    builder.ins().sextend(types::I32, b)
                }
                Some(BaseType::Char) => {
                    let c = builder.ins().ireduce(types::I16, v);
                    builder.ins().uextend(types::I32, c)
                }
                Some(BaseType::Short) => {
                    let s = builder.ins().ireduce(types::I16, v);
                    builder.ins().sextend(types::I32, s)
                }
                _ => v,
            };
            let ret_val = if emit.return_is_raw_i64 {
                builder.ins().sextend(types::I64, narrowed)
            } else {
                narrowed
            };
            emit.record_normal_return_facts(None);
            emit.return_emitted = true;
            builder
                .ins()
                .jump(emit.return_block, &[BlockArg::Value(ret_val)]);
        }
        Instruction::Lreturn => {
            let v = stack.pop_long(builder)?;
            emit.record_normal_return_facts(None);
            emit.return_emitted = true;
            builder.ins().jump(emit.return_block, &[BlockArg::Value(v)]);
        }
        Instruction::Freturn => {
            let v = stack.pop_float(builder)?;
            let ret_val = if emit.return_is_raw_i64 {
                let bits = builder.ins().bitcast(types::I32, MemFlagsData::new(), v);
                builder.ins().uextend(types::I64, bits)
            } else {
                v
            };
            emit.record_normal_return_facts(None);
            emit.return_emitted = true;
            builder
                .ins()
                .jump(emit.return_block, &[BlockArg::Value(ret_val)]);
        }
        Instruction::Dreturn => {
            let v = stack.pop_double(builder)?;
            let ret_val = if emit.return_is_raw_i64 {
                builder.ins().bitcast(types::I64, MemFlagsData::new(), v)
            } else {
                v
            };
            emit.record_normal_return_facts(None);
            emit.return_emitted = true;
            builder
                .ins()
                .jump(emit.return_block, &[BlockArg::Value(ret_val)]);
        }
        Instruction::Areturn => {
            let v = stack.pop_object(builder)?;
            emit.record_normal_return_facts(Some(v));
            let ret_val = if emit.return_is_raw_i64 {
                ptr_to_i64(builder, emit.ptr_type, v)
            } else {
                v
            };
            emit.return_emitted = true;
            builder
                .ins()
                .jump(emit.return_block, &[BlockArg::Value(ret_val)]);
        }
        Instruction::Return => {
            if emit.emit_final_freeze && emit.isa.name() != "x64" && !emit.abi.is_wasm32 {
                // JLS §17.5: freeze instance `final` fields before normal `<init>` exit so
                // weakly ordered architectures (AArch64 / RISC-V) cannot reorder final-field
                // stores past publication of `this`. On x86-64 TSO, hardware already preserves
                // StoreStore order (and Cranelift preserves program order across side-effecting
                // heap stores), so Cranelift's full `fence` (`mfence`) is not needed;
                // single-threaded wasm32 also needs no hardware fence.
                builder.ins().fence();
            }
            emit.record_normal_return_facts(None);
            emit.return_emitted = true;
            if emit.return_is_raw_i64 {
                let zero = builder.ins().iconst(types::I64, 0);
                builder
                    .ins()
                    .jump(emit.return_block, &[BlockArg::Value(zero)]);
            } else {
                builder.ins().jump(emit.return_block, &[]);
            }
        }

        // Allocations
        Instruction::New(cp_idx) => emit_new(emit, builder, locals, stack, bci, *cp_idx)?,
        Instruction::Newarray(atype) => emit_newarray(emit, builder, locals, stack, bci, atype)?,
        Instruction::Anewarray(cp_idx) => {
            emit_anewarray(emit, builder, locals, stack, bci, *cp_idx)?;
        }
        Instruction::Multianewarray(cp_idx, dims) => {
            emit_multianewarray(emit, builder, locals, stack, bci, *cp_idx, *dims)?;
        }
        Instruction::Arraylength => emit_arraylength(emit, builder, locals, stack, bci)?,

        // Fields & Statics
        Instruction::Getfield(cp_idx) => emit_getfield(emit, builder, locals, stack, bci, *cp_idx)?,
        Instruction::Putfield(cp_idx) => emit_putfield(emit, builder, locals, stack, bci, *cp_idx)?,
        Instruction::Getstatic(cp_idx) => {
            emit_getstatic(emit, builder, locals, stack, bci, *cp_idx)?;
        }
        Instruction::Putstatic(cp_idx) => {
            emit_putstatic(emit, builder, locals, stack, bci, *cp_idx)?;
        }

        // Type Checks
        Instruction::Checkcast(cp_idx) => {
            emit_checkcast(emit, builder, locals, stack, bci, *cp_idx)?;
        }
        Instruction::Instanceof(cp_idx) => {
            emit_instanceof(emit, builder, locals, stack, bci, *cp_idx)?;
        }

        // Invocations
        Instruction::Invokestatic(_)
        | Instruction::Invokespecial(_)
        | Instruction::Invokevirtual(_)
        | Instruction::Invokeinterface(_, _) => {
            let target = CallTarget::from_instruction(instruction)
                .ok_or_else(|| UnsupportedInstruction(instruction.clone()))?;
            emit_invoke(emit, builder, locals, stack, bci, target)?;
        }
        Instruction::Invokedynamic(cp_idx) => {
            emit_invokedynamic(emit, builder, locals, stack, bci, *cp_idx)?;
        }

        // Monitors (with Escape-Analysis Lock Elision on provably thread-local `NoEscape` objects)
        Instruction::Monitorenter => {
            let obj = stack.pop_object(builder)?;
            if !emit
                .ea_plan
                .no_escape_lock_sites
                .contains(&(emit.scope_id, bci))
            {
                let refs = stack_live_refs(stack);
                emit.emit_null_check(builder, locals, &refs, obj, bci)?;
                let ctx_ptr = emit.ctx_ptr;
                let heap = emit.heap;
                let helper = emit.helpers.monitorenter;
                let shadow = emit.shadow;
                emit.begin_coop_site(builder);
                emit_inline_thin_monitorenter(
                    builder,
                    emit.abi,
                    ctx_ptr,
                    heap,
                    obj,
                    bci,
                    helper,
                    |b| shadow.spill(b, locals, &refs, &[obj], bci),
                    |b, done| {
                        emit.emit_pending_exception_check(b, bci);
                        b.ins().jump(done, &[]);
                    },
                )?;
                let mon_cont = builder.create_block();
                builder.ins().jump(mon_cont, &[]);
                emit.finish_coop_site(builder, locals, stack, bci);
                builder.seal_block(mon_cont);
                builder.switch_to_block(mon_cont);
                emit.barrier_elision.on_safepoint_or_call();
            }
            emit.barrier_elision.record_non_null(obj);
        }
        Instruction::Monitorexit => {
            let obj = stack.pop_object(builder)?;
            if !emit
                .ea_plan
                .no_escape_lock_sites
                .contains(&(emit.scope_id, bci))
            {
                let refs = stack_live_refs(stack);
                emit.emit_null_check(builder, locals, &refs, obj, bci)?;
                let ctx_ptr = emit.ctx_ptr;
                let heap = emit.heap;
                let helper = emit.helpers.monitorexit;
                let shadow = emit.shadow;
                emit_inline_thin_monitorexit(
                    builder,
                    emit.abi,
                    ctx_ptr,
                    heap,
                    obj,
                    bci,
                    helper,
                    |b| shadow.spill(b, locals, &refs, &[obj], bci),
                    |b, done| {
                        emit.emit_pending_exception_check(b, bci);
                        b.ins().jump(done, &[]);
                    },
                )?;
                emit.barrier_elision.on_safepoint_or_call();
            }
            emit.barrier_elision.record_non_null(obj);
        }

        // Exceptions
        Instruction::Athrow => {
            let exc = stack.pop_object(builder)?;
            let refs = stack_live_refs(stack);
            let leaf_prev = emit
                .shadow
                .spill_and_link(builder, locals, &refs, &[exc], bci)?;
            let bci_v = builder.ins().iconst(types::I32, bci as i64);
            let exc64 = ptr_to_i64(builder, emit.ptr_type, exc);
            builder
                .ins()
                .call(emit.helpers.athrow, &[emit.ctx_ptr, bci_v, exc64]);
            emit.shadow.unlink_if_leaf(builder, leaf_prev);
            emit.jump_to_throw(builder, bci);
        }

        Instruction::Wide => wide()?,
        Instruction::Breakpoint => breakpoint(builder, stack),
        Instruction::Impdep1 => impdep1(builder, stack),
        Instruction::Impdep2 => impdep2(builder, stack),

        _ => return Err(UnsupportedInstruction(instruction.clone())),
    }
    Ok(())
}

pub(in crate::fast::compiler) fn const_i64_value(
    func: &codegen::ir::Function,
    v: Value,
) -> Option<i64> {
    let rv = func.dfg.resolve_aliases(v);
    let ValueDef::Result(inst, 0) = func.dfg.value_def(rv) else {
        return None;
    };
    match func.dfg.insts[inst] {
        InstructionData::UnaryImm {
            opcode: Opcode::Iconst,
            imm,
        } => Some(imm.bits()),
        _ => None,
    }
}

fn emit_int_div_rem(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    bci: usize,
    is_rem: bool,
) -> Result<()> {
    let rhs = stack.pop_int(builder)?;
    let lhs = stack.pop_int(builder)?;
    if let Some(c64) = const_i64_value(builder.func, rhs) {
        let c = c64 as i32;
        if c == 1 {
            let res = if is_rem {
                builder.ins().iconst(types::I32, 0)
            } else {
                lhs
            };
            return stack.push_int(builder, res);
        }
        if c != 0 && c != -1 {
            let res = if is_rem {
                builder.ins().srem(lhs, rhs)
            } else {
                builder.ins().sdiv(lhs, rhs)
            };
            return stack.push_int(builder, res);
        }
    }
    let refs = stack_live_refs(stack);

    let nz_block = builder.create_block();
    if let Some(shared) = emit.shared_arith_block(builder, bci) {
        builder.ins().brif(rhs, nz_block, &[], shared, &[]);
    } else {
        let zero_block = builder.create_block();
        builder.set_cold_block(zero_block);
        builder.ins().brif(rhs, nz_block, &[], zero_block, &[]);

        builder.switch_to_block(zero_block);
        let leaf_prev = emit
            .shadow
            .spill_and_link(builder, locals, &refs, &[], bci)?;
        let bci_v = builder
            .ins()
            .iconst(types::I32, if emit.abi.is_wasm32 { 0 } else { bci as i64 });
        builder
            .ins()
            .call(emit.helpers.throw_arith, &[emit.ctx_ptr, bci_v]);
        emit.shadow.unlink_if_leaf(builder, leaf_prev);
        emit.jump_to_throw(builder, bci);
    }

    builder.switch_to_block(nz_block);
    let is_min = builder
        .ins()
        .icmp_imm_s(IntCC::Equal, lhs, i64::from(i32::MIN));
    let is_m1 = builder.ins().icmp_imm_s(IntCC::Equal, rhs, -1);
    let is_ovf = builder.ins().band(is_min, is_m1);
    let ovf_block = builder.create_block();
    let normal_block = builder.create_block();
    let done_block = builder.create_block();
    builder.append_block_param(done_block, types::I32);
    builder
        .ins()
        .brif(is_ovf, ovf_block, &[], normal_block, &[]);

    builder.switch_to_block(ovf_block);
    let ovf_res = if is_rem {
        builder.ins().iconst(types::I32, 0)
    } else {
        builder.ins().iconst(types::I32, i64::from(i32::MIN))
    };
    builder.ins().jump(done_block, &[BlockArg::Value(ovf_res)]);

    builder.switch_to_block(normal_block);
    let norm_res = if is_rem {
        builder.ins().srem(lhs, rhs)
    } else {
        builder.ins().sdiv(lhs, rhs)
    };
    builder.ins().jump(done_block, &[BlockArg::Value(norm_res)]);

    builder.switch_to_block(done_block);
    let quot = builder.block_params(done_block)[0];
    stack.push_int(builder, quot)
}

fn emit_long_div_rem(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    bci: usize,
    is_rem: bool,
) -> Result<()> {
    let rhs = stack.pop_long(builder)?;
    let lhs = stack.pop_long(builder)?;
    if let Some(c) = const_i64_value(builder.func, rhs) {
        if c == 1 {
            let res = if is_rem {
                builder.ins().iconst(types::I64, 0)
            } else {
                lhs
            };
            return stack.push_long(builder, res);
        }
        if c != 0 && c != -1 {
            let res = if is_rem {
                builder.ins().srem(lhs, rhs)
            } else {
                builder.ins().sdiv(lhs, rhs)
            };
            return stack.push_long(builder, res);
        }
    }
    let refs = stack_live_refs(stack);

    let nz_block = builder.create_block();
    if let Some(shared) = emit.shared_arith_block(builder, bci) {
        builder.ins().brif(rhs, nz_block, &[], shared, &[]);
    } else {
        let zero_block = builder.create_block();
        builder.set_cold_block(zero_block);
        builder.ins().brif(rhs, nz_block, &[], zero_block, &[]);

        builder.switch_to_block(zero_block);
        let leaf_prev = emit
            .shadow
            .spill_and_link(builder, locals, &refs, &[], bci)?;
        let bci_v = builder
            .ins()
            .iconst(types::I32, if emit.abi.is_wasm32 { 0 } else { bci as i64 });
        builder
            .ins()
            .call(emit.helpers.throw_arith, &[emit.ctx_ptr, bci_v]);
        emit.shadow.unlink_if_leaf(builder, leaf_prev);
        emit.jump_to_throw(builder, bci);
    }

    builder.switch_to_block(nz_block);
    let min_v = builder.ins().iconst(types::I64, i64::MIN);
    let is_min = builder.ins().icmp(IntCC::Equal, lhs, min_v);
    let is_m1 = builder.ins().icmp_imm_s(IntCC::Equal, rhs, -1);
    let is_ovf = builder.ins().band(is_min, is_m1);
    let ovf_block = builder.create_block();
    let normal_block = builder.create_block();
    let done_block = builder.create_block();
    builder.append_block_param(done_block, types::I64);
    builder
        .ins()
        .brif(is_ovf, ovf_block, &[], normal_block, &[]);

    builder.switch_to_block(ovf_block);
    let ovf_res = if is_rem {
        builder.ins().iconst(types::I64, 0)
    } else {
        min_v
    };
    builder.ins().jump(done_block, &[BlockArg::Value(ovf_res)]);

    builder.switch_to_block(normal_block);
    let norm_res = if is_rem {
        builder.ins().srem(lhs, rhs)
    } else {
        builder.ins().sdiv(lhs, rhs)
    };
    builder.ins().jump(done_block, &[BlockArg::Value(norm_res)]);

    builder.switch_to_block(done_block);
    let quot = builder.block_params(done_block)[0];
    stack.push_long(builder, quot)
}
