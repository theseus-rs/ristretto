use super::*;

fn build_final_instance_folding_class() -> crate::Result<Arc<Class>> {
    use ristretto_classfile::attributes::{Attribute, Instruction};
    use ristretto_classfile::{
        BaseType, ClassAccessFlags, ClassFile, ConstantPool, Field, FieldAccessFlags, FieldType,
        MethodAccessFlags,
    };

    let mut pool = ConstantPool::default();
    let this_class = pool.add_class("FinalInstanceFolding")?;
    let object_class = pool.add_class("java/lang/Object")?;
    let object_init_ref = pool.add_method_ref(object_class, "<init>", "()V")?;
    let field_name = pool.add_utf8("value")?;
    let field_desc = pool.add_utf8("I")?;
    let field_ref = pool.add_field_ref(this_class, "value", "I")?;
    let code_name = pool.add_utf8("Code")?;
    let init_name = pool.add_utf8("<init>")?;
    let init_desc = pool.add_utf8("(I)V")?;
    let read_name = pool.add_utf8("read")?;
    let read_desc = pool.add_utf8("()I")?;
    let bad_name = pool.add_utf8("illegalWrite")?;
    let bad_desc = pool.add_utf8("(I)V")?;

    Ok(Class::from(
        None,
        ClassFile {
            version: ristretto_classfile::JAVA_25,
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::FINAL,
            constant_pool: pool,
            this_class,
            super_class: object_class,
            fields: vec![Field {
                access_flags: FieldAccessFlags::PRIVATE | FieldAccessFlags::FINAL,
                name_index: field_name,
                descriptor_index: field_desc,
                field_type: FieldType::Base(BaseType::Int),
                attributes: vec![],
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
                            Instruction::Invokespecial(object_init_ref),
                            Instruction::Aload_0,
                            Instruction::Iload_1,
                            Instruction::Putfield(field_ref),
                            Instruction::Return,
                        ],
                        exception_table: vec![],
                        attributes: vec![],
                    }],
                },
                ristretto_classfile::Method {
                    access_flags: MethodAccessFlags::PUBLIC,
                    name_index: read_name,
                    descriptor_index: read_desc,
                    attributes: vec![Attribute::Code {
                        name_index: code_name,
                        max_stack: 1,
                        max_locals: 1,
                        code: vec![
                            Instruction::Aload_0,
                            Instruction::Getfield(field_ref),
                            Instruction::Ireturn,
                        ],
                        exception_table: vec![],
                        attributes: vec![],
                    }],
                },
                ristretto_classfile::Method {
                    access_flags: MethodAccessFlags::PUBLIC,
                    name_index: bad_name,
                    descriptor_index: bad_desc,
                    attributes: vec![Attribute::Code {
                        name_index: code_name,
                        max_stack: 2,
                        max_locals: 2,
                        code: vec![
                            Instruction::Aload_0,
                            Instruction::Iload_1,
                            Instruction::Putfield(field_ref),
                            Instruction::Return,
                        ],
                        exception_table: vec![],
                        attributes: vec![],
                    }],
                },
            ],
            ..Default::default()
        },
    )?)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn final_instance_field_folds_in_init_and_rejects_outside_init() -> crate::Result<()> {
    use ristretto_classloader::{GcObject, Value};
    use ristretto_jit::fast::FieldIc;
    use std::sync::atomic::Ordering;

    let (vm, thread) = crate::test::thread().await?;
    let class = build_final_instance_folding_class()?;
    thread.register_class(class.clone()).await?;
    let class = thread
        .load_referenced_class(&class, class.java_name())
        .await?;

    let init_method = class.try_get_method("<init>", "(I)V")?;
    let read_method = class.try_get_method("read", "()I")?;
    let bad_method = class.try_get_method("illegalWrite", "(I)V")?;

    let compiler = vm.compiler().expect("JIT compiler enabled");
    let init_fn = compiler
        .compile_fast_eager(&vm, &thread, &class, &init_method)
        .await
        .expect("<init> must compile with fast JIT");

    let instance = Value::Object(Some(GcObject::try_new_instance(
        vm.garbage_collector(),
        &class,
    )?));
    thread
        .execute(&class, &init_method, &[instance.clone(), Value::Int(42)])
        .await?;

    // Compile-time folding skips `FieldIc` lookup / `putfield_slow`, so all precounted
    // field IC slots remain `UNRESOLVED` after `<init>` executes.
    assert_eq!(init_fn.ic_table().fields.len(), 1);
    assert_eq!(
        init_fn
            .ic_table()
            .fields
            .first()
            .map(|ic| ic.state.load(Ordering::Acquire)),
        Some(FieldIc::UNRESOLVED)
    );

    assert_eq!(
        thread
            .execute(&class, &read_method, std::slice::from_ref(&instance))
            .await?,
        Some(Value::Int(42))
    );

    // Non-`<init>` writes to a `final` field must NOT fold and must throw `IllegalAccessError`.
    let err = thread
        .execute(&class, &bad_method, &[instance, Value::Int(99)])
        .await
        .expect_err("non-<init> putfield on final field must throw IllegalAccessError");
    assert!(
        err.to_string().contains("IllegalAccessError"),
        "expected IllegalAccessError, got: {err:?}"
    );
    Ok(())
}

