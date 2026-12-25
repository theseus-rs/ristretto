use super::*;
use cranelift::codegen::settings::{self, Configurable};
use ristretto_classfile::{ConstantPool, Version};

struct TestAllocProvider;

impl InlineProvider for TestAllocProvider {
    fn with_inline_callee(
        &self,
        _caller_class_ptr: usize,
        _invoke_kind: u32,
        _cp_index: u16,
        _f: &mut super::super::InlineCalleeCallback<'_>,
    ) -> bool {
        false
    }

    fn resolve_alloc_info(&self, _class_ptr: usize, _cp_idx: u16) -> Option<ResolvedAllocInfo> {
        Some(ResolvedAllocInfo {
            type_id: 42,
            alloc_size: 24,
            is_initialized: true,
            is_finalizable: false,
            is_reference_subclass: false,
            fields: vec![super::super::ResolvedFieldLayout {
                byte_offset: 16,
                kind: FastFieldKind::Int,
                is_volatile: false,
            }],
            owner: None,
        })
    }

    fn resolve_instance_field(
        &self,
        _caller_class_ptr: usize,
        _cp_index: u16,
    ) -> Option<super::super::ResolvedInstanceField> {
        Some(super::super::ResolvedInstanceField {
            byte_offset: 16,
            field_kind: FastFieldKind::Int,
            is_volatile: false,
            is_final: false,
            trust_final: false,
            in_arena: true,
            declaring_class_ptr: 0x1000,
            owner: None,
        })
    }
}

fn build_method_with_perm(perm: Instruction) -> ClassFile<'static> {
    let mut cp = ConstantPool::new();
    let this_class = cp.add_class("TestEa").expect("this");
    let super_class = cp.add_class("java/lang/Object").expect("super");
    let name_idx = cp.add_utf8("make").expect("name");
    let desc_idx = cp.add_utf8("([I)Ljava/lang/Object;").expect("desc");
    let code_name = cp.add_utf8("Code").expect("code");
    let obj_init = cp
        .add_method_ref(super_class, "<init>", "()V")
        .expect("init");
    let code = vec![
        Instruction::New(super_class),
        Instruction::Dup,
        Instruction::Invokespecial(obj_init),
        Instruction::Astore_1,
        Instruction::Aload_0,
        Instruction::Iconst_0,
        perm,
        Instruction::Iaload,
        Instruction::Iconst_1,
        Instruction::Iadd,
        Instruction::Iastore,
        Instruction::Aload_1,
        Instruction::Areturn,
    ];
    let method = Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        name_index: name_idx,
        descriptor_index: desc_idx,
        attributes: vec![Attribute::Code {
            name_index: code_name,
            max_stack: 4,
            max_locals: 2,
            code,
            exception_table: Vec::new(),
            attributes: Vec::new(),
        }],
    };
    ClassFile {
        version: Version::Java8 { minor: 0 },
        constant_pool: cp,
        this_class,
        super_class,
        methods: vec![method],
        ..Default::default()
    }
}

#[test]
fn dup2_and_pop2_abort_escape_analysis_for_local_allocations() {
    let mut flag_builder = settings::builder();
    flag_builder.set("opt_level", "speed").expect("opt");
    let flags = settings::Flags::new(flag_builder);
    let isa = cranelift::native::builder()
        .expect("native isa")
        .finish(flags)
        .expect("finish isa");
    let inline_plan = AHashMap::default();
    let indy_plan = AHashMap::default();

    for perm in [Instruction::Dup2, Instruction::Pop2] {
        let cf = build_method_with_perm(perm);
        let plan = analyze_escape(
            CompileTarget::Native(isa.as_ref()),
            &TestAllocProvider,
            &inline_plan,
            &indy_plan,
            &cf,
            &cf.methods[0],
            0x1000,
        );
        assert!(plan.scalar_allocs.is_empty());
        assert!(plan.no_escape_allocs.is_empty());
    }
}

