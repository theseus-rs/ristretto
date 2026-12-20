//! CLI tool resolution, placeholder expansion, and output normalization for tool conformance.

use crate::common::{java, process};
use ristretto_vm::Error::InternalError;
use ristretto_vm::Result;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// Resolves the Ristretto CLI binary for `tool` (e.g. `javap`, `jar`, `javac`, `jdeps`).
///
/// Search order:
/// 1. `CONFORMANCE_TOOLS_DIR` environment variable
/// 2. Same directory as the current test binary (CI artifact layout)
/// 3. Parent directory of the current test binary (`target/<profile>/deps` -> `target/<profile>`)
/// 4. Workspace `target/release-tests` and `target/debug` directories
///
/// # Errors
/// Returns an error if the tool binary cannot be located in any candidate directory.
pub fn resolve_ristretto_tool(workspace_dir: &Path, tool: &str) -> Result<PathBuf> {
    let bin_name = format!("{tool}{}", std::env::consts::EXE_SUFFIX);
    let mut candidates = Vec::new();

    if let Some(dir) = std::env::var_os("CONFORMANCE_TOOLS_DIR") {
        let dir_path = PathBuf::from(dir);
        let resolved = if dir_path.is_absolute() {
            dir_path
        } else {
            workspace_dir.join(dir_path)
        };
        candidates.push(resolved.join(&bin_name));
    }

    if let Ok(exe) = std::env::current_exe()
        && let Some(exe_dir) = exe.parent()
    {
        candidates.push(exe_dir.join(&bin_name));
        if let Some(parent_dir) = exe_dir.parent() {
            candidates.push(parent_dir.join(&bin_name));
        }
    }

    candidates.push(workspace_dir.join("target/release-tests").join(&bin_name));
    candidates.push(workspace_dir.join("target/release").join(&bin_name));
    candidates.push(workspace_dir.join("target/debug").join(&bin_name));

    for path in &candidates {
        if path.is_file() {
            return Ok(path.clone());
        }
    }

    Err(InternalError(format!(
        "Ristretto CLI tool binary '{bin_name}' not found (searched {candidates:?}); \
         build tools with `cargo build --profile release-tests --bins` or set CONFORMANCE_TOOLS_DIR"
    )))
}

/// Expands fixture path and version placeholders in tool arguments or stdin.
#[must_use]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "conformance TOML template placeholder tokens substituted before CLI invocation"
)]
pub fn expand_placeholders(
    template: &str,
    class_dir: &Path,
    source_dir: &Path,
    work_dir: &Path,
    java_home: &Path,
    java_version: &str,
) -> String {
    let path_sep = if cfg!(windows) { ";" } else { ":" };
    template
        .replace("{class_dir}", &class_dir.to_string_lossy())
        .replace("{source_dir}", &source_dir.to_string_lossy())
        .replace("{work_dir}", &work_dir.to_string_lossy())
        .replace("{java_home}", &java_home.to_string_lossy())
        .replace("{java_version}", java_version)
        .replace("{path_sep}", path_sep)
}

/// Normalizes line endings and environment-specific paths in captured CLI output.
#[must_use]
pub fn normalize_output(
    raw: &str,
    class_dir: &Path,
    source_dir: &Path,
    work_dir: &Path,
    java_home: &Path,
) -> String {
    let mut normalized = raw.replace("\r\n", "\n");
    for (path, token) in [
        (work_dir, "<WORK_DIR>"),
        (class_dir, "<CLASS_DIR>"),
        (source_dir, "<SOURCE_DIR>"),
        (java_home, "<JAVA_HOME>"),
    ] {
        let native = path.to_string_lossy();
        if !native.is_empty() {
            normalized = normalized.replace(native.as_ref(), token);
        }
        let slash = native.replace('\\', "/");
        if slash != native && !slash.is_empty() {
            normalized = normalized.replace(&slash, token);
        }
    }
    normalized
}

/// A single step inside a multi-tool conformance pipeline (`[[case.pipeline]]`).
#[derive(Clone, Debug)]
pub struct PipelineStep {
    pub tool: String,
    pub args: Vec<String>,
    pub stdin: Option<String>,
    pub expect_exit_code: Option<i32>,
    pub stdout_contains: Vec<String>,
    pub stderr_contains: Vec<String>,
    pub stdout_excludes: Vec<String>,
    pub expect_files: Vec<String>,
    pub verify_with_openjdk: bool,
    pub use_openjdk: bool,
}

