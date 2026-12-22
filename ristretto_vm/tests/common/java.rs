//! JDK resolution and fixture compilation shared with the compatibility harness.

use super::process::{self, Output};
use ristretto_classloader::runtime;
use ristretto_vm::Error::InternalError;
use ristretto_vm::Result;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

pub fn home(version: &str) -> Result<PathBuf> {
    let runtime =
        tokio::runtime::Runtime::new().map_err(|error| InternalError(error.to_string()))?;
    let (home, _version, _loader) = runtime.block_on(runtime::version_class_loader(version))?;
    Ok(home)
}

/// Prevent ambient Java flags from overriding limits, GC selection, or class paths.
pub fn command(home: &Path, tool: &str) -> Command {
    let mut command = Command::new(
        home.join("bin")
            .join(format!("{tool}{}", std::env::consts::EXE_SUFFIX)),
    );
    strip_ambient_java_env(&mut command);
    command
}

/// Build a command invoking Ristretto's `javac` binary against a target JDK home/version.
pub fn ristretto_javac_command(
    javac_bin: &Path,
    home: &Path,
    java_version: &str,
    force_ristretto_backend: bool,
) -> Command {
    let mut command = Command::new(javac_bin);
    strip_ambient_java_env(&mut command);
    command
        .env("JAVA_HOME", home)
        .env("JAVA_VERSION", java_version);
    if force_ristretto_backend {
        command.arg("--backend=ristretto");
    }
    command
}

fn strip_ambient_java_env(command: &mut Command) {
    for variable in [
        "JAVA_TOOL_OPTIONS",
        "JDK_JAVA_OPTIONS",
        "_JAVA_OPTIONS",
        "CLASSPATH",
    ] {
        command.env_remove(variable);
    }
}

fn should_force_ristretto_backend(extra_javac_args: &[String]) -> bool {
    !extra_javac_args.iter().any(|arg| {
        arg == "--enable-preview"
            || arg == "-processor"
            || arg == "-processorpath"
            || arg == "-proc:only"
            || arg == "-proc:full"
            || arg.starts_with("-Xplugin:")
    })
}

pub fn compile(
    home: &Path,
    source_dir: &Path,
    class_dir: &Path,
    java_release: Option<&str>,
    java8_bytecode: bool,
    timeout: Duration,
) -> Result<Output> {
    compile_sources(
        home,
        source_dir,
        class_dir,
        &[source_dir.join("Test.java")],
        &[],
        java_release,
        java8_bytecode,
        timeout,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "explicit javac invocation parameters"
)]
pub fn compile_sources(
    home: &Path,
    source_dir: &Path,
    class_dir: &Path,
    sources: &[PathBuf],
    extra_classpath: &[PathBuf],
    java_release: Option<&str>,
    java8_bytecode: bool,
    timeout: Duration,
) -> Result<Output> {
    compile_sources_with_args(
        home,
        source_dir,
        class_dir,
        sources,
        extra_classpath,
        &[],
        java_release,
        java8_bytecode,
        timeout,
    )
}

/// Returns `true` when `CONFORMANCE_COMPILER=ristretto` requests compiling Java fixtures with
/// Ristretto's native `javac` binary (`--backend=ristretto`) instead of host `OpenJDK javac`.
pub fn use_ristretto_compiler() -> bool {
    std::env::var("CONFORMANCE_COMPILER")
        .is_ok_and(|value| value.trim().eq_ignore_ascii_case("ristretto"))
}

