//! CFG stack-category fixpoint verification and bytecode metadata helpers for the Register-VM
//! lowerer.

use super::super::ir::ReturnNarrow;
use ristretto_classfile::attributes::{ArrayType, Instruction, LookupSwitch, TableSwitch};
use ristretto_classfile::{BaseType, ClassFile, Constant, FieldType};
use ristretto_classloader::Method;
use std::collections::VecDeque;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SlotCat {
    Cat1,
    Cat2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum VReg {
    Reg(u8),
    ConstI32(i32),
}

#[derive(Clone, Copy, Debug)]
pub(super) struct VSlot {
    pub(super) vreg: VReg,
    pub(super) cat: SlotCat,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct PendingPatch {
    pub(super) op_idx: usize,
    pub(super) target_jvm_idx: usize,
}

pub(super) struct PendingTableSwitch {
    pub(super) low: i32,
    pub(super) high: i32,
    pub(super) default_jvm_idx: usize,
    pub(super) target_jvm_indices: Vec<usize>,
}

pub(super) struct PendingLookupSwitch {
    pub(super) default_jvm_idx: usize,
    pub(super) pairs: Vec<(i32, usize)>,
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

pub(super) fn lookup_field_cat(class_file: &ClassFile<'_>, cp_idx: u16) -> Option<SlotCat> {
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

pub(super) fn lookup_method_sig(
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

pub(super) fn lookup_method_return_kind(
    class_file: &ClassFile<'_>,
    cp_idx: u16,
) -> Option<super::super::ir::RegReturnKind> {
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
    let desc_s = desc.to_str_lossy();
    let (_, ret) = desc_s.rsplit_once(')')?;
    match ret.as_bytes().first()? {
        b'V' => Some(super::super::ir::RegReturnKind::Void),
        b'Z' | b'B' | b'C' | b'S' | b'I' => Some(super::super::ir::RegReturnKind::Int),
        b'J' => Some(super::super::ir::RegReturnKind::Long),
        b'F' => Some(super::super::ir::RegReturnKind::Float),
        b'D' => Some(super::super::ir::RegReturnKind::Double),
        b'L' | b'[' => Some(super::super::ir::RegReturnKind::Object),
        _ => None,
    }
}

pub(super) fn array_type_code(array_type: &ArrayType) -> u8 {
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

pub(super) fn return_narrow_for(method: &Method) -> ReturnNarrow {
    match method.return_type() {
        Some(FieldType::Base(BaseType::Boolean)) => ReturnNarrow::Boolean,
        Some(FieldType::Base(BaseType::Byte)) => ReturnNarrow::Byte,
        Some(FieldType::Base(BaseType::Char)) => ReturnNarrow::Char,
        Some(FieldType::Base(BaseType::Short)) => ReturnNarrow::Short,
        _ => ReturnNarrow::None,
    }
}

pub(super) fn branch_target_for_offset(
    method: &Method,
    idx: usize,
    rel_offset: i32,
) -> Option<usize> {
    let cur_off = method.instruction_offset(idx)?;
    let target_off = usize::try_from(i64::try_from(cur_off).ok()? + i64::from(rel_offset)).ok()?;
    method.instruction_index(target_off)
}

pub(super) struct CfgAnalysis {
    pub(super) entry_cats: Vec<Option<Vec<SlotCat>>>,
    pub(super) is_leader: Vec<bool>,
    pub(super) has_loop: bool,
}

#[expect(
    clippy::too_many_lines,
    reason = "CFG stack-category fixpoint covers every JVM instruction variant"
)]
pub(super) fn analyze_cfg(class_file: &ClassFile<'_>, method: &Method) -> Option<CfgAnalysis> {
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

pub(super) fn local_load_info(ins: &Instruction) -> Option<(u16, SlotCat)> {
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

pub(super) fn iload_local(ins: &Instruction) -> Option<u8> {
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

pub(super) fn local_store_index(ins: &Instruction) -> Option<u8> {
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

pub(super) fn compute_param_local_slots(method: &Method) -> Option<Box<[u8]>> {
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