/// Parameters for executing a CLI tool conformance case against `OpenJDK` and Ristretto.
pub struct ToolExecution<'a> {
    pub workspace_dir: &'a Path,
    pub tool: &'a str,
    pub java_home: &'a Path,
    pub java_version: &'a str,
    pub source_dir: &'a Path,
    pub class_dir: &'a Path,
    pub tool_args: &'a [String],
    pub tool_stdin: Option<&'a str>,
    pub pipeline: &'a [PipelineStep],
    pub oracle: &'a str,
    pub expect_exit_code: Option<i32>,
    pub stdout_contains: &'a [String],
    pub stderr_contains: &'a [String],
    pub stdout_excludes: &'a [String],
    pub expect_files: &'a [String],
    pub timeout: Duration,
}

/// Runs a CLI tool conformance case and verifies Ristretto's tool against the chosen oracle.
///
/// # Errors
/// Returns a diagnostic string when execution fails or mismatches the oracle.
#[expect(
    clippy::too_many_lines,
    reason = "single end-to-end tool invocation and oracle verification routine"
)]
pub fn execute_tool_case(exec: &ToolExecution<'_>) -> std::result::Result<(), String> {
    if !exec.pipeline.is_empty() {
        return execute_tool_pipeline(exec);
    }

    let ristretto_bin =
        resolve_ristretto_tool(exec.workspace_dir, exec.tool).map_err(|e| e.to_string())?;

    let ristretto_work = tempfile::tempdir().map_err(|e| e.to_string())?;
    let r_args: Vec<String> = exec
        .tool_args
        .iter()
        .map(|arg| {
            expand_placeholders(
                arg,
                exec.class_dir,
                exec.source_dir,
                ristretto_work.path(),
                exec.java_home,
                exec.java_version,
            )
        })
        .collect();
    let r_stdin = exec.tool_stdin.map(|s| {
        expand_placeholders(
            s,
            exec.class_dir,
            exec.source_dir,
            ristretto_work.path(),
            exec.java_home,
            exec.java_version,
        )
    });

    let mut r_cmd = Command::new(&ristretto_bin);
    r_cmd
        .args(&r_args)
        .env("JAVA_VERSION", exec.java_version)
        .env("JAVA_HOME", exec.java_home)
        .current_dir(ristretto_work.path());
    let r_out = process::run_with_stdin(
        &mut r_cmd,
        r_stdin.as_deref().map(str::as_bytes),
        exec.timeout,
    )
    .map_err(|e| format!("failed to run Ristretto tool '{}': {e}", exec.tool))?;
    if r_out.timed_out {
        return Err(format!(
            "Ristretto tool '{}' timed out after {}s\nstdout: {}\nstderr: {}",
            exec.tool,
            exec.timeout.as_secs(),
            r_out.stdout,
            r_out.stderr
        ));
    }

    let r_stdout = normalize_output(
        &r_out.stdout,
        exec.class_dir,
        exec.source_dir,
        ristretto_work.path(),
        exec.java_home,
    );
    let r_stderr = normalize_output(
        &r_out.stderr,
        exec.class_dir,
        exec.source_dir,
        ristretto_work.path(),
        exec.java_home,
    );

    if exec.oracle == "spec" {
        let expected_code = exec.expect_exit_code.unwrap_or(0);
        if r_out.exit_code != Some(expected_code) {
            return Err(format!(
                "tool '{}' exit mismatch: expected {expected_code}, actual {:?}\nstdout: {r_stdout}\nstderr: {r_stderr}",
                exec.tool, r_out.exit_code
            ));
        }
        verify_tool_assertions(exec, ristretto_work.path(), &r_stdout, &r_stderr)?;
        if exec.tool == "javac" && r_out.exit_code == Some(0) {
            verify_javac_emitted_classes(exec, ristretto_work.path(), None)?;
        }
        return Ok(());
    }

    // Differential or exit_code oracle against reference OpenJDK tool binary.
    let ref_work = tempfile::tempdir().map_err(|e| e.to_string())?;
    let ref_args: Vec<String> = exec
        .tool_args
        .iter()
        .map(|arg| {
            expand_placeholders(
                arg,
                exec.class_dir,
                exec.source_dir,
                ref_work.path(),
                exec.java_home,
                exec.java_version,
            )
        })
        .collect();
    let ref_stdin = exec.tool_stdin.map(|s| {
        expand_placeholders(
            s,
            exec.class_dir,
            exec.source_dir,
            ref_work.path(),
            exec.java_home,
            exec.java_version,
        )
    });

    let mut ref_cmd = java::command(exec.java_home, exec.tool);
    ref_cmd.args(&ref_args).current_dir(ref_work.path());
    let ref_out = process::run_with_stdin(
        &mut ref_cmd,
        ref_stdin.as_deref().map(str::as_bytes),
        exec.timeout,
    )
    .map_err(|e| format!("failed to run reference OpenJDK tool '{}': {e}", exec.tool))?;
    if ref_out.timed_out {
        return Err(format!(
            "reference OpenJDK tool '{}' timed out after {}s",
            exec.tool,
            exec.timeout.as_secs()
        ));
    }

    let ref_stdout = normalize_output(
        &ref_out.stdout,
        exec.class_dir,
        exec.source_dir,
        ref_work.path(),
        exec.java_home,
    );

    if ref_out.exit_code != r_out.exit_code {
        return Err(format!(
            "tool '{}' exit code mismatch: expected {:?}, actual {:?}\nexpected stdout: {ref_stdout}\nactual stdout: {r_stdout}\nactual stderr: {r_stderr}",
            exec.tool, ref_out.exit_code, r_out.exit_code
        ));
    }
    if exec.oracle == "differential" && ref_stdout != r_stdout {
        return Err(format!(
            "tool '{}' stdout mismatch:\nexpected: {ref_stdout:?}\nactual:   {r_stdout:?}",
            exec.tool
        ));
    }
    verify_tool_assertions(exec, ristretto_work.path(), &r_stdout, &r_stderr)?;
    if exec.tool == "javac" && r_out.exit_code == Some(0) {
        verify_javac_emitted_classes(exec, ristretto_work.path(), Some(ref_work.path()))?;
    }
    Ok(())
}

