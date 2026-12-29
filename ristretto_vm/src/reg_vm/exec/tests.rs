use super::super::RegWindow;
use super::super::ir::{CallSiteProfile, ReturnNarrow};
use super::support::{
    array_type_from_code, dcmp, expect_double, expect_float, expect_int, expect_long, expect_obj,
    fcmp, frame_value_kind, narrow_int,
};
use crate::Result;
use crate::local_variables::FrameValue;
#[cfg(not(target_family = "wasm"))]
use crate::{Thread, VM};
use ristretto_classfile::BaseType;
#[cfg(not(target_family = "wasm"))]
use ristretto_classfile::MethodAccessFlags;
#[cfg(not(target_family = "wasm"))]
use ristretto_classfile::attributes::Instruction;
use ristretto_classloader::GcObject;
#[cfg(not(target_family = "wasm"))]
use ristretto_classloader::{Class, Method};
use ristretto_gc::{GarbageCollector, HeapRef};
#[cfg(not(target_family = "wasm"))]
use std::sync::Arc;
use std::sync::atomic::Ordering;

#[cfg(not(target_family = "wasm"))]
fn make_static_class(
    class_name: &str,
    descriptor: &str,
    max_stack: u16,
    max_locals: u16,
    code: Vec<Instruction>,
) -> Result<(Arc<Class>, Arc<Method>)> {
    use ristretto_classfile::attributes::Attribute;
    use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool};

    let mut cp = ConstantPool::default();
    let this_class = cp.add_class(class_name)?;
    let super_class = cp.add_class("java/lang/Object")?;
    let name_index = cp.add_utf8("run")?;
    let descriptor_index = cp.add_utf8(descriptor)?;
    let code_index = cp.add_utf8("Code")?;
    let class = Class::from(
        None,
        ClassFile {
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            constant_pool: cp,
            this_class,
            super_class,
            methods: vec![ristretto_classfile::Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index,
                descriptor_index,
                attributes: vec![Attribute::Code {
                    name_index: code_index,
                    max_stack,
                    max_locals,
                    code,
                    exception_table: Vec::new(),
                    attributes: Vec::new(),
                }],
            }],
            ..Default::default()
        },
    )?;
    let method = class.try_get_method("run", descriptor)?;
    Ok((class, method))
}

#[cfg(not(target_family = "wasm"))]
async fn run_reg(
    thread: &Arc<Thread>,
    class_name: &str,
    descriptor: &str,
    max_stack: u16,
    max_locals: u16,
    code: Vec<Instruction>,
    args: &[ristretto_classloader::Value],
) -> Result<Option<ristretto_classloader::Value>> {
    let (class, method) = make_static_class(class_name, descriptor, max_stack, max_locals, code)?;
    thread.execute(&class, &method, args).await
}

