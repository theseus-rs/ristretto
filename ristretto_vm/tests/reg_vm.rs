//! End-to-end integration tests for the Stage-3 pure-Rust Register Bytecode VM (`-Xint`).
#![cfg(not(target_family = "wasm"))]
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

fn compile_fixture(fixture_dir: &str, out_dir: &str) -> Result<PathBuf> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let source = root.join("tests/fixtures").join(fixture_dir);
    let output = root.join("../target").join(out_dir);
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
fn reg_vm_executes_switches_recursion_wide_ops_and_exceptions() -> Result<()> {
    let output = compile_fixture("reg_vm", "reg-vm-fixtures")?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let config = ConfigurationBuilder::new()
            .java_version(JAVA_25_VERSION)
            .class_path(ClassPath::from(std::slice::from_ref(&output)))
            .interpreted(true)
            .build()?;
        let vm = VM::new(config).await?;
        assert!(!vm.is_jit_enabled(), "must execute via Register VM (-Xint)");

        let switches = vm
            .try_invoke("Test", "runSwitches()I", &[] as &[Value])
            .await?
            .as_i32()?;
        // tableswitch: 11+22+33+44+55 + 3*7 = 165 + 21 = 186
        // lookupswitch: 3+5+9 + 5*1 = 17 + 5 = 22
        assert_eq!(switches, 208);

        let rec = vm
            .try_invoke("Test", "runDeepRecursionAndOverflow()I", &[] as &[Value])
            .await?
            .as_i32()?;
        assert_eq!(rec, 25841);

        let wide_bits = vm
            .try_invoke("Test", "runWideAndDupCompoundOps()J", &[] as &[Value])
            .await?
            .as_i64()?;
        // ia=[15,20,30,40], copy after overlap=[20,30,40,40], box.i=15, box.l=225, box.d=3.0,
        // box.f=1.25, la[2]=300 -> (20+15) + (225+300) + 3.0 + 1.25 = 564.25
        assert_eq!(wide_bits, 564.25f64.to_bits().cast_signed());

        let exc_mask = vm
            .try_invoke("Test", "runImplicitExceptions()I", &[] as &[Value])
            .await?
            .as_i32()?;
        assert_eq!(exc_mask, 1 | 2 | 4 | 8 | 16 | 32 | 64);

        Ok(())
    })
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end parity test covers all fast_jit fixture methods under -Xint"
)]
fn reg_vm_parity_on_full_fast_jit_stress_fixture() -> Result<()> {
    let output = compile_fixture("fast_jit", "reg-vm-fast-jit-fixtures")?;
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
            .interpreted(true)
            .build()?;
        let vm = VM::new(config).await?;
        assert!(!vm.is_jit_enabled(), "must execute via Register VM (-Xint)");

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

        let poly_sum = vm
            .try_invoke(
                "Test",
                "runPolymorphicVirtualAndInterface()I",
                &[] as &[Value],
            )
            .await?
            .as_i32()?;
        assert_eq!(poly_sum, 2176);

        let indy_out = vm
            .try_invoke(
                "Test",
                "runInvokedynamicLambdasAndConcat()Ljava/lang/String;",
                &[] as &[Value],
            )
            .await?
            .as_string()?;
        assert_eq!(indy_out, "total=4126,fmt=indy:12,ok=true");

        let sync_sum = vm
            .try_invoke(
                "Test",
                "runSynchronizedMethodsAndBlocks()I",
                &[] as &[Value],
            )
            .await?
            .as_i32()?;
        assert_eq!(sync_sum, 360);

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