fn collect_emitted_class_files(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_emitted_class_files(root, &path, out);
        } else if path.extension().is_some_and(|ext| ext == "class")
            && let Ok(rel) = path.strip_prefix(root)
        {
            let name = rel
                .to_string_lossy()
                .replace('\\', "/")
                .strip_suffix(".class")
                .unwrap_or_default()
                .replace('/', ".");
            out.push((name, path));
        }
    }
}

/// Verify every `.class` file emitted by `ristretto_javac` via `ClassFile::verify()`, and when
/// an emitted top-level class defines a `main` entry point, execute it under host `java -Xverify:all`
/// (differentially against `ref_work` when available) so `tools/javac` proves real bytecode parity
/// instead of exit-code-only checks.
fn verify_javac_emitted_classes(
    exec: &ToolExecution<'_>,
    ristretto_work: &Path,
    ref_work: Option<&Path>,
) -> std::result::Result<(), String> {
    let mut classes = Vec::new();
    collect_emitted_class_files(ristretto_work, ristretto_work, &mut classes);
    classes.sort_by(|a, b| a.0.cmp(&b.0));

    let mut main_class: Option<String> = None;
    for (binary_name, path) in &classes {
        let bytes = std::fs::read(path)
            .map_err(|e| format!("failed to read emitted class {}: {e}", path.display()))?;
        let cf = ristretto_classfile::ClassFile::from_bytes(bytes.as_slice())
            .map_err(|e| format!("failed to parse emitted class {binary_name}: {e}"))?;
        cf.verify().map_err(|e| {
            format!("ClassFile::verify failed for emitted class {binary_name}: {e}")
        })?;

        if main_class.is_none() && binary_name != "module-info" && !binary_name.contains('$') {
            let has_main = cf.methods.iter().any(|m| {
                let name = cf
                    .constant_pool
                    .try_get_utf8(m.name_index)
                    .map_or_default(ristretto_classloader::JavaStr::to_rust_string);
                let desc = cf
                    .constant_pool
                    .try_get_utf8(m.descriptor_index)
                    .map_or_default(ristretto_classloader::JavaStr::to_rust_string);
                name == "main" && (desc == "([Ljava/lang/String;)V" || desc == "()V")
            });
            if has_main {
                main_class = Some(binary_name.clone());
            }
        }
    }

    if let Some(main_cls) = main_class {
        let mut r_java = java::command(exec.java_home, "java");
        r_java
            .arg("-Xverify:all")
            .arg("-cp")
            .arg(ristretto_work)
            .arg(&main_cls)
            .current_dir(ristretto_work);
        let r_run = process::run(&mut r_java, exec.timeout)
            .map_err(|e| format!("failed to run java -Xverify:all on {main_cls}: {e}"))?;
        if r_run.exit_code != Some(0) {
            return Err(format!(
                "java -Xverify:all failed on Ristretto-compiled {main_cls} (exit {:?})\nstdout: {}\nstderr: {}",
                r_run.exit_code, r_run.stdout, r_run.stderr
            ));
        }

        if let Some(ref_dir) = ref_work {
            let mut o_java = java::command(exec.java_home, "java");
            o_java
                .arg("-Xverify:all")
                .arg("-cp")
                .arg(ref_dir)
                .arg(&main_cls)
                .current_dir(ref_dir);
            let o_run = process::run(&mut o_java, exec.timeout)
                .map_err(|e| format!("failed to run reference java on {main_cls}: {e}"))?;
            if o_run.exit_code != r_run.exit_code
                || o_run.stdout.replace("\r\n", "\n") != r_run.stdout.replace("\r\n", "\n")
            {
                return Err(format!(
                    "javac runtime parity mismatch for {main_cls}:\nexpected exit {:?} stdout: {:?}\nactual   exit {:?} stdout: {:?}",
                    o_run.exit_code, o_run.stdout, r_run.exit_code, r_run.stdout
                ));
            }
        }
    }
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "sequential multi-step CLI pipeline executor with optional OpenJDK cross-verification"
)]
fn execute_tool_pipeline(exec: &ToolExecution<'_>) -> std::result::Result<(), String> {
    let work_dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    for (idx, step) in exec.pipeline.iter().enumerate() {
        let step_args: Vec<String> = step
            .args
            .iter()
            .map(|arg| {
                expand_placeholders(
                    arg,
                    exec.class_dir,
                    exec.source_dir,
                    work_dir.path(),
                    exec.java_home,
                    exec.java_version,
                )
            })
            .collect();
        let step_stdin = step.stdin.as_deref().map(|s| {
            expand_placeholders(
                s,
                exec.class_dir,
                exec.source_dir,
                work_dir.path(),
                exec.java_home,
                exec.java_version,
            )
        });

        let mut cmd = if step.use_openjdk {
            java::command(exec.java_home, &step.tool)
        } else {
            let bin = resolve_ristretto_tool(exec.workspace_dir, &step.tool)
                .map_err(|e| e.to_string())?;
            let mut c = Command::new(&bin);
            c.env("JAVA_VERSION", exec.java_version)
                .env("JAVA_HOME", exec.java_home);
            c
        };
        cmd.args(&step_args).current_dir(work_dir.path());
        let out = process::run_with_stdin(
            &mut cmd,
            step_stdin.as_deref().map(str::as_bytes),
            exec.timeout,
        )
        .map_err(|e| format!("pipeline[{idx}] failed to run '{}': {e}", step.tool))?;
        if out.timed_out {
            return Err(format!(
                "pipeline[{idx}] tool '{}' timed out after {}s\nstdout: {}\nstderr: {}",
                step.tool,
                exec.timeout.as_secs(),
                out.stdout,
                out.stderr
            ));
        }

        let stdout = normalize_output(
            &out.stdout,
            exec.class_dir,
            exec.source_dir,
            work_dir.path(),
            exec.java_home,
        );
        let stderr = normalize_output(
            &out.stderr,
            exec.class_dir,
            exec.source_dir,
            work_dir.path(),
            exec.java_home,
        );

        let expected_code = step.expect_exit_code.unwrap_or(0);
        if expected_code < 0 {
            if out.exit_code == Some(0) {
                return Err(format!(
                    "pipeline[{idx}] tool '{}' expected non-zero exit, got 0\nstdout: {stdout}\nstderr: {stderr}",
                    step.tool
                ));
            }
        } else if out.exit_code != Some(expected_code) {
            return Err(format!(
                "pipeline[{idx}] tool '{}' exit mismatch: expected {expected_code}, actual {:?}\nstdout: {stdout}\nstderr: {stderr}",
                step.tool, out.exit_code
            ));
        }

        verify_step_assertions(
            &format!("pipeline[{idx}]:{}", step.tool),
            work_dir.path(),
            &stdout,
            &stderr,
            &step.stdout_contains,
            &step.stderr_contains,
            &step.stdout_excludes,
            &step.expect_files,
        )?;

        if step.verify_with_openjdk && !step.use_openjdk {
            let mut ref_cmd = java::command(exec.java_home, &step.tool);
            ref_cmd.args(&step_args).current_dir(work_dir.path());
            let ref_out = process::run_with_stdin(
                &mut ref_cmd,
                step_stdin.as_deref().map(str::as_bytes),
                exec.timeout,
            )
            .map_err(|e| {
                format!(
                    "pipeline[{idx}] OpenJDK cross-verify '{}' failed to start: {e}",
                    step.tool
                )
            })?;
            if ref_out.timed_out {
                return Err(format!(
                    "pipeline[{idx}] OpenJDK cross-verify '{}' timed out",
                    step.tool
                ));
            }
            let ref_stdout = normalize_output(
                &ref_out.stdout,
                exec.class_dir,
                exec.source_dir,
                work_dir.path(),
                exec.java_home,
            );
            let ref_stderr = normalize_output(
                &ref_out.stderr,
                exec.class_dir,
                exec.source_dir,
                work_dir.path(),
                exec.java_home,
            );
            if expected_code < 0 {
                if ref_out.exit_code == Some(0) {
                    return Err(format!(
                        "pipeline[{idx}] OpenJDK cross-verify '{}' unexpectedly exited 0\nstdout: {ref_stdout}\nstderr: {ref_stderr}",
                        step.tool
                    ));
                }
            } else if ref_out.exit_code != out.exit_code {
                return Err(format!(
                    "pipeline[{idx}] OpenJDK cross-verify '{}' exit mismatch: openjdk={:?}, ristretto={:?}\nopenjdk stdout: {ref_stdout}\nopenjdk stderr: {ref_stderr}\nristretto stdout: {stdout}\nristretto stderr: {stderr}",
                    step.tool, ref_out.exit_code, out.exit_code
                ));
            }
            if step.tool == "java" && ref_stdout != stdout {
                return Err(format!(
                    "pipeline[{idx}] OpenJDK cross-verify 'java' stdout mismatch:\nopenjdk:   {ref_stdout:?}\nristretto: {stdout:?}"
                ));
            }
        }
    }
    Ok(())
}

