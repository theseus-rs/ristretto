use super::*;

#[expect(
    clippy::too_many_lines,
    reason = "white-box test builds class hierarchy and inspects CallIc transitions across 2/4/5 types and invalidation"
)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pic_states_and_invalidation_under_live_vm() -> crate::Result<()> {
    use ristretto_classfile::attributes::{Attribute, Instruction};
    use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, MethodAccessFlags};
    use ristretto_classloader::{Object, Value};
    use ristretto_jit::fast::CallIc;

    let (vm, thread) = crate::test::thread().await?;
    let gc = vm.garbage_collector();

    // Base class with non-final virtual method `val()I`.
    let make_class = |name: &str, super_name: &str, ret_val: i8| -> crate::Result<Arc<Class>> {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class(name)?;
        let super_class = pool.add_class(super_name)?;
        let code_name = pool.add_utf8("Code")?;
        let val_name = pool.add_utf8("val")?;
        let val_desc = pool.add_utf8("()I")?;
        let method = ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC,
            name_index: val_name,
            descriptor_index: val_desc,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 1,
                max_locals: 1,
                code: vec![Instruction::Bipush(ret_val), Instruction::Ireturn],
                exception_table: vec![],
                attributes: vec![],
            }],
        };
        let class = Class::from(
            None,
            ClassFile {
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                constant_pool: pool,
                this_class,
                super_class,
                methods: vec![method],
                ..Default::default()
            },
        )?;
        Ok(class)
    };

    let object = thread.class("java/lang/Object").await?;
    let base = make_class("PicWhiteboxBase", "java/lang/Object", 0)?;
    base.set_parent(Some(object))?;
    base.finalize_field_layout()?;
    thread.register_class(base.clone()).await?;
    let mut subs = Vec::new();
    for i in 1..=5i8 {
        let sub = make_class(&format!("PicWhiteboxSub{i}"), "PicWhiteboxBase", i * 10)?;
        sub.set_parent(Some(base.clone()))?;
        sub.finalize_field_layout()?;
        thread.register_class(sub.clone()).await?;
        subs.push(sub);
    }

    // Caller class: `static int call(PicWhiteboxBase b) { return b.val(); }`
    let mut cpool = ConstantPool::default();
    let this_class = cpool.add_class("PicWhiteboxCaller")?;
    let super_class = cpool.add_class("java/lang/Object")?;
    let base_cp = cpool.add_class("PicWhiteboxBase")?;
    let val_ref = cpool.add_method_ref(base_cp, "val", "()I")?;
    let code_name = cpool.add_utf8("Code")?;
    let call_name = cpool.add_utf8("call")?;
    let call_desc = cpool.add_utf8("(LPicWhiteboxBase;)I")?;
    let caller = Class::from(
        None,
        ClassFile {
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            constant_pool: cpool,
            this_class,
            super_class,
            methods: vec![ristretto_classfile::Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: call_name,
                descriptor_index: call_desc,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 1,
                    max_locals: 1,
                    code: vec![
                        Instruction::Aload_0,
                        Instruction::Invokevirtual(val_ref),
                        Instruction::Ireturn,
                    ],
                    exception_table: vec![],
                    attributes: vec![],
                }],
            }],
            ..Default::default()
        },
    )?;
    thread.register_class(caller.clone()).await?;
    let call_method = caller.try_get_method("call", "(LPicWhiteboxBase;)I")?;

    let objs: Vec<Value> = subs
        .iter()
        .map(|c| Value::from_object(gc, Object::new(c.clone()).expect("object")))
        .collect();

    // Warm call into FastFunction cache & populate bimorphic PIC (2 types).
    assert_eq!(
        thread
            .execute(
                &caller,
                &call_method,
                std::slice::from_ref(objs.first().expect("obj 0")),
            )
            .await?,
        Some(Value::Int(10))
    );
    assert_eq!(
        thread
            .execute(
                &caller,
                &call_method,
                std::slice::from_ref(objs.get(1).expect("obj 1")),
            )
            .await?,
        Some(Value::Int(20))
    );
    let compiler = vm.compiler().expect("JIT compiler enabled");
    let fast_fn = compiler
        .fast_cache
        .get(&cache_key(&call_method))
        .and_then(|e| e.function.clone())
        .expect("caller compiled to FastFunction");
    let call_ic = fast_fn.ic_table().calls.first().expect("call IC slot 0");
    assert_eq!(call_ic.state_value(), CallIc::POLYMORPHIC_FAST);
    assert_eq!(call_ic.pic_len(), 2);

    // Populate 3rd and 4th receiver types -> still POLYMORPHIC_FAST with 4 entries.
    assert_eq!(
        thread
            .execute(
                &caller,
                &call_method,
                std::slice::from_ref(objs.get(2).expect("obj 2")),
            )
            .await?,
        Some(Value::Int(30))
    );
    assert_eq!(
        thread
            .execute(
                &caller,
                &call_method,
                std::slice::from_ref(objs.get(3).expect("obj 3")),
            )
            .await?,
        Some(Value::Int(40))
    );
    assert_eq!(call_ic.state_value(), CallIc::POLYMORPHIC_FAST);
    assert_eq!(call_ic.pic_len(), 4);

    // 5th distinct receiver type transitions CallIc to MEGAMORPHIC.
    assert_eq!(
        thread
            .execute(
                &caller,
                &call_method,
                std::slice::from_ref(objs.get(4).expect("obj 4")),
            )
            .await?,
        Some(Value::Int(50))
    );
    assert_eq!(call_ic.state_value(), CallIc::MEGAMORPHIC);

    // Class redefinition invalidation resets CallIc slots on retired FastFunctions.
    vm.invalidate_method_caches();
    assert_eq!(call_ic.state_value(), CallIc::UNRESOLVED);
    assert_eq!(call_ic.pic_len(), 0);
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "white-box test builds synthetic invokedynamic bootstrap class covering ConstantCallSite, MutableCallSite, and error replay"
)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn invokedynamic_direct_constant_mutable_callsite_and_error_replay() -> crate::Result<()> {
    use ristretto_classfile::attributes::{Attribute, BootstrapMethod, Instruction};
    use ristretto_classfile::{
        ClassAccessFlags, ClassFile, ConstantPool, MethodAccessFlags, ReferenceKind,
    };
    use ristretto_classloader::Value;
    use ristretto_jit::fast::IndyIc;

    let (vm, thread) = crate::test::thread().await?;

    // Build a synthetic class with 3 invokedynamic call sites:
    // 1. ConstantCallSite targeting static method `addOne(I)I` -> IndyIc::DIRECT_STATIC_FAST
    // 2. MutableCallSite switching from `addOne` to `addTen` via `setTarget` -> IndyIc::SLOW_ONLY
    // 3. Broken bootstrap throwing RuntimeException -> BootstrapMethodError cached & replayed!
    let mut pool = ConstantPool::default();
    let this_class = pool.add_class("IndyWhitebox")?;
    let super_class = pool.add_class("java/lang/Object")?;
    let code_name = pool.add_utf8("Code")?;
    let bsm_attr_name = pool.add_utf8("BootstrapMethods")?;

    let lookup_cls = pool.add_class("java/lang/invoke/MethodHandles$Lookup")?;
    let ccs_cls = pool.add_class("java/lang/invoke/ConstantCallSite")?;
    let mcs_cls = pool.add_class("java/lang/invoke/MutableCallSite")?;
    let re_cls = pool.add_class("java/lang/RuntimeException")?;
    let find_static = pool.add_method_ref(
        lookup_cls,
        "findStatic",
        "(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
    )?;
    let ccs_init = pool.add_method_ref(ccs_cls, "<init>", "(Ljava/lang/invoke/MethodHandle;)V")?;
    let mcs_init = pool.add_method_ref(mcs_cls, "<init>", "(Ljava/lang/invoke/MethodHandle;)V")?;
    let mcs_set_target =
        pool.add_method_ref(mcs_cls, "setTarget", "(Ljava/lang/invoke/MethodHandle;)V")?;
    let re_init = pool.add_method_ref(re_cls, "<init>", "(Ljava/lang/String;)V")?;
    let mcs_field = pool.add_field_ref(
        this_class,
        "MUTABLE_CS",
        "Ljava/lang/invoke/MutableCallSite;",
    )?;
    let bsm_count_field = pool.add_field_ref(this_class, "FAIL_COUNT", "I")?;
    let add_one_str = pool.add_string("addOne")?;
    let add_ten_str = pool.add_string("addTen")?;
    let fail_msg_str = pool.add_string("bsm-fail")?;
    let method_handles_cls = pool.add_class("java/lang/invoke/MethodHandles")?;
    let mhs_lookup = pool.add_method_ref(
        method_handles_cls,
        "lookup",
        "()Ljava/lang/invoke/MethodHandles$Lookup;",
    )?;
    let mt_cls = pool.add_class("java/lang/invoke/MethodType")?;
    let mt_method_type = pool.add_method_ref(
        mt_cls,
        "methodType",
        "(Ljava/lang/Class;Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
    )?;
    let int_cls = pool.add_class("java/lang/Integer")?;
    let int_type_field = pool.add_field_ref(int_cls, "TYPE", "Ljava/lang/Class;")?;
    let str_cls = pool.add_class("java/lang/String")?;
    let const_str_val = pool.add_string("constant-singleton")?;
    let mhs_constant = pool.add_method_ref(
        method_handles_cls,
        "constant",
        "(Ljava/lang/Class;Ljava/lang/Object;)Ljava/lang/invoke/MethodHandle;",
    )?;

    let bsm_const_ref = pool.add_method_ref(
        this_class,
        "bsmConst",
        "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;",
    )?;
    let bsm_const_mh = pool.add_method_handle(ReferenceKind::InvokeStatic, bsm_const_ref)?;

    let bsm_mut_ref = pool.add_method_ref(
        this_class,
        "bsmMutable",
        "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;",
    )?;
    let bsm_mut_mh = pool.add_method_handle(ReferenceKind::InvokeStatic, bsm_mut_ref)?;

    let bsm_fail_ref = pool.add_method_ref(
        this_class,
        "bsmFail",
        "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;",
    )?;
    let bsm_fail_mh = pool.add_method_handle(ReferenceKind::InvokeStatic, bsm_fail_ref)?;

    let bsm_val_ref = pool.add_method_ref(
        this_class,
        "bsmConstVal",
        "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;",
    )?;
    let bsm_val_mh = pool.add_method_handle(ReferenceKind::InvokeStatic, bsm_val_ref)?;

    let indy_const = pool.add_invoke_dynamic(0, "addOne", "(I)I")?;
    let indy_mut = pool.add_invoke_dynamic(1, "mutOp", "(I)I")?;
    let indy_fail = pool.add_invoke_dynamic(2, "failOp", "()V")?;
    let indy_val = pool.add_invoke_dynamic(3, "getSingleton", "()Ljava/lang/String;")?;

    let fields = vec![
        ristretto_classfile::Field {
            access_flags: ristretto_classfile::FieldAccessFlags::PUBLIC
                | ristretto_classfile::FieldAccessFlags::STATIC,
            name_index: pool.add_utf8("MUTABLE_CS")?,
            descriptor_index: pool.add_utf8("Ljava/lang/invoke/MutableCallSite;")?,
            field_type: ristretto_classfile::FieldType::Object(
                "java/lang/invoke/MutableCallSite".into(),
            ),
            attributes: vec![],
        },
        ristretto_classfile::Field {
            access_flags: ristretto_classfile::FieldAccessFlags::PUBLIC
                | ristretto_classfile::FieldAccessFlags::STATIC,
            name_index: pool.add_utf8("FAIL_COUNT")?,
            descriptor_index: pool.add_utf8("I")?,
            field_type: ristretto_classfile::FieldType::Base(ristretto_classfile::BaseType::Int),
            attributes: vec![],
        },
    ];

    let methods = vec![
        // static int addOne(int x) { return x + 1; }
        ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: pool.add_utf8("addOne")?,
            descriptor_index: pool.add_utf8("(I)I")?,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 2,
                max_locals: 1,
                code: vec![
                    Instruction::Iload_0,
                    Instruction::Iconst_1,
                    Instruction::Iadd,
                    Instruction::Ireturn,
                ],
                exception_table: vec![],
                attributes: vec![],
            }],
        },
        // static int addTen(int x) { return x + 10; }
        ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: pool.add_utf8("addTen")?,
            descriptor_index: pool.add_utf8("(I)I")?,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 2,
                max_locals: 1,
                code: vec![
                    Instruction::Iload_0,
                    Instruction::Bipush(10),
                    Instruction::Iadd,
                    Instruction::Ireturn,
                ],
                exception_table: vec![],
                attributes: vec![],
            }],
        },
        // static CallSite bsmConst(Lookup, String, MethodType)
        ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: pool.add_utf8("bsmConst")?,
            descriptor_index: pool.add_utf8(
                "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;",
            )?,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 6,
                max_locals: 3,
                code: vec![
                    Instruction::New(ccs_cls),
                    Instruction::Dup,
                    Instruction::Aload_0,
                    Instruction::Ldc_w(this_class),
                    Instruction::Ldc_w(add_one_str),
                    Instruction::Aload_2,
                    Instruction::Invokevirtual(find_static),
                    Instruction::Invokespecial(ccs_init),
                    Instruction::Areturn,
                ],
                exception_table: vec![],
                attributes: vec![],
            }],
        },
        // static CallSite bsmMutable(Lookup, String, MethodType)
        ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: pool.add_utf8("bsmMutable")?,
            descriptor_index: pool.add_utf8(
                "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;",
            )?,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 6,
                max_locals: 4,
                code: vec![
                    Instruction::New(mcs_cls),
                    Instruction::Dup,
                    Instruction::Aload_0,
                    Instruction::Ldc_w(this_class),
                    Instruction::Ldc_w(add_one_str),
                    Instruction::Aload_2,
                    Instruction::Invokevirtual(find_static),
                    Instruction::Invokespecial(mcs_init),
                    Instruction::Dup,
                    Instruction::Putstatic(mcs_field),
                    Instruction::Areturn,
                ],
                exception_table: vec![],
                attributes: vec![],
            }],
        },
        // static void switchMutableToAddTen()
        ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: pool.add_utf8("switchMutableToAddTen")?,
            descriptor_index: pool.add_utf8("()V")?,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 6,
                max_locals: 0,
                code: vec![
                    Instruction::Getstatic(mcs_field),
                    Instruction::Invokestatic(mhs_lookup),
                    Instruction::Ldc_w(this_class),
                    Instruction::Ldc_w(add_ten_str),
                    Instruction::Getstatic(int_type_field),
                    Instruction::Getstatic(int_type_field),
                    Instruction::Invokestatic(mt_method_type),
                    Instruction::Invokevirtual(find_static),
                    Instruction::Invokevirtual(mcs_set_target),
                    Instruction::Return,
                ],
                exception_table: vec![],
                attributes: vec![],
            }],
        },
        // static CallSite bsmFail(Lookup, String, MethodType)
        ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: pool.add_utf8("bsmFail")?,
            descriptor_index: pool.add_utf8(
                "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;",
            )?,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 3,
                max_locals: 3,
                code: vec![
                    Instruction::Getstatic(bsm_count_field),
                    Instruction::Iconst_1,
                    Instruction::Iadd,
                    Instruction::Putstatic(bsm_count_field),
                    Instruction::New(re_cls),
                    Instruction::Dup,
                    Instruction::Ldc_w(fail_msg_str),
                    Instruction::Invokespecial(re_init),
                    Instruction::Athrow,
                ],
                exception_table: vec![],
                attributes: vec![],
            }],
        },
        // static int callConst(int x) { invokedynamic indy_const }
        ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: pool.add_utf8("callConst")?,
            descriptor_index: pool.add_utf8("(I)I")?,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 1,
                max_locals: 1,
                code: vec![
                    Instruction::Iload_0,
                    Instruction::Invokedynamic(indy_const),
                    Instruction::Ireturn,
                ],
                exception_table: vec![],
                attributes: vec![],
            }],
        },
        // static int callMut(int x) { invokedynamic indy_mut }
        ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: pool.add_utf8("callMut")?,
            descriptor_index: pool.add_utf8("(I)I")?,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 1,
                max_locals: 1,
                code: vec![
                    Instruction::Iload_0,
                    Instruction::Invokedynamic(indy_mut),
                    Instruction::Ireturn,
                ],
                exception_table: vec![],
                attributes: vec![],
            }],
        },
        // static void callFail() { invokedynamic indy_fail }
        ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: pool.add_utf8("callFail")?,
            descriptor_index: pool.add_utf8("()V")?,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 0,
                max_locals: 0,
                code: vec![Instruction::Invokedynamic(indy_fail), Instruction::Return],
                exception_table: vec![],
                attributes: vec![],
            }],
        },
        // static CallSite bsmConstVal(Lookup, String, MethodType)
        ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: pool.add_utf8("bsmConstVal")?,
            descriptor_index: pool.add_utf8(
                "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;",
            )?,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 4,
                max_locals: 3,
                code: vec![
                    Instruction::New(ccs_cls),
                    Instruction::Dup,
                    Instruction::Ldc_w(str_cls),
                    Instruction::Ldc_w(const_str_val),
                    Instruction::Invokestatic(mhs_constant),
                    Instruction::Invokespecial(ccs_init),
                    Instruction::Areturn,
                ],
                exception_table: vec![],
                attributes: vec![],
            }],
        },
        // static String callConstVal() { invokedynamic indy_val }
        ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: pool.add_utf8("callConstVal")?,
            descriptor_index: pool.add_utf8("()Ljava/lang/String;")?,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 1,
                max_locals: 0,
                code: vec![Instruction::Invokedynamic(indy_val), Instruction::Areturn],
                exception_table: vec![],
                attributes: vec![],
            }],
        },
    ];

    let class = Class::from(
        None,
        ClassFile {
            version: ristretto_classfile::JAVA_21,
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            constant_pool: pool,
            this_class,
            super_class,
            fields,
            methods,
            attributes: vec![Attribute::BootstrapMethods {
                name_index: bsm_attr_name,
                methods: vec![
                    BootstrapMethod {
                        bootstrap_method_ref: bsm_const_mh,
                        arguments: vec![],
                    },
                    BootstrapMethod {
                        bootstrap_method_ref: bsm_mut_mh,
                        arguments: vec![],
                    },
                    BootstrapMethod {
                        bootstrap_method_ref: bsm_fail_mh,
                        arguments: vec![],
                    },
                    BootstrapMethod {
                        bootstrap_method_ref: bsm_val_mh,
                        arguments: vec![],
                    },
                ],
            }],
            ..Default::default()
        },
    )?;
    thread.register_class(class.clone()).await?;

    // 1. ConstantCallSite direct static MH -> caches IndyIc::DIRECT_STATIC_FAST.
    let call_const = class.try_get_method("callConst", "(I)I")?;
    assert_eq!(
        thread
            .execute(&class, &call_const, &[Value::Int(41)])
            .await?,
        Some(Value::Int(42))
    );
    let compiler = vm.compiler().expect("JIT compiler enabled");
    let const_fn = compiler
        .fast_cache
        .get(&cache_key(&call_const))
        .and_then(|e| e.function.clone())
        .expect("callConst compiled");
    assert_eq!(
        const_fn
            .ic_table()
            .indys
            .first()
            .expect("indy IC")
            .state_value(),
        IndyIc::DIRECT_STATIC_FAST
    );
    // Second call hits native DIRECT_STATIC_FAST fast path!
    assert_eq!(
        thread
            .execute(&class, &call_const, &[Value::Int(99)])
            .await?,
        Some(Value::Int(100))
    );

    // 2. MutableCallSite -> IndyIc::SLOW_ONLY; setTarget() takes effect immediately!
    let call_mut = class.try_get_method("callMut", "(I)I")?;
    let switch_mut = class.try_get_method("switchMutableToAddTen", "()V")?;
    assert_eq!(
        thread.execute(&class, &call_mut, &[Value::Int(5)]).await?,
        Some(Value::Int(6))
    );
    let mut_fn = compiler
        .fast_cache
        .get(&cache_key(&call_mut))
        .and_then(|e| e.function.clone())
        .expect("callMut compiled");
    assert_eq!(
        mut_fn
            .ic_table()
            .indys
            .first()
            .expect("indy IC")
            .state_value(),
        IndyIc::SLOW_ONLY
    );
    thread.execute(&class, &switch_mut, &[] as &[Value]).await?;
    assert_eq!(
        thread.execute(&class, &call_mut, &[Value::Int(5)]).await?,
        Some(Value::Int(15))
    );

    // 3. BootstrapMethodError caching & replay without re-running bootstrap method!
    let call_fail = class.try_get_method("callFail", "()V")?;
    for _ in 0..3 {
        let err = thread
            .execute(&class, &call_fail, &[] as &[Value])
            .await
            .unwrap_err();
        let crate::Error::Throwable(exc) = err else {
            panic!("expected BootstrapMethodError, got {err:?}");
        };
        assert_eq!(
            exc.as_object_ref()?.class().name(),
            "java/lang/BootstrapMethodError"
        );
    }
    assert_eq!(
        class.static_value("FAIL_COUNT")?.as_i32()?,
        1,
        "bootstrap method must only execute once; subsequent calls must replay cached LinkageError"
    );

    // 4. ConstantCallSite wrapping MethodHandles.constant (same pattern as zero-capture
    // LambdaMetafactory singletons) -> caches IndyIc::CONSTANT_VALUE!
    let call_const_val = class.try_get_method("callConstVal", "()Ljava/lang/String;")?;
    let first = thread
        .execute(&class, &call_const_val, &[] as &[Value])
        .await?
        .expect("string result");
    assert_eq!(first.as_string()?, "constant-singleton");
    let val_fn = compiler
        .fast_cache
        .get(&cache_key(&call_const_val))
        .and_then(|e| e.function.clone())
        .expect("callConstVal compiled");
    assert_eq!(
        val_fn
            .ic_table()
            .indys
            .first()
            .expect("indy IC")
            .state_value(),
        IndyIc::CONSTANT_VALUE
    );
    let second = thread
        .execute(&class, &call_const_val, &[] as &[Value])
        .await?
        .expect("string result");
    assert_eq!(second.as_string()?, "constant-singleton");
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "white-box test builds synthetic classes and exercises active/retired IC eviction on class unload"
)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn on_classes_unloaded_evicts_retires_and_resets_fast_jit_caches() -> crate::Result<()> {
    use ahash::AHashSet;
    use ristretto_classfile::attributes::{Attribute, Instruction};
    use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, MethodAccessFlags};
    use ristretto_classloader::{Object, Value};
    use ristretto_jit::fast::CallIc;

    let (vm, thread) = crate::test::thread().await?;
    let gc = vm.garbage_collector();

    let make_class = |name: &str, super_name: &str, ret_val: i8| -> crate::Result<Arc<Class>> {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class(name)?;
        let super_class = pool.add_class(super_name)?;
        let code_name = pool.add_utf8("Code")?;
        let val_name = pool.add_utf8("val")?;
        let val_desc = pool.add_utf8("()I")?;
        let method = ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC,
            name_index: val_name,
            descriptor_index: val_desc,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 1,
                max_locals: 1,
                code: vec![Instruction::Bipush(ret_val), Instruction::Ireturn],
                exception_table: vec![],
                attributes: vec![],
            }],
        };
        Ok(Class::from(
            None,
            ClassFile {
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                constant_pool: pool,
                this_class,
                super_class,
                methods: vec![method],
                ..Default::default()
            },
        )?)
    };

    let object = thread.class("java/lang/Object").await?;
    let base = make_class("UnloadIcBase", "java/lang/Object", 0)?;
    base.set_parent(Some(object))?;
    base.finalize_field_layout()?;
    thread.register_class(base.clone()).await?;
    let sub1 = make_class("UnloadIcSub1", "UnloadIcBase", 11)?;
    sub1.set_parent(Some(base.clone()))?;
    sub1.finalize_field_layout()?;
    thread.register_class(sub1.clone()).await?;
    let sub2 = make_class("UnloadIcSub2", "UnloadIcBase", 22)?;
    sub2.set_parent(Some(base.clone()))?;
    sub2.finalize_field_layout()?;
    thread.register_class(sub2.clone()).await?;

    let mut cpool = ConstantPool::default();
    let this_class = cpool.add_class("UnloadIcCaller")?;
    let super_class = cpool.add_class("java/lang/Object")?;
    let base_cp = cpool.add_class("UnloadIcBase")?;
    let val_ref = cpool.add_method_ref(base_cp, "val", "()I")?;
    let code_name = cpool.add_utf8("Code")?;
    let call_name = cpool.add_utf8("call")?;
    let call_desc = cpool.add_utf8("(LUnloadIcBase;)I")?;
    let caller = Class::from(
        None,
        ClassFile {
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            constant_pool: cpool,
            this_class,
            super_class,
            methods: vec![ristretto_classfile::Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: call_name,
                descriptor_index: call_desc,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 1,
                    max_locals: 1,
                    code: vec![
                        Instruction::Aload_0,
                        Instruction::Invokevirtual(val_ref),
                        Instruction::Ireturn,
                    ],
                    exception_table: vec![],
                    attributes: vec![],
                }],
            }],
            ..Default::default()
        },
    )?;
    thread.register_class(caller.clone()).await?;
    let call_method = caller.try_get_method("call", "(LUnloadIcBase;)I")?;

    let obj1 = Value::from_object(gc, Object::new(sub1.clone())?);
    let obj2 = Value::from_object(gc, Object::new(sub2.clone())?);
    let sub1_tid = sub1.gc_type_id(gc)?;
    let sub2_tid = sub2.gc_type_id(gc)?;
    let compiler = vm.compiler().expect("JIT compiler enabled");

    // 1. Stack-sensitive method populates negative `FastCacheEntry { function: None }` and sets
    //    `JIT_GATE_FAST_REJECTED` so future `compile_fast` calls short-circuit immediately.
    let class_cls = thread.class("java/lang/Class").await?;
    let for_name = class_cls.try_get_method("forName", "(Ljava/lang/String;)Ljava/lang/Class;")?;
    assert!(
        compiler
            .compile_fast(&vm, &thread, &class_cls, &for_name)
            .await
            .is_none()
    );
    assert_ne!(
        for_name.jit_gate_flags() & Method::JIT_GATE_FAST_REJECTED,
        0
    );

    // 2. Populate CallIc with `sub1` and `sub2`, then unload `sub1_tid` -> retires from fast_cache.
    assert_eq!(
        thread
            .execute(&caller, &call_method, std::slice::from_ref(&obj1))
            .await?,
        Some(Value::Int(11))
    );
    assert_eq!(
        thread
            .execute(&caller, &call_method, std::slice::from_ref(&obj2))
            .await?,
        Some(Value::Int(22))
    );
    let fn_retired = compiler
        .fast_cache
        .get(&cache_key(&call_method))
        .and_then(|e| e.function.clone())
        .expect("caller compiled");
    assert!(
        fn_retired
            .ic_table()
            .references_type_ids(|tid| tid == sub1_tid)
    );
    compiler.on_classes_unloaded(&AHashSet::new(), &AHashSet::from([sub1_tid]));
    assert!(!compiler.fast_cache.contains_key(&cache_key(&call_method)));

    // 3. Re-execute to recompile with `sub2_tid`, push a second retired copy referencing `sub2_tid`,
    //    and unload `sub2_tid` -> resets IC on surviving retired entry AND retires active entry.
    assert_eq!(
        thread
            .execute(&caller, &call_method, std::slice::from_ref(&obj2))
            .await?,
        Some(Value::Int(22))
    );
    let fn_active = compiler
        .fast_cache
        .get(&cache_key(&call_method))
        .and_then(|e| e.function.clone())
        .expect("caller recompiled");
    compiler
        .retired_fast_functions
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push((
            cache_key(&call_method),
            Arc::as_ptr(&caller) as usize,
            Vec::new(),
            fn_active.clone(),
        ));
    compiler.on_classes_unloaded(&AHashSet::new(), &AHashSet::from([sub2_tid]));
    assert_eq!(
        fn_active
            .ic_table()
            .calls
            .first()
            .expect("call IC")
            .state_value(),
        CallIc::UNRESOLVED
    );

    // 3b. Recompile once, push a retired copy for `call_method`, and verify CHA invalidation
    //     resets both the active cache entry and the still-executing retired copy.
    assert_eq!(
        thread
            .execute(&caller, &call_method, std::slice::from_ref(&obj2))
            .await?,
        Some(Value::Int(22))
    );
    let fn_retired = compiler
        .fast_cache
        .get(&cache_key(&call_method))
        .and_then(|e| e.function.clone())
        .expect("caller recompiled before CHA invalidation");
    compiler
        .retired_fast_functions
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push((
            cache_key(&call_method),
            Arc::as_ptr(&caller) as usize,
            Vec::new(),
            fn_retired.clone(),
        ));
    compiler.invalidate_cha_dependents(&[cache_key(&call_method)]);
    assert_eq!(
        fn_retired
            .ic_table()
            .calls
            .first()
            .expect("call IC")
            .state_value(),
        CallIc::UNRESOLVED
    );
    assert!(!compiler.fast_cache.contains_key(&cache_key(&call_method)));

    // 4. Recompile once more, then unload `caller` itself -> evicts active AND drops retired entries.
    assert_eq!(
        thread
            .execute(&caller, &call_method, std::slice::from_ref(&obj1))
            .await?,
        Some(Value::Int(11))
    );
    compiler.on_classes_unloaded(
        &AHashSet::from([Arc::as_ptr(&caller) as usize]),
        &AHashSet::from([sub1_tid]),
    );
    assert!(!compiler.fast_cache.contains_key(&cache_key(&call_method)));
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "white-box test builds a synthetic class exercising IndyIc::CONSTRUCT_FAST and thin-lock/inflation/static-sync JIT paths"
)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn indy_construct_fast_and_jit_monitor_paths() -> crate::Result<()> {
    use ristretto_classfile::attributes::{Attribute, BootstrapMethod, Instruction};
    use ristretto_classfile::{
        ClassAccessFlags, ClassFile, ConstantPool, Field, FieldAccessFlags, FieldType,
        MethodAccessFlags, ReferenceKind,
    };
    use ristretto_classloader::{Object, Value};
    use ristretto_jit::fast::IndyIc;

    let (vm, thread) = crate::test::thread().await?;
    let gc = vm.garbage_collector();
    let object_class = thread.class("java/lang/Object").await?;

    // Target box class: `public class IndyBox { public int v; public IndyBox(int v) { this.v = v; } }`
    let mut bpool = ConstantPool::default();
    let box_this = bpool.add_class("IndyConstructBox")?;
    let box_super = bpool.add_class("java/lang/Object")?;
    let box_obj_init = bpool.add_method_ref(box_super, "<init>", "()V")?;
    let box_v_field = bpool.add_field_ref(box_this, "v", "I")?;
    let box_code = bpool.add_utf8("Code")?;
    let v_name = bpool.add_utf8("v")?;
    let v_desc = bpool.add_utf8("I")?;
    let box_init_name = bpool.add_utf8("<init>")?;
    let box_init_desc = bpool.add_utf8("(I)V")?;
    let box_class = Class::from(
        None,
        ClassFile {
            version: ristretto_classfile::JAVA_21,
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            constant_pool: bpool,
            this_class: box_this,
            super_class: box_super,
            fields: vec![Field {
                access_flags: FieldAccessFlags::PUBLIC,
                name_index: v_name,
                descriptor_index: v_desc,
                field_type: FieldType::Base(ristretto_classfile::BaseType::Int),
                attributes: vec![],
            }],
            methods: vec![ristretto_classfile::Method {
                access_flags: MethodAccessFlags::PUBLIC,
                name_index: box_init_name,
                descriptor_index: box_init_desc,
                attributes: vec![Attribute::Code {
                    name_index: box_code,
                    max_stack: 2,
                    max_locals: 2,
                    code: vec![
                        Instruction::Aload_0,
                        Instruction::Invokespecial(box_obj_init),
                        Instruction::Aload_0,
                        Instruction::Iload_1,
                        Instruction::Putfield(box_v_field),
                        Instruction::Return,
                    ],
                    exception_table: vec![],
                    attributes: vec![],
                }],
            }],
            ..Default::default()
        },
    )?;
    box_class.set_parent(Some(object_class.clone()))?;
    thread.register_class(box_class.clone()).await?;

    // Harness class combining `IndyIc::CONSTRUCT_FAST` and JIT monitor/synchronized paths.
    let mut pool = ConstantPool::default();
    let this_class = pool.add_class("IndyConstructAndMonitorHarness")?;
    let super_class = pool.add_class("java/lang/Object")?;
    let box_cls_ref = pool.add_class("IndyConstructBox")?;
    let lookup_cls = pool.add_class("java/lang/invoke/MethodHandles$Lookup")?;
    let ccs_cls = pool.add_class("java/lang/invoke/ConstantCallSite")?;
    let mt_cls = pool.add_class("java/lang/invoke/MethodType")?;
    let int_cls = pool.add_class("java/lang/Integer")?;
    let void_cls = pool.add_class("java/lang/Void")?;
    let int_type = pool.add_field_ref(int_cls, "TYPE", "Ljava/lang/Class;")?;
    let void_type = pool.add_field_ref(void_cls, "TYPE", "Ljava/lang/Class;")?;
    let mt_of = pool.add_method_ref(
        mt_cls,
        "methodType",
        "(Ljava/lang/Class;Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
    )?;
    let find_ctor = pool.add_method_ref(
        lookup_cls,
        "findConstructor",
        "(Ljava/lang/Class;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
    )?;
    let ccs_init = pool.add_method_ref(ccs_cls, "<init>", "(Ljava/lang/invoke/MethodHandle;)V")?;
    let bsm_desc = "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;";
    let bsm_ref = pool.add_method_ref(this_class, "bsmCtor", bsm_desc)?;
    let bsm_mh = pool.add_method_handle(ReferenceKind::InvokeStatic, bsm_ref)?;
    let indy_ctor = pool.add_invoke_dynamic(0, "make", "(I)LIndyConstructBox;")?;
    let static_sync_ref = pool.add_method_ref(this_class, "staticSync", "(I)I")?;
    let reentrant_ref = pool.add_method_ref(this_class, "syncReentrant", "(I)I")?;
    let code_name = pool.add_utf8("Code")?;
    let bsm_attr = pool.add_utf8("BootstrapMethods")?;

    let methods = vec![
        ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: pool.add_utf8("bsmCtor")?,
            descriptor_index: pool.add_utf8(bsm_desc)?,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 6,
                max_locals: 3,
                code: vec![
                    Instruction::New(ccs_cls),
                    Instruction::Dup,
                    Instruction::Aload_0,
                    Instruction::Ldc_w(box_cls_ref),
                    Instruction::Getstatic(void_type),
                    Instruction::Getstatic(int_type),
                    Instruction::Invokestatic(mt_of),
                    Instruction::Invokevirtual(find_ctor),
                    Instruction::Invokespecial(ccs_init),
                    Instruction::Areturn,
                ],
                exception_table: vec![],
                attributes: vec![],
            }],
        },
        ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: pool.add_utf8("makeBox")?,
            descriptor_index: pool.add_utf8("(I)LIndyConstructBox;")?,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 2,
                max_locals: 1,
                code: vec![
                    Instruction::Iload_0,
                    Instruction::Invokedynamic(indy_ctor),
                    Instruction::Areturn,
                ],
                exception_table: vec![],
                attributes: vec![],
            }],
        },
        // `public static synchronized int staticSync(int x) { return x + 1; }`
        ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC
                | MethodAccessFlags::STATIC
                | MethodAccessFlags::SYNCHRONIZED,
            name_index: pool.add_utf8("staticSync")?,
            descriptor_index: pool.add_utf8("(I)I")?,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 2,
                max_locals: 1,
                code: vec![
                    Instruction::Iload_0,
                    Instruction::Iconst_1,
                    Instruction::Iadd,
                    Instruction::Ireturn,
                ],
                exception_table: vec![],
                attributes: vec![],
            }],
        },
        // `public synchronized int syncReentrant(int n) { return n <= 0 ? 0 : 1 + syncReentrant(n - 1); }`
        ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::SYNCHRONIZED,
            name_index: pool.add_utf8("syncReentrant")?,
            descriptor_index: pool.add_utf8("(I)I")?,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 4,
                max_locals: 2,
                code: vec![
                    Instruction::Iload_1,
                    Instruction::Ifgt(5),
                    Instruction::Iconst_0,
                    Instruction::Ireturn,
                    Instruction::Iconst_1,
                    Instruction::Aload_0,
                    Instruction::Iload_1,
                    Instruction::Iconst_1,
                    Instruction::Isub,
                    Instruction::Invokevirtual(reentrant_ref),
                    Instruction::Iadd,
                    Instruction::Ireturn,
                ],
                exception_table: vec![],
                attributes: vec![],
            }],
        },
        // `public static int nestedMonitors(Object a, Object b) { synchronized(a) { synchronized(b) { return staticSync(10); } } }`
        ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: pool.add_utf8("nestedMonitors")?,
            descriptor_index: pool.add_utf8("(Ljava/lang/Object;Ljava/lang/Object;)I")?,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 2,
                max_locals: 3,
                code: vec![
                    Instruction::Aload_0,
                    Instruction::Monitorenter,
                    Instruction::Aload_1,
                    Instruction::Monitorenter,
                    Instruction::Bipush(10),
                    Instruction::Invokestatic(static_sync_ref),
                    Instruction::Istore_2,
                    Instruction::Aload_1,
                    Instruction::Monitorexit,
                    Instruction::Aload_0,
                    Instruction::Monitorexit,
                    Instruction::Iload_2,
                    Instruction::Ireturn,
                ],
                exception_table: vec![],
                attributes: vec![],
            }],
        },
        // `public static void monitorNull(Object o) { synchronized(o) {} }`
        ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: pool.add_utf8("monitorNull")?,
            descriptor_index: pool.add_utf8("(Ljava/lang/Object;)V")?,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 1,
                max_locals: 1,
                code: vec![
                    Instruction::Aload_0,
                    Instruction::Monitorenter,
                    Instruction::Aload_0,
                    Instruction::Monitorexit,
                    Instruction::Return,
                ],
                exception_table: vec![],
                attributes: vec![],
            }],
        },
    ];

    let harness = Class::from(
        None,
        ClassFile {
            version: ristretto_classfile::JAVA_21,
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            constant_pool: pool,
            this_class,
            super_class,
            methods,
            attributes: vec![Attribute::BootstrapMethods {
                name_index: bsm_attr,
                methods: vec![BootstrapMethod {
                    bootstrap_method_ref: bsm_mh,
                    arguments: vec![],
                }],
            }],
            ..Default::default()
        },
    )?;
    harness.set_parent(Some(object_class.clone()))?;
    thread.register_class(harness.clone()).await?;

    // 1. Verify IndyIc::CONSTRUCT_FAST first-call resolution and second-call inline fast path.
    let make_box = harness.try_get_method("makeBox", "(I)LIndyConstructBox;")?;
    let first = thread
        .execute(&harness, &make_box, &[Value::Int(77)])
        .await
        .expect("step 1 makeBox first call")
        .expect("IndyConstructBox");
    assert_eq!(first.as_object_ref()?.value("v")?.as_i32()?, 77);
    let compiler = vm.compiler().expect("JIT compiler enabled");
    let make_fn = compiler
        .fast_cache
        .get(&cache_key(&make_box))
        .and_then(|e| e.function.clone())
        .expect("makeBox compiled");
    assert_eq!(
        make_fn
            .ic_table()
            .indys
            .first()
            .expect("indy IC")
            .state_value(),
        IndyIc::CONSTRUCT_FAST
    );
    let second = thread
        .execute(&harness, &make_box, &[Value::Int(99)])
        .await
        .expect("step 2 makeBox second call")
        .expect("IndyConstructBox");
    assert_eq!(second.as_object_ref()?.value("v")?.as_i32()?, 99);

    // 2. Verify instance synchronized reentrant thin-locking, nested monitor inflation,
    // static synchronized mirror acquisition (lazy + cached), and null monitorenter NPE.
    let recv = Value::from_object(gc, Object::new(harness.clone())?);
    let sync_reentrant = harness.try_get_method("syncReentrant", "(I)I")?;
    assert_eq!(
        thread
            .execute(&harness, &sync_reentrant, &[recv.clone(), Value::Int(4)])
            .await
            .expect("step 3 syncReentrant"),
        Some(Value::Int(4))
    );
    let lock_a = Value::from_object(gc, Object::new(object_class.clone())?);
    let lock_b = Value::from_object(gc, Object::new(object_class)?);
    let nested =
        harness.try_get_method("nestedMonitors", "(Ljava/lang/Object;Ljava/lang/Object;)I")?;
    assert_eq!(
        thread
            .execute(&harness, &nested, &[lock_a.clone(), lock_b.clone()])
            .await
            .expect("step 4 nestedMonitors first"),
        Some(Value::Int(11))
    );
    // Second call hits the already-materialized Class mirror fast path in `jit_fast_monitorenter_static`.
    assert_eq!(
        thread
            .execute(&harness, &nested, &[lock_a, lock_b])
            .await
            .expect("step 5 nestedMonitors second"),
        Some(Value::Int(11))
    );
    let monitor_null = harness.try_get_method("monitorNull", "(Ljava/lang/Object;)V")?;
    let err = thread
        .execute(&harness, &monitor_null, &[Value::Object(None)])
        .await
        .unwrap_err();
    let crate::Error::Throwable(exc) = err else {
        panic!("expected NullPointerException, got {err:?}");
    };
    assert_eq!(
        exc.as_object_ref()?.class().name(),
        "java/lang/NullPointerException"
    );
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "white-box test constructing synthetic bytecode and verifying both deopt and OSR"
)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn deopt_frame_reconstruction_and_direct_osr_entry() -> crate::Result<()> {
    use crate::thread::DeoptFrameInput;
    use ristretto_classfile::attributes::{Attribute, Instruction};
    use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, MethodAccessFlags};
    use ristretto_classloader::Value;
    use ristretto_jit::fast::FastValueKind;

    let (vm, thread) = crate::test::thread().await?;
    let mut pool = ConstantPool::default();
    let this_class = pool.add_class("DeoptAndOsrWhitebox")?;
    let super_class = pool.add_class("java/lang/Object")?;
    let code_name = pool.add_utf8("Code")?;
    let inner_ref = pool.add_method_ref(this_class, "inner", "(I)I")?;
    let methods = vec![
        // static int inner(int x) { int y = x + 5; return y * 3; }
        // bci: 0:iload_0, 1:iconst_5, 2:iadd, 3:istore_1, 4:iload_1, 5:iconst_3, 6:imul, 7:ireturn
        ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: pool.add_utf8("inner")?,
            descriptor_index: pool.add_utf8("(I)I")?,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 2,
                max_locals: 2,
                code: vec![
                    Instruction::Iload_0,
                    Instruction::Iconst_5,
                    Instruction::Iadd,
                    Instruction::Istore_1,
                    Instruction::Iload_1,
                    Instruction::Iconst_3,
                    Instruction::Imul,
                    Instruction::Ireturn,
                ],
                exception_table: vec![],
                attributes: vec![],
            }],
        },
        // static int outer(int a, int b) { return a + inner(b); }
        // bci: 0:iload_0, 1:iload_1, 2:invokestatic(3B), 5:iadd, 6:ireturn
        ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: pool.add_utf8("outer")?,
            descriptor_index: pool.add_utf8("(II)I")?,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 2,
                max_locals: 2,
                code: vec![
                    Instruction::Iload_0,
                    Instruction::Iload_1,
                    Instruction::Invokestatic(inner_ref),
                    Instruction::Iadd,
                    Instruction::Ireturn,
                ],
                exception_table: vec![],
                attributes: vec![],
            }],
        },
        // static int loopSum(int n) { int acc = 0; int i = 0; while (i < n) { acc += i; i++; } return acc; }
        // bci: 0:iconst_0, 1:istore_1, 2:iconst_0, 3:istore_2,
        //      4:iload_2, 5:iload_0, 6:if_icmpge(+13 -> 19),
        //      9:iload_1, 10:iload_2, 11:iadd, 12:istore_1,
        //      13:iinc(2,1), 16:goto(-12 -> 4),
        //      19:iload_1, 20:ireturn
        ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: pool.add_utf8("loopSum")?,
            descriptor_index: pool.add_utf8("(I)I")?,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 2,
                max_locals: 3,
                code: vec![
                    Instruction::Iconst_0,
                    Instruction::Istore_1,
                    Instruction::Iconst_0,
                    Instruction::Istore_2,
                    Instruction::Iload_2,
                    Instruction::Iload_0,
                    Instruction::If_icmpge(13),
                    Instruction::Iload_1,
                    Instruction::Iload_2,
                    Instruction::Iadd,
                    Instruction::Istore_1,
                    Instruction::Iinc(2, 1),
                    Instruction::Goto(-12),
                    Instruction::Iload_1,
                    Instruction::Ireturn,
                ],
                exception_table: vec![],
                attributes: vec![],
            }],
        },
        // static String callToString(Object o) { return o.toString(); } (virtual, non-inlined CallIc)
        {
            let obj_to_str =
                pool.add_method_ref(super_class, "toString", "()Ljava/lang/String;")?;
            ristretto_classfile::Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: pool.add_utf8("callToString")?,
                descriptor_index: pool.add_utf8("(Ljava/lang/Object;)Ljava/lang/String;")?,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 1,
                    max_locals: 1,
                    code: vec![
                        Instruction::Aload_0,
                        Instruction::Invokevirtual(obj_to_str),
                        Instruction::Areturn,
                    ],
                    exception_table: vec![],
                    attributes: vec![],
                }],
            }
        },
    ];
    let class = Class::from(
        None,
        ClassFile {
            version: ristretto_classfile::JAVA_21,
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            constant_pool: pool,
            this_class,
            super_class,
            methods,
            ..Default::default()
        },
    )?;
    thread.register_class(class.clone()).await?;
    let class = thread
        .load_referenced_class(&class, class.java_name())
        .await?;

    let inner = class.try_get_method("inner", "(I)I")?;
    let outer = class.try_get_method("outer", "(II)I")?;
    let loop_sum = class.try_get_method("loopSum", "(I)I")?;
    let call_to_str =
        class.try_get_method("callToString", "(Ljava/lang/Object;)Ljava/lang/String;")?;

    // 1. Nested 2-frame Register-VM deoptimization: `outer` suspended at `bci=2` (with `a=10`
    //    on its operand stack waiting for `inner`'s return!) + `inner` suspended mid-body at
    //    `bci=4` (with `y = 25` in local 1). Expected result: 10 + (25 * 3) = 85.
    let deopt_res = thread
        .execute_deopt_frames(
            vec![
                DeoptFrameInput {
                    class: class.clone(),
                    method: outer.clone(),
                    bci: 2,
                    locals: vec![(0, Value::Int(10)), (1, Value::Int(20))],
                    stack: vec![Value::Int(10)],
                    has_return_type: true,
                },
                DeoptFrameInput {
                    class: class.clone(),
                    method: inner.clone(),
                    bci: 4,
                    locals: vec![(0, Value::Int(20)), (1, Value::Int(25))],
                    stack: vec![],
                    has_return_type: true,
                },
            ],
            false,
        )
        .await?;
    assert_eq!(deopt_res, Some(Value::Int(85)));

    // 2. Direct OSR compilation & mid-loop execution at `osr_bci = 4` with `n=100, acc=45, i=10`:
    //    computes 45 + sum(10..100) = sum(0..100) = 4950!
    let compiler = vm.compiler().expect("JIT compiler enabled");
    let local_kinds = [FastValueKind::Int, FastValueKind::Int, FastValueKind::Int];
    let osr_fn = compiler
        .compile_osr(&vm, &thread, &class, &loop_sum, 4, &local_kinds)
        .await
        .expect("OSR loop header must compile");
    let raw_locals = [100u64, 45u64, 10u64];
    let osr_res = crate::fast_jit::execute_fast_osr(
        &osr_fn,
        &raw_locals,
        &[],
        vm.garbage_collector(),
        &vm,
        &thread,
    )
    .await?;
    assert_eq!(osr_res, Some(Value::Int(4950)));

    // 3. `invalidate_cha_dependents` also invalidates target addresses cached in `osr_cache`,
    //    and `on_classes_unloaded` cleans `observed_mega_hits`, `loop_caller_methods`,
    //    `rebundled_caller_pairs`, and `stabilized_mega_callees`.
    let inner_fn = compiler
        .compile_fast(&vm, &thread, &class, &inner)
        .await
        .expect("inner compiled");
    let call_fn = compiler
        .compile_fast(&vm, &thread, &class, &call_to_str)
        .await
        .expect("callToString compiled");
    let inner_addr = inner_fn.entry_point_addr();
    let inner_key = cache_key(&inner);
    let loop_key = cache_key(&loop_sum);
    let call_table = call_fn.ic_table();
    let call_epoch = call_table.call_epoch();
    let call0 = call_table.calls.first().expect("call slot 0");
    assert!(call_table.try_populate_call(
        call0,
        call_epoch,
        ristretto_jit::fast::CallIcTarget::DirectFast {
            fn_ptr: inner_addr,
            owner: inner_fn.clone(),
        },
    ));
    compiler.osr_cache.insert(
        (loop_key, 4, Vec::new()),
        FastCacheEntry {
            declaring_class_ptr: Arc::as_ptr(&class) as usize,
            inlined_class_ptrs: Vec::new(),
            function: Some(call_fn.clone()),
            compiled_recv_gen: 0,
        },
    );
    compiler.invalidate_cha_dependents(&[inner_key]);
    assert_eq!(
        call0.state_value(),
        ristretto_jit::fast::CallIc::UNRESOLVED,
        "invalidate_cha_dependents must invalidate CallIc entries inside osr_cache"
    );

    compiler
        .observed_mega_hits
        .insert((inner_key, 0), ahash::AHashMap::from([(777u32, 10u64)]));
    compiler.loop_caller_methods.insert(
        loop_key,
        (Arc::downgrade(&class), Arc::downgrade(&loop_sum)),
    );
    compiler
        .rebundled_caller_pairs
        .insert((loop_key, inner_key));
    compiler.stabilized_mega_callees.insert(inner_key);
    compiler.on_classes_unloaded(
        &ahash::AHashSet::from([Arc::as_ptr(&class) as usize]),
        &ahash::AHashSet::from([777u32]),
    );
    assert!(!compiler.observed_mega_hits.contains_key(&(inner_key, 0)));
    assert!(!compiler.loop_caller_methods.contains_key(&loop_key));
    assert!(
        !compiler
            .rebundled_caller_pairs
            .contains(&(loop_key, inner_key))
    );
    assert!(!compiler.stabilized_mega_callees.contains(&inner_key));

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end JIT verification of object/array Unsafe reference ops, GC barriers, and Reference.refersTo"
)]
async fn unsafe_reference_and_refers_to_inline_fast_paths() -> crate::Result<()> {
    use ristretto_classfile::FieldAccessFlags;
    use ristretto_classfile::attributes::{Attribute, Instruction};
    use ristretto_classfile::{
        ClassAccessFlags, ClassFile, ConstantPool, Field, MethodAccessFlags,
    };
    use ristretto_classloader::{Class, Value};
    use ristretto_jit::fast::CallIc;

    let config = crate::ConfigurationBuilder::default()
        .add_export(crate::ModuleExport::new(
            "java.base",
            "jdk.internal.misc",
            crate::ALL_UNNAMED,
        ))
        .batch_compilation(false)
        .build()?;
    let vm = crate::VM::new(config).await?;
    let thread = vm.primordial_thread().await?;
    let object_class = thread.class("java/lang/Object").await?;
    let unsafe_class = thread.class("jdk/internal/misc/Unsafe").await?;
    let weak_ref_class = thread.class("java/lang/ref/WeakReference").await?;
    let _ = thread.class("[Ljava/lang/Object;").await?;

    // Helper class with a single reference instance field `slot`.
    let holder_class = {
        let mut pool = ConstantPool::default();
        let this_cls = pool.add_class("UnsafeRefHolder")?;
        let super_cls = pool.add_class("java/lang/Object")?;
        let slot_name = pool.add_utf8("slot")?;
        let slot_desc = pool.add_utf8("Ljava/lang/Object;")?;
        let cls = Class::from(
            None,
            ClassFile {
                version: ristretto_classfile::JAVA_21,
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                constant_pool: pool,
                this_class: this_cls,
                super_class: super_cls,
                fields: vec![Field {
                    access_flags: FieldAccessFlags::PUBLIC,
                    name_index: slot_name,
                    descriptor_index: slot_desc,
                    field_type: ristretto_classfile::FieldType::Object(
                        ristretto_classfile::JavaString::from("java/lang/Object"),
                    ),
                    attributes: vec![],
                }],
                ..Default::default()
            },
        )?;
        cls.set_parent(Some(object_class.clone()))?;
        thread.register_class(cls.clone()).await?;
        cls
    };

    // Harness with JIT-compiled methods invoking `Unsafe` reference ops and `Reference.refersTo0`.
    let mut pool = ConstantPool::default();
    let this_cls = pool.add_class("UnsafeRefInlineHarness")?;
    let super_cls = pool.add_class("java/lang/Object")?;
    let code_name = pool.add_utf8("Code")?;
    let unsafe_cls_idx = pool.add_class("jdk/internal/misc/Unsafe")?;
    let ref_cls_idx = pool.add_class("java/lang/ref/Reference")?;
    let get_ref_v = pool.add_method_ref(
        unsafe_cls_idx,
        "getReferenceVolatile",
        "(Ljava/lang/Object;J)Ljava/lang/Object;",
    )?;
    let put_ref_v = pool.add_method_ref(
        unsafe_cls_idx,
        "putReferenceVolatile",
        "(Ljava/lang/Object;JLjava/lang/Object;)V",
    )?;
    let cas_ref = pool.add_method_ref(
        unsafe_cls_idx,
        "compareAndSetReference",
        "(Ljava/lang/Object;JLjava/lang/Object;Ljava/lang/Object;)Z",
    )?;
    let xchg_ref = pool.add_method_ref(
        unsafe_cls_idx,
        "getAndSetReference",
        "(Ljava/lang/Object;JLjava/lang/Object;)Ljava/lang/Object;",
    )?;
    let refers_to = pool.add_method_ref(ref_cls_idx, "refersTo", "(Ljava/lang/Object;)Z")?;

    let methods = vec![
        ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: pool.add_utf8("getRef")?,
            descriptor_index: pool
                .add_utf8("(Ljdk/internal/misc/Unsafe;Ljava/lang/Object;J)Ljava/lang/Object;")?,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 4,
                max_locals: 4,
                code: vec![
                    Instruction::Aload_0,
                    Instruction::Aload_1,
                    Instruction::Lload_2,
                    Instruction::Invokevirtual(get_ref_v),
                    Instruction::Areturn,
                ],
                exception_table: vec![],
                attributes: vec![],
            }],
        },
        ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: pool.add_utf8("putRef")?,
            descriptor_index: pool
                .add_utf8("(Ljdk/internal/misc/Unsafe;Ljava/lang/Object;JLjava/lang/Object;)V")?,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 5,
                max_locals: 5,
                code: vec![
                    Instruction::Aload_0,
                    Instruction::Aload_1,
                    Instruction::Lload_2,
                    Instruction::Aload(4),
                    Instruction::Invokevirtual(put_ref_v),
                    Instruction::Return,
                ],
                exception_table: vec![],
                attributes: vec![],
            }],
        },
        ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: pool.add_utf8("casRef")?,
            descriptor_index: pool.add_utf8(
                "(Ljdk/internal/misc/Unsafe;Ljava/lang/Object;JLjava/lang/Object;Ljava/lang/Object;)Z",
            )?,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 6,
                max_locals: 6,
                code: vec![
                    Instruction::Aload_0,
                    Instruction::Aload_1,
                    Instruction::Lload_2,
                    Instruction::Aload(4),
                    Instruction::Aload(5),
                    Instruction::Invokevirtual(cas_ref),
                    Instruction::Ireturn,
                ],
                exception_table: vec![],
                attributes: vec![],
            }],
        },
        ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: pool.add_utf8("xchgRef")?,
            descriptor_index: pool.add_utf8(
                "(Ljdk/internal/misc/Unsafe;Ljava/lang/Object;JLjava/lang/Object;)Ljava/lang/Object;",
            )?,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 5,
                max_locals: 5,
                code: vec![
                    Instruction::Aload_0,
                    Instruction::Aload_1,
                    Instruction::Lload_2,
                    Instruction::Aload(4),
                    Instruction::Invokevirtual(xchg_ref),
                    Instruction::Areturn,
                ],
                exception_table: vec![],
                attributes: vec![],
            }],
        },
        ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: pool.add_utf8("checkRefersTo")?,
            descriptor_index: pool.add_utf8("(Ljava/lang/ref/Reference;Ljava/lang/Object;)Z")?,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 2,
                max_locals: 2,
                code: vec![
                    Instruction::Aload_0,
                    Instruction::Aload_1,
                    Instruction::Invokevirtual(refers_to),
                    Instruction::Ireturn,
                ],
                exception_table: vec![],
                attributes: vec![],
            }],
        },
    ];

    let harness = Class::from(
        None,
        ClassFile {
            version: ristretto_classfile::JAVA_21,
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            constant_pool: pool,
            this_class: this_cls,
            super_class: super_cls,
            methods,
            ..Default::default()
        },
    )?;
    harness.set_parent(Some(object_class.clone()))?;
    thread.register_class(harness.clone()).await?;

    let compiler = vm.compiler().expect("JIT compiler enabled");
    let get_m = harness.try_get_method(
        "getRef",
        "(Ljdk/internal/misc/Unsafe;Ljava/lang/Object;J)Ljava/lang/Object;",
    )?;
    let put_m = harness.try_get_method(
        "putRef",
        "(Ljdk/internal/misc/Unsafe;Ljava/lang/Object;JLjava/lang/Object;)V",
    )?;
    let cas_m = harness.try_get_method(
        "casRef",
        "(Ljdk/internal/misc/Unsafe;Ljava/lang/Object;JLjava/lang/Object;Ljava/lang/Object;)Z",
    )?;
    let xchg_m = harness.try_get_method(
        "xchgRef",
        "(Ljdk/internal/misc/Unsafe;Ljava/lang/Object;JLjava/lang/Object;)Ljava/lang/Object;",
    )?;
    let refers_m = harness.try_get_method(
        "checkRefersTo",
        "(Ljava/lang/ref/Reference;Ljava/lang/Object;)Z",
    )?;

    let get_fn = compiler
        .compile_fast_eager(&vm, &thread, &harness, &get_m)
        .await
        .expect("getRef compiled");
    let put_fn = compiler
        .compile_fast_eager(&vm, &thread, &harness, &put_m)
        .await
        .expect("putRef compiled");
    let cas_fn = compiler
        .compile_fast_eager(&vm, &thread, &harness, &cas_m)
        .await
        .expect("casRef compiled");
    let xchg_fn = compiler
        .compile_fast_eager(&vm, &thread, &harness, &xchg_m)
        .await
        .expect("xchgRef compiled");
    let refers_fn = compiler
        .compile_fast_eager(&vm, &thread, &harness, &refers_m)
        .await
        .expect("checkRefersTo0 compiled");

    let unsafe_inst = Value::new_object(
        vm.garbage_collector(),
        ristretto_classloader::Reference::from(ristretto_classloader::Object::new(unsafe_class)?),
    );
    let obj_a = Value::new_object(
        vm.garbage_collector(),
        ristretto_classloader::Reference::from(ristretto_classloader::Object::new(
            object_class.clone(),
        )?),
    );
    let obj_b = Value::new_object(
        vm.garbage_collector(),
        ristretto_classloader::Reference::from(ristretto_classloader::Object::new(
            object_class.clone(),
        )?),
    );
    let obj_c = Value::new_object(
        vm.garbage_collector(),
        ristretto_classloader::Reference::from(ristretto_classloader::Object::new(
            object_class.clone(),
        )?),
    );

    // 1. Object-instance reference field fast path (zero CallIc fallback!).
    let holder = Value::new_object(
        vm.garbage_collector(),
        ristretto_classloader::Reference::from(ristretto_classloader::Object::new(
            holder_class.clone(),
        )?),
    );
    let slot_off = i64::from(
        *holder_class
            .instance_layout()?
            .slot_offsets
            .first()
            .expect("slot 0"),
    );
    thread
        .execute(
            &harness,
            &put_m,
            &[
                unsafe_inst.clone(),
                holder.clone(),
                Value::Long(slot_off),
                obj_a.clone(),
            ],
        )
        .await?;
    let got1 = thread
        .execute(
            &harness,
            &get_m,
            &[unsafe_inst.clone(), holder.clone(), Value::Long(slot_off)],
        )
        .await?
        .expect("obj_a");
    assert_eq!(got1, obj_a);

    // CAS hit (obj_a -> obj_b) and miss (obj_a != obj_b).
    let cas_hit = thread
        .execute(
            &harness,
            &cas_m,
            &[
                unsafe_inst.clone(),
                holder.clone(),
                Value::Long(slot_off),
                obj_a.clone(),
                obj_b.clone(),
            ],
        )
        .await?;
    assert_eq!(cas_hit, Some(Value::Int(1)));
    let cas_miss = thread
        .execute(
            &harness,
            &cas_m,
            &[
                unsafe_inst.clone(),
                holder.clone(),
                Value::Long(slot_off),
                obj_a.clone(),
                obj_c.clone(),
            ],
        )
        .await?;
    assert_eq!(cas_miss, Some(Value::Int(0)));

    // XCHG (obj_b -> obj_c) returns obj_b.
    let prev = thread
        .execute(
            &harness,
            &xchg_m,
            &[
                unsafe_inst.clone(),
                holder.clone(),
                Value::Long(slot_off),
                obj_c.clone(),
            ],
        )
        .await?
        .expect("obj_b");
    assert_eq!(prev, obj_b);
    let got_c = thread
        .execute(
            &harness,
            &get_m,
            &[unsafe_inst.clone(), holder.clone(), Value::Long(slot_off)],
        )
        .await?
        .expect("obj_c");
    assert_eq!(got_c, obj_c);

    // 2. Reference array (`Object[]`) fast path (zero CallIc fallback!).
    let arr_cls = thread.class("[Ljava/lang/Object;").await?;
    let arr = Value::new_object(
        vm.garbage_collector(),
        ristretto_classloader::Reference::try_from((arr_cls, vec![Value::Object(None); 4]))?,
    );
    let elem2_off = i64::try_from(2 * size_of::<ristretto_gc::HeapRef>())?;
    thread
        .execute(
            &harness,
            &put_m,
            &[
                unsafe_inst.clone(),
                arr.clone(),
                Value::Long(elem2_off),
                obj_a.clone(),
            ],
        )
        .await?;
    let elem_cas_ok = thread
        .execute(
            &harness,
            &cas_m,
            &[
                unsafe_inst.clone(),
                arr.clone(),
                Value::Long(elem2_off),
                obj_a.clone(),
                obj_b.clone(),
            ],
        )
        .await?;
    assert_eq!(elem_cas_ok, Some(Value::Int(1)));
    let arr_got = thread
        .execute(
            &harness,
            &get_m,
            &[unsafe_inst.clone(), arr.clone(), Value::Long(elem2_off)],
        )
        .await?
        .expect("obj_b");
    assert_eq!(arr_got, obj_b);

    // Verify GC barriers preserved stored objects across collection.
    vm.garbage_collector().collect();
    let post_gc = thread
        .execute(
            &harness,
            &get_m,
            &[unsafe_inst.clone(), arr.clone(), Value::Long(elem2_off)],
        )
        .await?
        .expect("obj_b after GC");
    assert_eq!(post_gc, obj_b);

    // Confirm EVERY call stayed on the inline Cranelift IR fast path (CallIc untouched!).
    for (name, f) in [
        ("getRef", &get_fn),
        ("putRef", &put_fn),
        ("casRef", &cas_fn),
        ("xchgRef", &xchg_fn),
    ] {
        assert_eq!(
            f.ic_table().calls.first().expect("call 0").state_value(),
            CallIc::UNRESOLVED,
            "{name} must stay on inline IR fast path without populating CallIc"
        );
    }

    // 3. `Reference.refersTo0` inline IR fast path (zero CallIc fallback when GC is idle!).
    let weak_ref = vm
        .object(
            "java/lang/ref/WeakReference",
            "Ljava/lang/Object;",
            std::slice::from_ref(&obj_a),
        )
        .await?;
    let eq_true = thread
        .execute(&harness, &refers_m, &[weak_ref.clone(), obj_a.clone()])
        .await?;
    assert_eq!(eq_true, Some(Value::Int(1)));
    let eq_false = thread
        .execute(&harness, &refers_m, &[weak_ref.clone(), obj_b.clone()])
        .await?;
    assert_eq!(eq_false, Some(Value::Int(0)));
    assert_eq!(
        refers_fn
            .ic_table()
            .calls
            .first()
            .expect("call 0")
            .state_value(),
        CallIc::UNRESOLVED,
        "Reference.refersTo0 must stay on inline IR fast path when GC is idle"
    );

    // 4. `Unsafe.getReference` on `WeakReference.referent` MUST fall back to CallIc (`FLAG_HAS_REFERENT`).
    let ref_slot = weak_ref_class
        .java_reference_field_slot(ristretto_classloader::JavaReferenceField::Referent)?;
    let ref_off = i64::from(
        *weak_ref_class
            .instance_layout()?
            .slot_offsets
            .get(ref_slot)
            .expect("referent slot"),
    );
    let ref_got = thread
        .execute(
            &harness,
            &get_m,
            &[unsafe_inst, weak_ref, Value::Long(ref_off)],
        )
        .await?
        .expect("obj_a via referent barrier");
    assert_eq!(ref_got, obj_a);
    assert_ne!(
        get_fn
            .ic_table()
            .calls
            .first()
            .expect("call 0")
            .state_value(),
        CallIc::UNRESOLVED,
        "Unsafe.getReference on Reference.referent must route through CallIc referent barrier"
    );

    Ok(())
}

