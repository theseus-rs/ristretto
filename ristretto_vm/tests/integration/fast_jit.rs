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
    // Isolate per process so concurrent nextest test processes do not overwrite `.class` files
    // in the same directory while another process is loading them.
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

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "builds synthetic classes to exercise re-entrant <clinit> and failed <clinit> across invokedynamic, MethodHandle.invokeExact, and direct Fast-JIT ICs"
)]
fn fast_jit_reentrant_clinit_and_failed_clinit_via_indy_and_invoke_exact() -> Result<()> {
    use ristretto_classfile::attributes::{Attribute, BootstrapMethod, Instruction};
    use ristretto_classfile::{
        BaseType, ClassAccessFlags, ClassFile, ConstantPool, Field, FieldAccessFlags, FieldType,
        JAVA_21, Method, MethodAccessFlags, ReferenceKind,
    };
    use ristretto_classloader::Reference;

    let dir = tempfile::tempdir()?;

    let write_class = |name: &str, cf: ClassFile<'static>| -> Result<()> {
        let mut bytes = Vec::new();
        cf.to_bytes(&mut bytes)?;
        std::fs::write(dir.path().join(format!("{name}.class")), &bytes)?;
        Ok(())
    };

    // Build `ReentIndyHelper` with Fast-JIT compiled `invokedynamic`, `MethodHandle.invokeExact`,
    // and direct `new` / `invokestatic` call sites plus `seen*` fields for recording re-entrant
    // `<clinit>` observations.
    {
        let mut cp = ConstantPool::default();
        let this_cls = cp.add_class("ReentIndyHelper")?;
        let super_cls = cp.add_class("java/lang/Object")?;
        let mh_cls = cp.add_class("java/lang/invoke/MethodHandle")?;
        let lookup_cls = cp.add_class("java/lang/invoke/MethodHandles$Lookup")?;
        let ccs_cls = cp.add_class("java/lang/invoke/ConstantCallSite")?;
        let method_type_cls = cp.add_class("java/lang/invoke/MethodType")?;
        let void_cls = cp.add_class("java/lang/Void")?;
        let void_type = cp.add_field_ref(void_cls, "TYPE", "Ljava/lang/Class;")?;
        let mt_of_1 = cp.add_method_ref(
            method_type_cls,
            "methodType",
            "(Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
        )?;
        let find_static = cp.add_method_ref(
            lookup_cls,
            "findStatic",
            "(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
        )?;
        let find_ctor = cp.add_method_ref(
            lookup_cls,
            "findConstructor",
            "(Ljava/lang/Class;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
        )?;
        let ccs_init =
            cp.add_method_ref(ccs_cls, "<init>", "(Ljava/lang/invoke/MethodHandle;)V")?;

        let fail_indy_static_cls = cp.add_class("ClinitFailIndyStatic")?;
        let fail_indy_ctor_cls = cp.add_class("ClinitFailIndyCtor")?;
        let ok_indy_static_cls = cp.add_class("ClinitOkIndyStatic")?;
        let fail_direct_new_cls = cp.add_class("ClinitFailDirectNew")?;
        let fail_direct_new_init = cp.add_method_ref(fail_direct_new_cls, "<init>", "()V")?;
        let fail_direct_static_cls = cp.add_class("ClinitFailDirectStatic")?;
        let fail_direct_static_ping = cp.add_method_ref(fail_direct_static_cls, "ping", "()I")?;

        let bsm_desc = "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;Ljava/lang/Class;)Ljava/lang/invoke/CallSite;";
        let bsm_static_ref = cp.add_method_ref(this_cls, "bsmStatic", bsm_desc)?;
        let bsm_static_mh = cp.add_method_handle(ReferenceKind::InvokeStatic, bsm_static_ref)?;
        let bsm_ctor_ref = cp.add_method_ref(this_cls, "bsmCtor", bsm_desc)?;
        let bsm_ctor_mh = cp.add_method_handle(ReferenceKind::InvokeStatic, bsm_ctor_ref)?;

        let indy_static_fail = cp.add_invoke_dynamic(0, "ping", "()I")?;
        let indy_ctor_fail = cp.add_invoke_dynamic(1, "make", "()LClinitFailIndyCtor;")?;
        let indy_static_ok = cp.add_invoke_dynamic(2, "ping", "()I")?;

        let mh_exact_void_int = cp.add_method_ref(mh_cls, "invokeExact", "()I")?;
        let mh_exact_void_ctor =
            cp.add_method_ref(mh_cls, "invokeExact", "()LClinitFailMhCtor;")?;
        let mh_exact_int_int = cp.add_method_ref(mh_cls, "invokeExact", "(I)I")?;
        let mh_exact_int_wctor =
            cp.add_method_ref(mh_cls, "invokeExact", "(I)LClinitFailWrappedCtor;")?;

        let code_name = cp.add_utf8("Code")?;
        let bsm_attr = cp.add_utf8("BootstrapMethods")?;

        let mh_desc = cp.add_utf8("Ljava/lang/invoke/MethodHandle;")?;
        let int_desc = cp.add_utf8("I")?;
        let mh_ft = FieldType::parse("Ljava/lang/invoke/MethodHandle;")?;

        let mut fields = Vec::new();
        for fname in [
            "staticFailMh",
            "ctorFailMh",
            "wrappedStaticFailMh",
            "wrappedCtorFailMh",
            "staticOkMh",
        ] {
            fields.push(Field {
                access_flags: FieldAccessFlags::PUBLIC | FieldAccessFlags::STATIC,
                name_index: cp.add_utf8(fname)?,
                descriptor_index: mh_desc,
                field_type: mh_ft.clone(),
                attributes: vec![],
            });
        }
        for fname in [
            "seenIndyStatic",
            "seenIndyCtor",
            "seenMhStatic",
            "seenMhCtor",
            "seenWrappedStatic",
            "seenWrappedCtor",
            "seenDirectNew",
            "seenDirectStatic",
            "seenOkIndyStatic",
            "seenOkMhStatic",
        ] {
            fields.push(Field {
                access_flags: FieldAccessFlags::PUBLIC | FieldAccessFlags::STATIC,
                name_index: cp.add_utf8(fname)?,
                descriptor_index: int_desc,
                field_type: FieldType::Base(BaseType::Int),
                attributes: vec![],
            });
        }

        let methods = vec![
            Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: cp.add_utf8("bsmStatic")?,
                descriptor_index: cp.add_utf8(bsm_desc)?,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 6,
                    max_locals: 4,
                    code: vec![
                        Instruction::New(ccs_cls),
                        Instruction::Dup,
                        Instruction::Aload_0,
                        Instruction::Aload_3,
                        Instruction::Aload_1,
                        Instruction::Aload_2,
                        Instruction::Invokevirtual(find_static),
                        Instruction::Invokespecial(ccs_init),
                        Instruction::Areturn,
                    ],
                    exception_table: vec![],
                    attributes: vec![],
                }],
            },
            Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: cp.add_utf8("bsmCtor")?,
                descriptor_index: cp.add_utf8(bsm_desc)?,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 6,
                    max_locals: 4,
                    code: vec![
                        Instruction::New(ccs_cls),
                        Instruction::Dup,
                        Instruction::Aload_0,
                        Instruction::Aload_3,
                        Instruction::Getstatic(void_type),
                        Instruction::Invokestatic(mt_of_1),
                        Instruction::Invokevirtual(find_ctor),
                        Instruction::Invokespecial(ccs_init),
                        Instruction::Areturn,
                    ],
                    exception_table: vec![],
                    attributes: vec![],
                }],
            },
            Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: cp.add_utf8("callIndyStaticFail")?,
                descriptor_index: cp.add_utf8("()I")?,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 1,
                    max_locals: 0,
                    code: vec![
                        Instruction::Invokedynamic(indy_static_fail),
                        Instruction::Ireturn,
                    ],
                    exception_table: vec![],
                    attributes: vec![],
                }],
            },
            Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: cp.add_utf8("callIndyCtorFail")?,
                descriptor_index: cp.add_utf8("()LClinitFailIndyCtor;")?,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 1,
                    max_locals: 0,
                    code: vec![
                        Instruction::Invokedynamic(indy_ctor_fail),
                        Instruction::Areturn,
                    ],
                    exception_table: vec![],
                    attributes: vec![],
                }],
            },
            Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: cp.add_utf8("callIndyStaticOk")?,
                descriptor_index: cp.add_utf8("()I")?,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 1,
                    max_locals: 0,
                    code: vec![
                        Instruction::Invokedynamic(indy_static_ok),
                        Instruction::Ireturn,
                    ],
                    exception_table: vec![],
                    attributes: vec![],
                }],
            },
            Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: cp.add_utf8("callInvokeExactStatic")?,
                descriptor_index: cp.add_utf8("(Ljava/lang/invoke/MethodHandle;)I")?,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 1,
                    max_locals: 1,
                    code: vec![
                        Instruction::Aload_0,
                        Instruction::Invokevirtual(mh_exact_void_int),
                        Instruction::Ireturn,
                    ],
                    exception_table: vec![],
                    attributes: vec![],
                }],
            },
            Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: cp.add_utf8("callInvokeExactStaticOk")?,
                descriptor_index: cp.add_utf8("(Ljava/lang/invoke/MethodHandle;)I")?,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 1,
                    max_locals: 1,
                    code: vec![
                        Instruction::Aload_0,
                        Instruction::Invokevirtual(mh_exact_void_int),
                        Instruction::Ireturn,
                    ],
                    exception_table: vec![],
                    attributes: vec![],
                }],
            },
            Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: cp.add_utf8("callInvokeExactCtor")?,
                descriptor_index: cp
                    .add_utf8("(Ljava/lang/invoke/MethodHandle;)LClinitFailMhCtor;")?,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 1,
                    max_locals: 1,
                    code: vec![
                        Instruction::Aload_0,
                        Instruction::Invokevirtual(mh_exact_void_ctor),
                        Instruction::Areturn,
                    ],
                    exception_table: vec![],
                    attributes: vec![],
                }],
            },
            Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: cp.add_utf8("callInvokeExactWrappedStatic")?,
                descriptor_index: cp.add_utf8("(Ljava/lang/invoke/MethodHandle;I)I")?,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 2,
                    max_locals: 2,
                    code: vec![
                        Instruction::Aload_0,
                        Instruction::Iload_1,
                        Instruction::Invokevirtual(mh_exact_int_int),
                        Instruction::Ireturn,
                    ],
                    exception_table: vec![],
                    attributes: vec![],
                }],
            },
            Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: cp.add_utf8("callInvokeExactWrappedCtor")?,
                descriptor_index: cp
                    .add_utf8("(Ljava/lang/invoke/MethodHandle;I)LClinitFailWrappedCtor;")?,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 2,
                    max_locals: 2,
                    code: vec![
                        Instruction::Aload_0,
                        Instruction::Iload_1,
                        Instruction::Invokevirtual(mh_exact_int_wctor),
                        Instruction::Areturn,
                    ],
                    exception_table: vec![],
                    attributes: vec![],
                }],
            },
            Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: cp.add_utf8("callDirectNewFail")?,
                descriptor_index: cp.add_utf8("()LClinitFailDirectNew;")?,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 2,
                    max_locals: 0,
                    code: vec![
                        Instruction::New(fail_direct_new_cls),
                        Instruction::Dup,
                        Instruction::Invokespecial(fail_direct_new_init),
                        Instruction::Areturn,
                    ],
                    exception_table: vec![],
                    attributes: vec![],
                }],
            },
            Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: cp.add_utf8("callDirectStaticFail")?,
                descriptor_index: cp.add_utf8("()I")?,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 1,
                    max_locals: 0,
                    code: vec![
                        Instruction::Invokestatic(fail_direct_static_ping),
                        Instruction::Ireturn,
                    ],
                    exception_table: vec![],
                    attributes: vec![],
                }],
            },
        ];

        write_class(
            "ReentIndyHelper",
            ClassFile {
                version: JAVA_21,
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                constant_pool: cp,
                this_class: this_cls,
                super_class: super_cls,
                fields,
                methods,
                attributes: vec![Attribute::BootstrapMethods {
                    name_index: bsm_attr,
                    methods: vec![
                        BootstrapMethod {
                            bootstrap_method_ref: bsm_static_mh,
                            arguments: vec![fail_indy_static_cls],
                        },
                        BootstrapMethod {
                            bootstrap_method_ref: bsm_ctor_mh,
                            arguments: vec![fail_indy_ctor_cls],
                        },
                        BootstrapMethod {
                            bootstrap_method_ref: bsm_static_mh,
                            arguments: vec![ok_indy_static_cls],
                        },
                    ],
                }],
                ..Default::default()
            },
        )?;
    }

    let make_static_target = |name: &str,
                              ret_val: i16,
                              helper_method: &str,
                              helper_desc: &str,
                              mh_field: Option<&str>,
                              extra_int: bool,
                              seen_field: &str,
                              should_fail: bool|
     -> Result<()> {
        let mut cp = ConstantPool::default();
        let this_cls = cp.add_class(name)?;
        let super_cls = cp.add_class("java/lang/Object")?;
        let helper_cls = cp.add_class("ReentIndyHelper")?;
        let helper_mref = cp.add_method_ref(helper_cls, helper_method, helper_desc)?;
        let seen_fref = cp.add_field_ref(helper_cls, seen_field, "I")?;
        let code_name = cp.add_utf8("Code")?;

        let mut clinit_code = Vec::new();
        if let Some(mh_f) = mh_field {
            let mh_fref = cp.add_field_ref(helper_cls, mh_f, "Ljava/lang/invoke/MethodHandle;")?;
            clinit_code.push(Instruction::Getstatic(mh_fref));
            if extra_int {
                clinit_code.push(Instruction::Iconst_0);
            }
        }
        clinit_code.push(Instruction::Invokestatic(helper_mref));
        clinit_code.push(Instruction::Putstatic(seen_fref));
        if should_fail {
            let rte_cls = cp.add_class("java/lang/RuntimeException")?;
            let rte_init = cp.add_method_ref(rte_cls, "<init>", "()V")?;
            clinit_code.push(Instruction::New(rte_cls));
            clinit_code.push(Instruction::Dup);
            clinit_code.push(Instruction::Invokespecial(rte_init));
            clinit_code.push(Instruction::Athrow);
        } else {
            clinit_code.push(Instruction::Return);
        }

        let methods = vec![
            Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: cp.add_utf8("ping")?,
                descriptor_index: cp.add_utf8("()I")?,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 1,
                    max_locals: 0,
                    code: vec![Instruction::Sipush(ret_val), Instruction::Ireturn],
                    exception_table: vec![],
                    attributes: vec![],
                }],
            },
            Method {
                access_flags: MethodAccessFlags::STATIC,
                name_index: cp.add_utf8("<clinit>")?,
                descriptor_index: cp.add_utf8("()V")?,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 3,
                    max_locals: 0,
                    code: clinit_code,
                    exception_table: vec![],
                    attributes: vec![],
                }],
            },
        ];

        write_class(
            name,
            ClassFile {
                version: JAVA_21,
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                constant_pool: cp,
                this_class: this_cls,
                super_class: super_cls,
                methods,
                ..Default::default()
            },
        )
    };

    let make_ctor_target = |name: &str,
                            sentinel: i16,
                            helper_method: &str,
                            helper_desc: &str,
                            mh_field: Option<&str>,
                            extra_int: bool,
                            seen_field: &str|
     -> Result<()> {
        let mut cp = ConstantPool::default();
        let this_cls = cp.add_class(name)?;
        let super_cls = cp.add_class("java/lang/Object")?;
        let obj_init = cp.add_method_ref(super_cls, "<init>", "()V")?;
        let helper_cls = cp.add_class("ReentIndyHelper")?;
        let helper_mref = cp.add_method_ref(helper_cls, helper_method, helper_desc)?;
        let seen_fref = cp.add_field_ref(helper_cls, seen_field, "I")?;
        let objects_cls = cp.add_class("java/util/Objects")?;
        let req_nn = cp.add_method_ref(
            objects_cls,
            "requireNonNull",
            "(Ljava/lang/Object;)Ljava/lang/Object;",
        )?;
        let rte_cls = cp.add_class("java/lang/RuntimeException")?;
        let rte_init = cp.add_method_ref(rte_cls, "<init>", "()V")?;
        let code_name = cp.add_utf8("Code")?;

        let mut clinit_code = Vec::new();
        if let Some(mh_f) = mh_field {
            let mh_fref = cp.add_field_ref(helper_cls, mh_f, "Ljava/lang/invoke/MethodHandle;")?;
            clinit_code.push(Instruction::Getstatic(mh_fref));
            if extra_int {
                clinit_code.push(Instruction::Iconst_0);
            }
        }
        clinit_code.push(Instruction::Invokestatic(helper_mref));
        clinit_code.push(Instruction::Invokestatic(req_nn));
        clinit_code.push(Instruction::Pop);
        clinit_code.push(Instruction::Sipush(sentinel));
        clinit_code.push(Instruction::Putstatic(seen_fref));
        clinit_code.push(Instruction::New(rte_cls));
        clinit_code.push(Instruction::Dup);
        clinit_code.push(Instruction::Invokespecial(rte_init));
        clinit_code.push(Instruction::Athrow);

        let methods = vec![
            Method {
                access_flags: MethodAccessFlags::PUBLIC,
                name_index: cp.add_utf8("<init>")?,
                descriptor_index: cp.add_utf8("()V")?,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 1,
                    max_locals: 1,
                    code: vec![
                        Instruction::Aload_0,
                        Instruction::Invokespecial(obj_init),
                        Instruction::Return,
                    ],
                    exception_table: vec![],
                    attributes: vec![],
                }],
            },
            Method {
                access_flags: MethodAccessFlags::STATIC,
                name_index: cp.add_utf8("<clinit>")?,
                descriptor_index: cp.add_utf8("()V")?,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 3,
                    max_locals: 0,
                    code: clinit_code,
                    exception_table: vec![],
                    attributes: vec![],
                }],
            },
        ];

        write_class(
            name,
            ClassFile {
                version: JAVA_21,
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                constant_pool: cp,
                this_class: this_cls,
                super_class: super_cls,
                methods,
                ..Default::default()
            },
        )
    };

    make_static_target(
        "ClinitFailIndyStatic",
        111,
        "callIndyStaticFail",
        "()I",
        None,
        false,
        "seenIndyStatic",
        true,
    )?;
    make_ctor_target(
        "ClinitFailIndyCtor",
        222,
        "callIndyCtorFail",
        "()LClinitFailIndyCtor;",
        None,
        false,
        "seenIndyCtor",
    )?;
    make_static_target(
        "ClinitFailMhStatic",
        333,
        "callInvokeExactStatic",
        "(Ljava/lang/invoke/MethodHandle;)I",
        Some("staticFailMh"),
        false,
        "seenMhStatic",
        true,
    )?;
    make_ctor_target(
        "ClinitFailMhCtor",
        444,
        "callInvokeExactCtor",
        "(Ljava/lang/invoke/MethodHandle;)LClinitFailMhCtor;",
        Some("ctorFailMh"),
        false,
        "seenMhCtor",
    )?;
    make_static_target(
        "ClinitFailWrappedStatic",
        555,
        "callInvokeExactWrappedStatic",
        "(Ljava/lang/invoke/MethodHandle;I)I",
        Some("wrappedStaticFailMh"),
        true,
        "seenWrappedStatic",
        true,
    )?;
    make_ctor_target(
        "ClinitFailWrappedCtor",
        666,
        "callInvokeExactWrappedCtor",
        "(Ljava/lang/invoke/MethodHandle;I)LClinitFailWrappedCtor;",
        Some("wrappedCtorFailMh"),
        true,
        "seenWrappedCtor",
    )?;
    make_ctor_target(
        "ClinitFailDirectNew",
        707,
        "callDirectNewFail",
        "()LClinitFailDirectNew;",
        None,
        false,
        "seenDirectNew",
    )?;
    make_static_target(
        "ClinitFailDirectStatic",
        708,
        "callDirectStaticFail",
        "()I",
        None,
        false,
        "seenDirectStatic",
        true,
    )?;
    make_static_target(
        "ClinitOkIndyStatic",
        777,
        "callIndyStaticOk",
        "()I",
        None,
        false,
        "seenOkIndyStatic",
        false,
    )?;
    make_static_target(
        "ClinitOkMhStatic",
        888,
        "callInvokeExactStaticOk",
        "(Ljava/lang/invoke/MethodHandle;)I",
        Some("staticOkMh"),
        false,
        "seenOkMhStatic",
        false,
    )?;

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
        assert!(vm.is_jit_enabled(), "fast JIT must be enabled");
        let gc = vm.garbage_collector();
        let helper_cls = vm.class("ReentIndyHelper").await?;
        let helper_mirror = vm.to_object(&helper_cls).await?;
        let loader = vm
            .try_invoke(
                "java/lang/Class",
                "getClassLoader()Ljava/lang/ClassLoader;",
                &[helper_mirror],
            )
            .await?;

        let load_no_init = |cls_name: &str| {
            let vm_ref = vm.clone();
            let loader_ref = loader.clone();
            let name_owned = cls_name.to_owned();
            async move {
                let name_val = vm_ref.to_object(name_owned.as_str()).await?;
                vm_ref
                    .try_invoke(
                        "java/lang/Class",
                        "forName(Ljava/lang/String;ZLjava/lang/ClassLoader;)Ljava/lang/Class;",
                        &[name_val, Value::Int(0), loader_ref],
                    )
                    .await
            }
        };

        let lookup_cls = vm.class("java/lang/invoke/MethodHandles$Lookup").await?;
        let impl_lookup = lookup_cls.static_value("IMPL_LOOKUP")?;
        let int_mirror = vm.to_object(&vm.class("int").await?).await?;
        let void_mirror = vm.to_object(&vm.class("void").await?).await?;
        let mt_int = vm
            .try_invoke(
                "java/lang/invoke/MethodType",
                "methodType(Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
                std::slice::from_ref(&int_mirror),
            )
            .await?;
        let mt_void = vm
            .try_invoke(
                "java/lang/invoke/MethodType",
                "methodType(Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
                &[void_mirror],
            )
            .await?;
        let ping_str = vm.to_object("ping").await?;
        let class_arr_cls = vm.class("[Ljava/lang/Class;").await?;
        let int_class_arr = Value::new_object(
            gc,
            Reference::try_from((class_arr_cls, vec![int_mirror]))?,
        );

        let mh_static_fail = vm
            .try_invoke(
                lookup_cls.name(),
                "findStatic(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup.clone(),
                    load_no_init("ClinitFailMhStatic").await?,
                    ping_str.clone(),
                    mt_int.clone(),
                ],
            )
            .await?;
        let mh_ctor_fail = vm
            .try_invoke(
                lookup_cls.name(),
                "findConstructor(Ljava/lang/Class;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup.clone(),
                    load_no_init("ClinitFailMhCtor").await?,
                    mt_void.clone(),
                ],
            )
            .await?;
        let mh_wrapped_static_base = vm
            .try_invoke(
                lookup_cls.name(),
                "findStatic(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup.clone(),
                    load_no_init("ClinitFailWrappedStatic").await?,
                    ping_str.clone(),
                    mt_int.clone(),
                ],
            )
            .await?;
        let mh_wrapped_static_fail = vm
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "dropArguments(Ljava/lang/invoke/MethodHandle;I[Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
                &[mh_wrapped_static_base, Value::Int(0), int_class_arr.clone()],
            )
            .await?;
        let mh_wrapped_ctor_base = vm
            .try_invoke(
                lookup_cls.name(),
                "findConstructor(Ljava/lang/Class;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup.clone(),
                    load_no_init("ClinitFailWrappedCtor").await?,
                    mt_void,
                ],
            )
            .await?;
        let mh_wrapped_ctor_fail = vm
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "dropArguments(Ljava/lang/invoke/MethodHandle;I[Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
                &[mh_wrapped_ctor_base, Value::Int(0), int_class_arr],
            )
            .await?;
        let mh_static_ok = vm
            .try_invoke(
                lookup_cls.name(),
                "findStatic(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
                &[
                    impl_lookup,
                    load_no_init("ClinitOkMhStatic").await?,
                    ping_str,
                    mt_int,
                ],
            )
            .await?;

        helper_cls.set_static_value("staticFailMh", mh_static_fail.clone())?;
        helper_cls.set_static_value("ctorFailMh", mh_ctor_fail.clone())?;
        helper_cls.set_static_value("wrappedStaticFailMh", mh_wrapped_static_fail.clone())?;
        helper_cls.set_static_value("wrappedCtorFailMh", mh_wrapped_ctor_fail.clone())?;
        helper_cls.set_static_value("staticOkMh", mh_static_ok.clone())?;

        let assert_throws = |res: Result<Value>, expected_exc: &str, label: &str| -> Result<()> {
            let Err(ristretto_vm::Error::Throwable(throwable)) = res else {
                panic!("{label}: expected Throwable({expected_exc}), got {res:?}");
            };
            assert_eq!(
                throwable.as_object_ref()?.class().name(),
                expected_exc,
                "{label}"
            );
            Ok(())
        };

        // 1. invokedynamic static method: re-entrant <clinit> succeeds (seen=111), <clinit> fails
        //    with ExceptionInInitializerError, subsequent calls throw NoClassDefFoundError.
        assert_throws(
            vm.try_invoke("ReentIndyHelper", "callIndyStaticFail()I", &[] as &[Value])
                .await,
            "java/lang/ExceptionInInitializerError",
            "indy static first call",
        )?;
        assert_eq!(helper_cls.static_value("seenIndyStatic")?.as_i32()?, 111);
        for attempt in 0..3 {
            assert_throws(
                vm.try_invoke("ReentIndyHelper", "callIndyStaticFail()I", &[] as &[Value])
                    .await,
                "java/lang/NoClassDefFoundError",
                &format!("indy static post-failure attempt {attempt}"),
            )?;
        }

        // 2. invokedynamic constructor: re-entrant <clinit> succeeds (seen=222), <clinit> fails,
        //    subsequent calls throw NoClassDefFoundError.
        assert_throws(
            vm.try_invoke(
                "ReentIndyHelper",
                "callIndyCtorFail()LClinitFailIndyCtor;",
                &[] as &[Value],
            )
            .await,
            "java/lang/ExceptionInInitializerError",
            "indy ctor first call",
        )?;
        assert_eq!(helper_cls.static_value("seenIndyCtor")?.as_i32()?, 222);
        for attempt in 0..3 {
            assert_throws(
                vm.try_invoke(
                    "ReentIndyHelper",
                    "callIndyCtorFail()LClinitFailIndyCtor;",
                    &[] as &[Value],
                )
                .await,
                "java/lang/NoClassDefFoundError",
                &format!("indy ctor post-failure attempt {attempt}"),
            )?;
        }

        // 3. MethodHandle.invokeExact static method: re-entrant <clinit> succeeds (seen=333),
        //    <clinit> fails, subsequent calls throw NoClassDefFoundError.
        assert_throws(
            vm.try_invoke(
                "ReentIndyHelper",
                "callInvokeExactStatic(Ljava/lang/invoke/MethodHandle;)I",
                std::slice::from_ref(&mh_static_fail),
            )
            .await,
            "java/lang/ExceptionInInitializerError",
            "invokeExact static first call",
        )?;
        assert_eq!(helper_cls.static_value("seenMhStatic")?.as_i32()?, 333);
        for attempt in 0..3 {
            assert_throws(
                vm.try_invoke(
                    "ReentIndyHelper",
                    "callInvokeExactStatic(Ljava/lang/invoke/MethodHandle;)I",
                    std::slice::from_ref(&mh_static_fail),
                )
                .await,
                "java/lang/NoClassDefFoundError",
                &format!("invokeExact static post-failure attempt {attempt}"),
            )?;
        }

        // 4. MethodHandle.invokeExact constructor (MhEmitter thunk + alloc.rs slow path):
        //    re-entrant <clinit> succeeds (seen=444), <clinit> fails, subsequent calls throw NCDFE.
        assert_throws(
            vm.try_invoke(
                "ReentIndyHelper",
                "callInvokeExactCtor(Ljava/lang/invoke/MethodHandle;)LClinitFailMhCtor;",
                std::slice::from_ref(&mh_ctor_fail),
            )
            .await,
            "java/lang/ExceptionInInitializerError",
            "invokeExact ctor first call",
        )?;
        assert_eq!(helper_cls.static_value("seenMhCtor")?.as_i32()?, 444);
        for attempt in 0..3 {
            assert_throws(
                vm.try_invoke(
                    "ReentIndyHelper",
                    "callInvokeExactCtor(Ljava/lang/invoke/MethodHandle;)LClinitFailMhCtor;",
                    std::slice::from_ref(&mh_ctor_fail),
                )
                .await,
                "java/lang/NoClassDefFoundError",
                &format!("invokeExact ctor post-failure attempt {attempt}"),
            )?;
        }

        // 5. Composite dropArguments static MH (MhEmitter thunk + invoke.rs slow path):
        assert_throws(
            vm.try_invoke(
                "ReentIndyHelper",
                "callInvokeExactWrappedStatic(Ljava/lang/invoke/MethodHandle;I)I",
                &[mh_wrapped_static_fail.clone(), Value::Int(0)],
            )
            .await,
            "java/lang/ExceptionInInitializerError",
            "invokeExact wrapped static first call",
        )?;
        assert_eq!(helper_cls.static_value("seenWrappedStatic")?.as_i32()?, 555);
        for attempt in 0..3 {
            assert_throws(
                vm.try_invoke(
                    "ReentIndyHelper",
                    "callInvokeExactWrappedStatic(Ljava/lang/invoke/MethodHandle;I)I",
                    &[mh_wrapped_static_fail.clone(), Value::Int(0)],
                )
                .await,
                "java/lang/NoClassDefFoundError",
                &format!("invokeExact wrapped static post-failure attempt {attempt}"),
            )?;
        }

        // 6. Composite dropArguments constructor MH (MhEmitter thunk + alloc.rs slow path):
        assert_throws(
            vm.try_invoke(
                "ReentIndyHelper",
                "callInvokeExactWrappedCtor(Ljava/lang/invoke/MethodHandle;I)LClinitFailWrappedCtor;",
                &[mh_wrapped_ctor_fail.clone(), Value::Int(0)],
            )
            .await,
            "java/lang/ExceptionInInitializerError",
            "invokeExact wrapped ctor first call",
        )?;
        assert_eq!(helper_cls.static_value("seenWrappedCtor")?.as_i32()?, 666);
        for attempt in 0..3 {
            assert_throws(
                vm.try_invoke(
                    "ReentIndyHelper",
                    "callInvokeExactWrappedCtor(Ljava/lang/invoke/MethodHandle;I)LClinitFailWrappedCtor;",
                    &[mh_wrapped_ctor_fail.clone(), Value::Int(0)],
                )
                .await,
                "java/lang/NoClassDefFoundError",
                &format!("invokeExact wrapped ctor post-failure attempt {attempt}"),
            )?;
        }

        // 7. Direct Fast-JIT `new` and `invokestatic` re-entrant <clinit> -> failed -> NCDFE:
        assert_throws(
            vm.try_invoke(
                "ReentIndyHelper",
                "callDirectNewFail()LClinitFailDirectNew;",
                &[] as &[Value],
            )
            .await,
            "java/lang/ExceptionInInitializerError",
            "direct new first call",
        )?;
        assert_eq!(helper_cls.static_value("seenDirectNew")?.as_i32()?, 707);
        assert_throws(
            vm.try_invoke(
                "ReentIndyHelper",
                "callDirectNewFail()LClinitFailDirectNew;",
                &[] as &[Value],
            )
            .await,
            "java/lang/NoClassDefFoundError",
            "direct new post-failure call",
        )?;

        assert_throws(
            vm.try_invoke(
                "ReentIndyHelper",
                "callDirectStaticFail()I",
                &[] as &[Value],
            )
            .await,
            "java/lang/ExceptionInInitializerError",
            "direct static first call",
        )?;
        assert_eq!(helper_cls.static_value("seenDirectStatic")?.as_i32()?, 708);
        assert_throws(
            vm.try_invoke(
                "ReentIndyHelper",
                "callDirectStaticFail()I",
                &[] as &[Value],
            )
            .await,
            "java/lang/NoClassDefFoundError",
            "direct static post-failure call",
        )?;

        // 8. Re-entrant <clinit> that completes normally continues working on subsequent calls:
        assert_eq!(
            vm.try_invoke("ReentIndyHelper", "callIndyStaticOk()I", &[] as &[Value])
                .await?
                .as_i32()?,
            777
        );
        assert_eq!(helper_cls.static_value("seenOkIndyStatic")?.as_i32()?, 777);
        assert_eq!(
            vm.try_invoke("ReentIndyHelper", "callIndyStaticOk()I", &[] as &[Value])
                .await?
                .as_i32()?,
            777
        );

        assert_eq!(
            vm.try_invoke(
                "ReentIndyHelper",
                "callInvokeExactStaticOk(Ljava/lang/invoke/MethodHandle;)I",
                std::slice::from_ref(&mh_static_ok),
            )
            .await?
            .as_i32()?,
            888
        );
        assert_eq!(helper_cls.static_value("seenOkMhStatic")?.as_i32()?, 888);
        assert_eq!(
            vm.try_invoke(
                "ReentIndyHelper",
                "callInvokeExactStaticOk(Ljava/lang/invoke/MethodHandle;)I",
                std::slice::from_ref(&mh_static_ok),
            )
            .await?
            .as_i32()?,
            888
        );

        Ok(())
    })
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "builds Super, Sub (throwing <init>), and Fast-JIT harness to verify serialization DirectMethodHandle$Constructor across invokedynamic and MethodHandle.invokeExact"
)]
fn fast_jit_serialization_constructor_invokes_super_init_not_sub_init() -> Result<()> {
    use ristretto_classfile::attributes::{Attribute, BootstrapMethod, Instruction};
    use ristretto_classfile::{
        BaseType, ClassAccessFlags, ClassFile, ConstantPool, Field, FieldAccessFlags, FieldType,
        JAVA_21, Method, MethodAccessFlags, ReferenceKind,
    };
    use ristretto_classloader::Reference;

    let dir = tempfile::tempdir()?;
    let write_class = |name: &str, cf: ClassFile<'static>| -> Result<()> {
        let mut bytes = Vec::new();
        cf.to_bytes(&mut bytes)?;
        std::fs::write(dir.path().join(format!("{name}.class")), &bytes)?;
        Ok(())
    };

    // FastJitSerSuper: `public int tag; public FastJitSerSuper() { super(); this.tag = 42; }`
    {
        let mut cp = ConstantPool::default();
        let this_cls = cp.add_class("FastJitSerSuper")?;
        let obj_cls = cp.add_class("java/lang/Object")?;
        let obj_init = cp.add_method_ref(obj_cls, "<init>", "()V")?;
        let tag_fref = cp.add_field_ref(this_cls, "tag", "I")?;
        let code_name = cp.add_utf8("Code")?;
        let fields = vec![Field {
            access_flags: FieldAccessFlags::PUBLIC,
            name_index: cp.add_utf8("tag")?,
            descriptor_index: cp.add_utf8("I")?,
            field_type: FieldType::Base(BaseType::Int),
            attributes: vec![],
        }];
        let methods = vec![Method {
            access_flags: MethodAccessFlags::PUBLIC,
            name_index: cp.add_utf8("<init>")?,
            descriptor_index: cp.add_utf8("()V")?,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 2,
                max_locals: 1,
                code: vec![
                    Instruction::Aload_0,
                    Instruction::Invokespecial(obj_init),
                    Instruction::Aload_0,
                    Instruction::Bipush(42),
                    Instruction::Putfield(tag_fref),
                    Instruction::Return,
                ],
                exception_table: vec![],
                attributes: vec![],
            }],
        }];
        write_class(
            "FastJitSerSuper",
            ClassFile {
                version: JAVA_21,
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                constant_pool: cp,
                this_class: this_cls,
                super_class: obj_cls,
                fields,
                methods,
                ..Default::default()
            },
        )?;
    }

    // FastJitSerSub extends FastJitSerSuper: `<init>()V` throws `IllegalStateException`!
    {
        let mut cp = ConstantPool::default();
        let this_cls = cp.add_class("FastJitSerSub")?;
        let super_cls = cp.add_class("FastJitSerSuper")?;
        let super_init = cp.add_method_ref(super_cls, "<init>", "()V")?;
        let ise_cls = cp.add_class("java/lang/IllegalStateException")?;
        let ise_init = cp.add_method_ref(ise_cls, "<init>", "()V")?;
        let code_name = cp.add_utf8("Code")?;
        let methods = vec![Method {
            access_flags: MethodAccessFlags::PUBLIC,
            name_index: cp.add_utf8("<init>")?,
            descriptor_index: cp.add_utf8("()V")?,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 2,
                max_locals: 1,
                code: vec![
                    Instruction::Aload_0,
                    Instruction::Invokespecial(super_init),
                    Instruction::New(ise_cls),
                    Instruction::Dup,
                    Instruction::Invokespecial(ise_init),
                    Instruction::Athrow,
                ],
                exception_table: vec![],
                attributes: vec![],
            }],
        }];
        write_class(
            "FastJitSerSub",
            ClassFile {
                version: JAVA_21,
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                constant_pool: cp,
                this_class: this_cls,
                super_class: super_cls,
                methods,
                ..Default::default()
            },
        )?;
    }

    // FastJitSerHarness: invokes serialization constructors via both `invokedynamic` and
    // `MethodHandle.invokeExact`.
    {
        let mut cp = ConstantPool::default();
        let this_cls = cp.add_class("FastJitSerHarness")?;
        let obj_cls = cp.add_class("java/lang/Object")?;
        let ccs_cls = cp.add_class("java/lang/invoke/ConstantCallSite")?;
        let ccs_init =
            cp.add_method_ref(ccs_cls, "<init>", "(Ljava/lang/invoke/MethodHandle;)V")?;
        let mh_cls = cp.add_class("java/lang/invoke/MethodHandle")?;
        let mh_exact = cp.add_method_ref(mh_cls, "invokeExact", "()LFastJitSerSub;")?;
        let super_mh_fref =
            cp.add_field_ref(this_cls, "superSerMh", "Ljava/lang/invoke/MethodHandle;")?;
        let obj_mh_fref =
            cp.add_field_ref(this_cls, "objSerMh", "Ljava/lang/invoke/MethodHandle;")?;
        let bsm_desc = "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;";
        let bsm_super_ref = cp.add_method_ref(this_cls, "bsmSuper", bsm_desc)?;
        let bsm_super_mh = cp.add_method_handle(ReferenceKind::InvokeStatic, bsm_super_ref)?;
        let bsm_obj_ref = cp.add_method_ref(this_cls, "bsmObj", bsm_desc)?;
        let bsm_obj_mh = cp.add_method_handle(ReferenceKind::InvokeStatic, bsm_obj_ref)?;
        let indy_super = cp.add_invoke_dynamic(0, "makeSuper", "()LFastJitSerSub;")?;
        let indy_obj = cp.add_invoke_dynamic(1, "makeObj", "()LFastJitSerSub;")?;
        let code_name = cp.add_utf8("Code")?;
        let bsm_attr = cp.add_utf8("BootstrapMethods")?;
        let mh_desc = cp.add_utf8("Ljava/lang/invoke/MethodHandle;")?;
        let mh_ft = FieldType::parse("Ljava/lang/invoke/MethodHandle;")?;

        let fields = vec![
            Field {
                access_flags: FieldAccessFlags::PUBLIC | FieldAccessFlags::STATIC,
                name_index: cp.add_utf8("superSerMh")?,
                descriptor_index: mh_desc,
                field_type: mh_ft.clone(),
                attributes: vec![],
            },
            Field {
                access_flags: FieldAccessFlags::PUBLIC | FieldAccessFlags::STATIC,
                name_index: cp.add_utf8("objSerMh")?,
                descriptor_index: mh_desc,
                field_type: mh_ft,
                attributes: vec![],
            },
        ];
        let methods = vec![
            Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: cp.add_utf8("bsmSuper")?,
                descriptor_index: cp.add_utf8(bsm_desc)?,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 3,
                    max_locals: 3,
                    code: vec![
                        Instruction::New(ccs_cls),
                        Instruction::Dup,
                        Instruction::Getstatic(super_mh_fref),
                        Instruction::Invokespecial(ccs_init),
                        Instruction::Areturn,
                    ],
                    exception_table: vec![],
                    attributes: vec![],
                }],
            },
            Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: cp.add_utf8("bsmObj")?,
                descriptor_index: cp.add_utf8(bsm_desc)?,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 3,
                    max_locals: 3,
                    code: vec![
                        Instruction::New(ccs_cls),
                        Instruction::Dup,
                        Instruction::Getstatic(obj_mh_fref),
                        Instruction::Invokespecial(ccs_init),
                        Instruction::Areturn,
                    ],
                    exception_table: vec![],
                    attributes: vec![],
                }],
            },
            Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: cp.add_utf8("viaIndySuper")?,
                descriptor_index: cp.add_utf8("()LFastJitSerSub;")?,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 1,
                    max_locals: 0,
                    code: vec![Instruction::Invokedynamic(indy_super), Instruction::Areturn],
                    exception_table: vec![],
                    attributes: vec![],
                }],
            },
            Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: cp.add_utf8("viaIndyObj")?,
                descriptor_index: cp.add_utf8("()LFastJitSerSub;")?,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 1,
                    max_locals: 0,
                    code: vec![Instruction::Invokedynamic(indy_obj), Instruction::Areturn],
                    exception_table: vec![],
                    attributes: vec![],
                }],
            },
            Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: cp.add_utf8("viaInvokeExact")?,
                descriptor_index: cp
                    .add_utf8("(Ljava/lang/invoke/MethodHandle;)LFastJitSerSub;")?,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 1,
                    max_locals: 1,
                    code: vec![
                        Instruction::Aload_0,
                        Instruction::Invokevirtual(mh_exact),
                        Instruction::Areturn,
                    ],
                    exception_table: vec![],
                    attributes: vec![],
                }],
            },
        ];

        write_class(
            "FastJitSerHarness",
            ClassFile {
                version: JAVA_21,
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                constant_pool: cp,
                this_class: this_cls,
                super_class: obj_cls,
                fields,
                methods,
                attributes: vec![Attribute::BootstrapMethods {
                    name_index: bsm_attr,
                    methods: vec![
                        BootstrapMethod {
                            bootstrap_method_ref: bsm_super_mh,
                            arguments: vec![],
                        },
                        BootstrapMethod {
                            bootstrap_method_ref: bsm_obj_mh,
                            arguments: vec![],
                        },
                    ],
                }],
                ..Default::default()
            },
        )?;
    }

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
        assert!(vm.is_jit_enabled(), "fast JIT must be enabled");
        let gc = vm.garbage_collector();

        let sub_mirror = vm.to_object(&vm.class("FastJitSerSub").await?).await?;
        let super_mirror = vm.to_object(&vm.class("FastJitSerSuper").await?).await?;
        let obj_mirror = vm.to_object(&vm.class("java/lang/Object").await?).await?;
        let class_arr_cls = vm.class("[Ljava/lang/Class;").await?;
        let empty_params = Value::new_object(
            gc,
            Reference::try_from((class_arr_cls, Vec::<Value>::new()))?,
        );

        let super_ctor = vm
            .try_invoke(
                "java/lang/Class",
                "getDeclaredConstructor([Ljava/lang/Class;)Ljava/lang/reflect/Constructor;",
                &[super_mirror, empty_params.clone()],
            )
            .await?;
        let obj_ctor = vm
            .try_invoke(
                "java/lang/Class",
                "getDeclaredConstructor([Ljava/lang/Class;)Ljava/lang/reflect/Constructor;",
                &[obj_mirror, empty_params],
            )
            .await?;

        let lookup_cls = vm.class("java/lang/invoke/MethodHandles$Lookup").await?;
        let impl_lookup = lookup_cls.static_value("IMPL_LOOKUP")?;
        let super_ser_mh = vm
            .try_invoke(
                lookup_cls.name(),
                "serializableConstructor(Ljava/lang/Class;Ljava/lang/reflect/Constructor;)Ljava/lang/invoke/MethodHandle;",
                &[impl_lookup.clone(), sub_mirror.clone(), super_ctor],
            )
            .await?;
        let obj_ser_mh = vm
            .try_invoke(
                lookup_cls.name(),
                "serializableConstructor(Ljava/lang/Class;Ljava/lang/reflect/Constructor;)Ljava/lang/invoke/MethodHandle;",
                &[impl_lookup, sub_mirror, obj_ctor],
            )
            .await?;
        assert_eq!(
            super_ser_mh.as_object_ref()?.class().name(),
            "java/lang/invoke/DirectMethodHandle$Constructor"
        );
        assert_eq!(
            obj_ser_mh.as_object_ref()?.class().name(),
            "java/lang/invoke/DirectMethodHandle$Constructor"
        );

        let harness = vm.class("FastJitSerHarness").await?;
        harness.set_static_value("superSerMh", super_ser_mh.clone())?;
        harness.set_static_value("objSerMh", obj_ser_mh.clone())?;

        for _ in 0..4 {
            let inst = vm
                .try_invoke("FastJitSerHarness", "viaIndySuper()LFastJitSerSub;", &[] as &[Value])
                .await?;
            let obj = inst.as_object_ref()?;
            assert_eq!(obj.class().name(), "FastJitSerSub");
            assert_eq!(obj.value("tag")?.as_i32()?, 42);
        }
        for _ in 0..4 {
            let inst = vm
                .try_invoke("FastJitSerHarness", "viaIndyObj()LFastJitSerSub;", &[] as &[Value])
                .await?;
            let obj = inst.as_object_ref()?;
            assert_eq!(obj.class().name(), "FastJitSerSub");
            assert_eq!(obj.value("tag")?.as_i32()?, 0);
        }
        for _ in 0..4 {
            let inst = vm
                .try_invoke(
                    "FastJitSerHarness",
                    "viaInvokeExact(Ljava/lang/invoke/MethodHandle;)LFastJitSerSub;",
                    std::slice::from_ref(&super_ser_mh),
                )
                .await?;
            let obj = inst.as_object_ref()?;
            assert_eq!(obj.class().name(), "FastJitSerSub");
            assert_eq!(obj.value("tag")?.as_i32()?, 42);
        }
        for _ in 0..4 {
            let inst = vm
                .try_invoke(
                    "FastJitSerHarness",
                    "viaInvokeExact(Ljava/lang/invoke/MethodHandle;)LFastJitSerSub;",
                    std::slice::from_ref(&obj_ser_mh),
                )
                .await?;
            let obj = inst.as_object_ref()?;
            assert_eq!(obj.class().name(), "FastJitSerSub");
            assert_eq!(obj.value("tag")?.as_i32()?, 0);
        }

        Ok(())
    })
}