#[test]
fn exception_handler_propagates_live_alloc_for_escape_and_lock_elision() {
    use ristretto_classfile::attributes::ExceptionTableEntry;

    let mut flag_builder = settings::builder();
    flag_builder.set("opt_level", "speed").expect("opt");
    let flags = settings::Flags::new(flag_builder);
    let isa = cranelift::native::builder()
        .expect("native isa")
        .finish(flags)
        .expect("finish isa");
    let inline_plan = AHashMap::default();
    let indy_plan = AHashMap::default();

    // Mirrors javac bytecode for:
    //   Object lock = new Object();
    //   try { synchronized (lock) { throw exc; } } catch (Throwable t) { escape(lock); }
    let mut cp = ConstantPool::new();
    let this_class = cp.add_class("TestSyncCatch").expect("this");
    let obj_class = cp.add_class("java/lang/Object").expect("obj");
    let name_idx = cp.add_utf8("run").expect("name");
    let desc_idx = cp.add_utf8("(Ljava/lang/Throwable;)V").expect("desc");
    let code_name = cp.add_utf8("Code").expect("code");
    let escape_ref = cp
        .add_method_ref(this_class, "escape", "(Ljava/lang/Object;)V")
        .expect("escape");
    let code = vec![
        Instruction::New(obj_class),           // 0
        Instruction::Astore_1,                 // 3: lock = new Object()
        Instruction::Aload_1,                  // 4
        Instruction::Dup,                      // 5
        Instruction::Astore_2,                 // 6
        Instruction::Monitorenter,             // 7
        Instruction::Aload_0,                  // 8
        Instruction::Athrow,                   // 9
        Instruction::Astore_3,                 // 10 (sync catch-all handler)
        Instruction::Aload_2,                  // 11
        Instruction::Monitorexit,              // 12
        Instruction::Aload_3,                  // 13
        Instruction::Athrow,                   // 14
        Instruction::Astore_2,                 // 15 (outer catch handler)
        Instruction::Aload_1,                  // 16
        Instruction::Invokestatic(escape_ref), // 17: lock escapes in catch handler!
        Instruction::Return,                   // 20
    ];
    let exception_table = vec![
        ExceptionTableEntry {
            range_pc: 8..13,
            handler_pc: 10,
            catch_type: 0,
        },
        ExceptionTableEntry {
            range_pc: 4..15,
            handler_pc: 15,
            catch_type: 0,
        },
    ];
    let method = Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        name_index: name_idx,
        descriptor_index: desc_idx,
        attributes: vec![Attribute::Code {
            name_index: code_name,
            max_stack: 2,
            max_locals: 4,
            code,
            exception_table,
            attributes: Vec::new(),
        }],
    };
    let cf = ClassFile {
        version: Version::Java8 { minor: 0 },
        constant_pool: cp,
        this_class,
        super_class: obj_class,
        methods: vec![method],
        ..Default::default()
    };

    let plan = analyze_escape(
        CompileTarget::Native(isa.as_ref()),
        &TestAllocProvider,
        &inline_plan,
        &indy_plan,
        &cf,
        &cf.methods[0],
        0x1000,
    );
    // Because `lock` escapes in the outer catch handler at BCI 17, neither the `monitorenter`
    // at BCI 7 nor the `monitorexit` at BCI 12 may be elided.
    assert!(plan.no_escape_allocs.is_empty());
    assert!(plan.no_escape_lock_sites.is_empty());
}