fn resolve_ristretto_javac() -> Result<PathBuf> {
    let bin_name = format!("javac{}", std::env::consts::EXE_SUFFIX);
    let mut candidates = Vec::new();
    if let Some(dir) = std::env::var_os("CONFORMANCE_TOOLS_DIR") {
        candidates.push(PathBuf::from(dir).join(&bin_name));
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(exe_dir) = exe.parent()
    {
        candidates.push(exe_dir.join(&bin_name));
        if let Some(parent_dir) = exe_dir.parent() {
            candidates.push(parent_dir.join(&bin_name));
        }
    }
    if let Some(manifest_dir) = option_env!("CARGO_MANIFEST_DIR")
        && let Some(workspace_dir) = Path::new(manifest_dir).parent()
    {
        candidates.push(workspace_dir.join("target/release-tests").join(&bin_name));
        candidates.push(workspace_dir.join("target/release").join(&bin_name));
        candidates.push(workspace_dir.join("target/debug").join(&bin_name));
    }
    for path in &candidates {
        if path.is_file() {
            return Ok(path.clone());
        }
    }
    Err(InternalError(format!(
        "CONFORMANCE_COMPILER=ristretto requested, but Ristretto '{bin_name}' was not found \
         (searched {candidates:?}); build it with `cargo build --profile release-tests -p ristretto_javac --bin javac`"
    )))
}

fn detect_jdk_major(home: &Path) -> Option<String> {
    if let Ok(release) = std::fs::read_to_string(home.join("release")) {
        for line in release.lines() {
            if let Some(raw) = line.strip_prefix("JAVA_VERSION=") {
                let ver = raw.trim().trim_matches('"');
                if let Some(rest) = ver.strip_prefix("1.") {
                    if let Some(major) = rest.split(['.', '_', '+', '-']).next()
                        && major.chars().all(|c| c.is_ascii_digit())
                    {
                        return Some(major.to_string());
                    }
                } else if let Some(major) = ver.split(['.', '_', '+', '-']).next()
                    && !major.is_empty()
                    && major.chars().all(|c| c.is_ascii_digit())
                {
                    return Some(major.to_string());
                }
            }
        }
    }
    for comp in home.components().rev() {
        if let Some(s) = comp.as_os_str().to_str()
            && let Some(first) = s.split(['.', '_', '+', '-']).next()
            && matches!(first, "8" | "11" | "17" | "21" | "25")
        {
            return Some(first.to_string());
        }
    }
    None
}

fn javac_command(home: &Path) -> Result<Command> {
    if use_ristretto_compiler() {
        let bin = resolve_ristretto_javac()?;
        let mut cmd = Command::new(bin);
        for variable in [
            "JAVA_TOOL_OPTIONS",
            "JDK_JAVA_OPTIONS",
            "_JAVA_OPTIONS",
            "CLASSPATH",
        ] {
            cmd.env_remove(variable);
        }
        cmd.env("JAVA_HOME", home).arg("--backend=ristretto");
        if let Some(major) = detect_jdk_major(home) {
            cmd.env("JAVA_VERSION", major);
        }
        return Ok(cmd);
    }
    Ok(command(home, "javac"))
}

#[expect(
    clippy::too_many_arguments,
    reason = "explicit javac invocation parameters"
)]
pub fn compile_sources_with_args(
    home: &Path,
    source_dir: &Path,
    class_dir: &Path,
    sources: &[PathBuf],
    extra_classpath: &[PathBuf],
    extra_javac_args: &[String],
    java_release: Option<&str>,
    java8_bytecode: bool,
    timeout: Duration,
) -> Result<Output> {
    compile_sources_with_compiler(
        None,
        "",
        home,
        source_dir,
        class_dir,
        sources,
        extra_classpath,
        extra_javac_args,
        java_release,
        java8_bytecode,
        timeout,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "explicit javac invocation parameters with optional self-hosting compiler override"
)]
pub fn compile_sources_with_compiler(
    ristretto_javac: Option<&Path>,
    java_version: &str,
    home: &Path,
    source_dir: &Path,
    class_dir: &Path,
    sources: &[PathBuf],
    extra_classpath: &[PathBuf],
    extra_javac_args: &[String],
    java_release: Option<&str>,
    java8_bytecode: bool,
    timeout: Duration,
) -> Result<Output> {
    std::fs::create_dir_all(class_dir)?;
    let mut javac = match ristretto_javac {
        Some(bin) => ristretto_javac_command(
            bin,
            home,
            java_version,
            should_force_ristretto_backend(extra_javac_args),
        ),
        None => javac_command(home)?,
    };
    javac.args(["-parameters", "-encoding", "UTF-8"]);
    if let Some(release) = java_release {
        if release == "8" && is_jdk8_home(home) {
            // JDK 8 javac does not recognize `--release`.
            javac.args(["-source", "8", "-target", "8"]);
        } else {
            javac.args(["--release", release]);
        }
    } else if java8_bytecode {
        javac.args(["-source", "8", "-target", "8"]);
    }
    javac.args(extra_javac_args);
    let mut cp_entries = Vec::with_capacity(extra_classpath.len() + 1);
    cp_entries.push(source_dir.to_path_buf());
    cp_entries.extend(extra_classpath.iter().cloned());
    let classpath =
        std::env::join_paths(&cp_entries).map_err(|error| InternalError(error.to_string()))?;
    javac
        .arg("-d")
        .arg(class_dir)
        .arg("-cp")
        .arg(classpath)
        .args(sources)
        .current_dir(source_dir);
    let output = process::run(&mut javac, timeout)?;
    output.require_success()?;
    Ok(output)
}

