//! End-to-end tests for the production flat-heap Cranelift fast-path JIT tier.
// The fast tier needs a supported native frame layout and an enabled VM JIT.
#![expect(
    clippy::panic_in_result_fn,
    reason = "integration tests use assertions in Result-returning tests"
)]

use super::common;

use ristretto_classloader::{JAVA_25_VERSION, Value};
use ristretto_gc::{Configuration, GarbageCollector};
use ristretto_vm::{ClassPath, ConfigurationBuilder, Result, VM};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

fn compile_fast_jit_fixture() -> Result<PathBuf> {
    static FIXTURE_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);
    let mut guard = FIXTURE_DIR
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(dir) = guard.as_ref() {
        return Ok(dir.clone());
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let source = root.join("tests/fixtures/fast_jit");
    let output = root.join(format!(
        "../target/fast-jit-fixtures-{}",
        std::process::id()
    ));
    let home = common::java::home(JAVA_25_VERSION)?;
    common::java::compile(
        &home,
        &source,
        &output,
        None,
        false,
        Duration::from_secs(30),
    )?;
    *guard = Some(output.clone());
    Ok(output)
}

#[test]
fn fast_jit_tlab_shadow_frames_inlining_exceptions_and_barriers() -> Result<()> {
    let output = compile_fast_jit_fixture()?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let gc = GarbageCollector::with_config(
            Configuration::builder()
                .max_heap_bytes(16 * 1024 * 1024)
                .allocation_threshold(512 * 1024)
                .threads(2)
                .build(),
        );
        let config = ConfigurationBuilder::new()
            .garbage_collector(gc)
            .java_version(JAVA_25_VERSION)
            .class_path(ClassPath::from(std::slice::from_ref(&output)))
            .interpreted(false)
            .build()?;
        let vm = VM::new(config).await?;
        assert!(vm.is_jit_enabled(), "fast JIT must be enabled");

        let stress_sum = vm
            .try_invoke("Test", "runTlabAndShadowFrameStress()J", &[] as &[Value])
            .await?
            .as_i64()?;
        let mut expected_sum = 0i64;
        for iter in 0..4000i64 {
            let mark = iter & 63;
            expected_sum += 16 * mark + 120;
        }
        assert_eq!(stress_sum, expected_sum);

        let caught = vm
            .try_invoke("Test", "runInlinedExceptionPropagation()I", &[] as &[Value])
            .await?
            .as_i32()?;
        assert_eq!(caught, 64 * 111);

        let store_caught = vm
            .try_invoke("Test", "runArrayStoreChecks()I", &[] as &[Value])
            .await?
            .as_i32()?;
        assert_eq!(store_caught, 32);

        let rem_ok = vm
            .try_invoke("Test", "runFloatDoubleRemainder()I", &[] as &[Value])
            .await?
            .as_i32()?;
        assert_eq!(rem_ok, 64);

        let trace = vm
            .try_invoke(
                "Test",
                "runDirectAndInlinedStackTrace()Ljava/lang/String;",
                &[] as &[Value],
            )
            .await?
            .as_string()?;
        assert_eq!(
            trace,
            "inlinedLeaf,directMid,directMid,directMid,throwChain,runDirectAndInlinedStackTrace"
        );

        let walked = vm
            .try_invoke(
                "Test",
                "runStackWalkerFromDirectAndInlinedJit()Ljava/lang/String;",
                &[] as &[Value],
            )
            .await?
            .as_string()?;
        assert_eq!(
            walked,
            "inlinedWalkerLeaf,walkMid,walkMid,walkMid,walkChain,runStackWalkerFromDirectAndInlinedJit"
        );

        let poly_errors = vm
            .try_invoke("Test", "runConcurrentPolymorphicCallIc()I", &[] as &[Value])
            .await?
            .as_i32()?;
        assert_eq!(poly_errors, 0);

        Ok(())
    })
}

