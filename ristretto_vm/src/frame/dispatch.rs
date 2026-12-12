use super::{BatchExit, ExecutionResult, Frame, FrameState, InstructionResult};
use crate::Error::{InternalError, InvalidProgramCounter};
use crate::flat_fast;
use crate::instruction::{
    aaload, aconst_null, aload, aload_0, aload_1, aload_2, aload_3, aload_w, areturn, arraylength,
    astore, astore_0, astore_1, astore_2, astore_3, astore_w, athrow, baload, bastore, bipush,
    breakpoint, caload, castore, d2f, d2i, d2l, dadd, daload, dastore, dcmpg, dcmpl, dconst_0,
    dconst_1, ddiv, dload, dload_0, dload_1, dload_2, dload_3, dload_w, dmul, dneg, drem, dreturn,
    dstore, dstore_0, dstore_1, dstore_2, dstore_3, dstore_w, dsub, dup, dup_x1, dup_x2, dup2,
    dup2_x1, dup2_x2, f2d, f2i, f2l, fadd, faload, fastore, fcmpg, fcmpl, fconst_0, fconst_1,
    fconst_2, fdiv, fload, fload_0, fload_1, fload_2, fload_3, fload_w, fmul, fneg, frem, freturn,
    fstore, fstore_0, fstore_1, fstore_2, fstore_3, fstore_w, fsub, goto_w, i2b, i2c, i2d, i2f,
    i2l, i2s, iadd, iaload, iand, iastore, iconst_0, iconst_1, iconst_2, iconst_3, iconst_4,
    iconst_5, iconst_m1, idiv, if_acmpeq, if_acmpne, if_icmpeq, if_icmpge, if_icmpgt, if_icmple,
    if_icmplt, if_icmpne, ifeq, ifge, ifgt, ifle, iflt, ifne, ifnonnull, ifnull, iinc, iinc_w,
    iload, iload_0, iload_1, iload_2, iload_3, iload_w, impdep1, impdep2, imul, ineg, ior, irem,
    ireturn, ishl, ishr, istore, istore_0, istore_1, istore_2, istore_3, istore_w, isub, iushr,
    ixor, jsr, jsr_w, l2d, l2f, l2i, ladd, laload, land, lastore, lcmp, lconst_0, lconst_1, ldc,
    ldc_w, ldc2_w, ldiv, lload, lload_0, lload_1, lload_2, lload_3, lload_w, lmul, lneg,
    lookupswitch, lor, lrem, lreturn, lshl, lshr, lstore, lstore_0, lstore_1, lstore_2, lstore_3,
    lstore_w, lsub, lushr, lxor, nop, pop, pop2, ret, ret_w, r#return, saload, sastore, sipush,
    swap, tableswitch, wide,
};
use crate::local_variables::FrameValue;
use crate::{OperandStack, Result};
use ristretto_classfile::BaseType;
use ristretto_classfile::attributes::{ArrayType, Instruction, LookupSwitch, TableSwitch};
use ristretto_classloader::FastRefStore;
use ristretto_classloader::gc_object::{flat_array_alloc_size, primitive_array_type_info};
use ristretto_gc::HeapRef;
use std::sync::atomic::Ordering;

