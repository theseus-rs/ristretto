//! Integration stress tests for adversarial JIT + GC regimes across all supported Java LTS
//! releases (8, 11, 17, 21, 25):
//! - Aggressive GC (`verify_heap = true`, small allocation threshold, every-cycle full GC) across
//!   deep JIT recursion, TLAB churn, exception unwinding, and stack-map root preservation.
//! - Concurrent CHA invalidation + hidden-class (Java 17+) / ephemeral-classloader (Java 8/11)
//!   churn while Tier-1/Tier-2 hot loops execute and deoptimize cleanly.
#![expect(
    clippy::panic_in_result_fn,
    reason = "integration tests use assertions in Result-returning tests"
)]

use super::common;

use ristretto_classloader::{
    JAVA_8_VERSION, JAVA_11_VERSION, JAVA_17_VERSION, JAVA_21_VERSION, JAVA_25_VERSION, Reference,
    Value,
};
use ristretto_gc::{Configuration, GarbageCollector};
use ristretto_vm::{ClassPath, ConfigurationBuilder, Result, VM};
use std::path::PathBuf;
use std::time::Duration;
use tempfile::TempDir;

fn compile_stress_fixture(java_version: &str) -> Result<TempDir> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let source = root.join("tests/fixtures/jit_gc_stress");
    let output = TempDir::new()?;
    let home = common::java::home(java_version)?;
    common::java::compile(
        &home,
        &source,
        output.path(),
        None,
        false,
        Duration::from_secs(30),
    )?;
    Ok(output)
}

fn run_aggressive_gc_safepoints(java_version: &str) -> Result<()> {
    let output = compile_stress_fixture(java_version)?;
    let output_path = output.path().to_path_buf();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let gc = GarbageCollector::with_config(
            Configuration::builder()
                .max_heap_bytes(32 * 1024 * 1024)
                .allocation_threshold(32 * 1024)
                .promotion_age(1)
                .full_collection_interval(1)
                .verify_heap(true)
                .threads(2)
                .build(),
        );
        let config = ConfigurationBuilder::new()
            .garbage_collector(gc)
            .java_version(java_version)
            .class_path(ClassPath::from(std::slice::from_ref(&output_path)))
            .batch_compilation(false)
            .build()?;
        let vm = VM::new(config).await?;
        assert!(vm.is_jit_enabled(), "must run with native fast JIT enabled");

        let checksum = vm
            .try_invoke(
                "Test",
                "stressAggressiveGcSafepoints(II)J",
                &[Value::Int(120), Value::Int(24)],
            )
            .await?
            .as_i64()?;
        assert!(
            checksum > 0,
            "expected positive checksum for Java {java_version}, got {checksum}"
        );

        let stats = vm.statistics();
        assert!(
            stats.collections_completed > 0,
            "expected aggressive GC stress to complete collections for Java {java_version}"
        );
        Ok(())
    })
}

fn run_concurrent_cha_churn_and_deopt(java_version: &str) -> Result<()> {
    let output = compile_stress_fixture(java_version)?;
    let output_path = output.path().to_path_buf();
    let hidden_bytes = std::fs::read(output_path.join("Test$HiddenTemplate.class"))?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let gc = GarbageCollector::with_config(
            Configuration::builder()
                .max_heap_bytes(48 * 1024 * 1024)
                .allocation_threshold(256 * 1024)
                .verify_heap(true)
                .threads(2)
                .build(),
        );
        let config = ConfigurationBuilder::new()
            .garbage_collector(gc)
            .java_version(java_version)
            .class_path(ClassPath::from(std::slice::from_ref(&output_path)))
            .batch_compilation(false)
            .build()?;
        let vm = VM::new(config).await?;
        assert!(vm.is_jit_enabled(), "must run with native fast JIT enabled");

        let byte_array = Value::new_object(
            vm.garbage_collector(),
            Reference::ByteArray(hidden_bytes.into_iter().map(u8::cast_signed).collect()),
        );
        let total = vm
            .try_invoke(
                "Test",
                "stressConcurrentChaInvalidation([B)J",
                &[byte_array],
            )
            .await?
            .as_i64()?;
        assert!(
            total > 0,
            "expected positive CHA stress total for Java {java_version}, got {total}"
        );
        Ok(())
    })
}

