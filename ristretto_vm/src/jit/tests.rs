use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mixed_width_duplication_executes_through_fast_jit() -> crate::Result<()> {
    use ristretto_classfile::attributes::{Attribute, Instruction};
    use ristretto_classfile::{ClassFile, ConstantPool, MethodAccessFlags};
    use ristretto_classloader::Value;

    let (vm, thread) = crate::test::thread().await?;
    let mut pool = ConstantPool::default();
    let this_class = pool.add_class("MixedWidthDuplication")?;
    let name_index = pool.add_utf8("run")?;
    let descriptor_index = pool.add_utf8("()I")?;
    let code_name = pool.add_utf8("Code")?;
    let class = Class::from(
        None,
        ClassFile {
            constant_pool: pool,
            this_class,
            methods: vec![ristretto_classfile::Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index,
                descriptor_index,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 6,
                    max_locals: 0,
                    code: vec![
                        Instruction::Lconst_1,
                        Instruction::Iconst_2,
                        Instruction::Iconst_3,
                        Instruction::Dup2_x2,
                        Instruction::Isub,
                        Instruction::I2l,
                        Instruction::Lsub,
                        Instruction::L2i,
                        Instruction::Isub,
                        Instruction::Isub,
                        Instruction::Ireturn,
                    ],
                    exception_table: vec![],
                    attributes: vec![],
                }],
            }],
            ..Default::default()
        },
    )?;
    let method = class.try_get_method("run", "()I")?;
    assert!(ristretto_jit::fast::FastCompiler::can_compile(
        class.class_file(),
        method.definition()
    ));
    assert_eq!(
        thread.execute(&class, &method, &[] as &[Value]).await?,
        Some(Value::Int(1))
    );
    #[cfg(feature = "execution-profile")]
    {
        let profile = vm.execution_profile();
        let method = profile
            .methods
            .iter()
            .find(|m| m.class == "MixedWidthDuplication")
            .expect("method record");
        assert_eq!(method.compiled_entries, 1);
        assert_eq!(method.interpreter_entries, 0);
    }
    let _ = vm;
    Ok(())
}

fn build_gc_detach_compile_class() -> crate::Result<Arc<Class>> {
    use ristretto_classfile::attributes::{Attribute, Instruction};
    use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, MethodAccessFlags};

    let mut pool = ConstantPool::default();
    let this_class = pool.add_class("GcDetachCompileTarget")?;
    let object_class = pool.add_class("java/lang/Object")?;
    let code_name = pool.add_utf8("Code")?;
    let desc_index = pool.add_utf8("(I)I")?;

    let mut methods = Vec::with_capacity(32);
    for idx in 0..32i16 {
        let name_index = pool.add_utf8(format!("compute_{idx}"))?;
        let mut code = vec![
            Instruction::Iconst_0,
            Instruction::Istore_1,
            Instruction::Iload_0,
        ];
        for step in 0..40i16 {
            code.push(Instruction::Sipush(idx + step));
            code.push(Instruction::Ixor);
            code.push(Instruction::Iconst_1);
            code.push(Instruction::Iadd);
        }
        code.push(Instruction::Istore_1);
        code.push(Instruction::Iload_1);
        code.push(Instruction::Ireturn);

        methods.push(ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index,
            descriptor_index: desc_index,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 4,
                max_locals: 2,
                code,
                exception_table: vec![],
                attributes: vec![],
            }],
        });
    }

    Ok(Class::from(
        None,
        ClassFile {
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            super_class: object_class,
            methods,
            ..Default::default()
        },
    )?)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gc_handshake_completes_while_attached_thread_compiles_methods() -> crate::Result<()> {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    let (vm, thread) = crate::test::thread().await?;
    let class = build_gc_detach_compile_class()?;
    thread.register_class(class.clone()).await?;
    let class = thread
        .load_referenced_class(&class, class.java_name())
        .await?;

    let gc = vm.garbage_collector().clone();
    let gc_ctx = thread.gc_context().expect("thread has GC context");
    let compiler = vm.compiler().expect("JIT compiler enabled");

    let started = Arc::new(AtomicBool::new(false));
    let finished = Arc::new(AtomicBool::new(false));
    let collections_during_compile = Arc::new(AtomicUsize::new(0));
    let max_collect_ms = Arc::new(AtomicUsize::new(0));

    let gc_thread = {
        let started = Arc::clone(&started);
        let finished = Arc::clone(&finished);
        let collections_during_compile = Arc::clone(&collections_during_compile);
        let max_collect_ms = Arc::clone(&max_collect_ms);
        std::thread::spawn(move || {
            while !started.load(Ordering::Acquire) {
                std::thread::yield_now();
            }
            while !finished.load(Ordering::Acquire) {
                let t0 = Instant::now();
                gc.collect();
                let elapsed_ms = usize::try_from(t0.elapsed().as_millis()).unwrap_or(usize::MAX);
                max_collect_ms.fetch_max(elapsed_ms, Ordering::Relaxed);
                collections_during_compile.fetch_add(1, Ordering::Relaxed);
                std::thread::sleep(Duration::from_millis(1));
            }
        })
    };

    // Run compilation while this thread is attached (`gc_ctx.scope`), with zero manual
    // safepoint polls between compilations. `compile_fast_eager` detaches around Cranelift
    // so concurrent GC handshakes complete promptly without stalling.
    gc_ctx
        .scope(async {
            started.store(true, Ordering::Release);
            for idx in 0..32 {
                let method = class.try_get_method(format!("compute_{idx}"), "(I)I")?;
                let function = compiler
                    .compile_fast_eager(&vm, &thread, &class, &method)
                    .await;
                assert!(function.is_some(), "compute_{idx} must compile");
            }
            finished.store(true, Ordering::Release);
            Ok::<(), crate::Error>(())
        })
        .await?;

    gc_thread.join().expect("GC thread panicked");
    assert!(
        collections_during_compile.load(Ordering::Relaxed) >= 1,
        "at least one GC collection should complete during compilation"
    );
    assert!(
        max_collect_ms.load(Ordering::Relaxed) < 2000,
        "GC handshake stalled during JIT compilation (max={}ms)",
        max_collect_ms.load(Ordering::Relaxed)
    );
    Ok(())
}

