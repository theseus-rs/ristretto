//! Peephole matcher and fused emitter for multi-byte little-endian `byte[]` load/store patterns.

use super::super::{EmitCtx, i32_to_ptr_unsigned};
use super::instructions::emit_instruction;
use crate::Result;
use crate::local_variables::LocalVariables;
use crate::operand_stack::OperandStack;
use ahash::AHashMap;
use cranelift::codegen::ir::MemFlagsData;
use cranelift::prelude::*;
use ristretto_classfile::attributes::Instruction;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ByteArraySource {
    Local(usize),
    InstanceField { owner_local: usize, cp_idx: u16 },
}

#[derive(Clone, Copy)]
enum CombinedByteArrayOp {
    LoadLe32 {
        arr_src: ByteArraySource,
        idx_local: usize,
        res_local: usize,
        end_ins_idx: usize,
    },
    LoadLe16 {
        arr_src: ByteArraySource,
        idx_local: usize,
        res_local: usize,
        unsigned: bool,
        end_ins_idx: usize,
    },
    StoreLe32 {
        arr_src: ByteArraySource,
        idx_local: usize,
        val_local: usize,
        end_ins_idx: usize,
    },
    StoreLe16 {
        arr_src: ByteArraySource,
        idx_local: usize,
        val_local: usize,
        end_ins_idx: usize,
    },
}

fn parse_aload(ins: &Instruction) -> Option<usize> {
    match *ins {
        Instruction::Aload_0 => Some(0),
        Instruction::Aload_1 => Some(1),
        Instruction::Aload_2 => Some(2),
        Instruction::Aload_3 => Some(3),
        Instruction::Aload(i) => Some(usize::from(i)),
        Instruction::Aload_w(i) => Some(usize::from(i)),
        _ => None,
    }
}

fn parse_iload(ins: &Instruction) -> Option<usize> {
    match *ins {
        Instruction::Iload_0 => Some(0),
        Instruction::Iload_1 => Some(1),
        Instruction::Iload_2 => Some(2),
        Instruction::Iload_3 => Some(3),
        Instruction::Iload(i) => Some(usize::from(i)),
        Instruction::Iload_w(i) => Some(usize::from(i)),
        _ => None,
    }
}

fn parse_istore(ins: &Instruction) -> Option<usize> {
    match *ins {
        Instruction::Istore_0 => Some(0),
        Instruction::Istore_1 => Some(1),
        Instruction::Istore_2 => Some(2),
        Instruction::Istore_3 => Some(3),
        Instruction::Istore(i) => Some(usize::from(i)),
        Instruction::Istore_w(i) => Some(usize::from(i)),
        _ => None,
    }
}

fn parse_iinc_one(ins: &Instruction) -> Option<usize> {
    match *ins {
        Instruction::Iinc(i, 1) => Some(usize::from(i)),
        Instruction::Iinc_w(i, 1) => Some(usize::from(i)),
        _ => None,
    }
}

fn parse_arr_source(instructions: &[Instruction], pos: usize) -> Option<(ByteArraySource, usize)> {
    let local = parse_aload(instructions.get(pos)?)?;
    if let Some(Instruction::Getfield(cp_idx)) = instructions.get(pos + 1) {
        Some((
            ByteArraySource::InstanceField {
                owner_local: local,
                cp_idx: *cp_idx,
            },
            pos + 2,
        ))
    } else {
        Some((ByteArraySource::Local(local), pos + 1))
    }
}

fn parse_arr_source_exact(
    instructions: &[Instruction],
    pos: usize,
    expected: ByteArraySource,
) -> Option<usize> {
    match expected {
        ByteArraySource::Local(l) => (parse_aload(instructions.get(pos)?)? == l).then_some(pos + 1),
        ByteArraySource::InstanceField {
            owner_local,
            cp_idx,
        } => {
            let l = parse_aload(instructions.get(pos)?)?;
            (l == owner_local
                && matches!(instructions.get(pos + 1), Some(Instruction::Getfield(c)) if *c == cp_idx))
                .then_some(pos + 2)
        }
    }
}

