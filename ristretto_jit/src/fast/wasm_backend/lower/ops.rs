//! Scalar, memory, atomic, and SIMD128 instruction lowering for [`LowerCtx`].

use super::super::emit::clif_type_to_wasm;
use super::{LowerCtx, mem_arg};
use crate::Error::InternalError;
use crate::Result;
use cranelift::codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift::codegen::ir::{AtomicRmwOp, Inst, InstructionData, Opcode, Type, Value, types};
use wasm_encoder::{BlockType, Ieee32, Ieee64, Instruction as WasmIns, MemArg, ValType};

impl LowerCtx<'_> {
    fn emit_store_with_offset(
        &mut self,
        opcode: Opcode,
        val: Value,
        addr: Value,
        base_offset: i32,
    ) -> Result<()> {
        let val_ty = self.val_type(val);
        let insns_before = self.insns.len();
        let mem = self.resolve_addr_and_offset(addr, base_offset)?;
        // Split non-simm32 64-bit constant stores into two 32-bit little-endian stores so host
        // x86-64/AArch64 Wasm compilers lower them to immediate stores instead of hoisting and
        // spilling 64-bit `movabs` constants into function prologues.
        if opcode == Opcode::Store
            && val_ty == types::I64
            && mem.offset <= u64::from(u32::MAX) - 4
            && let Some(bits) = self.const_i64_val(val)
            && bits != i64::from(bits as i32)
        {
            let lo = bits as i32;
            let hi = (bits >> 32) as i32;
            let align32 = mem.align.min(2);
            let single_addr = if self.insns.len() == insns_before + 1 {
                match self.insns.last() {
                    Some(WasmIns::LocalGet(base_local)) => Some((true, *base_local)),
                    Some(WasmIns::I32Const(base_c)) => Some((false, *base_c as u32)),
                    _ => None,
                }
            } else {
                None
            };
            match single_addr {
                Some((true, base_local)) => {
                    self.emit(WasmIns::I32Const(lo));
                    self.emit(WasmIns::I32Store(mem_arg(mem.offset, align32)));
                    self.emit(WasmIns::LocalGet(base_local));
                    self.emit(WasmIns::I32Const(hi));
                    self.emit(WasmIns::I32Store(mem_arg(mem.offset + 4, align32)));
                }
                Some((false, base_c)) => {
                    self.emit(WasmIns::I32Const(lo));
                    self.emit(WasmIns::I32Store(mem_arg(mem.offset, align32)));
                    self.emit(WasmIns::I32Const(base_c as i32));
                    self.emit(WasmIns::I32Const(hi));
                    self.emit(WasmIns::I32Store(mem_arg(mem.offset + 4, align32)));
                }
                None => {
                    let tmp = self.alloc.scratch(ValType::I32, 0);
                    self.emit(WasmIns::LocalTee(tmp));
                    self.emit(WasmIns::I32Const(lo));
                    self.emit(WasmIns::I32Store(mem_arg(mem.offset, align32)));
                    self.emit(WasmIns::LocalGet(tmp));
                    self.emit(WasmIns::I32Const(hi));
                    self.emit(WasmIns::I32Store(mem_arg(mem.offset + 4, align32)));
                }
            }
            return Ok(());
        }
        self.push_value(val)?;
        self.emit_store(opcode, val_ty, mem)
    }

    /// Emits a single non-terminator CLIF instruction leaving its result(s) on the Wasm stack.
    pub(super) fn emit_inst_value(&mut self, inst: Inst) -> Result<()> {
        let data = self.func.dfg.insts[inst];
        let res_ty = self
            .func
            .dfg
            .inst_results(inst)
            .first()
            .map(|&v| self.func.dfg.value_type(v));

        match data {
            InstructionData::UnaryImm {
                opcode: Opcode::Iconst,
                imm,
            } => {
                let ty = res_ty.unwrap_or(types::I32);
                let bits = imm.bits();
                if ty == types::I64 {
                    self.emit(WasmIns::I64Const(bits));
                } else if ty == types::I8 {
                    self.emit(WasmIns::I32Const(i32::from(bits as u8)));
                } else if ty == types::I16 {
                    self.emit(WasmIns::I32Const(i32::from(bits as u16)));
                } else {
                    self.emit(WasmIns::I32Const(bits as i32));
                }
            }
            InstructionData::UnaryIeee32 {
                opcode: Opcode::F32const,
                imm,
            } => {
                self.emit(WasmIns::F32Const(Ieee32::new(imm.bits())));
            }
            InstructionData::UnaryIeee64 {
                opcode: Opcode::F64const,
                imm,
            } => {
                self.emit(WasmIns::F64Const(Ieee64::new(imm.bits())));
            }
            InstructionData::UnaryConst {
                opcode: Opcode::Vconst,
                constant_handle,
            } => {
                let bytes = self.func.dfg.constants.get(constant_handle).as_slice();
                let mut arr = [0u8; 16];
                let n = bytes.len().min(16);
                arr[..n].copy_from_slice(&bytes[..n]);
                self.emit(WasmIns::V128Const(i128::from_le_bytes(arr)));
            }
            InstructionData::NullAry {
                opcode: Opcode::Fence | Opcode::Nop,
            } => {}

            InstructionData::StackAddr {
                stack_slot, offset, ..
            } => {
                let fp = self.alloc.fp_local.ok_or_else(|| {
                    InternalError("stack_addr without allocated fp_local".to_owned())
                })?;
                let slot_off = self
                    .stack_offsets
                    .get(&stack_slot)
                    .copied()
                    .ok_or_else(|| InternalError("missing stack slot offset".to_owned()))?;
                let total = (slot_off as i32).wrapping_add(i32::from(offset));
                self.ensure_frame_allocated();
                self.emit(WasmIns::LocalGet(fp));
                if total != 0 {
                    self.emit(WasmIns::I32Const(total));
                    self.emit(WasmIns::I32Add);
                }
            }

            InstructionData::Unary { opcode, arg } => {
                let ty = res_ty.unwrap_or_else(|| self.val_type(arg));
                let src_ty = self.val_type(arg);
                match opcode {
                    Opcode::Ineg => {
                        if ty == types::I64 {
                            self.emit(WasmIns::I64Const(0));
                            self.push_value(arg)?;
                            self.emit(WasmIns::I64Sub);
                        } else if ty.is_vector() {
                            self.push_value(arg)?;
                            self.emit_vec_unary(opcode, ty)?;
                        } else {
                            self.emit(WasmIns::I32Const(0));
                            self.push_value(arg)?;
                            self.emit(WasmIns::I32Sub);
                            self.mask_subword_result(ty);
                        }
                    }
                    Opcode::Bnot => {
                        self.push_value(arg)?;
                        if ty == types::I64 {
                            self.emit(WasmIns::I64Const(-1));
                            self.emit(WasmIns::I64Xor);
                        } else if ty.is_vector() {
                            self.emit(WasmIns::V128Not);
                        } else {
                            self.emit(WasmIns::I32Const(-1));
                            self.emit(WasmIns::I32Xor);
                            self.mask_subword_result(ty);
                        }
                    }
                    Opcode::Iabs => {
                        if ty == types::I64 {
                            let s0 = self.alloc.scratch(ValType::I64, 0);
                            let s1 = self.alloc.scratch(ValType::I64, 1);
                            self.push_value(arg)?;
                            self.emit(WasmIns::LocalTee(s0));
                            self.emit(WasmIns::I64Const(63));
                            self.emit(WasmIns::I64ShrS);
                            self.emit(WasmIns::LocalTee(s1));
                            self.emit(WasmIns::LocalGet(s0));
                            self.emit(WasmIns::I64Xor);
                            self.emit(WasmIns::LocalGet(s1));
                            self.emit(WasmIns::I64Sub);
                        } else if ty.is_vector() {
                            self.push_value(arg)?;
                            self.emit_vec_unary(opcode, ty)?;
                        } else {
                            let s0 = self.alloc.scratch(ValType::I32, 0);
                            let s1 = self.alloc.scratch(ValType::I32, 1);
                            self.push_int_operand(arg, true)?;
                            self.emit(WasmIns::LocalTee(s0));
                            self.emit(WasmIns::I32Const(31));
                            self.emit(WasmIns::I32ShrS);
                            self.emit(WasmIns::LocalTee(s1));
                            self.emit(WasmIns::LocalGet(s0));
                            self.emit(WasmIns::I32Xor);
                            self.emit(WasmIns::LocalGet(s1));
                            self.emit(WasmIns::I32Sub);
                            self.mask_subword_result(ty);
                        }
                    }
                    Opcode::Clz => {
                        self.push_value(arg)?;
                        if ty == types::I64 {
                            self.emit(WasmIns::I64Clz);
                        } else {
                            self.emit(WasmIns::I32Clz);
                            if ty == types::I8 {
                                self.emit(WasmIns::I32Const(24));
                                self.emit(WasmIns::I32Sub);
                            } else if ty == types::I16 {
                                self.emit(WasmIns::I32Const(16));
                                self.emit(WasmIns::I32Sub);
                            }
                        }
                    }
                    Opcode::Ctz => {
                        self.push_value(arg)?;
                        if ty == types::I64 {
                            self.emit(WasmIns::I64Ctz);
                        } else if ty == types::I8 {
                            self.emit(WasmIns::I32Const(0x100));
                            self.emit(WasmIns::I32Or);
                            self.emit(WasmIns::I32Ctz);
                        } else if ty == types::I16 {
                            self.emit(WasmIns::I32Const(0x1_0000));
                            self.emit(WasmIns::I32Or);
                            self.emit(WasmIns::I32Ctz);
                        } else {
                            self.emit(WasmIns::I32Ctz);
                        }
                    }
                    Opcode::Popcnt => {
                        self.push_value(arg)?;
                        if ty == types::I64 {
                            self.emit(WasmIns::I64Popcnt);
                        } else if ty == types::I8X16 {
                            self.emit(WasmIns::I8x16Popcnt);
                        } else {
                            self.emit(WasmIns::I32Popcnt);
                        }
                    }
                    Opcode::Bswap => self.emit_bswap(arg, ty)?,
                    Opcode::Bmask => {
                        if ty == types::I64 {
                            self.emit(WasmIns::I64Const(-1));
                            self.emit(WasmIns::I64Const(0));
                        } else {
                            let all_ones = if ty == types::I8 {
                                0xFF
                            } else if ty == types::I16 {
                                0xFFFF
                            } else {
                                -1
                            };
                            self.emit(WasmIns::I32Const(all_ones));
                            self.emit(WasmIns::I32Const(0));
                        }
                        self.push_cond_i32(arg)?;
                        self.emit(WasmIns::Select);
                    }
                    Opcode::Sextend => {
                        self.push_value(arg)?;
                        match (src_ty, ty) {
                            (types::I8, types::I16) => {
                                self.emit(WasmIns::I32Extend8S);
                                self.mask_subword_result(types::I16);
                            }
                            (types::I8, types::I32) => self.emit(WasmIns::I32Extend8S),
                            (types::I16, types::I32) => self.emit(WasmIns::I32Extend16S),
                            (types::I8, types::I64) => {
                                self.emit(WasmIns::I32Extend8S);
                                self.emit(WasmIns::I64ExtendI32S);
                            }
                            (types::I16, types::I64) => {
                                self.emit(WasmIns::I32Extend16S);
                                self.emit(WasmIns::I64ExtendI32S);
                            }
                            (types::I32, types::I64) => self.emit(WasmIns::I64ExtendI32S),
                            _ => {
                                return Err(InternalError(format!(
                                    "wasm backend: unsupported sextend {src_ty} -> {ty}"
                                )));
                            }
                        }
                    }
                    Opcode::Uextend => {
                        self.push_value(arg)?;
                        // Because I8/I16 values are already zero-extended in i32, I8/I16 -> I32 is a no-op!
                        if ty == types::I64 && src_ty != types::I64 {
                            self.emit(WasmIns::I64ExtendI32U);
                        }
                    }
                    Opcode::Ireduce => {
                        self.push_value(arg)?;
                        if src_ty == types::I64 && ty != types::I64 {
                            self.emit(WasmIns::I32WrapI64);
                        }
                        self.mask_subword_result(ty);
                    }
                    Opcode::Fneg => {
                        self.push_value(arg)?;
                        if ty == types::F32 {
                            self.emit(WasmIns::F32Neg);
                        } else if ty == types::F64 {
                            self.emit(WasmIns::F64Neg);
                        } else {
                            self.emit_vec_unary(opcode, ty)?;
                        }
                    }
                    Opcode::Fabs => {
                        self.push_value(arg)?;
                        if ty == types::F32 {
                            self.emit(WasmIns::F32Abs);
                        } else if ty == types::F64 {
                            self.emit(WasmIns::F64Abs);
                        } else {
                            self.emit_vec_unary(opcode, ty)?;
                        }
                    }
                    Opcode::Sqrt => {
                        self.push_value(arg)?;
                        if ty == types::F32 {
                            self.emit(WasmIns::F32Sqrt);
                        } else if ty == types::F64 {
                            self.emit(WasmIns::F64Sqrt);
                        } else {
                            self.emit_vec_unary(opcode, ty)?;
                        }
                    }
                    Opcode::Ceil => {
                        self.push_value(arg)?;
                        if ty == types::F32 {
                            self.emit(WasmIns::F32Ceil);
                        } else if ty == types::F64 {
                            self.emit(WasmIns::F64Ceil);
                        } else {
                            self.emit_vec_unary(opcode, ty)?;
                        }
                    }
                    Opcode::Floor => {
                        self.push_value(arg)?;
                        if ty == types::F32 {
                            self.emit(WasmIns::F32Floor);
                        } else if ty == types::F64 {
                            self.emit(WasmIns::F64Floor);
                        } else {
                            self.emit_vec_unary(opcode, ty)?;
                        }
                    }
                    Opcode::Trunc => {
                        self.push_value(arg)?;
                        if ty == types::F32 {
                            self.emit(WasmIns::F32Trunc);
                        } else if ty == types::F64 {
                            self.emit(WasmIns::F64Trunc);
                        } else {
                            self.emit_vec_unary(opcode, ty)?;
                        }
                    }
                    Opcode::Nearest => {
                        self.push_value(arg)?;
                        if ty == types::F32 {
                            self.emit(WasmIns::F32Nearest);
                        } else if ty == types::F64 {
                            self.emit(WasmIns::F64Nearest);
                        } else {
                            self.emit_vec_unary(opcode, ty)?;
                        }
                    }
                    Opcode::Fpromote => {
                        self.push_value(arg)?;
                        self.emit(WasmIns::F64PromoteF32);
                    }
                    Opcode::Fdemote => {
                        self.push_value(arg)?;
                        self.emit(WasmIns::F32DemoteF64);
                    }
                    Opcode::FcvtFromSint => {
                        self.push_int_operand(arg, true)?;
                        match (src_ty, ty) {
                            (types::I64, types::F32) => self.emit(WasmIns::F32ConvertI64S),
                            (types::I64, types::F64) => self.emit(WasmIns::F64ConvertI64S),
                            (_, types::F32) => self.emit(WasmIns::F32ConvertI32S),
                            (_, types::F64) => self.emit(WasmIns::F64ConvertI32S),
                            _ => {
                                return Err(InternalError(format!(
                                    "wasm backend: unsupported fcvt_from_sint {src_ty} -> {ty}"
                                )));
                            }
                        }
                    }
                    Opcode::FcvtFromUint => {
                        self.push_value(arg)?;
                        match (src_ty, ty) {
                            (types::I64, types::F32) => self.emit(WasmIns::F32ConvertI64U),
                            (types::I64, types::F64) => self.emit(WasmIns::F64ConvertI64U),
                            (_, types::F32) => self.emit(WasmIns::F32ConvertI32U),
                            (_, types::F64) => self.emit(WasmIns::F64ConvertI32U),
                            _ => {
                                return Err(InternalError(format!(
                                    "wasm backend: unsupported fcvt_from_uint {src_ty} -> {ty}"
                                )));
                            }
                        }
                    }
                    Opcode::FcvtToSintSat | Opcode::FcvtToSint => {
                        self.push_value(arg)?;
                        match (src_ty, ty) {
                            (types::F32, types::I64) => self.emit(WasmIns::I64TruncSatF32S),
                            (types::F64, types::I64) => self.emit(WasmIns::I64TruncSatF64S),
                            (types::F32, _) => self.emit(WasmIns::I32TruncSatF32S),
                            (types::F64, _) => self.emit(WasmIns::I32TruncSatF64S),
                            _ => {
                                return Err(InternalError(format!(
                                    "wasm backend: unsupported fcvt_to_sint {src_ty} -> {ty}"
                                )));
                            }
                        }
                    }
                    Opcode::FcvtToUintSat | Opcode::FcvtToUint => {
                        self.push_value(arg)?;
                        match (src_ty, ty) {
                            (types::F32, types::I64) => self.emit(WasmIns::I64TruncSatF32U),
                            (types::F64, types::I64) => self.emit(WasmIns::I64TruncSatF64U),
                            (types::F32, _) => self.emit(WasmIns::I32TruncSatF32U),
                            (types::F64, _) => self.emit(WasmIns::I32TruncSatF64U),
                            _ => {
                                return Err(InternalError(format!(
                                    "wasm backend: unsupported fcvt_to_uint {src_ty} -> {ty}"
                                )));
                            }
                        }
                    }
                    Opcode::Splat => {
                        self.push_value(arg)?;
                        match ty {
                            types::I8X16 => self.emit(WasmIns::I8x16Splat),
                            types::I16X8 => self.emit(WasmIns::I16x8Splat),
                            types::I32X4 => self.emit(WasmIns::I32x4Splat),
                            types::I64X2 => self.emit(WasmIns::I64x2Splat),
                            types::F32X4 => self.emit(WasmIns::F32x4Splat),
                            types::F64X2 => self.emit(WasmIns::F64x2Splat),
                            _ => {
                                return Err(InternalError(format!(
                                    "wasm backend: unsupported splat {ty}"
                                )));
                            }
                        }
                    }
                    Opcode::VanyTrue => {
                        self.push_value(arg)?;
                        self.emit(WasmIns::V128AnyTrue);
                    }
                    Opcode::VallTrue => {
                        self.push_value(arg)?;
                        match src_ty {
                            types::I8X16 => self.emit(WasmIns::I8x16AllTrue),
                            types::I16X8 => self.emit(WasmIns::I16x8AllTrue),
                            types::I32X4 => self.emit(WasmIns::I32x4AllTrue),
                            types::I64X2 => self.emit(WasmIns::I64x2AllTrue),
                            _ => {
                                return Err(InternalError(format!(
                                    "wasm backend: unsupported vall_true {src_ty}"
                                )));
                            }
                        }
                    }
                    Opcode::VhighBits => {
                        self.push_value(arg)?;
                        match src_ty {
                            types::I8X16 => self.emit(WasmIns::I8x16Bitmask),
                            types::I16X8 => self.emit(WasmIns::I16x8Bitmask),
                            types::I32X4 => self.emit(WasmIns::I32x4Bitmask),
                            types::I64X2 => self.emit(WasmIns::I64x2Bitmask),
                            _ => {
                                return Err(InternalError(format!(
                                    "wasm backend: unsupported vhigh_bits {src_ty}"
                                )));
                            }
                        }
                    }
                    other => {
                        return Err(InternalError(format!(
                            "wasm backend: unsupported unary opcode {other} ({src_ty} -> {ty})"
                        )));
                    }
                }
            }

            InstructionData::Binary { opcode, args } => {
                let ty = res_ty.unwrap_or_else(|| self.val_type(args[0]));
                let a = args[0];
                let b = args[1];
                match opcode {
                    Opcode::Iadd => {
                        self.push_value(a)?;
                        self.push_value(b)?;
                        if ty.is_vector() {
                            self.emit_vec_binary(opcode, ty)?;
                        } else if ty == types::I64 {
                            self.emit(WasmIns::I64Add);
                        } else {
                            self.emit(WasmIns::I32Add);
                            self.mask_subword_result(ty);
                        }
                    }
                    Opcode::Isub => {
                        self.push_value(a)?;
                        self.push_value(b)?;
                        if ty.is_vector() {
                            self.emit_vec_binary(opcode, ty)?;
                        } else if ty == types::I64 {
                            self.emit(WasmIns::I64Sub);
                        } else {
                            self.emit(WasmIns::I32Sub);
                            self.mask_subword_result(ty);
                        }
                    }
                    Opcode::Imul => {
                        self.push_value(a)?;
                        self.push_value(b)?;
                        if ty.is_vector() {
                            self.emit_vec_binary(opcode, ty)?;
                        } else if ty == types::I64 {
                            self.emit(WasmIns::I64Mul);
                        } else {
                            self.emit(WasmIns::I32Mul);
                            self.mask_subword_result(ty);
                        }
                    }
                    Opcode::Smulhi => self.emit_mulhi(true, ty, a, b)?,
                    Opcode::Umulhi => self.emit_mulhi(false, ty, a, b)?,
                    Opcode::Sdiv => {
                        self.push_int_operand(a, true)?;
                        self.push_int_operand(b, true)?;
                        if ty == types::I64 {
                            self.emit(WasmIns::I64DivS);
                        } else {
                            self.emit(WasmIns::I32DivS);
                            self.mask_subword_result(ty);
                        }
                    }
                    Opcode::Udiv => {
                        self.push_value(a)?;
                        self.push_value(b)?;
                        if ty == types::I64 {
                            self.emit(WasmIns::I64DivU);
                        } else {
                            self.emit(WasmIns::I32DivU);
                            self.mask_subword_result(ty);
                        }
                    }
                    Opcode::Srem => {
                        self.push_int_operand(a, true)?;
                        self.push_int_operand(b, true)?;
                        if ty == types::I64 {
                            self.emit(WasmIns::I64RemS);
                        } else {
                            self.emit(WasmIns::I32RemS);
                            self.mask_subword_result(ty);
                        }
                    }
                    Opcode::Urem => {
                        self.push_value(a)?;
                        self.push_value(b)?;
                        if ty == types::I64 {
                            self.emit(WasmIns::I64RemU);
                        } else {
                            self.emit(WasmIns::I32RemU);
                            self.mask_subword_result(ty);
                        }
                    }
                    Opcode::Band => {
                        if self.const_i32_val(a).is_some() && self.const_i32_val(b).is_none() {
                            self.push_value(b)?;
                            self.push_value(a)?;
                        } else {
                            self.push_value(a)?;
                            self.push_value(b)?;
                        }
                        if ty == types::I64 {
                            self.emit(WasmIns::I64And);
                        } else if ty.is_vector() {
                            self.emit(WasmIns::V128And);
                        } else {
                            self.emit(WasmIns::I32And);
                        }
                    }
                    Opcode::Bor => {
                        self.push_value(a)?;
                        self.push_value(b)?;
                        if ty == types::I64 {
                            self.emit(WasmIns::I64Or);
                        } else if ty.is_vector() {
                            self.emit(WasmIns::V128Or);
                        } else {
                            self.emit(WasmIns::I32Or);
                        }
                    }
                    Opcode::Bxor => {
                        self.push_value(a)?;
                        self.push_value(b)?;
                        if ty == types::I64 {
                            self.emit(WasmIns::I64Xor);
                        } else if ty.is_vector() {
                            self.emit(WasmIns::V128Xor);
                        } else {
                            self.emit(WasmIns::I32Xor);
                        }
                    }
                    Opcode::Ishl | Opcode::Ushr | Opcode::Sshr | Opcode::Rotl | Opcode::Rotr => {
                        self.emit_shift_or_rotate(opcode, ty, a, b)?;
                    }
                    Opcode::Smin | Opcode::Smax | Opcode::Umin | Opcode::Umax => {
                        if ty.is_vector() {
                            self.push_value(a)?;
                            self.push_value(b)?;
                            self.emit_vec_binary(opcode, ty)?;
                        } else {
                            self.emit_int_minmax(opcode, ty, a, b)?;
                        }
                    }
                    Opcode::Fadd => {
                        self.push_value(a)?;
                        self.push_value(b)?;
                        if ty == types::F32 {
                            self.emit(WasmIns::F32Add);
                        } else if ty == types::F64 {
                            self.emit(WasmIns::F64Add);
                        } else {
                            self.emit_vec_binary(opcode, ty)?;
                        }
                    }
                    Opcode::Fsub => {
                        self.push_value(a)?;
                        self.push_value(b)?;
                        if ty == types::F32 {
                            self.emit(WasmIns::F32Sub);
                        } else if ty == types::F64 {
                            self.emit(WasmIns::F64Sub);
                        } else {
                            self.emit_vec_binary(opcode, ty)?;
                        }
                    }
                    Opcode::Fmul => {
                        self.push_value(a)?;
                        self.push_value(b)?;
                        if ty == types::F32 {
                            self.emit(WasmIns::F32Mul);
                        } else if ty == types::F64 {
                            self.emit(WasmIns::F64Mul);
                        } else {
                            self.emit_vec_binary(opcode, ty)?;
                        }
                    }
                    Opcode::Fdiv => {
                        self.push_value(a)?;
                        self.push_value(b)?;
                        if ty == types::F32 {
                            self.emit(WasmIns::F32Div);
                        } else if ty == types::F64 {
                            self.emit(WasmIns::F64Div);
                        } else {
                            self.emit_vec_binary(opcode, ty)?;
                        }
                    }
                    Opcode::Fmin => {
                        self.push_value(a)?;
                        self.push_value(b)?;
                        if ty == types::F32 {
                            self.emit(WasmIns::F32Min);
                        } else if ty == types::F64 {
                            self.emit(WasmIns::F64Min);
                        } else {
                            self.emit_vec_binary(opcode, ty)?;
                        }
                    }
                    Opcode::Fmax => {
                        self.push_value(a)?;
                        self.push_value(b)?;
                        if ty == types::F32 {
                            self.emit(WasmIns::F32Max);
                        } else if ty == types::F64 {
                            self.emit(WasmIns::F64Max);
                        } else {
                            self.emit_vec_binary(opcode, ty)?;
                        }
                    }
                    Opcode::Fcopysign => {
                        self.push_value(a)?;
                        self.push_value(b)?;
                        if ty == types::F32 {
                            self.emit(WasmIns::F32Copysign);
                        } else {
                            self.emit(WasmIns::F64Copysign);
                        }
                    }
                    Opcode::SaddSat | Opcode::UaddSat | Opcode::SsubSat | Opcode::UsubSat => {
                        self.push_value(a)?;
                        self.push_value(b)?;
                        self.emit_vec_binary(opcode, ty)?;
                    }
                    Opcode::Swizzle => {
                        self.push_value(a)?;
                        self.push_value(b)?;
                        self.emit(WasmIns::I8x16Swizzle);
                    }
                    other => {
                        return Err(InternalError(format!(
                            "wasm backend: unsupported binary opcode {other} ({ty})"
                        )));
                    }
                }
            }

            InstructionData::IntCompare { cond, args, .. } => {
                let op_ty = self.val_type(args[0]);
                if op_ty.is_vector() {
                    self.push_value(args[0])?;
                    self.push_value(args[1])?;
                    self.emit_vec_icmp(cond, op_ty)?;
                } else {
                    let is_signed = matches!(
                        cond,
                        IntCC::SignedLessThan
                            | IntCC::SignedLessThanOrEqual
                            | IntCC::SignedGreaterThan
                            | IntCC::SignedGreaterThanOrEqual
                    );
                    self.push_int_operand(args[0], is_signed)?;
                    self.push_int_operand(args[1], is_signed)?;
                    if op_ty == types::I64 {
                        self.emit(match cond {
                            IntCC::Equal => WasmIns::I64Eq,
                            IntCC::NotEqual => WasmIns::I64Ne,
                            IntCC::SignedLessThan => WasmIns::I64LtS,
                            IntCC::UnsignedLessThan => WasmIns::I64LtU,
                            IntCC::SignedGreaterThan => WasmIns::I64GtS,
                            IntCC::UnsignedGreaterThan => WasmIns::I64GtU,
                            IntCC::SignedLessThanOrEqual => WasmIns::I64LeS,
                            IntCC::UnsignedLessThanOrEqual => WasmIns::I64LeU,
                            IntCC::SignedGreaterThanOrEqual => WasmIns::I64GeS,
                            IntCC::UnsignedGreaterThanOrEqual => WasmIns::I64GeU,
                        });
                    } else {
                        self.emit(match cond {
                            IntCC::Equal => WasmIns::I32Eq,
                            IntCC::NotEqual => WasmIns::I32Ne,
                            IntCC::SignedLessThan => WasmIns::I32LtS,
                            IntCC::UnsignedLessThan => WasmIns::I32LtU,
                            IntCC::SignedGreaterThan => WasmIns::I32GtS,
                            IntCC::UnsignedGreaterThan => WasmIns::I32GtU,
                            IntCC::SignedLessThanOrEqual => WasmIns::I32LeS,
                            IntCC::UnsignedLessThanOrEqual => WasmIns::I32LeU,
                            IntCC::SignedGreaterThanOrEqual => WasmIns::I32GeS,
                            IntCC::UnsignedGreaterThanOrEqual => WasmIns::I32GeU,
                        });
                    }
                }
            }

            InstructionData::FloatCompare { cond, args, .. } => {
                let op_ty = self.val_type(args[0]);
                if op_ty.is_vector() {
                    self.push_value(args[0])?;
                    self.push_value(args[1])?;
                    self.emit_vec_fcmp(cond, op_ty)?;
                } else {
                    self.emit_scalar_fcmp(cond, op_ty, args[0], args[1])?;
                }
            }

            InstructionData::Ternary { opcode, args } => match opcode {
                Opcode::Select | Opcode::SelectSpectreGuard => {
                    self.push_value(args[1])?;
                    self.push_value(args[2])?;
                    self.push_cond_i32(args[0])?;
                    self.emit(WasmIns::Select);
                }
                Opcode::Bitselect => {
                    self.push_value(args[1])?;
                    self.push_value(args[2])?;
                    self.push_value(args[0])?;
                    self.emit(WasmIns::V128Bitselect);
                }
                other => {
                    return Err(InternalError(format!(
                        "wasm backend: unsupported ternary opcode {other}"
                    )));
                }
            },

            InstructionData::BinaryImm8 {
                opcode: Opcode::Extractlane,
                arg,
                imm,
            } => {
                let vec_ty = self.val_type(arg);
                self.push_value(arg)?;
                match vec_ty {
                    types::I8X16 => self.emit(WasmIns::I8x16ExtractLaneU(imm)),
                    types::I16X8 => self.emit(WasmIns::I16x8ExtractLaneU(imm)),
                    types::I32X4 => self.emit(WasmIns::I32x4ExtractLane(imm)),
                    types::I64X2 => self.emit(WasmIns::I64x2ExtractLane(imm)),
                    types::F32X4 => self.emit(WasmIns::F32x4ExtractLane(imm)),
                    types::F64X2 => self.emit(WasmIns::F64x2ExtractLane(imm)),
                    _ => {
                        return Err(InternalError(format!(
                            "wasm backend: unsupported extractlane on {vec_ty}"
                        )));
                    }
                }
            }

            InstructionData::TernaryImm8 {
                opcode: Opcode::Insertlane,
                args,
                imm,
            } => {
                let vec_ty = self.val_type(args[0]);
                self.push_value(args[0])?;
                self.push_value(args[1])?;
                match vec_ty {
                    types::I8X16 => self.emit(WasmIns::I8x16ReplaceLane(imm)),
                    types::I16X8 => self.emit(WasmIns::I16x8ReplaceLane(imm)),
                    types::I32X4 => self.emit(WasmIns::I32x4ReplaceLane(imm)),
                    types::I64X2 => self.emit(WasmIns::I64x2ReplaceLane(imm)),
                    types::F32X4 => self.emit(WasmIns::F32x4ReplaceLane(imm)),
                    types::F64X2 => self.emit(WasmIns::F64x2ReplaceLane(imm)),
                    _ => {
                        return Err(InternalError(format!(
                            "wasm backend: unsupported insertlane on {vec_ty}"
                        )));
                    }
                }
            }

            InstructionData::Shuffle { args, imm, .. } => {
                let mask_bytes = self.func.dfg.immediates.get(imm).ok_or_else(|| {
                    InternalError("wasm backend: missing shuffle immediate".to_owned())
                })?;
                let mut lanes = [0u8; 16];
                let n = mask_bytes.as_slice().len().min(16);
                lanes[..n].copy_from_slice(&mask_bytes.as_slice()[..n]);
                self.push_value(args[0])?;
                self.push_value(args[1])?;
                self.emit(WasmIns::I8x16Shuffle(lanes));
            }

            InstructionData::Load {
                opcode,
                arg,
                offset,
                ..
            } => {
                let ty = res_ty.unwrap_or(types::I32);
                let mem = self.resolve_addr_and_offset(arg, i32::from(offset))?;
                self.emit_load(opcode, ty, mem)?;
            }

            InstructionData::LoadNoOffset { opcode, arg, .. } => {
                let ty = res_ty.unwrap_or(types::I32);
                if opcode == Opcode::Bitcast {
                    let src_ty = self.val_type(arg);
                    self.push_value(arg)?;
                    match (src_ty, ty) {
                        (types::I32, types::F32) => self.emit(WasmIns::F32ReinterpretI32),
                        (types::F32, types::I32) => self.emit(WasmIns::I32ReinterpretF32),
                        (types::I64, types::F64) => self.emit(WasmIns::F64ReinterpretI64),
                        (types::F64, types::I64) => self.emit(WasmIns::I64ReinterpretF64),
                        (a, b) if a == b || (a.is_vector() && b.is_vector()) => {}
                        _ => {
                            return Err(InternalError(format!(
                                "wasm backend: unsupported bitcast {src_ty} -> {ty}"
                            )));
                        }
                    }
                } else {
                    let mem = self.resolve_addr_and_offset(arg, 0)?;
                    self.emit_load(opcode, ty, mem)?;
                }
            }

            InstructionData::Store {
                opcode,
                args,
                offset,
                ..
            } => {
                self.emit_store_with_offset(opcode, args[0], args[1], i32::from(offset))?;
            }

            InstructionData::StoreNoOffset { opcode, args, .. } => {
                self.emit_store_with_offset(opcode, args[0], args[1], 0)?;
            }

            InstructionData::AtomicRmw { op, args, .. } => {
                let ty = res_ty.unwrap_or(types::I32);
                self.emit_single_threaded_atomic_rmw(op, ty, args[0], args[1])?;
            }

            InstructionData::AtomicCas { args, .. } => {
                let ty = res_ty.unwrap_or(types::I32);
                self.emit_single_threaded_atomic_cas(ty, args[0], args[1], args[2])?;
            }

            InstructionData::Call { .. } | InstructionData::CallIndirect { .. } => {
                self.emit_call_inst(inst)?;
            }

            InstructionData::Trap { .. } => {
                self.emit(WasmIns::Unreachable);
            }

            InstructionData::CondTrap { opcode, arg, .. } => {
                self.push_cond_i32(arg)?;
                if opcode == Opcode::Trapz {
                    self.emit(WasmIns::I32Eqz);
                }
                self.emit(WasmIns::If(BlockType::Empty));
                self.emit(WasmIns::Unreachable);
                self.emit(WasmIns::End);
            }

            other => {
                return Err(InternalError(format!(
                    "wasm backend: unsupported CLIF instruction {other:?}"
                )));
            }
        }
        Ok(())
    }

    /// Emits exact high-half multiplication (`smulhi` / `umulhi`) for `I8`, `I16`, `I32`, and `I64`
    /// (generated by Cranelift's egraph strength reduction of constant integer division/remainder).
    fn emit_mulhi(&mut self, signed: bool, ty: Type, a: Value, b: Value) -> Result<()> {
        if ty == types::I8 {
            self.push_int_operand(a, signed)?;
            self.push_int_operand(b, signed)?;
            self.emit(WasmIns::I32Mul);
            self.emit(WasmIns::I32Const(8));
            self.emit(WasmIns::I32ShrU);
            if signed {
                self.mask_subword_result(types::I8);
            }
            return Ok(());
        }
        if ty == types::I16 {
            self.push_int_operand(a, signed)?;
            self.push_int_operand(b, signed)?;
            self.emit(WasmIns::I32Mul);
            self.emit(WasmIns::I32Const(16));
            self.emit(WasmIns::I32ShrU);
            return Ok(());
        }
        if ty == types::I32 {
            self.push_value(a)?;
            self.emit(if signed {
                WasmIns::I64ExtendI32S
            } else {
                WasmIns::I64ExtendI32U
            });
            self.push_value(b)?;
            self.emit(if signed {
                WasmIns::I64ExtendI32S
            } else {
                WasmIns::I64ExtendI32U
            });
            self.emit(WasmIns::I64Mul);
            self.emit(WasmIns::I64Const(32));
            self.emit(WasmIns::I64ShrU);
            self.emit(WasmIns::I32WrapI64);
            return Ok(());
        }
        if ty == types::I64 {
            // Evaluate both operands before touching scratch locals to avoid aliasing with inlined
            // sub-expressions.
            self.push_value(a)?;
            self.push_value(b)?;
            let sa = self.alloc.scratch(ValType::I64, 0);
            let sb = self.alloc.scratch(ValType::I64, 1);
            let su0 = self.alloc.scratch(ValType::I64, 2);
            let su1 = self.alloc.scratch(ValType::I64, 3);
            let sv0 = self.alloc.scratch(ValType::I64, 4);
            let sv1 = self.alloc.scratch(ValType::I64, 5);
            let st = self.alloc.scratch(ValType::I64, 6);
            self.emit(WasmIns::LocalSet(sb));
            self.emit(WasmIns::LocalSet(sa));

            // u0 = sa & 0xFFFF_FFFF; u1 = sa >>> 32
            self.emit(WasmIns::LocalGet(sa));
            self.emit(WasmIns::I64Const(0xFFFF_FFFF));
            self.emit(WasmIns::I64And);
            self.emit(WasmIns::LocalSet(su0));
            self.emit(WasmIns::LocalGet(sa));
            self.emit(WasmIns::I64Const(32));
            self.emit(WasmIns::I64ShrU);
            self.emit(WasmIns::LocalSet(su1));

            // v0 = sb & 0xFFFF_FFFF; v1 = sb >>> 32
            self.emit(WasmIns::LocalGet(sb));
            self.emit(WasmIns::I64Const(0xFFFF_FFFF));
            self.emit(WasmIns::I64And);
            self.emit(WasmIns::LocalSet(sv0));
            self.emit(WasmIns::LocalGet(sb));
            self.emit(WasmIns::I64Const(32));
            self.emit(WasmIns::I64ShrU);
            self.emit(WasmIns::LocalSet(sv1));

            // t = u1 * v0 + ((u0 * v0) >>> 32)
            self.emit(WasmIns::LocalGet(su1));
            self.emit(WasmIns::LocalGet(sv0));
            self.emit(WasmIns::I64Mul);
            self.emit(WasmIns::LocalGet(su0));
            self.emit(WasmIns::LocalGet(sv0));
            self.emit(WasmIns::I64Mul);
            self.emit(WasmIns::I64Const(32));
            self.emit(WasmIns::I64ShrU);
            self.emit(WasmIns::I64Add);
            self.emit(WasmIns::LocalSet(st));

            // umulhi = (u1 * v1) + (t >>> 32) + ((u0 * v1 + (t & 0xFFFF_FFFF)) >>> 32)
            self.emit(WasmIns::LocalGet(su1));
            self.emit(WasmIns::LocalGet(sv1));
            self.emit(WasmIns::I64Mul);
            self.emit(WasmIns::LocalGet(st));
            self.emit(WasmIns::I64Const(32));
            self.emit(WasmIns::I64ShrU);
            self.emit(WasmIns::I64Add);
            self.emit(WasmIns::LocalGet(su0));
            self.emit(WasmIns::LocalGet(sv1));
            self.emit(WasmIns::I64Mul);
            self.emit(WasmIns::LocalGet(st));
            self.emit(WasmIns::I64Const(0xFFFF_FFFF));
            self.emit(WasmIns::I64And);
            self.emit(WasmIns::I64Add);
            self.emit(WasmIns::I64Const(32));
            self.emit(WasmIns::I64ShrU);
            self.emit(WasmIns::I64Add);

            if signed {
                // smulhi(a, b) = umulhi(a, b) - ((a >>s 63) & b) - ((b >>s 63) & a)
                self.emit(WasmIns::LocalGet(sa));
                self.emit(WasmIns::I64Const(63));
                self.emit(WasmIns::I64ShrS);
                self.emit(WasmIns::LocalGet(sb));
                self.emit(WasmIns::I64And);
                self.emit(WasmIns::I64Sub);
                self.emit(WasmIns::LocalGet(sb));
                self.emit(WasmIns::I64Const(63));
                self.emit(WasmIns::I64ShrS);
                self.emit(WasmIns::LocalGet(sa));
                self.emit(WasmIns::I64And);
                self.emit(WasmIns::I64Sub);
            }
            return Ok(());
        }
        Err(InternalError(format!(
            "wasm backend: unsupported mulhi type {ty}"
        )))
    }

    fn emit_load(&mut self, opcode: Opcode, ty: Type, mut mem: MemArg) -> Result<()> {
        let nat_align = |bytes: u64, log2_max: u32| -> u32 {
            if mem.offset.is_multiple_of(bytes) {
                log2_max
            } else {
                0
            }
        };
        match opcode {
            Opcode::Load | Opcode::AtomicLoad => {
                if ty == types::I8 {
                    self.emit(WasmIns::I32Load8U(mem));
                } else if ty == types::I16 {
                    mem.align = nat_align(2, 1);
                    self.emit(WasmIns::I32Load16U(mem));
                } else if ty == types::I32 {
                    mem.align = nat_align(4, 2);
                    self.emit(WasmIns::I32Load(mem));
                } else if ty == types::I64 {
                    mem.align = nat_align(8, 3);
                    self.emit(WasmIns::I64Load(mem));
                } else if ty == types::F32 {
                    mem.align = nat_align(4, 2);
                    self.emit(WasmIns::F32Load(mem));
                } else if ty == types::F64 {
                    mem.align = nat_align(8, 3);
                    self.emit(WasmIns::F64Load(mem));
                } else if ty.is_vector() && ty.bits() == 128 {
                    mem.align = nat_align(16, 4);
                    self.emit(WasmIns::V128Load(mem));
                } else {
                    return Err(InternalError(format!(
                        "wasm backend: unsupported load type {ty}"
                    )));
                }
            }
            Opcode::Uload8 => {
                if ty == types::I64 {
                    self.emit(WasmIns::I64Load8U(mem));
                } else {
                    self.emit(WasmIns::I32Load8U(mem));
                }
            }
            Opcode::Sload8 => {
                if ty == types::I64 {
                    self.emit(WasmIns::I64Load8S(mem));
                } else {
                    self.emit(WasmIns::I32Load8S(mem));
                }
            }
            Opcode::Uload16 => {
                mem.align = nat_align(2, 1);
                if ty == types::I64 {
                    self.emit(WasmIns::I64Load16U(mem));
                } else {
                    self.emit(WasmIns::I32Load16U(mem));
                }
            }
            Opcode::Sload16 => {
                mem.align = nat_align(2, 1);
                if ty == types::I64 {
                    self.emit(WasmIns::I64Load16S(mem));
                } else {
                    self.emit(WasmIns::I32Load16S(mem));
                }
            }
            Opcode::Uload32 => {
                mem.align = nat_align(4, 2);
                self.emit(WasmIns::I64Load32U(mem));
            }
            Opcode::Sload32 => {
                mem.align = nat_align(4, 2);
                self.emit(WasmIns::I64Load32S(mem));
            }
            other => {
                return Err(InternalError(format!(
                    "wasm backend: unsupported load opcode {other}"
                )));
            }
        }
        Ok(())
    }

    fn emit_store(&mut self, opcode: Opcode, val_ty: Type, mut mem: MemArg) -> Result<()> {
        let nat_align = |bytes: u64, log2_max: u32| -> u32 {
            if mem.offset.is_multiple_of(bytes) {
                log2_max
            } else {
                0
            }
        };
        match opcode {
            Opcode::Store | Opcode::AtomicStore => {
                if val_ty == types::I8 {
                    self.emit(WasmIns::I32Store8(mem));
                } else if val_ty == types::I16 {
                    mem.align = nat_align(2, 1);
                    self.emit(WasmIns::I32Store16(mem));
                } else if val_ty == types::I32 {
                    mem.align = nat_align(4, 2);
                    self.emit(WasmIns::I32Store(mem));
                } else if val_ty == types::I64 {
                    mem.align = nat_align(8, 3);
                    self.emit(WasmIns::I64Store(mem));
                } else if val_ty == types::F32 {
                    mem.align = nat_align(4, 2);
                    self.emit(WasmIns::F32Store(mem));
                } else if val_ty == types::F64 {
                    mem.align = nat_align(8, 3);
                    self.emit(WasmIns::F64Store(mem));
                } else if val_ty.is_vector() && val_ty.bits() == 128 {
                    mem.align = nat_align(16, 4);
                    self.emit(WasmIns::V128Store(mem));
                } else {
                    return Err(InternalError(format!(
                        "wasm backend: unsupported store type {val_ty}"
                    )));
                }
            }
            Opcode::Istore8 => {
                if val_ty == types::I64 {
                    self.emit(WasmIns::I64Store8(mem));
                } else {
                    self.emit(WasmIns::I32Store8(mem));
                }
            }
            Opcode::Istore16 => {
                mem.align = nat_align(2, 1);
                if val_ty == types::I64 {
                    self.emit(WasmIns::I64Store16(mem));
                } else {
                    self.emit(WasmIns::I32Store16(mem));
                }
            }
            Opcode::Istore32 => {
                mem.align = nat_align(4, 2);
                if val_ty == types::I64 {
                    self.emit(WasmIns::I64Store32(mem));
                } else {
                    self.emit(WasmIns::I32Store(mem));
                }
            }
            other => {
                return Err(InternalError(format!(
                    "wasm backend: unsupported store opcode {other}"
                )));
            }
        }
        Ok(())
    }

    fn emit_shift_or_rotate(
        &mut self,
        opcode: Opcode,
        ty: Type,
        val: Value,
        amt: Value,
    ) -> Result<()> {
        if ty.is_vector() {
            self.push_value(val)?;
            self.push_value(amt)?;
            if self.val_type(amt) == types::I64 {
                self.emit(WasmIns::I32WrapI64);
            }
            return self.emit_vec_binary(opcode, ty);
        }
        let amt_ty = self.val_type(amt);
        if ty == types::I64 {
            self.push_value(val)?;
            self.push_value(amt)?;
            if amt_ty != types::I64 {
                self.emit(WasmIns::I64ExtendI32U);
            }
            self.emit(match opcode {
                Opcode::Ishl => WasmIns::I64Shl,
                Opcode::Ushr => WasmIns::I64ShrU,
                Opcode::Sshr => WasmIns::I64ShrS,
                Opcode::Rotl => WasmIns::I64Rotl,
                Opcode::Rotr => WasmIns::I64Rotr,
                other => {
                    return Err(InternalError(format!(
                        "wasm backend: unsupported 64-bit shift/rotate opcode {other}"
                    )));
                }
            });
        } else {
            let signed = opcode == Opcode::Sshr;
            self.push_int_operand(val, signed)?;
            self.push_value(amt)?;
            if amt_ty == types::I64 {
                self.emit(WasmIns::I32WrapI64);
            }
            self.emit(match opcode {
                Opcode::Ishl => WasmIns::I32Shl,
                Opcode::Ushr => WasmIns::I32ShrU,
                Opcode::Sshr => WasmIns::I32ShrS,
                Opcode::Rotl => WasmIns::I32Rotl,
                Opcode::Rotr => WasmIns::I32Rotr,
                other => {
                    return Err(InternalError(format!(
                        "wasm backend: unsupported 32-bit shift/rotate opcode {other}"
                    )));
                }
            });
            self.mask_subword_result(ty);
        }
        Ok(())
    }

    fn emit_int_minmax(&mut self, opcode: Opcode, ty: Type, a: Value, b: Value) -> Result<()> {
        let is_signed = matches!(opcode, Opcode::Smin | Opcode::Smax);
        let wasm_ty = clif_type_to_wasm(ty);
        let sa = self.alloc.scratch(wasm_ty, 0);
        let b_is_const = (ty == types::I64 && self.const_i64_val(b).is_some())
            || (ty == types::I32 && self.const_i32_val(b).is_some());
        self.push_int_operand(a, is_signed)?;
        if b_is_const {
            self.emit(WasmIns::LocalTee(sa));
            self.push_int_operand(b, is_signed)?;
            self.emit(WasmIns::LocalGet(sa));
            self.push_int_operand(b, is_signed)?;
        } else {
            // Evaluate `b` onto the Wasm stack before touching scratch locals so tree-inlined
            // sub-expressions (e.g. `smin(x, y - smin(z, w))`) cannot clobber `sa`.
            self.push_int_operand(b, is_signed)?;
            let sb = self.alloc.scratch(wasm_ty, 1);
            self.emit(WasmIns::LocalSet(sb));
            self.emit(WasmIns::LocalTee(sa));
            self.emit(WasmIns::LocalGet(sb));
            self.emit(WasmIns::LocalGet(sa));
            self.emit(WasmIns::LocalGet(sb));
        }
        if ty == types::I64 {
            self.emit(match opcode {
                Opcode::Smin => WasmIns::I64LtS,
                Opcode::Smax => WasmIns::I64GtS,
                Opcode::Umin => WasmIns::I64LtU,
                Opcode::Umax => WasmIns::I64GtU,
                other => {
                    return Err(InternalError(format!(
                        "wasm backend: unsupported 64-bit minmax opcode {other}"
                    )));
                }
            });
        } else {
            self.emit(match opcode {
                Opcode::Smin => WasmIns::I32LtS,
                Opcode::Smax => WasmIns::I32GtS,
                Opcode::Umin => WasmIns::I32LtU,
                Opcode::Umax => WasmIns::I32GtU,
                other => {
                    return Err(InternalError(format!(
                        "wasm backend: unsupported 32-bit minmax opcode {other}"
                    )));
                }
            });
        }
        self.emit(WasmIns::Select);
        self.mask_subword_result(ty);
        Ok(())
    }

    fn emit_bswap(&mut self, arg: Value, ty: Type) -> Result<()> {
        if ty == types::I16 {
            let s = self.alloc.scratch(ValType::I32, 0);
            self.push_value(arg)?;
            self.emit(WasmIns::LocalTee(s));
            self.emit(WasmIns::I32Const(8));
            self.emit(WasmIns::I32ShrU);
            self.emit(WasmIns::LocalGet(s));
            self.emit(WasmIns::I32Const(8));
            self.emit(WasmIns::I32Shl);
            self.emit(WasmIns::I32Or);
            self.mask_subword_result(types::I16);
        } else if ty == types::I32 {
            let s = self.alloc.scratch(ValType::I32, 0);
            self.push_value(arg)?;
            self.emit(WasmIns::LocalTee(s));
            self.emit(WasmIns::I32Const(24));
            self.emit(WasmIns::I32ShrU);
            self.emit(WasmIns::LocalGet(s));
            self.emit(WasmIns::I32Const(8));
            self.emit(WasmIns::I32ShrU);
            self.emit(WasmIns::I32Const(0xFF00));
            self.emit(WasmIns::I32And);
            self.emit(WasmIns::I32Or);
            self.emit(WasmIns::LocalGet(s));
            self.emit(WasmIns::I32Const(8));
            self.emit(WasmIns::I32Shl);
            self.emit(WasmIns::I32Const(0x00FF_0000));
            self.emit(WasmIns::I32And);
            self.emit(WasmIns::I32Or);
            self.emit(WasmIns::LocalGet(s));
            self.emit(WasmIns::I32Const(24));
            self.emit(WasmIns::I32Shl);
            self.emit(WasmIns::I32Or);
        } else if ty == types::I64 {
            let s = self.alloc.scratch(ValType::I64, 0);
            self.push_value(arg)?;
            self.emit(WasmIns::LocalSet(s));
            for i in 0..8i64 {
                self.emit(WasmIns::LocalGet(s));
                let shift = (7 - 2 * i) * 8;
                if shift > 0 {
                    self.emit(WasmIns::I64Const(shift));
                    self.emit(WasmIns::I64Shl);
                } else if shift < 0 {
                    self.emit(WasmIns::I64Const(-shift));
                    self.emit(WasmIns::I64ShrU);
                }
                let mask = 0xFFi64 << ((7 - i) * 8);
                self.emit(WasmIns::I64Const(mask));
                self.emit(WasmIns::I64And);
                if i > 0 {
                    self.emit(WasmIns::I64Or);
                }
            }
        } else {
            self.push_value(arg)?;
        }
        Ok(())
    }

    fn emit_scalar_fcmp(&mut self, cond: FloatCC, ty: Type, a: Value, b: Value) -> Result<()> {
        let is_f64 = ty == types::F64;
        let eq = if is_f64 {
            WasmIns::F64Eq
        } else {
            WasmIns::F32Eq
        };
        let ne = if is_f64 {
            WasmIns::F64Ne
        } else {
            WasmIns::F32Ne
        };
        let lt = if is_f64 {
            WasmIns::F64Lt
        } else {
            WasmIns::F32Lt
        };
        let le = if is_f64 {
            WasmIns::F64Le
        } else {
            WasmIns::F32Le
        };
        let gt = if is_f64 {
            WasmIns::F64Gt
        } else {
            WasmIns::F32Gt
        };
        let ge = if is_f64 {
            WasmIns::F64Ge
        } else {
            WasmIns::F32Ge
        };

        match cond {
            FloatCC::Equal => {
                self.push_value(a)?;
                self.push_value(b)?;
                self.emit(eq);
            }
            FloatCC::NotEqual => {
                self.push_value(a)?;
                self.push_value(b)?;
                self.emit(ne);
            }
            FloatCC::LessThan => {
                self.push_value(a)?;
                self.push_value(b)?;
                self.emit(lt);
            }
            FloatCC::LessThanOrEqual => {
                self.push_value(a)?;
                self.push_value(b)?;
                self.emit(le);
            }
            FloatCC::GreaterThan => {
                self.push_value(a)?;
                self.push_value(b)?;
                self.emit(gt);
            }
            FloatCC::GreaterThanOrEqual => {
                self.push_value(a)?;
                self.push_value(b)?;
                self.emit(ge);
            }
            FloatCC::UnorderedOrLessThan => {
                self.push_value(a)?;
                self.push_value(b)?;
                self.emit(ge);
                self.emit(WasmIns::I32Eqz);
            }
            FloatCC::UnorderedOrLessThanOrEqual => {
                self.push_value(a)?;
                self.push_value(b)?;
                self.emit(gt);
                self.emit(WasmIns::I32Eqz);
            }
            FloatCC::UnorderedOrGreaterThan => {
                self.push_value(a)?;
                self.push_value(b)?;
                self.emit(le);
                self.emit(WasmIns::I32Eqz);
            }
            FloatCC::UnorderedOrGreaterThanOrEqual => {
                self.push_value(a)?;
                self.push_value(b)?;
                self.emit(lt);
                self.emit(WasmIns::I32Eqz);
            }
            FloatCC::Ordered | FloatCC::Unordered => {
                let wty = if is_f64 { ValType::F64 } else { ValType::F32 };
                let sa = self.alloc.scratch(wty, 0);
                let sb = self.alloc.scratch(wty, 1);
                self.push_value(a)?;
                self.emit(WasmIns::LocalTee(sa));
                self.emit(WasmIns::LocalGet(sa));
                self.emit(if cond == FloatCC::Ordered {
                    eq.clone()
                } else {
                    ne.clone()
                });
                self.push_value(b)?;
                self.emit(WasmIns::LocalTee(sb));
                self.emit(WasmIns::LocalGet(sb));
                self.emit(if cond == FloatCC::Ordered { eq } else { ne });
                self.emit(if cond == FloatCC::Ordered {
                    WasmIns::I32And
                } else {
                    WasmIns::I32Or
                });
            }
            FloatCC::OrderedNotEqual | FloatCC::UnorderedOrEqual => {
                // Evaluate both operands before touching scratch locals to avoid aliasing with
                // tree-inlined sub-expressions.
                let wty = if is_f64 { ValType::F64 } else { ValType::F32 };
                let sa = self.alloc.scratch(wty, 0);
                let sb = self.alloc.scratch(wty, 1);
                self.push_value(a)?;
                self.push_value(b)?;
                self.emit(WasmIns::LocalSet(sb));
                self.emit(WasmIns::LocalTee(sa));
                self.emit(WasmIns::LocalGet(sb));
                self.emit(lt);
                self.emit(WasmIns::LocalGet(sa));
                self.emit(WasmIns::LocalGet(sb));
                self.emit(gt);
                self.emit(WasmIns::I32Or);
                if cond == FloatCC::UnorderedOrEqual {
                    self.emit(WasmIns::I32Eqz);
                }
            }
        }
        Ok(())
    }

    fn emit_single_threaded_atomic_rmw(
        &mut self,
        op: AtomicRmwOp,
        ty: Type,
        addr: Value,
        operand: Value,
    ) -> Result<()> {
        let addr_local = self.alloc.scratch(ValType::I32, 0);
        let val_wty = clif_type_to_wasm(ty);
        let old_local = self.alloc.scratch(val_wty, 1);
        let op_local = self.alloc.scratch(val_wty, 2);

        // Evaluate both operands before touching scratch locals to avoid aliasing with
        // tree-inlined sub-expressions.
        self.push_value(addr)?;
        self.push_value(operand)?;
        self.emit(WasmIns::LocalSet(op_local));
        self.emit(WasmIns::LocalSet(addr_local));

        let mem = mem_arg(0, 0);
        // old = load(addr)
        self.emit(WasmIns::LocalGet(addr_local));
        self.emit_load(Opcode::Load, ty, mem)?;
        self.emit(WasmIns::LocalSet(old_local));

        // store(addr, apply(op, old, operand))
        self.emit(WasmIns::LocalGet(addr_local));
        match op {
            AtomicRmwOp::Xchg => self.emit(WasmIns::LocalGet(op_local)),
            AtomicRmwOp::Add => {
                self.emit(WasmIns::LocalGet(old_local));
                self.emit(WasmIns::LocalGet(op_local));
                self.emit(if ty == types::I64 {
                    WasmIns::I64Add
                } else {
                    WasmIns::I32Add
                });
            }
            AtomicRmwOp::Sub => {
                self.emit(WasmIns::LocalGet(old_local));
                self.emit(WasmIns::LocalGet(op_local));
                self.emit(if ty == types::I64 {
                    WasmIns::I64Sub
                } else {
                    WasmIns::I32Sub
                });
            }
            AtomicRmwOp::And => {
                self.emit(WasmIns::LocalGet(old_local));
                self.emit(WasmIns::LocalGet(op_local));
                self.emit(if ty == types::I64 {
                    WasmIns::I64And
                } else {
                    WasmIns::I32And
                });
            }
            AtomicRmwOp::Nand => {
                self.emit(WasmIns::LocalGet(old_local));
                self.emit(WasmIns::LocalGet(op_local));
                if ty == types::I64 {
                    self.emit(WasmIns::I64And);
                    self.emit(WasmIns::I64Const(-1));
                    self.emit(WasmIns::I64Xor);
                } else {
                    self.emit(WasmIns::I32And);
                    self.emit(WasmIns::I32Const(-1));
                    self.emit(WasmIns::I32Xor);
                }
            }
            AtomicRmwOp::Or => {
                self.emit(WasmIns::LocalGet(old_local));
                self.emit(WasmIns::LocalGet(op_local));
                self.emit(if ty == types::I64 {
                    WasmIns::I64Or
                } else {
                    WasmIns::I32Or
                });
            }
            AtomicRmwOp::Xor => {
                self.emit(WasmIns::LocalGet(old_local));
                self.emit(WasmIns::LocalGet(op_local));
                self.emit(if ty == types::I64 {
                    WasmIns::I64Xor
                } else {
                    WasmIns::I32Xor
                });
            }
            AtomicRmwOp::Smin | AtomicRmwOp::Smax | AtomicRmwOp::Umin | AtomicRmwOp::Umax => {
                self.emit(WasmIns::LocalGet(old_local));
                self.emit(WasmIns::LocalGet(op_local));
                self.emit(WasmIns::LocalGet(old_local));
                if matches!(op, AtomicRmwOp::Smin | AtomicRmwOp::Smax) {
                    if ty == types::I8 {
                        self.emit(WasmIns::I32Extend8S);
                    } else if ty == types::I16 {
                        self.emit(WasmIns::I32Extend16S);
                    }
                }
                self.emit(WasmIns::LocalGet(op_local));
                if matches!(op, AtomicRmwOp::Smin | AtomicRmwOp::Smax) {
                    if ty == types::I8 {
                        self.emit(WasmIns::I32Extend8S);
                    } else if ty == types::I16 {
                        self.emit(WasmIns::I32Extend16S);
                    }
                }
                self.emit(match (ty == types::I64, op) {
                    (true, AtomicRmwOp::Smin) => WasmIns::I64LtS,
                    (true, AtomicRmwOp::Smax) => WasmIns::I64GtS,
                    (true, AtomicRmwOp::Umin) => WasmIns::I64LtU,
                    (true, AtomicRmwOp::Umax) => WasmIns::I64GtU,
                    (false, AtomicRmwOp::Smin) => WasmIns::I32LtS,
                    (false, AtomicRmwOp::Smax) => WasmIns::I32GtS,
                    (false, AtomicRmwOp::Umin) => WasmIns::I32LtU,
                    (false, AtomicRmwOp::Umax) => WasmIns::I32GtU,
                    (_, other) => {
                        return Err(InternalError(format!(
                            "wasm backend: unsupported atomic rmw minmax op {other:?}"
                        )));
                    }
                });
                self.emit(WasmIns::Select);
            }
        }
        self.emit_store(Opcode::Store, ty, mem)?;

        // Return `old` on stack.
        self.emit(WasmIns::LocalGet(old_local));
        Ok(())
    }

    fn emit_single_threaded_atomic_cas(
        &mut self,
        ty: Type,
        addr: Value,
        expected: Value,
        replacement: Value,
    ) -> Result<()> {
        let addr_local = self.alloc.scratch(ValType::I32, 0);
        let val_wty = clif_type_to_wasm(ty);
        let actual_local = self.alloc.scratch(val_wty, 1);
        let exp_local = self.alloc.scratch(val_wty, 2);
        let rep_local = self.alloc.scratch(val_wty, 3);

        // Evaluate all operands before touching scratch locals to avoid aliasing with
        // tree-inlined sub-expressions.
        self.push_value(addr)?;
        self.push_value(expected)?;
        self.push_value(replacement)?;
        self.emit(WasmIns::LocalSet(rep_local));
        self.emit(WasmIns::LocalSet(exp_local));
        self.emit(WasmIns::LocalSet(addr_local));

        let mem = mem_arg(0, 0);
        self.emit(WasmIns::LocalGet(addr_local));
        self.emit_load(Opcode::Load, ty, mem)?;
        self.emit(WasmIns::LocalTee(actual_local));
        self.emit(WasmIns::LocalGet(exp_local));
        self.emit(if ty == types::I64 {
            WasmIns::I64Eq
        } else {
            WasmIns::I32Eq
        });
        self.emit(WasmIns::If(BlockType::Empty));
        self.emit(WasmIns::LocalGet(addr_local));
        self.emit(WasmIns::LocalGet(rep_local));
        self.emit_store(Opcode::Store, ty, mem)?;
        self.emit(WasmIns::End);
        self.emit(WasmIns::LocalGet(actual_local));
        Ok(())
    }

    fn emit_vec_unary(&mut self, opcode: Opcode, ty: Type) -> Result<()> {
        let ins = match (opcode, ty) {
            (Opcode::Ineg, types::I8X16) => WasmIns::I8x16Neg,
            (Opcode::Ineg, types::I16X8) => WasmIns::I16x8Neg,
            (Opcode::Ineg, types::I32X4) => WasmIns::I32x4Neg,
            (Opcode::Ineg, types::I64X2) => WasmIns::I64x2Neg,
            (Opcode::Iabs, types::I8X16) => WasmIns::I8x16Abs,
            (Opcode::Iabs, types::I16X8) => WasmIns::I16x8Abs,
            (Opcode::Iabs, types::I32X4) => WasmIns::I32x4Abs,
            (Opcode::Iabs, types::I64X2) => WasmIns::I64x2Abs,
            (Opcode::Fneg, types::F32X4) => WasmIns::F32x4Neg,
            (Opcode::Fneg, types::F64X2) => WasmIns::F64x2Neg,
            (Opcode::Fabs, types::F32X4) => WasmIns::F32x4Abs,
            (Opcode::Fabs, types::F64X2) => WasmIns::F64x2Abs,
            (Opcode::Sqrt, types::F32X4) => WasmIns::F32x4Sqrt,
            (Opcode::Sqrt, types::F64X2) => WasmIns::F64x2Sqrt,
            (Opcode::Ceil, types::F32X4) => WasmIns::F32x4Ceil,
            (Opcode::Ceil, types::F64X2) => WasmIns::F64x2Ceil,
            (Opcode::Floor, types::F32X4) => WasmIns::F32x4Floor,
            (Opcode::Floor, types::F64X2) => WasmIns::F64x2Floor,
            (Opcode::Trunc, types::F32X4) => WasmIns::F32x4Trunc,
            (Opcode::Trunc, types::F64X2) => WasmIns::F64x2Trunc,
            (Opcode::Nearest, types::F32X4) => WasmIns::F32x4Nearest,
            (Opcode::Nearest, types::F64X2) => WasmIns::F64x2Nearest,
            _ => {
                return Err(InternalError(format!(
                    "wasm backend: unsupported SIMD unary {opcode} on {ty}"
                )));
            }
        };
        self.emit(ins);
        Ok(())
    }

    fn emit_vec_binary(&mut self, opcode: Opcode, ty: Type) -> Result<()> {
        let ins = match (opcode, ty) {
            (Opcode::Iadd, types::I8X16) => WasmIns::I8x16Add,
            (Opcode::Iadd, types::I16X8) => WasmIns::I16x8Add,
            (Opcode::Iadd, types::I32X4) => WasmIns::I32x4Add,
            (Opcode::Iadd, types::I64X2) => WasmIns::I64x2Add,
            (Opcode::Isub, types::I8X16) => WasmIns::I8x16Sub,
            (Opcode::Isub, types::I16X8) => WasmIns::I16x8Sub,
            (Opcode::Isub, types::I32X4) => WasmIns::I32x4Sub,
            (Opcode::Isub, types::I64X2) => WasmIns::I64x2Sub,
            (Opcode::Imul, types::I16X8) => WasmIns::I16x8Mul,
            (Opcode::Imul, types::I32X4) => WasmIns::I32x4Mul,
            (Opcode::Imul, types::I64X2) => WasmIns::I64x2Mul,
            (Opcode::Smin, types::I8X16) => WasmIns::I8x16MinS,
            (Opcode::Smin, types::I16X8) => WasmIns::I16x8MinS,
            (Opcode::Smin, types::I32X4) => WasmIns::I32x4MinS,
            (Opcode::Smax, types::I8X16) => WasmIns::I8x16MaxS,
            (Opcode::Smax, types::I16X8) => WasmIns::I16x8MaxS,
            (Opcode::Smax, types::I32X4) => WasmIns::I32x4MaxS,
            (Opcode::Umin, types::I8X16) => WasmIns::I8x16MinU,
            (Opcode::Umin, types::I16X8) => WasmIns::I16x8MinU,
            (Opcode::Umin, types::I32X4) => WasmIns::I32x4MinU,
            (Opcode::Umax, types::I8X16) => WasmIns::I8x16MaxU,
            (Opcode::Umax, types::I16X8) => WasmIns::I16x8MaxU,
            (Opcode::Umax, types::I32X4) => WasmIns::I32x4MaxU,
            (Opcode::SaddSat, types::I8X16) => WasmIns::I8x16AddSatS,
            (Opcode::SaddSat, types::I16X8) => WasmIns::I16x8AddSatS,
            (Opcode::UaddSat, types::I8X16) => WasmIns::I8x16AddSatU,
            (Opcode::UaddSat, types::I16X8) => WasmIns::I16x8AddSatU,
            (Opcode::SsubSat, types::I8X16) => WasmIns::I8x16SubSatS,
            (Opcode::SsubSat, types::I16X8) => WasmIns::I16x8SubSatS,
            (Opcode::UsubSat, types::I8X16) => WasmIns::I8x16SubSatU,
            (Opcode::UsubSat, types::I16X8) => WasmIns::I16x8SubSatU,
            (Opcode::Ishl, types::I8X16) => WasmIns::I8x16Shl,
            (Opcode::Ishl, types::I16X8) => WasmIns::I16x8Shl,
            (Opcode::Ishl, types::I32X4) => WasmIns::I32x4Shl,
            (Opcode::Ishl, types::I64X2) => WasmIns::I64x2Shl,
            (Opcode::Sshr, types::I8X16) => WasmIns::I8x16ShrS,
            (Opcode::Sshr, types::I16X8) => WasmIns::I16x8ShrS,
            (Opcode::Sshr, types::I32X4) => WasmIns::I32x4ShrS,
            (Opcode::Sshr, types::I64X2) => WasmIns::I64x2ShrS,
            (Opcode::Ushr, types::I8X16) => WasmIns::I8x16ShrU,
            (Opcode::Ushr, types::I16X8) => WasmIns::I16x8ShrU,
            (Opcode::Ushr, types::I32X4) => WasmIns::I32x4ShrU,
            (Opcode::Ushr, types::I64X2) => WasmIns::I64x2ShrU,
            (Opcode::Fadd, types::F32X4) => WasmIns::F32x4Add,
            (Opcode::Fadd, types::F64X2) => WasmIns::F64x2Add,
            (Opcode::Fsub, types::F32X4) => WasmIns::F32x4Sub,
            (Opcode::Fsub, types::F64X2) => WasmIns::F64x2Sub,
            (Opcode::Fmul, types::F32X4) => WasmIns::F32x4Mul,
            (Opcode::Fmul, types::F64X2) => WasmIns::F64x2Mul,
            (Opcode::Fdiv, types::F32X4) => WasmIns::F32x4Div,
            (Opcode::Fdiv, types::F64X2) => WasmIns::F64x2Div,
            (Opcode::Fmin, types::F32X4) => WasmIns::F32x4Min,
            (Opcode::Fmin, types::F64X2) => WasmIns::F64x2Min,
            (Opcode::Fmax, types::F32X4) => WasmIns::F32x4Max,
            (Opcode::Fmax, types::F64X2) => WasmIns::F64x2Max,
            _ => {
                return Err(InternalError(format!(
                    "wasm backend: unsupported SIMD binary {opcode} on {ty}"
                )));
            }
        };
        self.emit(ins);
        Ok(())
    }

    fn emit_vec_icmp(&mut self, cond: IntCC, ty: Type) -> Result<()> {
        let ins = match (ty, cond) {
            (types::I8X16, IntCC::Equal) => WasmIns::I8x16Eq,
            (types::I8X16, IntCC::NotEqual) => WasmIns::I8x16Ne,
            (types::I8X16, IntCC::SignedLessThan) => WasmIns::I8x16LtS,
            (types::I8X16, IntCC::UnsignedLessThan) => WasmIns::I8x16LtU,
            (types::I8X16, IntCC::SignedGreaterThan) => WasmIns::I8x16GtS,
            (types::I8X16, IntCC::UnsignedGreaterThan) => WasmIns::I8x16GtU,
            (types::I8X16, IntCC::SignedLessThanOrEqual) => WasmIns::I8x16LeS,
            (types::I8X16, IntCC::UnsignedLessThanOrEqual) => WasmIns::I8x16LeU,
            (types::I8X16, IntCC::SignedGreaterThanOrEqual) => WasmIns::I8x16GeS,
            (types::I8X16, IntCC::UnsignedGreaterThanOrEqual) => WasmIns::I8x16GeU,
            (types::I16X8, IntCC::Equal) => WasmIns::I16x8Eq,
            (types::I16X8, IntCC::NotEqual) => WasmIns::I16x8Ne,
            (types::I16X8, IntCC::SignedLessThan) => WasmIns::I16x8LtS,
            (types::I16X8, IntCC::UnsignedLessThan) => WasmIns::I16x8LtU,
            (types::I16X8, IntCC::SignedGreaterThan) => WasmIns::I16x8GtS,
            (types::I16X8, IntCC::UnsignedGreaterThan) => WasmIns::I16x8GtU,
            (types::I16X8, IntCC::SignedLessThanOrEqual) => WasmIns::I16x8LeS,
            (types::I16X8, IntCC::UnsignedLessThanOrEqual) => WasmIns::I16x8LeU,
            (types::I16X8, IntCC::SignedGreaterThanOrEqual) => WasmIns::I16x8GeS,
            (types::I16X8, IntCC::UnsignedGreaterThanOrEqual) => WasmIns::I16x8GeU,
            (types::I32X4, IntCC::Equal) => WasmIns::I32x4Eq,
            (types::I32X4, IntCC::NotEqual) => WasmIns::I32x4Ne,
            (types::I32X4, IntCC::SignedLessThan) => WasmIns::I32x4LtS,
            (types::I32X4, IntCC::UnsignedLessThan) => WasmIns::I32x4LtU,
            (types::I32X4, IntCC::SignedGreaterThan) => WasmIns::I32x4GtS,
            (types::I32X4, IntCC::UnsignedGreaterThan) => WasmIns::I32x4GtU,
            (types::I32X4, IntCC::SignedLessThanOrEqual) => WasmIns::I32x4LeS,
            (types::I32X4, IntCC::UnsignedLessThanOrEqual) => WasmIns::I32x4LeU,
            (types::I32X4, IntCC::SignedGreaterThanOrEqual) => WasmIns::I32x4GeS,
            (types::I32X4, IntCC::UnsignedGreaterThanOrEqual) => WasmIns::I32x4GeU,
            (types::I64X2, IntCC::Equal) => WasmIns::I64x2Eq,
            (types::I64X2, IntCC::NotEqual) => WasmIns::I64x2Ne,
            (types::I64X2, IntCC::SignedLessThan) => WasmIns::I64x2LtS,
            (types::I64X2, IntCC::SignedGreaterThan) => WasmIns::I64x2GtS,
            (types::I64X2, IntCC::SignedLessThanOrEqual) => WasmIns::I64x2LeS,
            (types::I64X2, IntCC::SignedGreaterThanOrEqual) => WasmIns::I64x2GeS,
            _ => {
                return Err(InternalError(format!(
                    "wasm backend: unsupported SIMD icmp {cond:?} on {ty}"
                )));
            }
        };
        self.emit(ins);
        Ok(())
    }

    fn emit_vec_fcmp(&mut self, cond: FloatCC, ty: Type) -> Result<()> {
        let ins = match (ty, cond) {
            (types::F32X4, FloatCC::Equal) => WasmIns::F32x4Eq,
            (types::F32X4, FloatCC::NotEqual) => WasmIns::F32x4Ne,
            (types::F32X4, FloatCC::LessThan) => WasmIns::F32x4Lt,
            (types::F32X4, FloatCC::GreaterThan) => WasmIns::F32x4Gt,
            (types::F32X4, FloatCC::LessThanOrEqual) => WasmIns::F32x4Le,
            (types::F32X4, FloatCC::GreaterThanOrEqual) => WasmIns::F32x4Ge,
            (types::F64X2, FloatCC::Equal) => WasmIns::F64x2Eq,
            (types::F64X2, FloatCC::NotEqual) => WasmIns::F64x2Ne,
            (types::F64X2, FloatCC::LessThan) => WasmIns::F64x2Lt,
            (types::F64X2, FloatCC::GreaterThan) => WasmIns::F64x2Gt,
            (types::F64X2, FloatCC::LessThanOrEqual) => WasmIns::F64x2Le,
            (types::F64X2, FloatCC::GreaterThanOrEqual) => WasmIns::F64x2Ge,
            _ => {
                return Err(InternalError(format!(
                    "wasm backend: unsupported SIMD fcmp {cond:?} on {ty}"
                )));
            }
        };
        self.emit(ins);
        Ok(())
    }
}
