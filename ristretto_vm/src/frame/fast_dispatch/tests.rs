use super::cold::{
    exec_anewarray, exec_checkcast, exec_cold_op, exec_instanceof, exec_newarray,
    invalid_branch_target, resolve_slow_lookupswitch, resolve_slow_tableswitch,
    try_sync_ldc_cached,
};
use super::{FastDispatchConfig, FastExecCtx, OpsExit, execute_fast_ops};
use crate::Error::{
    InternalError, InvalidLocalVariable, InvalidLocalVariableIndex, InvalidOperand,
    InvalidProgramCounter, InvalidStackValue, OperandStackOverflow, OperandStackUnderflow,
};
use crate::configuration::ConfigurationBuilder;
use crate::flat_fast;
use crate::frame::{Frame, FrameState};
use crate::local_variables::FrameValue;
use crate::thread::ClassRefBundle;
use crate::{Result, VM};
use ristretto_classfile::attributes::{Attribute, Instruction, LookupSwitch, TableSwitch};
use ristretto_classfile::{ClassFile, ConstantPool, MethodAccessFlags};
use ristretto_classloader::{
    Class, FAST_INVALID_TARGET, FastCode, FastOp, FastOpcode, Method, Object, Reference, Value,
};
use ristretto_gc::HeapRef;
use ristretto_types::Thread as _;
use std::sync::{Arc, OnceLock};

fn op_simple(op: FastOpcode) -> FastOp {
    FastOp {
        op,
        aux: 0,
        u16_arg: 0,
        imm: 0,
    }
}

fn op_u16(op: FastOpcode, u16_arg: u16) -> FastOp {
    FastOp {
        op,
        aux: 0,
        u16_arg,
        imm: 0,
    }
}

fn op_imm(op: FastOpcode, imm: i32) -> FastOp {
    FastOp {
        op,
        aux: 0,
        u16_arg: 0,
        imm,
    }
}

fn heap_ref_of(val: &Value) -> HeapRef {
    match FrameValue::from_value(val) {
        FrameValue::Object(href) => href,
        _ => HeapRef::NULL,
    }
}

fn make_synthetic_class(code: Vec<Instruction>) -> Result<(Arc<Class>, Arc<Method>)> {
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class("FastDispatchTest")?;
    let super_class = cp.add_class("java/lang/Object")?;
    let name_index = cp.add_utf8("run")?;
    let descriptor_index = cp.add_utf8("()V")?;
    let code_index = cp.add_utf8("Code")?;
    // Add a few dummy class/field/method entries so alloc/field/method caches have slots 1..=6.
    let obj_cls = cp.add_class("java/lang/Object")?;
    let str_cls = cp.add_class("java/lang/String")?;
    let _int_cls = cp.add_class("java/lang/Integer")?;
    let _arr_cls = cp.add_class("[I")?;
    let _ = (obj_cls, str_cls);
    let class = Class::from(
        None,
        ClassFile {
            constant_pool: cp,
            this_class,
            super_class,
            methods: vec![ristretto_classfile::Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index,
                descriptor_index,
                attributes: vec![Attribute::Code {
                    name_index: code_index,
                    max_stack: 8,
                    max_locals: 8,
                    code,
                    exception_table: Vec::new(),
                    attributes: Vec::new(),
                }],
            }],
            ..Default::default()
        },
    )?;
    let method = class.try_get_method("run", "()V")?;
    Ok((class, method))
}

fn empty_fast_code() -> FastCode {
    FastCode {
        ops: Box::from([]),
        consts64: Box::from([42u64]),
        table_switches: Box::from([]),
        lookup_switches: Box::from([]),
        max_stack: 8,
        max_locals: 8,
        is_boolean_return: false,
        has_wide_params: false,
    }
}

fn build_refs(vm: &VM, class: &Arc<Class>, method: &Arc<Method>, frame: &Frame) -> ClassRefBundle {
    let method_cf = method.class_file();
    ClassRefBundle {
        class_file_ptr: frame.class_file_ptr(),
        method_refs: vm.method_ref_cache().for_class_file(class, method_cf),
        field_refs: vm.field_ref_cache().for_class_file(class, method_cf),
        alloc_refs: vm.alloc_ref_cache().for_class_file(class, method_cf),
        resolved_constants: OnceLock::new(),
    }
}