/// Parses one byte load (`arr[idx]` or `255 & arr[idx]` or `arr[idx] & 255`), returning
/// `(arr_src, idx_local, masked_u8, next_pos)`.
fn parse_byte_load(
    instructions: &[Instruction],
    pos: usize,
    expected_arr: Option<ByteArraySource>,
    expected_idx: Option<usize>,
) -> Option<(ByteArraySource, usize, bool, usize)> {
    // Form A: `sipush 255; <arr>; iload idx; baload; iand`
    if matches!(instructions.get(pos), Some(Instruction::Sipush(255))) {
        let (arr_src, p1) = if let Some(exp) = expected_arr {
            (exp, parse_arr_source_exact(instructions, pos + 1, exp)?)
        } else {
            parse_arr_source(instructions, pos + 1)?
        };
        let idx = parse_iload(instructions.get(p1)?)?;
        if expected_idx.is_some_and(|e| e != idx) {
            return None;
        }
        if matches!(instructions.get(p1 + 1), Some(Instruction::Baload))
            && matches!(instructions.get(p1 + 2), Some(Instruction::Iand))
        {
            return Some((arr_src, idx, true, p1 + 3));
        }
        return None;
    }
    // Form B: `<arr>; iload idx; baload; [sipush 255; iand]`
    let (arr_src, p1) = if let Some(exp) = expected_arr {
        (exp, parse_arr_source_exact(instructions, pos, exp)?)
    } else {
        parse_arr_source(instructions, pos)?
    };
    let idx = parse_iload(instructions.get(p1)?)?;
    if expected_idx.is_some_and(|e| e != idx) {
        return None;
    }
    if !matches!(instructions.get(p1 + 1), Some(Instruction::Baload)) {
        return None;
    }
    if matches!(instructions.get(p1 + 2), Some(Instruction::Sipush(255)))
        && matches!(instructions.get(p1 + 3), Some(Instruction::Iand))
    {
        Some((arr_src, idx, true, p1 + 4))
    } else {
        Some((arr_src, idx, false, p1 + 2))
    }
}

