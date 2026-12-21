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
                // PutStatic / GetStatic across all 5 types + null (hits try_put_static_raw & try_get_static_raw).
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