fn default_cfg() -> FastDispatchConfig {
    FastDispatchConfig {
        allow_inline_calls: false,
        allow_inline_intrinsics: false,
        finalization_enabled: false,
        jit_cold_gate: false,
        promote_hot_to_reg_vm: false,
    }
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "table-driven coverage across all stack opcodes"
)]
async fn test_fast_ops_overflow_and_underflow_guards() -> Result<()> {
    let vm = VM::new(ConfigurationBuilder::default().build()?).await?;
    let thread = vm.primordial_thread().await?;
    let (class, method) = make_synthetic_class(vec![Instruction::Nop, Instruction::Return])?;
    let frame = Frame::new(&Arc::downgrade(&thread), &class, &method);
    let refs = build_refs(&vm, &class, &method, &frame);
    let fast_code = empty_fast_code();
    let ctx = FastExecCtx {
        thread: &thread,
        thread_arc: Some(&thread),
        vm: &vm,
        gc: vm.garbage_collector(),
        frame: &frame,
        fast_code: &fast_code,
        refs: &refs,
        cfg: default_cfg(),
    };

    let mut locals = [
        FrameValue::Int(1),
        FrameValue::Long(2),
        FrameValue::Float(3.0),
        FrameValue::Double(4.0),
        FrameValue::Object(HeapRef::NULL),
    ];

    // Invalid cursor and Wide opcode.
    let mut stack4 = [FrameValue::Int(0); 4];
    let out = execute_fast_ops(
        &[op_simple(FastOpcode::Nop)],
        &mut locals,
        &mut stack4,
        5,
        0,
        4,
        &ctx,
    );
    assert!(matches!(out.exit, OpsExit::Fatal(InvalidProgramCounter(_))));
    let out = execute_fast_ops(
        &[op_simple(FastOpcode::Wide)],
        &mut locals,
        &mut stack4,
        0,
        0,
        4,
        &ctx,
    );
    assert!(matches!(out.exit, OpsExit::Fault(InvalidOperand { .. })));

    // Invalid consts64 slots for PushLong/PushDouble.
    for op in [
        op_u16(FastOpcode::PushLong, 99),
        op_u16(FastOpcode::PushDouble, 99),
    ] {
        let out = execute_fast_ops(&[op], &mut locals, &mut stack4, 0, 0, 4, &ctx);
        assert!(matches!(out.exit, OpsExit::Fault(InternalError(_))));
    }

    // Stack overflow on push/load opcodes (empty stack_slots).
    let push_ops = [
        op_simple(FastOpcode::AconstNull),
        op_imm(FastOpcode::PushInt, 1),
        op_imm(FastOpcode::PushFloat, 0),
        op_u16(FastOpcode::PushLong, 0),
        op_u16(FastOpcode::PushDouble, 0),
        op_u16(FastOpcode::Iload, 0),
        op_u16(FastOpcode::Lload, 1),
        op_u16(FastOpcode::Fload, 2),
        op_u16(FastOpcode::Dload, 3),
        op_u16(FastOpcode::Aload, 4),
    ];
    for op in push_ops {
        let out = execute_fast_ops(&[op], &mut locals, &mut [], 0, 0, 4, &ctx);
        assert!(matches!(out.exit, OpsExit::Fault(OperandStackOverflow)));
    }

    // Pop2, Dup, DupX1, Swap edge cases (overflow & underflow).
    let mut stack2 = [FrameValue::Int(1), FrameValue::Int(2)];
    assert!(matches!(
        execute_fast_ops(
            &[op_simple(FastOpcode::Pop2)],
            &mut locals,
            &mut stack2,
            0,
            1,
            4,
            &ctx
        )
        .exit,
        OpsExit::Fault(OperandStackUnderflow)
    ));
    for op in [FastOpcode::Dup, FastOpcode::DupX1] {
        let out_over = execute_fast_ops(&[op_simple(op)], &mut locals, &mut stack2, 0, 2, 4, &ctx);
        assert!(matches!(
            out_over.exit,
            OpsExit::Fault(OperandStackOverflow)
        ));
        let out_oob = execute_fast_ops(&[op_simple(op)], &mut locals, &mut stack2, 0, 5, 4, &ctx);
        assert!(matches!(out_oob.exit, OpsExit::Fault(OperandStackOverflow)));
    }

    // Underflow pass 1 (sp = 0) and pass 2 (sp = 6 > stack2.len()) across all stack-consuming ops.
    let stack_ops: &[FastOpcode] = &[
        FastOpcode::Istore,
        FastOpcode::Lstore,
        FastOpcode::Fstore,
        FastOpcode::Dstore,
        FastOpcode::Astore,
        FastOpcode::Iaload,
        FastOpcode::Laload,
        FastOpcode::Faload,
        FastOpcode::Daload,
        FastOpcode::Aaload,
        FastOpcode::Baload,
        FastOpcode::Caload,
        FastOpcode::Saload,
        FastOpcode::Iastore,
        FastOpcode::Lastore,
        FastOpcode::Fastore,
        FastOpcode::Dastore,
        FastOpcode::Bastore,
        FastOpcode::Castore,
        FastOpcode::Sastore,
        FastOpcode::Pop,
        FastOpcode::Pop2,
        FastOpcode::Dup,
        FastOpcode::DupX1,
        FastOpcode::Swap,
        FastOpcode::Iadd,
        FastOpcode::Ladd,
        FastOpcode::Fadd,
        FastOpcode::Dadd,
        FastOpcode::Isub,
        FastOpcode::Lsub,
        FastOpcode::Fsub,
        FastOpcode::Dsub,
        FastOpcode::Imul,
        FastOpcode::Lmul,
        FastOpcode::Fmul,
        FastOpcode::Dmul,
        FastOpcode::Idiv,
        FastOpcode::Ldiv,
        FastOpcode::Fdiv,
        FastOpcode::Ddiv,
        FastOpcode::Irem,
        FastOpcode::Lrem,
        FastOpcode::Frem,
        FastOpcode::Drem,
        FastOpcode::Ineg,
        FastOpcode::Lneg,
        FastOpcode::Fneg,
        FastOpcode::Dneg,
        FastOpcode::Ishl,
        FastOpcode::Lshl,
        FastOpcode::Ishr,
        FastOpcode::Lshr,
        FastOpcode::Iushr,
        FastOpcode::Lushr,
        FastOpcode::Iand,
        FastOpcode::Land,
        FastOpcode::Ior,
        FastOpcode::Lor,
        FastOpcode::Ixor,
        FastOpcode::Lxor,
        FastOpcode::I2l,
        FastOpcode::I2f,
        FastOpcode::I2d,
        FastOpcode::L2i,
        FastOpcode::L2f,
        FastOpcode::L2d,
        FastOpcode::F2i,
        FastOpcode::F2l,
        FastOpcode::F2d,
        FastOpcode::D2i,
        FastOpcode::D2l,
        FastOpcode::D2f,
        FastOpcode::I2b,
        FastOpcode::I2c,
        FastOpcode::I2s,
        FastOpcode::Lcmp,
        FastOpcode::Fcmpl,
        FastOpcode::Fcmpg,
        FastOpcode::Dcmpl,
        FastOpcode::Dcmpg,
        FastOpcode::Ifeq,
        FastOpcode::Ifne,
        FastOpcode::Iflt,
        FastOpcode::Ifge,
        FastOpcode::Ifgt,
        FastOpcode::Ifle,
        FastOpcode::IfIcmpeq,
        FastOpcode::IfIcmpne,
        FastOpcode::IfIcmplt,
        FastOpcode::IfIcmpge,
        FastOpcode::IfIcmpgt,
        FastOpcode::IfIcmple,
        FastOpcode::IfAcmpeq,
        FastOpcode::IfAcmpne,
        FastOpcode::Ifnull,
        FastOpcode::Ifnonnull,
        FastOpcode::Tableswitch,
        FastOpcode::Lookupswitch,
        FastOpcode::Ireturn,
        FastOpcode::Lreturn,
        FastOpcode::Freturn,
        FastOpcode::Dreturn,
        FastOpcode::Areturn,
        FastOpcode::Arraylength,
        FastOpcode::Monitorenter,
        FastOpcode::Monitorexit,
    ];
    for &opcode in stack_ops {
        let op = op_simple(opcode);
        let out0 = execute_fast_ops(&[op], &mut locals, &mut stack4, 0, 0, 4, &ctx);
        assert!(matches!(out0.exit, OpsExit::Fault(OperandStackUnderflow)));
        let out_hi = execute_fast_ops(&[op], &mut locals, &mut stack2, 0, 6, 4, &ctx);
        if opcode != FastOpcode::Pop {
            assert!(matches!(out_hi.exit, OpsExit::Fault(_)));
        }
    }
    Ok(())
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "table-driven coverage across local and unary opcodes"
)]
async fn test_fast_ops_local_and_unary_type_mismatch_faults() -> Result<()> {
    let vm = VM::new(ConfigurationBuilder::default().build()?).await?;
    let thread = vm.primordial_thread().await?;
    let (class, method) = make_synthetic_class(vec![Instruction::Return])?;
    let frame = Frame::new(&Arc::downgrade(&thread), &class, &method);
    let refs = build_refs(&vm, &class, &method, &frame);
    let fast_code = empty_fast_code();
    let ctx = FastExecCtx {
        thread: &thread,
        thread_arc: Some(&thread),
        vm: &vm,
        gc: vm.garbage_collector(),
        frame: &frame,
        fast_code: &fast_code,
        refs: &refs,
        cfg: default_cfg(),
    };

    let mut stack = [FrameValue::Int(0); 4];
    // Local load type mismatches + out-of-bounds local indices.
    let mut wrong_locals = [FrameValue::Float(1.0); 2];
    for opcode in [
        FastOpcode::Iload,
        FastOpcode::Lload,
        FastOpcode::Dload,
        FastOpcode::Aload,
        FastOpcode::Iinc,
    ] {
        let out_type = execute_fast_ops(
            &[op_u16(opcode, 0)],
            &mut wrong_locals,
            &mut stack,
            0,
            0,
            4,
            &ctx,
        );
        assert!(matches!(
            out_type.exit,
            OpsExit::Fault(InvalidLocalVariable { .. })
        ));
        let out_oob = execute_fast_ops(
            &[op_u16(opcode, 99)],
            &mut wrong_locals,
            &mut stack,
            0,
            0,
            4,
            &ctx,
        );
        assert!(matches!(
            out_oob.exit,
            OpsExit::Fault(InvalidLocalVariableIndex(99))
        ));
    }
    let mut int_locals = [FrameValue::Int(0); 2];
    assert!(matches!(
        execute_fast_ops(
            &[op_u16(FastOpcode::Fload, 0)],
            &mut int_locals,
            &mut stack,
            0,
            0,
            4,
            &ctx
        )
        .exit,
        OpsExit::Fault(InvalidLocalVariable { .. })
    ));

    // Stores with wrong operand type and with OOB local index.
    let store_cases = [
        (
            FastOpcode::Istore,
            FrameValue::Float(1.0),
            FrameValue::Int(1),
        ),
        (
            FastOpcode::Lstore,
            FrameValue::Float(1.0),
            FrameValue::Long(1),
        ),
        (
            FastOpcode::Fstore,
            FrameValue::Int(1),
            FrameValue::Float(1.0),
        ),
        (
            FastOpcode::Dstore,
            FrameValue::Float(1.0),
            FrameValue::Double(1.0),
        ),
        (
            FastOpcode::Astore,
            FrameValue::Float(1.0),
            FrameValue::Object(HeapRef::NULL),
        ),
    ];
    for (opcode, bad_val, good_val) in store_cases {
        stack[0] = bad_val;
        let out_bad = execute_fast_ops(
            &[op_u16(opcode, 0)],
            &mut int_locals,
            &mut stack,
            0,
            1,
            4,
            &ctx,
        );
        assert!(matches!(out_bad.exit, OpsExit::Fault(_)));
        stack[0] = good_val;
        let out_oob = execute_fast_ops(
            &[op_u16(opcode, 99)],
            &mut int_locals,
            &mut stack,
            0,
            1,
            4,
            &ctx,
        );
        assert!(matches!(
            out_oob.exit,
            OpsExit::Fault(InvalidLocalVariableIndex(99))
        ));
    }

    // Unary / conversion / return / single-operand branch / switch / monitor / arraylength wrong types.
    let expect_non_float: &[FastOpcode] = &[
        FastOpcode::Ineg,
        FastOpcode::Lneg,
        FastOpcode::Dneg,
        FastOpcode::I2l,
        FastOpcode::I2f,
        FastOpcode::I2d,
        FastOpcode::L2i,
        FastOpcode::L2f,
        FastOpcode::L2d,
        FastOpcode::D2i,
        FastOpcode::D2l,
        FastOpcode::D2f,
        FastOpcode::I2b,
        FastOpcode::I2c,
        FastOpcode::I2s,
        FastOpcode::Ifeq,
        FastOpcode::Ifne,
        FastOpcode::Iflt,
        FastOpcode::Ifge,
        FastOpcode::Ifgt,
        FastOpcode::Ifle,
        FastOpcode::Ifnull,
        FastOpcode::Ifnonnull,
        FastOpcode::Tableswitch,
        FastOpcode::Lookupswitch,
        FastOpcode::Ireturn,
        FastOpcode::Lreturn,
        FastOpcode::Dreturn,
        FastOpcode::Areturn,
        FastOpcode::Arraylength,
        FastOpcode::Monitorenter,
        FastOpcode::Monitorexit,
    ];
    for &opcode in expect_non_float {
        stack[0] = FrameValue::Float(1.0);
        let out = execute_fast_ops(
            &[op_simple(opcode)],
            &mut int_locals,
            &mut stack,
            0,
            1,
            4,
            &ctx,
        );
        assert!(matches!(out.exit, OpsExit::Fault(InvalidOperand { .. })));
    }
    for opcode in [
        FastOpcode::Fneg,
        FastOpcode::F2i,
        FastOpcode::F2l,
        FastOpcode::F2d,
        FastOpcode::Freturn,
    ] {
        stack[0] = FrameValue::Int(1);
        let out = execute_fast_ops(
            &[op_simple(opcode)],
            &mut int_locals,
            &mut stack,
            0,
            1,
            4,
            &ctx,
        );
        assert!(matches!(out.exit, OpsExit::Fault(InvalidOperand { .. })));
    }

    // Arraylength NPE + non-array object, and Monitorenter/Monitorexit NPE.
    let obj_cls = thread.class("java/lang/Object").await?;
    let plain_obj = Value::from_object(
        vm.garbage_collector(),
        Object::new_in(vm.garbage_collector(), obj_cls)?,
    );
    for opcode in [
        FastOpcode::Arraylength,
        FastOpcode::Monitorenter,
        FastOpcode::Monitorexit,
    ] {
        stack[0] = FrameValue::Object(HeapRef::NULL);
        let out = execute_fast_ops(
            &[op_simple(opcode)],
            &mut int_locals,
            &mut stack,
            0,
            1,
            4,
            &ctx,
        );
        assert!(matches!(out.exit, OpsExit::Fault(_)));
    }
    stack[0] = FrameValue::Object(heap_ref_of(&plain_obj));
    let out_non_arr = execute_fast_ops(
        &[op_simple(FastOpcode::Arraylength)],
        &mut int_locals,
        &mut stack,
        0,
        1,
        4,
        &ctx,
    );
    assert!(matches!(
        out_non_arr.exit,
        OpsExit::Fault(InvalidStackValue { .. })
    ));
    Ok(())
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "table-driven coverage across binary, shift, and array opcodes"
)]
async fn test_fast_ops_binary_shift_and_array_fault_paths() -> Result<()> {
    let vm = VM::new(ConfigurationBuilder::default().build()?).await?;
    let thread = vm.primordial_thread().await?;
    let (class, method) = make_synthetic_class(vec![Instruction::Return])?;
    let frame = Frame::new(&Arc::downgrade(&thread), &class, &method);
    let refs = build_refs(&vm, &class, &method, &frame);
    let fast_code = empty_fast_code();
    let ctx = FastExecCtx {
        thread: &thread,
        thread_arc: Some(&thread),
        vm: &vm,
        gc: vm.garbage_collector(),
        frame: &frame,
        fast_code: &fast_code,
        refs: &refs,
        cfg: default_cfg(),
    };

    let mut locals = [FrameValue::Int(0); 2];
    let mut stack = [FrameValue::Int(0); 4];

    // Binary ops: test both [bad, good] and [good, bad] to hit both branches of `fault_binary_type`.
    let binary_groups: &[(&[FastOpcode], FrameValue, FrameValue)] = &[
        (
            &[
                FastOpcode::Iadd,
                FastOpcode::Isub,
                FastOpcode::Imul,
                FastOpcode::Idiv,
                FastOpcode::Irem,
                FastOpcode::Ishl,
                FastOpcode::Ishr,
                FastOpcode::Iushr,
                FastOpcode::Iand,
                FastOpcode::Ior,
                FastOpcode::Ixor,
                FastOpcode::IfIcmpeq,
                FastOpcode::IfIcmpne,
                FastOpcode::IfIcmplt,
                FastOpcode::IfIcmpge,
                FastOpcode::IfIcmpgt,
                FastOpcode::IfIcmple,
            ],
            FrameValue::Int(1),
            FrameValue::Float(1.0),
        ),
        (
            &[
                FastOpcode::Ladd,
                FastOpcode::Lsub,
                FastOpcode::Lmul,
                FastOpcode::Ldiv,
                FastOpcode::Lrem,
                FastOpcode::Land,
                FastOpcode::Lor,
                FastOpcode::Lxor,
                FastOpcode::Lcmp,
            ],
            FrameValue::Long(1),
            FrameValue::Int(1),
        ),
        (
            &[
                FastOpcode::Fadd,
                FastOpcode::Fsub,
                FastOpcode::Fmul,
                FastOpcode::Fdiv,
                FastOpcode::Frem,
                FastOpcode::Fcmpl,
                FastOpcode::Fcmpg,
            ],
            FrameValue::Float(1.0),
            FrameValue::Int(1),
        ),
        (
            &[
                FastOpcode::Dadd,
                FastOpcode::Dsub,
                FastOpcode::Dmul,
                FastOpcode::Ddiv,
                FastOpcode::Drem,
                FastOpcode::Dcmpl,
                FastOpcode::Dcmpg,
            ],
            FrameValue::Double(1.0),
            FrameValue::Int(1),
        ),
        (
            &[FastOpcode::IfAcmpeq, FastOpcode::IfAcmpne],
            FrameValue::Object(HeapRef::NULL),
            FrameValue::Int(1),
        ),
    ];
    for &(ops, good, bad) in binary_groups {
        for &opcode in ops {
            stack[0] = bad;
            stack[1] = good;
            assert!(matches!(
                execute_fast_ops(&[op_simple(opcode)], &mut locals, &mut stack, 0, 2, 4, &ctx).exit,
                OpsExit::Fault(InvalidOperand { .. })
            ));
            stack[0] = good;
            stack[1] = bad;
            assert!(matches!(
                execute_fast_ops(&[op_simple(opcode)], &mut locals, &mut stack, 0, 2, 4, &ctx).exit,
                OpsExit::Fault(InvalidOperand { .. })
            ));
        }
    }

    // Long shifts: both branches of `fault_long_shift_type`.
    for opcode in [FastOpcode::Lshl, FastOpcode::Lshr, FastOpcode::Lushr] {
        stack[0] = FrameValue::Int(1);
        stack[1] = FrameValue::Int(1);
        assert!(matches!(
            execute_fast_ops(&[op_simple(opcode)], &mut locals, &mut stack, 0, 2, 4, &ctx).exit,
            OpsExit::Fault(InvalidOperand { .. })
        ));
        stack[0] = FrameValue::Long(1);
        stack[1] = FrameValue::Long(1);
        assert!(matches!(
            execute_fast_ops(&[op_simple(opcode)], &mut locals, &mut stack, 0, 2, 4, &ctx).exit,
            OpsExit::Fault(InvalidOperand { .. })
        ));
    }

    // Array load/store fault helpers: wrong val, wrong index, wrong array, null array, OOB, wrong array kind.
    let gc = vm.garbage_collector();
    let obj_cls = thread.class("java/lang/Object").await?;
    let plain_obj = Value::from_object(gc, Object::new_in(gc, obj_cls.clone())?);
    let int_arr = Value::new_object(gc, Reference::from(vec![1i32]));
    let byte_arr = Value::new_object(gc, Reference::from(vec![1i8]));
    let ref_arr_cls = thread.array_class(&obj_cls, 1).await?;
    let ref_arr = Value::try_new_reference_array_async(gc, &ref_arr_cls, 1).await?;
    let plain_href = heap_ref_of(&plain_obj);

    let load_cases = [
        (FastOpcode::Iaload, heap_ref_of(&int_arr)),
        (FastOpcode::Baload, heap_ref_of(&byte_arr)),
        (FastOpcode::Aaload, heap_ref_of(&ref_arr)),
    ];
    for (opcode, real_arr) in load_cases {
        for (arr_v, idx_v) in [
            (FrameValue::Object(real_arr), FrameValue::Float(1.0)),
            (FrameValue::Int(1), FrameValue::Int(0)),
            (FrameValue::Object(HeapRef::NULL), FrameValue::Int(0)),
            (FrameValue::Object(real_arr), FrameValue::Int(-1)),
            (FrameValue::Object(plain_href), FrameValue::Int(0)),
        ] {
            stack[0] = arr_v;
            stack[1] = idx_v;
            assert!(matches!(
                execute_fast_ops(&[op_simple(opcode)], &mut locals, &mut stack, 0, 2, 4, &ctx).exit,
                OpsExit::Fault(_)
            ));
        }
    }

    let store_cases = [
        (
            FastOpcode::Iastore,
            heap_ref_of(&int_arr),
            FrameValue::Int(7),
            FrameValue::Float(1.0),
        ),
        (
            FastOpcode::Bastore,
            heap_ref_of(&byte_arr),
            FrameValue::Int(7),
            FrameValue::Float(1.0),
        ),
    ];
    for (opcode, real_arr, good_v, bad_v) in store_cases {
        for (arr_v, idx_v, val_v) in [
            (FrameValue::Object(real_arr), FrameValue::Int(0), bad_v),
            (FrameValue::Object(real_arr), FrameValue::Float(1.0), good_v),
            (FrameValue::Int(1), FrameValue::Int(0), good_v),
            (
                FrameValue::Object(HeapRef::NULL),
                FrameValue::Int(0),
                good_v,
            ),
            (FrameValue::Object(real_arr), FrameValue::Int(-1), good_v),
            (FrameValue::Object(plain_href), FrameValue::Int(0), good_v),
        ] {
            stack[0] = arr_v;
            stack[1] = idx_v;
            stack[2] = val_v;
            assert!(matches!(
                execute_fast_ops(&[op_simple(opcode)], &mut locals, &mut stack, 0, 3, 4, &ctx).exit,
                OpsExit::Fault(_)
            ));
        }
    }
    Ok(())
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "exercises branch, switch, alloc, typecheck, and cold opcodes"
)]
async fn test_fast_ops_branches_switches_alloc_typecheck_and_cold_ops() -> Result<()> {
    let vm = VM::new(ConfigurationBuilder::default().build()?).await?;
    let thread = vm.primordial_thread().await?;
    let switch_code = vec![
        Instruction::Goto(50),
        Instruction::Goto_w(500),
        Instruction::Tableswitch(Box::new(TableSwitch {
            default: 99,
            low: 0,
            high: 1,
            offsets: vec![0, 99],
        })),
        Instruction::Lookupswitch(Box::new(LookupSwitch {
            default: 99,
            pairs: [(1, 0), (2, 99)].into_iter().collect(),
        })),
        Instruction::Return,
    ];
    let (class, method) = make_synthetic_class(switch_code)?;
    let frame = Frame::new(&Arc::downgrade(&thread), &class, &method);
    let refs = build_refs(&vm, &class, &method, &frame);
    let fast_code = empty_fast_code();
    let ctx = FastExecCtx {
        thread: &thread,
        thread_arc: Some(&thread),
        vm: &vm,
        gc: vm.garbage_collector(),
        frame: &frame,
        fast_code: &fast_code,
        refs: &refs,
        cfg: default_cfg(),
    };

    let mut locals = [FrameValue::Int(0); 2];
    let mut stack = [FrameValue::Int(0); 4];
    #[expect(
        clippy::cast_possible_wrap,
        reason = "FAST_INVALID_TARGET sentinel fits in imm"
    )]
    let invalid_target = FAST_INVALID_TARGET as i32;

    // Invalid branch targets across all branch opcodes + Goto_w + non-branch cursor fallback.
    let branch_cases: &[(FastOpcode, &[FrameValue])] = &[
        (FastOpcode::Goto, &[]),
        (FastOpcode::Ifeq, &[FrameValue::Int(0)]),
        (FastOpcode::Ifne, &[FrameValue::Int(1)]),
        (FastOpcode::Iflt, &[FrameValue::Int(-1)]),
        (FastOpcode::Ifge, &[FrameValue::Int(0)]),
        (FastOpcode::Ifgt, &[FrameValue::Int(1)]),
        (FastOpcode::Ifle, &[FrameValue::Int(0)]),
        (
            FastOpcode::IfIcmpeq,
            &[FrameValue::Int(1), FrameValue::Int(1)],
        ),
        (
            FastOpcode::IfIcmpne,
            &[FrameValue::Int(1), FrameValue::Int(2)],
        ),
        (
            FastOpcode::IfIcmplt,
            &[FrameValue::Int(1), FrameValue::Int(2)],
        ),
        (
            FastOpcode::IfIcmpge,
            &[FrameValue::Int(2), FrameValue::Int(2)],
        ),
        (
            FastOpcode::IfIcmpgt,
            &[FrameValue::Int(3), FrameValue::Int(2)],
        ),
        (
            FastOpcode::IfIcmple,
            &[FrameValue::Int(2), FrameValue::Int(2)],
        ),
        (
            FastOpcode::IfAcmpeq,
            &[
                FrameValue::Object(HeapRef::NULL),
                FrameValue::Object(HeapRef::NULL),
            ],
        ),
        (FastOpcode::Ifnull, &[FrameValue::Object(HeapRef::NULL)]),
    ];
    for &(opcode, args) in branch_cases {
        for (i, &v) in args.iter().enumerate() {
            if let Some(slot) = stack.get_mut(i) {
                *slot = v;
            }
        }
        let out = execute_fast_ops(
            &[op_imm(opcode, invalid_target)],
            &mut locals,
            &mut stack,
            0,
            args.len(),
            4,
            &ctx,
        );
        assert!(matches!(out.exit, OpsExit::Fault(InvalidProgramCounter(_))));
    }
    assert!(matches!(
        invalid_branch_target(&frame, 1),
        InvalidProgramCounter(_)
    ));
    assert!(matches!(
        invalid_branch_target(&frame, 4),
        InvalidProgramCounter(_)
    ));

    // IfAcmpne & Ifnonnull invalid target with a live non-null object.
    let obj_cls = thread.class("java/lang/Object").await?;
    let obj_val = Value::from_object(
        vm.garbage_collector(),
        Object::new_in(vm.garbage_collector(), obj_cls.clone())?,
    );
    let obj_href = heap_ref_of(&obj_val);
    stack[0] = FrameValue::Object(obj_href);
    stack[1] = FrameValue::Object(HeapRef::NULL);
    assert!(matches!(
        execute_fast_ops(
            &[op_imm(FastOpcode::IfAcmpne, invalid_target)],
            &mut locals,
            &mut stack,
            0,
            2,
            4,
            &ctx
        )
        .exit,
        OpsExit::Fault(InvalidProgramCounter(_))
    ));
    stack[0] = FrameValue::Object(obj_href);
    assert!(matches!(
        execute_fast_ops(
            &[op_imm(FastOpcode::Ifnonnull, invalid_target)],
            &mut locals,
            &mut stack,
            0,
            1,
            4,
            &ctx
        )
        .exit,
        OpsExit::Fault(InvalidProgramCounter(_))
    ));

    // Slow tableswitch & lookupswitch fallback paths (missing instruction, valid hit, invalid offset).
    assert!(resolve_slow_tableswitch(&frame, 0, 0).is_err());
    assert!(resolve_slow_tableswitch(&frame, 2, 0).is_ok());
    assert!(resolve_slow_tableswitch(&frame, 2, 1).is_err());
    assert!(resolve_slow_tableswitch(&frame, 2, 99).is_err());
    assert!(resolve_slow_lookupswitch(&frame, 0, 0).is_err());
    assert!(resolve_slow_lookupswitch(&frame, 3, 1).is_ok());
    assert!(resolve_slow_lookupswitch(&frame, 3, 2).is_err());
    assert!(resolve_slow_lookupswitch(&frame, 3, 99).is_err());
    // Via execute_fast_ops (empty switch table falls back to slow switch resolver).
    stack[0] = FrameValue::Int(0);
    assert!(matches!(
        execute_fast_ops(
            &[op_u16(FastOpcode::Tableswitch, 0)],
            &mut locals,
            &mut stack,
            0,
            1,
            4,
            &ctx
        )
        .exit,
        OpsExit::Fault(InternalError(_))
    ));
    stack[0] = FrameValue::Int(0);
    assert!(matches!(
        execute_fast_ops(
            &[op_u16(FastOpcode::Lookupswitch, 0)],
            &mut locals,
            &mut stack,
            0,
            1,
            4,
            &ctx
        )
        .exit,
        OpsExit::Fault(InternalError(_))
    ));

    // exec_newarray, exec_anewarray, exec_checkcast, exec_instanceof, and exec_cold_op edge cases.
    let mut sp = 0usize;
    assert!(matches!(
        exec_newarray(&ctx, &mut stack, &mut sp, 6),
        Some(OpsExit::Async(_))
    ));
    sp = 1;
    stack[0] = FrameValue::Float(1.0);
    assert!(matches!(
        exec_newarray(&ctx, &mut stack, &mut sp, 6),
        Some(OpsExit::Async(_))
    ));
    stack[0] = FrameValue::Int(-1);
    assert!(matches!(
        exec_newarray(&ctx, &mut stack, &mut sp, 6),
        Some(OpsExit::Fault(_))
    ));

    // Populate alloc_refs entry 1 (ref_array + AnyObject) and entry 2 (PrimitiveArray / ExactClass).
    let ref_arr_cls = thread.array_class(&obj_cls, 1).await?;
    let ref_arr =
        Value::try_new_reference_array_async(vm.garbage_collector(), &ref_arr_cls, 1).await?;
    let arr_tid = flat_fast::header_type_id(heap_ref_of(&ref_arr));
    let cp_idx_1 = class.class_file().this_class;
    let entry = refs
        .alloc_refs
        .get(cp_idx_1)
        .expect("this_class must have an alloc_refs slot");
    entry.set_ref_array((arr_tid, ref_arr_cls));
    entry.set_type_check(flat_fast::CachedTypeCheck::AnyObject);
    let mut sp_a = 0usize;
    assert!(matches!(
        exec_anewarray(&ctx, &mut stack, &mut sp_a, cp_idx_1),
        Some(OpsExit::Async(_))
    ));
    sp_a = 1;
    stack[0] = FrameValue::Float(1.0);
    assert!(matches!(
        exec_anewarray(&ctx, &mut stack, &mut sp_a, cp_idx_1),
        Some(OpsExit::Async(_))
    ));
    stack[0] = FrameValue::Int(-1);
    assert!(matches!(
        exec_anewarray(&ctx, &mut stack, &mut sp_a, cp_idx_1),
        Some(OpsExit::Fault(_))
    ));

    // Checkcast & Instanceof edge paths (empty stack, non-object, AnyObject, ExactClass final/non-final).
    assert!(matches!(
        exec_checkcast(&ctx, &stack, 0, cp_idx_1),
        Some(OpsExit::Async(_))
    ));
    stack[0] = FrameValue::Int(1);
    assert!(matches!(
        exec_checkcast(&ctx, &stack, 1, cp_idx_1),
        Some(OpsExit::Async(_))
    ));
    assert!(matches!(
        exec_instanceof(&ctx, &mut stack, 0, cp_idx_1),
        Some(OpsExit::Async(_))
    ));
    assert!(matches!(
        exec_instanceof(&ctx, &mut stack, 1, cp_idx_1),
        Some(OpsExit::Async(_))
    ));
    stack[0] = FrameValue::Object(obj_href);
    assert!(exec_checkcast(&ctx, &stack, 1, cp_idx_1).is_none());
    assert!(exec_instanceof(&ctx, &mut stack, 1, cp_idx_1).is_none());
    assert!(matches!(stack[0], FrameValue::Int(1)));

    // Uncached field/invoke/multianewarray/aastore async exits + `New` stack overflow.
    if let Some(entry) = refs.alloc_refs.get(cp_idx_1) {
        let obj_tid = flat_fast::header_type_id(obj_href);
        entry.set_instance((obj_tid, 32, 0, obj_cls));
    }
    assert!(matches!(
        execute_fast_ops(
            &[op_u16(FastOpcode::New, cp_idx_1)],
            &mut locals,
            &mut [],
            0,
            0,
            4,
            &ctx
        )
        .exit,
        OpsExit::Fault(OperandStackOverflow) | OpsExit::Async(_)
    ));
    for opcode in [
        FastOpcode::Getstatic,
        FastOpcode::Putstatic,
        FastOpcode::Getfield,
        FastOpcode::Putfield,
        FastOpcode::Invokestatic,
        FastOpcode::Invokespecial,
        FastOpcode::Invokevirtual,
        FastOpcode::Invokeinterface,
        FastOpcode::Invokedynamic,
        FastOpcode::Multianewarray,
        FastOpcode::Aastore,
    ] {
        assert!(matches!(
            execute_fast_ops(&[op_u16(opcode, 0)], &mut locals, &mut stack, 0, 0, 4, &ctx).exit,
            OpsExit::Async(_)
        ));
    }

    // Unexpected cold opcode error.
    let mut state = FrameState::default();
    assert!(exec_cold_op(&frame, &mut state, 0, op_simple(FastOpcode::Nop)).is_err());
    Ok(())
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "covers hot LdcSlow hit/bailout plus cold String/Class try_sync_ldc_cached invalidation guards"
)]
async fn test_ldc_slow_and_try_sync_ldc_cached_bail_on_invalidated_table() -> Result<()> {
    use crate::java_object::JavaObject;
    use ristretto_classfile::JavaString;

    struct LdcTestClass {
        class: Arc<Class>,
        method: Arc<Method>,
        str_cp_idx: u16,
        cold_str_cp_idx: u16,
        cold_cls_cp_idx: u16,
    }

    let (vm, thread) = crate::test::thread().await?;
    let make_ldc_class = |name: &str| -> Result<LdcTestClass> {
        let mut cp = ConstantPool::default();
        let this_class = cp.add_class(name)?;
        let super_class = cp.add_class("java/lang/Object")?;
        let name_index = cp.add_utf8("run")?;
        let descriptor_index = cp.add_utf8("()V")?;
        let code_index = cp.add_utf8("Code")?;
        let str_cp_idx = cp.add_string("fast_dispatch_ldc_invalidation_hot")?;
        let cold_str_cp_idx = cp.add_string("fast_dispatch_ldc_invalidation_cold")?;
        let cold_cls_cp_idx = cp.add_class("java/lang/String")?;
        let class = Class::from(
            None,
            ClassFile {
                constant_pool: cp,
                this_class,
                super_class,
                methods: vec![ristretto_classfile::Method {
                    access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                    name_index,
                    descriptor_index,
                    attributes: vec![Attribute::Code {
                        name_index: code_index,
                        max_stack: 8,
                        max_locals: 8,
                        code: vec![Instruction::Nop, Instruction::Return],
                        exception_table: Vec::new(),
                        attributes: Vec::new(),
                    }],
                }],
                ..Default::default()
            },
        )?;
        let method = class.try_get_method("run", "()V")?;
        Ok(LdcTestClass {
            class,
            method,
            str_cp_idx,
            cold_str_cp_idx,
            cold_cls_cp_idx,
        })
    };

    let LdcTestClass {
        class,
        method,
        str_cp_idx,
        cold_str_cp_idx,
        cold_cls_cp_idx,
    } = make_ldc_class("LdcInvalidationTest")?;
    let frame = Frame::new(&Arc::downgrade(&thread), &class, &method);
    let refs = build_refs(&vm, &class, &method, &frame);
    let fast_code = empty_fast_code();

    // Intern both strings and ensure `java/lang/String`'s Class mirror is registered so synchronous
    // cold lookups succeed on a valid table.
    let hot_str = vm
        .string_pool()
        .intern_java_str(
            &thread,
            &JavaString::from("fast_dispatch_ldc_invalidation_hot"),
        )
        .await?;
    let _cold_str = vm
        .string_pool()
        .intern_java_str(
            &thread,
            &JavaString::from("fast_dispatch_ldc_invalidation_cold"),
        )
        .await?;
    let str_class = thread.class("java/lang/String").await?;
    let _mirror = str_class.to_object(&thread).await?;

    let make_state = || {
        let mut s = FrameState {
            locals: crate::local_variables::LocalVariables::with_max_size(8),
            stack: crate::operand_stack::OperandStack::with_max_size(8),
        };
        let _ = s.unpin_for_sync(vm.garbage_collector());
        s
    };

    // Baseline: on a separate valid class, cold String & Class resolution succeeds via `try_sync_ldc_cached`.
    let LdcTestClass {
        class: live_class,
        method: live_method,
        cold_str_cp_idx: live_cold_str,
        cold_cls_cp_idx: live_cold_cls,
        ..
    } = make_ldc_class("LdcLiveBaselineTest")?;
    let live_frame = Frame::new(&Arc::downgrade(&thread), &live_class, &live_method);
    let live_refs = build_refs(&vm, &live_class, &live_method, &live_frame);
    let mut live_state = make_state();
    live_frame.set_instruction_index(0);
    assert!(try_sync_ldc_cached(
        &vm,
        &live_frame,
        &live_refs,
        &mut live_state,
        0,
        live_cold_str
    )?);
    assert_eq!(live_state.stack.sp(), 1);
    assert!(try_sync_ldc_cached(
        &vm,
        &live_frame,
        &live_refs,
        &mut live_state,
        1,
        live_cold_cls
    )?);
    assert_eq!(live_state.stack.sp(), 2);

    // Initialize `refs.resolved_constants` on `class` and populate only `str_cp_idx`.
    let table = vm
        .resolved_constants
        .for_class_file(&class, method.class_file());
    let _ = table
        .get(str_cp_idx)
        .expect("resolved_constants slot for hot string")
        .get_or_init(|| {
            Box::new(Ok(ristretto_classloader::ClassHeapValue::from_value(
                false,
                hot_str.clone(),
            )))
        });
    let _ = refs.resolved_constants.set(table.clone());

    let ctx = FastExecCtx {
        thread: &thread,
        thread_arc: Some(&thread),
        vm: &vm,
        gc: vm.garbage_collector(),
        frame: &frame,
        fast_code: &fast_code,
        refs: &refs,
        cfg: default_cfg(),
    };
    let ldc_hot_op = FastOp {
        op: FastOpcode::LdcSlow,
        aux: 1,
        u16_arg: str_cp_idx,
        imm: 0,
    };

    // Valid table: `LdcSlow` hits directly in `execute_fast_ops`.
    let mut locals = [FrameValue::Int(0); 2];
    let mut stack = [FrameValue::Int(0); 4];
    let hit = execute_fast_ops(&[ldc_hot_op], &mut locals, &mut stack, 0, 0, 1, &ctx);
    assert!(matches!(hit.exit, OpsExit::SliceDone));
    assert_eq!(hit.sp, 1);
    assert_eq!(hit.cursor, 1);

    // Valid table: `try_sync_ldc_cached` also hits on the cached entry.
    let mut state = make_state();
    frame.set_instruction_index(0);
    assert!(try_sync_ldc_cached(
        &vm, &frame, &refs, &mut state, 0, str_cp_idx
    )?);
    assert_eq!(state.stack.sp(), 1);
    assert_eq!(frame.instruction_index_raw(), 1);

    // Invalidate `table` (simulating concurrent Full GC class unloading).
    table.invalidate();

    // 1. Hot `LdcSlow` must NOT serve the stale cached entry; it must bail out to `ColdOp`.
    let mut stale_stack = [FrameValue::Int(0); 4];
    let miss = execute_fast_ops(&[ldc_hot_op], &mut locals, &mut stale_stack, 0, 0, 1, &ctx);
    assert!(matches!(miss.exit, OpsExit::ColdOp(op) if op == ldc_hot_op));
    assert_eq!(miss.sp, 0);
    assert_eq!(miss.cursor, 0);

    // 2. `try_sync_ldc_cached` on the invalidated populated entry must return `Ok(false)` without
    //    mutating `state.stack` or advancing `frame`.
    let mut state_populated = make_state();
    frame.set_instruction_index(0);
    assert!(!try_sync_ldc_cached(
        &vm,
        &frame,
        &refs,
        &mut state_populated,
        0,
        str_cp_idx
    )?);
    assert_eq!(state_populated.stack.sp(), 0);
    assert_eq!(frame.instruction_index_raw(), 0);

    // 3. Cold `Constant::String` and `Constant::Class` misses against both an already-initialized
    //    `refs.resolved_constants` and an uninitialized `ClassRefBundle` fetching the invalidated
    //    table from `vm.resolved_constants` must return `Ok(false)` without mutating stack or
    //    inserting into the detached invalidated table.
    let refs_uninit = build_refs(&vm, &class, &method, &frame);
    for bundle in [&refs, &refs_uninit] {
        let mut state_cold = make_state();
        frame.set_instruction_index(0);
        assert!(!try_sync_ldc_cached(
            &vm,
            &frame,
            bundle,
            &mut state_cold,
            0,
            cold_str_cp_idx
        )?);
        assert_eq!(state_cold.stack.sp(), 0);
        assert_eq!(frame.instruction_index_raw(), 0);
        assert!(
            table
                .get(cold_str_cp_idx)
                .expect("cold string slot")
                .get()
                .is_none(),
            "must not insert resolved String into detached invalidated table"
        );

        assert!(!try_sync_ldc_cached(
            &vm,
            &frame,
            bundle,
            &mut state_cold,
            0,
            cold_cls_cp_idx
        )?);
        assert_eq!(state_cold.stack.sp(), 0);
        assert_eq!(frame.instruction_index_raw(), 0);
        assert!(
            table
                .get(cold_cls_cp_idx)
                .expect("cold class slot")
                .get()
                .is_none(),
            "must not insert resolved Class mirror into detached invalidated table"
        );
    }

    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "covers array faults, cold ops, and invoke error paths"
)]
#[tokio::test]
async fn exec_array_faults_cold_ops_and_invoke_error_paths() -> Result<()> {
    let config = ConfigurationBuilder::new().interpreted(true).build()?;
    let vm = VM::new(config).await?;
    let thread = crate::Thread::new(&Arc::downgrade(&vm), 3);
    let gc = vm.garbage_collector();
    let code = vec![
        Instruction::Nop,
        Instruction::Nop,
        Instruction::Nop,
        Instruction::Nop,
        Instruction::Return,
    ];
    let (class, method) = make_synthetic_class(code)?;
    let frame = Frame::new(&Arc::downgrade(&thread), &class, &method);
    let fast_code = empty_fast_code();
    let refs = build_refs(&vm, &class, &method, &frame);
    let ctx = FastExecCtx {
        thread: &thread,
        thread_arc: Some(&thread),
        vm: &vm,
        gc,
        frame: &frame,
        fast_code: &fast_code,
        refs: &refs,
        cfg: FastDispatchConfig {
            allow_inline_calls: true,
            allow_inline_intrinsics: true,
            finalization_enabled: false,
            jit_cold_gate: false,
            promote_hot_to_reg_vm: false,
        },
    };
    let mut locals = [FrameValue::Int(0); 8];

    // 1. All array load/store fault branches (null receiver & underflow).
    let load_ops = [
        FastOpcode::Iaload,
        FastOpcode::Laload,
        FastOpcode::Faload,
        FastOpcode::Daload,
        FastOpcode::Aaload,
        FastOpcode::Baload,
        FastOpcode::Caload,
        FastOpcode::Saload,
    ];
    for op in load_ops {
        let mut stack = [
            FrameValue::Object(HeapRef::NULL),
            FrameValue::Int(0),
            FrameValue::Int(0),
            FrameValue::Int(0),
        ];
        let out = execute_fast_ops(&[op_simple(op)], &mut locals, &mut stack, 0, 2, 1, &ctx);
        assert!(matches!(out.exit, OpsExit::Fault(_)));
        let under = execute_fast_ops(&[op_simple(op)], &mut locals, &mut stack, 0, 1, 1, &ctx);
        assert!(matches!(under.exit, OpsExit::Fault(OperandStackUnderflow)));
    }
    let store_ops = [
        (FastOpcode::Iastore, FrameValue::Int(1)),
        (FastOpcode::Lastore, FrameValue::Long(1)),
        (FastOpcode::Fastore, FrameValue::Float(1.0)),
        (FastOpcode::Dastore, FrameValue::Double(1.0)),
        (FastOpcode::Bastore, FrameValue::Int(1)),
        (FastOpcode::Castore, FrameValue::Int(1)),
        (FastOpcode::Sastore, FrameValue::Int(1)),
        (FastOpcode::Aastore, FrameValue::Object(HeapRef::NULL)),
    ];
    for (op, val) in store_ops {
        let mut stack = [
            FrameValue::Object(HeapRef::NULL),
            FrameValue::Int(0),
            val,
            FrameValue::Int(0),
        ];
        let out = execute_fast_ops(&[op_simple(op)], &mut locals, &mut stack, 0, 3, 1, &ctx);
        assert!(matches!(out.exit, OpsExit::Fault(_)));
        let under = execute_fast_ops(&[op_simple(op)], &mut locals, &mut stack, 0, 2, 1, &ctx);
        if op == FastOpcode::Aastore {
            assert!(matches!(under.exit, OpsExit::Async(Instruction::Aastore)));
        } else {
            assert!(matches!(under.exit, OpsExit::Fault(OperandStackUnderflow)));
        }
    }

    // Aastore out-of-bounds and subtype slow path
    let obj_cls = thread.class("java/lang/Object").await?;
    let str_arr_cls = thread.class("[Ljava/lang/String;").await?;
    let str_arr = Value::try_new_reference_array_async(gc, &str_arr_cls, 1).await?;
    let obj_inst =
        Value::try_from_object_async(gc, Object::new_in_async(gc, obj_cls).await?).await?;
    let mut aastore_stack = [
        FrameValue::Object(heap_ref_of(&str_arr)),
        FrameValue::Int(5),
        FrameValue::Object(HeapRef::NULL),
    ];
    let oob = execute_fast_ops(
        &[op_simple(FastOpcode::Aastore)],
        &mut locals,
        &mut aastore_stack,
        0,
        3,
        1,
        &ctx,
    );
    assert!(matches!(oob.exit, OpsExit::Fault(_)));
    let mut slow_stack = [
        FrameValue::Object(heap_ref_of(&str_arr)),
        FrameValue::Int(0),
        FrameValue::Object(heap_ref_of(&obj_inst)),
    ];
    let slow = execute_fast_ops(
        &[op_simple(FastOpcode::Aastore)],
        &mut locals,
        &mut slow_stack,
        0,
        3,
        1,
        &ctx,
    );
    assert!(matches!(slow.exit, OpsExit::Async(Instruction::Aastore)));

    // 2. Swap, MonitorEnter/MonitorExit wrong type, Getfield/Putfield wrong receiver
    let mut swap_stack = [FrameValue::Int(10), FrameValue::Int(20)];
    let sw = execute_fast_ops(
        &[op_simple(FastOpcode::Swap)],
        &mut locals,
        &mut swap_stack,
        0,
        2,
        1,
        &ctx,
    );
    assert!(matches!(sw.exit, OpsExit::SliceDone));
    assert!(matches!(swap_stack.first(), Some(FrameValue::Int(20))));

    let mut mon_stack = [FrameValue::Int(1)];
    let me = execute_fast_ops(
        &[op_simple(FastOpcode::Monitorenter)],
        &mut locals,
        &mut mon_stack,
        0,
        1,
        1,
        &ctx,
    );
    assert!(matches!(me.exit, OpsExit::Fault(_)));
    let mx = execute_fast_ops(
        &[op_simple(FastOpcode::Monitorexit)],
        &mut locals,
        &mut mon_stack,
        0,
        1,
        1,
        &ctx,
    );
    assert!(matches!(mx.exit, OpsExit::Fault(_)));

    // 3. exec_cold_op covering DupX2, Dup2, Dup2X1, Dup2X2, Jsr, Jsr_w, Ret, Athrow, LdcSlow, Ldc2Slow, unexpected
    let mut state = FrameState {
        locals: crate::LocalVariables::with_max_size(8),
        stack: crate::OperandStack::with_max_size(8),
    };
    state.stack.push_int(1)?;
    state.stack.push_int(2)?;
    state.stack.push_int(3)?;
    assert!(exec_cold_op(&frame, &mut state, 0, op_simple(FastOpcode::DupX2))?.is_none());
    state.stack.clear();
    state.stack.push_int(1)?;
    state.stack.push_int(2)?;
    assert!(exec_cold_op(&frame, &mut state, 0, op_simple(FastOpcode::Dup2))?.is_none());
    state.stack.clear();
    state.stack.push_int(1)?;
    state.stack.push_int(2)?;
    state.stack.push_int(3)?;
    assert!(exec_cold_op(&frame, &mut state, 0, op_simple(FastOpcode::Dup2X1))?.is_none());
    state.stack.clear();
    for v in 1..=4 {
        state.stack.push_int(v)?;
    }
    assert!(exec_cold_op(&frame, &mut state, 0, op_simple(FastOpcode::Dup2X2))?.is_none());

    // Jsr (aux=3) and Jsr_w (aux=5) and Ret
    state.stack.clear();
    let jsr_op = FastOp {
        op: FastOpcode::Jsr,
        aux: 3,
        u16_arg: 0,
        imm: 1,
    };
    assert!(exec_cold_op(&frame, &mut state, 0, jsr_op)?.is_none());
    let wide_jsr_op = FastOp {
        op: FastOpcode::Jsr,
        aux: 5,
        u16_arg: 0,
        imm: 2,
    };
    assert!(exec_cold_op(&frame, &mut state, 0, wide_jsr_op)?.is_none());
    state.locals.set_int(0, 1)?;
    assert!(exec_cold_op(&frame, &mut state, 0, op_u16(FastOpcode::Ret, 0))?.is_none());
    state.locals.set_int(0, 999)?;
    assert!(exec_cold_op(&frame, &mut state, 0, op_u16(FastOpcode::Ret, 0)).is_err());

    // Athrow (null) and unexpected cold op
    state.stack.clear();
    state.stack.push(Value::Object(None))?;
    assert!(exec_cold_op(&frame, &mut state, 0, op_simple(FastOpcode::Athrow)).is_err());
    assert!(exec_cold_op(&frame, &mut state, 0, op_simple(FastOpcode::Nop)).is_err());

    // LdcSlow (invalid/async/u8/u16) and Ldc2Slow
    let mut cp2 = ConstantPool::default();
    let tc2 = cp2.add_class("ColdLdcTest")?;
    let sc2 = cp2.add_class("java/lang/Object")?;
    let int_c = cp2.add_integer(123)?;
    let long_c = cp2.add_long(456)?;
    let str_c = cp2.add_string("cold")?;
    let n2 = cp2.add_utf8("m")?;
    let d2 = cp2.add_utf8("()V")?;
    let c2 = cp2.add_utf8("Code")?;
    let cls2 = Class::from(
        None,
        ClassFile {
            constant_pool: cp2,
            this_class: tc2,
            super_class: sc2,
            methods: vec![ristretto_classfile::Method {
                access_flags: MethodAccessFlags::PUBLIC,
                name_index: n2,
                descriptor_index: d2,
                attributes: vec![Attribute::Code {
                    name_index: c2,
                    max_stack: 8,
                    max_locals: 2,
                    code: vec![Instruction::Return],
                    exception_table: Vec::new(),
                    attributes: Vec::new(),
                }],
            }],
            ..Default::default()
        },
    )?;
    let m2 = cls2.try_get_method("m", "()V")?;
    let f2 = Frame::new(&Arc::downgrade(&thread), &cls2, &m2);
    state.stack.clear();
    assert!(exec_cold_op(&f2, &mut state, 0, op_u16(FastOpcode::LdcSlow, int_c))?.is_none());
    assert!(exec_cold_op(&f2, &mut state, 0, op_u16(FastOpcode::LdcSlow, str_c))?.is_some());
    assert!(exec_cold_op(&f2, &mut state, 0, op_u16(FastOpcode::LdcSlow, 300)).is_err());
    assert!(exec_cold_op(&f2, &mut state, 0, op_u16(FastOpcode::Ldc2Slow, long_c))?.is_none());
    assert!(exec_cold_op(&f2, &mut state, 0, op_u16(FastOpcode::Ldc2Slow, 300)).is_err());

    // 4. exec_invoke_op invalidated method_refs path
    refs.method_refs.invalidate();
    let mut inv_stack = [FrameValue::Object(HeapRef::NULL); 2];
    for inv_op in [
        FastOpcode::Invokestatic,
        FastOpcode::Invokespecial,
        FastOpcode::Invokevirtual,
        FastOpcode::Invokeinterface,
    ] {
        let out = execute_fast_ops(
            &[op_u16(inv_op, 1)],
            &mut locals,
            &mut inv_stack,
            0,
            1,
            1,
            &ctx,
        );
        assert!(matches!(out.exit, OpsExit::Async(_)));
    }

    Ok(())
}