fn match_combined_byte_array_op(
    instructions: &[Instruction],
    start: usize,
) -> Option<CombinedByteArrayOp> {
    // 1. Try 4-byte / 2-byte little-endian `byte[]` load (with `iinc idx, 1`).
    if let Some((arr_src, idx_local, true, p0)) = parse_byte_load(instructions, start, None, None)
        && let Some(res_local) = instructions.get(p0).and_then(parse_istore)
        && res_local != idx_local
        && instructions.get(p0 + 1).and_then(parse_iinc_one) == Some(idx_local)
        && instructions.get(p0 + 2).and_then(parse_iload) == Some(res_local)
        && let Some((_, _, masked1, p1)) =
            parse_byte_load(instructions, p0 + 3, Some(arr_src), Some(idx_local))
        && matches!(instructions.get(p1), Some(Instruction::Bipush(8)))
        && matches!(instructions.get(p1 + 1), Some(Instruction::Ishl))
        && matches!(instructions.get(p1 + 2), Some(Instruction::Ior))
        && instructions.get(p1 + 3).and_then(parse_istore) == Some(res_local)
    {
        let end16 = p1 + 4;
        // Check if bytes 2 and 3 continue for a 4-byte LE load.
        if masked1
            && instructions.get(end16).and_then(parse_iinc_one) == Some(idx_local)
            && instructions.get(end16 + 1).and_then(parse_iload) == Some(res_local)
            && let Some((_, _, true, p2)) =
                parse_byte_load(instructions, end16 + 2, Some(arr_src), Some(idx_local))
            && matches!(instructions.get(p2), Some(Instruction::Bipush(16)))
            && matches!(instructions.get(p2 + 1), Some(Instruction::Ishl))
            && matches!(instructions.get(p2 + 2), Some(Instruction::Ior))
            && instructions.get(p2 + 3).and_then(parse_istore) == Some(res_local)
            && instructions.get(p2 + 4).and_then(parse_iinc_one) == Some(idx_local)
            && instructions.get(p2 + 5).and_then(parse_iload) == Some(res_local)
            && let Some((_, _, _, p3)) =
                parse_byte_load(instructions, p2 + 6, Some(arr_src), Some(idx_local))
            && matches!(instructions.get(p3), Some(Instruction::Bipush(24)))
            && matches!(instructions.get(p3 + 1), Some(Instruction::Ishl))
            && matches!(instructions.get(p3 + 2), Some(Instruction::Ior))
            && instructions.get(p3 + 3).and_then(parse_istore) == Some(res_local)
        {
            return Some(CombinedByteArrayOp::LoadLe32 {
                arr_src,
                idx_local,
                res_local,
                end_ins_idx: p3 + 4,
            });
        }
        return Some(CombinedByteArrayOp::LoadLe16 {
            arr_src,
            idx_local,
            res_local,
            unsigned: masked1,
            end_ins_idx: end16,
        });
    }

    // 2. Try 4-byte / 2-byte little-endian `byte[]` store (with `iinc idx, 1`).
    if let Some((arr_src, p0)) = parse_arr_source(instructions, start)
        && let Some(idx_local) = instructions.get(p0).and_then(parse_iload)
        && let Some(val_local) = instructions.get(p0 + 1).and_then(parse_iload)
        && idx_local != val_local
        && matches!(instructions.get(p0 + 2), Some(Instruction::I2b))
        && matches!(instructions.get(p0 + 3), Some(Instruction::Bastore))
        && instructions.get(p0 + 4).and_then(parse_iinc_one) == Some(idx_local)
    {
        let p_step1 = p0 + 5;
        // 4-byte store: `iload val; bipush 8; ishr; istore val; <arr>; iload idx; iload val; i2b; bastore` x3
        let mut cur = p_step1;
        let mut ok32 = true;
        for step in 0..3 {
            if step > 0 {
                if instructions.get(cur).and_then(parse_iinc_one) != Some(idx_local) {
                    ok32 = false;
                    break;
                }
                cur += 1;
            }
            if instructions.get(cur).and_then(parse_iload) != Some(val_local)
                || !matches!(instructions.get(cur + 1), Some(Instruction::Bipush(8)))
                || !matches!(instructions.get(cur + 2), Some(Instruction::Ishr))
                || instructions.get(cur + 3).and_then(parse_istore) != Some(val_local)
            {
                ok32 = false;
                break;
            }
            let Some(after_arr) = parse_arr_source_exact(instructions, cur + 4, arr_src) else {
                ok32 = false;
                break;
            };
            if instructions.get(after_arr).and_then(parse_iload) != Some(idx_local)
                || instructions.get(after_arr + 1).and_then(parse_iload) != Some(val_local)
                || !matches!(instructions.get(after_arr + 2), Some(Instruction::I2b))
                || !matches!(instructions.get(after_arr + 3), Some(Instruction::Bastore))
            {
                ok32 = false;
                break;
            }
            cur = after_arr + 4;
        }
        if ok32 {
            return Some(CombinedByteArrayOp::StoreLe32 {
                arr_src,
                idx_local,
                val_local,
                end_ins_idx: cur,
            });
        }
        // 2-byte store: `<arr>; iload idx; iload val; bipush 8; ishr; i2b; bastore`
        if let Some(after_arr) = parse_arr_source_exact(instructions, p_step1, arr_src)
            && instructions.get(after_arr).and_then(parse_iload) == Some(idx_local)
            && instructions.get(after_arr + 1).and_then(parse_iload) == Some(val_local)
            && matches!(
                instructions.get(after_arr + 2),
                Some(Instruction::Bipush(8))
            )
            && matches!(instructions.get(after_arr + 3), Some(Instruction::Ishr))
            && matches!(instructions.get(after_arr + 4), Some(Instruction::I2b))
            && matches!(instructions.get(after_arr + 5), Some(Instruction::Bastore))
        {
            return Some(CombinedByteArrayOp::StoreLe16 {
                arr_src,
                idx_local,
                val_local,
                end_ins_idx: after_arr + 6,
            });
        }
    }

    None
}

