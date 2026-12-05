//! End-to-end tests verifying Vector API execution through the production flat-heap Cranelift
//! fast-path JIT with 128-bit SIMD lowering across JDK 17, 21, and 25.
#![cfg(all(
    any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "riscv64"
    ),
    target_endian = "little",
    not(any(
        target_os = "dragonfly",
        target_os = "solaris",
        all(target_os = "windows", target_arch = "aarch64")
    ))
))]
#![expect(
    clippy::panic_in_result_fn,
    reason = "integration tests use assertions in Result-returning tests"
)]

mod common;

use ristretto_classloader::{JAVA_17_VERSION, JAVA_21_VERSION, JAVA_25_VERSION, Value};
use ristretto_gc::{Configuration, GarbageCollector};
use ristretto_vm::{ClassPath, ConfigurationBuilder, Result, VM};
use std::path::{Path, PathBuf};
use std::process::Command;

fn compile_vector_fixture(java_version: &str, tag: &str) -> Result<PathBuf> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let source = root.join("tests/fixtures/vector_api/Test.java");
    let output = root.join(format!("../target/vector-api-fixtures/{tag}"));
    std::fs::create_dir_all(&output)?;
    let home = common::java::home(java_version)?;
    let javac = home
        .join("bin")
        .join(if cfg!(windows) { "javac.exe" } else { "javac" });
    let status = Command::new(&javac)
        .args(["--add-modules", "jdk.incubator.vector", "-d"])
        .arg(&output)
        .arg(&source)
        .status()?;
    assert!(
        status.success(),
        "javac failed for {java_version} ({})",
        javac.display()
    );
    Ok(output)
}

async fn run_vector_suite(
    java_version: &str,
    class_dir: &Path,
    interpreted: bool,
    stress_iters: i32,
) -> Result<(i64, i64)> {
    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .max_heap_bytes(16 * 1024 * 1024)
            .allocation_threshold(512 * 1024)
            .threads(2)
            .build(),
    );
    let config = ConfigurationBuilder::new()
        .garbage_collector(gc)
        .java_version(java_version)
        .add_module("jdk.incubator.vector")
        .class_path(ClassPath::from(std::slice::from_ref(
            &class_dir.to_path_buf(),
        )))
        .interpreted(interpreted)
        .build()?;
    let vm = VM::new(config).await?;
    assert_eq!(vm.is_jit_enabled(), !interpreted);

    let stress = vm
        .try_invoke(
            "Test",
            "runIntSimdGcStress(I)J",
            &[Value::Int(stress_iters)],
        )
        .await?
        .as_i64()?;
    let all_ops = vm
        .try_invoke("Test", "runAllLaneTypesAndOps()J", &[] as &[Value])
        .await?
        .as_i64()?;
    Ok((stress, all_ops))
}

#[test]
fn vector_api_fast_jit_simd_matches_interpreter_across_jdks() -> Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;

    let dir25 = compile_vector_fixture(JAVA_25_VERSION, "java25")?;
    let dir21 = compile_vector_fixture(JAVA_21_VERSION, "java21")?;
    let dir17 = compile_vector_fixture(JAVA_17_VERSION, "java17")?;

    runtime.block_on(async {
        let (interp_stress, interp_ops) =
            run_vector_suite(JAVA_25_VERSION, &dir25, true, 1).await?;
        for (ver, dir) in [
            (JAVA_17_VERSION, &dir17),
            (JAVA_21_VERSION, &dir21),
            (JAVA_25_VERSION, &dir25),
        ] {
            let (jit_stress, jit_ops) = run_vector_suite(ver, dir, false, 16).await?;
            assert_eq!(
                jit_stress, interp_stress,
                "FastCompiler SIMD int GC stress mismatch on {ver}"
            );
            assert_eq!(
                jit_ops, interp_ops,
                "FastCompiler SIMD all-lane-ops mismatch on {ver}"
            );
        }
        Ok(())
    })
}
