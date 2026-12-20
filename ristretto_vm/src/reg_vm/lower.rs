//! Single-pass JVM stack-bytecode to compact 3-address Register-VM IR compiler.
//!
//! Performs abstract stack-height/category verification, virtual-stack copy elimination,
//! destination forwarding, constant folding, and loop superinstruction fusion while preserving
//! exact canonical frame materialization at every sync point.

use super::ir::{
    InvokeOpKind, MAX_REGISTERS, RegCallSite, RegLookupSwitch, RegOp, RegProfile, RegProgram,
    RegTableSwitch, ReturnNarrow, SyncEntry, SyncSlot,
};
use ristretto_classfile::attributes::{ArrayType, Instruction, LookupSwitch, TableSwitch};
use ristretto_classfile::{BaseType, ClassFile, Constant, FieldType};
use ristretto_classloader::Method;
use std::collections::VecDeque;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SlotCat {
    Cat1,
    Cat2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VReg {
    Reg(u8),
    ConstI32(i32),
}

#[derive(Clone, Copy, Debug)]
struct VSlot {
    vreg: VReg,
    cat: SlotCat,
}

#[derive(Clone, Copy, Debug)]
struct PendingPatch {
    op_idx: usize,
    target_jvm_idx: usize,
}

struct PendingTableSwitch {
    low: i32,
    high: i32,
    default_jvm_idx: usize,
    target_jvm_indices: Vec<usize>,
}

struct PendingLookupSwitch {
    default_jvm_idx: usize,
    pairs: Vec<(i32, usize)>,
}

fn field_type_cat(ft: &FieldType) -> SlotCat {
    match ft {
        FieldType::Base(BaseType::Long | BaseType::Double) => SlotCat::Cat2,
        _ => SlotCat::Cat1,
    }
}

fn descriptor_field_cat(desc: &[u8]) -> Option<SlotCat> {
    match desc.first().copied()? {
        b'J' | b'D' => Some(SlotCat::Cat2),
        b'B' | b'C' | b'F' | b'I' | b'S' | b'Z' | b'L' | b'[' => Some(SlotCat::Cat1),
        _ => None,
    }
}

fn parse_method_desc_cats(desc: &str) -> Option<(usize, Option<SlotCat>)> {
    let java_desc = ristretto_classfile::JavaStr::cow_from_str(desc);
    let (params, ret) = FieldType::parse_method_descriptor(&java_desc).ok()?;
    Some((params.len(), ret.as_ref().map(field_type_cat)))
}

fn lookup_field_cat(class_file: &ClassFile<'_>, cp_idx: u16) -> Option<SlotCat> {
    let Constant::FieldRef {
        name_and_type_index,
        ..
    } = class_file.constant_pool.get(cp_idx)?
    else {
        return None;
    };
    let (_, desc_idx) = class_file
        .constant_pool
        .try_get_name_and_type(*name_and_type_index)
        .ok()?;
    let desc = class_file.constant_pool.try_get_utf8(*desc_idx).ok()?;
    descriptor_field_cat(desc.as_bytes())
}

fn lookup_method_sig(
    class_file: &ClassFile<'_>,
    cp_idx: u16,
    has_receiver: bool,
) -> Option<(usize, Option<SlotCat>)> {
    let name_and_type_index = match class_file.constant_pool.get(cp_idx)? {
        Constant::MethodRef {
            name_and_type_index,
            ..
        }
        | Constant::InterfaceMethodRef {
            name_and_type_index,
            ..
        }
        | Constant::InvokeDynamic {
            name_and_type_index,
            ..
        } => *name_and_type_index,
        _ => return None,
    };
    let (_, desc_idx) = class_file
        .constant_pool
        .try_get_name_and_type(name_and_type_index)
        .ok()?;
    let desc = class_file.constant_pool.try_get_utf8(*desc_idx).ok()?;
    let (params, ret) = parse_method_desc_cats(&desc.to_str_lossy())?;
    Some((params + usize::from(has_receiver), ret))
}

fn array_type_code(array_type: &ArrayType) -> u8 {
    match array_type {
        ArrayType::Boolean => 4,
        ArrayType::Char => 5,
        ArrayType::Float => 6,
        ArrayType::Double => 7,
        ArrayType::Byte => 8,
        ArrayType::Short => 9,
        ArrayType::Int => 10,
        ArrayType::Long => 11,
    }
}

fn return_narrow_for(method: &Method) -> ReturnNarrow {
    match method.return_type() {
        Some(FieldType::Base(BaseType::Boolean)) => ReturnNarrow::Boolean,
        Some(FieldType::Base(BaseType::Byte)) => ReturnNarrow::Byte,
        Some(FieldType::Base(BaseType::Char)) => ReturnNarrow::Char,
        Some(FieldType::Base(BaseType::Short)) => ReturnNarrow::Short,
        _ => ReturnNarrow::None,
    }
}

fn branch_target_for_offset(method: &Method, idx: usize, rel_offset: i32) -> Option<usize> {
    let cur_off = method.instruction_offset(idx)?;
    let target_off = usize::try_from(i64::try_from(cur_off).ok()? + i64::from(rel_offset)).ok()?;
    method.instruction_index(target_off)
}

struct CfgAnalysis {
    entry_cats: Vec<Option<Vec<SlotCat>>>,
    is_leader: Vec<bool>,
    has_loop: bool,
}

#[expect(
    clippy::too_many_lines,
    reason = "CFG stack-category fixpoint covers every JVM instruction variant"
)]
fn analyze_cfg(class_file: &ClassFile<'_>, method: &Method) -> Option<CfgAnalysis> {
    let code = method.code();
    let n = code.len();
    if n == 0 || n > 32_768 {
        return None;
    }

    let mut entry_cats: Vec<Option<Vec<SlotCat>>> = vec![None; n];
    let mut is_leader = vec![false; n];
    let mut worklist = VecDeque::new();
    let mut has_loop = false;

    let enqueue = |target: usize,
                   state: Vec<SlotCat>,
                   mark_leader: bool,
                   entry_cats: &mut [Option<Vec<SlotCat>>],
                   is_leader: &mut [bool],
                   worklist: &mut VecDeque<usize>|
     -> Option<()> {
        if target >= n {
            return None;
        }
        if mark_leader && let Some(flag) = is_leader.get_mut(target) {
            *flag = true;
        }
        let slot = entry_cats.get_mut(target)?;
        if let Some(existing) = slot {
            if *existing != state {
                return None;
            }
        } else {
            *slot = Some(state);
            worklist.push_back(target);
        }
        Some(())
    };

    enqueue(
        0,
        Vec::new(),
        true,
        &mut entry_cats,
        &mut is_leader,
        &mut worklist,
    )?;
    for exc in method.exception_table() {
        let handler_idx = method.instruction_index(usize::from(exc.handler_pc))?;
        enqueue(
            handler_idx,
            vec![SlotCat::Cat1],
            true,
            &mut entry_cats,
            &mut is_leader,
            &mut worklist,
        )?;
    }

    while let Some(idx) = worklist.pop_front() {
        let mut st = entry_cats.get(idx)?.clone()?;
        let ins = code.get(idx)?;

        let pop_n = |st: &mut Vec<SlotCat>, count: usize| -> Option<()> {
            if st.len() < count {
                return None;
            }
            st.truncate(st.len() - count);
            Some(())
        };

        let mut fallthrough = true;
        let mut targets: Vec<usize> = Vec::new();

        match ins {
            Instruction::Nop
            | Instruction::Wide
            | Instruction::Iinc(_, _)
            | Instruction::Iinc_w(_, _) => {}
            Instruction::Aconst_null
            | Instruction::Iconst_m1
            | Instruction::Iconst_0
            | Instruction::Iconst_1
            | Instruction::Iconst_2
            | Instruction::Iconst_3
            | Instruction::Iconst_4
            | Instruction::Iconst_5
            | Instruction::Fconst_0
            | Instruction::Fconst_1
            | Instruction::Fconst_2
            | Instruction::Bipush(_)
            | Instruction::Sipush(_)
            | Instruction::Ldc(_)
            | Instruction::Ldc_w(_)
            | Instruction::Iload(_)
            | Instruction::Iload_w(_)
            | Instruction::Iload_0
            | Instruction::Iload_1
            | Instruction::Iload_2
            | Instruction::Iload_3
            | Instruction::Fload(_)
            | Instruction::Fload_w(_)
            | Instruction::Fload_0
            | Instruction::Fload_1
            | Instruction::Fload_2
            | Instruction::Fload_3
            | Instruction::Aload(_)
            | Instruction::Aload_w(_)
            | Instruction::Aload_0
            | Instruction::Aload_1
            | Instruction::Aload_2
            | Instruction::Aload_3
            | Instruction::New(_) => {
                st.push(SlotCat::Cat1);
            }
            Instruction::Lconst_0
            | Instruction::Lconst_1
            | Instruction::Dconst_0
            | Instruction::Dconst_1
            | Instruction::Ldc2_w(_)
            | Instruction::Lload(_)
            | Instruction::Lload_w(_)
            | Instruction::Lload_0
            | Instruction::Lload_1
            | Instruction::Lload_2
            | Instruction::Lload_3
            | Instruction::Dload(_)
            | Instruction::Dload_w(_)
            | Instruction::Dload_0
            | Instruction::Dload_1
            | Instruction::Dload_2
            | Instruction::Dload_3 => {
                st.push(SlotCat::Cat2);
            }
            Instruction::Iaload
            | Instruction::Faload
            | Instruction::Aaload
            | Instruction::Baload
            | Instruction::Caload
            | Instruction::Saload
            | Instruction::Iadd
            | Instruction::Isub
            | Instruction::Imul
            | Instruction::Idiv
            | Instruction::Irem
            | Instruction::Ishl
            | Instruction::Ishr
            | Instruction::Iushr
            | Instruction::Iand
            | Instruction::Ior
            | Instruction::Ixor
            | Instruction::Fadd
            | Instruction::Fsub
            | Instruction::Fmul
            | Instruction::Fdiv
            | Instruction::Frem
            | Instruction::Lcmp
            | Instruction::Fcmpl
            | Instruction::Fcmpg
            | Instruction::Dcmpl
            | Instruction::Dcmpg => {
                pop_n(&mut st, 2)?;
                st.push(SlotCat::Cat1);
            }
            Instruction::Laload
            | Instruction::Daload
            | Instruction::Ladd
            | Instruction::Lsub
            | Instruction::Lmul
            | Instruction::Ldiv
            | Instruction::Lrem
            | Instruction::Lshl
            | Instruction::Lshr
            | Instruction::Lushr
            | Instruction::Land
            | Instruction::Lor
            | Instruction::Lxor
            | Instruction::Dadd
            | Instruction::Dsub
            | Instruction::Dmul
            | Instruction::Ddiv
            | Instruction::Drem => {
                pop_n(&mut st, 2)?;
                st.push(SlotCat::Cat2);
            }
            Instruction::Istore(_)
            | Instruction::Istore_w(_)
            | Instruction::Istore_0
            | Instruction::Istore_1
            | Instruction::Istore_2
            | Instruction::Istore_3
            | Instruction::Lstore(_)
            | Instruction::Lstore_w(_)
            | Instruction::Lstore_0
            | Instruction::Lstore_1
            | Instruction::Lstore_2
            | Instruction::Lstore_3
            | Instruction::Fstore(_)
            | Instruction::Fstore_w(_)
            | Instruction::Fstore_0
            | Instruction::Fstore_1
            | Instruction::Fstore_2
            | Instruction::Fstore_3
            | Instruction::Dstore(_)
            | Instruction::Dstore_w(_)
            | Instruction::Dstore_0
            | Instruction::Dstore_1
            | Instruction::Dstore_2
            | Instruction::Dstore_3
            | Instruction::Astore(_)
            | Instruction::Astore_w(_)
            | Instruction::Astore_0
            | Instruction::Astore_1
            | Instruction::Astore_2
            | Instruction::Astore_3
            | Instruction::Pop
            | Instruction::Monitorenter
            | Instruction::Monitorexit
            | Instruction::Putstatic(_) => {
                pop_n(&mut st, 1)?;
            }
            Instruction::Iastore
            | Instruction::Lastore
            | Instruction::Fastore
            | Instruction::Dastore
            | Instruction::Aastore
            | Instruction::Bastore
            | Instruction::Castore
            | Instruction::Sastore => {
                pop_n(&mut st, 3)?;
            }
            Instruction::Pop2 => {
                let top = st.pop()?;
                if top == SlotCat::Cat1 {
                    let _ = st.pop()?;
                }
            }
            Instruction::Dup => {
                let top = *st.last()?;
                st.push(top);
            }
            Instruction::Dup_x1 => {
                let v1 = st.pop()?;
                let v2 = st.pop()?;
                st.push(v1);
                st.push(v2);
                st.push(v1);
            }
            Instruction::Dup_x2 => {
                let v1 = st.pop()?;
                let v2 = st.pop()?;
                if v2 == SlotCat::Cat1 {
                    let v3 = st.pop()?;
                    st.push(v1);
                    st.push(v3);
                } else {
                    st.push(v1);
                }
                st.push(v2);
                st.push(v1);
            }
            Instruction::Dup2 => {
                let v1 = st.pop()?;
                if v1 == SlotCat::Cat1 {
                    let v2 = st.pop()?;
                    st.push(v2);
                    st.push(v1);
                    st.push(v2);
                } else {
                    st.push(v1);
                }
                st.push(v1);
            }
            Instruction::Dup2_x1 => {
                let v1 = st.pop()?;
                let v2 = st.pop()?;
                if v1 == SlotCat::Cat1 {
                    let v3 = st.pop()?;
                    st.push(v2);
                    st.push(v1);
                    st.push(v3);
                } else {
                    st.push(v1);
                }
                st.push(v2);
                st.push(v1);
            }
            Instruction::Dup2_x2 => {
                let v1 = st.pop()?;
                let v2 = st.pop()?;
                if v1 == SlotCat::Cat1 {
                    let v3 = st.pop()?;
                    if v3 == SlotCat::Cat1 {
                        let v4 = st.pop()?;
                        st.push(v2);
                        st.push(v1);
                        st.push(v4);
                    } else {
                        st.push(v2);
                        st.push(v1);
                    }
                    st.push(v3);
                } else if v2 == SlotCat::Cat1 {
                    let v3 = st.pop()?;
                    st.push(v1);
                    st.push(v3);
                } else {
                    st.push(v1);
                }
                st.push(v2);
                st.push(v1);
            }
            Instruction::Swap => {
                let len = st.len();
                if len < 2 {
                    return None;
                }
                st.swap(len - 1, len - 2);
            }
            Instruction::Ineg
            | Instruction::Fneg
            | Instruction::I2f
            | Instruction::F2i
            | Instruction::I2b
            | Instruction::I2c
            | Instruction::I2s
            | Instruction::L2i
            | Instruction::L2f
            | Instruction::D2i
            | Instruction::D2f
            | Instruction::Arraylength
            | Instruction::Newarray(_)
            | Instruction::Anewarray(_)
            | Instruction::Checkcast(_)
            | Instruction::Instanceof(_) => {
                pop_n(&mut st, 1)?;
                st.push(SlotCat::Cat1);
            }
            Instruction::Lneg
            | Instruction::Dneg
            | Instruction::L2d
            | Instruction::D2l
            | Instruction::I2l
            | Instruction::I2d
            | Instruction::F2l
            | Instruction::F2d => {
                pop_n(&mut st, 1)?;
                st.push(SlotCat::Cat2);
            }
            Instruction::Ifeq(off)
            | Instruction::Ifne(off)
            | Instruction::Iflt(off)
            | Instruction::Ifge(off)
            | Instruction::Ifgt(off)
            | Instruction::Ifle(off)
            | Instruction::Ifnull(off)
            | Instruction::Ifnonnull(off) => {
                pop_n(&mut st, 1)?;
                let target = branch_target_for_offset(method, idx, i32::from(*off))?;
                if target <= idx {
                    has_loop = true;
                }
                targets.push(target);
            }
            Instruction::If_icmpeq(off)
            | Instruction::If_icmpne(off)
            | Instruction::If_icmplt(off)
            | Instruction::If_icmpge(off)
            | Instruction::If_icmpgt(off)
            | Instruction::If_icmple(off)
            | Instruction::If_acmpeq(off)
            | Instruction::If_acmpne(off) => {
                pop_n(&mut st, 2)?;
                let target = branch_target_for_offset(method, idx, i32::from(*off))?;
                if target <= idx {
                    has_loop = true;
                }
                targets.push(target);
            }
            Instruction::Goto(off) => {
                let target = branch_target_for_offset(method, idx, i32::from(*off))?;
                if target <= idx {
                    has_loop = true;
                }
                targets.push(target);
                fallthrough = false;
            }
            Instruction::Goto_w(off) => {
                let target = branch_target_for_offset(method, idx, *off)?;
                if target <= idx {
                    has_loop = true;
                }
                targets.push(target);
                fallthrough = false;
            }
            Instruction::Tableswitch(ts) => {
                pop_n(&mut st, 1)?;
                let TableSwitch {
                    default, offsets, ..
                } = ts.as_ref();
                let def_t = branch_target_for_offset(method, idx, *default)?;
                if def_t <= idx {
                    has_loop = true;
                }
                targets.push(def_t);
                for &off in offsets {
                    let t = branch_target_for_offset(method, idx, off)?;
                    if t <= idx {
                        has_loop = true;
                    }
                    targets.push(t);
                }
                fallthrough = false;
            }
            Instruction::Lookupswitch(ls) => {
                pop_n(&mut st, 1)?;
                let LookupSwitch { default, pairs } = ls.as_ref();
                let def_t = branch_target_for_offset(method, idx, *default)?;
                if def_t <= idx {
                    has_loop = true;
                }
                targets.push(def_t);
                for (_, &off) in pairs {
                    let t = branch_target_for_offset(method, idx, off)?;
                    if t <= idx {
                        has_loop = true;
                    }
                    targets.push(t);
                }
                fallthrough = false;
            }
            Instruction::Ireturn
            | Instruction::Lreturn
            | Instruction::Freturn
            | Instruction::Dreturn
            | Instruction::Areturn
            | Instruction::Athrow => {
                pop_n(&mut st, 1)?;
                fallthrough = false;
            }
            Instruction::Return => {
                fallthrough = false;
            }
            Instruction::Getstatic(cp) => {
                st.push(lookup_field_cat(class_file, *cp)?);
            }
            Instruction::Getfield(cp) => {
                pop_n(&mut st, 1)?;
                st.push(lookup_field_cat(class_file, *cp)?);
            }
            Instruction::Putfield(_) => {
                pop_n(&mut st, 2)?;
            }
            Instruction::Invokestatic(cp) | Instruction::Invokedynamic(cp) => {
                let (argc, ret_cat) = lookup_method_sig(class_file, *cp, false)?;
                pop_n(&mut st, argc)?;
                if let Some(cat) = ret_cat {
                    st.push(cat);
                }
            }
            Instruction::Invokespecial(cp)
            | Instruction::Invokevirtual(cp)
            | Instruction::Invokeinterface(cp, _) => {
                let (argc, ret_cat) = lookup_method_sig(class_file, *cp, true)?;
                pop_n(&mut st, argc)?;
                if let Some(cat) = ret_cat {
                    st.push(cat);
                }
            }
            Instruction::Multianewarray(_, dims) => {
                pop_n(&mut st, usize::from(*dims))?;
                st.push(SlotCat::Cat1);
            }
            Instruction::Jsr(_)
            | Instruction::Jsr_w(_)
            | Instruction::Ret(_)
            | Instruction::Ret_w(_)
            | Instruction::Breakpoint
            | Instruction::Impdep1
            | Instruction::Impdep2 => {
                return None;
            }
        }

        if st.len() > method.max_stack() {
            return None;
        }
        for target in targets {
            enqueue(
                target,
                st.clone(),
                true,
                &mut entry_cats,
                &mut is_leader,
                &mut worklist,
            )?;
        }
        if fallthrough && idx + 1 < n {
            enqueue(
                idx + 1,
                st,
                false,
                &mut entry_cats,
                &mut is_leader,
                &mut worklist,
            )?;
        }
    }

    Some(CfgAnalysis {
        entry_cats,
        is_leader,
        has_loop,
    })
}

