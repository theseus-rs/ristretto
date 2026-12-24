//! End-to-end headless `Java2D`, font discovery/rendering, imaging, and color management tests.
#![expect(
    clippy::panic_in_result_fn,
    reason = "integration tests use assertions in Result-returning tests"
)]

use super::common;

use ristretto_classloader::{
    JAVA_8_VERSION, JAVA_11_VERSION, JAVA_17_VERSION, JAVA_21_VERSION, JAVA_25_VERSION, Value,
};
use ristretto_vm::{ClassPath, ConfigurationBuilder, Result, VM};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

fn compile_headless_graphics_fixture() -> Result<PathBuf> {
    static FIXTURE_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);
    let mut guard = FIXTURE_DIR
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(dir) = guard.as_ref() {
        return Ok(dir.clone());
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let source = root.join("tests/fixtures/headless_graphics");
    // Nextest runs each Java version in a separate process. A shared directory
    // lets javac overwrite Test.class while another VM is loading it.
    let output = root.join(format!(
        "../target/headless-graphics-fixtures-{}",
        std::process::id()
    ));
    let home = common::java::home(JAVA_25_VERSION)?;
    common::java::compile(
        &home,
        &source,
        &output,
        Some("8"),
        false,
        Duration::from_secs(30),
    )?;
    *guard = Some(output.clone());
    Ok(output)
}

fn run_headless_graphics_suite(java_version: &str) -> Result<()> {
    let output = compile_headless_graphics_fixture()?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let result: Result<()> = runtime.block_on(async {
        let config = ConfigurationBuilder::new()
            .java_version(java_version)
            .class_path(ClassPath::from(std::slice::from_ref(&output)))
            .add_system_property("java.awt.headless", "true")
            .build()?;
        let vm = VM::new(config).await?;

        let family_count = vm
            .try_invoke("Test", "runSystemFontDiscoveryAndText()I", &[] as &[Value])
            .await?
            .as_i32()?;
        assert!(
            family_count > 0,
            "expected at least one font family on Java {java_version}, got {family_count}"
        );

        vm.invoke("Test", "runToolkitGifAndJpegDecoders()V", &[] as &[Value])
            .await?;

        vm.invoke("Test", "runImagingAndColorManagement()V", &[] as &[Value])
            .await?;

        vm.invoke("Test", "runSoftwareRenderingPipeline()V", &[] as &[Value])
            .await?;

        Ok(())
    });
    runtime.shutdown_background();
    result
}

#[test]
fn headless_graphics_java_8() -> Result<()> {
    run_headless_graphics_suite(JAVA_8_VERSION)
}

#[test]
fn headless_graphics_java_11() -> Result<()> {
    run_headless_graphics_suite(JAVA_11_VERSION)
}

#[test]
fn headless_graphics_java_17() -> Result<()> {
    run_headless_graphics_suite(JAVA_17_VERSION)
}

#[test]
fn headless_graphics_java_21() -> Result<()> {
    run_headless_graphics_suite(JAVA_21_VERSION)
}

#[test]
fn headless_graphics_java_25() -> Result<()> {
    run_headless_graphics_suite(JAVA_25_VERSION)
}