fn verify_tool_assertions(
    exec: &ToolExecution<'_>,
    work_dir: &Path,
    stdout: &str,
    stderr: &str,
) -> std::result::Result<(), String> {
    verify_step_assertions(
        exec.tool,
        work_dir,
        stdout,
        stderr,
        exec.stdout_contains,
        exec.stderr_contains,
        exec.stdout_excludes,
        exec.expect_files,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "shared CLI output and artifact assertion checker"
)]
fn verify_step_assertions(
    label: &str,
    work_dir: &Path,
    stdout: &str,
    stderr: &str,
    stdout_contains: &[String],
    stderr_contains: &[String],
    stdout_excludes: &[String],
    expect_files: &[String],
) -> std::result::Result<(), String> {
    for needle in stdout_contains {
        if !stdout.contains(needle) {
            return Err(format!(
                "tool '{label}' stdout missing expected substring {needle:?}\nstdout: {stdout}\nstderr: {stderr}"
            ));
        }
    }
    for needle in stderr_contains {
        if !stderr.contains(needle) {
            return Err(format!(
                "tool '{label}' stderr missing expected substring {needle:?}\nstdout: {stdout}\nstderr: {stderr}"
            ));
        }
    }
    for forbidden in stdout_excludes {
        if stdout.contains(forbidden) {
            return Err(format!(
                "tool '{label}' stdout contained forbidden substring {forbidden:?}\nstdout: {stdout}"
            ));
        }
    }
    for rel in expect_files {
        let path = work_dir.join(rel);
        if !path.exists() {
            return Err(format!(
                "tool '{label}' did not create expected output file '{rel}' in {}",
                work_dir.display()
            ));
        }
    }
    Ok(())
}