#[test]
fn stress_aggressive_gc_safepoints_java8() -> Result<()> {
    run_aggressive_gc_safepoints(JAVA_8_VERSION)
}

#[test]
fn stress_aggressive_gc_safepoints_java11() -> Result<()> {
    run_aggressive_gc_safepoints(JAVA_11_VERSION)
}

#[test]
fn stress_aggressive_gc_safepoints_java17() -> Result<()> {
    run_aggressive_gc_safepoints(JAVA_17_VERSION)
}

#[test]
fn stress_aggressive_gc_safepoints_java21() -> Result<()> {
    run_aggressive_gc_safepoints(JAVA_21_VERSION)
}

#[test]
fn stress_aggressive_gc_safepoints_java25() -> Result<()> {
    run_aggressive_gc_safepoints(JAVA_25_VERSION)
}

#[test]
fn stress_concurrent_cha_churn_and_deopt_java8() -> Result<()> {
    run_concurrent_cha_churn_and_deopt(JAVA_8_VERSION)
}

#[test]
fn stress_concurrent_cha_churn_and_deopt_java11() -> Result<()> {
    run_concurrent_cha_churn_and_deopt(JAVA_11_VERSION)
}

#[test]
fn stress_concurrent_cha_churn_and_deopt_java17() -> Result<()> {
    run_concurrent_cha_churn_and_deopt(JAVA_17_VERSION)
}

#[test]
fn stress_concurrent_cha_churn_and_deopt_java21() -> Result<()> {
    run_concurrent_cha_churn_and_deopt(JAVA_21_VERSION)
}

#[test]
fn stress_concurrent_cha_churn_and_deopt_java25() -> Result<()> {
    run_concurrent_cha_churn_and_deopt(JAVA_25_VERSION)
}

fn run_nested_tlab_monitor_and_ref_barriers(java_version: &str) -> Result<()> {
    let output = compile_stress_fixture(java_version)?;
    let output_path = output.path().to_path_buf();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let gc = GarbageCollector::with_config(
            Configuration::builder()
                .max_heap_bytes(32 * 1024 * 1024)
                .allocation_threshold(32 * 1024)
                .promotion_age(1)
                .full_collection_interval(1)
                .verify_heap(true)
                .threads(2)
                .build(),
        );
        let config = ConfigurationBuilder::new()
            .garbage_collector(gc)
            .java_version(java_version)
            .class_path(ClassPath::from(std::slice::from_ref(&output_path)))
            .batch_compilation(false)
            .build()?;
        let vm = VM::new(config).await?;
        assert!(vm.is_jit_enabled(), "must run with native fast JIT enabled");

        let total = vm
            .try_invoke(
                "Test",
                "stressNestedTlabMonitorAndRefBarriers(II)J",
                &[Value::Int(4), Value::Int(120)],
            )
            .await?
            .as_i64()?;
        assert!(
            total > 0,
            "expected positive barrier stress total for Java {java_version}, got {total}"
        );
        assert!(
            vm.statistics().collections_completed > 0,
            "expected barrier stress to trigger GC collections for Java {java_version}"
        );
        Ok(())
    })
}

#[test]
fn stress_nested_tlab_monitor_and_ref_barriers_java8() -> Result<()> {
    run_nested_tlab_monitor_and_ref_barriers(JAVA_8_VERSION)
}

#[test]
fn stress_nested_tlab_monitor_and_ref_barriers_java11() -> Result<()> {
    run_nested_tlab_monitor_and_ref_barriers(JAVA_11_VERSION)
}

#[test]
fn stress_nested_tlab_monitor_and_ref_barriers_java17() -> Result<()> {
    run_nested_tlab_monitor_and_ref_barriers(JAVA_17_VERSION)
}

#[test]
fn stress_nested_tlab_monitor_and_ref_barriers_java21() -> Result<()> {
    run_nested_tlab_monitor_and_ref_barriers(JAVA_21_VERSION)
}

#[test]
fn stress_nested_tlab_monitor_and_ref_barriers_java25() -> Result<()> {
    run_nested_tlab_monitor_and_ref_barriers(JAVA_25_VERSION)
}