#[test]
fn fast_jit_pic_invokedynamic_and_synchronized() -> Result<()> {
    let output = compile_fast_jit_fixture()?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let config = ConfigurationBuilder::new()
            .java_version(JAVA_25_VERSION)
            .class_path(ClassPath::from(std::slice::from_ref(&output)))
            .interpreted(false)
            .build()?;
        let vm = VM::new(config).await?;
        assert!(vm.is_jit_enabled(), "fast JIT must be enabled");

        let poly_sum = vm
            .try_invoke(
                "Test",
                "runPolymorphicVirtualAndInterface()I",
                &[] as &[Value],
            )
            .await?
            .as_i32()?;
        // sum_{iter=0..64} (iter + (iter & 3) + 1) = 63*64/2 + 16*(1+2+3+4) = 2016 + 160 = 2176
        assert_eq!(poly_sum, 2176);

        let indy_out = vm
            .try_invoke(
                "Test",
                "runInvokedynamicLambdasAndConcat()Ljava/lang/String;",
                &[] as &[Value],
            )
            .await?
            .as_string()?;
        // sum_{i=0..64} (2*i + 1) = 64^2 = 4096; + staticTriple(10)=30 => 4126
        assert_eq!(indy_out, "total=4126,fmt=indy:12,ok=true");

        let sync_sum = vm
            .try_invoke(
                "Test",
                "runSynchronizedMethodsAndBlocks()I",
                &[] as &[Value],
            )
            .await?
            .as_i32()?;
        // (64 + 100) + (64 + 100) + 32 = 360
        assert_eq!(sync_sum, 360);

        let contention_sum = vm
            .try_invoke(
                "Test",
                "runSynchronizedContentionStress()I",
                &[] as &[Value],
            )
            .await?
            .as_i32()?;
        assert_eq!(contention_sum, 6000);

        let wait_notify_sum = vm
            .try_invoke("Test", "runSynchronizedWaitNotify()I", &[] as &[Value])
            .await?
            .as_i32()?;
        // sum 1..=20 = 210
        assert_eq!(wait_notify_sum, 210);

        Ok(())
    })
}

