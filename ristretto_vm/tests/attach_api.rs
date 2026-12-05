//! End-to-end integration tests for `com.sun.tools.attach.VirtualMachine` self-attach across
//! JDK 11, 17, 21, and 25.
#![cfg(not(target_family = "wasm"))]
#![expect(
    clippy::panic_in_result_fn,
    reason = "integration tests use assertions in Result-returning tests"
)]

mod common;

use ristretto_classloader::{
    JAVA_11_VERSION, JAVA_17_VERSION, JAVA_21_VERSION, JAVA_25_VERSION, Value,
};
use ristretto_vm::{ClassPath, ConfigurationBuilder, ModuleOpens, Result, VM};
use std::path::PathBuf;
use std::process::Command;

fn compile_attach_fixture(java_version: &str, tag: &str) -> Result<PathBuf> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let source = root.join("tests/fixtures/attach_api/Test.java");
    let output = root.join(format!("../target/attach-api-fixtures/{tag}"));
    std::fs::create_dir_all(&output)?;
    let home = common::java::home(java_version)?;
    let javac = home
        .join("bin")
        .join(if cfg!(windows) { "javac.exe" } else { "javac" });
    let status = Command::new(&javac)
        .args(["-d"])
        .arg(&output)
        .arg(&source)
        .status()?;
    assert!(status.success(), "javac failed for {java_version}");
    let mut java = common::java::command(&home, "java");
    java.args([
        "-Djdk.attach.allowAttachSelf=true",
        "--add-opens=jdk.attach/sun.tools.attach=ALL-UNNAMED",
        "-cp",
    ])
    .arg(&output)
    .arg("Test");
    common::process::run(&mut java, std::time::Duration::from_secs(60))?.require_success()?;
    Ok(output)
}

#[test]
fn attach_api_self_attach_across_jdks() -> Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;

    let fixtures = [
        (
            JAVA_11_VERSION,
            compile_attach_fixture(JAVA_11_VERSION, "java11")?,
        ),
        (
            JAVA_17_VERSION,
            compile_attach_fixture(JAVA_17_VERSION, "java17")?,
        ),
        (
            JAVA_21_VERSION,
            compile_attach_fixture(JAVA_21_VERSION, "java21")?,
        ),
        (
            JAVA_25_VERSION,
            compile_attach_fixture(JAVA_25_VERSION, "java25")?,
        ),
    ];

    // Run sequentially so `.java_pid<pid>` is never contended within the test process.
    runtime.block_on(async {
        for (ver, dir) in fixtures {
            let config = ConfigurationBuilder::new()
                .java_version(ver)
                .add_system_property("jdk.attach.allowAttachSelf", "true")
                .add_opens(ModuleOpens::new(
                    "jdk.attach",
                    "sun/tools/attach",
                    "ALL-UNNAMED",
                ))
                .class_path(ClassPath::from(std::slice::from_ref(&dir)))
                .interpreted(true)
                .build()?;
            let vm = VM::new(config).await?;
            let result = vm
                .try_invoke("Test", "runSelfAttach()Ljava/lang/String;", &[] as &[Value])
                .await?
                .as_string()?;
            assert!(
                result.contains("Ristretto JVM"),
                "expected Ristretto JVM version from jcmd on {ver}, got: {result}"
            );
        }
        Ok(())
    })
}