#[expect(
    clippy::too_many_arguments,
    reason = "peephole combiner lowers multi-byte little-endian byte[] idioms with exact OOB fallback"
)]
pub(super) fn try_emit_combined_byte_array_access(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    blocks: &AHashMap<usize, Block>,
    working_blocks: &AHashMap<usize, Block>,
    locals: &LocalVariables,
    instructions: &[Instruction],
    pc_of_ins: &[usize],
    ins_idx: usize,
) -> Result<Option<usize>> {
    let Some(op) = match_combined_byte_array_op(instructions, ins_idx) else {
        return Ok(None);
    };
    let (arr_src, idx_local, width, end_ins_idx, is_store) = match op {
        CombinedByteArrayOp::LoadLe32 {
            arr_src,
            idx_local,
            end_ins_idx,
            ..
        } => (arr_src, idx_local, 4i64, end_ins_idx, false),
        CombinedByteArrayOp::LoadLe16 {
            arr_src,
            idx_local,
            end_ins_idx,
            ..
        } => (arr_src, idx_local, 2i64, end_ins_idx, false),
        CombinedByteArrayOp::StoreLe32 {
            arr_src,
            idx_local,
            end_ins_idx,
            ..
        } => (arr_src, idx_local, 4i64, end_ins_idx, true),
        CombinedByteArrayOp::StoreLe16 {
            arr_src,
            idx_local,
            end_ins_idx,
            ..
        } => (arr_src, idx_local, 2i64, end_ins_idx, true),
    };
    // Require straight-line interior with zero internal block leaders.
    if (ins_idx + 1..end_ins_idx).any(|k| blocks.contains_key(&pc_of_ins[k])) {
        return Ok(None);
    }

    // For instance-field sources, require a compile-time resolved non-volatile `byte[]` field.
    let field_info = match arr_src {
        ByteArraySource::Local(_) => None,
        ByteArraySource::InstanceField {
            owner_local,
            cp_idx,
        } => {
            let desc = crate::instruction::resolve_field_descriptor(emit.constant_pool, cp_idx)?;
            if desc.as_bytes() != b"[B" {
                return Ok(None);
            }
            let Some(resolved) = emit
                .inliner
                .resolve_instance_field(emit.declaring_class_ptr, cp_idx)
            else {
                return Ok(None);
            };
            if resolved.is_volatile {
                return Ok(None);
            }
            if let Some(owner) = resolved.owner {
                emit.ic_table.retain_owner(owner);
            }
            Some((owner_local, resolved.byte_offset as i32))
        }
    };

    let saved_facts = emit.barrier_elision.snapshot_immutable();
    let saved_cha_epoch = emit.barrier_elision.is_cha_epoch_verified();
    let idx = locals.get_int(builder, idx_local)?;

    let fast_block = builder.create_block();
    let slow_block = builder.create_block();
    let after_block = builder.create_block();
    builder.set_cold_block(slow_block);

    // Resolve `arr` safely: any null owner or null array jumps straight into `slow_block` so the
    // original bytecodes throw the exact JVMS NPE at the exact bytecode offset.
    let (arr_val, known_byte_array) = if let Some((owner_local, field_off)) = field_info {
        let owner = locals.get_object(builder, owner_local)?;
        if !emit.barrier_elision.is_known_non_null(owner) {
            let owner_ok = builder.create_block();
            builder.ins().brif(owner, owner_ok, &[], slow_block, &[]);
            builder.seal_block(owner_ok);
            builder.switch_to_block(owner_ok);
        }
        let arr = if let Some(cached) = emit.barrier_elision.known_field_load(owner, field_off) {
            cached
        } else {
            builder
                .ins()
                .load(emit.ptr_type, MemFlagsData::trusted(), owner, field_off)
        };
        (arr, true)
    } else {
        let ByteArraySource::Local(arr_local) = arr_src else {
            return Ok(None);
        };
        let arr = locals.get_object(builder, arr_local)?;
        let is_ba = emit.barrier_elision.known_type_id(arr) == Some(emit.heap.type_id_byte_array);
        (arr, is_ba)
    };

    if !emit.barrier_elision.is_known_non_null(arr_val) {
        let arr_ok = builder.create_block();
        builder.ins().brif(arr_val, arr_ok, &[], slow_block, &[]);
        builder.seal_block(arr_ok);
        builder.switch_to_block(arr_ok);
    }

    // For `bastore` on an unverified local array, confirm `type_id == byte[]` (boolean[] masks & 1).
    if is_store && !known_byte_array {
        let tid = builder.ins().load(
            types::I32,
            MemFlagsData::trusted().with_readonly(true),
            arr_val,
            emit.heap.type_id_offset as i32,
        );
        let is_ba =
            builder
                .ins()
                .icmp_imm_s(IntCC::Equal, tid, i64::from(emit.heap.type_id_byte_array));
        let ba_ok = builder.create_block();
        builder.ins().brif(is_ba, ba_ok, &[], slow_block, &[]);
        builder.seal_block(ba_ok);
        builder.switch_to_block(ba_ok);
    }

    // Overflow-proof 32-bit combined range check:
    //   `bound = smax(len - (width - 1), 0)`
    //   `(idx as u32) < (bound as u32)`
    // Because Java array `len` is always in `0..=i32::MAX` and `width` is `2` or `4`:
    // - If `len < width`, `bound == 0`, so unsigned `<` rejects all `idx`.
    // - If `idx < 0`, `(idx as u32) >= 2^31 > bound`, so unsigned `<` rejects it.
    // - Otherwise `0 <= idx <= len - width`, i.e., `idx + width <= len` with zero overflow.
    // Stays purely 32-bit (eliminating 64-bit `Add64`/`Cmp64` on 32-bit MIPS32/Wasm32 targets)
    // and lets Cranelift LICM hoist `bound` out of hot JPC memory-access loops.
    let len = if let Some(cached) = emit.barrier_elision.known_array_length(arr_val) {
        cached
    } else {
        builder.ins().load(
            types::I32,
            MemFlagsData::trusted().with_readonly(true),
            arr_val,
            emit.heap.aux_offset as i32,
        )
    };
    let len_adj = builder.ins().iadd_imm_s(len, -(width - 1));
    let zero32 = builder.ins().iconst(types::I32, 0);
    let bound = builder.ins().smax(len_adj, zero32);
    let in_bounds = builder.ins().icmp(IntCC::UnsignedLessThan, idx, bound);
    builder
        .ins()
        .brif(in_bounds, fast_block, &[], slow_block, &[]);
    builder.seal_block(fast_block);
    builder.seal_block(slow_block);

    // Fast path: single unaligned little-endian 16-bit or 32-bit linear-memory load/store.
    // Mark `aligned = false` so strict-alignment targets (MIPS32 / PS2 R5900) emit `lwl`/`lwr`
    // and `swl`/`swr` rather than trapping `lw`/`sw` on arbitrary `byte[]` indices.
    builder.switch_to_block(fast_block);
    let idx_ptr = i32_to_ptr_unsigned(builder, emit.ptr_type, idx);
    let elem_addr = builder.ins().iadd(arr_val, idx_ptr);
    let hdr_off = emit.heap.header_size as i32;
    let is_be = emit.isa.is_big_endian();
    let unaligned = MemFlagsData::trusted().with_aligned(false);
    match op {
        CombinedByteArrayOp::LoadLe32 {
            idx_local,
            res_local,
            ..
        } => {
            let raw = builder
                .ins()
                .load(types::I32, unaligned, elem_addr, hdr_off);
            // On big-endian PPC64, `bswap(load_i32)` fuses into a single hardware `lwbrx`!
            let loaded = if is_be { builder.ins().bswap(raw) } else { raw };
            let next_idx = builder.ins().iadd_imm_s(idx, 3);
            locals.set_int(builder, idx_local, next_idx)?;
            locals.set_int(builder, res_local, loaded)?;
        }
        CombinedByteArrayOp::LoadLe16 {
            idx_local,
            res_local,
            unsigned,
            ..
        } => {
            let loaded = if is_be {
                // On big-endian PPC64, `bswap(load_i16)` fuses into a single hardware `lhbrx`!
                let raw16 = builder
                    .ins()
                    .load(types::I16, unaligned, elem_addr, hdr_off);
                let le16 = builder.ins().bswap(raw16);
                if unsigned {
                    builder.ins().uextend(types::I32, le16)
                } else {
                    builder.ins().sextend(types::I32, le16)
                }
            } else if unsigned {
                builder
                    .ins()
                    .uload16(types::I32, unaligned, elem_addr, hdr_off)
            } else {
                builder
                    .ins()
                    .sload16(types::I32, unaligned, elem_addr, hdr_off)
            };
            let next_idx = builder.ins().iadd_imm_s(idx, 1);
            locals.set_int(builder, idx_local, next_idx)?;
            locals.set_int(builder, res_local, loaded)?;
        }
        CombinedByteArrayOp::StoreLe32 {
            idx_local,
            val_local,
            ..
        } => {
            let val = locals.get_int(builder, val_local)?;
            // On big-endian PPC64, `store(bswap(val))` fuses into a single hardware `stwbrx`!
            let store_val = if is_be { builder.ins().bswap(val) } else { val };
            builder
                .ins()
                .store(unaligned, store_val, elem_addr, hdr_off);
            let next_idx = builder.ins().iadd_imm_s(idx, 3);
            let next_val = builder.ins().sshr_imm_s(val, 24);
            locals.set_int(builder, idx_local, next_idx)?;
            locals.set_int(builder, val_local, next_val)?;
        }
        CombinedByteArrayOp::StoreLe16 {
            idx_local,
            val_local,
            ..
        } => {
            let val = locals.get_int(builder, val_local)?;
            if is_be {
                // On big-endian PPC64, `store_i16(bswap(val16))` fuses into hardware `sthbrx`!
                let val16 = builder.ins().ireduce(types::I16, val);
                let le16 = builder.ins().bswap(val16);
                builder.ins().store(unaligned, le16, elem_addr, hdr_off);
            } else {
                builder.ins().istore16(unaligned, val, elem_addr, hdr_off);
            }
            let next_idx = builder.ins().iadd_imm_s(idx, 1);
            locals.set_int(builder, idx_local, next_idx)?;
        }
    }
    builder.ins().jump(after_block, &[]);

    // Cold fallback: emit exact original byte-by-byte instructions so null checks, OOB indices,
    // and partial writes before `AIOOBE` match JVMS semantics bit-for-bit.
    builder.switch_to_block(slow_block);
    emit.barrier_elision.restore_from_dominator(&saved_facts);
    let prev_cold = emit.in_cold_bytecode;
    emit.in_cold_bytecode = true;
    let mut slow_stack = OperandStack::with_capacity_and_ptr(8, emit.ptr_type);
    for k in ins_idx..end_ins_idx {
        emit_instruction(
            emit,
            builder,
            working_blocks,
            locals,
            &mut slow_stack,
            pc_of_ins[k],
            &instructions[k],
        )?;
    }
    emit.in_cold_bytecode = prev_cold;
    builder.ins().jump(after_block, &[]);

    builder.seal_block(after_block);
    builder.switch_to_block(after_block);
    emit.barrier_elision.restore_from_dominator(&saved_facts);
    if saved_cha_epoch {
        emit.barrier_elision.record_cha_epoch_verified();
    }
    Ok(Some(end_ins_idx))
}