#[test]
fn test_compiler_new() {
    let compiler = Compiler::new(false, false);
    assert!(compiler.is_some());
    let compiler = compiler.unwrap();
    assert!(!compiler.is_interpreted());
    assert!(!compiler.is_batch_compilation_enabled());
}

#[test]
fn test_compiler_interpreted_mode() {
    let compiler = Compiler::new(false, true).unwrap();
    assert!(compiler.is_interpreted());
    assert!(!compiler.is_batch_compilation_enabled());
}

#[test]
fn test_compiler_batch_compilation_mode() {
    let compiler = Compiler::new(true, false).unwrap();
    assert!(!compiler.is_interpreted());
    assert!(compiler.is_batch_compilation_enabled());
}

#[test]
fn test_compiler_debug() {
    let compiler = Compiler::new(true, false).unwrap();
    let debug_str = format!("{compiler:?}");
    assert!(debug_str.contains("Compiler"));
    assert!(debug_str.contains("batch_compilation_enabled"));
}

#[cfg(not(all(target_os = "windows", target_arch = "aarch64")))]
#[expect(
    clippy::too_many_lines,
    reason = "white-box test builds synthetic synchronized/monitorexit edge-case bytecode methods"
)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn synchronized_bytecode_edge_cases_under_jit() -> crate::Result<()> {
    use ristretto_classfile::attributes::{Attribute, Instruction};
    use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, MethodAccessFlags};
    use ristretto_classloader::{Object, Value};

    let (vm, thread) = crate::test::thread().await?;
    let gc = vm.garbage_collector();

    let mut pool = ConstantPool::default();
    let this_class = pool.add_class("SyncEdgeCases")?;
    let super_class = pool.add_class("java/lang/Object")?;
    let code_name = pool.add_utf8("Code")?;

    // 1. `synchronized void overwriteThis()` overwrites local 0 (`this = null`) before return.
    let m1 = ristretto_classfile::Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::SYNCHRONIZED,
        name_index: pool.add_utf8("overwriteThis")?,
        descriptor_index: pool.add_utf8("()V")?,
        attributes: vec![Attribute::Code {
            name_index: code_name,
            max_stack: 1,
            max_locals: 1,
            code: vec![
                Instruction::Aconst_null,
                Instruction::Astore_0,
                Instruction::Return,
            ],
            exception_table: vec![],
            attributes: vec![],
        }],
    };

    // 2. `static void unbalancedExit(Object o)` calls monitorexit without holding the lock.
    let m2 = ristretto_classfile::Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        name_index: pool.add_utf8("unbalancedExit")?,
        descriptor_index: pool.add_utf8("(Ljava/lang/Object;)V")?,
        attributes: vec![Attribute::Code {
            name_index: code_name,
            max_stack: 1,
            max_locals: 1,
            code: vec![
                Instruction::Aload_0,
                Instruction::Monitorexit,
                Instruction::Return,
            ],
            exception_table: vec![],
            attributes: vec![],
        }],
    };

    // 3. `synchronized void prematureExit()` manually unlocks `this` before method exit.
    let m3 = ristretto_classfile::Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::SYNCHRONIZED,
        name_index: pool.add_utf8("prematureExit")?,
        descriptor_index: pool.add_utf8("()V")?,
        attributes: vec![Attribute::Code {
            name_index: code_name,
            max_stack: 1,
            max_locals: 1,
            code: vec![
                Instruction::Aload_0,
                Instruction::Monitorexit,
                Instruction::Return,
            ],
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
            methods: vec![m1, m2, m3],
            ..Default::default()
        },
    )?;
    thread.register_class(class.clone()).await?;

    let obj = Value::from_object(gc, Object::new(class.clone())?);
    let Value::Object(Some(obj_ref)) = &obj else {
        panic!("expected object");
    };
    let monitor_id = ristretto_intrinsics::get_monitor_id(obj_ref).expect("monitor id");
    let monitor = ristretto_types::VM::monitor_registry(&*vm).monitor(monitor_id);

    // Case 1: overwriting local 0 must still unlock the original `this` receiver.
    let overwrite_this = class.try_get_method("overwriteThis", "()V")?;
    assert_eq!(
        thread
            .execute(&class, &overwrite_this, std::slice::from_ref(&obj))
            .await?,
        None
    );
    assert!(
        !monitor.is_owned_by(thread.id()),
        "monitor must be released even after local 0 is overwritten with null"
    );

    // Case 2: unbalanced monitorexit throws IllegalMonitorStateException.
    let unbalanced_exit = class.try_get_method("unbalancedExit", "(Ljava/lang/Object;)V")?;
    let err = thread
        .execute(&class, &unbalanced_exit, std::slice::from_ref(&obj))
        .await
        .unwrap_err();
    let crate::Error::Throwable(exc) = err else {
        panic!("expected Java Throwable, got {err:?}");
    };
    assert_eq!(
        exc.as_object_ref()?.class().name(),
        "java/lang/IllegalMonitorStateException"
    );

    // Case 3: premature manual monitorexit inside ACC_SYNCHRONIZED method throws
    // IllegalMonitorStateException on method exit (proving single monitor acquisition).
    let premature_exit = class.try_get_method("prematureExit", "()V")?;
    let err = thread
        .execute(&class, &premature_exit, std::slice::from_ref(&obj))
        .await
        .unwrap_err();
    let crate::Error::Throwable(exc) = err else {
        panic!("expected Java Throwable, got {err:?}");
    };
    assert_eq!(
        exc.as_object_ref()?.class().name(),
        "java/lang/IllegalMonitorStateException"
    );
    assert!(!monitor.is_owned_by(thread.id()));
    Ok(())
}

#[tokio::test]
async fn test_policy_helpers_and_logging() -> crate::Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let object_class = thread.class("java/lang/Object").await?;
    let wait_method = object_class.try_get_method("wait", "()V")?;
    let hash_method = object_class.try_get_method("hashCode", "()I")?;

    assert!(is_jdk_class_name("java/lang/Object"));
    assert!(is_jdk_class_name("org/jcp/xml/Dummy"));
    assert!(!is_jdk_class_name("app/Main"));
    assert!(is_daemon_blocking_method(&object_class, &wait_method));
    assert!(!is_daemon_blocking_method(&object_class, &hash_method));
    assert!(!is_stack_sensitive_method(&object_class, &hash_method));

    let ac_class = thread.class("java/security/AccessController").await?;
    if let Some(m) = ac_class.methods().first() {
        assert!(is_stack_sensitive_method(&ac_class, m));
    }

    log_fast_jit_outcome(&object_class, &hash_method, None);
    log_fast_jit_outcome(&object_class, &hash_method, Some(&"unsupported opcode"));
    Ok(())
}