impl Frame {
    /// Share dispatch with yield resumption, which executes its already-budgeted instruction.
    #[expect(
        clippy::too_many_lines,
        reason = "One exhaustive dispatch loop covers every JVM opcode"
    )]
    #[inline(never)]
    pub(super) fn execute_sync_instructions<const ACCOUNT: bool, const DEBUG: bool>(
        &self,
        budget: &mut crate::thread::InstructionBudget<'_>,
        state: &mut FrameState,
        remaining: &mut usize,
    ) -> Result<BatchExit> {
        let code = self.method.code();
        let FrameState { locals, stack } = state;
        let mut cursor = self.instruction_index.load(Ordering::Relaxed);
        // The thread owns the stack while this batch runs. Publish the exact cursor at
        // every boundary before a caller, handler, safepoint, or stack walker can observe it.
        let result = 'batch: {
            while *remaining != 0 {
                let Some(instruction) = code.get(cursor) else {
                    let pc = self
                        .method
                        .instruction_offset(cursor)
                        .unwrap_or_else(|| self.invalid_program_counter.load(Ordering::Relaxed));
                    break 'batch Err(InvalidProgramCounter(pc));
                };
                if DEBUG {
                    self.instruction_index.store(cursor, Ordering::Relaxed);
                    if let Err(error) = self.debug_execute(locals, stack, instruction) {
                        break 'batch Err(error);
                    }
                }
                *remaining -= 1;
                if ACCOUNT && budget.record() {
                    break 'batch Ok(BatchExit::Yield);
                }
                let current_index = cursor;
                let program_counter = || {
                    self.method
                        .instruction_offset(current_index)
                        .unwrap_or_else(|| self.invalid_program_counter.load(Ordering::Relaxed))
                };
                // Keep success/error handling and cursor advancement explicitly inlined in each
                // opcode arm for performance: sharing this logic after the match reduces throughput.
                // Macros are deliberately avoided so IDE "Find References" can locate handler calls.
                // On failure, retain the faulting instruction for exception handling and stack walking.
                match instruction {
                    Instruction::Nop => match nop() {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Aconst_null => match aconst_null(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Iconst_m1 => match iconst_m1(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Iconst_0 => match iconst_0(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Iconst_1 => match iconst_1(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Iconst_2 => match iconst_2(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Iconst_3 => match iconst_3(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Iconst_4 => match iconst_4(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Iconst_5 => match iconst_5(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Lconst_0 => match lconst_0(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Lconst_1 => match lconst_1(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Fconst_0 => match fconst_0(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Fconst_1 => match fconst_1(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Fconst_2 => match fconst_2(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Dconst_0 => match dconst_0(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Dconst_1 => match dconst_1(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Bipush(value) => match bipush(stack, *value) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Sipush(value) => match sipush(stack, *value) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Ldc(index) => {
                        let result = match ldc(self, stack, *index) {
                            Ok(InstructionResult::Sync(result)) => result,
                            Ok(InstructionResult::Async(instruction)) => {
                                break 'batch Ok(BatchExit::Async(instruction));
                            }
                            Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                        };
                        match result {
                            ExecutionResult::Continue => cursor += 1,
                            ExecutionResult::ContinueAtInstruction(next) => cursor = next,
                            result => break 'batch Ok(BatchExit::Complete(result)),
                        }
                    }
                    Instruction::Ldc_w(index) => {
                        let result = match ldc_w(self, stack, *index) {
                            Ok(InstructionResult::Sync(result)) => result,
                            Ok(InstructionResult::Async(instruction)) => {
                                break 'batch Ok(BatchExit::Async(instruction));
                            }
                            Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                        };
                        match result {
                            ExecutionResult::Continue => cursor += 1,
                            ExecutionResult::ContinueAtInstruction(next) => cursor = next,
                            result => break 'batch Ok(BatchExit::Complete(result)),
                        }
                    }
                    Instruction::Ldc2_w(index) => match ldc2_w(self, stack, *index) {
                        Ok(InstructionResult::Sync(_)) => cursor += 1,
                        Ok(InstructionResult::Async(instruction)) => {
                            break 'batch Ok(BatchExit::Async(instruction));
                        }
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Iload(index) => match iload(locals, stack, *index) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Lload(index) => match lload(locals, stack, *index) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Fload(index) => match fload(locals, stack, *index) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Dload(index) => match dload(locals, stack, *index) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Aload(index) => match aload(locals, stack, *index) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Iload_0 => match iload_0(locals, stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Iload_1 => match iload_1(locals, stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Iload_2 => match iload_2(locals, stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Iload_3 => match iload_3(locals, stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Lload_0 => match lload_0(locals, stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Lload_1 => match lload_1(locals, stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Lload_2 => match lload_2(locals, stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Lload_3 => match lload_3(locals, stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Fload_0 => match fload_0(locals, stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Fload_1 => match fload_1(locals, stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Fload_2 => match fload_2(locals, stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Fload_3 => match fload_3(locals, stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Dload_0 => match dload_0(locals, stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Dload_1 => match dload_1(locals, stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Dload_2 => match dload_2(locals, stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Dload_3 => match dload_3(locals, stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Aload_0 => match aload_0(locals, stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Aload_1 => match aload_1(locals, stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Aload_2 => match aload_2(locals, stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Aload_3 => match aload_3(locals, stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Iaload => match iaload(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Laload => match laload(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Faload => match faload(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Daload => match daload(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Aaload => match aaload(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Baload => match baload(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Caload => match caload(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Saload => match saload(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Istore(index) => match istore(locals, stack, *index) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Lstore(index) => match lstore(locals, stack, *index) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Fstore(index) => match fstore(locals, stack, *index) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Dstore(index) => match dstore(locals, stack, *index) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Astore(index) => match astore(locals, stack, *index) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Istore_0 => match istore_0(locals, stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Istore_1 => match istore_1(locals, stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Istore_2 => match istore_2(locals, stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Istore_3 => match istore_3(locals, stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Lstore_0 => match lstore_0(locals, stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Lstore_1 => match lstore_1(locals, stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Lstore_2 => match lstore_2(locals, stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Lstore_3 => match lstore_3(locals, stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Fstore_0 => match fstore_0(locals, stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Fstore_1 => match fstore_1(locals, stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Fstore_2 => match fstore_2(locals, stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Fstore_3 => match fstore_3(locals, stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Dstore_0 => match dstore_0(locals, stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Dstore_1 => match dstore_1(locals, stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Dstore_2 => match dstore_2(locals, stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Dstore_3 => match dstore_3(locals, stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Astore_0 => match astore_0(locals, stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Astore_1 => match astore_1(locals, stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Astore_2 => match astore_2(locals, stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Astore_3 => match astore_3(locals, stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Iastore => match iastore(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Lastore => match lastore(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Fastore => match fastore(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Dastore => match dastore(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Bastore => match bastore(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Castore => match castore(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Sastore => match sastore(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Pop => match pop(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Pop2 => match pop2(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Dup => match dup(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Dup_x1 => match dup_x1(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Dup_x2 => match dup_x2(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Dup2 => match dup2(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Dup2_x1 => match dup2_x1(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Dup2_x2 => match dup2_x2(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Swap => match swap(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Iadd => match iadd(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Ladd => match ladd(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Fadd => match fadd(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Dadd => match dadd(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Isub => match isub(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Lsub => match lsub(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Fsub => match fsub(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Dsub => match dsub(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Imul => match imul(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Lmul => match lmul(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Fmul => match fmul(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Dmul => match dmul(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Idiv => match idiv(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Ldiv => match ldiv(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Fdiv => match fdiv(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Ddiv => match ddiv(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Irem => match irem(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Lrem => match lrem(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Frem => match frem(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Drem => match drem(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Ineg => match ineg(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Lneg => match lneg(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Fneg => match fneg(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Dneg => match dneg(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Ishl => match ishl(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Lshl => match lshl(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Ishr => match ishr(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Lshr => match lshr(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Iushr => match iushr(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Lushr => match lushr(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Iand => match iand(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Land => match land(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Ior => match ior(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Lor => match lor(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Ixor => match ixor(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Lxor => match lxor(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Iinc(index, constant) => match iinc(locals, *index, *constant) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::I2l => match i2l(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::I2f => match i2f(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::I2d => match i2d(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::L2i => match l2i(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::L2f => match l2f(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::L2d => match l2d(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::F2i => match f2i(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::F2l => match f2l(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::F2d => match f2d(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::D2i => match d2i(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::D2l => match d2l(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::D2f => match d2f(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::I2b => match i2b(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::I2c => match i2c(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::I2s => match i2s(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Lcmp => match lcmp(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Fcmpl => match fcmpl(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Fcmpg => match fcmpg(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Dcmpl => match dcmpl(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Dcmpg => match dcmpg(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Ifeq(address) => {
                        let taken = match ifeq(stack) {
                            Ok(taken) => taken,
                            Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                        };
                        let target = match self.branch_to(taken, cursor, i32::from(*address)) {
                            Ok(target) => target,
                            Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                        };
                        cursor = target;
                    }
                    Instruction::Ifne(address) => {
                        let taken = match ifne(stack) {
                            Ok(taken) => taken,
                            Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                        };
                        let target = match self.branch_to(taken, cursor, i32::from(*address)) {
                            Ok(target) => target,
                            Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                        };
                        cursor = target;
                    }
                    Instruction::Iflt(address) => {
                        let taken = match iflt(stack) {
                            Ok(taken) => taken,
                            Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                        };
                        let target = match self.branch_to(taken, cursor, i32::from(*address)) {
                            Ok(target) => target,
                            Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                        };
                        cursor = target;
                    }
                    Instruction::Ifge(address) => {
                        let taken = match ifge(stack) {
                            Ok(taken) => taken,
                            Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                        };
                        let target = match self.branch_to(taken, cursor, i32::from(*address)) {
                            Ok(target) => target,
                            Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                        };
                        cursor = target;
                    }
                    Instruction::Ifgt(address) => {
                        let taken = match ifgt(stack) {
                            Ok(taken) => taken,
                            Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                        };
                        let target = match self.branch_to(taken, cursor, i32::from(*address)) {
                            Ok(target) => target,
                            Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                        };
                        cursor = target;
                    }
                    Instruction::Ifle(address) => {
                        let taken = match ifle(stack) {
                            Ok(taken) => taken,
                            Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                        };
                        let target = match self.branch_to(taken, cursor, i32::from(*address)) {
                            Ok(target) => target,
                            Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                        };
                        cursor = target;
                    }
                    Instruction::If_icmpeq(address) => {
                        let taken = match if_icmpeq(stack) {
                            Ok(taken) => taken,
                            Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                        };
                        let target = match self.branch_to(taken, cursor, i32::from(*address)) {
                            Ok(target) => target,
                            Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                        };
                        cursor = target;
                    }
                    Instruction::If_icmpne(address) => {
                        let taken = match if_icmpne(stack) {
                            Ok(taken) => taken,
                            Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                        };
                        let target = match self.branch_to(taken, cursor, i32::from(*address)) {
                            Ok(target) => target,
                            Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                        };
                        cursor = target;
                    }
                    Instruction::If_icmplt(address) => {
                        let taken = match if_icmplt(stack) {
                            Ok(taken) => taken,
                            Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                        };
                        let target = match self.branch_to(taken, cursor, i32::from(*address)) {
                            Ok(target) => target,
                            Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                        };
                        cursor = target;
                    }
                    Instruction::If_icmpge(address) => {
                        let taken = match if_icmpge(stack) {
                            Ok(taken) => taken,
                            Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                        };
                        let target = match self.branch_to(taken, cursor, i32::from(*address)) {
                            Ok(target) => target,
                            Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                        };
                        cursor = target;
                    }
                    Instruction::If_icmpgt(address) => {
                        let taken = match if_icmpgt(stack) {
                            Ok(taken) => taken,
                            Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                        };
                        let target = match self.branch_to(taken, cursor, i32::from(*address)) {
                            Ok(target) => target,
                            Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                        };
                        cursor = target;
                    }
                    Instruction::If_icmple(address) => {
                        let taken = match if_icmple(stack) {
                            Ok(taken) => taken,
                            Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                        };
                        let target = match self.branch_to(taken, cursor, i32::from(*address)) {
                            Ok(target) => target,
                            Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                        };
                        cursor = target;
                    }
                    Instruction::If_acmpeq(address) => {
                        let taken = match if_acmpeq(stack) {
                            Ok(taken) => taken,
                            Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                        };
                        let target = match self.branch_to(taken, cursor, i32::from(*address)) {
                            Ok(target) => target,
                            Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                        };
                        cursor = target;
                    }
                    Instruction::If_acmpne(address) => {
                        let taken = match if_acmpne(stack) {
                            Ok(taken) => taken,
                            Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                        };
                        let target = match self.branch_to(taken, cursor, i32::from(*address)) {
                            Ok(target) => target,
                            Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                        };
                        cursor = target;
                    }
                    Instruction::Goto(address) => {
                        let target = match self.branch_to(true, cursor, i32::from(*address)) {
                            Ok(target) => target,
                            Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                        };
                        cursor = target;
                    }
                    Instruction::Jsr(address) => {
                        let target = match self.branch_to_byte(
                            match jsr(stack, program_counter(), *address) {
                                Ok(pc) => pc,
                                Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                            },
                        ) {
                            Ok(target) => target,
                            Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                        };
                        cursor = target;
                    }
                    Instruction::Ret(index) => {
                        let target = match self.branch_to_byte(match ret(locals, *index) {
                            Ok(pc) => pc,
                            Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                        }) {
                            Ok(target) => target,
                            Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                        };
                        cursor = target;
                    }
                    Instruction::Tableswitch(table_switch) => {
                        let branch = {
                            let TableSwitch {
                                default,
                                low,
                                high,
                                offsets,
                            } = table_switch.as_ref();
                            let program_counter = program_counter();
                            self.branch_to_byte(
                                match tableswitch(
                                    stack,
                                    program_counter,
                                    *default,
                                    *low,
                                    *high,
                                    offsets,
                                ) {
                                    Ok(pc) => pc,
                                    Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                                },
                            )
                        };
                        let target = match branch {
                            Ok(target) => target,
                            Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                        };
                        cursor = target;
                    }
                    Instruction::Lookupswitch(lookup_switch) => {
                        let branch = {
                            let LookupSwitch { default, pairs } = lookup_switch.as_ref();
                            let program_counter = program_counter();
                            self.branch_to_byte(
                                match lookupswitch(stack, program_counter, *default, pairs) {
                                    Ok(pc) => pc,
                                    Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                                },
                            )
                        };
                        let target = match branch {
                            Ok(target) => target,
                            Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                        };
                        cursor = target;
                    }
                    Instruction::Ireturn => {
                        break 'batch match ireturn(stack, self.method.return_type()) {
                            Ok(result) => Ok(BatchExit::Complete(result)),
                            Err(error) => Ok(BatchExit::Fault(error)),
                        };
                    }
                    Instruction::Lreturn => {
                        break 'batch match lreturn(stack) {
                            Ok(result) => Ok(BatchExit::Complete(result)),
                            Err(error) => Ok(BatchExit::Fault(error)),
                        };
                    }
                    Instruction::Freturn => {
                        break 'batch match freturn(stack) {
                            Ok(result) => Ok(BatchExit::Complete(result)),
                            Err(error) => Ok(BatchExit::Fault(error)),
                        };
                    }
                    Instruction::Dreturn => {
                        break 'batch match dreturn(stack) {
                            Ok(result) => Ok(BatchExit::Complete(result)),
                            Err(error) => Ok(BatchExit::Fault(error)),
                        };
                    }
                    Instruction::Areturn => {
                        if stack.is_unpinned_sync() {
                            break 'batch match stack.pop_heap_ref() {
                                Ok(href) => Ok(BatchExit::ReturnFrame(FrameValue::Object(href))),
                                Err(error) => Ok(BatchExit::Fault(error)),
                            };
                        }
                        break 'batch match areturn(stack) {
                            Ok(result) => Ok(BatchExit::Complete(result)),
                            Err(error) => Ok(BatchExit::Fault(error)),
                        };
                    }
                    Instruction::Return => {
                        if self.freeze_final_fields {
                            // JLS §17.5 freeze fence for normal `<init>` exit so `final` instance
                            // field stores are ordered before publication of `this` on weak memory
                            // models (AArch64, RISC-V).
                            std::sync::atomic::fence(Ordering::Release);
                        }
                        break 'batch match r#return() {
                            Ok(result) => Ok(BatchExit::Complete(result)),
                            Err(error) => Ok(BatchExit::Fault(error)),
                        };
                    }
                    Instruction::Getstatic(_)
                    | Instruction::Putstatic(_)
                    | Instruction::Getfield(_)
                    | Instruction::Putfield(_)
                    | Instruction::Invokevirtual(_)
                    | Instruction::Invokespecial(_)
                    | Instruction::Invokestatic(_)
                    | Instruction::Invokeinterface(_, _) => {
                        let result = match self.process_reference(stack, instruction) {
                            Ok(InstructionResult::Sync(result)) => result,
                            Ok(InstructionResult::Async(instruction)) => {
                                break 'batch Ok(BatchExit::Async(instruction));
                            }
                            Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                        };
                        match result {
                            ExecutionResult::Continue => cursor += 1,
                            ExecutionResult::ContinueAtInstruction(next) => cursor = next,
                            result => break 'batch Ok(BatchExit::Complete(result)),
                        }
                    }
                    Instruction::Athrow => match athrow(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Arraylength => match arraylength(stack) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Wide => match wide() {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::New(index) => {
                        if let Some(gc) = stack.collector()
                            && let Ok(entries) = self.alloc_refs()
                            && let Some(entry) = entries.get(*index)
                            && let Some(&(type_id, size, extra_flags, _)) = entry.instance.get()
                            && extra_flags == 0
                            && let Some(href) = gc.try_alloc_flat_fast_unrooted(size, type_id, 0, 0)
                        {
                            match stack.push_heap_ref(href) {
                                Ok(()) => cursor += 1,
                                Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                            }
                        } else {
                            break 'batch Ok(BatchExit::Async(instruction.clone()));
                        }
                    }
                    Instruction::Newarray(array_type) => {
                        if let Some(gc) = stack.collector()
                            && let Ok(FrameValue::Int(count)) = stack.peek_frame_at(0)
                        {
                            if count < 0 {
                                stack.discard(1);
                                break 'batch Ok(BatchExit::Fault(
                                    crate::JavaError::NegativeArraySizeException(count.to_string())
                                        .into(),
                                ));
                            }
                            let base_type = match array_type {
                                ArrayType::Boolean => BaseType::Boolean,
                                ArrayType::Byte => BaseType::Byte,
                                ArrayType::Char => BaseType::Char,
                                ArrayType::Float => BaseType::Float,
                                ArrayType::Double => BaseType::Double,
                                ArrayType::Short => BaseType::Short,
                                ArrayType::Int => BaseType::Int,
                                ArrayType::Long => BaseType::Long,
                            };
                            let (type_id, elem_size) = primitive_array_type_info(&base_type);
                            if let Ok(len) = usize::try_from(count)
                                && let Ok((total_size, aux)) = flat_array_alloc_size(len, elem_size)
                                && total_size <= ristretto_gc::arena::MAX_IMMIX_OBJECT_SIZE
                                && let Some(href) =
                                    gc.try_alloc_flat_fast_unrooted(total_size, type_id, aux, 0)
                            {
                                stack.discard(1);
                                match stack.push_heap_ref(href) {
                                    Ok(()) => cursor += 1,
                                    Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                                }
                            } else {
                                break 'batch Ok(BatchExit::Async(instruction.clone()));
                            }
                        } else {
                            break 'batch Ok(BatchExit::Async(instruction.clone()));
                        }
                    }
                    Instruction::Anewarray(index) => {
                        if let Some(gc) = stack.collector()
                            && let Ok(entries) = self.alloc_refs()
                            && let Some(entry) = entries.get(*index)
                            && let Some(&(type_id, _)) = entry.ref_array.get()
                            && let Ok(FrameValue::Int(count)) = stack.peek_frame_at(0)
                        {
                            if count < 0 {
                                stack.discard(1);
                                break 'batch Ok(BatchExit::Fault(
                                    crate::JavaError::NegativeArraySizeException(count.to_string())
                                        .into(),
                                ));
                            }
                            if let Ok(len) = usize::try_from(count)
                                && let Ok((total_size, aux)) =
                                    flat_array_alloc_size(len, size_of::<HeapRef>())
                                && total_size <= ristretto_gc::arena::MAX_IMMIX_OBJECT_SIZE
                                && let Some(href) =
                                    gc.try_alloc_flat_fast_unrooted(total_size, type_id, aux, 0)
                            {
                                stack.discard(1);
                                match stack.push_heap_ref(href) {
                                    Ok(()) => cursor += 1,
                                    Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                                }
                            } else {
                                break 'batch Ok(BatchExit::Async(instruction.clone()));
                            }
                        } else {
                            break 'batch Ok(BatchExit::Async(instruction.clone()));
                        }
                    }
                    Instruction::Aastore => {
                        if let Some(gc) = stack.collector()
                            && let Ok(FrameValue::Object(val_href)) = stack.peek_frame_at(0)
                            && let Ok(FrameValue::Int(index)) = stack.peek_frame_at(1)
                            && let Ok(FrameValue::Object(arr_href)) = stack.peek_frame_at(2)
                        {
                            if arr_href.is_null() {
                                stack.discard(3);
                                break 'batch Ok(BatchExit::Fault(
                                    crate::JavaError::NullPointerException(None).into(),
                                ));
                            }
                            match flat_fast::try_write_ref_elem(gc, arr_href, index, val_href) {
                                FastRefStore::Stored => {
                                    stack.discard(3);
                                    cursor += 1;
                                }
                                FastRefStore::OutOfBounds { index, length } => {
                                    stack.discard(3);
                                    break 'batch Ok(BatchExit::Fault(
                                        crate::JavaError::ArrayIndexOutOfBoundsException {
                                            index,
                                            length,
                                        }
                                        .into(),
                                    ));
                                }
                                FastRefStore::SlowPath => {
                                    break 'batch Ok(BatchExit::Async(instruction.clone()));
                                }
                            }
                        } else {
                            break 'batch Ok(BatchExit::Async(instruction.clone()));
                        }
                    }
                    Instruction::Checkcast(index) => {
                        if let Ok(FrameValue::Object(href)) = stack.peek_frame_at(0) {
                            if href.is_null() {
                                cursor += 1;
                            } else if let Ok(entries) = self.alloc_refs()
                                && let Some(entry) = entries.get(*index)
                                && let Some(&check) = entry.type_check.get()
                            {
                                let matched = match check {
                                    flat_fast::CachedTypeCheck::AnyObject => true,
                                    flat_fast::CachedTypeCheck::PrimitiveArray(tid)
                                    | flat_fast::CachedTypeCheck::ExactClass {
                                        type_id: tid, ..
                                    } => flat_fast::header_type_id(href) == tid,
                                };
                                if matched {
                                    cursor += 1;
                                } else {
                                    break 'batch Ok(BatchExit::Async(instruction.clone()));
                                }
                            } else {
                                break 'batch Ok(BatchExit::Async(instruction.clone()));
                            }
                        } else {
                            break 'batch Ok(BatchExit::Async(instruction.clone()));
                        }
                    }
                    Instruction::Instanceof(index) => {
                        if let Ok(FrameValue::Object(href)) = stack.peek_frame_at(0) {
                            if href.is_null() {
                                stack.discard(1);
                                match stack.push_int(0) {
                                    Ok(()) => cursor += 1,
                                    Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                                }
                            } else if let Ok(entries) = self.alloc_refs()
                                && let Some(entry) = entries.get(*index)
                                && let Some(&check) = entry.type_check.get()
                            {
                                let result = match check {
                                    flat_fast::CachedTypeCheck::AnyObject => Some(1),
                                    flat_fast::CachedTypeCheck::PrimitiveArray(tid) => {
                                        Some(i32::from(flat_fast::header_type_id(href) == tid))
                                    }
                                    flat_fast::CachedTypeCheck::ExactClass {
                                        type_id: tid,
                                        is_final_non_array,
                                    } => {
                                        if flat_fast::header_type_id(href) == tid {
                                            Some(1)
                                        } else if is_final_non_array {
                                            Some(0)
                                        } else {
                                            None
                                        }
                                    }
                                };
                                if let Some(flag) = result {
                                    stack.discard(1);
                                    match stack.push_int(flag) {
                                        Ok(()) => cursor += 1,
                                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                                    }
                                } else {
                                    break 'batch Ok(BatchExit::Async(instruction.clone()));
                                }
                            } else {
                                break 'batch Ok(BatchExit::Async(instruction.clone()));
                            }
                        } else {
                            break 'batch Ok(BatchExit::Async(instruction.clone()));
                        }
                    }
                    Instruction::Invokedynamic(_)
                    | Instruction::Monitorenter
                    | Instruction::Monitorexit
                    | Instruction::Multianewarray(_, _) => {
                        break 'batch Ok(BatchExit::Async(instruction.clone()));
                    }
                    Instruction::Ifnull(address) => {
                        let taken = match ifnull(stack) {
                            Ok(taken) => taken,
                            Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                        };
                        let target = match self.branch_to(taken, cursor, i32::from(*address)) {
                            Ok(target) => target,
                            Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                        };
                        cursor = target;
                    }
                    Instruction::Ifnonnull(address) => {
                        let taken = match ifnonnull(stack) {
                            Ok(taken) => taken,
                            Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                        };
                        let target = match self.branch_to(taken, cursor, i32::from(*address)) {
                            Ok(target) => target,
                            Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                        };
                        cursor = target;
                    }
                    Instruction::Goto_w(address) => {
                        let target = match self.branch_to(true, cursor, *address) {
                            Ok(target) => target,
                            Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                        };
                        cursor = target;
                    }
                    Instruction::Jsr_w(address) => {
                        let target = match self.branch_to_byte(
                            match jsr_w(stack, program_counter(), *address) {
                                Ok(pc) => pc,
                                Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                            },
                        ) {
                            Ok(target) => target,
                            Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                        };
                        cursor = target;
                    }
                    Instruction::Breakpoint => match breakpoint() {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Impdep1 => match impdep1() {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Impdep2 => match impdep2() {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Iload_w(index) => match iload_w(locals, stack, *index) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Lload_w(index) => match lload_w(locals, stack, *index) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Fload_w(index) => match fload_w(locals, stack, *index) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Dload_w(index) => match dload_w(locals, stack, *index) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Aload_w(index) => match aload_w(locals, stack, *index) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Istore_w(index) => match istore_w(locals, stack, *index) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Lstore_w(index) => match lstore_w(locals, stack, *index) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Fstore_w(index) => match fstore_w(locals, stack, *index) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Dstore_w(index) => match dstore_w(locals, stack, *index) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Astore_w(index) => match astore_w(locals, stack, *index) {
                        Ok(()) => cursor += 1,
                        Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                    },
                    Instruction::Iinc_w(index, constant) => {
                        match iinc_w(locals, *index, *constant) {
                            Ok(()) => cursor += 1,
                            Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                        }
                    }
                    Instruction::Ret_w(index) => {
                        let target = match self.branch_to_byte(match ret_w(locals, *index) {
                            Ok(pc) => pc,
                            Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                        }) {
                            Ok(target) => target,
                            Err(error) => break 'batch Ok(BatchExit::Fault(error)),
                        };
                        cursor = target;
                    }
                }
            }
            Ok(BatchExit::Complete(if ACCOUNT {
                ExecutionResult::Continue
            } else {
                ExecutionResult::ContinueAtInstruction(cursor)
            }))
        };
        self.instruction_index.store(cursor, Ordering::Relaxed);
        result
    }

    #[expect(
        clippy::inline_always,
        reason = "Keep cached reference resolution inside dispatch"
    )]
    #[inline(always)]
    pub(super) fn process_reference(
        &self,
        stack: &mut OperandStack,
        instruction: &Instruction,
    ) -> Result<InstructionResult> {
        match instruction {
            Instruction::Getstatic(index)
            | Instruction::Putstatic(index)
            | Instruction::Getfield(index)
            | Instruction::Putfield(index) => {
                let result = match crate::instruction::try_field(self, stack, *index, instruction)?
                {
                    Some(result) => InstructionResult::Sync(result),
                    None => InstructionResult::Async(instruction.clone()),
                };
                Ok(result)
            }
            Instruction::Invokevirtual(index)
            | Instruction::Invokespecial(index)
            | Instruction::Invokestatic(index)
            | Instruction::Invokeinterface(index, _) => {
                use crate::method_ref_cache::InvokeKind;
                let kind = match instruction {
                    Instruction::Invokevirtual(_) => InvokeKind::Virtual,
                    Instruction::Invokespecial(_) => InvokeKind::Special,
                    Instruction::Invokestatic(_) => InvokeKind::Static,
                    _ => InvokeKind::Interface,
                };
                let result = match crate::instruction::try_invoke(self, stack, *index, kind)? {
                    Some(result) => InstructionResult::Sync(result),
                    None => InstructionResult::Async(instruction.clone()),
                };
                Ok(result)
            }
            _ => Err(InternalError(format!(
                "Unexpected reference instruction: {instruction:?}"
            ))),
        }
    }

    #[expect(
        clippy::inline_always,
        reason = "Merge the synchronous fast path into dispatch to avoid per-instruction result copies"
    )]
    #[inline(always)]
    fn branch_to(&self, taken: bool, instruction_index: usize, displacement: i32) -> Result<usize> {
        if !taken {
            return Ok(instruction_index + 1);
        }
        if let Some(target) = self.method.branch_target_index(instruction_index) {
            return Ok(target);
        }
        // Unverified programmatic methods can contain invalid targets. Resolve them with
        // checked signed arithmetic so the ordinary boundary checks still report an error.
        let pc = self
            .method
            .instruction_offset(instruction_index)
            .unwrap_or_else(|| self.invalid_program_counter.load(Ordering::Relaxed));
        self.branch_to_byte(goto_w(pc, displacement)?)
    }

    /// Translate dynamic JVM byte targets (switches and return addresses) at the boundary.
    #[inline]
    fn branch_to_byte(&self, byte_offset: usize) -> Result<usize> {
        let Some(index) = self.method.instruction_index(byte_offset) else {
            return Err(InvalidProgramCounter(byte_offset));
        };
        Ok(index)
    }
}