fn local_load_info(ins: &Instruction) -> Option<(u16, SlotCat)> {
    match *ins {
        Instruction::Iload_0 | Instruction::Fload_0 | Instruction::Aload_0 => {
            Some((0, SlotCat::Cat1))
        }
        Instruction::Iload_1 | Instruction::Fload_1 | Instruction::Aload_1 => {
            Some((1, SlotCat::Cat1))
        }
        Instruction::Iload_2 | Instruction::Fload_2 | Instruction::Aload_2 => {
            Some((2, SlotCat::Cat1))
        }
        Instruction::Iload_3 | Instruction::Fload_3 | Instruction::Aload_3 => {
            Some((3, SlotCat::Cat1))
        }
        Instruction::Iload(i) | Instruction::Fload(i) | Instruction::Aload(i) => {
            Some((u16::from(i), SlotCat::Cat1))
        }
        Instruction::Iload_w(i) | Instruction::Fload_w(i) | Instruction::Aload_w(i) => {
            Some((i, SlotCat::Cat1))
        }
        Instruction::Lload_0 | Instruction::Dload_0 => Some((0, SlotCat::Cat2)),
        Instruction::Lload_1 | Instruction::Dload_1 => Some((1, SlotCat::Cat2)),
        Instruction::Lload_2 | Instruction::Dload_2 => Some((2, SlotCat::Cat2)),
        Instruction::Lload_3 | Instruction::Dload_3 => Some((3, SlotCat::Cat2)),
        Instruction::Lload(i) | Instruction::Dload(i) => Some((u16::from(i), SlotCat::Cat2)),
        Instruction::Lload_w(i) | Instruction::Dload_w(i) => Some((i, SlotCat::Cat2)),
        _ => None,
    }
}