#[test]
fn fast_jit_xbatch_compiles_synchronously_on_first_call() -> Result<()> {
    let output = compile_fast_jit_fixture()?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let config = ConfigurationBuilder::new()
            .java_version(JAVA_25_VERSION)
            .class_path(ClassPath::from(std::slice::from_ref(&output)))
            .batch_compilation(false)
            .interpreted(false)
            .build()?;
        let vm = VM::new(config).await?;
        assert!(
            vm.is_jit_enabled(),
            "fast JIT must be enabled under -Xbatch"
        );
        let val = vm
            .try_invoke("Test", "simpleNoLoop(I)I", &[Value::Int(20)])
            .await?
            .as_i32()?;
        assert_eq!(val, 43);

        let dekker_rounds = vm
            .try_invoke(
                "Test",
                "runStaticVolatileDekkerAndVarHandleCas()I",
                &[] as &[Value],
            )
            .await?
            .as_i32()?;
        assert_eq!(dekker_rounds, 1000);

        let gc_stress = vm
            .try_invoke(
                "Test",
                "runConcurrentStaticRefGetPutWithGc()I",
                &[] as &[Value],
            )
            .await?
            .as_i32()?;
        assert_eq!(gc_stress, 1);

        assert_eq!(
            vm.try_invoke(
                "Test",
                "runTryCatchMergeNullCheckRegression()I",
                &[] as &[Value],
            )
            .await?
            .as_i32()?,
            1
        );
        assert_eq!(
            vm.try_invoke(
                "Test",
                "runInitInlinedGetterFinalFieldRegression()I",
                &[] as &[Value],
            )
            .await?
            .as_i32()?,
            64 * 42
        );
        assert_eq!(
            vm.try_invoke(
                "Test",
                "runSynchronizedChaFallbackRegression()I",
                &[] as &[Value],
            )
            .await?
            .as_i32()?,
            200
        );
        assert_eq!(
            vm.try_invoke(
                "Test",
                "runLeafCatchStackOverflowRegression()I",
                &[] as &[Value],
            )
            .await?
            .as_i32()?,
            77
        );

        // Host errors (`Error::Exit`) use sentinel `HOST_ERROR_SENTINEL` (0x1) and must unwind
        // past Java `finally` (`catch_type == 0`) blocks rather than passing 0x1 into Java code.
        // Run this last on `vm` because `System.exit(42)` marks the VM as halted.
        let exit_res = vm
            .try_invoke("Test", "runHostErrorThroughFinally()I", &[] as &[Value])
            .await;
        assert!(
            matches!(exit_res, Err(ristretto_vm::Error::Exit(42))),
            "expected Error::Exit(42) to unwind past finally, got {exit_res:?}"
        );

        Ok(())
    })
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "builds synthetic classfile with missing catch handler and runs both int and jit"
)]
fn fast_jit_missing_catch_class_propagates_ncdfe_past_catch_all() -> Result<()> {
    use ristretto_classfile::attributes::{Attribute, ExceptionTableEntry, Instruction};
    use ristretto_classfile::{
        BaseType, ClassAccessFlags, ClassFile, ConstantPool, Field, FieldAccessFlags, FieldType,
        Method, MethodAccessFlags,
    };

    let mut pool = ConstantPool::new();
    let this_class = pool.add_class("JitMissingCatchTest")?;
    let super_class = pool.add_class("java/lang/Object")?;
    let missing_catch = pool.add_class("NoSuchJitCatchClass")?;
    let fin_name = pool.add_utf8("finallyRan")?;
    let fin_desc = pool.add_utf8("I")?;
    let fin_field_ref = pool.add_field_ref(this_class, "finallyRan", "I")?;
    let code_name = pool.add_utf8("Code")?;
    let run_name = pool.add_utf8("run")?;
    let run_desc = pool.add_utf8("()V")?;

    // bci 0: aconst_null
    // bci 1: athrow                  (covered by [missing_catch -> bci 2] and [any -> bci 4])
    // bci 2: pop                     (catch missing_catch)
    // bci 3: return
    // bci 4: astore_0                (catch-all finally: sets finallyRan = 1 and rethrows)
    // bci 5: iconst_1
    // bci 6: putstatic finallyRan
    // bci 9: aload_0
    // bci 10: athrow
    let code = vec![
        Instruction::Aconst_null,
        Instruction::Athrow,
        Instruction::Pop,
        Instruction::Return,
        Instruction::Astore_0,
        Instruction::Iconst_1,
        Instruction::Putstatic(fin_field_ref),
        Instruction::Aload_0,
        Instruction::Athrow,
    ];
    let cf = ClassFile {
        version: ristretto_classfile::JAVA_5,
        access_flags: ClassAccessFlags::PUBLIC,
        constant_pool: pool,
        this_class,
        super_class,
        fields: vec![Field {
            access_flags: FieldAccessFlags::PUBLIC | FieldAccessFlags::STATIC,
            name_index: fin_name,
            descriptor_index: fin_desc,
            field_type: FieldType::Base(BaseType::Int),
            attributes: vec![],
        }],
        methods: vec![Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: run_name,
            descriptor_index: run_desc,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 2,
                max_locals: 1,
                code,
                exception_table: vec![
                    ExceptionTableEntry {
                        range_pc: 0..2,
                        handler_pc: 2,
                        catch_type: missing_catch,
                    },
                    ExceptionTableEntry {
                        range_pc: 0..2,
                        handler_pc: 4,
                        catch_type: 0,
                    },
                ],
                attributes: vec![],
            }],
        }],
        ..Default::default()
    };

    let mut bytes = Vec::new();
    cf.to_bytes(&mut bytes)?;
    let dir = tempfile::tempdir()?;
    std::fs::write(dir.path().join("JitMissingCatchTest.class"), &bytes)?;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        for interpreted in [true, false] {
            let config = ConfigurationBuilder::new()
                .java_version(JAVA_25_VERSION)
                .class_path(ClassPath::from(&[dir.path().to_path_buf()]))
                .verify_mode(ristretto_vm::VerifyMode::None)
                .batch_compilation(false)
                .interpreted(interpreted)
                .build()?;
            let vm = VM::new(config).await?;
            let res = vm.try_invoke("JitMissingCatchTest", "run()V", &[] as &[Value]).await;
            let Err(ristretto_vm::Error::Throwable(throwable)) = res else {
                panic!(
                    "expected Throwable(NoClassDefFoundError) (interpreted={interpreted}), got {res:?}"
                );
            };
            assert_eq!(
                throwable.as_object_ref()?.class().name(),
                "java/lang/NoClassDefFoundError",
                "interpreted={interpreted}"
            );
            let cls = vm.class("JitMissingCatchTest").await?;
            assert_eq!(
                cls.static_value("finallyRan")?.as_i32()?,
                0,
                "catch-all finally must not run on catch-type resolution error (interpreted={interpreted})"
            );
        }
        Ok(())
    })
}