fn build_final_static_folding_class() -> crate::Result<Arc<Class>> {
    use ristretto_classfile::attributes::{Attribute, Instruction};
    use ristretto_classfile::{
        BaseType, ClassAccessFlags, ClassFile, ConstantPool, Field, FieldAccessFlags, FieldType,
        MethodAccessFlags,
    };

    let mut pool = ConstantPool::default();
    let this_class = pool.add_class("FinalStaticFolding")?;
    let object_class = pool.add_class("java/lang/Object")?;
    let field_name = pool.add_utf8("ANSWER")?;
    let field_desc = pool.add_utf8("I")?;
    let field_ref = pool.add_field_ref(this_class, "ANSWER", "I")?;
    let code_name = pool.add_utf8("Code")?;
    let clinit_name = pool.add_utf8("<clinit>")?;
    let clinit_desc = pool.add_utf8("()V")?;
    let read_name = pool.add_utf8("read")?;
    let read_desc = pool.add_utf8("()I")?;
    let bad_name = pool.add_utf8("illegalWrite")?;
    let bad_desc = pool.add_utf8("(I)V")?;

    Ok(Class::from(
        None,
        ClassFile {
            version: ristretto_classfile::JAVA_25,
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::FINAL,
            constant_pool: pool,
            this_class,
            super_class: object_class,
            fields: vec![Field {
                access_flags: FieldAccessFlags::PUBLIC
                    | FieldAccessFlags::STATIC
                    | FieldAccessFlags::FINAL,
                name_index: field_name,
                descriptor_index: field_desc,
                field_type: FieldType::Base(BaseType::Int),
                attributes: vec![],
            }],
            methods: vec![
                ristretto_classfile::Method {
                    access_flags: MethodAccessFlags::STATIC,
                    name_index: clinit_name,
                    descriptor_index: clinit_desc,
                    attributes: vec![Attribute::Code {
                        name_index: code_name,
                        max_stack: 1,
                        max_locals: 0,
                        code: vec![
                            Instruction::Bipush(77),
                            Instruction::Putstatic(field_ref),
                            Instruction::Return,
                        ],
                        exception_table: vec![],
                        attributes: vec![],
                    }],
                },
                ristretto_classfile::Method {
                    access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                    name_index: read_name,
                    descriptor_index: read_desc,
                    attributes: vec![Attribute::Code {
                        name_index: code_name,
                        max_stack: 1,
                        max_locals: 0,
                        code: vec![Instruction::Getstatic(field_ref), Instruction::Ireturn],
                        exception_table: vec![],
                        attributes: vec![],
                    }],
                },
                ristretto_classfile::Method {
                    access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                    name_index: bad_name,
                    descriptor_index: bad_desc,
                    attributes: vec![Attribute::Code {
                        name_index: code_name,
                        max_stack: 1,
                        max_locals: 1,
                        code: vec![
                            Instruction::Iload_0,
                            Instruction::Putstatic(field_ref),
                            Instruction::Return,
                        ],
                        exception_table: vec![],
                        attributes: vec![],
                    }],
                },
            ],
            ..Default::default()
        },
    )?)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn static_final_field_folds_in_clinit_and_rejects_outside_clinit() -> crate::Result<()> {
    use ristretto_classloader::Value;
    use ristretto_jit::fast::StaticIc;
    use std::sync::atomic::Ordering;

    let (vm, thread) = crate::test::thread().await?;
    let class = build_final_static_folding_class()?;
    thread.register_class(class.clone()).await?;
    let class = thread
        .load_referenced_class(&class, class.java_name())
        .await?;

    let clinit_method = class.try_get_method("<clinit>", "()V")?;
    let read_method = class.try_get_method("read", "()I")?;
    let bad_method = class.try_get_method("illegalWrite", "(I)V")?;

    thread.initialize_class(&class).await?;

    let compiler = vm.compiler().expect("JIT compiler enabled");
    let clinit_fn = compiler
        .compile_fast_eager(&vm, &thread, &class, &clinit_method)
        .await
        .expect("<clinit> must compile with fast JIT");

    // `<clinit>` folded its own `static final` primitive `putstatic` at compile time, so the
    // precounted `StaticIc` slot was never populated via `putstatic_slow`.
    assert_eq!(clinit_fn.ic_table().statics.len(), 1);
    assert_eq!(
        clinit_fn
            .ic_table()
            .statics
            .first()
            .map(|ic| ic.state.load(Ordering::Acquire)),
        Some(StaticIc::UNRESOLVED)
    );

    assert_eq!(
        thread
            .execute(&class, &read_method, &[] as &[Value])
            .await?,
        Some(Value::Int(77))
    );

    // Non-`<clinit>` writes to a `static final` field must NOT fold and must throw `IllegalAccessError`.
    let err = thread
        .execute(&class, &bad_method, &[Value::Int(88)])
        .await
        .expect_err("non-<clinit> putstatic on static final field must throw IllegalAccessError");
    assert!(
        err.to_string().contains("IllegalAccessError"),
        "expected IllegalAccessError, got: {err:?}"
    );
    Ok(())
}