fn iload_local(ins: &Instruction) -> Option<u8> {
    match *ins {
        Instruction::Iload_0 => Some(0),
        Instruction::Iload_1 => Some(1),
        Instruction::Iload_2 => Some(2),
        Instruction::Iload_3 => Some(3),
        Instruction::Iload(i) => Some(i),
        Instruction::Iload_w(i) => u8::try_from(i).ok(),
        _ => None,
    }
}

fn local_store_index(ins: &Instruction) -> Option<u8> {
    match *ins {
        Instruction::Istore_0
        | Instruction::Lstore_0
        | Instruction::Fstore_0
        | Instruction::Dstore_0
        | Instruction::Astore_0 => Some(0),
        Instruction::Istore_1
        | Instruction::Lstore_1
        | Instruction::Fstore_1
        | Instruction::Dstore_1
        | Instruction::Astore_1 => Some(1),
        Instruction::Istore_2
        | Instruction::Lstore_2
        | Instruction::Fstore_2
        | Instruction::Dstore_2
        | Instruction::Astore_2 => Some(2),
        Instruction::Istore_3
        | Instruction::Lstore_3
        | Instruction::Fstore_3
        | Instruction::Dstore_3
        | Instruction::Astore_3 => Some(3),
        Instruction::Istore(i)
        | Instruction::Lstore(i)
        | Instruction::Fstore(i)
        | Instruction::Dstore(i)
        | Instruction::Astore(i) => Some(i),
        Instruction::Istore_w(i)
        | Instruction::Lstore_w(i)
        | Instruction::Fstore_w(i)
        | Instruction::Dstore_w(i)
        | Instruction::Astore_w(i) => u8::try_from(i).ok(),
        _ => None,
    }
}

fn compute_param_local_slots(method: &Method) -> Option<Box<[u8]>> {
    let mut slots =
        Vec::with_capacity(method.parameters().len() + usize::from(!method.is_static()));
    let mut local_idx = 0usize;
    if !method.is_static() {
        slots.push(u8::try_from(local_idx).ok()?);
        local_idx += 1;
    }
    for param in method.parameters() {
        slots.push(u8::try_from(local_idx).ok()?);
        local_idx += match param {
            FieldType::Base(BaseType::Long | BaseType::Double) => 2,
            _ => 1,
        };
    }
    Some(slots.into_boxed_slice())
}

struct Lowerer<'a> {
    class_file: &'a ClassFile<'static>,
    method: &'a Method,
    max_locals: u8,
    num_regs: u8,
    ops: Vec<RegOp>,
    sync_entries: Vec<SyncEntry>,
    sync_slots: Vec<SyncSlot>,
    const_i64: Vec<i64>,
    const_f64: Vec<f64>,
    call_sites: Vec<RegCallSite>,
    call_arg_regs: Vec<u8>,
    patches: Vec<PendingPatch>,
    pending_tables: Vec<PendingTableSwitch>,
    pending_lookups: Vec<PendingLookupSwitch>,
    vstack: Vec<VSlot>,
}

impl Lowerer<'_> {
    fn stack_reg(&self, depth: usize) -> Option<u8> {
        let r = usize::from(self.max_locals) + depth;
        if r < usize::from(self.num_regs) {
            u8::try_from(r).ok()
        } else {
            None
        }
    }

    fn push_sync(&mut self, jvm_idx: usize) -> SyncEntry {
        let slot_start = u32::try_from(self.sync_slots.len()).unwrap_or(u32::MAX);
        for slot in &self.vstack {
            let ss = match slot.vreg {
                VReg::Reg(r) => SyncSlot::Reg(r),
                VReg::ConstI32(v) => SyncSlot::ConstI32(v),
            };
            self.sync_slots.push(ss);
        }
        SyncEntry {
            jvm_idx: u32::try_from(jvm_idx).unwrap_or(u32::MAX),
            slot_start,
            slot_len: u16::try_from(self.vstack.len()).unwrap_or(u16::MAX),
        }
    }

    fn emit(&mut self, op: RegOp, jvm_idx: usize) -> usize {
        let sync = self.push_sync(jvm_idx);
        let op_idx = self.ops.len();
        self.ops.push(op);
        self.sync_entries.push(sync);
        op_idx
    }

    fn emit_with_sync(&mut self, op: RegOp, sync: SyncEntry) -> usize {
        let op_idx = self.ops.len();
        self.ops.push(op);
        self.sync_entries.push(sync);
        op_idx
    }

    /// Ensures any live virtual stack slot currently aliasing local `local_reg` is copied into its
    /// canonical stack register BEFORE `local_reg` is overwritten.
    fn flush_local_aliases(&mut self, local_reg: u8, sync: SyncEntry) -> Option<()> {
        for depth in 0..self.vstack.len() {
            if let Some(slot) = self.vstack.get(depth)
                && slot.vreg == VReg::Reg(local_reg)
            {
                let dst = self.stack_reg(depth)?;
                if dst != local_reg {
                    self.emit_with_sync(
                        RegOp::Mov {
                            dst,
                            src: local_reg,
                        },
                        sync,
                    );
                }
                if let Some(slot_mut) = self.vstack.get_mut(depth) {
                    slot_mut.vreg = VReg::Reg(dst);
                }
            }
        }
        Some(())
    }

    /// Materializes every live virtual stack slot into its canonical stack register
    /// `max_locals + depth` using a parallel-copy schedule (topological order + single-scratch
    /// cycle breaking), stamping each emitted move with `sync` so yields or faults before the
    /// instruction observe the exact pre-instruction JVM operand stack.
    fn materialize_all_with_sync(&mut self, sync: SyncEntry) -> Option<()> {
        let len = self.vstack.len();
        let mut pending: Vec<(u8, VReg)> = Vec::new();
        for depth in 0..len {
            let dst = self.stack_reg(depth)?;
            let src = self.vstack.get(depth)?.vreg;
            if src != VReg::Reg(dst) {
                pending.push((dst, src));
            }
        }
        let scratch = self.num_regs.checked_sub(1)?;
        while !pending.is_empty() {
            // Find any pending copy whose destination register is not read by any other pending copy.
            let ready_idx = pending.iter().position(|&(dst, _)| {
                !pending
                    .iter()
                    .any(|&(other_dst, other_src)| other_dst != dst && other_src == VReg::Reg(dst))
            });
            if let Some(i) = ready_idx {
                let (dst, src) = pending.swap_remove(i);
                match src {
                    VReg::Reg(src_reg) => {
                        self.emit_with_sync(RegOp::Mov { dst, src: src_reg }, sync);
                    }
                    VReg::ConstI32(val) => {
                        self.emit_with_sync(RegOp::LoadI32 { dst, val }, sync);
                    }
                }
            } else {
                // Every remaining pending copy lies on a pure register cycle (e.g. `s0 <-> s1` or
                // `s0 <- s2 <- s1 <- s0`). Break one cycle via `scratch`!
                let (cycle_dst, _) = *pending.first()?;
                self.emit_with_sync(
                    RegOp::Mov {
                        dst: scratch,
                        src: cycle_dst,
                    },
                    sync,
                );
                for (_, src) in &mut pending {
                    if *src == VReg::Reg(cycle_dst) {
                        *src = VReg::Reg(scratch);
                    }
                }
            }
        }
        for depth in 0..len {
            let dst = self.stack_reg(depth)?;
            if let Some(slot_mut) = self.vstack.get_mut(depth) {
                slot_mut.vreg = VReg::Reg(dst);
            }
        }
        Some(())
    }

    fn materialize_all(&mut self, jvm_idx: usize) -> Option<()> {
        let sync = self.push_sync(jvm_idx);
        self.materialize_all_with_sync(sync)
    }

    /// Materializes a single `VReg` into a concrete register (using `hint_depth` stack register if
    /// it was a deferred `ConstI32`).
    fn ensure_reg(&mut self, vreg: VReg, hint_depth: usize, sync: SyncEntry) -> Option<u8> {
        match vreg {
            VReg::Reg(r) => Some(r),
            VReg::ConstI32(val) => {
                let dst = self.stack_reg(hint_depth)?;
                self.emit_with_sync(RegOp::LoadI32 { dst, val }, sync);
                Some(dst)
            }
        }
    }

    fn intern_i64(&mut self, val: i64) -> Option<u16> {
        if let Some(pos) = self.const_i64.iter().position(|&v| v == val) {
            return u16::try_from(pos).ok();
        }
        let idx = u16::try_from(self.const_i64.len()).ok()?;
        self.const_i64.push(val);
        Some(idx)
    }

    fn intern_f64(&mut self, val: f64) -> Option<u16> {
        let bits = val.to_bits();
        if let Some(pos) = self.const_f64.iter().position(|v| v.to_bits() == bits) {
            return u16::try_from(pos).ok();
        }
        let idx = u16::try_from(self.const_f64.len()).ok()?;
        self.const_f64.push(val);
        Some(idx)
    }

    /// Checks whether the next instruction is a pure local store (`*store L`) that is NOT a block
    /// leader, so a pure synchronous producer can write directly to `r[L]`.
    fn peek_forward_store(&self, idx: usize, is_leader: &[bool]) -> Option<u8> {
        let next_idx = idx + 1;
        if *is_leader.get(next_idx)? {
            return None;
        }
        let next_ins = self.method.code().get(next_idx)?;
        let dst = local_store_index(next_ins)?;
        (dst < self.max_locals).then_some(dst)
    }
}