#[test]
fn disjoint_same_class_allocs_merge_for_scalar_replacement_while_overlapping_reject() {
    let mut flag_builder = settings::builder();
    flag_builder.set("opt_level", "speed").expect("opt");
    let flags = settings::Flags::new(flag_builder);
    let isa = cranelift::native::builder()
        .expect("native isa")
        .finish(flags)
        .expect("finish isa");
    let inline_plan = AHashMap::default();
    let indy_plan = AHashMap::default();

    // Case 1: Disjoint diamond `Box b = cond ? new Box(1) : new Box(2); return b.v;`
    let mut cp = ConstantPool::new();
    let this_class = cp.add_class("TestMerge").expect("this");
    let box_class = cp.add_class("Box").expect("box");
    let name_idx = cp.add_utf8("disjoint").expect("name");
    let desc_idx = cp.add_utf8("(I)I").expect("desc");
    let code_name = cp.add_utf8("Code").expect("code");
    let fld = cp.add_field_ref(box_class, "v", "I").expect("fld");
    let code = vec![
        Instruction::Iload_0,        // 0
        Instruction::Ifeq(13),       // 1 -> 14
        Instruction::New(box_class), // 4
        Instruction::Dup,            // 7
        Instruction::Iconst_1,       // 8
        Instruction::Putfield(fld),  // 9
        Instruction::Goto(11),       // 12 -> 23 (note: 12+11=23)
        Instruction::New(box_class), // 15? wait: let's compute exact byte offsets!
        Instruction::Dup,
        Instruction::Iconst_2,
        Instruction::Putfield(fld),
        Instruction::Getfield(fld),
        Instruction::Ireturn,
    ];
    // Fix exact branch offsets for `code`:
    // 0: Iload_0 (1)
    // 1: Ifeq (3) -> offset 13 => target 14
    // 4: New (3)
    // 7: Dup (1)
    // 8: Iconst_1 (1)
    // 9: Putfield (3)
    // 12: Goto (3) -> target 23 (offset +11? 15+8=23 -> 12+11=23)
    // 15: New (3) -> so Ifeq target should be 15 (offset 14)!
    // 18: Dup (1)
    // 19: Iconst_2 (1)
    // 20: Putfield (3)
    // 23: Getfield (3) -> Goto at 12 needs +11 => 23!
    // 26: Ireturn (1)
    let mut code = code;
    code[1] = Instruction::Ifeq(14);
    let method = Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        name_index: name_idx,
        descriptor_index: desc_idx,
        attributes: vec![Attribute::Code {
            name_index: code_name,
            max_stack: 3,
            max_locals: 2,
            code,
            exception_table: Vec::new(),
            attributes: Vec::new(),
        }],
    };
    let cf = ClassFile {
        version: Version::Java8 { minor: 0 },
        constant_pool: cp,
        this_class,
        super_class: box_class,
        methods: vec![method],
        ..Default::default()
    };
    let plan = analyze_escape(
        CompileTarget::Native(isa.as_ref()),
        &TestAllocProvider,
        &inline_plan,
        &indy_plan,
        &cf,
        &cf.methods[0],
        0x1000,
    );
    assert_eq!(plan.scalar_allocs.len(), 1);
    assert_eq!(plan.scalar_alloc_aliases.len(), 1);
    assert_eq!(plan.scalar_field_access.len(), 3);

    // Case 2: Overlapping lifetimes: both `a = new Box()` and `b = new Box()` live before merging!
    //   Box a = new Box(); Box b = new Box(); Box c = (cond != 0) ? a : b; return c.v + a.v;
    let mut cp2 = ConstantPool::new();
    let this2 = cp2.add_class("TestOverlap").expect("this2");
    let box2 = cp2.add_class("Box").expect("box2");
    let name2 = cp2.add_utf8("overlap").expect("name2");
    let desc2 = cp2.add_utf8("(I)I").expect("desc2");
    let code_name2 = cp2.add_utf8("Code").expect("code2");
    let fld2 = cp2.add_field_ref(box2, "v", "I").expect("fld2");
    // 0: New (3), 3: Astore_1 (1)
    // 4: New (3), 7: Astore_2 (1) -> `a` in local 1 is LIVE at BCI 4!
    // 8: Iload_0 (1), 9: Ifeq(+7 -> 16) (3)
    // 12: Aload_1 (1), 13: Goto(+4 -> 17) (3)
    // 16: Aload_2 (1)
    // 17: Getfield(fld2) (3)
    // 20: Aload_1 (1), 21: Getfield(fld2) (3), 24: Iadd (1), 25: Ireturn (1)
    let code2 = vec![
        Instruction::New(box2),
        Instruction::Astore_1,
        Instruction::New(box2),
        Instruction::Astore_2,
        Instruction::Iload_0,
        Instruction::Ifeq(7),
        Instruction::Aload_1,
        Instruction::Goto(4),
        Instruction::Aload_2,
        Instruction::Getfield(fld2),
        Instruction::Aload_1,
        Instruction::Getfield(fld2),
        Instruction::Iadd,
        Instruction::Ireturn,
    ];
    let method2 = Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        name_index: name2,
        descriptor_index: desc2,
        attributes: vec![Attribute::Code {
            name_index: code_name2,
            max_stack: 3,
            max_locals: 3,
            code: code2,
            exception_table: Vec::new(),
            attributes: Vec::new(),
        }],
    };
    let cf2 = ClassFile {
        version: Version::Java8 { minor: 0 },
        constant_pool: cp2,
        this_class: this2,
        super_class: box2,
        methods: vec![method2],
        ..Default::default()
    };
    let plan2 = analyze_escape(
        CompileTarget::Native(isa.as_ref()),
        &TestAllocProvider,
        &inline_plan,
        &indy_plan,
        &cf2,
        &cf2.methods[0],
        0x1000,
    );
    assert!(plan2.scalar_allocs.is_empty());
    assert!(plan2.scalar_alloc_aliases.is_empty());
}