#[expect(
    clippy::too_many_arguments,
    reason = "explicit javac module compilation parameters"
)]
pub fn compile_modules(
    home: &Path,
    source_dir: &Path,
    module_source_dir: &Path,
    module_out_dir: &Path,
    sources: &[PathBuf],
    extra_javac_args: &[String],
    java_release: Option<&str>,
    timeout: Duration,
) -> Result<Output> {
    compile_modules_with_compiler(
        None,
        "",
        home,
        source_dir,
        module_source_dir,
        module_out_dir,
        sources,
        extra_javac_args,
        java_release,
        timeout,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "explicit javac module compilation parameters with optional self-hosting compiler override"
)]
pub fn compile_modules_with_compiler(
    ristretto_javac: Option<&Path>,
    java_version: &str,
    home: &Path,
    source_dir: &Path,
    module_source_dir: &Path,
    module_out_dir: &Path,
    sources: &[PathBuf],
    extra_javac_args: &[String],
    java_release: Option<&str>,
    timeout: Duration,
) -> Result<Output> {
    std::fs::create_dir_all(module_out_dir)?;
    let mut javac = match ristretto_javac {
        Some(bin) => ristretto_javac_command(
            bin,
            home,
            java_version,
            should_force_ristretto_backend(extra_javac_args),
        ),
        None => javac_command(home)?,
    };
    javac.args(["-parameters", "-encoding", "UTF-8"]);
    if let Some(release) = java_release {
        javac.args(["--release", release]);
    }
    javac.args(extra_javac_args);
    javac
        .arg("--module-source-path")
        .arg(module_source_dir)
        .arg("-d")
        .arg(module_out_dir)
        .args(sources)
        .current_dir(source_dir);
    let output = process::run(&mut javac, timeout)?;
    output.require_success()?;
    Ok(output)
}

fn is_jdk8_home(home: &Path) -> bool {
    home.join("lib/tools.jar").is_file()
        || home.join("jre/lib/rt.jar").is_file()
        || home.components().any(|c| {
            c.as_os_str()
                .to_str()
                .is_some_and(|s| s == "8" || s.starts_with("8."))
        })
}

pub fn runtime_properties(path: &Path) -> Result<HashMap<String, String>> {
    let contents = std::fs::read_to_string(path)?;
    let mut properties = HashMap::new();
    for (line_number, line) in contents.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            return Err(InternalError(format!(
                "invalid property at {}:{}",
                path.display(),
                line_number + 1
            )));
        };
        properties.insert(key.trim().to_string(), value.trim().to_string());
    }
    Ok(properties)
}
