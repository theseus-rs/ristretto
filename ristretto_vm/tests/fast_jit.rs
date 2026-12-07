//! End-to-end tests for the production flat-heap Cranelift fast-path JIT tier.
// The fast tier needs a supported native frame layout and an enabled VM JIT.
#![cfg(all(
    any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "riscv64"
    ),
    target_endian = "little",
    not(any(target_os = "dragonfly", target_os = "solaris"))
))]
#![expect(
    clippy::panic_in_result_fn,
    reason = "integration tests use assertions in Result-returning tests"
)]

mod common;

use ristretto_classloader::{JAVA_25_VERSION, Value};
use ristretto_gc::{Configuration, GarbageCollector};
use ristretto_vm::{ClassPath, ConfigurationBuilder, Result, VM};
use std::path::PathBuf;
use std::time::Duration;

fn compile_fast_jit_fixture() -> Result<PathBuf> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let source = root.join("tests/fixtures/fast_jit");
    let output = root.join("../target/fast-jit-fixtures");
    let home = common::java::home(JAVA_25_VERSION)?;
    common::java::compile(
        &home,
        &source,
        &output,
        None,
        false,
        Duration::from_secs(30),
    )?;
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

        // Host errors (`Error::Exit`) use sentinel `HOST_ERROR_SENTINEL` (0x1) and must unwind
        // past Java `finally` (`catch_type == 0`) blocks rather than passing 0x1 into Java code.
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
