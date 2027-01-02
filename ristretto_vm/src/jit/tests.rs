use super::policy::is_stack_sensitive_method;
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

#[test]
fn test_bg_worker_config_matches_target_budget() {
    let (workers, stack_bytes) = Compiler::bg_worker_config();
    if cfg!(all(target_arch = "mips", target_endian = "little")) {
        assert_eq!(workers, 1);
        assert_eq!(stack_bytes, 2 * 1024 * 1024);
    } else if cfg!(all(target_arch = "powerpc64", target_endian = "big")) {
        assert_eq!(workers, 1);
        assert_eq!(stack_bytes, 4 * 1024 * 1024);
    } else {
        assert!((2..=6).contains(&workers));
        assert_eq!(stack_bytes, 8 * 1024 * 1024);
    }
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

    if let Ok(sma_class) = thread.class("jdk/internal/misc/ScopedMemoryAccess").await {
        let all_methods = sma_class.methods();
        let scoped_methods: Vec<_> = all_methods
            .iter()
            .filter(|m| m.is_scoped_memory_access())
            .collect();
        assert!(
            !scoped_methods.is_empty(),
            "expected at least one @Scoped method on ScopedMemoryAccess"
        );
        for m in scoped_methods {
            assert!(is_stack_sensitive_method(&sma_class, m));
        }
    }

    log_fast_jit_outcome(&object_class, &hash_method, None);
    log_fast_jit_outcome(&object_class, &hash_method, Some(&"unsupported opcode"));
    Ok(())
}

#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
))]
#[expect(
    clippy::assert_is_empty,
    reason = "white-box coverage test for reopt activity and mega-profile merging"
)]
#[test]
fn test_poll_reopt_activity_and_merge_mega_profile() {
    use portable_atomic::AtomicU64;

    // 1. poll_reopt_activity: initial pending -> idle polls -> IdleExpired.
    let slot = AtomicU64::new(0);
    assert!(matches!(
        poll_reopt_activity(&slot, 10, 100, 2, false),
        ReoptActivityState::Pending
    ));
    assert!(matches!(
        poll_reopt_activity(&slot, 10, 100, 2, false),
        ReoptActivityState::Pending
    ));
    assert!(matches!(
        poll_reopt_activity(&slot, 10, 100, 2, false),
        ReoptActivityState::IdleExpired
    ));
    assert_eq!(slot.load(std::sync::atomic::Ordering::Relaxed), 0);

    // 2. poll_reopt_activity: accumulating deltas -> Active.
    assert!(matches!(
        poll_reopt_activity(&slot, 10, 50, 4, false),
        ReoptActivityState::Pending
    ));
    assert!(matches!(
        poll_reopt_activity(&slot, 30, 50, 4, false),
        ReoptActivityState::Pending
    ));
    assert!(matches!(
        poll_reopt_activity(&slot, 65, 50, 4, false),
        ReoptActivityState::Active
    ));

    // 3. poll_reopt_activity: count_all_polls=true expires even with small non-zero deltas.
    let slot2 = AtomicU64::new(0);
    assert!(matches!(
        poll_reopt_activity(&slot2, 1, 100, 2, true),
        ReoptActivityState::Pending
    ));
    assert!(matches!(
        poll_reopt_activity(&slot2, 2, 100, 2, true),
        ReoptActivityState::Pending
    ));
    assert!(matches!(
        poll_reopt_activity(&slot2, 3, 100, 2, true),
        ReoptActivityState::IdleExpired
    ));

    // 4. Compiler::merge_mega_profile, has_cached_mega_targets, select_cached_mega_targets,
    //    is_stabilized_mega_callee, is_method_reopt_eligible.
    let compiler = Compiler::new(false, false).expect("compiler");
    let mkey = 0x1234usize;
    assert!(!compiler.has_cached_mega_targets(mkey, 12));
    assert!(
        compiler
            .select_cached_mega_targets(mkey, 12, 4, 100)
            .is_empty()
    );
    assert!(!compiler.is_stabilized_mega_callee(mkey));
    assert!(compiler.is_method_reopt_eligible(mkey));

    // Empty / zero fresh entries are ignored.
    compiler.merge_mega_profile(mkey, 12, &[(0, 100), (5, 0)], 10);
    assert!(!compiler.has_cached_mega_targets(mkey, 12));

    // Initial insert filters out low-share noise (tid 99 with 1/1000 < 1/10).
    compiler.merge_mega_profile(mkey, 12, &[(10, 600), (20, 399), (99, 1)], 10);
    assert!(compiler.has_cached_mega_targets(mkey, 12));
    assert_eq!(
        compiler.select_cached_mega_targets(mkey, 12, 4, 10),
        vec![10, 20]
    );

    // Miss-merge with larger fresh_total rescales existing weights and admits >= 4096 hits even
    // when below share_denom.
    compiler.merge_mega_profile(mkey, 12, &[(30, 50_000), (40, 5_000), (50, 10)], 2);
    let selected = compiler.select_cached_mega_targets(mkey, 12, 5, 2);
    assert!(selected.contains(&10));
    assert!(selected.contains(&30));
    assert!(selected.contains(&40));
    assert!(!selected.contains(&50));

    // Attempt exhaustion disables reopt eligibility.
    compiler.tier2_attempts.insert(mkey, 10);
    assert!(!compiler.is_method_reopt_eligible(mkey));
}