#[test]
fn reg_vm_helpers_profiles_and_root_visiting() -> Result<()> {
    assert_eq!(frame_value_kind(FrameValue::Unused), "unused");
    assert_eq!(frame_value_kind(FrameValue::Int(1)), "int");
    assert_eq!(frame_value_kind(FrameValue::Long(2)), "long");
    assert_eq!(frame_value_kind(FrameValue::Float(3.0)), "float");
    assert_eq!(frame_value_kind(FrameValue::Double(4.0)), "double");
    assert_eq!(
        frame_value_kind(FrameValue::Object(HeapRef::NULL)),
        "reference"
    );

    assert_eq!(expect_int(FrameValue::Int(7))?, 7);
    assert!(expect_int(FrameValue::Long(7)).is_err());
    assert_eq!(expect_long(FrameValue::Long(8))?, 8);
    assert!(expect_long(FrameValue::Int(8)).is_err());
    assert_eq!(expect_float(FrameValue::Float(1.5))?, 1.5);
    assert!(expect_float(FrameValue::Int(1)).is_err());
    assert_eq!(expect_double(FrameValue::Double(2.5))?, 2.5);
    assert!(expect_double(FrameValue::Float(2.5)).is_err());
    assert_eq!(
        expect_obj(FrameValue::Object(HeapRef::NULL))?,
        HeapRef::NULL
    );
    assert!(expect_obj(FrameValue::Unused).is_err());

    assert_eq!(narrow_int(0x1_00FF, ReturnNarrow::None), 0x1_00FF);
    assert_eq!(narrow_int(3, ReturnNarrow::Boolean), 1);
    assert_eq!(narrow_int(0x1FF, ReturnNarrow::Byte), -1);
    assert_eq!(narrow_int(-1, ReturnNarrow::Char), 0xFFFF);
    assert_eq!(narrow_int(0x1_FFFF, ReturnNarrow::Short), -1);

    assert_eq!(array_type_from_code(4), Some(BaseType::Boolean));
    assert_eq!(array_type_from_code(5), Some(BaseType::Char));
    assert_eq!(array_type_from_code(6), Some(BaseType::Float));
    assert_eq!(array_type_from_code(7), Some(BaseType::Double));
    assert_eq!(array_type_from_code(8), Some(BaseType::Byte));
    assert_eq!(array_type_from_code(9), Some(BaseType::Short));
    assert_eq!(array_type_from_code(10), Some(BaseType::Int));
    assert_eq!(array_type_from_code(11), Some(BaseType::Long));
    assert_eq!(array_type_from_code(0), None);
    assert_eq!(array_type_from_code(99), None);

    assert_eq!(fcmp(1.0, 2.0, 1), -1);
    assert_eq!(fcmp(2.0, 1.0, -1), 1);
    assert_eq!(fcmp(1.0, 1.0, 1), 0);
    assert_eq!(fcmp(f32::NAN, 1.0, -1), -1);
    assert_eq!(fcmp(1.0, f32::NAN, 1), 1);

    assert_eq!(dcmp(1.0, 2.0, 1), -1);
    assert_eq!(dcmp(2.0, 1.0, -1), 1);
    assert_eq!(dcmp(1.0, 1.0, 1), 0);
    assert_eq!(dcmp(f64::NAN, 1.0, -1), -1);
    assert_eq!(dcmp(1.0, f64::NAN, 1), 1);

    // CallSiteProfile monomorphic -> bimorphic -> megamorphic overflow.
    let prof = CallSiteProfile::default();
    prof.record_receiver(0);
    prof.record_receiver(10);
    prof.record_receiver(10);
    prof.record_receiver(20);
    prof.record_receiver(20);
    prof.record_receiver(30);
    assert_eq!(prof.type_id_0.load(Ordering::Relaxed), 10);
    assert_eq!(prof.count_0.load(Ordering::Relaxed), 2);
    assert_eq!(prof.type_id_1.load(Ordering::Relaxed), 20);
    assert_eq!(prof.count_1.load(Ordering::Relaxed), 2);
    assert_eq!(prof.overflow.load(Ordering::Relaxed), 1);

    // RegWindow::visit_roots visits only non-null object slots.
    let gc = GarbageCollector::new();
    let arr = GcObject::try_new_primitive_array(&gc, &BaseType::Int, 2)?;
    let win = RegWindow {
        regs: vec![
            FrameValue::Int(1),
            FrameValue::Object(HeapRef::NULL),
            FrameValue::Object(arr.heap_ref()),
        ],
        frames: Vec::new(),
    };
    let mut visited = Vec::new();
    win.visit_roots(&mut |ptr| visited.push(ptr));
    assert_eq!(visited, vec![arr.header_ptr()]);
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[expect(
    clippy::too_many_lines,
    reason = "single VM integration test covers full Register-VM opcode matrix"
)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reg_vm_executes_alu_branches_arrays_fields_calls_and_exceptions() -> Result<()> {
    use crate::ConfigurationBuilder;
    use ristretto_classfile::attributes::{Attribute, LookupSwitch, TableSwitch};
    use ristretto_classfile::{
        ClassAccessFlags, ClassFile, ConstantPool, Field, FieldAccessFlags, FieldType,
    };
    use ristretto_classloader::Value;

    let vm = VM::new(ConfigurationBuilder::default().build()?).await?;
    assert!(
        vm.is_jit_enabled(),
        "multi-thread VM must have JIT enabled so Tier-0 executes in reg_vm"
    );
    // Force 100% Tier-0 Register-VM execution for every synthetic method below.
    if let Some(compiler) = vm.compiler() {
        compiler.set_bootstrapping(true);
    }
    let thread = vm.primordial_thread().await?;
    let gc = vm.garbage_collector();

    // 1. Int ALU, const-folding, iinc, INT_MIN/-1, and div/rem-by-zero exceptions.
    let int_res = run_reg(
        &thread,
        "RegIntAlu",
        "(II)I",
        4,
        4,
        vec![
            Instruction::Iload_0,
            Instruction::Iload_1,
            Instruction::Iadd,
            Instruction::Iload_1,
            Instruction::Isub,
            Instruction::Iload_1,
            Instruction::Imul,
            Instruction::Iload_1,
            Instruction::Idiv,
            Instruction::Iload_1,
            Instruction::Irem,
            Instruction::Iconst_5,
            Instruction::Ior,
            Instruction::Bipush(15),
            Instruction::Iand,
            Instruction::Iconst_3,
            Instruction::Ixor,
            Instruction::Iconst_2,
            Instruction::Ishl,
            Instruction::Iconst_1,
            Instruction::Ishr,
            Instruction::Iconst_1,
            Instruction::Iushr,
            Instruction::Ineg,
            Instruction::Iconst_4,
            Instruction::Iadd,
            Instruction::Iconst_2,
            Instruction::Isub,
            Instruction::Istore_2,
            Instruction::Iinc(2, 10),
            Instruction::Iload_2,
            Instruction::Ireturn,
        ],
        &[Value::Int(17), Value::Int(5)],
    )
    .await?;
    assert!(matches!(int_res, Some(Value::Int(_))));

    // INT_MIN / -1 and INT_MIN % -1.
    let int_min_div = run_reg(
        &thread,
        "RegIntMinDiv",
        "(II)I",
        4,
        2,
        vec![
            Instruction::Iload_0,
            Instruction::Iload_1,
            Instruction::Idiv,
            Instruction::Iload_0,
            Instruction::Iload_1,
            Instruction::Irem,
            Instruction::Iadd,
            Instruction::Ireturn,
        ],
        &[Value::Int(i32::MIN), Value::Int(-1)],
    )
    .await?;
    assert_eq!(int_min_div, Some(Value::Int(i32::MIN)));

    // Int div/rem by zero faults.
    assert!(
        run_reg(
            &thread,
            "RegIntDiv0",
            "(II)I",
            2,
            2,
            vec![
                Instruction::Iload_0,
                Instruction::Iload_1,
                Instruction::Idiv,
                Instruction::Ireturn
            ],
            &[Value::Int(10), Value::Int(0)],
        )
        .await
        .is_err()
    );
    assert!(
        run_reg(
            &thread,
            "RegIntRem0",
            "(II)I",
            2,
            2,
            vec![
                Instruction::Iload_0,
                Instruction::Iload_1,
                Instruction::Irem,
                Instruction::Ireturn
            ],
            &[Value::Int(10), Value::Int(0)],
        )
        .await
        .is_err()
    );

    // 2. Long ALU + Lcmp (<, ==, >) + LONG_MIN/-1 + div/rem by zero.
    let long_res = run_reg(
        &thread,
        "RegLongAlu",
        "(JJ)J",
        8,
        6,
        vec![
            Instruction::Lload_0,
            Instruction::Lload_2,
            Instruction::Ladd,
            Instruction::Lload_2,
            Instruction::Lsub,
            Instruction::Lload_2,
            Instruction::Lmul,
            Instruction::Lload_2,
            Instruction::Ldiv,
            Instruction::Lload_2,
            Instruction::Lrem,
            Instruction::Lconst_1,
            Instruction::Lor,
            Instruction::Lconst_1,
            Instruction::Land,
            Instruction::Lconst_1,
            Instruction::Lxor,
            Instruction::Iconst_2,
            Instruction::Lshl,
            Instruction::Iconst_1,
            Instruction::Lshr,
            Instruction::Iconst_1,
            Instruction::Lushr,
            Instruction::Lneg,
            Instruction::Lload_0,
            Instruction::Lload_2,
            Instruction::Lcmp,
            Instruction::I2l,
            Instruction::Ladd,
            Instruction::Lload_2,
            Instruction::Lload_0,
            Instruction::Lcmp,
            Instruction::I2l,
            Instruction::Ladd,
            Instruction::Lload_0,
            Instruction::Lload_0,
            Instruction::Lcmp,
            Instruction::I2l,
            Instruction::Ladd,
            Instruction::Lreturn,
        ],
        &[Value::Long(23), Value::Long(7)],
    )
    .await?;
    assert!(matches!(long_res, Some(Value::Long(_))));

    let long_min_div = run_reg(
        &thread,
        "RegLongMinDiv",
        "(JJ)J",
        6,
        4,
        vec![
            Instruction::Lload_0,
            Instruction::Lload_2,
            Instruction::Ldiv,
            Instruction::Lload_0,
            Instruction::Lload_2,
            Instruction::Lrem,
            Instruction::Ladd,
            Instruction::Lreturn,
        ],
        &[Value::Long(i64::MIN), Value::Long(-1)],
    )
    .await?;
    assert_eq!(long_min_div, Some(Value::Long(i64::MIN)));

    assert!(
        run_reg(
            &thread,
            "RegLongDiv0",
            "(JJ)J",
            4,
            4,
            vec![
                Instruction::Lload_0,
                Instruction::Lload_2,
                Instruction::Ldiv,
                Instruction::Lreturn
            ],
            &[Value::Long(10), Value::Long(0)],
        )
        .await
        .is_err()
    );
    assert!(
        run_reg(
            &thread,
            "RegLongRem0",
            "(JJ)J",
            4,
            4,
            vec![
                Instruction::Lload_0,
                Instruction::Lload_2,
                Instruction::Lrem,
                Instruction::Lreturn
            ],
            &[Value::Long(10), Value::Long(0)],
        )
        .await
        .is_err()
    );

    // 3. Float + Double ALU, Fcmpl/Fcmpg, Dcmpl/Dcmpg (including NaN), and all 15 conversions.
    let fd_res = run_reg(
        &thread,
        "RegFloatDoubleConv",
        "(FFDD)D",
        8,
        8,
        vec![
            Instruction::Fload_0,
            Instruction::Fload_1,
            Instruction::Fadd,
            Instruction::Fload_1,
            Instruction::Fsub,
            Instruction::Fload_1,
            Instruction::Fmul,
            Instruction::Fload_1,
            Instruction::Fdiv,
            Instruction::Fload_1,
            Instruction::Frem,
            Instruction::Fneg,
            Instruction::Fconst_1,
            Instruction::Fcmpl,
            Instruction::I2f,
            Instruction::Fconst_2,
            Instruction::Fcmpg,
            Instruction::I2b,
            Instruction::I2c,
            Instruction::I2s,
            Instruction::I2l,
            Instruction::L2f,
            Instruction::F2i,
            Instruction::I2d,
            Instruction::Dload_2,
            Instruction::Dadd,
            Instruction::Dload(4),
            Instruction::Dsub,
            Instruction::Dload(4),
            Instruction::Dmul,
            Instruction::Dload(4),
            Instruction::Ddiv,
            Instruction::Dload(4),
            Instruction::Drem,
            Instruction::Dneg,
            Instruction::Dconst_1,
            Instruction::Dcmpl,
            Instruction::I2l,
            Instruction::L2d,
            Instruction::Dconst_0,
            Instruction::Dcmpg,
            Instruction::I2f,
            Instruction::F2l,
            Instruction::L2i,
            Instruction::I2f,
            Instruction::F2d,
            Instruction::D2i,
            Instruction::I2d,
            Instruction::D2l,
            Instruction::L2d,
            Instruction::D2f,
            Instruction::F2d,
            Instruction::Dreturn,
        ],
        &[
            Value::Float(5.5),
            Value::Float(2.0),
            Value::Double(9.5),
            Value::Double(3.0),
        ],
    )
    .await?;
    assert!(matches!(fd_res, Some(Value::Double(_))));

    // 4. All unary, binary, const-fused, and loop-fused branches.
    let unary_ops = [
        (Instruction::Ifeq(5), 0, 1),
        (Instruction::Ifne(5), 1, 0),
        (Instruction::Iflt(5), -1, 0),
        (Instruction::Ifge(5), 0, -1),
        (Instruction::Ifgt(5), 1, 0),
        (Instruction::Ifle(5), 0, 1),
    ];
    for (idx, (op, t_val, f_val)) in unary_ops.into_iter().enumerate() {
        let cname = format!("RegUnary{idx}");
        let code = vec![
            Instruction::Iload_0,
            op,
            Instruction::Iconst_0,
            Instruction::Ireturn,
            Instruction::Iconst_1,
            Instruction::Ireturn,
        ];
        let (cls, meth) = make_static_class(&cname, "(I)I", 2, 1, code)?;
        assert_eq!(
            thread.execute(&cls, &meth, &[Value::Int(t_val)]).await?,
            Some(Value::Int(1))
        );
        assert_eq!(
            thread.execute(&cls, &meth, &[Value::Int(f_val)]).await?,
            Some(Value::Int(0))
        );
    }

    let obj_a = GcObject::try_new_primitive_array(gc, &BaseType::Int, 1)?;
    let obj_b = GcObject::try_new_primitive_array(gc, &BaseType::Int, 1)?;
    for (idx, op, expect_null) in [
        (0, Instruction::Ifnull(5), 1),
        (1, Instruction::Ifnonnull(5), 0),
    ] {
        let (cls, meth) = make_static_class(
            &format!("RegNullBr{idx}"),
            "(Ljava/lang/Object;)I",
            2,
            1,
            vec![
                Instruction::Aload_0,
                op,
                Instruction::Iconst_0,
                Instruction::Ireturn,
                Instruction::Iconst_1,
                Instruction::Ireturn,
            ],
        )?;
        assert_eq!(
            thread.execute(&cls, &meth, &[Value::Object(None)]).await?,
            Some(Value::Int(expect_null))
        );
        assert_eq!(
            thread
                .execute(&cls, &meth, &[Value::Object(Some(obj_a.clone()))])
                .await?,
            Some(Value::Int(1 - expect_null))
        );
    }

    for (idx, (op, a1, b1, a2, b2)) in [
        (Instruction::If_icmpeq(5), 5, 5, 6, 5),
        (Instruction::If_icmpne(5), 6, 5, 5, 5),
        (Instruction::If_icmplt(5), 4, 5, 5, 5),
        (Instruction::If_icmpge(5), 5, 5, 4, 5),
        (Instruction::If_icmpgt(5), 6, 5, 5, 5),
        (Instruction::If_icmple(5), 5, 5, 6, 5),
    ]
    .into_iter()
    .enumerate()
    {
        let (cls, meth) = make_static_class(
            &format!("RegBinIcmp{idx}"),
            "(II)I",
            2,
            2,
            vec![
                Instruction::Iload_0,
                Instruction::Iload_1,
                op.clone(),
                Instruction::Iconst_0,
                Instruction::Ireturn,
                Instruction::Iconst_1,
                Instruction::Ireturn,
            ],
        )?;
        assert_eq!(
            thread
                .execute(&cls, &meth, &[Value::Int(a1), Value::Int(b1)])
                .await?,
            Some(Value::Int(1))
        );
        assert_eq!(
            thread
                .execute(&cls, &meth, &[Value::Int(a2), Value::Int(b2)])
                .await?,
            Some(Value::Int(0))
        );

        // Same comparison with const operand exercises IfIcmp*Const fusion.
        let (c_cls, c_meth) = make_static_class(
            &format!("RegConstIcmp{idx}"),
            "(I)I",
            2,
            1,
            vec![
                Instruction::Iload_0,
                Instruction::Bipush(5),
                op,
                Instruction::Iconst_0,
                Instruction::Ireturn,
                Instruction::Iconst_1,
                Instruction::Ireturn,
            ],
        )?;
        assert_eq!(
            thread.execute(&c_cls, &c_meth, &[Value::Int(a1)]).await?,
            Some(Value::Int(1))
        );
        assert_eq!(
            thread.execute(&c_cls, &c_meth, &[Value::Int(a2)]).await?,
            Some(Value::Int(0))
        );
    }

    for (idx, op, eq_res) in [
        (0, Instruction::If_acmpeq(5), 1),
        (1, Instruction::If_acmpne(5), 0),
    ] {
        let (cls, meth) = make_static_class(
            &format!("RegAcmp{idx}"),
            "(Ljava/lang/Object;Ljava/lang/Object;)I",
            2,
            2,
            vec![
                Instruction::Aload_0,
                Instruction::Aload_1,
                op,
                Instruction::Iconst_0,
                Instruction::Ireturn,
                Instruction::Iconst_1,
                Instruction::Ireturn,
            ],
        )?;
        assert_eq!(
            thread
                .execute(
                    &cls,
                    &meth,
                    &[
                        Value::Object(Some(obj_a.clone())),
                        Value::Object(Some(obj_a.clone()))
                    ]
                )
                .await?,
            Some(Value::Int(eq_res))
        );
        assert_eq!(
            thread
                .execute(
                    &cls,
                    &meth,
                    &[
                        Value::Object(Some(obj_a.clone())),
                        Value::Object(Some(obj_b.clone()))
                    ]
                )
                .await?,
            Some(Value::Int(1 - eq_res))
        );
    }

    // All 5 IincIfIcmp* fused loops + IincGoto.
    for (idx, (op, start, delta, limit, expected)) in [
        (Instruction::If_icmplt(-5), 0, 1, 5, 5),
        (Instruction::If_icmple(-5), 0, 1, 5, 6),
        (Instruction::If_icmpgt(-5), 5, -1, 0, 0),
        (Instruction::If_icmpge(-5), 5, -1, 0, -1),
        (Instruction::If_icmpne(-5), 0, 1, 4, 4),
    ]
    .into_iter()
    .enumerate()
    {
        let res = run_reg(
            &thread,
            &format!("RegFusedLoop{idx}"),
            "(II)I",
            2,
            2,
            vec![
                Instruction::Iinc(0, delta),
                Instruction::Iload_0,
                Instruction::Iload_1,
                op,
                Instruction::Iload_0,
                Instruction::Ireturn,
            ],
            &[Value::Int(start), Value::Int(limit)],
        )
        .await?;
        assert_eq!(res, Some(Value::Int(expected)));
    }

    let iinc_goto = run_reg(
        &thread,
        "RegIincGoto",
        "(I)I",
        2,
        2,
        vec![
            Instruction::Iconst_0,
            Instruction::Istore_1,
            Instruction::Iload_1,
            Instruction::Iload_0,
            Instruction::If_icmpge(9),
            Instruction::Iinc(1, 1),
            Instruction::Goto(-8),
            Instruction::Iload_1,
            Instruction::Ireturn,
        ],
        &[Value::Int(7)],
    )
    .await?;
    assert_eq!(iinc_goto, Some(Value::Int(7)));

    // 5. TableSwitch & LookupSwitch (hit + default).
    let (ts_cls, ts_m) = make_static_class(
        "RegTableSw",
        "(I)I",
        2,
        1,
        vec![
            Instruction::Iload_0,
            Instruction::Tableswitch(Box::new(TableSwitch {
                default: 25,
                low: 0,
                high: 1,
                offsets: vec![23, 25],
            })),
            Instruction::Iconst_1,
            Instruction::Ireturn,
            Instruction::Iconst_2,
            Instruction::Ireturn,
        ],
    )?;
    assert_eq!(
        thread.execute(&ts_cls, &ts_m, &[Value::Int(0)]).await?,
        Some(Value::Int(1))
    );
    assert_eq!(
        thread.execute(&ts_cls, &ts_m, &[Value::Int(9)]).await?,
        Some(Value::Int(2))
    );

    let pairs = [(10, 27), (20, 29)].into_iter().collect();
    let (ls_cls, ls_m) = make_static_class(
        "RegLookupSw",
        "(I)I",
        2,
        1,
        vec![
            Instruction::Iload_0,
            Instruction::Lookupswitch(Box::new(LookupSwitch { default: 29, pairs })),
            Instruction::Iconst_1,
            Instruction::Ireturn,
            Instruction::Iconst_2,
            Instruction::Ireturn,
        ],
    )?;
    assert_eq!(
        thread.execute(&ls_cls, &ls_m, &[Value::Int(10)]).await?,
        Some(Value::Int(1))
    );
    assert_eq!(
        thread.execute(&ls_cls, &ls_m, &[Value::Int(99)]).await?,
        Some(Value::Int(2))
    );

    // 6. All 8 primitive arrays + ANewArray + ArrayLength + load/store + negative/null/OOB errors.
    let mut arr_cp = ConstantPool::default();
    let arr_this = arr_cp.add_class("RegAllArrays")?;
    let arr_super = arr_cp.add_class("java/lang/Object")?;
    let obj_cp = arr_cp.add_class("java/lang/Object")?;
    let arr_obj_init = arr_cp.add_method_ref(obj_cp, "<init>", "()V")?;
    let int_arr_cp = arr_cp.add_class("[I")?;
    let arr_name = arr_cp.add_utf8("run")?;
    let arr_desc = arr_cp.add_utf8("()I")?;
    let arr_code_idx = arr_cp.add_utf8("Code")?;
    let arr_class = Class::from(
        None,
        ClassFile {
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            constant_pool: arr_cp,
            this_class: arr_this,
            super_class: arr_super,
            methods: vec![ristretto_classfile::Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: arr_name,
                descriptor_index: arr_desc,
                attributes: vec![Attribute::Code {
                    name_index: arr_code_idx,
                    max_stack: 8,
                    max_locals: 4,
                    code: vec![
                        // boolean[] (4) + byte[] (8)
                        Instruction::Iconst_2,
                        Instruction::Newarray(ristretto_classfile::attributes::ArrayType::Boolean),
                        Instruction::Dup,
                        Instruction::Iconst_0,
                        Instruction::Iconst_1,
                        Instruction::Bastore,
                        Instruction::Iconst_0,
                        Instruction::Baload,
                        Instruction::Istore_0,
                        Instruction::Iconst_2,
                        Instruction::Newarray(ristretto_classfile::attributes::ArrayType::Byte),
                        Instruction::Dup,
                        Instruction::Iconst_0,
                        Instruction::Bipush(7),
                        Instruction::Bastore,
                        Instruction::Iconst_0,
                        Instruction::Baload,
                        Instruction::Iload_0,
                        Instruction::Iadd,
                        Instruction::Istore_0,
                        // char[] (5) + short[] (9) + int[] (10)
                        Instruction::Iconst_2,
                        Instruction::Newarray(ristretto_classfile::attributes::ArrayType::Char),
                        Instruction::Dup,
                        Instruction::Iconst_0,
                        Instruction::Bipush(65),
                        Instruction::Castore,
                        Instruction::Iconst_0,
                        Instruction::Caload,
                        Instruction::Iload_0,
                        Instruction::Iadd,
                        Instruction::Istore_0,
                        Instruction::Iconst_2,
                        Instruction::Newarray(ristretto_classfile::attributes::ArrayType::Short),
                        Instruction::Dup,
                        Instruction::Iconst_0,
                        Instruction::Bipush(11),
                        Instruction::Sastore,
                        Instruction::Iconst_0,
                        Instruction::Saload,
                        Instruction::Iload_0,
                        Instruction::Iadd,
                        Instruction::Istore_0,
                        Instruction::Iconst_2,
                        Instruction::Newarray(ristretto_classfile::attributes::ArrayType::Int),
                        Instruction::Checkcast(int_arr_cp),
                        Instruction::Dup,
                        Instruction::Instanceof(int_arr_cp),
                        Instruction::Pop,
                        Instruction::Dup,
                        Instruction::Instanceof(obj_cp),
                        Instruction::Pop,
                        Instruction::Dup,
                        Instruction::Checkcast(obj_cp),
                        Instruction::Pop,
                        Instruction::Dup,
                        Instruction::Iconst_0,
                        Instruction::Bipush(13),
                        Instruction::Iastore,
                        Instruction::Dup,
                        Instruction::Iconst_0,
                        Instruction::Iaload,
                        Instruction::Iload_0,
                        Instruction::Iadd,
                        Instruction::Istore_0,
                        Instruction::Arraylength,
                        Instruction::Iload_0,
                        Instruction::Iadd,
                        Instruction::Istore_0,
                        // long[] (11) + float[] (6) + double[] (7)
                        Instruction::Iconst_2,
                        Instruction::Newarray(ristretto_classfile::attributes::ArrayType::Long),
                        Instruction::Dup,
                        Instruction::Iconst_0,
                        Instruction::Lconst_1,
                        Instruction::Lastore,
                        Instruction::Iconst_0,
                        Instruction::Laload,
                        Instruction::L2i,
                        Instruction::Iload_0,
                        Instruction::Iadd,
                        Instruction::Istore_0,
                        Instruction::Iconst_2,
                        Instruction::Newarray(ristretto_classfile::attributes::ArrayType::Float),
                        Instruction::Dup,
                        Instruction::Iconst_0,
                        Instruction::Fconst_2,
                        Instruction::Fastore,
                        Instruction::Iconst_0,
                        Instruction::Faload,
                        Instruction::F2i,
                        Instruction::Iload_0,
                        Instruction::Iadd,
                        Instruction::Istore_0,
                        Instruction::Iconst_2,
                        Instruction::Newarray(ristretto_classfile::attributes::ArrayType::Double),
                        Instruction::Dup,
                        Instruction::Iconst_0,
                        Instruction::Dconst_1,
                        Instruction::Dastore,
                        Instruction::Iconst_0,
                        Instruction::Daload,
                        Instruction::D2i,
                        Instruction::Iload_0,
                        Instruction::Iadd,
                        Instruction::Istore_0,
                        // Object[] via anewarray + aastore/aaload + null checkcast/instanceof
                        Instruction::Iconst_2,
                        Instruction::Anewarray(obj_cp),
                        Instruction::Dup,
                        Instruction::Iconst_0,
                        Instruction::Aconst_null,
                        Instruction::Aastore,
                        Instruction::Dup,
                        Instruction::Iconst_1,
                        Instruction::New(obj_cp),
                        Instruction::Dup,
                        Instruction::Invokespecial(arr_obj_init),
                        Instruction::Aastore,
                        Instruction::Iconst_1,
                        Instruction::Aaload,
                        Instruction::Instanceof(obj_cp),
                        Instruction::Iload_0,
                        Instruction::Iadd,
                        Instruction::Istore_0,
                        Instruction::Aconst_null,
                        Instruction::Checkcast(obj_cp),
                        Instruction::Instanceof(obj_cp),
                        Instruction::Iload_0,
                        Instruction::Iadd,
                        Instruction::Ireturn,
                    ],
                    exception_table: Vec::new(),
                    attributes: Vec::new(),
                }],
            }],
            ..Default::default()
        },
    )?;
    let arr_m = arr_class.try_get_method("run", "()I")?;
    // 1 + 7 + 65 + 11 + 13 + 2 + 1 + 2 + 1 + 1 + 0 = 104
    assert_eq!(
        thread.execute(&arr_class, &arr_m, &[] as &[Value]).await?,
        Some(Value::Int(104))
    );

    // Negative array size & null arraylength & OOB array access faults.
    assert!(
        run_reg(
            &thread,
            "RegNegArr",
            "()V",
            2,
            1,
            vec![
                Instruction::Iconst_m1,
                Instruction::Newarray(ristretto_classfile::attributes::ArrayType::Int),
                Instruction::Pop,
                Instruction::Return,
            ],
            &[],
        )
        .await
        .is_err()
    );
    assert!(
        run_reg(
            &thread,
            "RegNullLen",
            "()I",
            2,
            1,
            vec![
                Instruction::Aconst_null,
                Instruction::Arraylength,
                Instruction::Ireturn
            ],
            &[],
        )
        .await
        .is_err()
    );
    assert!(
        run_reg(
            &thread,
            "RegOobArr",
            "()I",
            3,
            1,
            vec![
                Instruction::Iconst_1,
                Instruction::Newarray(ristretto_classfile::attributes::ArrayType::Int),
                Instruction::Iconst_5,
                Instruction::Iaload,
                Instruction::Ireturn,
            ],
            &[],
        )
        .await
        .is_err()
    );

    // 7. Static & instance fields (all types), nested calls, ReturnNarrow, LDC, fast intrinsic,
    //    and Athrow (null & non-null) on a single registered synthetic class.
    let mut fcp = ConstantPool::default();
    let f_this = fcp.add_class("RegFieldCall")?;
    let f_super = fcp.add_class("java/lang/Object")?;
    let sys_cls = fcp.add_class("java/lang/System")?;
    let cs_cls = fcp.add_class("java/lang/CharSequence")?;
    let str_cls = fcp.add_class("java/lang/String")?;
    let obj_init = fcp.add_method_ref(f_super, "<init>", "()V")?;
    let f_init = fcp.add_method_ref(f_this, "<init>", "()V")?;
    let s_int = fcp.add_field_ref(f_this, "si", "I")?;
    let s_long = fcp.add_field_ref(f_this, "sl", "J")?;
    let s_flt = fcp.add_field_ref(f_this, "sf", "F")?;
    let s_dbl = fcp.add_field_ref(f_this, "sd", "D")?;
    let s_obj = fcp.add_field_ref(f_this, "so", "Ljava/lang/Object;")?;
    let i_int = fcp.add_field_ref(f_this, "fi", "I")?;
    let str_const = fcp.add_string("hello-reg-vm")?;
    let int_const = fcp.add_integer(100_000)?;
    let flt_const = fcp.add_float(1.5)?;
    let lng_const = fcp.add_long(1_000_000_000_000)?;
    let dbl_const = fcp.add_double(2.25)?;
    let narrow_z = fcp.add_method_ref(f_this, "retZ", "(I)Z")?;
    let narrow_b = fcp.add_method_ref(f_this, "retB", "(I)B")?;
    let narrow_c = fcp.add_method_ref(f_this, "retC", "(I)C")?;
    let narrow_s = fcp.add_method_ref(f_this, "retS", "(I)S")?;
    let void_m = fcp.add_method_ref(f_this, "retV", "()V")?;
    let id_hash = fcp.add_method_ref(sys_cls, "identityHashCode", "(Ljava/lang/Object;)I")?;
    let cs_len = fcp.add_interface_method_ref(cs_cls, "length", "()I")?;
    let str_len = fcp.add_method_ref(str_cls, "length", "()I")?;

    let code_u8 = fcp.add_utf8("Code")?;
    let make_field = |cp: &mut ConstantPool<'_>,
                      flags: FieldAccessFlags,
                      name: &str,
                      desc: &str,
                      ft: FieldType|
     -> Result<Field> {
        Ok(Field {
            access_flags: flags,
            name_index: cp.add_utf8(name)?,
            descriptor_index: cp.add_utf8(desc)?,
            field_type: ft,
            attributes: Vec::new(),
        })
    };
    let fields = vec![
        make_field(
            &mut fcp,
            FieldAccessFlags::PUBLIC | FieldAccessFlags::STATIC,
            "si",
            "I",
            FieldType::Base(BaseType::Int),
        )?,
        make_field(
            &mut fcp,
            FieldAccessFlags::PUBLIC | FieldAccessFlags::STATIC,
            "sl",
            "J",
            FieldType::Base(BaseType::Long),
        )?,
        make_field(
            &mut fcp,
            FieldAccessFlags::PUBLIC | FieldAccessFlags::STATIC,
            "sf",
            "F",
            FieldType::Base(BaseType::Float),
        )?,
        make_field(
            &mut fcp,
            FieldAccessFlags::PUBLIC | FieldAccessFlags::STATIC,
            "sd",
            "D",
            FieldType::Base(BaseType::Double),
        )?,
        make_field(
            &mut fcp,
            FieldAccessFlags::PUBLIC | FieldAccessFlags::STATIC,
            "so",
            "Ljava/lang/Object;",
            FieldType::Object("java/lang/Object".into()),
        )?,
        make_field(
            &mut fcp,
            FieldAccessFlags::PUBLIC,
            "fi",
            "I",
            FieldType::Base(BaseType::Int),
        )?,
    ];
    let make_method = |cp: &mut ConstantPool<'_>,
                       flags: MethodAccessFlags,
                       name: &str,
                       desc: &str,
                       max_stack: u16,
                       max_locals: u16,
                       code: Vec<Instruction>|
     -> Result<ristretto_classfile::Method> {
        Ok(ristretto_classfile::Method {
            access_flags: flags,
            name_index: cp.add_utf8(name)?,
            descriptor_index: cp.add_utf8(desc)?,
            attributes: vec![Attribute::Code {
                name_index: code_u8,
                max_stack,
                max_locals,
                code,
                exception_table: Vec::new(),
                attributes: Vec::new(),
            }],
        })
    };
    let methods = vec![
        make_method(
            &mut fcp,
            MethodAccessFlags::PUBLIC,
            "<init>",
            "()V",
            2,
            1,
            vec![
                Instruction::Aload_0,
                Instruction::Invokespecial(obj_init),
                Instruction::Return,
            ],
        )?,
        make_method(
            &mut fcp,
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            "retZ",
            "(I)Z",
            1,
            1,
            vec![Instruction::Iload_0, Instruction::Ireturn],
        )?,
        make_method(
            &mut fcp,
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            "retB",
            "(I)B",
            1,
            1,
            vec![Instruction::Iload_0, Instruction::Ireturn],
        )?,
        make_method(
            &mut fcp,
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            "retC",
            "(I)C",
            1,
            1,
            vec![Instruction::Iload_0, Instruction::Ireturn],
        )?,
        make_method(
            &mut fcp,
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            "retS",
            "(I)S",
            1,
            1,
            vec![Instruction::Iload_0, Instruction::Ireturn],
        )?,
        make_method(
            &mut fcp,
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            "retV",
            "()V",
            1,
            0,
            vec![Instruction::Return],
        )?,
        make_method(
            &mut fcp,
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            "throwNull",
            "()V",
            1,
            0,
            vec![Instruction::Aconst_null, Instruction::Athrow],
        )?,
        make_method(
            &mut fcp,
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            "driver",
            "()I",
            8,
            4,
            vec![
                // PutStatic / GetStatic across all 5 types + null (hits try_put_static_raw & try_get_static_frame).
                Instruction::Ldc_w(int_const),
                Instruction::Putstatic(s_int),
                Instruction::Ldc2_w(lng_const),
                Instruction::Putstatic(s_long),
                Instruction::Ldc_w(flt_const),
                Instruction::Putstatic(s_flt),
                Instruction::Ldc2_w(dbl_const),
                Instruction::Putstatic(s_dbl),
                Instruction::Aconst_null,
                Instruction::Putstatic(s_obj),
                Instruction::Ldc_w(str_const),
                Instruction::Putstatic(s_obj),
                Instruction::Getstatic(s_int),
                Instruction::Getstatic(s_long),
                Instruction::L2i,
                Instruction::Iadd,
                Instruction::Getstatic(s_flt),
                Instruction::F2i,
                Instruction::Iadd,
                Instruction::Getstatic(s_dbl),
                Instruction::D2i,
                Instruction::Iadd,
                Instruction::Istore_0,
                // Repeat PutStatic/GetStatic once class is initialized & cached in FieldRefCache.
                Instruction::Iconst_3,
                Instruction::Putstatic(s_int),
                Instruction::Getstatic(s_int),
                Instruction::Iload_0,
                Instruction::Iadd,
                Instruction::Istore_0,
                // Instance alloc, <init>, PutField/GetField, monitor enter/exit fallback.
                Instruction::New(f_this),
                Instruction::Dup,
                Instruction::Invokespecial(f_init),
                Instruction::Dup,
                Instruction::Bipush(9),
                Instruction::Putfield(i_int),
                Instruction::Dup,
                Instruction::Monitorenter,
                Instruction::Dup,
                Instruction::Monitorexit,
                Instruction::Getfield(i_int),
                Instruction::Iload_0,
                Instruction::Iadd,
                Instruction::Istore_0,
                // Narrowing static calls + void call.
                Instruction::Invokestatic(void_m),
                Instruction::Iconst_3,
                Instruction::Invokestatic(narrow_z),
                Instruction::Bipush(-5),
                Instruction::Invokestatic(narrow_b),
                Instruction::Iadd,
                Instruction::Bipush(66),
                Instruction::Invokestatic(narrow_c),
                Instruction::Iadd,
                Instruction::Bipush(12),
                Instruction::Invokestatic(narrow_s),
                Instruction::Iadd,
                Instruction::Iload_0,
                Instruction::Iadd,
                Instruction::Istore_0,
                // Virtual + Interface + fast borrowed intrinsic calls (twice to hit monomorphic IC!).
                Instruction::Getstatic(s_obj),
                Instruction::Invokestatic(id_hash),
                Instruction::Pop,
                Instruction::Getstatic(s_obj),
                Instruction::Invokestatic(id_hash),
                Instruction::Pop,
                Instruction::Ldc_w(str_const),
                Instruction::Invokevirtual(str_len),
                Instruction::Ldc_w(str_const),
                Instruction::Invokeinterface(cs_len, 1),
                Instruction::Iadd,
                Instruction::Iload_0,
                Instruction::Iadd,
                Instruction::Ireturn,
            ],
        )?,
    ];
    let f_class = Class::from(
        None,
        ClassFile {
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            constant_pool: fcp,
            this_class: f_this,
            super_class: f_super,
            fields,
            methods,
            ..Default::default()
        },
    )?;
    let object_class = thread.class("java/lang/Object").await?;
    f_class.set_parent(Some(object_class))?;
    vm.class_loader()
        .read()
        .await
        .register(Arc::clone(&f_class))
        .await?;
    let driver = f_class.try_get_method("driver", "()I")?;
    let driver_res = thread.execute(&f_class, &driver, &[] as &[Value]).await?;
    assert!(matches!(driver_res, Some(Value::Int(_))));

    // Second call exercises all populated inline caches & static/instance field caches!
    let driver_res2 = thread.execute(&f_class, &driver, &[] as &[Value]).await?;
    assert_eq!(driver_res, driver_res2);

    // Null athrow hits RegOp::Fallback Athrow null branch.
    let throw_null = f_class.try_get_method("throwNull", "()V")?;
    assert!(
        thread
            .execute(&f_class, &throw_null, &[] as &[Value])
            .await
            .is_err()
    );

    // Exercise observed_call_receivers and invalidate_all on RegVmCache.
    let _ = vm.reg_vm_cache().observed_call_receivers(&driver, 0);
    vm.reg_vm_cache().invalidate_all();
    assert_eq!(
        vm.reg_vm_cache().observed_call_receivers(&driver, 0),
        Vec::<u32>::new()
    );

    // 8. Stack manipulation forms (dup_x1/x2, dup2/x1/x2, pop2, swap), wide locals, goto_w,
    //    non-null athrow, CheckCast failure, ArrayStoreException, GetField NPE, and multianewarray.
    let (sw_cls, sw_m) = make_static_class(
        "RegStackAndWide",
        "()I",
        12,
        8,
        vec![
            Instruction::Iconst_1,
            Instruction::Iconst_2,
            Instruction::Swap,
            Instruction::Pop2,
            Instruction::Lconst_1,
            Instruction::Pop2,
            Instruction::Iconst_1,
            Instruction::Iconst_2,
            Instruction::Dup_x1,
            Instruction::Pop,
            Instruction::Pop2,
            Instruction::Iconst_1,
            Instruction::Iconst_2,
            Instruction::Iconst_3,
            Instruction::Dup_x2,
            Instruction::Pop2,
            Instruction::Pop2,
            Instruction::Lconst_1,
            Instruction::Iconst_2,
            Instruction::Dup_x2,
            Instruction::Pop,
            Instruction::Pop2,
            Instruction::Pop,
            Instruction::Iconst_1,
            Instruction::Iconst_2,
            Instruction::Dup2,
            Instruction::Pop2,
            Instruction::Pop2,
            Instruction::Lconst_1,
            Instruction::Dup2,
            Instruction::Pop2,
            Instruction::Pop2,
            Instruction::Iconst_1,
            Instruction::Iconst_2,
            Instruction::Iconst_3,
            Instruction::Dup2_x1,
            Instruction::Pop2,
            Instruction::Pop,
            Instruction::Pop2,
            Instruction::Iconst_1,
            Instruction::Lconst_1,
            Instruction::Dup2_x1,
            Instruction::Pop2,
            Instruction::Pop,
            Instruction::Pop2,
            Instruction::Iconst_1,
            Instruction::Iconst_2,
            Instruction::Iconst_3,
            Instruction::Iconst_4,
            Instruction::Dup2_x2,
            Instruction::Pop2,
            Instruction::Pop2,
            Instruction::Pop2,
            Instruction::Iconst_1,
            Instruction::Iconst_2,
            Instruction::Lconst_1,
            Instruction::Dup2_x2,
            Instruction::Pop2,
            Instruction::Pop2,
            Instruction::Pop2,
            Instruction::Lconst_1,
            Instruction::Iconst_1,
            Instruction::Iconst_2,
            Instruction::Dup2_x2,
            Instruction::Pop2,
            Instruction::Pop2,
            Instruction::Pop2,
            Instruction::Lconst_1,
            Instruction::Lconst_0,
            Instruction::Dup2_x2,
            Instruction::Pop2,
            Instruction::Pop2,
            Instruction::Pop2,
            Instruction::Iconst_5,
            Instruction::Istore_w(0),
            Instruction::Iinc_w(0, 2),
            Instruction::Lconst_1,
            Instruction::Lstore_w(1),
            Instruction::Lload_w(1),
            Instruction::Pop2,
            Instruction::Fconst_1,
            Instruction::Fstore_w(3),
            Instruction::Fload_w(3),
            Instruction::Pop,
            Instruction::Dconst_1,
            Instruction::Dstore_w(4),
            Instruction::Dload_w(4),
            Instruction::Pop2,
            Instruction::Aconst_null,
            Instruction::Astore_w(6),
            Instruction::Aload_w(6),
            Instruction::Pop,
            Instruction::Iload_w(0),
            Instruction::Goto_w(5),
            Instruction::Ireturn,
        ],
    )?;
    assert!(
        super::super::lower::lower_method(sw_cls.class_file(), &sw_m).is_some(),
        "RegStackAndWide must lower in reg_vm"
    );
    let stack_wide = thread
        .execute(&sw_cls, &sw_m, &[] as &[Value])
        .await
        .expect("RegStackAndWide execution failed");
    assert_eq!(stack_wide, Some(Value::Int(7)));

    // Non-null Athrow, CheckCast ClassCastException, Aastore ArrayStoreException,
    // GetField/PutField NPE, and Multianewarray fallback.
    let mut ecp = ConstantPool::default();
    let e_this = ecp.add_class("RegFaults")?;
    let e_super = ecp.add_class("java/lang/Object")?;
    let e_str = ecp.add_class("java/lang/String")?;
    let e_rte = ecp.add_class("java/lang/RuntimeException")?;
    let e_arr2d = ecp.add_class("[[I")?;
    let e_obj_init = ecp.add_method_ref(e_super, "<init>", "()V")?;
    let e_rte_init = ecp.add_method_ref(e_rte, "<init>", "()V")?;
    let e_field = ecp.add_field_ref(e_this, "x", "I")?;
    let e_code = ecp.add_utf8("Code")?;
    let mk_e = |cp: &mut ConstantPool<'_>,
                name: &str,
                desc: &str,
                code: Vec<Instruction>|
     -> Result<ristretto_classfile::Method> {
        Ok(ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: cp.add_utf8(name)?,
            descriptor_index: cp.add_utf8(desc)?,
            attributes: vec![Attribute::Code {
                name_index: e_code,
                max_stack: 6,
                max_locals: 2,
                code,
                exception_table: Vec::new(),
                attributes: Vec::new(),
            }],
        })
    };
    let e_fields = vec![Field {
        access_flags: FieldAccessFlags::PUBLIC,
        name_index: ecp.add_utf8("x")?,
        descriptor_index: ecp.add_utf8("I")?,
        field_type: FieldType::Base(BaseType::Int),
        attributes: Vec::new(),
    }];
    let e_methods = vec![
        mk_e(
            &mut ecp,
            "throwRte",
            "()V",
            vec![
                Instruction::New(e_rte),
                Instruction::Dup,
                Instruction::Invokespecial(e_rte_init),
                Instruction::Athrow,
            ],
        )?,
        mk_e(
            &mut ecp,
            "badCast",
            "()V",
            vec![
                Instruction::New(e_super),
                Instruction::Dup,
                Instruction::Invokespecial(e_obj_init),
                Instruction::Checkcast(e_str),
                Instruction::Pop,
                Instruction::Return,
            ],
        )?,
        mk_e(
            &mut ecp,
            "badStore",
            "()V",
            vec![
                Instruction::Iconst_1,
                Instruction::Anewarray(e_str),
                Instruction::Iconst_0,
                Instruction::New(e_super),
                Instruction::Dup,
                Instruction::Invokespecial(e_obj_init),
                Instruction::Aastore,
                Instruction::Return,
            ],
        )?,
        mk_e(
            &mut ecp,
            "nullGet",
            "()I",
            vec![
                Instruction::Aconst_null,
                Instruction::Getfield(e_field),
                Instruction::Ireturn,
            ],
        )?,
        mk_e(
            &mut ecp,
            "multi",
            "()I",
            vec![
                Instruction::Iconst_2,
                Instruction::Iconst_3,
                Instruction::Multianewarray(e_arr2d, 2),
                Instruction::Arraylength,
                Instruction::Ireturn,
            ],
        )?,
    ];
    let e_class = Class::from(
        None,
        ClassFile {
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            constant_pool: ecp,
            this_class: e_this,
            super_class: e_super,
            fields: e_fields,
            methods: e_methods,
            ..Default::default()
        },
    )?;
    e_class.set_parent(Some(thread.class("java/lang/Object").await?))?;
    vm.class_loader()
        .read()
        .await
        .register(Arc::clone(&e_class))
        .await?;
    for fname in ["throwRte", "badCast", "badStore"] {
        let m = e_class.try_get_method(fname, "()V")?;
        assert!(thread.execute(&e_class, &m, &[] as &[Value]).await.is_err());
    }
    let m_null_get = e_class.try_get_method("nullGet", "()I")?;
    assert!(
        thread
            .execute(&e_class, &m_null_get, &[] as &[Value])
            .await
            .is_err()
    );
    let m_multi = e_class.try_get_method("multi", "()I")?;
    assert!(
        super::super::lower::lower_method(e_class.class_file(), &m_multi).is_some(),
        "RegFaults::multi must lower in reg_vm"
    );
    let multi_res = thread
        .execute(&e_class, &m_multi, &[] as &[Value])
        .await
        .expect("RegFaults::multi execution failed");
    assert_eq!(multi_res, Some(Value::Int(2)));

    Ok(())
}