#[test]
fn indy_direct_call_with_scalar_receiver_records_non_null_call() {
    struct IndyDirectProvider {
        callee_cf: ClassFile<'static>,
    }

    impl InlineProvider for IndyDirectProvider {
        fn with_inline_callee(
            &self,
            _caller_class_ptr: usize,
            _invoke_kind: u32,
            _cp_index: u16,
            _f: &mut super::super::InlineCalleeCallback<'_>,
        ) -> bool {
            false
        }

        fn with_indy_direct(
            &self,
            _target_class_ptr: usize,
            _target_method_ptr: usize,
            f: &mut super::super::InlineCalleeCallback<'_>,
        ) -> bool {
            f(
                &self.callee_cf,
                &self.callee_cf.methods[0],
                0x2000,
                0x2001,
                InlineCalleeKind::Direct,
                None,
            );
            true
        }

        fn resolve_alloc_info(&self, class_ptr: usize, cp_idx: u16) -> Option<ResolvedAllocInfo> {
            TestAllocProvider.resolve_alloc_info(class_ptr, cp_idx)
        }

        fn resolve_instance_field(
            &self,
            caller_class_ptr: usize,
            cp_index: u16,
        ) -> Option<super::super::ResolvedInstanceField> {
            TestAllocProvider.resolve_instance_field(caller_class_ptr, cp_index)
        }
    }

    let mut flag_builder = settings::builder();
    flag_builder.set("opt_level", "speed").expect("opt");
    let flags = settings::Flags::new(flag_builder);
    let isa = cranelift::native::builder()
        .expect("native isa")
        .finish(flags)
        .expect("finish isa");

    // Callee: int readV(Box self) { return self.v; }
    let mut callee_cp = ConstantPool::new();
    let callee_this = callee_cp.add_class("Box").expect("callee this");
    let callee_fld = callee_cp
        .add_field_ref(callee_this, "v", "I")
        .expect("callee fld");
    let callee_name = callee_cp.add_utf8("readV").expect("callee name");
    let callee_desc = callee_cp.add_utf8("()I").expect("callee desc");
    let callee_code_attr = callee_cp.add_utf8("Code").expect("callee code");
    let callee_method = Method {
        access_flags: MethodAccessFlags::PUBLIC,
        name_index: callee_name,
        descriptor_index: callee_desc,
        attributes: vec![Attribute::Code {
            name_index: callee_code_attr,
            max_stack: 2,
            max_locals: 1,
            code: vec![
                Instruction::Aload_0,
                Instruction::Getfield(callee_fld),
                Instruction::Ireturn,
            ],
            exception_table: Vec::new(),
            attributes: Vec::new(),
        }],
    };
    let callee_class_file = ClassFile {
        version: Version::Java8 { minor: 0 },
        constant_pool: callee_cp,
        this_class: callee_this,
        super_class: callee_this,
        methods: vec![callee_method],
        ..Default::default()
    };

    // Root: Box b = new Box(); b.v = 7; return indy_readV(b);
    let mut cp = ConstantPool::new();
    let this_class = cp.add_class("IndyScalarHost").expect("this");
    let box_class = cp.add_class("Box").expect("box");
    let fld = cp.add_field_ref(box_class, "v", "I").expect("fld");
    let indy_idx = cp.add_invoke_dynamic(0, "readV", "(LBox;)I").expect("indy");
    let name_idx = cp.add_utf8("run").expect("name");
    let desc_idx = cp.add_utf8("()I").expect("desc");
    let code_name = cp.add_utf8("Code").expect("code");
    // 0: New(box) (3), 3: Dup (1), 4: Bipush(7) (2), 6: Putfield(fld) (3), 9: Invokedynamic (5), 14: Ireturn (1)
    let code = vec![
        Instruction::New(box_class),
        Instruction::Dup,
        Instruction::Bipush(7),
        Instruction::Putfield(fld),
        Instruction::Invokedynamic(indy_idx),
        Instruction::Ireturn,
    ];
    let method = Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        name_index: name_idx,
        descriptor_index: desc_idx,
        attributes: vec![Attribute::Code {
            name_index: code_name,
            max_stack: 3,
            max_locals: 1,
            code,
            exception_table: Vec::new(),
            attributes: Vec::new(),
        }],
    };
    let cf = ClassFile {
        version: Version::Java8 { minor: 0 },
        constant_pool: cp,
        this_class,
        super_class: box_class,
        methods: vec![method],
        ..Default::default()
    };

    let inline_plan = AHashMap::default();
    let mut indy_plan = AHashMap::default();
    indy_plan.insert(
        (0usize, 9usize),
        IndyPlanEntry::DirectCall {
            target_class_ptr: 0x2000,
            target_method_ptr: 0x2001,
            has_receiver_null_check: true,
            child_scope_id: 1,
            child_inline_frame_id: 1,
        },
    );

    let provider = IndyDirectProvider {
        callee_cf: callee_class_file,
    };
    let plan = analyze_escape(
        CompileTarget::Native(isa.as_ref()),
        &provider,
        &inline_plan,
        &indy_plan,
        &cf,
        &cf.methods[0],
        0x1000,
    );
    assert!(
        plan.scalar_allocs.contains_key(&(0, 0)),
        "Box allocation should be scalar-replaced across IndyPlanEntry::DirectCall"
    );
    assert!(
        plan.scalar_non_null_calls.contains(&(0, 9)),
        "IndyPlanEntry::DirectCall with scalar receiver must record scalar_non_null_calls so receiver null check is elided"
    );
}