#[tokio::test]
async fn test_interpreted_hot_loop_promotes_to_reg_vm() -> Result<()> {
    let vm = VM::new(ConfigurationBuilder::default().interpreted(true).build()?).await?;
    let thread = vm.primordial_thread().await?;

    // Build a simple hot loop `int sum = 0; for (int i = 0; i < 3000; i++) sum += i; return sum;`
    // so post-bootstrap `-Xint` mode promotes from `fast_dispatch` into `reg_vm`.
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class("HotInterpretedLoop")?;
    let super_class = cp.add_class("java/lang/Object")?;
    let name_index = cp.add_utf8("sum")?;
    let descriptor_index = cp.add_utf8("(I)I")?;
    let code_index = cp.add_utf8("Code")?;
    let class = Class::from(
        None,
        ClassFile {
            constant_pool: cp,
            this_class,
            super_class,
            methods: vec![ristretto_classfile::Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index,
                descriptor_index,
                attributes: vec![Attribute::Code {
                    name_index: code_index,
                    max_stack: 4,
                    max_locals: 3,
                    code: vec![
                        // local 0 = n, local 1 = sum, local 2 = i
                        Instruction::Iconst_0,
                        Instruction::Istore_1,
                        Instruction::Iconst_0,
                        Instruction::Istore_2,
                        // loop header (bci 4):
                        Instruction::Iload_2,
                        Instruction::Iload_0,
                        Instruction::If_icmpge(13), // bci 6 -> bci 19
                        Instruction::Iload_1,
                        Instruction::Iload_2,
                        Instruction::Iadd,
                        Instruction::Istore_1,
                        Instruction::Iinc(2, 1),
                        Instruction::Goto(-12), // bci 16 -> bci 4
                        // exit (bci 19):
                        Instruction::Iload_1,
                        Instruction::Ireturn,
                    ],
                    exception_table: Vec::new(),
                    attributes: Vec::new(),
                }],
            }],
            ..Default::default()
        },
    )?;
    let method = class.try_get_method("sum", "(I)I")?;
    let result = thread
        .execute(&class, &method, &[Value::Int(3_000)])
        .await?;
    assert_eq!(result, Some(Value::Int(3_000 * 2_999 / 2)));
    assert!(
        vm.reg_vm_cache().contains_method(&method),
        "hot interpreted loop should promote into reg_vm_cache"
    );
    Ok(())
}
