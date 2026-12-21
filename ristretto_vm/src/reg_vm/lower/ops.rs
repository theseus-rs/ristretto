//! Data-operation bytecode lowering helpers (constants, stack ops, ALU, arrays, fields,
//! allocations, and type checks) for [`super::Lowerer`].

use super::super::ir::RegOp;
use super::cfg::{SlotCat, VReg, VSlot, array_type_code, lookup_field_cat};
use super::{Lowerer, StepOutcome};
use ristretto_classfile::Constant;
use ristretto_classfile::attributes::Instruction;

impl Lowerer<'_> {
    #[expect(
        clippy::too_many_lines,
        reason = "Constant and LDC lowering handles all literal and constant-pool forms together"
    )]
    pub(super) fn lower_const_or_ldc(
        &mut self,
        ins: &Instruction,
        idx: usize,
        is_leader: &[bool],
    ) -> Option<StepOutcome> {
        match ins {
            Instruction::Iconst_m1 => {
                self.vstack.push(VSlot {
                    vreg: VReg::ConstI32(-1),
                    cat: SlotCat::Cat1,
                });
                Some(StepOutcome::advance(idx + 1))
            }
            Instruction::Iconst_0 => {
                self.vstack.push(VSlot {
                    vreg: VReg::ConstI32(0),
                    cat: SlotCat::Cat1,
                });
                Some(StepOutcome::advance(idx + 1))
            }
            Instruction::Iconst_1 => {
                self.vstack.push(VSlot {
                    vreg: VReg::ConstI32(1),
                    cat: SlotCat::Cat1,
                });
                Some(StepOutcome::advance(idx + 1))
            }
            Instruction::Iconst_2 => {
                self.vstack.push(VSlot {
                    vreg: VReg::ConstI32(2),
                    cat: SlotCat::Cat1,
                });
                Some(StepOutcome::advance(idx + 1))
            }
            Instruction::Iconst_3 => {
                self.vstack.push(VSlot {
                    vreg: VReg::ConstI32(3),
                    cat: SlotCat::Cat1,
                });
                Some(StepOutcome::advance(idx + 1))
            }
            Instruction::Iconst_4 => {
                self.vstack.push(VSlot {
                    vreg: VReg::ConstI32(4),
                    cat: SlotCat::Cat1,
                });
                Some(StepOutcome::advance(idx + 1))
            }
            Instruction::Iconst_5 => {
                self.vstack.push(VSlot {
                    vreg: VReg::ConstI32(5),
                    cat: SlotCat::Cat1,
                });
                Some(StepOutcome::advance(idx + 1))
            }
            Instruction::Bipush(v) => {
                self.vstack.push(VSlot {
                    vreg: VReg::ConstI32(i32::from(*v)),
                    cat: SlotCat::Cat1,
                });
                Some(StepOutcome::advance(idx + 1))
            }
            Instruction::Sipush(v) => {
                self.vstack.push(VSlot {
                    vreg: VReg::ConstI32(i32::from(*v)),
                    cat: SlotCat::Cat1,
                });
                Some(StepOutcome::advance(idx + 1))
            }
            Instruction::Aconst_null => {
                let sync = self.push_sync(idx);
                let dst = self.peek_forward_store(idx, is_leader);
                if let Some(d) = dst {
                    self.flush_local_aliases(d, sync)?;
                    self.emit_with_sync(RegOp::LoadNull { dst: d }, sync);
                    Some(StepOutcome::advance(idx + 2))
                } else {
                    let d = self.stack_reg(self.vstack.len())?;
                    self.emit_with_sync(RegOp::LoadNull { dst: d }, sync);
                    self.vstack.push(VSlot {
                        vreg: VReg::Reg(d),
                        cat: SlotCat::Cat1,
                    });
                    Some(StepOutcome::advance(idx + 1))
                }
            }
            Instruction::Lconst_0 | Instruction::Lconst_1 => {
                let sync = self.push_sync(idx);
                let val = i64::from(matches!(ins, Instruction::Lconst_1));
                let cidx = self.intern_i64(val)?;
                if let Some(d) = self.peek_forward_store(idx, is_leader) {
                    self.flush_local_aliases(d, sync)?;
                    self.emit_with_sync(RegOp::LoadI64 { dst: d, idx: cidx }, sync);
                    Some(StepOutcome::advance(idx + 2))
                } else {
                    let d = self.stack_reg(self.vstack.len())?;
                    self.emit_with_sync(RegOp::LoadI64 { dst: d, idx: cidx }, sync);
                    self.vstack.push(VSlot {
                        vreg: VReg::Reg(d),
                        cat: SlotCat::Cat2,
                    });
                    Some(StepOutcome::advance(idx + 1))
                }
            }
            Instruction::Fconst_0 | Instruction::Fconst_1 | Instruction::Fconst_2 => {
                let sync = self.push_sync(idx);
                let val: f32 = match ins {
                    Instruction::Fconst_0 => 0.0,
                    Instruction::Fconst_1 => 1.0,
                    _ => 2.0,
                };
                if let Some(d) = self.peek_forward_store(idx, is_leader) {
                    self.flush_local_aliases(d, sync)?;
                    self.emit_with_sync(
                        RegOp::LoadF32 {
                            dst: d,
                            bits: val.to_bits(),
                        },
                        sync,
                    );
                    Some(StepOutcome::advance(idx + 2))
                } else {
                    let d = self.stack_reg(self.vstack.len())?;
                    self.emit_with_sync(
                        RegOp::LoadF32 {
                            dst: d,
                            bits: val.to_bits(),
                        },
                        sync,
                    );
                    self.vstack.push(VSlot {
                        vreg: VReg::Reg(d),
                        cat: SlotCat::Cat1,
                    });
                    Some(StepOutcome::advance(idx + 1))
                }
            }
            Instruction::Dconst_0 | Instruction::Dconst_1 => {
                let sync = self.push_sync(idx);
                let val = if matches!(ins, Instruction::Dconst_1) {
                    1.0
                } else {
                    0.0
                };
                let cidx = self.intern_f64(val)?;
                if let Some(d) = self.peek_forward_store(idx, is_leader) {
                    self.flush_local_aliases(d, sync)?;
                    self.emit_with_sync(RegOp::LoadF64 { dst: d, idx: cidx }, sync);
                    Some(StepOutcome::advance(idx + 2))
                } else {
                    let d = self.stack_reg(self.vstack.len())?;
                    self.emit_with_sync(RegOp::LoadF64 { dst: d, idx: cidx }, sync);
                    self.vstack.push(VSlot {
                        vreg: VReg::Reg(d),
                        cat: SlotCat::Cat2,
                    });
                    Some(StepOutcome::advance(idx + 1))
                }
            }
            Instruction::Ldc(cp) => {
                let cp_u16 = u16::from(*cp);
                match self.class_file.constant_pool.get(cp_u16) {
                    Some(Constant::Integer(v)) => {
                        self.vstack.push(VSlot {
                            vreg: VReg::ConstI32(*v),
                            cat: SlotCat::Cat1,
                        });
                    }
                    Some(Constant::Float(v)) => {
                        let d = self.stack_reg(self.vstack.len())?;
                        self.emit(
                            RegOp::LoadF32 {
                                dst: d,
                                bits: v.to_bits(),
                            },
                            idx,
                        );
                        self.vstack.push(VSlot {
                            vreg: VReg::Reg(d),
                            cat: SlotCat::Cat1,
                        });
                    }
                    _ => {
                        self.materialize_all(idx)?;
                        let d = self.stack_reg(self.vstack.len())?;
                        self.emit(
                            RegOp::Ldc {
                                dst: d,
                                cp: cp_u16,
                                wide: false,
                            },
                            idx,
                        );
                        self.vstack.push(VSlot {
                            vreg: VReg::Reg(d),
                            cat: SlotCat::Cat1,
                        });
                    }
                }
                Some(StepOutcome::advance(idx + 1))
            }
            Instruction::Ldc_w(cp) => match self.class_file.constant_pool.get(*cp) {
                Some(Constant::Integer(v)) => {
                    self.vstack.push(VSlot {
                        vreg: VReg::ConstI32(*v),
                        cat: SlotCat::Cat1,
                    });
                    Some(StepOutcome::advance(idx + 1))
                }
                Some(Constant::Float(v)) => {
                    let d = self.stack_reg(self.vstack.len())?;
                    self.emit(
                        RegOp::LoadF32 {
                            dst: d,
                            bits: v.to_bits(),
                        },
                        idx,
                    );
                    self.vstack.push(VSlot {
                        vreg: VReg::Reg(d),
                        cat: SlotCat::Cat1,
                    });
                    Some(StepOutcome::advance(idx + 1))
                }
                _ => {
                    self.materialize_all(idx)?;
                    let d = self.stack_reg(self.vstack.len())?;
                    self.emit(
                        RegOp::Ldc {
                            dst: d,
                            cp: *cp,
                            wide: false,
                        },
                        idx,
                    );
                    self.vstack.push(VSlot {
                        vreg: VReg::Reg(d),
                        cat: SlotCat::Cat1,
                    });
                    Some(StepOutcome::advance(idx + 1))
                }
            },
            Instruction::Ldc2_w(cp) => match self.class_file.constant_pool.get(*cp) {
                Some(Constant::Long(v)) => {
                    let cidx = self.intern_i64(*v)?;
                    let d = self.stack_reg(self.vstack.len())?;
                    self.emit(RegOp::LoadI64 { dst: d, idx: cidx }, idx);
                    self.vstack.push(VSlot {
                        vreg: VReg::Reg(d),
                        cat: SlotCat::Cat2,
                    });
                    Some(StepOutcome::advance(idx + 1))
                }
                Some(Constant::Double(v)) => {
                    let cidx = self.intern_f64(*v)?;
                    let d = self.stack_reg(self.vstack.len())?;
                    self.emit(RegOp::LoadF64 { dst: d, idx: cidx }, idx);
                    self.vstack.push(VSlot {
                        vreg: VReg::Reg(d),
                        cat: SlotCat::Cat2,
                    });
                    Some(StepOutcome::advance(idx + 1))
                }
                _ => {
                    self.materialize_all(idx)?;
                    let d = self.stack_reg(self.vstack.len())?;
                    self.emit(
                        RegOp::Ldc {
                            dst: d,
                            cp: *cp,
                            wide: true,
                        },
                        idx,
                    );
                    self.vstack.push(VSlot {
                        vreg: VReg::Reg(d),
                        cat: SlotCat::Cat2,
                    });
                    Some(StepOutcome::advance(idx + 1))
                }
            },
            _ => None,
        }
    }

    fn lower_dup2_x2(&mut self, idx: usize) -> Option<StepOutcome> {
        let sync = self.push_sync(idx);
        let v1 = self.vstack.pop()?;
        let v2 = self.vstack.pop()?;
        if v1.cat == SlotCat::Cat1 {
            let v3 = self.vstack.pop()?;
            if v3.cat == SlotCat::Cat1 {
                let v4 = self.vstack.pop()?;
                self.vstack.push(v2);
                self.vstack.push(v1);
                self.vstack.push(v4);
            } else {
                self.vstack.push(v2);
                self.vstack.push(v1);
            }
            self.vstack.push(v3);
        } else if v2.cat == SlotCat::Cat1 {
            let v3 = self.vstack.pop()?;
            self.vstack.push(v1);
            self.vstack.push(v3);
        } else {
            self.vstack.push(v1);
        }
        self.vstack.push(v2);
        self.vstack.push(v1);
        self.materialize_all_with_sync(sync)?;
        Some(StepOutcome::advance(idx + 1))
    }

    pub(super) fn lower_stack_op(&mut self, ins: &Instruction, idx: usize) -> Option<StepOutcome> {
        // --- Stack manipulation (pure compile-time virtual stack rewrites!) ---
        match ins {
            Instruction::Pop => {
                let _ = self.vstack.pop()?;
            }
            Instruction::Pop2 => {
                let top = self.vstack.pop()?;
                if top.cat == SlotCat::Cat1 {
                    let _ = self.vstack.pop()?;
                }
            }
            Instruction::Dup => {
                let top = *self.vstack.last()?;
                self.vstack.push(top);
            }
            Instruction::Dup_x1 => {
                let sync = self.push_sync(idx);
                let v1 = self.vstack.pop()?;
                let v2 = self.vstack.pop()?;
                self.vstack.push(v1);
                self.vstack.push(v2);
                self.vstack.push(v1);
                self.materialize_all_with_sync(sync)?;
            }
            Instruction::Dup_x2 => {
                let sync = self.push_sync(idx);
                let v1 = self.vstack.pop()?;
                let v2 = self.vstack.pop()?;
                if v2.cat == SlotCat::Cat1 {
                    let v3 = self.vstack.pop()?;
                    self.vstack.push(v1);
                    self.vstack.push(v3);
                } else {
                    self.vstack.push(v1);
                }
                self.vstack.push(v2);
                self.vstack.push(v1);
                self.materialize_all_with_sync(sync)?;
            }
            Instruction::Dup2 => {
                let v1 = self.vstack.pop()?;
                if v1.cat == SlotCat::Cat1 {
                    let v2 = self.vstack.pop()?;
                    self.vstack.push(v2);
                    self.vstack.push(v1);
                    self.vstack.push(v2);
                } else {
                    self.vstack.push(v1);
                }
                self.vstack.push(v1);
            }
            Instruction::Dup2_x1 => {
                let sync = self.push_sync(idx);
                let v1 = self.vstack.pop()?;
                let v2 = self.vstack.pop()?;
                if v1.cat == SlotCat::Cat1 {
                    let v3 = self.vstack.pop()?;
                    self.vstack.push(v2);
                    self.vstack.push(v1);
                    self.vstack.push(v3);
                } else {
                    self.vstack.push(v1);
                }
                self.vstack.push(v2);
                self.vstack.push(v1);
                self.materialize_all_with_sync(sync)?;
            }
            Instruction::Dup2_x2 => return self.lower_dup2_x2(idx),
            Instruction::Swap => {
                let sync = self.push_sync(idx);
                let len = self.vstack.len();
                if len < 2 {
                    return None;
                }
                self.vstack.swap(len - 1, len - 2);
                self.materialize_all_with_sync(sync)?;
            }
            _ => return None,
        }
        Some(StepOutcome::advance(idx + 1))
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Binary ALU lowering covers all int, long, float, and double operators"
    )]
    pub(super) fn lower_binary_alu(
        &mut self,
        ins: &Instruction,
        idx: usize,
        is_leader: &[bool],
    ) -> Option<StepOutcome> {
        // --- Integer add/sub with constant folding + destination forwarding ---
        if matches!(ins, Instruction::Iadd | Instruction::Isub) {
            let sync = self.push_sync(idx);
            let is_add = matches!(ins, Instruction::Iadd);
            let rhs = self.vstack.pop()?;
            let lhs = self.vstack.pop()?;
            let out_depth = self.vstack.len();
            let fwd = self.peek_forward_store(idx, is_leader);
            let dst = if let Some(d) = fwd {
                self.flush_local_aliases(d, sync)?;
                d
            } else {
                self.stack_reg(out_depth)?
            };
            return match (lhs.vreg, rhs.vreg) {
                (VReg::ConstI32(a), VReg::ConstI32(b)) => {
                    let val = if is_add {
                        a.wrapping_add(b)
                    } else {
                        a.wrapping_sub(b)
                    };
                    if fwd.is_some() {
                        self.emit_with_sync(RegOp::LoadI32 { dst, val }, sync);
                        Some(StepOutcome::advance(idx + 2))
                    } else {
                        self.vstack.push(VSlot {
                            vreg: VReg::ConstI32(val),
                            cat: SlotCat::Cat1,
                        });
                        Some(StepOutcome::advance(idx + 1))
                    }
                }
                (VReg::Reg(src), VReg::ConstI32(imm)) => {
                    let op = if is_add {
                        RegOp::IaddConst { dst, src, imm }
                    } else {
                        RegOp::IsubConst { dst, src, imm }
                    };
                    self.emit_with_sync(op, sync);
                    if fwd.is_some() {
                        Some(StepOutcome::advance(idx + 2))
                    } else {
                        self.vstack.push(VSlot {
                            vreg: VReg::Reg(dst),
                            cat: SlotCat::Cat1,
                        });
                        Some(StepOutcome::advance(idx + 1))
                    }
                }
                (VReg::ConstI32(imm), VReg::Reg(src)) if is_add => {
                    self.emit_with_sync(RegOp::IaddConst { dst, src, imm }, sync);
                    if fwd.is_some() {
                        Some(StepOutcome::advance(idx + 2))
                    } else {
                        self.vstack.push(VSlot {
                            vreg: VReg::Reg(dst),
                            cat: SlotCat::Cat1,
                        });
                        Some(StepOutcome::advance(idx + 1))
                    }
                }
                _ => {
                    let lr = self.ensure_reg(lhs.vreg, out_depth, sync)?;
                    let rr = self.ensure_reg(rhs.vreg, out_depth + 1, sync)?;
                    let op = if is_add {
                        RegOp::Iadd {
                            dst,
                            lhs: lr,
                            rhs: rr,
                        }
                    } else {
                        RegOp::Isub {
                            dst,
                            lhs: lr,
                            rhs: rr,
                        }
                    };
                    self.emit_with_sync(op, sync);
                    if fwd.is_some() {
                        Some(StepOutcome::advance(idx + 2))
                    } else {
                        self.vstack.push(VSlot {
                            vreg: VReg::Reg(dst),
                            cat: SlotCat::Cat1,
                        });
                        Some(StepOutcome::advance(idx + 1))
                    }
                }
            };
        }

        // --- General binary ALU ---
        let sync = self.push_sync(idx);
        let rhs = self.vstack.pop()?;
        let lhs = self.vstack.pop()?;
        let out_depth = self.vstack.len();
        let lr = self.ensure_reg(lhs.vreg, out_depth, sync)?;
        let rr = self.ensure_reg(rhs.vreg, out_depth + 1, sync)?;
        let fwd = self.peek_forward_store(idx, is_leader);
        let dst = if let Some(d) = fwd {
            self.flush_local_aliases(d, sync)?;
            d
        } else {
            self.stack_reg(out_depth)?
        };
        let (op, cat) = match ins {
            Instruction::Imul => (
                RegOp::Imul {
                    dst,
                    lhs: lr,
                    rhs: rr,
                },
                SlotCat::Cat1,
            ),
            Instruction::Idiv => (
                RegOp::Idiv {
                    dst,
                    lhs: lr,
                    rhs: rr,
                },
                SlotCat::Cat1,
            ),
            Instruction::Irem => (
                RegOp::Irem {
                    dst,
                    lhs: lr,
                    rhs: rr,
                },
                SlotCat::Cat1,
            ),
            Instruction::Iand => (
                RegOp::Iand {
                    dst,
                    lhs: lr,
                    rhs: rr,
                },
                SlotCat::Cat1,
            ),
            Instruction::Ior => (
                RegOp::Ior {
                    dst,
                    lhs: lr,
                    rhs: rr,
                },
                SlotCat::Cat1,
            ),
            Instruction::Ixor => (
                RegOp::Ixor {
                    dst,
                    lhs: lr,
                    rhs: rr,
                },
                SlotCat::Cat1,
            ),
            Instruction::Ishl => (
                RegOp::Ishl {
                    dst,
                    lhs: lr,
                    rhs: rr,
                },
                SlotCat::Cat1,
            ),
            Instruction::Ishr => (
                RegOp::Ishr {
                    dst,
                    lhs: lr,
                    rhs: rr,
                },
                SlotCat::Cat1,
            ),
            Instruction::Iushr => (
                RegOp::Iushr {
                    dst,
                    lhs: lr,
                    rhs: rr,
                },
                SlotCat::Cat1,
            ),
            Instruction::Ladd => (
                RegOp::Ladd {
                    dst,
                    lhs: lr,
                    rhs: rr,
                },
                SlotCat::Cat2,
            ),
            Instruction::Lsub => (
                RegOp::Lsub {
                    dst,
                    lhs: lr,
                    rhs: rr,
                },
                SlotCat::Cat2,
            ),
            Instruction::Lmul => (
                RegOp::Lmul {
                    dst,
                    lhs: lr,
                    rhs: rr,
                },
                SlotCat::Cat2,
            ),
            Instruction::Ldiv => (
                RegOp::Ldiv {
                    dst,
                    lhs: lr,
                    rhs: rr,
                },
                SlotCat::Cat2,
            ),
            Instruction::Lrem => (
                RegOp::Lrem {
                    dst,
                    lhs: lr,
                    rhs: rr,
                },
                SlotCat::Cat2,
            ),
            Instruction::Land => (
                RegOp::Land {
                    dst,
                    lhs: lr,
                    rhs: rr,
                },
                SlotCat::Cat2,
            ),
            Instruction::Lor => (
                RegOp::Lor {
                    dst,
                    lhs: lr,
                    rhs: rr,
                },
                SlotCat::Cat2,
            ),
            Instruction::Lxor => (
                RegOp::Lxor {
                    dst,
                    lhs: lr,
                    rhs: rr,
                },
                SlotCat::Cat2,
            ),
            Instruction::Lshl => (
                RegOp::Lshl {
                    dst,
                    lhs: lr,
                    rhs: rr,
                },
                SlotCat::Cat2,
            ),
            Instruction::Lshr => (
                RegOp::Lshr {
                    dst,
                    lhs: lr,
                    rhs: rr,
                },
                SlotCat::Cat2,
            ),
            Instruction::Lushr => (
                RegOp::Lushr {
                    dst,
                    lhs: lr,
                    rhs: rr,
                },
                SlotCat::Cat2,
            ),
            Instruction::Lcmp => (
                RegOp::Lcmp {
                    dst,
                    lhs: lr,
                    rhs: rr,
                },
                SlotCat::Cat1,
            ),
            Instruction::Fadd => (
                RegOp::Fadd {
                    dst,
                    lhs: lr,
                    rhs: rr,
                },
                SlotCat::Cat1,
            ),
            Instruction::Fsub => (
                RegOp::Fsub {
                    dst,
                    lhs: lr,
                    rhs: rr,
                },
                SlotCat::Cat1,
            ),
            Instruction::Fmul => (
                RegOp::Fmul {
                    dst,
                    lhs: lr,
                    rhs: rr,
                },
                SlotCat::Cat1,
            ),
            Instruction::Fdiv => (
                RegOp::Fdiv {
                    dst,
                    lhs: lr,
                    rhs: rr,
                },
                SlotCat::Cat1,
            ),
            Instruction::Frem => (
                RegOp::Frem {
                    dst,
                    lhs: lr,
                    rhs: rr,
                },
                SlotCat::Cat1,
            ),
            Instruction::Fcmpl => (
                RegOp::Fcmpl {
                    dst,
                    lhs: lr,
                    rhs: rr,
                },
                SlotCat::Cat1,
            ),
            Instruction::Fcmpg => (
                RegOp::Fcmpg {
                    dst,
                    lhs: lr,
                    rhs: rr,
                },
                SlotCat::Cat1,
            ),
            Instruction::Dadd => (
                RegOp::Dadd {
                    dst,
                    lhs: lr,
                    rhs: rr,
                },
                SlotCat::Cat2,
            ),
            Instruction::Dsub => (
                RegOp::Dsub {
                    dst,
                    lhs: lr,
                    rhs: rr,
                },
                SlotCat::Cat2,
            ),
            Instruction::Dmul => (
                RegOp::Dmul {
                    dst,
                    lhs: lr,
                    rhs: rr,
                },
                SlotCat::Cat2,
            ),
            Instruction::Ddiv => (
                RegOp::Ddiv {
                    dst,
                    lhs: lr,
                    rhs: rr,
                },
                SlotCat::Cat2,
            ),
            Instruction::Drem => (
                RegOp::Drem {
                    dst,
                    lhs: lr,
                    rhs: rr,
                },
                SlotCat::Cat2,
            ),
            Instruction::Dcmpl => (
                RegOp::Dcmpl {
                    dst,
                    lhs: lr,
                    rhs: rr,
                },
                SlotCat::Cat1,
            ),
            _ => (
                RegOp::Dcmpg {
                    dst,
                    lhs: lr,
                    rhs: rr,
                },
                SlotCat::Cat1,
            ),
        };
        self.emit_with_sync(op, sync);
        if fwd.is_some() {
            Some(StepOutcome::advance(idx + 2))
        } else {
            self.vstack.push(VSlot {
                vreg: VReg::Reg(dst),
                cat,
            });
            Some(StepOutcome::advance(idx + 1))
        }
    }

    pub(super) fn lower_unary_alu(
        &mut self,
        ins: &Instruction,
        idx: usize,
        is_leader: &[bool],
    ) -> Option<StepOutcome> {
        let sync = self.push_sync(idx);
        let src_slot = self.vstack.pop()?;
        let out_depth = self.vstack.len();
        let src = self.ensure_reg(src_slot.vreg, out_depth, sync)?;
        let fwd = self.peek_forward_store(idx, is_leader);
        let dst = if let Some(d) = fwd {
            self.flush_local_aliases(d, sync)?;
            d
        } else {
            self.stack_reg(out_depth)?
        };
        let (op, cat) = match ins {
            Instruction::Ineg => (RegOp::Ineg { dst, src }, SlotCat::Cat1),
            Instruction::Lneg => (RegOp::Lneg { dst, src }, SlotCat::Cat2),
            Instruction::Fneg => (RegOp::Fneg { dst, src }, SlotCat::Cat1),
            Instruction::Dneg => (RegOp::Dneg { dst, src }, SlotCat::Cat2),
            Instruction::I2l => (RegOp::I2l { dst, src }, SlotCat::Cat2),
            Instruction::I2f => (RegOp::I2f { dst, src }, SlotCat::Cat1),
            Instruction::I2d => (RegOp::I2d { dst, src }, SlotCat::Cat2),
            Instruction::L2i => (RegOp::L2i { dst, src }, SlotCat::Cat1),
            Instruction::L2f => (RegOp::L2f { dst, src }, SlotCat::Cat1),
            Instruction::L2d => (RegOp::L2d { dst, src }, SlotCat::Cat2),
            Instruction::F2i => (RegOp::F2i { dst, src }, SlotCat::Cat1),
            Instruction::F2l => (RegOp::F2l { dst, src }, SlotCat::Cat2),
            Instruction::F2d => (RegOp::F2d { dst, src }, SlotCat::Cat2),
            Instruction::D2i => (RegOp::D2i { dst, src }, SlotCat::Cat1),
            Instruction::D2l => (RegOp::D2l { dst, src }, SlotCat::Cat2),
            Instruction::D2f => (RegOp::D2f { dst, src }, SlotCat::Cat1),
            Instruction::I2b => (RegOp::I2b { dst, src }, SlotCat::Cat1),
            Instruction::I2c => (RegOp::I2c { dst, src }, SlotCat::Cat1),
            Instruction::I2s => (RegOp::I2s { dst, src }, SlotCat::Cat1),
            _ => (RegOp::ArrayLength { dst, arr: src }, SlotCat::Cat1),
        };
        self.emit_with_sync(op, sync);
        if fwd.is_some() {
            Some(StepOutcome::advance(idx + 2))
        } else {
            self.vstack.push(VSlot {
                vreg: VReg::Reg(dst),
                cat,
            });
            Some(StepOutcome::advance(idx + 1))
        }
    }

    pub(super) fn lower_iinc(&mut self, ins: &Instruction, idx: usize) -> Option<StepOutcome> {
        let (reg, delta) = match *ins {
            Instruction::Iinc(reg, delta) => (reg, i32::from(delta)),
            Instruction::Iinc_w(reg, delta) => (u8::try_from(reg).ok()?, i32::from(delta)),
            _ => return None,
        };
        if reg >= self.max_locals {
            return None;
        }
        let sync = self.push_sync(idx);
        self.flush_local_aliases(reg, sync)?;
        self.emit_with_sync(RegOp::Iinc { reg, delta }, sync);
        Some(StepOutcome::advance(idx + 1))
    }

    pub(super) fn lower_array_load(
        &mut self,
        ins: &Instruction,
        idx: usize,
        is_leader: &[bool],
    ) -> Option<StepOutcome> {
        let sync = self.push_sync(idx);
        let idx_slot = self.vstack.pop()?;
        let arr_slot = self.vstack.pop()?;
        let out_depth = self.vstack.len();
        let arr = self.ensure_reg(arr_slot.vreg, out_depth, sync)?;
        let ix = self.ensure_reg(idx_slot.vreg, out_depth + 1, sync)?;
        let fwd = self.peek_forward_store(idx, is_leader);
        let dst = if let Some(d) = fwd {
            self.flush_local_aliases(d, sync)?;
            d
        } else {
            self.stack_reg(out_depth)?
        };
        let (op, cat) = match ins {
            Instruction::Baload => (RegOp::Baload { dst, arr, idx: ix }, SlotCat::Cat1),
            Instruction::Caload => (RegOp::Caload { dst, arr, idx: ix }, SlotCat::Cat1),
            Instruction::Saload => (RegOp::Saload { dst, arr, idx: ix }, SlotCat::Cat1),
            Instruction::Iaload => (RegOp::Iaload { dst, arr, idx: ix }, SlotCat::Cat1),
            Instruction::Laload => (RegOp::Laload { dst, arr, idx: ix }, SlotCat::Cat2),
            Instruction::Faload => (RegOp::Faload { dst, arr, idx: ix }, SlotCat::Cat1),
            Instruction::Daload => (RegOp::Daload { dst, arr, idx: ix }, SlotCat::Cat2),
            _ => (RegOp::Aaload { dst, arr, idx: ix }, SlotCat::Cat1),
        };
        self.emit_with_sync(op, sync);
        if fwd.is_some() {
            Some(StepOutcome::advance(idx + 2))
        } else {
            self.vstack.push(VSlot {
                vreg: VReg::Reg(dst),
                cat,
            });
            Some(StepOutcome::advance(idx + 1))
        }
    }

    pub(super) fn lower_array_store(
        &mut self,
        ins: &Instruction,
        idx: usize,
    ) -> Option<StepOutcome> {
        if matches!(ins, Instruction::Aastore) {
            // `aastore` may exit to async on subtype store-check slow path; canonicalize stack
            // before emitting so resumption at `idx + 1` is always canonical.
            self.materialize_all(idx)?;
            let sync = self.push_sync(idx);
            let val = self.vstack.pop()?;
            let ix = self.vstack.pop()?;
            let arr = self.vstack.pop()?;
            let (VReg::Reg(arr), VReg::Reg(ix), VReg::Reg(val)) = (arr.vreg, ix.vreg, val.vreg)
            else {
                return None;
            };
            self.emit_with_sync(RegOp::Aastore { arr, idx: ix, val }, sync);
            return Some(StepOutcome::advance(idx + 1));
        }

        let sync = self.push_sync(idx);
        let val_slot = self.vstack.pop()?;
        let idx_slot = self.vstack.pop()?;
        let arr_slot = self.vstack.pop()?;
        let base = self.vstack.len();
        let arr = self.ensure_reg(arr_slot.vreg, base, sync)?;
        let ix = self.ensure_reg(idx_slot.vreg, base + 1, sync)?;
        let val = self.ensure_reg(val_slot.vreg, base + 2, sync)?;
        let op = match ins {
            Instruction::Bastore => RegOp::Bastore { arr, idx: ix, val },
            Instruction::Castore => RegOp::Castore { arr, idx: ix, val },
            Instruction::Sastore => RegOp::Sastore { arr, idx: ix, val },
            Instruction::Iastore => RegOp::Iastore { arr, idx: ix, val },
            Instruction::Lastore => RegOp::Lastore { arr, idx: ix, val },
            Instruction::Fastore => RegOp::Fastore { arr, idx: ix, val },
            _ => RegOp::Dastore { arr, idx: ix, val },
        };
        self.emit_with_sync(op, sync);
        Some(StepOutcome::advance(idx + 1))
    }

    pub(super) fn lower_field_op(&mut self, ins: &Instruction, idx: usize) -> Option<StepOutcome> {
        // Canonicalize before potential async exit.
        match ins {
            Instruction::Getfield(cp) => {
                let cat = lookup_field_cat(self.class_file, *cp)?;
                self.materialize_all(idx)?;
                let sync = self.push_sync(idx);
                let obj = self.vstack.pop()?;
                let VReg::Reg(obj) = obj.vreg else {
                    return None;
                };
                let dst = self.stack_reg(self.vstack.len())?;
                self.emit_with_sync(RegOp::GetField { dst, obj, cp: *cp }, sync);
                self.vstack.push(VSlot {
                    vreg: VReg::Reg(dst),
                    cat,
                });
            }
            Instruction::Putfield(cp) => {
                self.materialize_all(idx)?;
                let sync = self.push_sync(idx);
                let val = self.vstack.pop()?;
                let obj = self.vstack.pop()?;
                let (VReg::Reg(obj), VReg::Reg(val)) = (obj.vreg, val.vreg) else {
                    return None;
                };
                self.emit_with_sync(RegOp::PutField { obj, val, cp: *cp }, sync);
            }
            Instruction::Getstatic(cp) => {
                let cat = lookup_field_cat(self.class_file, *cp)?;
                self.materialize_all(idx)?;
                let sync = self.push_sync(idx);
                let dst = self.stack_reg(self.vstack.len())?;
                self.emit_with_sync(RegOp::GetStatic { dst, cp: *cp }, sync);
                self.vstack.push(VSlot {
                    vreg: VReg::Reg(dst),
                    cat,
                });
            }
            Instruction::Putstatic(cp) => {
                self.materialize_all(idx)?;
                let sync = self.push_sync(idx);
                let val = self.vstack.pop()?;
                let VReg::Reg(val) = val.vreg else {
                    return None;
                };
                self.emit_with_sync(RegOp::PutStatic { val, cp: *cp }, sync);
            }
            _ => return None,
        }
        Some(StepOutcome::advance(idx + 1))
    }

    pub(super) fn lower_alloc_or_typecheck(
        &mut self,
        ins: &Instruction,
        idx: usize,
    ) -> Option<StepOutcome> {
        match ins {
            Instruction::New(cp) => {
                self.materialize_all(idx)?;
                let sync = self.push_sync(idx);
                let dst = self.stack_reg(self.vstack.len())?;
                self.emit_with_sync(RegOp::New { dst, cp: *cp }, sync);
                self.vstack.push(VSlot {
                    vreg: VReg::Reg(dst),
                    cat: SlotCat::Cat1,
                });
            }
            Instruction::Newarray(array_type) => {
                self.materialize_all(idx)?;
                let sync = self.push_sync(idx);
                let count = self.vstack.pop()?;
                let VReg::Reg(count) = count.vreg else {
                    return None;
                };
                let dst = self.stack_reg(self.vstack.len())?;
                self.emit_with_sync(
                    RegOp::NewArray {
                        dst,
                        count,
                        elem: array_type_code(array_type),
                    },
                    sync,
                );
                self.vstack.push(VSlot {
                    vreg: VReg::Reg(dst),
                    cat: SlotCat::Cat1,
                });
            }
            Instruction::Anewarray(cp) => {
                self.materialize_all(idx)?;
                let sync = self.push_sync(idx);
                let count = self.vstack.pop()?;
                let VReg::Reg(count) = count.vreg else {
                    return None;
                };
                let dst = self.stack_reg(self.vstack.len())?;
                self.emit_with_sync(
                    RegOp::ANewArray {
                        dst,
                        count,
                        cp: *cp,
                    },
                    sync,
                );
                self.vstack.push(VSlot {
                    vreg: VReg::Reg(dst),
                    cat: SlotCat::Cat1,
                });
            }
            Instruction::Checkcast(cp) => {
                self.materialize_all(idx)?;
                let sync = self.push_sync(idx);
                let top = *self.vstack.last()?;
                let VReg::Reg(obj) = top.vreg else {
                    return None;
                };
                self.emit_with_sync(RegOp::CheckCast { obj, cp: *cp }, sync);
            }
            Instruction::Instanceof(cp) => {
                self.materialize_all(idx)?;
                let sync = self.push_sync(idx);
                let top = self.vstack.pop()?;
                let VReg::Reg(obj) = top.vreg else {
                    return None;
                };
                let dst = self.stack_reg(self.vstack.len())?;
                self.emit_with_sync(RegOp::InstanceOf { dst, obj, cp: *cp }, sync);
                self.vstack.push(VSlot {
                    vreg: VReg::Reg(dst),
                    cat: SlotCat::Cat1,
                });
            }
            _ => return None,
        }
        Some(StepOutcome::advance(idx + 1))
    }
}