#[cfg(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux"),
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
))]
#[expect(
    unsafe_code,
    clippy::too_many_lines,
    reason = "white-box test writes FastIcTable atomic counter pointers directly"
)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_poll_wasm_reopt_entry_states() -> crate::Result<()> {
    use portable_atomic::AtomicU64;
    use std::sync::atomic::Ordering;

    let (vm, thread) = crate::test::thread().await?;
    let compiler = vm.compiler().expect("compiler");
    let object_class = thread.class("java/lang/Object").await?;
    let hash_method = object_class.try_get_method("hashCode", "()I")?;
    let class_ref = Arc::clone(&object_class);
    let key = cache_key(&hash_method);

    // Compile a simple synthetic method to get a real Arc<FastFunction>.
    let synth_class = build_gc_detach_compile_class()?;
    thread.register_class(synth_class.clone()).await?;
    let synth_method = synth_class.try_get_method("compute_0", "(I)I")?;
    let fast_fn = compiler
        .compile_fast_eager(&vm, &thread, &synth_class, &synth_method)
        .await
        .expect("compiled fast function");
    compiler.register_reopt_candidate(&synth_class, &synth_method);

    // 1. Mega-profile ready -> immediately pushes to `ready` and returns true.
    // SAFETY: pointer refers to pinned atomic inside `fast_fn.ic_table()`.
    unsafe {
        (*fast_fn.ic_table().mega_profile_ready_ptr()).store(1, Ordering::Release);
    }
    let t1_last = AtomicU64::new(0);
    let pic_last = AtomicU64::new(0);
    let mut stale = Vec::new();
    let mut ready = Vec::new();
    let mut fallback = None;
    let promoted = compiler.poll_wasm_reopt_entry(
        key,
        &class_ref,
        &hash_method,
        false,
        &t1_last,
        &pic_last,
        Arc::clone(&fast_fn),
        0,
        0,
        3,
        false,
        &mut stale,
        &mut ready,
        &mut fallback,
    );
    assert!(promoted);
    assert_eq!(ready.len(), 1);

    // 2. Tier-1 promote ready: Pending -> Active -> populates wasm_fallback; and IdleExpired -> stale.
    // SAFETY: pointers refer to pinned atomics inside `fast_fn.ic_table()`.
    unsafe {
        (*fast_fn.ic_table().t1_promote_ready_ptr()).store(1, Ordering::Release);
        (*fast_fn.ic_table().t1_invocations_ptr()).store(100, Ordering::Release);
    }
    let _ = compiler.poll_wasm_reopt_entry(
        key,
        &class_ref,
        &hash_method,
        false,
        &t1_last,
        &pic_last,
        Arc::clone(&fast_fn),
        0,
        0,
        3,
        false,
        &mut stale,
        &mut ready,
        &mut fallback,
    );
    assert!(fallback.is_none());
    // Bump invocations >= 256 so poll_reopt_activity returns Active.
    // SAFETY: pointer refers to pinned atomic inside `fast_fn.ic_table()`.
    unsafe {
        (*fast_fn.ic_table().t1_invocations_ptr()).store(500, Ordering::Release);
    }
    let _ = compiler.poll_wasm_reopt_entry(
        key,
        &class_ref,
        &hash_method,
        false,
        &t1_last,
        &pic_last,
        Arc::clone(&fast_fn),
        0,
        0,
        3,
        false,
        &mut stale,
        &mut ready,
        &mut fallback,
    );
    assert!(fallback.is_some());
    // Idle expiration path on a fresh slot.
    let t1_idle = AtomicU64::new(0);
    let mut stale_idle = Vec::new();
    let mut fb_idle = None;
    for _ in 0..3 {
        let _ = compiler.poll_wasm_reopt_entry(
            key,
            &class_ref,
            &hash_method,
            false,
            &t1_idle,
            &pic_last,
            Arc::clone(&fast_fn),
            0,
            0,
            3,
            false,
            &mut stale_idle,
            &mut ready,
            &mut fb_idle,
        );
    }
    assert!(stale_idle.contains(&key));

    // 3. PIC-miss reopt ready: Pending -> Active (tier 1 -> has_new_guarded_miss_receiver is true)
    //    and IdleExpired.
    // SAFETY: pointers refer to pinned atomics inside `fast_fn.ic_table()`.
    unsafe {
        (*fast_fn.ic_table().pic_miss_reopt_ready_ptr()).store(1, Ordering::Release);
        (*fast_fn.ic_table().guarded_miss_hits_ptr()).store(10, Ordering::Release);
    }
    let pic_slot = AtomicU64::new(0);
    let mut fb_pic = None;
    let _ = compiler.poll_wasm_reopt_entry(
        key,
        &class_ref,
        &hash_method,
        true,
        &AtomicU64::new(0),
        &pic_slot,
        Arc::clone(&fast_fn),
        0,
        0,
        3,
        false,
        &mut stale,
        &mut ready,
        &mut fb_pic,
    );
    // SAFETY: pointer refers to pinned atomic inside `fast_fn.ic_table()`.
    unsafe {
        (*fast_fn.ic_table().guarded_miss_hits_ptr()).store(400, Ordering::Release);
    }
    let _ = compiler.poll_wasm_reopt_entry(
        key,
        &class_ref,
        &hash_method,
        true,
        &AtomicU64::new(0),
        &pic_slot,
        Arc::clone(&fast_fn),
        0,
        0,
        3,
        false,
        &mut stale,
        &mut ready,
        &mut fb_pic,
    );
    assert!(fb_pic.is_some());

    // PIC-miss IdleExpired when has_loop=false (max_idle_polls=1).
    let pic_idle = AtomicU64::new(0);
    let mut stale_pic = Vec::new();
    for _ in 0..3 {
        let _ = compiler.poll_wasm_reopt_entry(
            key,
            &class_ref,
            &hash_method,
            false,
            &AtomicU64::new(0),
            &pic_idle,
            Arc::clone(&fast_fn),
            0,
            0,
            3,
            false,
            &mut stale_pic,
            &mut ready,
            &mut None,
        );
    }
    assert!(stale_pic.contains(&key));
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_record_jit_slow_call_populates_invocations_in_tiered_mode() -> crate::Result<()> {
    let configuration = crate::ConfigurationBuilder::new()
        .verify_mode(crate::VerifyMode::None)
        .build()?;
    let vm = crate::VM::new(configuration).await?;
    let thread = crate::Thread::new(&Arc::downgrade(&vm), 1);
    let compiler = vm.compiler().expect("tiered compiler");
    assert!(
        compiler.batch_compilation_enabled,
        "default native VM must run in tiered batch mode"
    );

    // 1. Linked user class: `compile_fast` returns None in tiered mode without inserting into
    //    `fast_invocations`, yet 16 slow FFI hits must still enqueue background Tier-1 compilation.
    let linked_cls = build_gc_detach_compile_class()?;
    let object_cls = thread.class("java/lang/Object").await?;
    linked_cls.set_parent(Some(object_cls))?;
    linked_cls.finalize_field_layout()?;
    let _ = linked_cls.verify_cached_with(|| Ok(()));
    thread.register_class(linked_cls.clone()).await?;
    let linked_method = linked_cls.try_get_method("compute_0", "(I)I")?;
    let linked_key = cache_key(&linked_method);
    assert!(
        compiler
            .compile_fast(&vm, &thread, &linked_cls, &linked_method)
            .await
            .is_none()
    );
    assert!(
        !compiler.fast_invocations.contains_key(&linked_key),
        "tiered compile_fast fast path does not eagerly populate fast_invocations"
    );
    for _ in 0..16 {
        assert!(!compiler.record_jit_slow_call_and_should_compile_eager(
            &vm,
            &linked_cls,
            &linked_method
        ));
    }
    assert!(
        compiler.fast_invocations.contains_key(&linked_key),
        "record_jit_slow_call_and_should_compile_eager must populate fast_invocations"
    );
    assert!(
        (linked_method.jit_gate_flags() & Method::JIT_GATE_TIER1_IN_FLIGHT) != 0
            || compiler.lookup_fast_compiled(&linked_method).is_some(),
        "hit 16 must schedule high-priority Tier-1 background compilation"
    );

    // 2. Unlinked synthetic class (background enqueue skips unlinked classes): verify eager
    //    promotion fires at hit 128 for non-JDK methods in tiered batch mode.
    let unlinked_cls = build_gc_detach_compile_class()?;
    let unlinked_method = unlinked_cls.try_get_method("compute_0", "(I)I")?;
    for hit in 1..128 {
        assert!(
            !compiler.record_jit_slow_call_and_should_compile_eager(
                &vm,
                &unlinked_cls,
                &unlinked_method
            ),
            "should not eagerly compile before hit 128 in tiered batch mode (hit={hit})"
        );
    }
    assert!(
        compiler.record_jit_slow_call_and_should_compile_eager(
            &vm,
            &unlinked_cls,
            &unlinked_method
        ),
        "hit 128 must trigger eager compilation for non-JDK methods in tiered batch mode"
    );
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_compiler_profiling_deopt_mega_merge_and_cha_unloading() -> crate::Result<()> {
    let configuration = crate::ConfigurationBuilder::new()
        .verify_mode(crate::VerifyMode::None)
        .build()?;
    let vm = crate::VM::new(configuration).await?;
    let thread = crate::Thread::new(&Arc::downgrade(&vm), 1);
    let compiler = vm.compiler().expect("compiler");

    // 1. record_call_receiver: invalid inputs, dedup, polymorphic (<=8), megamorphic (>8)
    let mptr = 0x1234_5678usize;
    compiler.record_call_receiver(0, 10, 1);
    compiler.record_call_receiver(mptr, 10, 0);
    compiler.record_call_receiver(mptr, 10, u32::MAX);
    assert_eq!(
        compiler.observed_call_receivers(mptr, 10),
        Vec::<u32>::new()
    );
    assert_eq!(
        compiler.observed_call_receivers_all(mptr, 10),
        Vec::<u32>::new()
    );
    assert!(!compiler.is_call_site_megamorphic(mptr, 10));

    for tid in 1u32..=8 {
        compiler.record_call_receiver(mptr, 10, tid);
    }
    compiler.record_call_receiver(mptr, 10, 3); // duplicate ignored
    assert_eq!(compiler.observed_call_receivers(mptr, 10).len(), 8);
    assert!(!compiler.is_call_site_megamorphic(mptr, 10));

    // Cross megamorphic threshold (9..=26 fills all 24 slots and tests overflow)
    for tid in 9u32..=26 {
        compiler.record_call_receiver(mptr, 10, tid);
    }
    assert!(compiler.is_call_site_megamorphic(mptr, 10));
    assert_eq!(
        compiler.observed_call_receivers(mptr, 10),
        Vec::<u32>::new()
    );
    assert_eq!(compiler.observed_call_receivers_all(mptr, 10).len(), 24);

    // 2. merge_and_select_mega_targets & merge_mega_profile (empty, phase 1, phase 2 scaling, noise)
    assert_eq!(
        compiler.merge_and_select_mega_targets(mptr, 20, &[(0, 10), (1, 0)], 2, 16),
        Vec::<u32>::new()
    );
    let p1 = compiler.merge_and_select_mega_targets(
        mptr,
        20,
        &[(100, 500), (101, 400), (102, 5)],
        2,
        16,
    );
    assert_eq!(p1, vec![100, 101]);
    let p2 = compiler.merge_and_select_mega_targets(mptr, 20, &[(103, 5_000), (104, 1)], 3, 16);
    assert!(p2.contains(&103));

    // 3. on_deopt below threshold & hitting MAX_DEOPTS_BEFORE_INTERP blacklist
    let cls = build_gc_detach_compile_class()?;
    let obj_cls = thread.class("java/lang/Object").await?;
    cls.set_parent(Some(obj_cls.clone()))?;
    cls.finalize_field_layout()?;
    let _ = cls.verify_cached_with(|| Ok(()));
    thread.register_class(cls.clone()).await?;
    let method = cls.try_get_method("compute_0", "(I)I")?;
    let mkey = cache_key(&method);
    let _ = compiler
        .compile_fast_eager(&vm, &thread, &cls, &method)
        .await;
    assert!(compiler.is_fast_compiled_entry(&method));
    compiler.osr_bci_index.insert((mkey, 0), true);
    compiler.on_deopt(&cls, &method);
    assert!(!compiler.is_fast_compiled_entry(&method));
    for _ in 0..4 {
        compiler.osr_bci_index.insert((mkey, 0), true);
        compiler.on_deopt(&cls, &method);
    }
    assert!(compiler.is_fast_rejected(&cls, &method));
    assert!(compiler.retired_fast_functions_len() >= 1);

    // 4. invalidate_all_jni_trampolines, bump_fast_cache_epoch, on_classes_unloaded, CHA queries
    compiler.invalidate_all_jni_trampolines();
    compiler.bump_fast_cache_epoch();
    let str_cls = thread.class("java/lang/String").await?;
    assert!(!cha::is_class_assignable_to(&obj_cls, &str_cls));
    assert!(cha::is_class_assignable_to(&str_cls, &obj_cls));
    let mut unloaded_cls = ahash::AHashSet::new();
    unloaded_cls.insert(Arc::as_ptr(&cls) as usize);
    let mut unloaded_tids = ahash::AHashSet::new();
    unloaded_tids.insert(100u32);
    compiler.on_classes_unloaded(&unloaded_cls, &unloaded_tids);
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_poll_reopt_candidates_enqueue_tier1_bg_and_ic_callee_edges() -> crate::Result<()> {
    use portable_atomic::AtomicU64;
    use std::sync::atomic::Ordering;

    let configuration = crate::ConfigurationBuilder::new()
        .verify_mode(crate::VerifyMode::None)
        .batch_compilation(true)
        .build()?;
    let vm = crate::VM::new(configuration).await?;
    let thread = crate::Thread::new(&Arc::downgrade(&vm), 1);
    let compiler = vm.compiler().expect("tiered compiler");

    let cls = build_gc_detach_compile_class()?;
    let obj_cls = thread.class("java/lang/Object").await?;
    cls.set_parent(Some(obj_cls))?;
    cls.finalize_field_layout()?;
    let _ = cls.verify_cached_with(|| Ok(()));
    thread.register_class(cls.clone()).await?;
    let m0 = cls.try_get_method("compute_0", "(I)I")?;
    let m1 = cls.try_get_method("compute_1", "(I)I")?;
    let m2 = cls.try_get_method("compute_2", "(I)I")?;
    let key0 = cache_key(&m0);

    // 1. Direct `enqueue_tier1_background` path on a dedicated method `m2`.
    compiler.enqueue_tier1_background(&vm, &cls, &m2);

    // 2. Compile `m0` eagerly, then exercise `poll_reopt_candidates` across:
    //    - stale key (missing from fast_cache)
    //    - stale key (MAX_TIER2_ATTEMPTS exhausted)
    //    - active key with `pic_miss_reopt_ready` -> triggers `maybe_enqueue_tier2_inner`!
    let compiled0 = compiler
        .compile_fast_eager(&vm, &thread, &cls, &m0)
        .await
        .expect("compiled m0");
    let compiled1 = compiler
        .compile_fast_eager(&vm, &thread, &cls, &m1)
        .await
        .expect("compiled m1");
    compiler.reopt_candidate_methods.insert(
        0xDEAD_BEEF,
        (
            cls.clone(),
            m0.clone(),
            false,
            AtomicU64::new(0),
            AtomicU64::new(0),
        ),
    );
    compiler
        .tier2_attempts
        .insert(0xDEAD_CAFE, MAX_TIER2_ATTEMPTS);
    compiler.reopt_candidate_methods.insert(
        0xDEAD_CAFE,
        (
            cls.clone(),
            m0.clone(),
            false,
            AtomicU64::new(0),
            AtomicU64::new(0),
        ),
    );
    compiler.reopt_candidate_methods.insert(
        key0,
        (
            cls.clone(),
            m0.clone(),
            false,
            AtomicU64::new(0),
            AtomicU64::new(0),
        ),
    );
    compiled0.ic_table().mark_pic_miss_reopt_ready();
    // Reset tick counter to 0 so the very first poll runs the scan (mask 63 -> tick 0 passes).
    compiler.reopt_poll_ticks.store(0, Ordering::Release);
    let _ = compiler.poll_reopt_candidates(&vm);
    assert!(!compiler.reopt_candidate_methods.contains_key(&0xDEAD_BEEF));
    assert!(!compiler.reopt_candidate_methods.contains_key(&0xDEAD_CAFE));

    // 3. `record_ic_callee_edge` (zero addr, active replacement in `retired_target_map`,
    //    evicted None in `retired_target_map`) + `invalidate_evicted_target_addrs` +
    //    `on_classes_unloaded` with active caller->callee IC edges!
    let addr0 = compiled0.entry_point_addr();
    let addr1 = compiled1.entry_point_addr();
    compiler.record_ic_callee_edge(0, compiled0.ic_table());
    compiler.record_ic_callee_edge(addr1, compiled0.ic_table());
    compiler.record_ic_callee_edge(addr1, compiled0.ic_table());
    // Replaced target in retired_target_map (Some((new_addr, weak_fn)))
    compiler
        .retired_target_map
        .insert(0x1111_0000, Some((addr1, Arc::downgrade(&compiled1))));
    compiler.record_ic_callee_edge(0x1111_0000, compiled0.ic_table());
    // Evicted target in retired_target_map (None)
    compiler.retired_target_map.insert(0x2222_0000, None);
    compiler.record_ic_callee_edge(0x2222_0000, compiled0.ic_table());

    compiler.invalidate_evicted_target_addrs(&[addr0, addr1]);
    let mut unloaded_cls = ahash::AHashSet::new();
    unloaded_cls.insert(Arc::as_ptr(&cls) as usize);
    compiler.on_classes_unloaded(&unloaded_cls, &ahash::AHashSet::new());

    // Wait briefly so any background Tier-1/Tier-2 job drains cleanly before VM drop.
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    Ok(())
}