/// Lowers `method` into a compact 3-address [`RegProgram`], or returns `None` if the method uses
/// legacy `jsr`/`ret` subroutines, exceeds 248 registers, or cannot be statically verified.
#[expect(
    clippy::too_many_lines,
    reason = "Single-pass bytecode-to-register lowerer handles all JVM opcodes and peephole fusions"
)]
pub(crate) fn lower_method(
    class_file: &ClassFile<'static>,
    method: &Method,
) -> Option<Arc<RegProgram>> {
    let code = method.code();
    let cfg = analyze_cfg(class_file, method)?;

    // Reserve +1 scratch register at the top of the register window for rare dup/swap cycles.
    let total_regs = method.max_locals() + method.max_stack() + 1;
    if total_regs > MAX_REGISTERS || method.max_locals() > 240 {
        return None;
    }
    let max_locals = u8::try_from(method.max_locals()).ok()?;
    let num_regs = u8::try_from(total_regs).ok()?;
    let param_local_slots = compute_param_local_slots(method)?;
    let narrow = return_narrow_for(method);

    let mut l = Lowerer {
        class_file,
        method,
        max_locals,
        num_regs,
        ops: Vec::with_capacity(code.len()),
        sync_entries: Vec::with_capacity(code.len()),
        sync_slots: Vec::with_capacity(code.len() * 2),
        const_i64: Vec::new(),
        const_f64: Vec::new(),
        call_sites: Vec::new(),
        call_arg_regs: Vec::new(),
        patches: Vec::new(),
        pending_tables: Vec::new(),
        pending_lookups: Vec::new(),
        vstack: Vec::with_capacity(method.max_stack()),
    };

    let n = code.len();
    let mut jvm_to_reg_pc = vec![u32::MAX; n];
    let mut jvm_entry_sp = vec![0u16; n];
    let mut idx = 0usize;
    let mut need_canonical_reset = true;

    while idx < n {
        let entry_cats_opt = cfg.entry_cats.get(idx).and_then(Option::as_ref);
        let Some(entry_cats) = entry_cats_opt else {
            idx += 1;
            need_canonical_reset = true;
            continue;
        };

        let is_leader = *cfg.is_leader.get(idx).unwrap_or(&false);
        if is_leader && !need_canonical_reset {
            // Fallthrough into a block leader: materialize virtual stack to canonical registers.
            l.materialize_all(idx)?;
        }
        if is_leader || need_canonical_reset {
            l.vstack.clear();
            for (depth, &cat) in entry_cats.iter().enumerate() {
                let r = l.stack_reg(depth)?;
                l.vstack.push(VSlot {
                    vreg: VReg::Reg(r),
                    cat,
                });
            }
            need_canonical_reset = false;
        }

        // Record entry PC if stack is already canonical at this instruction boundary.
        let is_canonical = l
            .vstack
            .iter()
            .enumerate()
            .all(|(d, s)| l.stack_reg(d).is_some_and(|r| s.vreg == VReg::Reg(r)));
        if is_canonical {
            if let Some(slot) = jvm_to_reg_pc.get_mut(idx) {
                *slot = u32::try_from(l.ops.len()).ok()?;
            }
            if let Some(sp_slot) = jvm_entry_sp.get_mut(idx) {
                *sp_slot = u16::try_from(l.vstack.len()).ok()?;
            }
        }

        let ins = code.get(idx)?;

        // --- Peephole superinstruction fusion for `iinc` ---
        if let Some((inc_reg, delta)) = match *ins {
            Instruction::Iinc(r, d) => Some((r, i16::from(d))),
            Instruction::Iinc_w(r, d) => u8::try_from(r).ok().map(|r| (r, d)),
            _ => None,
        } && inc_reg < max_locals
        {
            // Pattern 1: `iinc reg, delta; goto target` (standard Java `for` loop backedge!)
            if let Some(next_ins) = code.get(idx + 1)
                && !*cfg.is_leader.get(idx + 1).unwrap_or(&true)
                && let Some(rel) = match *next_ins {
                    Instruction::Goto(off) => Some(i32::from(off)),
                    Instruction::Goto_w(off) => Some(off),
                    _ => None,
                }
                && let Some(target_jvm) = branch_target_for_offset(method, idx + 1, rel)
            {
                let sync = l.push_sync(idx);
                l.flush_local_aliases(inc_reg, sync)?;
                l.materialize_all_with_sync(sync)?;
                let op_idx = l.emit_with_sync(
                    RegOp::IincGoto {
                        reg: inc_reg,
                        delta,
                        target: 0,
                    },
                    sync,
                );
                l.patches.push(PendingPatch {
                    op_idx,
                    target_jvm_idx: target_jvm,
                });
                idx += 2;
                need_canonical_reset = true;
                continue;
            }

            // Pattern 2: `iinc reg, delta; iload reg; iload rhs; if_icmp{lt,le,gt,ge,ne} target`
            if idx + 3 < n
                && !*cfg.is_leader.get(idx + 1).unwrap_or(&true)
                && !*cfg.is_leader.get(idx + 2).unwrap_or(&true)
                && !*cfg.is_leader.get(idx + 3).unwrap_or(&true)
                && iload_local(code.get(idx + 1)?) == Some(inc_reg)
                && let Some(rhs_reg) = iload_local(code.get(idx + 2)?)
                && rhs_reg < max_locals
                && rhs_reg != inc_reg
                && let Some((fused_op, rel)) = match *code.get(idx + 3)? {
                    Instruction::If_icmplt(off) => Some((
                        RegOp::IincIfIcmplt {
                            reg: inc_reg,
                            delta,
                            rhs: rhs_reg,
                            target: 0,
                        },
                        i32::from(off),
                    )),
                    Instruction::If_icmple(off) => Some((
                        RegOp::IincIfIcmple {
                            reg: inc_reg,
                            delta,
                            rhs: rhs_reg,
                            target: 0,
                        },
                        i32::from(off),
                    )),
                    Instruction::If_icmpgt(off) => Some((
                        RegOp::IincIfIcmpgt {
                            reg: inc_reg,
                            delta,
                            rhs: rhs_reg,
                            target: 0,
                        },
                        i32::from(off),
                    )),
                    Instruction::If_icmpge(off) => Some((
                        RegOp::IincIfIcmpge {
                            reg: inc_reg,
                            delta,
                            rhs: rhs_reg,
                            target: 0,
                        },
                        i32::from(off),
                    )),
                    Instruction::If_icmpne(off) => Some((
                        RegOp::IincIfIcmpne {
                            reg: inc_reg,
                            delta,
                            rhs: rhs_reg,
                            target: 0,
                        },
                        i32::from(off),
                    )),
                    _ => None,
                }
                && let Some(target_jvm) = branch_target_for_offset(method, idx + 3, rel)
            {
                let sync = l.push_sync(idx);
                l.flush_local_aliases(inc_reg, sync)?;
                l.materialize_all_with_sync(sync)?;
                let op_idx = l.emit_with_sync(fused_op, sync);
                l.patches.push(PendingPatch {
                    op_idx,
                    target_jvm_idx: target_jvm,
                });
                idx += 4;
                continue;
            }
        }

        // --- Zero-cost virtual local loads ---
        if let Some((loc, cat)) = local_load_info(ins) {
            let loc_u8 = u8::try_from(loc).ok()?;
            if loc_u8 >= max_locals {
                return None;
            }
            l.vstack.push(VSlot {
                vreg: VReg::Reg(loc_u8),
                cat,
            });
            idx += 1;
            continue;
        }

        // --- Local stores ---
        if let Some(dst_loc) = local_store_index(ins) {
            if dst_loc >= max_locals {
                return None;
            }
            let sync = l.push_sync(idx);
            let src = l.vstack.pop()?;
            l.flush_local_aliases(dst_loc, sync)?;
            match src.vreg {
                VReg::Reg(r) if r == dst_loc => {}
                VReg::Reg(r) => {
                    l.emit_with_sync(
                        RegOp::Mov {
                            dst: dst_loc,
                            src: r,
                        },
                        sync,
                    );
                }
                VReg::ConstI32(val) => {
                    l.emit_with_sync(RegOp::LoadI32 { dst: dst_loc, val }, sync);
                }
            }
            idx += 1;
            continue;
        }

        match ins {
            Instruction::Nop | Instruction::Wide => {
                idx += 1;
            }
            Instruction::Iconst_m1 => {
                l.vstack.push(VSlot {
                    vreg: VReg::ConstI32(-1),
                    cat: SlotCat::Cat1,
                });
                idx += 1;
            }
            Instruction::Iconst_0 => {
                l.vstack.push(VSlot {
                    vreg: VReg::ConstI32(0),
                    cat: SlotCat::Cat1,
                });
                idx += 1;
            }
            Instruction::Iconst_1 => {
                l.vstack.push(VSlot {
                    vreg: VReg::ConstI32(1),
                    cat: SlotCat::Cat1,
                });
                idx += 1;
            }
            Instruction::Iconst_2 => {
                l.vstack.push(VSlot {
                    vreg: VReg::ConstI32(2),
                    cat: SlotCat::Cat1,
                });
                idx += 1;
            }
            Instruction::Iconst_3 => {
                l.vstack.push(VSlot {
                    vreg: VReg::ConstI32(3),
                    cat: SlotCat::Cat1,
                });
                idx += 1;
            }
            Instruction::Iconst_4 => {
                l.vstack.push(VSlot {
                    vreg: VReg::ConstI32(4),
                    cat: SlotCat::Cat1,
                });
                idx += 1;
            }
            Instruction::Iconst_5 => {
                l.vstack.push(VSlot {
                    vreg: VReg::ConstI32(5),
                    cat: SlotCat::Cat1,
                });
                idx += 1;
            }
            Instruction::Bipush(v) => {
                l.vstack.push(VSlot {
                    vreg: VReg::ConstI32(i32::from(*v)),
                    cat: SlotCat::Cat1,
                });
                idx += 1;
            }
            Instruction::Sipush(v) => {
                l.vstack.push(VSlot {
                    vreg: VReg::ConstI32(i32::from(*v)),
                    cat: SlotCat::Cat1,
                });
                idx += 1;
            }
            Instruction::Aconst_null => {
                let sync = l.push_sync(idx);
                let dst = l.peek_forward_store(idx, &cfg.is_leader);
                if let Some(d) = dst {
                    l.flush_local_aliases(d, sync)?;
                    l.emit_with_sync(RegOp::LoadNull { dst: d }, sync);
                    idx += 2;
                } else {
                    let d = l.stack_reg(l.vstack.len())?;
                    l.emit_with_sync(RegOp::LoadNull { dst: d }, sync);
                    l.vstack.push(VSlot {
                        vreg: VReg::Reg(d),
                        cat: SlotCat::Cat1,
                    });
                    idx += 1;
                }
            }
            Instruction::Lconst_0 | Instruction::Lconst_1 => {
                let sync = l.push_sync(idx);
                let val = i64::from(matches!(ins, Instruction::Lconst_1));
                let cidx = l.intern_i64(val)?;
                if let Some(d) = l.peek_forward_store(idx, &cfg.is_leader) {
                    l.flush_local_aliases(d, sync)?;
                    l.emit_with_sync(RegOp::LoadI64 { dst: d, idx: cidx }, sync);
                    idx += 2;
                } else {
                    let d = l.stack_reg(l.vstack.len())?;
                    l.emit_with_sync(RegOp::LoadI64 { dst: d, idx: cidx }, sync);
                    l.vstack.push(VSlot {
                        vreg: VReg::Reg(d),
                        cat: SlotCat::Cat2,
                    });
                    idx += 1;
                }
            }
            Instruction::Fconst_0 | Instruction::Fconst_1 | Instruction::Fconst_2 => {
                let sync = l.push_sync(idx);
                let val: f32 = match ins {
                    Instruction::Fconst_0 => 0.0,
                    Instruction::Fconst_1 => 1.0,
                    _ => 2.0,
                };
                if let Some(d) = l.peek_forward_store(idx, &cfg.is_leader) {
                    l.flush_local_aliases(d, sync)?;
                    l.emit_with_sync(
                        RegOp::LoadF32 {
                            dst: d,
                            bits: val.to_bits(),
                        },
                        sync,
                    );
                    idx += 2;
                } else {
                    let d = l.stack_reg(l.vstack.len())?;
                    l.emit_with_sync(
                        RegOp::LoadF32 {
                            dst: d,
                            bits: val.to_bits(),
                        },
                        sync,
                    );
                    l.vstack.push(VSlot {
                        vreg: VReg::Reg(d),
                        cat: SlotCat::Cat1,
                    });
                    idx += 1;
                }
            }
            Instruction::Dconst_0 | Instruction::Dconst_1 => {
                let sync = l.push_sync(idx);
                let val = if matches!(ins, Instruction::Dconst_1) {
                    1.0
                } else {
                    0.0
                };
                let cidx = l.intern_f64(val)?;
                if let Some(d) = l.peek_forward_store(idx, &cfg.is_leader) {
                    l.flush_local_aliases(d, sync)?;
                    l.emit_with_sync(RegOp::LoadF64 { dst: d, idx: cidx }, sync);
                    idx += 2;
                } else {
                    let d = l.stack_reg(l.vstack.len())?;
                    l.emit_with_sync(RegOp::LoadF64 { dst: d, idx: cidx }, sync);
                    l.vstack.push(VSlot {
                        vreg: VReg::Reg(d),
                        cat: SlotCat::Cat2,
                    });
                    idx += 1;
                }
            }
            Instruction::Ldc(cp) => {
                let cp_u16 = u16::from(*cp);
                match l.class_file.constant_pool.get(cp_u16) {
                    Some(Constant::Integer(v)) => {
                        l.vstack.push(VSlot {
                            vreg: VReg::ConstI32(*v),
                            cat: SlotCat::Cat1,
                        });
                        idx += 1;
                    }
                    Some(Constant::Float(v)) => {
                        let d = l.stack_reg(l.vstack.len())?;
                        l.emit(
                            RegOp::LoadF32 {
                                dst: d,
                                bits: v.to_bits(),
                            },
                            idx,
                        );
                        l.vstack.push(VSlot {
                            vreg: VReg::Reg(d),
                            cat: SlotCat::Cat1,
                        });
                        idx += 1;
                    }
                    _ => {
                        l.materialize_all(idx)?;
                        let d = l.stack_reg(l.vstack.len())?;
                        l.emit(
                            RegOp::Ldc {
                                dst: d,
                                cp: cp_u16,
                                wide: false,
                            },
                            idx,
                        );
                        l.vstack.push(VSlot {
                            vreg: VReg::Reg(d),
                            cat: SlotCat::Cat1,
                        });
                        idx += 1;
                    }
                }
            }
            Instruction::Ldc_w(cp) => match l.class_file.constant_pool.get(*cp) {
                Some(Constant::Integer(v)) => {
                    l.vstack.push(VSlot {
                        vreg: VReg::ConstI32(*v),
                        cat: SlotCat::Cat1,
                    });
                    idx += 1;
                }
                Some(Constant::Float(v)) => {
                    let d = l.stack_reg(l.vstack.len())?;
                    l.emit(
                        RegOp::LoadF32 {
                            dst: d,
                            bits: v.to_bits(),
                        },
                        idx,
                    );
                    l.vstack.push(VSlot {
                        vreg: VReg::Reg(d),
                        cat: SlotCat::Cat1,
                    });
                    idx += 1;
                }
                _ => {
                    l.materialize_all(idx)?;
                    let d = l.stack_reg(l.vstack.len())?;
                    l.emit(
                        RegOp::Ldc {
                            dst: d,
                            cp: *cp,
                            wide: false,
                        },
                        idx,
                    );
                    l.vstack.push(VSlot {
                        vreg: VReg::Reg(d),
                        cat: SlotCat::Cat1,
                    });
                    idx += 1;
                }
            },
            Instruction::Ldc2_w(cp) => match l.class_file.constant_pool.get(*cp) {
                Some(Constant::Long(v)) => {
                    let cidx = l.intern_i64(*v)?;
                    let d = l.stack_reg(l.vstack.len())?;
                    l.emit(RegOp::LoadI64 { dst: d, idx: cidx }, idx);
                    l.vstack.push(VSlot {
                        vreg: VReg::Reg(d),
                        cat: SlotCat::Cat2,
                    });
                    idx += 1;
                }
                Some(Constant::Double(v)) => {
                    let cidx = l.intern_f64(*v)?;
                    let d = l.stack_reg(l.vstack.len())?;
                    l.emit(RegOp::LoadF64 { dst: d, idx: cidx }, idx);
                    l.vstack.push(VSlot {
                        vreg: VReg::Reg(d),
                        cat: SlotCat::Cat2,
                    });
                    idx += 1;
                }
                _ => {
                    l.materialize_all(idx)?;
                    let d = l.stack_reg(l.vstack.len())?;
                    l.emit(
                        RegOp::Ldc {
                            dst: d,
                            cp: *cp,
                            wide: true,
                        },
                        idx,
                    );
                    l.vstack.push(VSlot {
                        vreg: VReg::Reg(d),
                        cat: SlotCat::Cat2,
                    });
                    idx += 1;
                }
            },

            // --- Stack manipulation (pure compile-time virtual stack rewrites!) ---
            Instruction::Pop => {
                let _ = l.vstack.pop()?;
                idx += 1;
            }
            Instruction::Pop2 => {
                let top = l.vstack.pop()?;
                if top.cat == SlotCat::Cat1 {
                    let _ = l.vstack.pop()?;
                }
                idx += 1;
            }
            Instruction::Dup => {
                let top = *l.vstack.last()?;
                l.vstack.push(top);
                idx += 1;
            }
            Instruction::Dup_x1 => {
                let sync = l.push_sync(idx);
                let v1 = l.vstack.pop()?;
                let v2 = l.vstack.pop()?;
                l.vstack.push(v1);
                l.vstack.push(v2);
                l.vstack.push(v1);
                l.materialize_all_with_sync(sync)?;
                idx += 1;
            }
            Instruction::Dup_x2 => {
                let sync = l.push_sync(idx);
                let v1 = l.vstack.pop()?;
                let v2 = l.vstack.pop()?;
                if v2.cat == SlotCat::Cat1 {
                    let v3 = l.vstack.pop()?;
                    l.vstack.push(v1);
                    l.vstack.push(v3);
                } else {
                    l.vstack.push(v1);
                }
                l.vstack.push(v2);
                l.vstack.push(v1);
                l.materialize_all_with_sync(sync)?;
                idx += 1;
            }
            Instruction::Dup2 => {
                let v1 = l.vstack.pop()?;
                if v1.cat == SlotCat::Cat1 {
                    let v2 = l.vstack.pop()?;
                    l.vstack.push(v2);
                    l.vstack.push(v1);
                    l.vstack.push(v2);
                } else {
                    l.vstack.push(v1);
                }
                l.vstack.push(v1);
                idx += 1;
            }
            Instruction::Dup2_x1 => {
                let sync = l.push_sync(idx);
                let v1 = l.vstack.pop()?;
                let v2 = l.vstack.pop()?;
                if v1.cat == SlotCat::Cat1 {
                    let v3 = l.vstack.pop()?;
                    l.vstack.push(v2);
                    l.vstack.push(v1);
                    l.vstack.push(v3);
                } else {
                    l.vstack.push(v1);
                }
                l.vstack.push(v2);
                l.vstack.push(v1);
                l.materialize_all_with_sync(sync)?;
                idx += 1;
            }
            Instruction::Dup2_x2 => {
                let sync = l.push_sync(idx);
                let v1 = l.vstack.pop()?;
                let v2 = l.vstack.pop()?;
                if v1.cat == SlotCat::Cat1 {
                    let v3 = l.vstack.pop()?;
                    if v3.cat == SlotCat::Cat1 {
                        let v4 = l.vstack.pop()?;
                        l.vstack.push(v2);
                        l.vstack.push(v1);
                        l.vstack.push(v4);
                    } else {
                        l.vstack.push(v2);
                        l.vstack.push(v1);
                    }
                    l.vstack.push(v3);
                } else if v2.cat == SlotCat::Cat1 {
                    let v3 = l.vstack.pop()?;
                    l.vstack.push(v1);
                    l.vstack.push(v3);
                } else {
                    l.vstack.push(v1);
                }
                l.vstack.push(v2);
                l.vstack.push(v1);
                l.materialize_all_with_sync(sync)?;
                idx += 1;
            }
            Instruction::Swap => {
                let sync = l.push_sync(idx);
                let len = l.vstack.len();
                if len < 2 {
                    return None;
                }
                l.vstack.swap(len - 1, len - 2);
                l.materialize_all_with_sync(sync)?;
                idx += 1;
            }

            // --- Integer add/sub with constant folding + destination forwarding ---
            Instruction::Iadd | Instruction::Isub => {
                let sync = l.push_sync(idx);
                let is_add = matches!(ins, Instruction::Iadd);
                let rhs = l.vstack.pop()?;
                let lhs = l.vstack.pop()?;
                let out_depth = l.vstack.len();
                let fwd = l.peek_forward_store(idx, &cfg.is_leader);
                let dst = if let Some(d) = fwd {
                    l.flush_local_aliases(d, sync)?;
                    d
                } else {
                    l.stack_reg(out_depth)?
                };
                match (lhs.vreg, rhs.vreg) {
                    (VReg::ConstI32(a), VReg::ConstI32(b)) => {
                        let val = if is_add {
                            a.wrapping_add(b)
                        } else {
                            a.wrapping_sub(b)
                        };
                        if fwd.is_some() {
                            l.emit_with_sync(RegOp::LoadI32 { dst, val }, sync);
                            idx += 2;
                        } else {
                            l.vstack.push(VSlot {
                                vreg: VReg::ConstI32(val),
                                cat: SlotCat::Cat1,
                            });
                            idx += 1;
                        }
                    }
                    (VReg::Reg(src), VReg::ConstI32(imm)) => {
                        let op = if is_add {
                            RegOp::IaddConst { dst, src, imm }
                        } else {
                            RegOp::IsubConst { dst, src, imm }
                        };
                        l.emit_with_sync(op, sync);
                        if fwd.is_some() {
                            idx += 2;
                        } else {
                            l.vstack.push(VSlot {
                                vreg: VReg::Reg(dst),
                                cat: SlotCat::Cat1,
                            });
                            idx += 1;
                        }
                    }
                    (VReg::ConstI32(imm), VReg::Reg(src)) if is_add => {
                        l.emit_with_sync(RegOp::IaddConst { dst, src, imm }, sync);
                        if fwd.is_some() {
                            idx += 2;
                        } else {
                            l.vstack.push(VSlot {
                                vreg: VReg::Reg(dst),
                                cat: SlotCat::Cat1,
                            });
                            idx += 1;
                        }
                    }
                    _ => {
                        let lr = l.ensure_reg(lhs.vreg, out_depth, sync)?;
                        let rr = l.ensure_reg(rhs.vreg, out_depth + 1, sync)?;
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
                        l.emit_with_sync(op, sync);
                        if fwd.is_some() {
                            idx += 2;
                        } else {
                            l.vstack.push(VSlot {
                                vreg: VReg::Reg(dst),
                                cat: SlotCat::Cat1,
                            });
                            idx += 1;
                        }
                    }
                }
            }

            // --- General binary ALU ---
            Instruction::Imul
            | Instruction::Idiv
            | Instruction::Irem
            | Instruction::Iand
            | Instruction::Ior
            | Instruction::Ixor
            | Instruction::Ishl
            | Instruction::Ishr
            | Instruction::Iushr
            | Instruction::Ladd
            | Instruction::Lsub
            | Instruction::Lmul
            | Instruction::Ldiv
            | Instruction::Lrem
            | Instruction::Land
            | Instruction::Lor
            | Instruction::Lxor
            | Instruction::Lshl
            | Instruction::Lshr
            | Instruction::Lushr
            | Instruction::Lcmp
            | Instruction::Fadd
            | Instruction::Fsub
            | Instruction::Fmul
            | Instruction::Fdiv
            | Instruction::Frem
            | Instruction::Fcmpl
            | Instruction::Fcmpg
            | Instruction::Dadd
            | Instruction::Dsub
            | Instruction::Dmul
            | Instruction::Ddiv
            | Instruction::Drem
            | Instruction::Dcmpl
            | Instruction::Dcmpg => {
                let sync = l.push_sync(idx);
                let rhs = l.vstack.pop()?;
                let lhs = l.vstack.pop()?;
                let out_depth = l.vstack.len();
                let lr = l.ensure_reg(lhs.vreg, out_depth, sync)?;
                let rr = l.ensure_reg(rhs.vreg, out_depth + 1, sync)?;
                let fwd = l.peek_forward_store(idx, &cfg.is_leader);
                let dst = if let Some(d) = fwd {
                    l.flush_local_aliases(d, sync)?;
                    d
                } else {
                    l.stack_reg(out_depth)?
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
                l.emit_with_sync(op, sync);
                if fwd.is_some() {
                    idx += 2;
                } else {
                    l.vstack.push(VSlot {
                        vreg: VReg::Reg(dst),
                        cat,
                    });
                    idx += 1;
                }
            }

            // --- Unary ALU & conversions & arraylength ---
            Instruction::Ineg
            | Instruction::Lneg
            | Instruction::Fneg
            | Instruction::Dneg
            | Instruction::I2l
            | Instruction::I2f
            | Instruction::I2d
            | Instruction::L2i
            | Instruction::L2f
            | Instruction::L2d
            | Instruction::F2i
            | Instruction::F2l
            | Instruction::F2d
            | Instruction::D2i
            | Instruction::D2l
            | Instruction::D2f
            | Instruction::I2b
            | Instruction::I2c
            | Instruction::I2s
            | Instruction::Arraylength => {
                let sync = l.push_sync(idx);
                let src_slot = l.vstack.pop()?;
                let out_depth = l.vstack.len();
                let src = l.ensure_reg(src_slot.vreg, out_depth, sync)?;
                let fwd = l.peek_forward_store(idx, &cfg.is_leader);
                let dst = if let Some(d) = fwd {
                    l.flush_local_aliases(d, sync)?;
                    d
                } else {
                    l.stack_reg(out_depth)?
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
                l.emit_with_sync(op, sync);
                if fwd.is_some() {
                    idx += 2;
                } else {
                    l.vstack.push(VSlot {
                        vreg: VReg::Reg(dst),
                        cat,
                    });
                    idx += 1;
                }
            }

            Instruction::Iinc(reg, delta) => {
                if *reg >= max_locals {
                    return None;
                }
                let sync = l.push_sync(idx);
                l.flush_local_aliases(*reg, sync)?;
                l.emit_with_sync(
                    RegOp::Iinc {
                        reg: *reg,
                        delta: i32::from(*delta),
                    },
                    sync,
                );
                idx += 1;
            }
            Instruction::Iinc_w(reg, delta) => {
                let r = u8::try_from(*reg).ok()?;
                if r >= max_locals {
                    return None;
                }
                let sync = l.push_sync(idx);
                l.flush_local_aliases(r, sync)?;
                l.emit_with_sync(
                    RegOp::Iinc {
                        reg: r,
                        delta: i32::from(*delta),
                    },
                    sync,
                );
                idx += 1;
            }

            // --- Flat array loads (pure sync + destination forwarding) ---
            Instruction::Baload
            | Instruction::Caload
            | Instruction::Saload
            | Instruction::Iaload
            | Instruction::Laload
            | Instruction::Faload
            | Instruction::Daload
            | Instruction::Aaload => {
                let sync = l.push_sync(idx);
                let idx_slot = l.vstack.pop()?;
                let arr_slot = l.vstack.pop()?;
                let out_depth = l.vstack.len();
                let arr = l.ensure_reg(arr_slot.vreg, out_depth, sync)?;
                let ix = l.ensure_reg(idx_slot.vreg, out_depth + 1, sync)?;
                let fwd = l.peek_forward_store(idx, &cfg.is_leader);
                let dst = if let Some(d) = fwd {
                    l.flush_local_aliases(d, sync)?;
                    d
                } else {
                    l.stack_reg(out_depth)?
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
                l.emit_with_sync(op, sync);
                if fwd.is_some() {
                    idx += 2;
                } else {
                    l.vstack.push(VSlot {
                        vreg: VReg::Reg(dst),
                        cat,
                    });
                    idx += 1;
                }
            }

            // --- Flat array stores ---
            Instruction::Bastore
            | Instruction::Castore
            | Instruction::Sastore
            | Instruction::Iastore
            | Instruction::Lastore
            | Instruction::Fastore
            | Instruction::Dastore => {
                let sync = l.push_sync(idx);
                let val_slot = l.vstack.pop()?;
                let idx_slot = l.vstack.pop()?;
                let arr_slot = l.vstack.pop()?;
                let base = l.vstack.len();
                let arr = l.ensure_reg(arr_slot.vreg, base, sync)?;
                let ix = l.ensure_reg(idx_slot.vreg, base + 1, sync)?;
                let val = l.ensure_reg(val_slot.vreg, base + 2, sync)?;
                let op = match ins {
                    Instruction::Bastore => RegOp::Bastore { arr, idx: ix, val },
                    Instruction::Castore => RegOp::Castore { arr, idx: ix, val },
                    Instruction::Sastore => RegOp::Sastore { arr, idx: ix, val },
                    Instruction::Iastore => RegOp::Iastore { arr, idx: ix, val },
                    Instruction::Lastore => RegOp::Lastore { arr, idx: ix, val },
                    Instruction::Fastore => RegOp::Fastore { arr, idx: ix, val },
                    _ => RegOp::Dastore { arr, idx: ix, val },
                };
                l.emit_with_sync(op, sync);
                idx += 1;
            }
            Instruction::Aastore => {
                // `aastore` may exit to async on subtype store-check slow path; canonicalize stack
                // before emitting so resumption at `idx + 1` is always canonical.
                l.materialize_all(idx)?;
                let sync = l.push_sync(idx);
                let val = l.vstack.pop()?;
                let ix = l.vstack.pop()?;
                let arr = l.vstack.pop()?;
                let (VReg::Reg(arr), VReg::Reg(ix), VReg::Reg(val)) = (arr.vreg, ix.vreg, val.vreg)
                else {
                    return None;
                };
                l.emit_with_sync(RegOp::Aastore { arr, idx: ix, val }, sync);
                idx += 1;
            }

            // --- Fields, allocations, type checks (canonicalize before potential async exit) ---
            Instruction::Getfield(cp) => {
                let cat = lookup_field_cat(class_file, *cp)?;
                l.materialize_all(idx)?;
                let sync = l.push_sync(idx);
                let obj = l.vstack.pop()?;
                let VReg::Reg(obj) = obj.vreg else {
                    return None;
                };
                let dst = l.stack_reg(l.vstack.len())?;
                l.emit_with_sync(RegOp::GetField { dst, obj, cp: *cp }, sync);
                l.vstack.push(VSlot {
                    vreg: VReg::Reg(dst),
                    cat,
                });
                idx += 1;
            }
            Instruction::Putfield(cp) => {
                l.materialize_all(idx)?;
                let sync = l.push_sync(idx);
                let val = l.vstack.pop()?;
                let obj = l.vstack.pop()?;
                let (VReg::Reg(obj), VReg::Reg(val)) = (obj.vreg, val.vreg) else {
                    return None;
                };
                l.emit_with_sync(RegOp::PutField { obj, val, cp: *cp }, sync);
                idx += 1;
            }
            Instruction::Getstatic(cp) => {
                let cat = lookup_field_cat(class_file, *cp)?;
                l.materialize_all(idx)?;
                let sync = l.push_sync(idx);
                let dst = l.stack_reg(l.vstack.len())?;
                l.emit_with_sync(RegOp::GetStatic { dst, cp: *cp }, sync);
                l.vstack.push(VSlot {
                    vreg: VReg::Reg(dst),
                    cat,
                });
                idx += 1;
            }
            Instruction::Putstatic(cp) => {
                l.materialize_all(idx)?;
                let sync = l.push_sync(idx);
                let val = l.vstack.pop()?;
                let VReg::Reg(val) = val.vreg else {
                    return None;
                };
                l.emit_with_sync(RegOp::PutStatic { val, cp: *cp }, sync);
                idx += 1;
            }
            Instruction::New(cp) => {
                l.materialize_all(idx)?;
                let sync = l.push_sync(idx);
                let dst = l.stack_reg(l.vstack.len())?;
                l.emit_with_sync(RegOp::New { dst, cp: *cp }, sync);
                l.vstack.push(VSlot {
                    vreg: VReg::Reg(dst),
                    cat: SlotCat::Cat1,
                });
                idx += 1;
            }
            Instruction::Newarray(array_type) => {
                l.materialize_all(idx)?;
                let sync = l.push_sync(idx);
                let count = l.vstack.pop()?;
                let VReg::Reg(count) = count.vreg else {
                    return None;
                };
                let dst = l.stack_reg(l.vstack.len())?;
                l.emit_with_sync(
                    RegOp::NewArray {
                        dst,
                        count,
                        elem: array_type_code(array_type),
                    },
                    sync,
                );
                l.vstack.push(VSlot {
                    vreg: VReg::Reg(dst),
                    cat: SlotCat::Cat1,
                });
                idx += 1;
            }
            Instruction::Anewarray(cp) => {
                l.materialize_all(idx)?;
                let sync = l.push_sync(idx);
                let count = l.vstack.pop()?;
                let VReg::Reg(count) = count.vreg else {
                    return None;
                };
                let dst = l.stack_reg(l.vstack.len())?;
                l.emit_with_sync(
                    RegOp::ANewArray {
                        dst,
                        count,
                        cp: *cp,
                    },
                    sync,
                );
                l.vstack.push(VSlot {
                    vreg: VReg::Reg(dst),
                    cat: SlotCat::Cat1,
                });
                idx += 1;
            }
            Instruction::Checkcast(cp) => {
                l.materialize_all(idx)?;
                let sync = l.push_sync(idx);
                let top = *l.vstack.last()?;
                let VReg::Reg(obj) = top.vreg else {
                    return None;
                };
                l.emit_with_sync(RegOp::CheckCast { obj, cp: *cp }, sync);
                idx += 1;
            }
            Instruction::Instanceof(cp) => {
                l.materialize_all(idx)?;
                let sync = l.push_sync(idx);
                let top = l.vstack.pop()?;
                let VReg::Reg(obj) = top.vreg else {
                    return None;
                };
                let dst = l.stack_reg(l.vstack.len())?;
                l.emit_with_sync(RegOp::InstanceOf { dst, obj, cp: *cp }, sync);
                l.vstack.push(VSlot {
                    vreg: VReg::Reg(dst),
                    cat: SlotCat::Cat1,
                });
                idx += 1;
            }

            // --- Branches ---
            Instruction::Goto(off) => {
                let target_jvm = branch_target_for_offset(method, idx, i32::from(*off))?;
                l.materialize_all(idx)?;
                let op_idx = l.emit(RegOp::Goto { target: 0 }, idx);
                l.patches.push(PendingPatch {
                    op_idx,
                    target_jvm_idx: target_jvm,
                });
                idx += 1;
                need_canonical_reset = true;
            }
            Instruction::Goto_w(off) => {
                let target_jvm = branch_target_for_offset(method, idx, *off)?;
                l.materialize_all(idx)?;
                let op_idx = l.emit(RegOp::Goto { target: 0 }, idx);
                l.patches.push(PendingPatch {
                    op_idx,
                    target_jvm_idx: target_jvm,
                });
                idx += 1;
                need_canonical_reset = true;
            }
            Instruction::Ifeq(off)
            | Instruction::Ifne(off)
            | Instruction::Iflt(off)
            | Instruction::Ifge(off)
            | Instruction::Ifgt(off)
            | Instruction::Ifle(off)
            | Instruction::Ifnull(off)
            | Instruction::Ifnonnull(off) => {
                let target_jvm = branch_target_for_offset(method, idx, i32::from(*off))?;
                let sync = l.push_sync(idx);
                let cond = l.vstack.pop()?;
                let cond_depth = l.vstack.len();
                let src = l.ensure_reg(cond.vreg, cond_depth, sync)?;
                // Remaining live stack slots must be canonical on the taken edge.
                l.materialize_all_with_sync(sync)?;
                let op = match ins {
                    Instruction::Ifeq(_) => RegOp::IfEq { src, target: 0 },
                    Instruction::Ifne(_) => RegOp::IfNe { src, target: 0 },
                    Instruction::Iflt(_) => RegOp::IfLt { src, target: 0 },
                    Instruction::Ifge(_) => RegOp::IfGe { src, target: 0 },
                    Instruction::Ifgt(_) => RegOp::IfGt { src, target: 0 },
                    Instruction::Ifle(_) => RegOp::IfLe { src, target: 0 },
                    Instruction::Ifnull(_) => RegOp::IfNull { src, target: 0 },
                    _ => RegOp::IfNonNull { src, target: 0 },
                };
                let op_idx = l.emit_with_sync(op, sync);
                l.patches.push(PendingPatch {
                    op_idx,
                    target_jvm_idx: target_jvm,
                });
                idx += 1;
            }
            Instruction::If_icmpeq(off)
            | Instruction::If_icmpne(off)
            | Instruction::If_icmplt(off)
            | Instruction::If_icmpge(off)
            | Instruction::If_icmpgt(off)
            | Instruction::If_icmple(off)
            | Instruction::If_acmpeq(off)
            | Instruction::If_acmpne(off) => {
                let target_jvm = branch_target_for_offset(method, idx, i32::from(*off))?;
                let sync = l.push_sync(idx);
                let rhs = l.vstack.pop()?;
                let lhs = l.vstack.pop()?;
                let base = l.vstack.len();
                let op = match (ins, lhs.vreg, rhs.vreg) {
                    (Instruction::If_icmpeq(_), VReg::Reg(lr), VReg::ConstI32(imm)) => {
                        RegOp::IfIcmpeqConst {
                            lhs: lr,
                            imm,
                            target: 0,
                        }
                    }
                    (Instruction::If_icmpne(_), VReg::Reg(lr), VReg::ConstI32(imm)) => {
                        RegOp::IfIcmpneConst {
                            lhs: lr,
                            imm,
                            target: 0,
                        }
                    }
                    (Instruction::If_icmplt(_), VReg::Reg(lr), VReg::ConstI32(imm)) => {
                        RegOp::IfIcmpltConst {
                            lhs: lr,
                            imm,
                            target: 0,
                        }
                    }
                    (Instruction::If_icmpge(_), VReg::Reg(lr), VReg::ConstI32(imm)) => {
                        RegOp::IfIcmpgeConst {
                            lhs: lr,
                            imm,
                            target: 0,
                        }
                    }
                    (Instruction::If_icmpgt(_), VReg::Reg(lr), VReg::ConstI32(imm)) => {
                        RegOp::IfIcmpgtConst {
                            lhs: lr,
                            imm,
                            target: 0,
                        }
                    }
                    (Instruction::If_icmple(_), VReg::Reg(lr), VReg::ConstI32(imm)) => {
                        RegOp::IfIcmpleConst {
                            lhs: lr,
                            imm,
                            target: 0,
                        }
                    }
                    _ => {
                        let lr = l.ensure_reg(lhs.vreg, base, sync)?;
                        let rr = l.ensure_reg(rhs.vreg, base + 1, sync)?;
                        match ins {
                            Instruction::If_icmpeq(_) => RegOp::IfIcmpeq {
                                lhs: lr,
                                rhs: rr,
                                target: 0,
                            },
                            Instruction::If_icmpne(_) => RegOp::IfIcmpne {
                                lhs: lr,
                                rhs: rr,
                                target: 0,
                            },
                            Instruction::If_icmplt(_) => RegOp::IfIcmplt {
                                lhs: lr,
                                rhs: rr,
                                target: 0,
                            },
                            Instruction::If_icmpge(_) => RegOp::IfIcmpge {
                                lhs: lr,
                                rhs: rr,
                                target: 0,
                            },
                            Instruction::If_icmpgt(_) => RegOp::IfIcmpgt {
                                lhs: lr,
                                rhs: rr,
                                target: 0,
                            },
                            Instruction::If_icmple(_) => RegOp::IfIcmple {
                                lhs: lr,
                                rhs: rr,
                                target: 0,
                            },
                            Instruction::If_acmpeq(_) => RegOp::IfAcmpeq {
                                lhs: lr,
                                rhs: rr,
                                target: 0,
                            },
                            _ => RegOp::IfAcmpne {
                                lhs: lr,
                                rhs: rr,
                                target: 0,
                            },
                        }
                    }
                };
                l.materialize_all_with_sync(sync)?;
                let op_idx = l.emit_with_sync(op, sync);
                l.patches.push(PendingPatch {
                    op_idx,
                    target_jvm_idx: target_jvm,
                });
                idx += 1;
            }
            Instruction::Tableswitch(ts) => {
                let TableSwitch {
                    default,
                    low,
                    high,
                    offsets,
                } = ts.as_ref();
                let sync = l.push_sync(idx);
                let cond = l.vstack.pop()?;
                let base = l.vstack.len();
                let src = l.ensure_reg(cond.vreg, base, sync)?;
                l.materialize_all_with_sync(sync)?;
                let default_jvm_idx = branch_target_for_offset(method, idx, *default)?;
                let mut target_jvm_indices = Vec::with_capacity(offsets.len());
                for &off in offsets {
                    target_jvm_indices.push(branch_target_for_offset(method, idx, off)?);
                }
                let table_idx = u16::try_from(l.pending_tables.len()).ok()?;
                l.pending_tables.push(PendingTableSwitch {
                    low: *low,
                    high: *high,
                    default_jvm_idx,
                    target_jvm_indices,
                });
                l.emit_with_sync(RegOp::TableSwitch { src, table_idx }, sync);
                idx += 1;
                need_canonical_reset = true;
            }
            Instruction::Lookupswitch(ls) => {
                let LookupSwitch { default, pairs } = ls.as_ref();
                let sync = l.push_sync(idx);
                let cond = l.vstack.pop()?;
                let base = l.vstack.len();
                let src = l.ensure_reg(cond.vreg, base, sync)?;
                l.materialize_all_with_sync(sync)?;
                let default_jvm_idx = branch_target_for_offset(method, idx, *default)?;
                let mut resolved_pairs = Vec::with_capacity(pairs.len());
                for (&key, &off) in pairs {
                    resolved_pairs.push((key, branch_target_for_offset(method, idx, off)?));
                }
                let table_idx = u16::try_from(l.pending_lookups.len()).ok()?;
                l.pending_lookups.push(PendingLookupSwitch {
                    default_jvm_idx,
                    pairs: resolved_pairs,
                });
                l.emit_with_sync(RegOp::LookupSwitch { src, table_idx }, sync);
                idx += 1;
                need_canonical_reset = true;
            }

            // --- Invokes ---
            Instruction::Invokestatic(cp)
            | Instruction::Invokespecial(cp)
            | Instruction::Invokevirtual(cp)
            | Instruction::Invokeinterface(cp, _) => {
                let (kind, has_receiver) = match ins {
                    Instruction::Invokestatic(_) => (InvokeOpKind::Static, false),
                    Instruction::Invokespecial(_) => (InvokeOpKind::Special, true),
                    Instruction::Invokevirtual(_) => (InvokeOpKind::Virtual, true),
                    _ => (InvokeOpKind::Interface, true),
                };
                let (argc, ret_cat) = lookup_method_sig(class_file, *cp, has_receiver)?;
                // Materialize all live stack slots (including call arguments) to canonical regs so
                // cold async fallback or StackOverflowError sees an exact operand stack!
                l.materialize_all(idx)?;
                let sync = l.push_sync(idx);
                let arg_start = u32::try_from(l.call_arg_regs.len()).ok()?;
                let stack_arg_base = l.vstack.len().checked_sub(argc)?;
                for slot in l.vstack.drain(stack_arg_base..) {
                    let VReg::Reg(r) = slot.vreg else {
                        return None;
                    };
                    l.call_arg_regs.push(r);
                }
                let dst = if let Some(cat) = ret_cat {
                    let d = l.stack_reg(l.vstack.len())?;
                    l.vstack.push(VSlot {
                        vreg: VReg::Reg(d),
                        cat,
                    });
                    Some(d)
                } else {
                    None
                };
                let site_idx = u16::try_from(l.call_sites.len()).ok()?;
                l.call_sites.push(RegCallSite {
                    arg_start,
                    arg_len: u16::try_from(argc).ok()?,
                    dst,
                    jvm_idx: u32::try_from(idx).ok()?,
                    profile_idx: site_idx,
                    has_return: ret_cat.is_some(),
                });
                l.emit_with_sync(
                    RegOp::Invoke {
                        kind,
                        cp: *cp,
                        site: site_idx,
                    },
                    sync,
                );
                idx += 1;
            }

            // --- Returns ---
            Instruction::Return => {
                l.emit(RegOp::ReturnVoid, idx);
                idx += 1;
                need_canonical_reset = true;
            }
            Instruction::Ireturn => {
                let sync = l.push_sync(idx);
                let v = l.vstack.pop()?;
                let base = l.vstack.len();
                let src = l.ensure_reg(v.vreg, base, sync)?;
                l.emit_with_sync(RegOp::ReturnVal { src, narrow }, sync);
                idx += 1;
                need_canonical_reset = true;
            }
            Instruction::Lreturn
            | Instruction::Freturn
            | Instruction::Dreturn
            | Instruction::Areturn => {
                let sync = l.push_sync(idx);
                let v = l.vstack.pop()?;
                let base = l.vstack.len();
                let src = l.ensure_reg(v.vreg, base, sync)?;
                l.emit_with_sync(
                    RegOp::ReturnVal {
                        src,
                        narrow: ReturnNarrow::None,
                    },
                    sync,
                );
                idx += 1;
                need_canonical_reset = true;
            }

            // --- Rare/async opcodes delegate cleanly via canonical `Fallback` ---
            Instruction::Invokedynamic(cp) => {
                let (argc, ret_cat) = lookup_method_sig(class_file, *cp, false)?;
                l.materialize_all(idx)?;
                l.emit(
                    RegOp::Fallback {
                        jvm_idx: u32::try_from(idx).ok()?,
                    },
                    idx,
                );
                let new_len = l.vstack.len().checked_sub(argc)?;
                l.vstack.truncate(new_len);
                if let Some(cat) = ret_cat {
                    let d = l.stack_reg(l.vstack.len())?;
                    l.vstack.push(VSlot {
                        vreg: VReg::Reg(d),
                        cat,
                    });
                }
                idx += 1;
            }
            Instruction::Multianewarray(_, dims) => {
                l.materialize_all(idx)?;
                l.emit(
                    RegOp::Fallback {
                        jvm_idx: u32::try_from(idx).ok()?,
                    },
                    idx,
                );
                let new_len = l.vstack.len().checked_sub(usize::from(*dims))?;
                l.vstack.truncate(new_len);
                let d = l.stack_reg(l.vstack.len())?;
                l.vstack.push(VSlot {
                    vreg: VReg::Reg(d),
                    cat: SlotCat::Cat1,
                });
                idx += 1;
            }
            Instruction::Monitorenter | Instruction::Monitorexit => {
                l.materialize_all(idx)?;
                l.emit(
                    RegOp::Fallback {
                        jvm_idx: u32::try_from(idx).ok()?,
                    },
                    idx,
                );
                let _ = l.vstack.pop()?;
                idx += 1;
            }
            Instruction::Athrow => {
                l.materialize_all(idx)?;
                l.emit(
                    RegOp::Fallback {
                        jvm_idx: u32::try_from(idx).ok()?,
                    },
                    idx,
                );
                let _ = l.vstack.pop()?;
                idx += 1;
                need_canonical_reset = true;
            }
            _ => return None,
        }
    }

    // Patch all branch & switch targets from decoded JVM instruction index to lowered `RegOp` PC.
    let resolve_pc = |jvm_idx: usize| -> Option<u32> {
        let &pc = jvm_to_reg_pc.get(jvm_idx)?;
        (pc != u32::MAX).then_some(pc)
    };

    let mut osr_headers: Vec<(u32, u32)> = Vec::new();
    for patch in l.patches {
        let target_pc = resolve_pc(patch.target_jvm_idx)?;
        if (target_pc as usize) <= patch.op_idx
            && cfg
                .entry_cats
                .get(patch.target_jvm_idx)
                .and_then(Option::as_ref)
                .is_some_and(Vec::is_empty)
            && jvm_to_reg_pc.get(patch.target_jvm_idx).copied() == Some(target_pc)
            && let Ok(target_jvm_u32) = u32::try_from(patch.target_jvm_idx)
        {
            osr_headers.push((target_pc, target_jvm_u32));
        }
        let op = l.ops.get_mut(patch.op_idx)?;
        match op {
            RegOp::Goto { target }
            | RegOp::IfEq { target, .. }
            | RegOp::IfNe { target, .. }
            | RegOp::IfLt { target, .. }
            | RegOp::IfGe { target, .. }
            | RegOp::IfGt { target, .. }
            | RegOp::IfLe { target, .. }
            | RegOp::IfNull { target, .. }
            | RegOp::IfNonNull { target, .. }
            | RegOp::IfIcmpeq { target, .. }
            | RegOp::IfIcmpne { target, .. }
            | RegOp::IfIcmplt { target, .. }
            | RegOp::IfIcmpge { target, .. }
            | RegOp::IfIcmpgt { target, .. }
            | RegOp::IfIcmple { target, .. }
            | RegOp::IfAcmpeq { target, .. }
            | RegOp::IfAcmpne { target, .. }
            | RegOp::IfIcmpeqConst { target, .. }
            | RegOp::IfIcmpneConst { target, .. }
            | RegOp::IfIcmpltConst { target, .. }
            | RegOp::IfIcmpgeConst { target, .. }
            | RegOp::IfIcmpgtConst { target, .. }
            | RegOp::IfIcmpleConst { target, .. }
            | RegOp::IincIfIcmplt { target, .. }
            | RegOp::IincIfIcmple { target, .. }
            | RegOp::IincIfIcmpgt { target, .. }
            | RegOp::IincIfIcmpge { target, .. }
            | RegOp::IincIfIcmpne { target, .. }
            | RegOp::IincGoto { target, .. } => {
                *target = target_pc;
            }
            _ => return None,
        }
    }

    let mut table_switches = Vec::with_capacity(l.pending_tables.len());
    for pt in l.pending_tables {
        let default_target = resolve_pc(pt.default_jvm_idx)?;
        let mut targets = Vec::with_capacity(pt.target_jvm_indices.len());
        for t in pt.target_jvm_indices {
            targets.push(resolve_pc(t)?);
        }
        table_switches.push(RegTableSwitch {
            low: pt.low,
            high: pt.high,
            default_target,
            targets: targets.into_boxed_slice(),
        });
    }

    let mut lookup_switches = Vec::with_capacity(l.pending_lookups.len());
    for pl in l.pending_lookups {
        let default_target = resolve_pc(pl.default_jvm_idx)?;
        let mut pairs = Vec::with_capacity(pl.pairs.len());
        for (k, t) in pl.pairs {
            pairs.push((k, resolve_pc(t)?));
        }
        lookup_switches.push(RegLookupSwitch {
            default_target,
            pairs: pairs.into_boxed_slice(),
        });
    }

    osr_headers.sort_unstable();
    osr_headers.dedup_by_key(|entry| entry.0);
    let call_site_count = l.call_sites.len();
    Some(Arc::new(RegProgram {
        ops: l.ops.into_boxed_slice(),
        max_locals: u16::from(max_locals),
        num_regs: u16::from(num_regs),
        param_local_slots,
        has_loop: cfg.has_loop,
        const_i64: l.const_i64.into_boxed_slice(),
        const_f64: l.const_f64.into_boxed_slice(),
        table_switches: table_switches.into_boxed_slice(),
        lookup_switches: lookup_switches.into_boxed_slice(),
        call_sites: l.call_sites.into_boxed_slice(),
        call_arg_regs: l.call_arg_regs.into_boxed_slice(),
        sync_entries: l.sync_entries.into_boxed_slice(),
        sync_slots: l.sync_slots.into_boxed_slice(),
        jvm_to_reg_pc: jvm_to_reg_pc.into_boxed_slice(),
        jvm_entry_sp: jvm_entry_sp.into_boxed_slice(),
        osr_headers: osr_headers.into_boxed_slice(),
        profile: RegProfile::new(call_site_count),
    }))
}