#[test]
fn fast_jit_invokevirtual_get_class_on_interface_throws_icce() -> Result<()> {
    use ristretto_classfile::attributes::{Attribute, Instruction};
    use ristretto_classfile::{
        ClassAccessFlags, ClassFile, ConstantPool, Method, MethodAccessFlags,
    };

    let mut cp = ConstantPool::default();
    let this_class = cp.add_class("JitInterfaceGetClassTest")?;
    let super_class = cp.add_class("java/lang/Object")?;
    let runnable_class = cp.add_class("java/lang/Runnable")?;
    let bad_get_class = cp.add_method_ref(runnable_class, "getClass", "()Ljava/lang/Class;")?;
    let run_name = cp.add_utf8("run")?;
    let run_desc = cp.add_utf8("(Ljava/lang/Object;)Ljava/lang/Class;")?;
    let code_name = cp.add_utf8("Code")?;

    let cf = ClassFile {
        version: ristretto_classfile::JAVA_21,
        access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
        constant_pool: cp,
        this_class,
        super_class,
        methods: vec![Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: run_name,
            descriptor_index: run_desc,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 1,
                max_locals: 1,
                code: vec![
                    Instruction::Aload_0,
                    Instruction::Invokevirtual(bad_get_class),
                    Instruction::Areturn,
                ],
                exception_table: vec![],
                attributes: vec![],
            }],
        }],
        ..Default::default()
    };

    let mut bytes = Vec::new();
    cf.to_bytes(&mut bytes)?;
    let dir = tempfile::tempdir()?;
    std::fs::write(dir.path().join("JitInterfaceGetClassTest.class"), &bytes)?;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let config = ConfigurationBuilder::new()
            .java_version(JAVA_25_VERSION)
            .class_path(ClassPath::from(&[dir.path().to_path_buf()]))
            .verify_mode(ristretto_vm::VerifyMode::None)
            .batch_compilation(false)
            .interpreted(false)
            .build()?;
        let vm = VM::new(config).await?;
        let obj = vm.object("java/lang/Object", "", &[] as &[Value]).await?;
        let res = vm
            .try_invoke(
                "JitInterfaceGetClassTest",
                "run(Ljava/lang/Object;)Ljava/lang/Class;",
                &[obj],
            )
            .await;
        let Err(ristretto_vm::Error::Throwable(throwable)) = res else {
            panic!("expected Throwable(IncompatibleClassChangeError), got {res:?}");
        };
        assert_eq!(
            throwable.as_object_ref()?.class().name(),
            "java/lang/IncompatibleClassChangeError",
        );
        Ok(())
    })
}
