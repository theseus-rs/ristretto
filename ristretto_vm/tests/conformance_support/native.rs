//! Cross-platform native C shared library compilation for conformance fixtures.

use crate::common::process;
use ristretto_vm::Error::InternalError;
use ristretto_vm::Result;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// Returns the platform shared library file name for a logical library stem.
#[must_use]
pub fn shared_lib_filename(stem: &str) -> String {
    if cfg!(target_os = "macos") {
        format!("lib{stem}.dylib")
    } else if cfg!(target_os = "windows") {
        format!("{stem}.dll")
    } else {
        format!("lib{stem}.so")
    }
}

/// Compiles a single C source file into a shared library in `output_dir` with JDK JNI headers.
///
/// # Errors
/// Returns an error if the host C compiler is unavailable or compilation fails.
pub fn compile_native_lib(
    java_home: &Path,
    source_file: &Path,
    output_dir: &Path,
    timeout: Duration,
) -> Result<PathBuf> {
    std::fs::create_dir_all(output_dir)?;
    let stem = source_file
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| {
            InternalError(format!(
                "invalid native library source filename: {}",
                source_file.display()
            ))
        })?;
    let output_path = output_dir.join(shared_lib_filename(stem));
    let include_dir = java_home.join("include");
    let platform_include = if cfg!(target_os = "macos") {
        include_dir.join("darwin")
    } else if cfg!(target_os = "windows") {
        include_dir.join("win32")
    } else {
        include_dir.join("linux")
    };

    #[cfg(target_os = "windows")]
    {
        compile_windows(
            source_file,
            &output_path,
            output_dir,
            &include_dir,
            &platform_include,
            timeout,
        )?;
    }

    #[cfg(not(target_os = "windows"))]
    {
        compile_unix(
            source_file,
            &output_path,
            &include_dir,
            &platform_include,
            timeout,
        )?;
    }

    Ok(output_path)
}

#[cfg(not(target_os = "windows"))]
fn compile_unix(
    source_file: &Path,
    output_path: &Path,
    include_dir: &Path,
    platform_include: &Path,
    timeout: Duration,
) -> Result<()> {
    let compiler = std::env::var("CC").unwrap_or_else(|_| "cc".to_string());
    let mut cmd = Command::new(&compiler);
    if cfg!(target_os = "macos") {
        cmd.arg("-dynamiclib");
    } else {
        cmd.args(["-shared", "-pthread"]);
    }
    cmd.args(["-fPIC", "-O2"]);
    if include_dir.is_dir() {
        cmd.arg("-I").arg(include_dir);
    }
    if platform_include.is_dir() {
        cmd.arg("-I").arg(platform_include);
    }
    cmd.arg("-o").arg(output_path).arg(source_file);
    let output = process::run(&mut cmd, timeout)?;
    output.require_success()?;
    Ok(())
}

#[cfg(target_os = "windows")]
fn compile_windows(
    source_file: &Path,
    output_path: &Path,
    output_dir: &Path,
    include_dir: &Path,
    platform_include: &Path,
    timeout: Duration,
) -> Result<()> {
    // Prefer MSVC `cl` when available (standard on GitHub Actions windows-latest),
    // falling back to `clang` or `gcc` when running under MinGW/LLVM toolchains.
    let mut cl = Command::new("cl");
    cl.args(["/nologo", "/LD", "/O2"]);
    if include_dir.is_dir() {
        cl.arg(format!("/I{}", include_dir.display()));
    }
    if platform_include.is_dir() {
        cl.arg(format!("/I{}", platform_include.display()));
    }
    let obj_path = output_dir.join(format!(
        "{}.obj",
        source_file
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("native")
    ));
    cl.arg(source_file)
        .arg(format!("/Fo:{}", obj_path.display()))
        .arg(format!("/Fe:{}", output_path.display()))
        .current_dir(output_dir);
    let mut failures: Vec<String> = Vec::new();
    if let Ok(output) = process::run(&mut cl, timeout) {
        if output.success() {
            return Ok(());
        }
        failures.push(format!(
            "cl failed (stdout: {}, stderr: {})",
            output.stdout.trim(),
            output.stderr.trim()
        ));
    }

    for cc in ["clang", "gcc"] {
        let mut cmd = Command::new(cc);
        cmd.args(["-shared", "-O2"]);
        if include_dir.is_dir() {
            cmd.arg("-I").arg(include_dir);
        }
        if platform_include.is_dir() {
            cmd.arg("-I").arg(platform_include);
        }
        cmd.arg("-o").arg(output_path).arg(source_file);
        if let Ok(output) = process::run(&mut cmd, timeout) {
            if output.success() {
                return Ok(());
            }
            failures.push(format!(
                "{cc} failed (stdout: {}, stderr: {})",
                output.stdout.trim(),
                output.stderr.trim()
            ));
        }
    }

    let detail = if failures.is_empty() {
        String::new()
    } else {
        format!(": {}", failures.join("; "))
    };
    Err(InternalError(format!(
        "failed to compile native library {} with cl, clang, or gcc{detail}",
        source_file.display()
    )))
}