#[test]
fn osr_headers_capture_virtual_load_loop_headers() -> Result<()> {
    use ristretto_classfile::attributes::{Attribute, Instruction, MaxLocals, MaxStack};
    use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, MethodAccessFlags};
    use ristretto_classloader::Class;

    let mut cp = ConstantPool::default();
    let this_cls = cp.add_class("OsrLoopHeader")?;
    let super_cls = cp.add_class("java/lang/Object")?;
    let code_idx = cp.add_utf8("Code")?;
    let name_idx = cp.add_utf8("loopSum")?;
    let desc_idx = cp.add_utf8("(I)I")?;
    // Standard Java loop whose header starts with a virtual local load (`iload_0`):
    //  idx 0 (bci 0): iconst_0
    //  idx 1 (bci 1): istore_1
    //  idx 2 (bci 2): iload_0      <-- empty-stack loop header! (zero RegOps emitted!)
    //  idx 3 (bci 3): ifle -> 16
    //  idx 4 (bci 6): iload_1
    //  idx 5 (bci 7): iload_0
    //  idx 6 (bci 8): iadd
    //  idx 7 (bci 9): istore_1
    //  idx 8 (bci 10): iinc 0 -1
    //  idx 9 (bci 13): goto -> 2
    //  idx 10 (bci 16): iload_1
    //  idx 11 (bci 17): ireturn
    let code = vec![
        Instruction::Iconst_0,
        Instruction::Istore_1,
        Instruction::Iload_0,
        Instruction::Ifle(13),
        Instruction::Iload_1,
        Instruction::Iload_0,
        Instruction::Iadd,
        Instruction::Istore_1,
        Instruction::Iinc(0, -1),
        Instruction::Goto(-11),
        Instruction::Iload_1,
        Instruction::Ireturn,
    ];
    let max_stack = code.max_stack(&cp)?;
    let mut method_def = ristretto_classfile::Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        name_index: name_idx,
        descriptor_index: desc_idx,
        attributes: Vec::new(),
    };
    let max_locals = code.max_locals(&cp, &method_def)?;
    method_def.attributes.push(Attribute::Code {
        name_index: code_idx,
        max_stack,
        max_locals,
        code,
        exception_table: Vec::new(),
        attributes: Vec::new(),
    });
    let class = Class::from(
        None,
        ClassFile {
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            constant_pool: cp,
            this_class: this_cls,
            super_class: super_cls,
            methods: vec![method_def],
            ..Default::default()
        },
    )?;
    let method = class.try_get_method("loopSum", "(I)I")?;
    let prog = super::super::lower::lower_method(class.class_file(), &method)
        .expect("loopSum must lower to RegProgram");
    let header_pc = prog
        .entry_pc(2, 0)
        .expect("empty-stack loop header at jvm_idx=2 must have a canonical reg_pc");
    assert!(
        !prog.sync_slots_at(header_pc).is_empty(),
        "virtual iload_0 leaves a non-empty sync stack on the first lowered RegOp"
    );
    assert_eq!(
        prog.osr_header_jvm_idx(header_pc),
        Some(2),
        "osr_headers must still expose exact empty-stack jvm_idx=2 for OSR"
    );
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "verifies try_resolve_reg_poly_mh across LinkToSpecial/Virtual/Interface/Static/InvokeBasic with virtual, interface, static, and field MemberNames"
)]
#[tokio::test]
async fn reg_poly_mh_validates_poly_kind_and_enforces_special_dispatch() -> Result<()> {
    use super::super::ir::{RegCallSite, RegReturnKind};
    use super::support::{PolyMhKind, RegPolyMhAction, try_resolve_reg_poly_mh};
    use crate::JavaObject;
    use crate::local_variables::FrameValue;
    use ristretto_classfile::attributes::{Attribute, Instruction};
    use ristretto_classfile::{
        BaseType, ClassAccessFlags, ClassFile, ConstantPool, Field, FieldAccessFlags, FieldType,
        JAVA_8, JavaStr, MethodAccessFlags,
    };
    use ristretto_classloader::{Class, Object, Reference, Value};

    let (vm, thread) = crate::test::thread().await?;
    let gc = vm.garbage_collector();
    let object_cls = thread.class("java/lang/Object").await?;

    let make_int_method = |pool: &mut ConstantPool<'static>,
                           flags: MethodAccessFlags,
                           name: &str,
                           value: i8|
     -> Result<ristretto_classfile::Method> {
        let code_idx = pool.add_utf8("Code")?;
        let name_idx = pool.add_utf8(name)?;
        let desc_idx = pool.add_utf8("()I")?;
        Ok(ristretto_classfile::Method {
            access_flags: flags,
            name_index: name_idx,
            descriptor_index: desc_idx,
            attributes: vec![Attribute::Code {
                name_index: code_idx,
                max_stack: 1,
                max_locals: 1,
                code: vec![Instruction::Bipush(value), Instruction::Ireturn],
                exception_table: Vec::new(),
                attributes: Vec::new(),
            }],
        })
    };

    // Base class with virtual `id()I`, static `stat()I`, and int field `val`.
    let base_cls = {
        let mut pool = ConstantPool::default();
        let this_cls = pool.add_class("RegPolyBase")?;
        let super_cls = pool.add_class("java/lang/Object")?;
        let val_name = pool.add_utf8("val")?;
        let int_desc = pool.add_utf8("I")?;
        let id_m = make_int_method(&mut pool, MethodAccessFlags::PUBLIC, "id", 10)?;
        let stat_m = make_int_method(
            &mut pool,
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            "stat",
            55,
        )?;
        let cls = Class::from(
            None,
            ClassFile {
                version: JAVA_8,
                constant_pool: pool,
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                this_class: this_cls,
                super_class: super_cls,
                fields: vec![Field {
                    access_flags: FieldAccessFlags::PUBLIC,
                    name_index: val_name,
                    descriptor_index: int_desc,
                    field_type: FieldType::Base(BaseType::Int),
                    attributes: Vec::new(),
                }],
                methods: vec![id_m, stat_m],
                ..Default::default()
            },
        )?;
        cls.set_parent(Some(thread.class("java/lang/Object").await?))?;
        cls.finalize_field_layout()?;
        let _ = cls.begin_initialization(1)?;
        cls.complete_initialization()?;
        thread.register_class(cls.clone()).await?;
        cls
    };

    // Subclass overriding `id()I`.
    let sub_cls = {
        let mut pool = ConstantPool::default();
        let this_cls = pool.add_class("RegPolySub")?;
        let super_cls = pool.add_class("RegPolyBase")?;
        let id_m = make_int_method(&mut pool, MethodAccessFlags::PUBLIC, "id", 20)?;
        let cls = Class::from(
            None,
            ClassFile {
                version: JAVA_8,
                constant_pool: pool,
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                this_class: this_cls,
                super_class: super_cls,
                methods: vec![id_m],
                ..Default::default()
            },
        )?;
        cls.set_parent(Some(base_cls.clone()))?;
        cls.finalize_field_layout()?;
        let _ = cls.begin_initialization(1)?;
        cls.complete_initialization()?;
        thread.register_class(cls.clone()).await?;
        cls
    };

    // Interface with default `id()I` and implementor overriding `id()I`.
    let iface_cls = {
        let mut pool = ConstantPool::default();
        let this_cls = pool.add_class("RegPolyIface")?;
        let super_cls = pool.add_class("java/lang/Object")?;
        let id_m = make_int_method(&mut pool, MethodAccessFlags::PUBLIC, "id", 30)?;
        let cls = Class::from(
            None,
            ClassFile {
                version: JAVA_8,
                constant_pool: pool,
                access_flags: ClassAccessFlags::PUBLIC
                    | ClassAccessFlags::INTERFACE
                    | ClassAccessFlags::ABSTRACT,
                this_class: this_cls,
                super_class: super_cls,
                methods: vec![id_m],
                ..Default::default()
            },
        )?;
        cls.set_parent(Some(thread.class("java/lang/Object").await?))?;
        cls.finalize_field_layout()?;
        let _ = cls.begin_initialization(1)?;
        cls.complete_initialization()?;
        thread.register_class(cls.clone()).await?;
        cls
    };
    let impl_cls = {
        let mut pool = ConstantPool::default();
        let this_cls = pool.add_class("RegPolyImpl")?;
        let super_cls = pool.add_class("java/lang/Object")?;
        let iface_idx = pool.add_class("RegPolyIface")?;
        let id_m = make_int_method(&mut pool, MethodAccessFlags::PUBLIC, "id", 40)?;
        let cls = Class::from(
            None,
            ClassFile {
                version: JAVA_8,
                constant_pool: pool,
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                this_class: this_cls,
                super_class: super_cls,
                interfaces: vec![iface_idx],
                methods: vec![id_m],
                ..Default::default()
            },
        )?;
        cls.set_parent(Some(object_cls))?;
        cls.set_interfaces(vec![iface_cls.clone()])?;
        cls.finalize_field_layout()?;
        let _ = cls.begin_initialization(1)?;
        cls.complete_initialization()?;
        thread.register_class(cls.clone()).await?;
        cls
    };

    let lookup_cls = thread
        .class("java/lang/invoke/MethodHandles$Lookup")
        .await?;
    let impl_lookup = lookup_cls.static_value("IMPL_LOOKUP")?;
    let int_mirror = thread.class("int").await?.to_object(&thread).await?;
    let mt_void_int = thread
        .try_invoke(
            "java/lang/invoke/MethodType",
            "methodType(Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
            std::slice::from_ref(&int_mirror),
        )
        .await?;
    let base_mirror = base_cls.to_object(&thread).await?;
    let iface_mirror = iface_cls.to_object(&thread).await?;
    let id_str = "id".to_object(&thread).await?;

    let dmh_virtual = thread
        .try_invoke(
            lookup_cls.name(),
            "findVirtual(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
            &[
                impl_lookup.clone(),
                base_mirror.clone(),
                id_str.clone(),
                mt_void_int.clone(),
            ],
        )
        .await?;
    let dmh_iface = thread
        .try_invoke(
            lookup_cls.name(),
            "findVirtual(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
            &[
                impl_lookup.clone(),
                iface_mirror,
                id_str,
                mt_void_int.clone(),
            ],
        )
        .await?;
    let dmh_static = thread
        .try_invoke(
            lookup_cls.name(),
            "findStatic(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
            &[
                impl_lookup.clone(),
                base_mirror.clone(),
                "stat".to_object(&thread).await?,
                mt_void_int,
            ],
        )
        .await?;
    let dmh_getter = thread
        .try_invoke(
            lookup_cls.name(),
            "findGetter(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
            &[
                impl_lookup,
                base_mirror,
                "val".to_object(&thread).await?,
                int_mirror,
            ],
        )
        .await?;

    let mn_virtual = dmh_virtual.as_object_ref()?.value("member")?;
    let mn_iface = dmh_iface.as_object_ref()?.value("member")?;
    let mn_static = dmh_static.as_object_ref()?.value("member")?;
    let mn_getter = dmh_getter.as_object_ref()?.value("member")?;

    let mut sub_raw = Object::new_in_async(gc, sub_cls.clone()).await?;
    sub_raw.set_value("val", Value::Int(77))?;
    let sub_obj = Value::try_from_object_async(gc, sub_raw).await?;
    let impl_obj =
        Value::try_from_object_async(gc, Object::new_in_async(gc, impl_cls.clone()).await?).await?;

    let href_of = |v: &Value| -> FrameValue {
        let Value::Object(Some(o)) = v else {
            panic!("expected non-null object");
        };
        FrameValue::Object(o.heap_ref())
    };
    let site_int = RegCallSite {
        arg_start: 0,
        arg_len: 2,
        dst: Some(0),
        jvm_idx: 0,
        profile_idx: 0,
        has_return: true,
        return_kind: RegReturnKind::Int,
    };

    // 1. LinkToSpecial with InvokeVirtual MemberName on a Sub receiver MUST dispatch
    //    non-virtually to RegPolyBase.id (NOT RegPolySub.id).
    let regs_sub_virt = [href_of(&sub_obj), href_of(&mn_virtual)];
    let action = try_resolve_reg_poly_mh(
        &vm,
        gc,
        PolyMhKind::LinkToSpecial,
        &regs_sub_virt,
        0,
        &[0, 1],
        &site_int,
        false,
        false,
    );
    match action {
        Some(RegPolyMhAction::PushFrame { class, .. }) => {
            assert_eq!(class.name(), "RegPolyBase");
        }
        _ => panic!("LinkToSpecial with InvokeVirtual MemberName must resolve to RegPolyBase.id"),
    }

    // 2. LinkToVirtual with the exact same InvokeVirtual MemberName on Sub dispatches to RegPolySub.id.
    match try_resolve_reg_poly_mh(
        &vm,
        gc,
        PolyMhKind::LinkToVirtual,
        &regs_sub_virt,
        0,
        &[0, 1],
        &site_int,
        false,
        false,
    ) {
        Some(RegPolyMhAction::PushFrame { class, .. }) => {
            assert_eq!(class.name(), "RegPolySub");
        }
        _ => panic!("LinkToVirtual with InvokeVirtual MemberName must resolve to RegPolySub.id"),
    }

    // 3. LinkToSpecial with InvokeInterface MemberName on an Impl receiver MUST dispatch
    //    non-virtually to RegPolyIface.id (NOT RegPolyImpl.id).
    let regs_impl_iface = [href_of(&impl_obj), href_of(&mn_iface)];
    match try_resolve_reg_poly_mh(
        &vm,
        gc,
        PolyMhKind::LinkToSpecial,
        &regs_impl_iface,
        0,
        &[0, 1],
        &site_int,
        false,
        false,
    ) {
        Some(RegPolyMhAction::PushFrame { class, .. }) => {
            assert_eq!(class.name(), "RegPolyIface");
        }
        _ => {
            panic!("LinkToSpecial with InvokeInterface MemberName must resolve to RegPolyIface.id")
        }
    }

    // 4. LinkToInterface with the same InvokeInterface MemberName on Impl dispatches to RegPolyImpl.id.
    match try_resolve_reg_poly_mh(
        &vm,
        gc,
        PolyMhKind::LinkToInterface,
        &regs_impl_iface,
        0,
        &[0, 1],
        &site_int,
        false,
        false,
    ) {
        Some(RegPolyMhAction::PushFrame { class, .. }) => {
            assert_eq!(class.name(), "RegPolyImpl");
        }
        _ => {
            panic!("LinkToInterface with InvokeInterface MemberName must resolve to RegPolyImpl.id")
        }
    }

    // 5. Mismatched `(poly_kind, ref_kind)` pairs must return `None`:
    //    - LinkToInterface with InvokeVirtual MemberName -> None
    assert!(
        try_resolve_reg_poly_mh(
            &vm,
            gc,
            PolyMhKind::LinkToInterface,
            &regs_sub_virt,
            0,
            &[0, 1],
            &site_int,
            false,
            false,
        )
        .is_none()
    );
    //    - LinkToStatic with InvokeVirtual MemberName -> None
    assert!(
        try_resolve_reg_poly_mh(
            &vm,
            gc,
            PolyMhKind::LinkToStatic,
            &regs_sub_virt,
            0,
            &[0, 1],
            &site_int,
            false,
            false,
        )
        .is_none()
    );
    //    - LinkToVirtual with InvokeStatic MemberName -> None
    let regs_stat = [href_of(&mn_static)];
    assert!(
        try_resolve_reg_poly_mh(
            &vm,
            gc,
            PolyMhKind::LinkToVirtual,
            &regs_stat,
            0,
            &[0],
            &site_int,
            false,
            false,
        )
        .is_none()
    );
    //    - LinkToSpecial with InvokeStatic MemberName -> None
    assert!(
        try_resolve_reg_poly_mh(
            &vm,
            gc,
            PolyMhKind::LinkToSpecial,
            &regs_stat,
            0,
            &[0],
            &site_int,
            false,
            false,
        )
        .is_none()
    );
    //    - LinkToStatic with GetField MemberName -> None (field fast path is InvokeBasic-only)
    let regs_sub_getter = [href_of(&sub_obj), href_of(&mn_getter)];
    assert!(
        try_resolve_reg_poly_mh(
            &vm,
            gc,
            PolyMhKind::LinkToStatic,
            &regs_sub_getter,
            0,
            &[0, 1],
            &site_int,
            false,
            false,
        )
        .is_none()
    );
    //    - InvokeBasic with DirectMethodHandle$Accessor still executes the fast field read.
    let regs_invoke_getter = [href_of(&dmh_getter), href_of(&sub_obj)];
    match try_resolve_reg_poly_mh(
        &vm,
        gc,
        PolyMhKind::InvokeBasic,
        &regs_invoke_getter,
        0,
        &[0, 1],
        &site_int,
        false,
        false,
    ) {
        Some(RegPolyMhAction::Immediate(FrameValue::Int(77))) => {}
        _ => panic!("InvokeBasic with DirectMethodHandle$Accessor must read field value 77"),
    }

    //    - InvokeBasic with null receiver on GetField returns NullPointer; wrong receiver returns None.
    let regs_null_getter = [href_of(&dmh_getter), FrameValue::Object(HeapRef::NULL)];
    assert!(matches!(
        try_resolve_reg_poly_mh(
            &vm,
            gc,
            PolyMhKind::InvokeBasic,
            &regs_null_getter,
            0,
            &[0, 1],
            &site_int,
            false,
            false,
        ),
        Some(RegPolyMhAction::NullPointer)
    ));
    let regs_wrong_getter = [href_of(&dmh_getter), href_of(&impl_obj)];
    assert!(
        try_resolve_reg_poly_mh(
            &vm,
            gc,
            PolyMhKind::InvokeBasic,
            &regs_wrong_getter,
            0,
            &[0, 1],
            &site_int,
            false,
            false,
        )
        .is_none()
    );

    // 6. read_member_descriptor_to_buf across MethodType (uncached), String, nested/flat Object[],
    //    and fallback descriptor.
    let registry = ristretto_types::ClassRegistry::for_vm(&*vm)?;
    let int_mirror = thread.class("int").await?.to_object(&thread).await?;
    let long_mirror = thread.class("long").await?.to_object(&thread).await?;
    let str_mirror = thread
        .class("java/lang/String")
        .await?
        .to_object(&thread)
        .await?;
    let obj_mirror = thread
        .class("java/lang/Object")
        .await?
        .to_object(&thread)
        .await?;
    let cls_arr = thread.class("[Ljava/lang/Class;").await?;
    let obj_arr = thread.class("[Ljava/lang/Object;").await?;
    let mn_cls = {
        let mut pool = ConstantPool::default();
        let this_cls = pool.add_class("RegPolyDescHolder")?;
        let obj_cls_ref = pool.add_class("java/lang/Object")?;
        let f_type = pool.add_utf8("type")?;
        let d_obj = pool.add_utf8("Ljava/lang/Object;")?;
        let f_desc = pool.add_utf8("descriptor")?;
        let d_str = pool.add_utf8("Ljava/lang/String;")?;
        let cls = Class::from(
            None,
            ClassFile {
                version: JAVA_8,
                constant_pool: pool,
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                this_class: this_cls,
                super_class: obj_cls_ref,
                fields: vec![
                    Field {
                        access_flags: FieldAccessFlags::PUBLIC,
                        name_index: f_type,
                        descriptor_index: d_obj,
                        field_type: FieldType::Object(
                            JavaStr::cow_from_str("java/lang/Object").into_owned(),
                        ),
                        attributes: Vec::new(),
                    },
                    Field {
                        access_flags: FieldAccessFlags::PUBLIC,
                        name_index: f_desc,
                        descriptor_index: d_str,
                        field_type: FieldType::Object(
                            JavaStr::cow_from_str("java/lang/String").into_owned(),
                        ),
                        attributes: Vec::new(),
                    },
                ],
                ..Default::default()
            },
        )?;
        cls.set_parent(Some(thread.class("java/lang/Object").await?))?;
        cls.finalize_field_layout()?;
        cls
    };

    let read_desc =
        |type_val: Value, desc_val: Value| -> Result<Option<String>> {
            let mut obj = Object::new(mn_cls.clone())?;
            obj.set_value("type", type_val)?;
            obj.set_value("descriptor", desc_val)?;
            let mn = Value::new_object(gc, Reference::Object(obj));
            let Value::Object(Some(mn_gc)) = &mn else {
                panic!("expected MemberName object");
            };
            let mut buf = [0u8; 128];
            Ok(super::support::read_member_descriptor_to_buf(
                gc,
                &registry,
                mn_gc.heap_ref(),
                &mut buf,
            )
            .and_then(|n| {
                buf.get(..n)
                    .map(|s| String::from_utf8_lossy(s).into_owned())
            }))
        };

    // Uncached MethodType (clear methodDescriptor so it rebuilds from ptypes/rtype).
    let mt_uncached = thread
        .try_invoke(
            "java/lang/invoke/MethodType",
            "methodType(Ljava/lang/Class;Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
            &[int_mirror.clone(), str_mirror.clone()],
        )
        .await?;
    mt_uncached
        .as_object_mut()?
        .set_value("methodDescriptor", Value::Object(None))?;
    assert_eq!(
        read_desc(mt_uncached, Value::Object(None))?.as_deref(),
        Some("(Ljava/lang/String;)I")
    );

    // String type
    let s_desc = "(J)V".to_object(&thread).await?;
    assert_eq!(
        read_desc(s_desc.clone(), Value::Object(None))?.as_deref(),
        Some("(J)V")
    );

    // Nested Object[] `[rtype, Class[] ptypes]`
    let ptypes = Value::new_object(
        gc,
        Reference::try_from((cls_arr, vec![int_mirror.clone(), str_mirror.clone()]))?,
    );
    let nested = Value::new_object(
        gc,
        Reference::try_from((obj_arr.clone(), vec![obj_mirror.clone(), ptypes]))?,
    );
    assert_eq!(
        read_desc(nested, Value::Object(None))?.as_deref(),
        Some("(ILjava/lang/String;)Ljava/lang/Object;")
    );

    // Flat Object[] `[rtype, p0, p1]`
    let flat = Value::new_object(
        gc,
        Reference::try_from((
            obj_arr.clone(),
            vec![int_mirror.clone(), str_mirror, long_mirror],
        ))?,
    );
    assert_eq!(
        read_desc(flat, Value::Object(None))?.as_deref(),
        Some("(Ljava/lang/String;J)I")
    );

    // Empty array -> None, null type + fallback descriptor -> descriptor, both null -> None.
    let empty_arr = Value::new_object(gc, Reference::try_from((obj_arr, Vec::<Value>::new()))?);
    assert_eq!(read_desc(empty_arr, Value::Object(None))?, None);
    assert_eq!(
        read_desc(Value::Object(None), s_desc)?.as_deref(),
        Some("(J)V")
    );
    assert_eq!(read_desc(Value::Object(None), Value::Object(None))?, None);

    // 7. InvokeBasic GetStatic across Int, Long, Float, Double, Object(Some), Object(None).
    let static_holder = {
        let mut pool = ConstantPool::default();
        let this_cls = pool.add_class("RegPolyStaticFields")?;
        let obj_cls_ref = pool.add_class("java/lang/Object")?;
        let mut fields = Vec::new();
        for (fname, fdesc, ftype) in [
            ("si", "I", FieldType::Base(BaseType::Int)),
            ("sj", "J", FieldType::Base(BaseType::Long)),
            ("sf", "F", FieldType::Base(BaseType::Float)),
            ("sd", "D", FieldType::Base(BaseType::Double)),
            (
                "so",
                "Ljava/lang/Object;",
                FieldType::Object(JavaStr::cow_from_str("java/lang/Object").into_owned()),
            ),
            (
                "sn",
                "Ljava/lang/Object;",
                FieldType::Object(JavaStr::cow_from_str("java/lang/Object").into_owned()),
            ),
        ] {
            let ni = pool.add_utf8(fname)?;
            let di = pool.add_utf8(fdesc)?;
            fields.push(Field {
                access_flags: FieldAccessFlags::PUBLIC | FieldAccessFlags::STATIC,
                name_index: ni,
                descriptor_index: di,
                field_type: ftype,
                attributes: Vec::new(),
            });
        }
        let cls = Class::from(
            None,
            ClassFile {
                version: JAVA_8,
                constant_pool: pool,
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                this_class: this_cls,
                super_class: obj_cls_ref,
                fields,
                ..Default::default()
            },
        )?;
        cls.set_parent(Some(thread.class("java/lang/Object").await?))?;
        cls.finalize_field_layout()?;
        thread.register_class(cls.clone()).await?;
        cls.begin_initialization(thread.logical_thread_id())?;
        cls.complete_initialization()?;
        cls.set_static_value("si", Value::Int(123))?;
        cls.set_static_value("sj", Value::Long(456))?;
        cls.set_static_value("sf", Value::Float(1.25))?;
        cls.set_static_value("sd", Value::Double(2.5))?;
        cls.set_static_value("so", "hi".to_object(&thread).await?)?;
        cls.set_static_value("sn", Value::Object(None))?;
        cls
    };
    let sh_mirror = static_holder.to_object(&thread).await?;
    let impl_lookup2 = lookup_cls.static_value("IMPL_LOOKUP")?;
    let float_mirror = thread.class("float").await?.to_object(&thread).await?;
    let double_mirror = thread.class("double").await?.to_object(&thread).await?;
    let long_mirror2 = thread.class("long").await?.to_object(&thread).await?;
    for (fname, fmirror, ret_kind) in [
        ("si", int_mirror, RegReturnKind::Int),
        ("sj", long_mirror2, RegReturnKind::Long),
        ("sf", float_mirror, RegReturnKind::Float),
        ("sd", double_mirror, RegReturnKind::Double),
        ("so", obj_mirror.clone(), RegReturnKind::Object),
        ("sn", obj_mirror, RegReturnKind::Object),
    ] {
        let sg = thread
            .try_invoke(
                lookup_cls.name(),
                "findStaticGetter(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup2.clone(),
                    sh_mirror.clone(),
                    fname.to_object(&thread).await?,
                    fmirror,
                ],
            )
            .await?;
        let site = RegCallSite {
            arg_start: 0,
            arg_len: 1,
            dst: Some(0),
            jvm_idx: 0,
            profile_idx: 0,
            has_return: true,
            return_kind: ret_kind,
        };
        let regs_sg = [href_of(&sg)];
        assert!(matches!(
            try_resolve_reg_poly_mh(
                &vm,
                gc,
                PolyMhKind::InvokeBasic,
                &regs_sg,
                0,
                &[0],
                &site,
                false,
                false,
            ),
            Some(RegPolyMhAction::Immediate(_))
        ));
    }

    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end regression test builds custom-loader subclasses, unloads U1, verifies TypeTable type_id recycling, and dispatches virtual/interface calls through reg_vm"
)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reg_vm_unloads_classes_without_recycled_type_id_ic_confusion() -> Result<()> {
    use crate::ConfigurationBuilder;
    use ristretto_classfile::attributes::Attribute;
    use ristretto_classfile::{
        ClassAccessFlags, ClassFile, ConstantPool, Field, FieldAccessFlags, FieldType,
    };
    use ristretto_classloader::{ClassLoader, Value};
    use ristretto_types::ClassRegistry;
    use std::sync::OnceLock;

    let vm = VM::new(ConfigurationBuilder::default().build()?).await?;
    assert!(
        vm.is_jit_enabled(),
        "default multi-thread VM runs Tier-0 reg_vm with CallSiteProfile tracking enabled"
    );
    let thread = vm.primordial_thread().await?;
    let gc = vm.garbage_collector();
    let object_class = thread.class("java/lang/Object").await?;

    // Permanent interface `RegUnloadIface` with abstract method `ifaceVal()I`.
    let iface = {
        let mut cp = ConstantPool::default();
        let this_class = cp.add_class("RegUnloadIface")?;
        let super_class = cp.add_class("java/lang/Object")?;
        let m_name = cp.add_utf8("ifaceVal")?;
        let m_desc = cp.add_utf8("()I")?;
        let cls = Class::from(
            None,
            ClassFile {
                access_flags: ClassAccessFlags::PUBLIC
                    | ClassAccessFlags::INTERFACE
                    | ClassAccessFlags::ABSTRACT,
                constant_pool: cp,
                this_class,
                super_class,
                methods: vec![ristretto_classfile::Method {
                    access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::ABSTRACT,
                    name_index: m_name,
                    descriptor_index: m_desc,
                    attributes: Vec::new(),
                }],
                ..Default::default()
            },
        )?;
        cls.set_parent(Some(object_class.clone()))?;
        cls.finalize_field_layout()?;
        thread.register_class(cls.clone()).await?;
        cls
    };

    // Permanent base class `RegUnloadBase` implementing `RegUnloadIface`.
    let base = {
        let mut cp = ConstantPool::default();
        let this_class = cp.add_class("RegUnloadBase")?;
        let super_class = cp.add_class("java/lang/Object")?;
        let iface_cp = cp.add_class("RegUnloadIface")?;
        let code_name = cp.add_utf8("Code")?;
        let val_name = cp.add_utf8("val")?;
        let iface_name = cp.add_utf8("ifaceVal")?;
        let desc = cp.add_utf8("()I")?;
        let cls = Class::from(
            None,
            ClassFile {
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                constant_pool: cp,
                this_class,
                super_class,
                interfaces: vec![iface_cp],
                methods: vec![
                    ristretto_classfile::Method {
                        access_flags: MethodAccessFlags::PUBLIC,
                        name_index: val_name,
                        descriptor_index: desc,
                        attributes: vec![Attribute::Code {
                            name_index: code_name,
                            max_stack: 1,
                            max_locals: 1,
                            code: vec![Instruction::Iconst_0, Instruction::Ireturn],
                            exception_table: Vec::new(),
                            attributes: Vec::new(),
                        }],
                    },
                    ristretto_classfile::Method {
                        access_flags: MethodAccessFlags::PUBLIC,
                        name_index: iface_name,
                        descriptor_index: desc,
                        attributes: vec![Attribute::Code {
                            name_index: code_name,
                            max_stack: 1,
                            max_locals: 1,
                            code: vec![Instruction::Iconst_0, Instruction::Ireturn],
                            exception_table: Vec::new(),
                            attributes: Vec::new(),
                        }],
                    },
                ],
                ..Default::default()
            },
        )?;
        cls.set_parent(Some(object_class.clone()))?;
        cls.set_interfaces(vec![iface.clone()])?;
        cls.finalize_field_layout()?;
        thread.register_class(cls.clone()).await?;
        cls
    };

    // Permanent caller `RegUnloadCaller` executing virtual and interface calls through `reg_vm`.
    let caller = {
        let mut cp = ConstantPool::default();
        let this_class = cp.add_class("RegUnloadCaller")?;
        let super_class = cp.add_class("java/lang/Object")?;
        let base_cp = cp.add_class("RegUnloadBase")?;
        let iface_cp = cp.add_class("RegUnloadIface")?;
        let val_ref = cp.add_method_ref(base_cp, "val", "()I")?;
        let iface_ref = cp.add_interface_method_ref(iface_cp, "ifaceVal", "()I")?;
        let code_name = cp.add_utf8("Code")?;
        let virt_name = cp.add_utf8("callVirtual")?;
        let virt_desc = cp.add_utf8("(LRegUnloadBase;)I")?;
        let iface_call_name = cp.add_utf8("callInterface")?;
        let iface_call_desc = cp.add_utf8("(LRegUnloadIface;)I")?;
        let cls = Class::from(
            None,
            ClassFile {
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                constant_pool: cp,
                this_class,
                super_class,
                methods: vec![
                    ristretto_classfile::Method {
                        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                        name_index: virt_name,
                        descriptor_index: virt_desc,
                        attributes: vec![Attribute::Code {
                            name_index: code_name,
                            max_stack: 2,
                            max_locals: 1,
                            code: vec![
                                Instruction::Aload_0,
                                Instruction::Invokevirtual(val_ref),
                                Instruction::Ireturn,
                            ],
                            exception_table: Vec::new(),
                            attributes: Vec::new(),
                        }],
                    },
                    ristretto_classfile::Method {
                        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                        name_index: iface_call_name,
                        descriptor_index: iface_call_desc,
                        attributes: vec![Attribute::Code {
                            name_index: code_name,
                            max_stack: 2,
                            max_locals: 1,
                            code: vec![
                                Instruction::Aload_0,
                                Instruction::Invokeinterface(iface_ref, 1),
                                Instruction::Ireturn,
                            ],
                            exception_table: Vec::new(),
                            attributes: Vec::new(),
                        }],
                    },
                ],
                ..Default::default()
            },
        )?;
        cls.set_parent(Some(object_class.clone()))?;
        cls.finalize_field_layout()?;
        thread.register_class(cls.clone()).await?;
        cls
    };
    assert!(!caller.is_unloadable());
    let call_virtual = caller.try_get_method("callVirtual", "(LRegUnloadBase;)I")?;
    let call_interface = caller.try_get_method("callInterface", "(LRegUnloadIface;)I")?;

    let cl_class = thread.class("java/lang/ClassLoader").await?;

    // Helper to define an unloadable subclass of `RegUnloadBase` in a fresh custom `ClassLoader`.
    let define_unloadable = |loader: &Arc<ClassLoader>,
                             name: &str,
                             with_extra_fields: bool,
                             virt_ret: i32,
                             iface_ret: i32|
     -> Result<Arc<Class>> {
        let mut cp = ConstantPool::default();
        let this_class = cp.add_class(name)?;
        let super_class = cp.add_class("RegUnloadBase")?;
        let code_name = cp.add_utf8("Code")?;
        let val_name = cp.add_utf8("val")?;
        let iface_name = cp.add_utf8("ifaceVal")?;
        let desc = cp.add_utf8("()I")?;
        let mut fields = Vec::new();
        let val_code = if with_extra_fields {
            let pad_name = cp.add_utf8("pad")?;
            let pad_desc = cp.add_utf8("J")?;
            let tag_name = cp.add_utf8("tag")?;
            let tag_desc = cp.add_utf8("I")?;
            let tag_ref = cp.add_field_ref(this_class, "tag", "I")?;
            fields.push(Field {
                access_flags: FieldAccessFlags::PUBLIC,
                name_index: pad_name,
                descriptor_index: pad_desc,
                field_type: FieldType::Base(BaseType::Long),
                attributes: Vec::new(),
            });
            fields.push(Field {
                access_flags: FieldAccessFlags::PUBLIC,
                name_index: tag_name,
                descriptor_index: tag_desc,
                field_type: FieldType::Base(BaseType::Int),
                attributes: Vec::new(),
            });
            vec![
                Instruction::Aload_0,
                Instruction::Getfield(tag_ref),
                Instruction::Sipush(i16::try_from(virt_ret).expect("fits i16")),
                Instruction::Iadd,
                Instruction::Ireturn,
            ]
        } else {
            vec![
                Instruction::Sipush(i16::try_from(virt_ret).expect("fits i16")),
                Instruction::Ireturn,
            ]
        };
        let cls = Class::from(
            Some(Arc::downgrade(loader)),
            ClassFile {
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                constant_pool: cp,
                this_class,
                super_class,
                fields,
                methods: vec![
                    ristretto_classfile::Method {
                        access_flags: MethodAccessFlags::PUBLIC,
                        name_index: val_name,
                        descriptor_index: desc,
                        attributes: vec![Attribute::Code {
                            name_index: code_name,
                            max_stack: 2,
                            max_locals: 1,
                            code: val_code,
                            exception_table: Vec::new(),
                            attributes: Vec::new(),
                        }],
                    },
                    ristretto_classfile::Method {
                        access_flags: MethodAccessFlags::PUBLIC,
                        name_index: iface_name,
                        descriptor_index: desc,
                        attributes: vec![Attribute::Code {
                            name_index: code_name,
                            max_stack: 1,
                            max_locals: 1,
                            code: vec![
                                Instruction::Sipush(i16::try_from(iface_ret).expect("fits i16")),
                                Instruction::Ireturn,
                            ],
                            exception_table: Vec::new(),
                            attributes: Vec::new(),
                        }],
                    },
                ],
                ..Default::default()
            },
        )?;
        cls.set_parent(Some(base.clone()))?;
        cls.finalize_field_layout()?;
        Ok(cls)
    };

    // 1-3. Load U1 (with extra flat-heap fields) in custom loader L1, dispatch through `reg_vm`,
    //      unload L1/U1 via Full GC, and immediately bind U2 (0 extra fields — smaller flat-heap
    //      layout) to U1's recycled `TypeTable` slot. Pre-creating L2/U2 before Full GC removes
    //      `.await` yields between `unregister_type` and `u2.gc_type_id`, and retrying once if a
    //      JDK daemon thread (e.g. ReferenceHandler/Finalizer) lazily registers a class right after
    //      startup ensures deterministic `type_id` reuse under loaded CI runners.
    let mut reused = None;
    for attempt in 0..8usize {
        let u1_name = format!("RegUnloadSub1_{attempt}");
        let u2_name = format!("RegUnloadSub2_{attempt}");
        let (u1_tid, l1_ref) = {
            let java_l1 = GcObject::try_new_instance(gc, &cl_class)?;
            let java_l1_val = Value::Object(Some(java_l1.clone()));
            let l1 = ClassRegistry::loader(&*thread, &java_l1_val).await?;
            assert!(l1.is_unloadable());
            let u1 = define_unloadable(&l1, &u1_name, true, 100, 102)?;
            assert!(u1.is_unloadable());
            l1.register(u1.clone()).await?;
            ClassRegistry::for_vm(&*vm)?.register_unloadable_class(u1.clone());
            let u1_val_m = u1.try_get_method("val", "()I")?;

            let u1_obj = GcObject::try_new_instance(gc, &u1)?;
            let u1_val = Value::Object(Some(u1_obj));
            u1_val.as_object_mut()?.set_value("tag", Value::Int(11))?;
            let u1_tid = u1.gc_type_id(gc)?;

            // Pre-lower `call_virtual` and `call_interface` so `fast_dispatch` promotes both
            // straight into `reg_vm::execute_reg_batch` (bypassing the cold stack-dispatch gate).
            let _ = vm
                .reg_vm_cache()
                .get_or_lower(&vm, &caller, &call_virtual)
                .expect("callVirtual lowered");
            let _ = vm
                .reg_vm_cache()
                .get_or_lower(&vm, &caller, &call_interface)
                .expect("callInterface lowered");

            // Call twice (first call resolves method ref; second executes inside `reg_vm` IC path).
            for _ in 0..2 {
                assert_eq!(
                    thread
                        .execute(&caller, &call_virtual, std::slice::from_ref(&u1_val))
                        .await?,
                    Some(Value::Int(111))
                );
                assert_eq!(
                    thread
                        .execute(&caller, &call_interface, std::slice::from_ref(&u1_val))
                        .await?,
                    Some(Value::Int(102))
                );
            }

            // Permanent caller's `call_ics` must NOT pin unloadable receiver U1.
            let cached_virt = vm
                .reg_vm_cache()
                .get_or_lower(&vm, &caller, &call_virtual)
                .expect("callVirtual lowered");
            assert!(
                cached_virt.call_ics.iter().all(|c| c.get().is_none()),
                "permanent caller must not cache unloadable receiver in call_ics"
            );
            let cached_iface = vm
                .reg_vm_cache()
                .get_or_lower(&vm, &caller, &call_interface)
                .expect("callInterface lowered");
            assert!(
                cached_iface.call_ics.iter().all(|c| c.get().is_none()),
                "permanent caller must not cache unloadable interface receiver in call_ics"
            );
            // Ensure U1's own method was lowered into `RegVmCache` and will be evicted on unload.
            let _ = vm.reg_vm_cache().get_or_lower(&vm, &u1, &u1_val_m);
            assert!(vm.reg_vm_cache().contains_method(&u1_val_m));
            assert!(
                vm.reg_vm_cache()
                    .observed_call_receivers(&call_virtual, 1)
                    .contains(&u1_tid),
                "CallSiteProfile should have recorded U1 type_id before unloading"
            );

            drop(u1_val);
            drop(java_l1);
            drop(java_l1_val);
            (u1_tid, l1)
        };

        // Prepare L2/U2 before Full GC (without allocating a U2 instance or registering U2's
        // `TypeTable` ID yet) so `u2.gc_type_id(gc)` runs synchronously right after GC completes.
        let java_l2 = GcObject::try_new_instance(gc, &cl_class)?;
        let java_l2_val = Value::Object(Some(java_l2.clone()));
        let l2 = ClassRegistry::loader(&*thread, &java_l2_val).await?;
        let u2 = define_unloadable(&l2, &u2_name, false, 201, 202)?;
        l2.register(u2.clone()).await?;
        ClassRegistry::for_vm(&*vm)?.register_unloadable_class(u2.clone());

        // Full GC unloads L1/U1, prunes `RegVmCache`, and returns `u1_tid` to `TypeTable` free-list.
        gc.collect_full_async().await?;
        let u2_tid = u2.gc_type_id(gc)?;
        assert!(
            l1_ref.is_unloaded(),
            "custom ClassLoader L1 must be unloaded after Full GC"
        );
        assert!(
            !vm.reg_vm_cache()
                .observed_call_receivers(&call_virtual, 1)
                .contains(&u1_tid),
            "RegVmCache::on_classes_unloaded must evict CallSiteProfile entries referencing U1's type_id"
        );

        if u2_tid == u1_tid {
            let u2_obj = GcObject::try_new_instance(gc, &u2)?;
            let u2_val = Value::Object(Some(u2_obj));
            reused = Some((java_l2, java_l2_val, l2, u2_val, u2_tid));
            break;
        }
    }
    let (_java_l2, _java_l2_val, _l2, u2_val, u2_tid) =
        reused.expect("TypeTable must recycle U1's type_id for U2 to exercise type-id reuse");

    // 4. Re-lower into `reg_vm` and dispatch U2 through the permanent caller; must invoke U2's
    //    methods, never stale U1, even though U2 reused U1's `type_id`.
    let _ = vm
        .reg_vm_cache()
        .get_or_lower(&vm, &caller, &call_virtual)
        .expect("callVirtual re-lowered");
    let _ = vm
        .reg_vm_cache()
        .get_or_lower(&vm, &caller, &call_interface)
        .expect("callInterface re-lowered");
    for _ in 0..2 {
        assert_eq!(
            thread
                .execute(&caller, &call_virtual, std::slice::from_ref(&u2_val))
                .await?,
            Some(Value::Int(201))
        );
        assert_eq!(
            thread
                .execute(&caller, &call_interface, std::slice::from_ref(&u2_val))
                .await?,
            Some(Value::Int(202))
        );
    }

    // 5. Verify direct `call_ics` slot with a synthetic `OnceLock` check remains clean for unloadable U2.
    let cached_virt_after = vm
        .reg_vm_cache()
        .get_or_lower(&vm, &caller, &call_virtual)
        .expect("callVirtual re-lowered");
    assert!(
        cached_virt_after
            .call_ics
            .iter()
            .filter_map(OnceLock::get)
            .all(|ic| ic.receiver_type_id != u2_tid)
    );
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[expect(
    clippy::too_many_lines,
    reason = "builds synthetic classes with and without final instance fields to verify freeze_final_fields"
)]
async fn test_reg_vm_cached_method_sets_freeze_final_fields() -> Result<()> {
    use ristretto_classfile::attributes::Attribute;
    use ristretto_classfile::{
        CONSTRUCTOR_NAME, ClassAccessFlags, ClassFile, ConstantPool, Field, FieldAccessFlags,
    };

    let (vm, thread) = crate::test::thread().await?;
    let object_class = thread.class("java/lang/Object").await?;

    // Class with a final instance field.
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class("RegFinalFieldsClass")?;
    let super_class = cp.add_class("java/lang/Object")?;
    let obj_init = cp.add_method_ref(super_class, CONSTRUCTOR_NAME, "()V")?;
    let f_name = cp.add_utf8("x")?;
    let f_desc = cp.add_utf8("I")?;
    let f_ref = cp.add_field_ref(this_class, "x", "I")?;
    let init_name = cp.add_utf8(CONSTRUCTOR_NAME)?;
    let init_desc = cp.add_utf8("(I)V")?;
    let noop_name = cp.add_utf8("noop")?;
    let void_desc = cp.add_utf8("()V")?;
    let code_name = cp.add_utf8("Code")?;
    let with_final = Class::from(
        None,
        ClassFile {
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            constant_pool: cp,
            this_class,
            super_class,
            fields: vec![Field {
                access_flags: FieldAccessFlags::PUBLIC | FieldAccessFlags::FINAL,
                name_index: f_name,
                descriptor_index: f_desc,
                field_type: ristretto_classfile::FieldType::Base(BaseType::Int),
                attributes: Vec::new(),
            }],
            methods: vec![
                ristretto_classfile::Method {
                    access_flags: MethodAccessFlags::PUBLIC,
                    name_index: init_name,
                    descriptor_index: init_desc,
                    attributes: vec![Attribute::Code {
                        name_index: code_name,
                        max_stack: 2,
                        max_locals: 2,
                        code: vec![
                            Instruction::Aload_0,
                            Instruction::Invokespecial(obj_init),
                            Instruction::Aload_0,
                            Instruction::Iload_1,
                            Instruction::Putfield(f_ref),
                            Instruction::Return,
                        ],
                        exception_table: Vec::new(),
                        attributes: Vec::new(),
                    }],
                },
                ristretto_classfile::Method {
                    access_flags: MethodAccessFlags::PUBLIC,
                    name_index: noop_name,
                    descriptor_index: void_desc,
                    attributes: vec![Attribute::Code {
                        name_index: code_name,
                        max_stack: 0,
                        max_locals: 1,
                        code: vec![Instruction::Return],
                        exception_table: Vec::new(),
                        attributes: Vec::new(),
                    }],
                },
            ],
            ..Default::default()
        },
    )?;
    with_final.set_parent(Some(object_class.clone()))?;
    with_final.finalize_field_layout()?;
    thread.register_class(with_final.clone()).await?;

    let init_m = with_final.try_get_method(CONSTRUCTOR_NAME, "(I)V")?;
    let noop_m = with_final.try_get_method("noop", "()V")?;
    let cached_init = vm
        .reg_vm_cache()
        .get_or_lower(&vm, &with_final, &init_m)
        .expect("lowered <init>");
    let cached_noop = vm
        .reg_vm_cache()
        .get_or_lower(&vm, &with_final, &noop_m)
        .expect("lowered noop");
    assert!(
        cached_init.freeze_final_fields,
        "<init> on class with final instance fields must enable JLS §17.5 Release fence"
    );
    assert!(
        !cached_noop.freeze_final_fields,
        "non-<init> method must not enable freeze_final_fields"
    );

    // Class without final instance fields.
    let mut cp2 = ConstantPool::default();
    let this2 = cp2.add_class("RegNonFinalFieldsClass")?;
    let super2 = cp2.add_class("java/lang/Object")?;
    let obj_init2 = cp2.add_method_ref(super2, CONSTRUCTOR_NAME, "()V")?;
    let init_name2 = cp2.add_utf8(CONSTRUCTOR_NAME)?;
    let void_desc2 = cp2.add_utf8("()V")?;
    let code_name2 = cp2.add_utf8("Code")?;
    let without_final = Class::from(
        None,
        ClassFile {
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            constant_pool: cp2,
            this_class: this2,
            super_class: super2,
            methods: vec![ristretto_classfile::Method {
                access_flags: MethodAccessFlags::PUBLIC,
                name_index: init_name2,
                descriptor_index: void_desc2,
                attributes: vec![Attribute::Code {
                    name_index: code_name2,
                    max_stack: 1,
                    max_locals: 1,
                    code: vec![
                        Instruction::Aload_0,
                        Instruction::Invokespecial(obj_init2),
                        Instruction::Return,
                    ],
                    exception_table: Vec::new(),
                    attributes: Vec::new(),
                }],
            }],
            ..Default::default()
        },
    )?;
    without_final.set_parent(Some(object_class))?;
    without_final.finalize_field_layout()?;
    thread.register_class(without_final.clone()).await?;
    let init_m2 = without_final.try_get_method(CONSTRUCTOR_NAME, "()V")?;
    let cached_init2 = vm
        .reg_vm_cache()
        .get_or_lower(&vm, &without_final, &init_m2)
        .expect("lowered non-final <init>");
    assert!(!cached_init2.freeze_final_fields);
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[expect(
    clippy::too_many_lines,
    reason = "builds synthetic class exercising getfield/putfield/putstatic field-kind mismatch errors"
)]
async fn test_reg_vm_field_kind_mismatch_throws_icce_before_write_and_null_checks() -> Result<()> {
    use ristretto_classfile::attributes::Attribute;
    use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, Field, FieldAccessFlags};
    use ristretto_classloader::Value;

    let configuration = crate::ConfigurationBuilder::new()
        .interpreted(true)
        .verify_mode(crate::VerifyMode::None)
        .build()?;
    let vm = VM::new(configuration).await?;
    let thread = Thread::new(&Arc::downgrade(&vm), 1);
    let object_class = thread.class("java/lang/Object").await?;

    let mut cp = ConstantPool::default();
    let this_class = cp.add_class("RegFieldKindMismatchTest")?;
    let super_class = cp.add_class("java/lang/Object")?;
    let sf_name = cp.add_utf8("SF")?;
    let if_name = cp.add_utf8("IF")?;
    let i_desc = cp.add_utf8("I")?;
    let sf_ref = cp.add_field_ref(this_class, "SF", "I")?;
    let if_ref = cp.add_field_ref(this_class, "IF", "I")?;
    let code_name = cp.add_utf8("Code")?;

    let warm_static_name = cp.add_utf8("warmStatic")?;
    let warm_inst_name = cp.add_utf8("warmInst")?;
    let bad_getfield_name = cp.add_utf8("badGetField")?;
    let bad_putfield_name = cp.add_utf8("badPutField")?;
    let bad_putstatic_name = cp.add_utf8("badPutStatic")?;
    let i_ret = cp.add_utf8("()I")?;
    let obj_to_i = cp.add_utf8("(Ljava/lang/Object;)I")?;
    let obj_i_to_v = cp.add_utf8("(Ljava/lang/Object;I)V")?;
    let i_to_v = cp.add_utf8("(I)V")?;

    let cls = Class::from(
        None,
        ClassFile {
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            constant_pool: cp,
            this_class,
            super_class,
            fields: vec![
                Field {
                    access_flags: FieldAccessFlags::PUBLIC
                        | FieldAccessFlags::STATIC
                        | FieldAccessFlags::FINAL,
                    name_index: sf_name,
                    descriptor_index: i_desc,
                    field_type: ristretto_classfile::FieldType::Base(BaseType::Int),
                    attributes: Vec::new(),
                },
                Field {
                    access_flags: FieldAccessFlags::PUBLIC | FieldAccessFlags::FINAL,
                    name_index: if_name,
                    descriptor_index: i_desc,
                    field_type: ristretto_classfile::FieldType::Base(BaseType::Int),
                    attributes: Vec::new(),
                },
            ],
            methods: vec![
                ristretto_classfile::Method {
                    access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                    name_index: warm_static_name,
                    descriptor_index: i_ret,
                    attributes: vec![Attribute::Code {
                        name_index: code_name,
                        max_stack: 1,
                        max_locals: 0,
                        code: vec![Instruction::Getstatic(sf_ref), Instruction::Ireturn],
                        exception_table: Vec::new(),
                        attributes: Vec::new(),
                    }],
                },
                ristretto_classfile::Method {
                    access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                    name_index: warm_inst_name,
                    descriptor_index: obj_to_i,
                    attributes: vec![Attribute::Code {
                        name_index: code_name,
                        max_stack: 1,
                        max_locals: 1,
                        code: vec![
                            Instruction::Aload_0,
                            Instruction::Getfield(if_ref),
                            Instruction::Ireturn,
                        ],
                        exception_table: Vec::new(),
                        attributes: Vec::new(),
                    }],
                },
                ristretto_classfile::Method {
                    access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                    name_index: bad_getfield_name,
                    descriptor_index: obj_to_i,
                    attributes: vec![Attribute::Code {
                        name_index: code_name,
                        max_stack: 1,
                        max_locals: 1,
                        code: vec![
                            Instruction::Aload_0,
                            Instruction::Getfield(sf_ref),
                            Instruction::Ireturn,
                        ],
                        exception_table: Vec::new(),
                        attributes: Vec::new(),
                    }],
                },
                ristretto_classfile::Method {
                    access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                    name_index: bad_putfield_name,
                    descriptor_index: obj_i_to_v,
                    attributes: vec![Attribute::Code {
                        name_index: code_name,
                        max_stack: 2,
                        max_locals: 2,
                        code: vec![
                            Instruction::Aload_0,
                            Instruction::Iload_1,
                            Instruction::Putfield(sf_ref),
                            Instruction::Return,
                        ],
                        exception_table: Vec::new(),
                        attributes: Vec::new(),
                    }],
                },
                ristretto_classfile::Method {
                    access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                    name_index: bad_putstatic_name,
                    descriptor_index: i_to_v,
                    attributes: vec![Attribute::Code {
                        name_index: code_name,
                        max_stack: 1,
                        max_locals: 1,
                        code: vec![
                            Instruction::Iload_0,
                            Instruction::Putstatic(if_ref),
                            Instruction::Return,
                        ],
                        exception_table: Vec::new(),
                        attributes: Vec::new(),
                    }],
                },
            ],
            ..Default::default()
        },
    )?;
    cls.set_parent(Some(object_class))?;
    cls.finalize_field_layout()?;
    thread.register_class(cls.clone()).await?;
    thread.initialize_class(&cls).await?;

    // Warm field_refs cache entries for SF and IF so reg_vm hits the cached fast paths.
    let warm_static = cls.try_get_method("warmStatic", "()I")?;
    let warm_inst = cls.try_get_method("warmInst", "(Ljava/lang/Object;)I")?;
    assert_eq!(
        thread.execute(&cls, &warm_static, &[] as &[Value]).await?,
        Some(Value::Int(0))
    );
    let inst = Value::Object(Some(GcObject::try_new_instance(
        vm.garbage_collector(),
        &cls,
    )?));
    assert_eq!(
        thread.execute(&cls, &warm_inst, &[inst]).await?,
        Some(Value::Int(0))
    );

    let is_icce = |err: &crate::Error| {
        matches!(
            err,
            crate::Error::JavaError(crate::JavaError::IncompatibleClassChangeError(_))
        ) || matches!(
            err,
            crate::Error::Throwable(t)
                if t.as_object_ref()
                    .is_ok_and(|o| o.class().name() == "java/lang/IncompatibleClassChangeError")
        )
    };

    // 1. getfield on static field with NULL receiver -> IncompatibleClassChangeError (NOT NPE).
    let getfield_method = cls.try_get_method("badGetField", "(Ljava/lang/Object;)I")?;
    let err = thread
        .execute(&cls, &getfield_method, &[Value::Object(None)])
        .await
        .expect_err("getfield on static field must fail");
    assert!(
        is_icce(&err),
        "expected IncompatibleClassChangeError, got {err:?}"
    );

    // 2. putfield on static final field with NULL receiver -> IncompatibleClassChangeError (NOT IllegalAccessError/NPE).
    let putfield_method = cls.try_get_method("badPutField", "(Ljava/lang/Object;I)V")?;
    let err = thread
        .execute(
            &cls,
            &putfield_method,
            &[Value::Object(None), Value::Int(1)],
        )
        .await
        .expect_err("putfield on static final field must fail");
    assert!(
        is_icce(&err),
        "expected IncompatibleClassChangeError, got {err:?}"
    );

    // 3. putstatic on instance final field -> IncompatibleClassChangeError (NOT IllegalAccessError).
    let putstatic_method = cls.try_get_method("badPutStatic", "(I)V")?;
    let err = thread
        .execute(&cls, &putstatic_method, &[Value::Int(1)])
        .await
        .expect_err("putstatic on instance final field must fail");
    assert!(
        is_icce(&err),
        "expected IncompatibleClassChangeError, got {err:?}"
    );
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[expect(
    clippy::too_many_lines,
    reason = "builds synthetic class warming field, alloc, method, and ldc caches before invalidating them"
)]
async fn test_reg_vm_invalidated_caches_bail_out_to_async_fallback() -> Result<()> {
    use super::super::ir::InvokeOpKind;
    use super::support::{
        RegInvokeMiss, can_inline_call_in_reg_vm, resolve_invoke_ic_miss, try_resolve_field_sync,
        try_resolve_ldc_sync, try_resolve_new_sync,
    };
    use ristretto_classfile::attributes::Attribute;
    use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, Field, FieldAccessFlags};
    use ristretto_classloader::Value;

    let configuration = crate::ConfigurationBuilder::new()
        .interpreted(true)
        .verify_mode(crate::VerifyMode::None)
        .build()?;
    let vm = VM::new(configuration).await?;
    let thread = Thread::new(&Arc::downgrade(&vm), 1);
    let object_class = thread.class("java/lang/Object").await?;

    let mut cp = ConstantPool::default();
    let this_class = cp.add_class("RegInvalidationTest")?;
    let super_class = cp.add_class("java/lang/Object")?;
    let sf_name = cp.add_utf8("S")?;
    let i_desc = cp.add_utf8("I")?;
    let sf_ref = cp.add_field_ref(this_class, "S", "I")?;
    let helper_ref = cp.add_method_ref(this_class, "helper", "()I")?;
    let str_idx = cp.add_string("cached-str")?;
    let code_name = cp.add_utf8("Code")?;
    let read_field_name = cp.add_utf8("readField")?;
    let alloc_obj_name = cp.add_utf8("allocObj")?;
    let call_helper_name = cp.add_utf8("callHelper")?;
    let helper_name = cp.add_utf8("helper")?;
    let load_str_name = cp.add_utf8("loadStr")?;
    let i_ret = cp.add_utf8("()I")?;
    let obj_ret = cp.add_utf8("()Ljava/lang/Object;")?;

    let cls = Class::from(
        None,
        ClassFile {
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            constant_pool: cp,
            this_class,
            super_class,
            fields: vec![Field {
                access_flags: FieldAccessFlags::PUBLIC | FieldAccessFlags::STATIC,
                name_index: sf_name,
                descriptor_index: i_desc,
                field_type: ristretto_classfile::FieldType::Base(BaseType::Int),
                attributes: Vec::new(),
            }],
            methods: vec![
                ristretto_classfile::Method {
                    access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                    name_index: read_field_name,
                    descriptor_index: i_ret,
                    attributes: vec![Attribute::Code {
                        name_index: code_name,
                        max_stack: 1,
                        max_locals: 0,
                        code: vec![Instruction::Getstatic(sf_ref), Instruction::Ireturn],
                        exception_table: Vec::new(),
                        attributes: Vec::new(),
                    }],
                },
                ristretto_classfile::Method {
                    access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                    name_index: alloc_obj_name,
                    descriptor_index: obj_ret,
                    attributes: vec![Attribute::Code {
                        name_index: code_name,
                        max_stack: 1,
                        max_locals: 0,
                        code: vec![Instruction::New(this_class), Instruction::Areturn],
                        exception_table: Vec::new(),
                        attributes: Vec::new(),
                    }],
                },
                ristretto_classfile::Method {
                    access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                    name_index: call_helper_name,
                    descriptor_index: i_ret,
                    attributes: vec![Attribute::Code {
                        name_index: code_name,
                        max_stack: 1,
                        max_locals: 0,
                        code: vec![Instruction::Invokestatic(helper_ref), Instruction::Ireturn],
                        exception_table: Vec::new(),
                        attributes: Vec::new(),
                    }],
                },
                ristretto_classfile::Method {
                    access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                    name_index: helper_name,
                    descriptor_index: i_ret,
                    attributes: vec![Attribute::Code {
                        name_index: code_name,
                        max_stack: 1,
                        max_locals: 0,
                        code: vec![Instruction::Bipush(42), Instruction::Ireturn],
                        exception_table: Vec::new(),
                        attributes: Vec::new(),
                    }],
                },
                ristretto_classfile::Method {
                    access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                    name_index: load_str_name,
                    descriptor_index: obj_ret,
                    attributes: vec![Attribute::Code {
                        name_index: code_name,
                        max_stack: 1,
                        max_locals: 0,
                        code: vec![
                            Instruction::Ldc(u8::try_from(str_idx).expect("fits u8")),
                            Instruction::Areturn,
                        ],
                        exception_table: Vec::new(),
                        attributes: Vec::new(),
                    }],
                },
            ],
            ..Default::default()
        },
    )?;
    cls.set_parent(Some(object_class))?;
    cls.finalize_field_layout()?;
    thread.register_class(cls.clone()).await?;
    thread.initialize_class(&cls).await?;

    let read_m = cls.try_get_method("readField", "()I")?;
    let alloc_m = cls.try_get_method("allocObj", "()Ljava/lang/Object;")?;
    let call_m = cls.try_get_method("callHelper", "()I")?;
    let ldc_m = cls.try_get_method("loadStr", "()Ljava/lang/Object;")?;

    // Warm all four methods in reg_vm so their tables/ICs are populated.
    let no_args: &[Value] = &[];
    assert_eq!(
        thread.execute(&cls, &read_m, no_args).await?,
        Some(Value::Int(0))
    );
    assert!(thread.execute(&cls, &alloc_m, no_args).await?.is_some());
    assert_eq!(
        thread.execute(&cls, &call_m, no_args).await?,
        Some(Value::Int(42))
    );
    assert!(thread.execute(&cls, &ldc_m, no_args).await?.is_some());

    let cached_read = vm
        .reg_vm_cache()
        .get_or_lower(&vm, &cls, &read_m)
        .expect("read");
    let cached_alloc = vm
        .reg_vm_cache()
        .get_or_lower(&vm, &cls, &alloc_m)
        .expect("alloc");
    let cached_call = vm
        .reg_vm_cache()
        .get_or_lower(&vm, &cls, &call_m)
        .expect("call");
    let cached_ldc = vm
        .reg_vm_cache()
        .get_or_lower(&vm, &cls, &ldc_m)
        .expect("ldc");
    // Ensure `cached_ldc.resolved_constants` is populated before invalidation.
    assert!(try_resolve_ldc_sync(&vm, &cls, &ldc_m, &cached_ldc, str_idx).is_some());
    assert!(cached_ldc.resolved_constants.get().is_some());

    // Invalidate reference tables first (while `cached.invalidated` is still false) and verify
    // `try_resolve_ldc_sync` rejects the invalidated `resolved_constants` table on its own.
    vm.field_ref_cache().clear();
    vm.alloc_ref_cache().clear();
    vm.resolved_constants.clear();
    assert!(
        cached_ldc
            .resolved_constants
            .get()
            .expect("resolved_constants")
            .is_invalidated()
    );
    assert!(!cached_ldc.invalidated.load(Ordering::Acquire));
    assert!(try_resolve_ldc_sync(&vm, &cls, &ldc_m, &cached_ldc, str_idx).is_none());

    // Now invalidate method caches and reg_vm cache (simulating redefinition / class unloading).
    vm.invalidate_method_caches();

    assert!(cached_read.field_refs.is_invalidated());
    assert!(cached_alloc.alloc_refs.is_invalidated());
    assert!(cached_call.method_refs.is_invalidated());
    assert!(cached_call.invalidated.load(Ordering::Acquire));

    // All sync helpers on stale CachedRegMethod entries must reject invalidated caches.
    assert!(
        try_resolve_field_sync(&vm, &cls, &read_m, &cached_read.field_refs, sf_ref, true).is_none()
    );
    assert!(
        try_resolve_new_sync(
            &vm,
            vm.garbage_collector(),
            &cls,
            &alloc_m,
            &cached_alloc.alloc_refs,
            this_class
        )
        .is_none()
    );
    assert!(try_resolve_ldc_sync(&vm, &cls, &ldc_m, &cached_ldc, str_idx).is_none());
    assert!(!can_inline_call_in_reg_vm(&vm, &cached_call, false, false));
    assert!(matches!(
        resolve_invoke_ic_miss(
            &vm,
            vm.garbage_collector(),
            &cached_call,
            InvokeOpKind::Static,
            helper_ref,
            0,
            0,
            0,
            None,
        ),
        RegInvokeMiss::ExitAsync
    ));

    // Re-executing through the VM refreshes tables cleanly and produces the right results.
    assert_eq!(
        thread.execute(&cls, &read_m, no_args).await?,
        Some(Value::Int(0))
    );
    assert_eq!(
        thread.execute(&cls, &call_m, no_args).await?,
        Some(Value::Int(42))
    );
    assert!(thread.execute(&cls, &ldc_m, no_args).await?.is_some());
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[expect(
    clippy::too_many_lines,
    reason = "verifies nested operand mismatch, invalid athrow, and error-path slot/root cleanup"
)]
async fn test_reg_vm_nested_operand_mismatch_and_invalid_athrow_materialize_and_cleanup()
-> Result<()> {
    use super::{
        BatchExit, RegBatchOutcome, RegFrameEntry, cleanup_reg_window_on_error, execute_reg_batch,
        materialize_to_java_stack,
    };
    use ristretto_classfile::attributes::Attribute;
    use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool};
    use ristretto_classloader::Value;

    let configuration = crate::ConfigurationBuilder::new()
        .batch_compilation(false)
        .verify_mode(crate::VerifyMode::None)
        .build()?;
    let vm = VM::new(configuration).await?;
    assert!(
        vm.is_jit_enabled(),
        "multi-thread VM must execute through reg_vm"
    );
    let thread = vm.primordial_thread().await?;
    let object_class = thread.class("java/lang/Object").await?;

    let mut cp = ConstantPool::default();
    let this_class = cp.add_class("RegVmNestedFaultTest")?;
    let super_class = cp.add_class("java/lang/Object")?;
    let code_name = cp.add_utf8("Code")?;
    let outer_op_name = cp.add_utf8("outerBadOp")?;
    let inner_op_name = cp.add_utf8("innerBadOp")?;
    let outer_athrow_name = cp.add_utf8("outerBadAthrow")?;
    let inner_athrow_name = cp.add_utf8("innerBadAthrow")?;
    let obj_to_int = cp.add_utf8("(Ljava/lang/Object;)I")?;
    let obj_to_void = cp.add_utf8("(Ljava/lang/Object;)V")?;
    let inner_op_ref = cp.add_method_ref(this_class, "innerBadOp", "(Ljava/lang/Object;)I")?;
    let inner_athrow_ref =
        cp.add_method_ref(this_class, "innerBadAthrow", "(Ljava/lang/Object;)V")?;

    let cls = Class::from(
        None,
        ClassFile {
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            constant_pool: cp,
            this_class,
            super_class,
            methods: vec![
                ristretto_classfile::Method {
                    access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                    name_index: outer_op_name,
                    descriptor_index: obj_to_int,
                    attributes: vec![Attribute::Code {
                        name_index: code_name,
                        max_stack: 2,
                        max_locals: 1,
                        code: vec![
                            Instruction::Aload_0,
                            Instruction::Invokestatic(inner_op_ref),
                            Instruction::Ireturn,
                        ],
                        exception_table: Vec::new(),
                        attributes: Vec::new(),
                    }],
                },
                ristretto_classfile::Method {
                    access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                    name_index: inner_op_name,
                    descriptor_index: obj_to_int,
                    attributes: vec![Attribute::Code {
                        name_index: code_name,
                        max_stack: 2,
                        max_locals: 1,
                        // Operand type mismatch: iadd on an Object reference in local 0.
                        code: vec![
                            Instruction::Aload_0,
                            Instruction::Iconst_1,
                            Instruction::Iadd,
                            Instruction::Ireturn,
                        ],
                        exception_table: Vec::new(),
                        attributes: Vec::new(),
                    }],
                },
                ristretto_classfile::Method {
                    access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                    name_index: outer_athrow_name,
                    descriptor_index: obj_to_void,
                    attributes: vec![Attribute::Code {
                        name_index: code_name,
                        max_stack: 2,
                        max_locals: 1,
                        code: vec![
                            Instruction::Aload_0,
                            Instruction::Invokestatic(inner_athrow_ref),
                            Instruction::Return,
                        ],
                        exception_table: Vec::new(),
                        attributes: Vec::new(),
                    }],
                },
                ristretto_classfile::Method {
                    access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                    name_index: inner_athrow_name,
                    descriptor_index: obj_to_void,
                    attributes: vec![Attribute::Code {
                        name_index: code_name,
                        max_stack: 2,
                        max_locals: 1,
                        // Invalid athrow: throws an int constant instead of an object reference.
                        code: vec![Instruction::Iconst_1, Instruction::Athrow],
                        exception_table: Vec::new(),
                        attributes: Vec::new(),
                    }],
                },
            ],
            ..Default::default()
        },
    )?;
    cls.set_parent(Some(Arc::clone(&object_class)))?;
    cls.finalize_field_layout()?;
    thread.register_class(cls.clone()).await?;
    thread.initialize_class(&cls).await?;

    let outer_op_m = cls.try_get_method("outerBadOp", "(Ljava/lang/Object;)I")?;
    let inner_op_m = cls.try_get_method("innerBadOp", "(Ljava/lang/Object;)I")?;
    let outer_athrow_m = cls.try_get_method("outerBadAthrow", "(Ljava/lang/Object;)V")?;
    let inner_athrow_m = cls.try_get_method("innerBadAthrow", "(Ljava/lang/Object;)V")?;

    let obj = Value::Object(Some(GcObject::try_new_instance(
        vm.garbage_collector(),
        &object_class,
    )?));

    let assert_nested_internal_error = |err: crate::Error, expected_substr: &str| -> Result<()> {
        let crate::Error::Throwable(throwable) = err else {
            panic!("expected Java InternalError throwable, got {err:?}");
        };
        let obj = throwable.as_object_ref()?;
        assert_eq!(obj.class().name(), "java/lang/InternalError");
        let msg = obj.value("detailMessage")?.as_string()?;
        assert!(
            msg.contains(expected_substr),
            "expected detailMessage containing {expected_substr:?}, got {msg:?}"
        );
        // Both outer and nested inner reg_vm frames must have been materialized into the
        // stack trace (`depth == 2`).
        assert_eq!(obj.value("depth")?.as_i32()?, 2);
        Ok(())
    };

    // 1. End-to-end execution under VerifyMode::None: repeated nested faults must materialize
    //    nested frames into stack traces and never leak `reg_window` roots or `used_slots`.
    for _ in 0..8 {
        let err = thread
            .execute(&cls, &outer_op_m, std::slice::from_ref(&obj))
            .await
            .expect_err("iadd on object reference must fail");
        assert_nested_internal_error(err, "expected int, found reference")?;
        {
            let stack = thread.stack_for_test().read();
            assert!(stack.entries.is_empty());
            assert!(stack.reg_window.frames.is_empty());
            assert!(stack.reg_window.regs.is_empty());
            assert_eq!(stack.used_slots, 0);
        }

        let err = thread
            .execute(&cls, &outer_athrow_m, std::slice::from_ref(&obj))
            .await
            .expect_err("athrow on int must fail");
        assert_nested_internal_error(err, "expected reference, found int")?;
        {
            let stack = thread.stack_for_test().read();
            assert!(stack.entries.is_empty());
            assert!(stack.reg_window.frames.is_empty());
            assert!(stack.reg_window.regs.is_empty());
            assert_eq!(stack.used_slots, 0);
        }
    }

    // 2. White-box verification of `execute_reg_batch`: both nested faults must materialize the
    //    nested callee frame onto `stack.entries`, return `BatchExit::Fault`, and leave
    //    `reg_window` empty with exact `used_slots`.
    let gc = vm.garbage_collector();
    for (outer_m, expected_inner_name, has_return) in [
        (&outer_op_m, "innerBadOp", true),
        (&outer_athrow_m, "innerBadAthrow", false),
    ] {
        let outer_slots = crate::Frame::stack_slots_for(outer_m)?;
        let inner_slots = crate::Frame::stack_slots_for(if expected_inner_name == "innerBadOp" {
            &inner_op_m
        } else {
            &inner_athrow_m
        })?;
        let mut stack = thread.stack_for_test().write();
        let mut state = stack.take_state();
        if thread.gc_context().is_some() {
            let _ = state.unpin_for_sync(gc);
        }
        state.stack.reset(outer_m.max_stack());
        state
            .locals
            .overwrite_from_frame_slice(&[FrameValue::from_value(&obj)]);
        let frame = stack.take_frame(thread.weak_self(), &cls, outer_m);
        stack.used_slots = outer_slots;
        stack.push_materialized_reg_frame(frame, state, outer_slots, has_return);

        let mut budget = thread.instruction_budget();
        let outcome = execute_reg_batch::<false>(&thread, &vm, &mut stack, &mut budget, false)?;
        assert!(
            matches!(
                outcome,
                RegBatchOutcome::Exit(BatchExit::Fault(crate::Error::InvalidOperand { .. }))
            ),
            "expected BatchExit::Fault(InvalidOperand) for {expected_inner_name}"
        );
        assert_eq!(
            stack.entries.len(),
            2,
            "nested callee frame must be materialized for {expected_inner_name}"
        );
        assert_eq!(
            stack
                .entries
                .get(1)
                .expect("nested frame materialized")
                .frame
                .method()
                .name(),
            expected_inner_name,
            "top materialized frame must be the faulting nested callee"
        );
        assert!(stack.reg_window.frames.is_empty());
        assert!(stack.reg_window.regs.is_empty());
        assert_eq!(stack.used_slots, outer_slots + inner_slots);

        stack.entries.clear();
        stack.used_slots = 0;
    }

    // 3. Verify escaping error recovery when `materialize_to_java_stack` fails: nested slots
    //    must be refunded from `used_slots` and `reg_window` GC roots must be cleared.
    {
        let cached_outer = vm
            .reg_vm_cache()
            .get_or_lower(&vm, &cls, &outer_op_m)
            .expect("outer lowers");
        let cached_inner = vm
            .reg_vm_cache()
            .get_or_lower(&vm, &cls, &inner_op_m)
            .expect("inner lowers");
        let mut stack = thread.stack_for_test().write();
        let base_slots = 5usize;
        let nested_slots = 17usize;
        let frame = stack.take_frame(thread.weak_self(), &cls, &outer_op_m);
        let state = stack.take_state();
        stack.used_slots = base_slots + nested_slots;
        stack.push_materialized_reg_frame(frame, state, base_slots, true);
        // Simulate missing root frame state so `materialize_to_java_stack` returns `Err`.
        stack.entries.first_mut().expect("root entry").state = None;
        stack.reg_window.regs.push(FrameValue::from_value(&obj));
        stack.reg_window.frames.push(RegFrameEntry {
            cached: cached_outer,
            reg_base: 0,
            pc: 0,
            pending_call_args: 0,
            caller_ret_dst: None,
            has_return_type: false,
            slots: 0,
        });
        stack.reg_window.frames.push(RegFrameEntry {
            cached: cached_inner,
            reg_base: 0,
            pc: 0,
            pending_call_args: 0,
            caller_ret_dst: None,
            has_return_type: true,
            slots: nested_slots,
        });
        assert!(materialize_to_java_stack(&thread, &vm, &mut stack, 0, 0).is_err());
        cleanup_reg_window_on_error(&mut stack);
        assert!(stack.reg_window.frames.is_empty());
        assert!(stack.reg_window.regs.is_empty());
        assert_eq!(stack.used_slots, base_slots);

        stack.entries.clear();
        stack.used_slots = 0;
    }
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
fn build_volatile_static_test_class(class_name: &str) -> Result<(Arc<Class>, u16)> {
    use ristretto_classfile::attributes::Attribute;
    use ristretto_classfile::{
        ClassAccessFlags, ClassFile, ConstantPool, Field, FieldAccessFlags, FieldType,
    };

    let mut cp = ConstantPool::default();
    let this_cls = cp.add_class(class_name)?;
    let super_cls = cp.add_class("java/lang/Object")?;
    let code_idx = cp.add_utf8("Code")?;

    let int_field_name = cp.add_utf8("vInt")?;
    let int_field_desc = cp.add_utf8("I")?;
    let int_field_ref = cp.add_field_ref(this_cls, "vInt", "I")?;

    let long_field_name = cp.add_utf8("vLong")?;
    let long_field_desc = cp.add_utf8("J")?;
    let long_field_ref = cp.add_field_ref(this_cls, "vLong", "J")?;

    let ref_field_name = cp.add_utf8("vRef")?;
    let ref_field_desc = cp.add_utf8("Ljava/lang/String;")?;
    let ref_field_ref = cp.add_field_ref(this_cls, "vRef", "Ljava/lang/String;")?;

    let read_prim_name = cp.add_utf8("readVolatilePrim")?;
    let read_prim_desc = cp.add_utf8("()J")?;
    let read_ref_name = cp.add_utf8("readVolatileRef")?;
    let read_ref_desc = cp.add_utf8("()Ljava/lang/String;")?;

    let volatile_static =
        FieldAccessFlags::PUBLIC | FieldAccessFlags::STATIC | FieldAccessFlags::VOLATILE;
    let cls = Class::from(
        None,
        ClassFile {
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            constant_pool: cp,
            this_class: this_cls,
            super_class: super_cls,
            fields: vec![
                Field {
                    access_flags: volatile_static,
                    name_index: int_field_name,
                    descriptor_index: int_field_desc,
                    field_type: FieldType::parse("I")?,
                    attributes: Vec::new(),
                },
                Field {
                    access_flags: volatile_static,
                    name_index: long_field_name,
                    descriptor_index: long_field_desc,
                    field_type: FieldType::parse("J")?,
                    attributes: Vec::new(),
                },
                Field {
                    access_flags: volatile_static,
                    name_index: ref_field_name,
                    descriptor_index: ref_field_desc,
                    field_type: FieldType::parse("Ljava/lang/String;")?,
                    attributes: Vec::new(),
                },
            ],
            methods: vec![
                ristretto_classfile::Method {
                    access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                    name_index: read_prim_name,
                    descriptor_index: read_prim_desc,
                    attributes: vec![Attribute::Code {
                        name_index: code_idx,
                        max_stack: 4,
                        max_locals: 0,
                        code: vec![
                            Instruction::Getstatic(int_field_ref),
                            Instruction::I2l,
                            Instruction::Getstatic(long_field_ref),
                            Instruction::Ladd,
                            Instruction::Lreturn,
                        ],
                        exception_table: Vec::new(),
                        attributes: Vec::new(),
                    }],
                },
                ristretto_classfile::Method {
                    access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                    name_index: read_ref_name,
                    descriptor_index: read_ref_desc,
                    attributes: vec![Attribute::Code {
                        name_index: code_idx,
                        max_stack: 1,
                        max_locals: 0,
                        code: vec![Instruction::Getstatic(ref_field_ref), Instruction::Areturn],
                        exception_table: Vec::new(),
                        attributes: Vec::new(),
                    }],
                },
            ],
            ..Default::default()
        },
    )?;
    Ok((cls, int_field_ref))
}

#[cfg(not(target_family = "wasm"))]
#[tokio::test]
async fn reg_vm_get_static_volatile_and_uninitialized_paths() -> Result<()> {
    use super::{BatchExit, RegBatchOutcome, execute_reg_batch};
    use ristretto_classloader::Value;

    let (vm, thread) = crate::test::thread().await?;
    let object_cls = thread.class("java/lang/Object").await?;
    let (cls, int_field_ref) = build_volatile_static_test_class("RegVmVolatileStaticTest")?;
    cls.set_parent(Some(object_cls))?;
    thread.register_class(cls.clone()).await?;

    let read_prim_m = cls.try_get_method("readVolatilePrim", "()J")?;
    let read_ref_m = cls.try_get_method("readVolatileRef", "()Ljava/lang/String;")?;
    let gc = vm.garbage_collector();

    let run_method = |method: &Arc<Method>, slots: usize| -> Result<RegBatchOutcome> {
        let mut stack = thread.stack_for_test().write();
        let frame = stack.take_frame(thread.weak_self(), &cls, method);
        let mut state = stack.take_state();
        let _ = state.unpin_for_sync(gc);
        state.stack.reset(method.max_stack());
        stack.push_materialized_reg_frame(frame, state, slots, true);
        let mut budget = thread.instruction_budget();
        let outcome = execute_reg_batch::<false>(&thread, &vm, &mut stack, &mut budget, false)?;
        stack.entries.clear();
        stack.used_slots = 0;
        Ok(outcome)
    };

    // Before class initialization, RegOp::GetStatic must bail out to the async path so `<clinit>` runs.
    let outcome = run_method(&read_prim_m, 4)?;
    assert!(
        matches!(
            outcome,
            RegBatchOutcome::Exit(BatchExit::Async(Instruction::Getstatic(idx)))
                if idx == int_field_ref
        ),
        "uninitialized static class must exit async from RegOp::GetStatic"
    );

    // Initialize the class and populate volatile primitive + reference static fields.
    thread.initialize_class(&cls).await?;
    cls.set_static_value("vInt", Value::Int(19))?;
    cls.set_static_value("vLong", Value::Long(23))?;
    let greeting = crate::JavaObject::to_object(&"volatile-ok", &thread).await?;
    cls.set_static_value("vRef", greeting)?;

    // Volatile primitive read through `RegOp::GetStatic` -> `try_get_static_frame(true)`.
    let outcome = run_method(&read_prim_m, 4)?;
    assert!(
        matches!(
            outcome,
            RegBatchOutcome::RootReturn(Some(FrameValue::Long(42)))
        ),
        "expected volatile primitive static sum 42"
    );

    // Volatile reference read through `RegOp::GetStatic` -> `try_get_static_frame(true)`.
    let outcome = run_method(&read_ref_m, 1)?;
    let RegBatchOutcome::RootReturn(Some(FrameValue::Object(href))) = outcome else {
        panic!("expected synchronous return of volatile reference static");
    };
    let obj = GcObject::from_heap_ref_rooted(gc, href)
        .ok_or_else(|| crate::Error::InternalError("missing volatile string ref".to_owned()))?;
    assert_eq!(Value::Object(Some(obj)).as_string()?, "volatile-ok");
    Ok(())
}

#[test]
fn lower_method_rejects_unsorted_lookupswitch_keys() -> Result<()> {
    use indexmap::IndexMap;
    use ristretto_classfile::attributes::{Attribute, Instruction, LookupSwitch};
    use ristretto_classfile::{
        ClassAccessFlags, ClassFile, ConstantPool, JAVA_21, MethodAccessFlags,
    };
    use ristretto_classloader::Class;

    let mut pool = ConstantPool::default();
    let this_class = pool.add_class("UnsortedLookupSwitch")?;
    let super_class = pool.add_class("java/lang/Object")?;
    let code_name = pool.add_utf8("Code")?;
    let method_name = pool.add_utf8("unsorted")?;
    let method_desc = pool.add_utf8("(I)I")?;
    let mut pairs = IndexMap::new();
    pairs.insert(20, 1);
    pairs.insert(10, 1);
    let lookup = LookupSwitch { default: 1, pairs };
    let cf = ClassFile {
        version: JAVA_21,
        access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
        constant_pool: pool,
        this_class,
        super_class,
        methods: vec![ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: method_name,
            descriptor_index: method_desc,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 2,
                max_locals: 1,
                code: vec![
                    Instruction::Iload_0,
                    Instruction::Lookupswitch(Box::new(lookup)),
                    Instruction::Iconst_0,
                    Instruction::Ireturn,
                ],
                exception_table: vec![],
                attributes: vec![],
            }],
        }],
        ..Default::default()
    };
    let cls = Class::from(None, cf)?;
    let method = cls.try_get_method("unsorted", "(I)I")?;
    assert!(
        crate::reg_vm::lower::lower_method(cls.class_file(), &method).is_none(),
        "unsorted lookupswitch keys must decline reg_vm lowering"
    );
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[tokio::test]
async fn reg_vm_fused_iinc_icmp_fault_does_not_mutate_counter() -> Result<()> {
    use super::{BatchExit, RegBatchOutcome, execute_reg_batch};
    use ristretto_classfile::attributes::Attribute;
    use ristretto_classfile::{
        ClassAccessFlags, ClassFile, ConstantPool, JAVA_21, MethodAccessFlags,
    };

    let (vm, thread) = crate::test::thread().await?;
    let object_cls = thread.class("java/lang/Object").await?;
    let mut pool = ConstantPool::default();
    let this_class = pool.add_class("FusedIincFaultTest")?;
    let super_class = pool.add_class("java/lang/Object")?;
    let code_name = pool.add_utf8("Code")?;
    let m_name = pool.add_utf8("loopFault")?;
    let m_desc = pool.add_utf8("(ILjava/lang/Object;)I")?;
    let cf = ClassFile {
        version: JAVA_21,
        access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
        constant_pool: pool,
        this_class,
        super_class,
        methods: vec![ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: m_name,
            descriptor_index: m_desc,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 2,
                max_locals: 2,
                code: vec![
                    Instruction::Iinc(0, 1),
                    Instruction::Iload_0,
                    Instruction::Iload_1,
                    Instruction::If_icmplt(-5),
                    Instruction::Iload_0,
                    Instruction::Ireturn,
                ],
                exception_table: vec![],
                attributes: vec![],
            }],
        }],
        ..Default::default()
    };
    let cls = Class::from(None, cf)?;
    cls.set_parent(Some(object_cls))?;
    thread.register_class(cls.clone()).await?;
    let method = cls.try_get_method("loopFault", "(ILjava/lang/Object;)I")?;

    let gc = vm.garbage_collector();
    let mut stack = thread.stack_for_test().write();
    let frame = stack.take_frame(thread.weak_self(), &cls, &method);
    let mut state = stack.take_state();
    state.locals.reset(
        [
            ristretto_classloader::Value::Int(7),
            ristretto_classloader::Value::Object(None),
        ],
        method.max_locals(),
    );
    let _ = state.unpin_for_sync(gc);
    state.stack.reset(method.max_stack());
    stack.push_materialized_reg_frame(frame, state, 2, true);
    let mut budget = thread.instruction_budget();
    let outcome = execute_reg_batch::<false>(&thread, &vm, &mut stack, &mut budget, false)?;
    assert!(matches!(
        outcome,
        RegBatchOutcome::Exit(BatchExit::Fault(_))
    ));
    let local0 = stack
        .entries
        .last()
        .and_then(|e| e.state.as_ref())
        .map(|s| s.locals.get_int(0))
        .transpose()?;
    assert_eq!(
        local0,
        Some(7),
        "faulting on non-int rhs must not leave reg mutated"
    );
    stack.entries.clear();
    stack.used_slots = 0;
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[expect(
    clippy::too_many_lines,
    reason = "builds synthetic classes and tests both IndyConstFast and IndyConstructFast bci/jvm_idx collision"
)]
#[tokio::test]
async fn reg_vm_indy_fast_paths_key_call_site_cache_by_bci_not_jvm_idx() -> Result<()> {
    use super::{BatchExit, RegBatchOutcome, execute_reg_batch};
    use crate::call_site_cache::{
        CallSiteKey, DirectConstructorPlan, ResolvedCallSite, TrivialCtorFieldStore,
    };
    use ristretto_classfile::attributes::Attribute;
    use ristretto_classfile::{
        ClassAccessFlags, ClassFile, ConstantPool, Field, FieldAccessFlags, FieldType, JAVA_21,
    };
    use ristretto_classloader::{FlatFieldKind, Value};

    let (vm, thread) = crate::test::thread().await?;
    let gc = vm.garbage_collector();
    let object_cls = thread.class("java/lang/Object").await?;

    // Helper: create a simple Object subclass with one `int x` field and `<init>(I)V`.
    let make_box_class = |name: &str| -> Result<Arc<Class>> {
        let mut pool = ConstantPool::default();
        let this_cls = pool.add_class(name)?;
        let super_cls = pool.add_class("java/lang/Object")?;
        let obj_init = pool.add_method_ref(super_cls, "<init>", "()V")?;
        let field_ref = pool.add_field_ref(this_cls, "x", "I")?;
        let f_name = pool.add_utf8("x")?;
        let f_desc = pool.add_utf8("I")?;
        let m_name = pool.add_utf8("<init>")?;
        let m_desc = pool.add_utf8("(I)V")?;
        let code_name = pool.add_utf8("Code")?;
        let cf = ClassFile {
            version: JAVA_21,
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            constant_pool: pool,
            this_class: this_cls,
            super_class: super_cls,
            fields: vec![Field {
                access_flags: FieldAccessFlags::PUBLIC | FieldAccessFlags::FINAL,
                name_index: f_name,
                descriptor_index: f_desc,
                field_type: FieldType::Base(BaseType::Int),
                attributes: vec![],
            }],
            methods: vec![ristretto_classfile::Method {
                access_flags: MethodAccessFlags::PUBLIC,
                name_index: m_name,
                descriptor_index: m_desc,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 2,
                    max_locals: 2,
                    code: vec![
                        Instruction::Aload_0,
                        Instruction::Invokespecial(obj_init),
                        Instruction::Aload_0,
                        Instruction::Iload_1,
                        Instruction::Putfield(field_ref),
                        Instruction::Return,
                    ],
                    exception_table: vec![],
                    attributes: vec![],
                }],
            }],
            ..Default::default()
        };
        let cls = Class::from(None, cf)?;
        cls.set_parent(Some(Arc::clone(&object_cls)))?;
        Ok(cls)
    };

    let box_a = make_box_class("IndyBciCollisionBoxA")?;
    let box_b = make_box_class("IndyBciCollisionBoxB")?;
    thread.register_class(Arc::clone(&box_a)).await?;
    thread.register_class(Arc::clone(&box_b)).await?;
    thread.initialize_class(&box_a).await?;
    thread.initialize_class(&box_b).await?;

    // Host class with two methods engineered so `bci(site0) == jvm_idx(site1)`:
    // 1) `consts()I`:
    //    idx 0 (bci 0): sipush 1     (3 bytes)
    //    idx 1 (bci 3): pop          (1 byte)
    //    idx 2 (bci 4): indy #c0     (5 bytes) -> bci = 4, jvm_idx = 2
    //    idx 3 (bci 9): istore_0     (1 byte)
    //    idx 4 (bci 10): indy #c1    (5 bytes) -> bci = 10, jvm_idx = 4 == bci(site0)
    //    idx 5 (bci 15): iload_0     (1 byte)
    //    idx 6 (bci 16): iadd        (1 byte)
    //    idx 7 (bci 17): ireturn     (1 byte)
    // 2) `ctors(I)Ljava/lang/Object;`:
    //    idx 0 (bci 0): sipush 1     (3 bytes)
    //    idx 1 (bci 3): pop          (1 byte)
    //    idx 2 (bci 4): iload_0      (1 byte)
    //    idx 3 (bci 5): indy #k0     (5 bytes) -> bci = 5, jvm_idx = 3
    //    idx 4 (bci 10): iload_0     (1 byte)
    //    idx 5 (bci 11): indy #k1    (5 bytes) -> bci = 11, jvm_idx = 5 == bci(site0)
    //    idx 6 (bci 16): areturn     (1 byte)
    let mut pool = ConstantPool::default();
    let this_cls = pool.add_class("IndyBciCollisionHost")?;
    let super_cls = pool.add_class("java/lang/Object")?;
    let code_name = pool.add_utf8("Code")?;
    let const_first_indy = pool.add_invoke_dynamic(0, "c0", "()I")?;
    let const_second_indy = pool.add_invoke_dynamic(0, "c1", "()I")?;
    let ctor_first_indy = pool.add_invoke_dynamic(0, "k0", "(I)Ljava/lang/Object;")?;
    let ctor_second_indy = pool.add_invoke_dynamic(0, "k1", "(I)Ljava/lang/Object;")?;
    let consts_name = pool.add_utf8("consts")?;
    let consts_desc = pool.add_utf8("()I")?;
    let ctors_name = pool.add_utf8("ctors")?;
    let ctors_desc = pool.add_utf8("(I)Ljava/lang/Object;")?;
    let cf = ClassFile {
        version: JAVA_21,
        access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
        constant_pool: pool,
        this_class: this_cls,
        super_class: super_cls,
        methods: vec![
            ristretto_classfile::Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: consts_name,
                descriptor_index: consts_desc,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 3,
                    max_locals: 1,
                    code: vec![
                        Instruction::Sipush(1),
                        Instruction::Pop,
                        Instruction::Invokedynamic(const_first_indy),
                        Instruction::Istore_0,
                        Instruction::Invokedynamic(const_second_indy),
                        Instruction::Iload_0,
                        Instruction::Iadd,
                        Instruction::Ireturn,
                    ],
                    exception_table: vec![],
                    attributes: vec![],
                }],
            },
            ristretto_classfile::Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: ctors_name,
                descriptor_index: ctors_desc,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 3,
                    max_locals: 1,
                    code: vec![
                        Instruction::Sipush(1),
                        Instruction::Pop,
                        Instruction::Iload_0,
                        Instruction::Invokedynamic(ctor_first_indy),
                        Instruction::Iload_0,
                        Instruction::Invokedynamic(ctor_second_indy),
                        Instruction::Areturn,
                    ],
                    exception_table: vec![],
                    attributes: vec![],
                }],
            },
        ],
        ..Default::default()
    };
    let host = Class::from(None, cf)?;
    host.set_parent(Some(Arc::clone(&object_cls)))?;
    thread.register_class(Arc::clone(&host)).await?;

    // --- 1. Verify IndyConstFast keys by bci (4 vs 10), not jvm_idx (2 vs 4) ---
    let consts_method = host.try_get_method("consts", "()I")?;
    assert_eq!(consts_method.instruction_offset(2), Some(4));
    assert_eq!(consts_method.instruction_offset(4), Some(10));
    let _ = vm
        .call_site_cache()
        .resolve_site_with_cache(
            &thread,
            CallSiteKey::new(Arc::clone(&host), Arc::clone(&consts_method), 4),
            || async {
                Ok(ResolvedCallSite::ConstantValue {
                    call_site: Value::Object(None),
                    value: Value::Int(111),
                })
            },
        )
        .await?;

    // With only bci=4 linked, site0 (jvm_idx=2, bci=4) hits 111, while site1 (jvm_idx=4, bci=10)
    // must NOT collide with key 4 and must exit Async at bci=10.
    {
        let mut stack = thread.stack_for_test().write();
        let frame = stack.take_frame(thread.weak_self(), &host, &consts_method);
        let mut state = stack.take_state();
        state.locals.reset([], consts_method.max_locals());
        let _ = state.unpin_for_sync(gc);
        state.stack.reset(consts_method.max_stack());
        stack.push_materialized_reg_frame(frame, state, 0, true);
        let mut budget = thread.instruction_budget();
        let outcome = execute_reg_batch::<false>(&thread, &vm, &mut stack, &mut budget, false)?;
        assert!(
            matches!(outcome, RegBatchOutcome::Exit(BatchExit::Async(_))),
            "unlinked site1 at jvm_idx=4/bci=10 must miss cache instead of colliding with bci=4"
        );
        let top_pc = stack.entries.last().map(|e| e.frame.program_counter());
        assert_eq!(top_pc, Some(10));
        stack.entries.clear();
        stack.used_slots = 0;
    }

    // Now link bci=10 with 222; executing must return 111 + 222 = 333 (not 111 + 111).
    let _ = vm
        .call_site_cache()
        .resolve_site_with_cache(
            &thread,
            CallSiteKey::new(Arc::clone(&host), Arc::clone(&consts_method), 10),
            || async {
                Ok(ResolvedCallSite::ConstantValue {
                    call_site: Value::Object(None),
                    value: Value::Int(222),
                })
            },
        )
        .await?;
    {
        let mut stack = thread.stack_for_test().write();
        let frame = stack.take_frame(thread.weak_self(), &host, &consts_method);
        let mut state = stack.take_state();
        state.locals.reset([], consts_method.max_locals());
        let _ = state.unpin_for_sync(gc);
        state.stack.reset(consts_method.max_stack());
        stack.push_materialized_reg_frame(frame, state, 0, true);
        let mut budget = thread.instruction_budget();
        let outcome = execute_reg_batch::<false>(&thread, &vm, &mut stack, &mut budget, false)?;
        assert!(
            matches!(
                outcome,
                RegBatchOutcome::RootReturn(Some(FrameValue::Int(333)))
            ),
            "expected RootReturn(Some(Int(333)))"
        );
        stack.entries.clear();
        stack.used_slots = 0;
    }

    // --- 2. Verify IndyConstructFast keys by bci (5 vs 11), not jvm_idx (3 vs 5) ---
    let ctors_method = host.try_get_method("ctors", "(I)Ljava/lang/Object;")?;
    assert_eq!(ctors_method.instruction_offset(3), Some(5));
    assert_eq!(ctors_method.instruction_offset(5), Some(11));
    let lowered_ctors = crate::reg_vm::lower::lower_method(host.class_file(), &ctors_method)
        .expect("ctors must lower to reg_vm");
    let [site0, site1] = lowered_ctors.indy_sites.as_ref() else {
        panic!("expected exactly 2 lowered indy constructor sites");
    };
    assert_eq!(site0.jvm_idx, 3);
    assert_eq!(site0.bci, 5);
    assert_eq!(site1.jvm_idx, 5);
    assert_eq!(site1.bci, 11);

    let make_plan = |cls: &Arc<Class>| -> Result<Arc<DirectConstructorPlan>> {
        let ctor = cls.try_get_method("<init>", "(I)V")?;
        let layout = cls.instance_layout()?;
        let field = cls.declared_field("x")?;
        let f_slot = cls.field_storage_slot(&field)?;
        let (field_off, _) = cls.field_byte_offset(f_slot)?;
        let type_id = cls.gc_type_id(gc)?;
        Ok(Arc::new(DirectConstructorPlan {
            target_class: Arc::clone(cls),
            ctor_method: ctor,
            type_id,
            alloc_size: layout.instance_size,
            param_count: 1,
            freeze_final_fields: true,
            trivial_stores: Some(Arc::from([TrivialCtorFieldStore {
                param_index: 0,
                byte_offset: field_off,
                kind: FlatFieldKind::Int,
                is_volatile: false,
            }])),
        }))
    };

    let plan_a = make_plan(&box_a)?;
    let plan_b = make_plan(&box_b)?;
    let _ = vm
        .call_site_cache()
        .resolve_site_with_cache(
            &thread,
            CallSiteKey::new(Arc::clone(&host), Arc::clone(&ctors_method), 5),
            || async {
                Ok(ResolvedCallSite::DirectConstructor {
                    call_site: Value::Object(None),
                    plan: Arc::clone(&plan_a),
                })
            },
        )
        .await?;

    // Verify the call-site cache lookup uses `bci` (5 vs 11), never `jvm_idx` (3 vs 5).
    assert_eq!(
        vm.call_site_cache()
            .get_direct_constructor_sync(&host, &ctors_method, site0.bci as usize)
            .map(|p| p.target_class.name().to_owned()),
        Some("IndyBciCollisionBoxA".to_owned())
    );
    assert!(
        vm.call_site_cache()
            .get_direct_constructor_sync(&host, &ctors_method, site1.bci as usize)
            .is_none()
    );

    // Prime the thread's TLAB inside its GC context so `try_alloc_flat_fast_unrooted` hits.
    let with_gc_ctx = |f: &mut dyn FnMut() -> Result<RegBatchOutcome>| -> Result<RegBatchOutcome> {
        if let Some(ctx) = thread.gc_context() {
            ctx.with(f)
        } else {
            f()
        }
    };
    if let Some(ctx) = thread.gc_context() {
        ctx.with(|| GcObject::try_new_instance(gc, &box_a))?;
    }

    // With only bci=5 linked:
    // - without `execution-profile`, site0 (jvm_idx=3, bci=5) constructs BoxA and site1
    //   (jvm_idx=5, bci=11) must NOT collide with key 5 and must exit Async at bci=11;
    // - with `execution-profile`, `try_exec_indy_construct_fast` intentionally falls back to
    //   async constructor execution so profiling records the constructor, exiting at bci=5.
    {
        let mut stack = thread.stack_for_test().write();
        let frame = stack.take_frame(thread.weak_self(), &host, &ctors_method);
        let mut state = stack.take_state();
        state
            .locals
            .reset([Value::Int(42)], ctors_method.max_locals());
        let _ = state.unpin_for_sync(gc);
        state.stack.reset(ctors_method.max_stack());
        stack.push_materialized_reg_frame(frame, state, 0, true);
        let mut budget = thread.instruction_budget();
        let outcome = with_gc_ctx(&mut || {
            execute_reg_batch::<false>(&thread, &vm, &mut stack, &mut budget, false)
        })?;
        assert!(
            matches!(outcome, RegBatchOutcome::Exit(BatchExit::Async(_))),
            "unlinked ctor site1 at jvm_idx=5/bci=11 must miss cache instead of colliding with bci=5"
        );
        let top_pc = stack.entries.last().map(|e| e.frame.program_counter());
        let expected_pc = if cfg!(feature = "execution-profile") {
            Some(5)
        } else {
            Some(11)
        };
        assert_eq!(top_pc, expected_pc);
        stack.entries.clear();
        stack.used_slots = 0;
    }

    // Now link bci=11 with BoxB; executing must return an instance of BoxB with x == 42
    // (or fall back at bci=5 when `execution-profile` disables trivial constructor elision).
    let _ = vm
        .call_site_cache()
        .resolve_site_with_cache(
            &thread,
            CallSiteKey::new(Arc::clone(&host), Arc::clone(&ctors_method), 11),
            || async {
                Ok(ResolvedCallSite::DirectConstructor {
                    call_site: Value::Object(None),
                    plan: Arc::clone(&plan_b),
                })
            },
        )
        .await?;
    assert_eq!(
        vm.call_site_cache()
            .get_direct_constructor_sync(&host, &ctors_method, site1.bci as usize)
            .map(|p| p.target_class.name().to_owned()),
        Some("IndyBciCollisionBoxB".to_owned())
    );
    #[cfg(not(feature = "execution-profile"))]
    {
        let mut stack = thread.stack_for_test().write();
        let frame = stack.take_frame(thread.weak_self(), &host, &ctors_method);
        let mut state = stack.take_state();
        state
            .locals
            .reset([Value::Int(42)], ctors_method.max_locals());
        let _ = state.unpin_for_sync(gc);
        state.stack.reset(ctors_method.max_stack());
        stack.push_materialized_reg_frame(frame, state, 0, true);
        let mut budget = thread.instruction_budget();
        let outcome = with_gc_ctx(&mut || {
            execute_reg_batch::<false>(&thread, &vm, &mut stack, &mut budget, false)
        })?;
        let RegBatchOutcome::RootReturn(Some(FrameValue::Object(href))) = outcome else {
            panic!("expected BoxB object return from reg_vm IndyConstructFast");
        };
        let val = FrameValue::Object(href).into_value(Some(gc), None);
        let obj = val.as_object_ref()?;
        assert_eq!(obj.class().name(), "IndyBciCollisionBoxB");
        assert_eq!(obj.value("x")?.as_i32()?, 42);
        stack.entries.clear();
        stack.used_slots = 0;
    }

    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[expect(
    clippy::too_many_lines,
    reason = "covers reg_vm const-folded ALU, dup2_x2, ldc2_w condy, athrow fallback, and MethodHandle invokeBasic/linkTo* fast paths"
)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reg_vm_poly_mh_const_fold_ldc_dynamic_and_fallback_coverage() -> Result<()> {
    use crate::{ConfigurationBuilder, JavaObject};
    use ristretto_classfile::attributes::{Attribute, BootstrapMethod};
    use ristretto_classfile::{
        ClassAccessFlags, ClassFile, ConstantPool, Field, FieldAccessFlags, FieldType, JAVA_11,
        ReferenceKind,
    };
    use ristretto_classloader::{Object, Reference, Value};

    let vm = VM::new(ConfigurationBuilder::default().build()?).await?;
    assert!(
        vm.is_jit_enabled(),
        "multi-thread VM must enable JIT so Tier-0 uses reg_vm"
    );
    if let Some(compiler) = vm.compiler() {
        compiler.set_bootstrapping(true);
    }
    let thread = vm.primordial_thread().await?;
    let gc = vm.garbage_collector();

    // 1. Constant-folded Iadd/Isub both WITH destination store forwarding and WITHOUT forwarding.
    let cf_add = run_reg(
        &thread,
        "RegConstFoldAdd",
        "()I",
        4,
        2,
        vec![
            Instruction::Iconst_2,
            Instruction::Iconst_3,
            Instruction::Iadd,
            Instruction::Istore_0,
            Instruction::Iconst_5,
            Instruction::Iconst_2,
            Instruction::Isub,
            Instruction::Iload_0,
            Instruction::Iadd,
            Instruction::Ireturn,
        ],
        &[],
    )
    .await?;
    assert_eq!(cf_add, Some(Value::Int(8)));

    // 2. Dup2_x2 all 4 Cat1/Cat2 shapes + Swap + Pop2.
    let stack_ops = run_reg(
        &thread,
        "RegDup2X2AllForms",
        "()I",
        10,
        4,
        vec![
            // Form 1: Cat1, Cat1, Cat1, Cat1
            Instruction::Iconst_1,
            Instruction::Iconst_2,
            Instruction::Iconst_3,
            Instruction::Iconst_4,
            Instruction::Dup2_x2,
            Instruction::Swap,
            Instruction::Iadd,
            Instruction::Istore_0,
            Instruction::Pop2,
            Instruction::Pop2,
            // Form 2: Cat2 (top) over Cat1, Cat1 -> value1(Cat2), value2(Cat1), value3(Cat1)
            Instruction::Iconst_1,
            Instruction::Iconst_2,
            Instruction::Lconst_1,
            Instruction::Dup2_x2,
            Instruction::Pop2,
            Instruction::Pop2,
            Instruction::Pop2,
            // Form 3: Cat1, Cat1 over Cat2
            Instruction::Lconst_1,
            Instruction::Iconst_2,
            Instruction::Iconst_3,
            Instruction::Dup2_x2,
            Instruction::Pop2,
            Instruction::Pop2,
            Instruction::Pop2,
            // Form 4: Cat2 over Cat2
            Instruction::Lconst_0,
            Instruction::Lconst_1,
            Instruction::Dup2_x2,
            Instruction::Pop2,
            Instruction::Pop2,
            Instruction::Pop2,
            Instruction::Iload_0,
            Instruction::Ireturn,
        ],
        &[],
    )
    .await?;
    assert_eq!(stack_ops, Some(Value::Int(7)));

    // 3. Ldc2_w with Constant::Dynamic (long) -> exercises lower_const_or_ldc wide fallback + try_resolve_ldc_sync.
    {
        let mut cp = ConstantPool::default();
        let this_cls = cp.add_class("RegCondyLongHost")?;
        let super_cls = cp.add_class("java/lang/Object")?;
        let bsm_owner = cp.add_class("java/lang/invoke/ConstantBootstraps")?;
        let bsm_mref = cp.add_method_ref(
            bsm_owner,
            "explicitCast",
            "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/Class;Ljava/lang/Object;)Ljava/lang/Object;",
        )?;
        let bsm_handle = cp.add_method_handle(ReferenceKind::InvokeStatic, bsm_mref)?;
        let int_val = cp.add_integer(123)?;
        let condy_idx = cp.add_dynamic(0, "c", "J")?;
        let bsm_attr = cp.add_utf8("BootstrapMethods")?;
        let code_attr = cp.add_utf8("Code")?;
        let name_idx = cp.add_utf8("get")?;
        let desc_idx = cp.add_utf8("()J")?;
        let cls = Class::from(
            None,
            ClassFile {
                version: JAVA_11,
                constant_pool: cp,
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                this_class: this_cls,
                super_class: super_cls,
                methods: vec![ristretto_classfile::Method {
                    access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                    name_index: name_idx,
                    descriptor_index: desc_idx,
                    attributes: vec![Attribute::Code {
                        name_index: code_attr,
                        max_stack: 4,
                        max_locals: 0,
                        code: vec![Instruction::Ldc2_w(condy_idx), Instruction::Lreturn],
                        exception_table: Vec::new(),
                        attributes: Vec::new(),
                    }],
                }],
                attributes: vec![Attribute::BootstrapMethods {
                    name_index: bsm_attr,
                    methods: vec![BootstrapMethod {
                        bootstrap_method_ref: bsm_handle,
                        arguments: vec![int_val],
                    }],
                }],
                ..Default::default()
            },
        )?;
        cls.set_parent(Some(thread.class("java/lang/Object").await?))?;
        thread.register_class(cls.clone()).await?;
        let m = cls.try_get_method("get", "()J")?;
        assert_eq!(
            thread.execute(&cls, &m, &[] as &[Value]).await?,
            Some(Value::Long(123))
        );
        // Second execution hits cached resolved constant in try_resolve_ldc_sync.
        assert_eq!(
            thread.execute(&cls, &m, &[] as &[Value]).await?,
            Some(Value::Long(123))
        );
    }

    // 4. Explicit Athrow (non-null Throwable AND null -> NPE) in reg_vm exec_fallback.
    let npe_err = run_reg(
        &thread,
        "RegAthrowNull",
        "()V",
        2,
        0,
        vec![Instruction::Aconst_null, Instruction::Athrow],
        &[],
    )
    .await
    .expect_err("athrow null must throw NPE");
    assert!(matches!(npe_err, crate::Error::Throwable(_)));

    let exc_obj = thread
        .object(
            "java/lang/IllegalStateException",
            "Ljava/lang/String;",
            &["boom".to_object(&thread).await?],
        )
        .await?;
    let thrown = run_reg(
        &thread,
        "RegAthrowObj",
        "(Ljava/lang/Throwable;)V",
        2,
        1,
        vec![Instruction::Aload_0, Instruction::Athrow],
        &[exc_obj],
    )
    .await
    .expect_err("athrow obj must throw");
    assert!(matches!(thrown, crate::Error::Throwable(_)));

    // 5. Tier-0 Register-VM MethodHandle invokeBasic/invokeExact/Accessor/StaticAccessor/null-MH
    //    exercising `try_resolve_reg_poly_mh`, `read_member_descriptor_to_buf`, `reg_args_match_method`,
    //    and `exec_invoke_miss_cold`.
    {
        let mut cp = ConstantPool::default();
        let this_cls = cp.add_class("java/lang/invoke/RegPolyMhHost")?;
        let obj_cls = cp.add_class("java/lang/Object")?;
        let mh_cls = cp.add_class("java/lang/invoke/MethodHandle")?;

        let f_inst_n = cp.add_utf8("iv")?;
        let f_int_d = cp.add_utf8("I")?;
        let f_stat_n = cp.add_utf8("sv")?;
        let inv_get_inst =
            cp.add_method_ref(mh_cls, "invokeBasic", "(Ljava/lang/invoke/RegPolyMhHost;)I")?;
        let inv_get_stat = cp.add_method_ref(mh_cls, "invokeBasic", "()I")?;
        let inv_str_len = cp.add_method_ref(mh_cls, "invokeBasic", "(Ljava/lang/String;)I")?;
        let inv_static_val = cp.add_method_ref(mh_cls, "invokeBasic", "(I)I")?;
        let code_attr = cp.add_utf8("Code")?;

        let add_m = |cp: &mut ConstantPool<'static>,
                     name: &str,
                     desc: &str,
                     max_s: u16,
                     max_l: u16,
                     code: Vec<Instruction>|
         -> Result<ristretto_classfile::Method> {
            let ni = cp.add_utf8(name)?;
            let di = cp.add_utf8(desc)?;
            Ok(ristretto_classfile::Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: ni,
                descriptor_index: di,
                attributes: vec![Attribute::Code {
                    name_index: code_attr,
                    max_stack: max_s,
                    max_locals: max_l,
                    code,
                    exception_table: Vec::new(),
                    attributes: Vec::new(),
                }],
            })
        };

        let m_inst = add_m(
            &mut cp,
            "callInst",
            "(Ljava/lang/invoke/MethodHandle;Ljava/lang/invoke/RegPolyMhHost;)I",
            4,
            2,
            vec![
                Instruction::Aload_0,
                Instruction::Aload_1,
                Instruction::Invokevirtual(inv_get_inst),
                Instruction::Ireturn,
            ],
        )?;
        let m_stat = add_m(
            &mut cp,
            "callStat",
            "(Ljava/lang/invoke/MethodHandle;)I",
            4,
            1,
            vec![
                Instruction::Aload_0,
                Instruction::Invokevirtual(inv_get_stat),
                Instruction::Ireturn,
            ],
        )?;
        let m_virt = add_m(
            &mut cp,
            "callVirt",
            "(Ljava/lang/invoke/MethodHandle;Ljava/lang/String;)I",
            4,
            2,
            vec![
                Instruction::Aload_0,
                Instruction::Aload_1,
                Instruction::Invokevirtual(inv_str_len),
                Instruction::Ireturn,
            ],
        )?;
        let m_inc = add_m(
            &mut cp,
            "inc",
            "(I)I",
            2,
            1,
            vec![
                Instruction::Iload_0,
                Instruction::Iconst_1,
                Instruction::Iadd,
                Instruction::Ireturn,
            ],
        )?;
        let m_call_static = add_m(
            &mut cp,
            "callStatic",
            "(Ljava/lang/invoke/MethodHandle;I)I",
            4,
            2,
            vec![
                Instruction::Aload_0,
                Instruction::Iload_1,
                Instruction::Invokevirtual(inv_static_val),
                Instruction::Ireturn,
            ],
        )?;

        let host = Class::from(
            None,
            ClassFile {
                version: JAVA_11,
                constant_pool: cp,
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                this_class: this_cls,
                super_class: obj_cls,
                fields: vec![
                    Field {
                        access_flags: FieldAccessFlags::PUBLIC,
                        name_index: f_inst_n,
                        descriptor_index: f_int_d,
                        field_type: FieldType::Base(BaseType::Int),
                        attributes: Vec::new(),
                    },
                    Field {
                        access_flags: FieldAccessFlags::PUBLIC | FieldAccessFlags::STATIC,
                        name_index: f_stat_n,
                        descriptor_index: f_int_d,
                        field_type: FieldType::Base(BaseType::Int),
                        attributes: Vec::new(),
                    },
                ],
                methods: vec![m_inst, m_stat, m_virt, m_inc, m_call_static],
                ..Default::default()
            },
        )?;
        host.set_parent(Some(thread.class("java/lang/Object").await?))?;
        host.finalize_field_layout()?;
        thread.register_class(host.clone()).await?;
        host.set_static_value("sv", Value::Int(55))?;
        let mut inst_obj = Object::new(host.clone())?;
        inst_obj.set_value("iv", Value::Int(33))?;
        let inst_val = Value::new_object(gc, Reference::Object(inst_obj));

        let lookup_cls = thread
            .class("java/lang/invoke/MethodHandles$Lookup")
            .await?;
        let impl_lookup = lookup_cls.static_value("IMPL_LOOKUP")?;
        let host_mirror = host.to_object(&thread).await?;
        let int_mirror = thread.class("int").await?.to_object(&thread).await?;
        let str_mirror = thread
            .class("java/lang/String")
            .await?
            .to_object(&thread)
            .await?;

        let mh_get_inst = thread
            .try_invoke(
                lookup_cls.name(),
                "findGetter(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup.clone(),
                    host_mirror.clone(),
                    "iv".to_object(&thread).await?,
                    int_mirror.clone(),
                ],
            )
            .await?;
        let mh_get_stat = thread
            .try_invoke(
                lookup_cls.name(),
                "findStaticGetter(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup.clone(),
                    host_mirror.clone(),
                    "sv".to_object(&thread).await?,
                    int_mirror.clone(),
                ],
            )
            .await?;
        let mt_ii = thread
            .try_invoke(
                "java/lang/invoke/MethodType",
                "methodType(Ljava/lang/Class;Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
                &[int_mirror.clone(), int_mirror.clone()],
            )
            .await?;
        let inc_handle = thread
            .try_invoke(
                lookup_cls.name(),
                "findStatic(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup.clone(),
                    host_mirror,
                    "inc".to_object(&thread).await?,
                    mt_ii,
                ],
            )
            .await?;
        let mt_len = thread
            .try_invoke(
                "java/lang/invoke/MethodType",
                "methodType(Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
                std::slice::from_ref(&int_mirror),
            )
            .await?;
        let len_handle = thread
            .try_invoke(
                lookup_cls.name(),
                "findVirtual(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup,
                    str_mirror,
                    "length".to_object(&thread).await?,
                    mt_len,
                ],
            )
            .await?;

        let cm_inst = host.try_get_method(
            "callInst",
            "(Ljava/lang/invoke/MethodHandle;Ljava/lang/invoke/RegPolyMhHost;)I",
        )?;
        let cm_stat = host.try_get_method("callStat", "(Ljava/lang/invoke/MethodHandle;)I")?;
        let cm_virt = host.try_get_method(
            "callVirt",
            "(Ljava/lang/invoke/MethodHandle;Ljava/lang/String;)I",
        )?;
        let cm_static = host.try_get_method("callStatic", "(Ljava/lang/invoke/MethodHandle;I)I")?;

        assert_eq!(
            thread
                .execute(&host, &cm_inst, &[mh_get_inst, inst_val.clone()])
                .await?,
            Some(Value::Int(33))
        );
        // Null receiver on DirectMethodHandle$Accessor -> NPE
        assert!(
            thread
                .execute(&host, &cm_inst, &[Value::Object(None), inst_val])
                .await
                .is_err()
        );
        assert_eq!(
            thread.execute(&host, &cm_stat, &[mh_get_stat]).await?,
            Some(Value::Int(55))
        );
        let s_val = "abcdef".to_object(&thread).await?;
        assert_eq!(
            thread
                .execute(&host, &cm_virt, &[len_handle, s_val])
                .await?,
            Some(Value::Int(6))
        );
        assert_eq!(
            thread
                .execute(&host, &cm_static, &[inc_handle, Value::Int(41)])
                .await?,
            Some(Value::Int(42))
        );
    }

    // Cover cold helper functions: `empty_frames_err`, `exit_oob_reg_cold`, `exit_async_cold`
    // (missing JVM op), and `exec_fallback` (empty frames, missing op, OOB reg)!
    assert!(super::empty_frames_err().to_string().contains("empty"));
    {
        let obj_cls = thread.class("java/lang/Object").await?;
        let mut stack = thread.stack_for_test().write();
        assert!(super::exec_fallback(&thread, &vm, &mut stack, 0, 0, 0).is_err());

        let mut cp_fb = ConstantPool::default();
        let tc_fb = cp_fb.add_class("RegColdHelperHost")?;
        let sc_fb = cp_fb.add_class("java/lang/Object")?;
        let mn = cp_fb.add_utf8("throwIt")?;
        let md = cp_fb.add_utf8("(Ljava/lang/Object;)V")?;
        let ci = cp_fb.add_utf8("Code")?;
        let fb_cls = Class::from(
            None,
            ClassFile {
                version: JAVA_11,
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                constant_pool: cp_fb,
                this_class: tc_fb,
                super_class: sc_fb,
                methods: vec![ristretto_classfile::Method {
                    access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                    name_index: mn,
                    descriptor_index: md,
                    attributes: vec![Attribute::Code {
                        name_index: ci,
                        max_stack: 2,
                        max_locals: 2,
                        code: vec![Instruction::Aload_0, Instruction::Athrow],
                        exception_table: Vec::new(),
                        attributes: Vec::new(),
                    }],
                }],
                ..Default::default()
            },
        )?;
        fb_cls.set_parent(Some(obj_cls))?;
        fb_cls.finalize_field_layout()?;
        let fb_m = fb_cls.try_get_method("throwIt", "(Ljava/lang/Object;)V")?;

        let push_dummy = |stack: &mut crate::thread::JavaStack| -> usize {
            let frame = stack.take_frame(thread.weak_self(), &fb_cls, &fb_m);
            let mut state = stack.take_state();
            state.locals.reset([Value::Int(7)], 2);
            let _ = state.unpin_for_sync(gc);
            state.stack.reset(2);
            stack.push_materialized_reg_frame(frame, state, 0, true);
            super::init_reg_batch(&vm, stack).expect("init_reg_batch")
        };

        let start_pc = push_dummy(&mut stack);
        let oob_res = super::exit_oob_reg_cold(&thread, &vm, &mut stack, start_pc, 99)?;
        assert!(matches!(
            oob_res,
            super::RegBatchOutcome::Exit(super::BatchExit::Fault(_))
        ));
        stack.entries.clear();
        stack.reg_window.frames.clear();

        let start_pc = push_dummy(&mut stack);
        let fb_oob_op = super::exec_fallback(&thread, &vm, &mut stack, start_pc, 0, 999)?;
        assert!(matches!(
            fb_oob_op,
            super::RegBatchOutcome::Exit(super::BatchExit::Fault(_))
        ));
        stack.entries.clear();
        stack.reg_window.frames.clear();

        // Find the pc of the `Fallback` (athrow) op in the lowered program.
        let start_pc = push_dummy(&mut stack);
        let fb_pc = stack
            .reg_window
            .frames
            .last()
            .expect("frame")
            .cached
            .program
            .ops
            .iter()
            .position(|op| matches!(op, super::RegOp::Fallback { .. }))
            .unwrap_or(start_pc);
        let fb_bad_obj = super::exec_fallback(&thread, &vm, &mut stack, fb_pc, 0, 1)?;
        assert!(matches!(
            fb_bad_obj,
            super::RegBatchOutcome::Exit(super::BatchExit::Fault(_))
        ));
        stack.entries.clear();
        stack.reg_window.frames.clear();

        let _ = push_dummy(&mut stack);
        let fb_oob_reg = super::exec_fallback(&thread, &vm, &mut stack, fb_pc, 100, 1)?;
        assert!(matches!(
            fb_oob_reg,
            super::RegBatchOutcome::Exit(super::BatchExit::Fault(_))
        ));
        stack.entries.clear();
        stack.reg_window.frames.clear();
        stack.reg_window.regs.clear();
    }

    Ok(())
}