#[test]
fn fast_rejection_checks_generation_and_latch_is_monotonic() -> crate::Result<()> {
    use ristretto_classfile::attributes::{Attribute, Instruction};
    use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, MethodAccessFlags};

    let compiler = Compiler::new(false, false).expect("JIT compiler");

    let mut cp = ConstantPool::default();
    let this_class = cp.add_class("RejectionGenerationTest")?;
    let super_class = cp.add_class("java/lang/Object")?;
    let code_utf8 = cp.add_utf8("Code")?;
    let m_name = cp.add_utf8("noop")?;
    let m_desc = cp.add_utf8("()V")?;
    let class = Class::from(
        None,
        ClassFile {
            version: ristretto_classfile::JAVA_21,
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            constant_pool: cp,
            this_class,
            super_class,
            methods: vec![ristretto_classfile::Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: m_name,
                descriptor_index: m_desc,
                attributes: vec![Attribute::Code {
                    name_index: code_utf8,
                    max_stack: 1,
                    max_locals: 0,
                    code: vec![Instruction::Return],
                    exception_table: Vec::new(),
                    attributes: Vec::new(),
                }],
            }],
            ..Default::default()
        },
    )?;
    let method = class.try_get_method("noop", "()V")?;
    let key = cache_key(&method);
    let declaring_class_ptr = Arc::as_ptr(&class) as usize;

    assert!(!compiler.has_fast_cache_entries());
    let gen0 = compiler
        .generation
        .load(std::sync::atomic::Ordering::Acquire);

    // Simulate concurrent `invalidate_all()` advancing `generation` before a stale rejection lands.
    compiler.invalidate_all();
    compiler.publish_fast_rejection(key, declaring_class_ptr, &method, gen0, true);
    assert!(
        !compiler.fast_cache.contains_key(&key),
        "stale pre-invalidation rejection must not be published into fast_cache"
    );
    assert_eq!(
        method.jit_gate_flags() & Method::JIT_GATE_FAST_REJECTED,
        0,
        "stale pre-invalidation rejection must not set JIT_GATE_FAST_REJECTED"
    );
    assert!(!compiler.has_fast_cache_entries());

    // A rejection matching the current generation publishes cleanly and latches `has_fast_cache_entries`.
    let gen1 = compiler
        .generation
        .load(std::sync::atomic::Ordering::Acquire);
    compiler.publish_fast_rejection(key, declaring_class_ptr, &method, gen1, true);
    assert!(compiler.has_fast_cache_entries());
    assert!(compiler.is_fast_rejected(&class, &method));
    assert_ne!(method.jit_gate_flags() & Method::JIT_GATE_FAST_REJECTED, 0);

    // Subsequent `invalidate_all()` clears `fast_cache` without resetting the monotonic latch.
    compiler.invalidate_all();
    assert!(!compiler.fast_cache.contains_key(&key));
    assert!(
        compiler.has_fast_cache_entries(),
        "fast_cache_has_entries must remain latched monotonically across invalidate_all()"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[expect(
    clippy::too_many_lines,
    reason = "exercises OSR deopt eviction, blacklisting, gate flags, and unloadable-class tombstone cleanup"
)]
async fn on_deopt_evicts_osr_updates_gate_flags_and_cleans_unloaded_tombstones() -> crate::Result<()>
{
    use ristretto_classfile::attributes::{Attribute, Instruction};
    use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, MethodAccessFlags};
    use ristretto_jit::fast::FastValueKind;

    let configuration = crate::ConfigurationBuilder::new()
        .batch_compilation(false)
        .build()?;
    let vm = crate::VM::new(configuration).await?;
    let thread = vm.primordial_thread().await?;
    let compiler = vm.compiler().expect("JIT compiler enabled");

    let mut pool = ConstantPool::default();
    let this_class = pool.add_class("DeoptOsrCleanupTest")?;
    let super_class = pool.add_class("java/lang/Object")?;
    let code_name = pool.add_utf8("Code")?;
    let make_loop_method = |pool: &mut ConstantPool<'_>, name: &str| -> crate::Result<_> {
        Ok(ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: pool.add_utf8(name)?,
            descriptor_index: pool.add_utf8("(I)I")?,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 2,
                max_locals: 3,
                code: vec![
                    Instruction::Iconst_0,
                    Instruction::Istore_1,
                    Instruction::Iconst_0,
                    Instruction::Istore_2,
                    Instruction::Iload_2,
                    Instruction::Iload_0,
                    Instruction::If_icmpge(13),
                    Instruction::Iload_1,
                    Instruction::Iload_2,
                    Instruction::Iadd,
                    Instruction::Istore_1,
                    Instruction::Iinc(2, 1),
                    Instruction::Goto(-12),
                    Instruction::Iload_1,
                    Instruction::Ireturn,
                ],
                exception_table: vec![],
                attributes: vec![],
            }],
        })
    };
    let methods = vec![
        make_loop_method(&mut pool, "osrOnlyLoop")?,
        make_loop_method(&mut pool, "fastThenDeoptLoop")?,
        make_loop_method(&mut pool, "subThresholdDeoptLoop")?,
    ];
    let class = Class::from(
        None,
        ClassFile {
            version: ristretto_classfile::JAVA_21,
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            constant_pool: pool,
            this_class,
            super_class,
            methods,
            ..Default::default()
        },
    )?;
    thread.register_class(class.clone()).await?;
    let class = thread
        .load_referenced_class(&class, class.java_name())
        .await?;
    let class_ptr = Arc::as_ptr(&class) as usize;
    let local_kinds = [FastValueKind::Int, FastValueKind::Int, FastValueKind::Int];

    // 1. OSR-only method (never populated in `fast_cache`) hits 4 deopts:
    //    - Deopts 1..3 evict `osr_cache` + `osr_bci_index` (status becomes `None`) and allow recompile.
    //    - Deopt 4 blacklists both `fast_cache` and `osr_cache` with `declaring_class_ptr == class_ptr`
    //      (never `0`), marks `osr_bci_status == Some(false)`, sets `JIT_GATE_FAST_REJECTED`, and
    //      prevents subsequent `compile_osr` / `compile_fast` from re-entering compiled code.
    let osr_only = class.try_get_method("osrOnlyLoop", "(I)I")?;
    let osr_only_key = cache_key(&osr_only);
    let osr_key = (osr_only_key, 4usize, local_kinds.to_vec());

    for deopt_num in 1..4u32 {
        let osr_fn = compiler
            .compile_osr(&vm, &thread, &class, &osr_only, 4, &local_kinds)
            .await;
        assert!(
            osr_fn.is_some(),
            "OSR compile before deopt #{deopt_num} must succeed"
        );
        assert_eq!(compiler.osr_bci_status(&osr_only, 4), Some(true));
        compiler.on_deopt(&class, &osr_only);
        assert!(
            !compiler.osr_cache.contains_key(&osr_key),
            "deopt #{deopt_num} below threshold must evict osr_cache entry"
        );
        assert_eq!(
            compiler.osr_bci_status(&osr_only, 4),
            None,
            "deopt #{deopt_num} below threshold must clear osr_bci_index"
        );
        assert_eq!(
            osr_only.jit_gate_flags() & Method::JIT_GATE_FAST_REJECTED,
            0,
            "deopt #{deopt_num} below threshold must not set JIT_GATE_FAST_REJECTED"
        );
    }

    // Recompile OSR once more and trigger deopt #4 (blacklist threshold) while `fast_cache` is empty.
    assert!(!compiler.fast_cache.contains_key(&osr_only_key));
    let osr_fn4 = compiler
        .compile_osr(&vm, &thread, &class, &osr_only, 4, &local_kinds)
        .await;
    assert!(osr_fn4.is_some());
    compiler.on_deopt(&class, &osr_only);

    let fast_tombstone = compiler
        .fast_cache
        .get(&osr_only_key)
        .expect("deopt #4 must install fast_cache tombstone");
    assert!(fast_tombstone.function.is_none());
    assert_eq!(
        fast_tombstone.declaring_class_ptr, class_ptr,
        "fast_cache tombstone must record real declaring_class_ptr, never 0"
    );
    drop(fast_tombstone);

    let osr_tombstone = compiler
        .osr_cache
        .get(&osr_key)
        .expect("deopt #4 must install osr_cache tombstone");
    assert!(osr_tombstone.function.is_none());
    assert_eq!(osr_tombstone.declaring_class_ptr, class_ptr);
    drop(osr_tombstone);

    assert_eq!(
        compiler.osr_bci_status(&osr_only, 4),
        Some(false),
        "blacklisted OSR loop header must report Some(false) to stop OSR re-entry"
    );
    assert_eq!(
        osr_only.jit_gate_flags() & Method::JIT_GATE_FAST_COMPILED,
        0
    );
    assert_ne!(
        osr_only.jit_gate_flags() & Method::JIT_GATE_FAST_REJECTED,
        0
    );

    // Subsequent `compile_osr` (same or alternate local kinds) and `compile_fast` stay rejected.
    assert!(
        compiler
            .compile_osr(&vm, &thread, &class, &osr_only, 4, &local_kinds)
            .await
            .is_none()
    );
    assert!(
        compiler
            .compile_osr(&vm, &thread, &class, &osr_only, 4, &[])
            .await
            .is_none()
    );
    assert_eq!(compiler.osr_bci_status(&osr_only, 4), Some(false));
    assert!(
        compiler
            .compile_fast(&vm, &thread, &class, &osr_only)
            .await
            .is_none()
    );

    // 2. Compiled fast method hitting deopt #3 (evicting fast_cache and clearing FAST_COMPILED)
    //    followed immediately by in-flight deopt #4 (without recompiling first) still records the
    //    real `declaring_class_ptr` and synchronizes gate flags.
    let fast_deopt = class.try_get_method("fastThenDeoptLoop", "(I)I")?;
    let fast_deopt_key = cache_key(&fast_deopt);
    assert!(
        compiler
            .compile_fast(&vm, &thread, &class, &fast_deopt)
            .await
            .is_some()
    );
    assert_ne!(
        fast_deopt.jit_gate_flags() & Method::JIT_GATE_FAST_COMPILED,
        0
    );
    compiler.on_deopt(&class, &fast_deopt);
    assert_eq!(
        fast_deopt.jit_gate_flags() & Method::JIT_GATE_FAST_COMPILED,
        0,
        "evicting compiled method on deopt must clear JIT_GATE_FAST_COMPILED"
    );
    assert!(!compiler.fast_cache.contains_key(&fast_deopt_key));
    for _ in 0..3 {
        compiler.on_deopt(&class, &fast_deopt);
    }
    let fast_tombstone2 = compiler
        .fast_cache
        .get(&fast_deopt_key)
        .expect("4th deopt must install tombstone");
    assert_eq!(fast_tombstone2.declaring_class_ptr, class_ptr);
    drop(fast_tombstone2);
    assert_ne!(
        fast_deopt.jit_gate_flags() & Method::JIT_GATE_FAST_REJECTED,
        0
    );

    // 3. After `invalidate_all()` clears `fast_cache`, `enqueue_tier1_background_prio` must still
    //    refuse a deopt-blacklisted method (`deopt_counts` persists across invalidations), and a
    //    stale-generation `tier1_in_flight` removal must not clear a newer generation's entry or
    //    `JIT_GATE_TIER1_IN_FLIGHT` hint bit.
    compiler.invalidate_all();
    assert!(!compiler.fast_cache.contains_key(&osr_only_key));
    #[cfg(not(target_family = "wasm"))]
    assert!(
        !compiler.enqueue_tier1_background_prio(&vm, &class, &osr_only, true),
        "deopt-blacklisted method must not be re-enqueued for Tier-1 after invalidate_all()"
    );
    #[cfg(not(target_family = "wasm"))]
    {
        let stale_gen = 1usize;
        let current_gen = 2usize;
        assert!(
            compiler
                .tier1_in_flight
                .try_insert_for_gen(fast_deopt_key, current_gen, || {
                    fast_deopt.set_jit_gate_flag(Method::JIT_GATE_TIER1_IN_FLIGHT);
                })
        );
        assert!(
            !compiler
                .tier1_in_flight
                .remove_if_gen(fast_deopt_key, stale_gen, || {
                    fast_deopt.clear_jit_gate_flag(Method::JIT_GATE_TIER1_IN_FLIGHT);
                })
        );
        assert!(compiler.tier1_in_flight.contains(fast_deopt_key));
        assert_ne!(
            fast_deopt.jit_gate_flags() & Method::JIT_GATE_TIER1_IN_FLIGHT,
            0
        );
        assert!(
            compiler
                .tier1_in_flight
                .remove_if_gen(fast_deopt_key, current_gen, || {
                    fast_deopt.clear_jit_gate_flag(Method::JIT_GATE_TIER1_IN_FLIGHT);
                })
        );
        assert!(!compiler.tier1_in_flight.contains(fast_deopt_key));
        assert_eq!(
            fast_deopt.jit_gate_flags() & Method::JIT_GATE_TIER1_IN_FLIGHT,
            0
        );
    }

    // 4. Method that deopts once (below threshold) has its `deopt_counts` entry cleaned on unload.
    let sub_deopt = class.try_get_method("subThresholdDeoptLoop", "(I)I")?;
    let sub_deopt_key = cache_key(&sub_deopt);
    compiler.on_deopt(&class, &sub_deopt);
    assert!(compiler.deopt_counts.contains_key(&sub_deopt_key));

    // 5. Unloading the declaring class must evict ALL tombstones, OSR entries, and deopt counts.
    compiler.on_classes_unloaded(&ahash::AHashSet::from([class_ptr]), &ahash::AHashSet::new());
    assert!(!compiler.fast_cache.contains_key(&osr_only_key));
    assert!(!compiler.fast_cache.contains_key(&fast_deopt_key));
    assert!(!compiler.osr_cache.contains_key(&osr_key));
    assert_eq!(compiler.osr_bci_status(&osr_only, 4), None);
    assert!(!compiler.deopt_counts.contains_key(&osr_only_key));
    assert!(!compiler.deopt_counts.contains_key(&fast_deopt_key));
    assert!(!compiler.deopt_counts.contains_key(&sub_deopt_key));
    Ok(())
}
