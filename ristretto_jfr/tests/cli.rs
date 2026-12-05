//! CLI integration tests and `OpenJDK` differential parity tests for `ristretto_jfr`.

#![cfg(feature = "cli")]

use ristretto_jfr::cli::{EXIT_ERROR, EXIT_SUCCESS, run};
use std::io::Cursor;
#[cfg(not(target_family = "wasm"))]
use std::path::{Path, PathBuf};
#[cfg(not(target_family = "wasm"))]
use std::process::Command;
use tempfile::TempDir;

fn create_tempdir() -> std::io::Result<TempDir> {
    #[cfg(target_family = "wasm")]
    {
        let base = std::env::var("TMPDIR").unwrap_or_else(|_| "/tmp".to_string());
        TempDir::new_in(base)
    }
    #[cfg(not(target_family = "wasm"))]
    {
        TempDir::new()
    }
}

fn run_in_process(args: &[&str], stdin_data: &str) -> (u8, String, String) {
    let owned: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let code = run(
        &owned,
        Cursor::new(stdin_data.as_bytes()),
        &mut stdout,
        &mut stderr,
    );
    (
        code,
        String::from_utf8_lossy(&stdout).into_owned(),
        String::from_utf8_lossy(&stderr).into_owned(),
    )
}

#[cfg(not(target_family = "wasm"))]
const JAVA_BIN: &str = if cfg!(windows) { "java.exe" } else { "java" };
#[cfg(not(target_family = "wasm"))]
const JFR_BIN: &str = if cfg!(windows) { "jfr.exe" } else { "jfr" };

#[cfg(not(target_family = "wasm"))]
fn host_os_arches() -> &'static [&'static str] {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => &["macos-aarch64"],
        ("macos", "x86_64") => &["macos-x64"],
        ("linux", "x86_64") => &["linux-x64", "alpine-linux-x64"],
        ("linux", "aarch64") => &["linux-aarch64", "alpine-linux-aarch64"],
        ("windows", "x86_64") => &["windows-x64"],
        ("windows", "x86") => &["windows-x86"],
        ("windows", "aarch64") => &["windows-aarch64"],
        _ => &[],
    }
}

#[cfg(not(target_family = "wasm"))]
fn push_jdk_home_candidates(candidates: &mut Vec<PathBuf>, root: &Path) {
    if cfg!(target_os = "macos") {
        candidates.push(root.join("Contents").join("Home"));
    }
    candidates.push(root.to_path_buf());
}

#[cfg(not(target_family = "wasm"))]
fn is_jdk25_version(output: &str) -> bool {
    let trimmed = output.trim();
    trimmed == "25"
        || trimmed.starts_with("25.")
        || trimmed.starts_with("25-")
        || trimmed.starts_with("25+")
}

#[cfg(not(target_family = "wasm"))]
fn is_usable_jdk25_home(cand: &Path) -> bool {
    let java = cand.join("bin").join(JAVA_BIN);
    let jfr = cand.join("bin").join(JFR_BIN);
    if !java.is_file() || !jfr.is_file() {
        return false;
    }
    let java_ok = Command::new(java)
        .arg("-version")
        .output()
        .is_ok_and(|o| o.status.success());
    if !java_ok {
        return false;
    }
    Command::new(jfr)
        .arg("version")
        .output()
        .is_ok_and(|o| o.status.success() && is_jdk25_version(&String::from_utf8_lossy(&o.stdout)))
}

/// Locates a runnable host `OpenJDK` 25 home containing both `bin/java` and `bin/jfr`, if present.
#[cfg(not(target_family = "wasm"))]
fn find_openjdk_home() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(java_home) = std::env::var("JAVA_HOME") {
        push_jdk_home_candidates(&mut candidates, Path::new(&java_home));
    }
    if let Ok(home) = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")) {
        let base = PathBuf::from(home).join(".ristretto");
        for os_arch in host_os_arches() {
            let os_dir = base.join(os_arch);
            push_jdk_home_candidates(&mut candidates, &os_dir.join("25"));
            if let Ok(entries) = std::fs::read_dir(os_dir) {
                let mut patch_dirs: Vec<PathBuf> = entries
                    .filter_map(|entry| entry.ok().map(|e| e.path()))
                    .filter(|path| {
                        path.file_name()
                            .and_then(std::ffi::OsStr::to_str)
                            .is_some_and(|name| name.starts_with("25."))
                    })
                    .collect();
                patch_dirs.sort();
                patch_dirs.reverse();
                for dir in patch_dirs {
                    push_jdk_home_candidates(&mut candidates, &dir);
                }
            }
        }
    }
    candidates
        .into_iter()
        .find(|cand| is_usable_jdk25_home(cand))
}

#[cfg(not(target_family = "wasm"))]
fn generate_openjdk_recording(jdk: &Path, out_file: &Path) -> bool {
    let opt = format!(
        "-XX:StartFlightRecording=filename={},dumponexit=true,settings=default",
        out_file.display()
    );
    Command::new(jdk.join("bin").join(JAVA_BIN))
        .arg(&opt)
        .arg("-version")
        .output()
        .is_ok_and(|o| o.status.success() && out_file.is_file())
}

#[test]
fn test_cli_help_version_and_errors() {
    let (code, stdout, stderr) = run_in_process(&[], "");
    assert_eq!(code, EXIT_SUCCESS);
    assert!(stdout.contains("Commands:"));
    assert_eq!(stderr, "");

    for sub in [
        "print",
        "view",
        "configure",
        "metadata",
        "summary",
        "scrub",
        "assemble",
        "disassemble",
        "version",
        "help",
    ] {
        let (c, out, err) = run_in_process(&["help", sub], "");
        assert_eq!(c, EXIT_SUCCESS, "help {sub} failed: {err}");
        assert!(out.contains(sub));
    }

    let (code, out, _) = run_in_process(&["version"], "");
    assert_eq!(code, EXIT_SUCCESS);
    assert!(out.contains("jfr (Ristretto"));

    let (code, out, _) = run_in_process(&["metadata", "--events", "jdk.ThreadStart"], "");
    assert_eq!(code, EXIT_SUCCESS);
    assert!(out.contains("class ThreadStart extends jdk.jfr.Event"));

    // Error cases
    let (code, _, err) = run_in_process(&["unknown-cmd"], "");
    assert_eq!(code, EXIT_ERROR);
    assert!(err.contains("unknown command"));

    let (code, _, _) = run_in_process(&["summary"], "");
    assert_eq!(code, EXIT_ERROR);

    let (code, _, _) = run_in_process(&["print", "--xml", "--json", "a.jfr"], "");
    assert_eq!(code, EXIT_ERROR);
}

#[test]
fn test_cli_configure_interactive_and_merge() {
    let tmp = create_tempdir().expect("tempdir");

    // 1. --input none + adding custom settings
    let minimal = tmp.path().join("minimal.jfc");
    let (code, out, err) = run_in_process(
        &[
            "configure",
            "--verbose",
            "--input",
            "none",
            "+com.example.Ping#enabled=true",
            "+com.example.Ping#threshold=5ms",
            "--output",
            minimal.to_str().expect("utf8"),
        ],
        "",
    );
    assert_eq!(code, EXIT_SUCCESS, "stderr: {err}");
    assert!(out.contains("+com.example.Ping#enabled = true"));
    assert!(out.contains("Configuration written successfully to:"));

    // 2. Merge default.jfc with minimal.jfc and run interactive wizard
    let merged = tmp.path().join("merged.jfc");
    let input_arg = format!("default.jfc,{}", minimal.display());
    // Interactive inputs: gc=high, rest default (newlines)
    let (code, out, err) = run_in_process(
        &[
            "configure",
            "--interactive",
            "--input",
            &input_arg,
            "--output",
            merged.to_str().expect("utf8"),
        ],
        "high\n\n\n\n\n\n\n\n\n\n\n",
    );
    assert_eq!(code, EXIT_SUCCESS, "stderr: {err}");
    assert!(out.contains("Garbage Collector"));

    let xml = std::fs::read_to_string(&merged).expect("read merged");
    assert!(xml.contains("com.example.Ping"));
    assert!(xml.contains("jdk.GCPhaseParallel"));
    let parsed = ristretto_jfr::Configuration::parse_xml(&xml).expect("parse merged");
    assert_eq!(
        parsed
            .events
            .get("jdk.GCPhaseParallel")
            .and_then(|e| e.settings.get("enabled"))
            .map(|s| s.value.as_str()),
        Some("true")
    );
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn test_cli_binary_subprocess_smoke() {
    let bin = env!("CARGO_BIN_EXE_jfr");
    let output = Command::new(bin)
        .arg("version")
        .output()
        .expect("run jfr binary");
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("jfr (Ristretto"));
}

#[cfg(not(target_family = "wasm"))]
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end differential parity verification across all OpenJDK jfr subcommands"
)]
fn test_openjdk_differential_parity() {
    let Some(jdk) = find_openjdk_home() else {
        return;
    };
    let tmp = create_tempdir().expect("tempdir");
    let sample = tmp.path().join("sample.jfr");
    if !generate_openjdk_recording(&jdk, &sample) {
        return;
    }

    let jfr_bin = env!("CARGO_BIN_EXE_jfr");
    let jdk_jfr = jdk.join("bin").join(JFR_BIN);

    // 1. Differential `summary`: event counts & byte sizes must match OpenJDK verbatim
    let our_sum = Command::new(jfr_bin)
        .args(["summary", sample.to_str().expect("utf8")])
        .output()
        .expect("our summary");
    assert!(our_sum.status.success());
    let jdk_sum = Command::new(&jdk_jfr)
        .args(["summary", sample.to_str().expect("utf8")])
        .output()
        .expect("jdk summary");
    assert!(jdk_sum.status.success());

    let parse_summary_rows = |text: &str| -> Vec<(String, u64, u64)> {
        let mut rows = Vec::new();
        for line in text.lines() {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if let (Some(&name), Some(&cnt_str), Some(&sz_str)) =
                (parts.first(), parts.get(1), parts.get(2))
                && parts.len() == 3
                && let (Ok(cnt), Ok(sz)) = (cnt_str.parse::<u64>(), sz_str.parse::<u64>())
                && cnt > 0
            {
                rows.push((name.to_string(), cnt, sz));
            }
        }
        rows.sort();
        rows
    };
    let our_rows = parse_summary_rows(&String::from_utf8_lossy(&our_sum.stdout));
    let jdk_rows = parse_summary_rows(&String::from_utf8_lossy(&jdk_sum.stdout));
    assert_ne!(our_rows, Vec::<(String, u64, u64)>::new());
    assert_eq!(
        our_rows, jdk_rows,
        "summary counts/byte-sizes differed from OpenJDK"
    );

    // 2. Differential `print --json`: valid JSON with identical event count and core JVMInformation fields
    let our_json_out = Command::new(jfr_bin)
        .args([
            "print",
            "--json",
            "--events",
            "jdk.JVMInformation,jdk.ActiveRecording,jdk.InitialSystemProperty",
            sample.to_str().expect("utf8"),
        ])
        .output()
        .expect("our print json");
    assert!(our_json_out.status.success());
    let jdk_json_out = Command::new(&jdk_jfr)
        .args([
            "print",
            "--json",
            "--events",
            "jdk.JVMInformation,jdk.ActiveRecording,jdk.InitialSystemProperty",
            sample.to_str().expect("utf8"),
        ])
        .output()
        .expect("jdk print json");
    assert!(jdk_json_out.status.success());

    let our_json: serde_json::Value =
        serde_json::from_slice(&our_json_out.stdout).expect("parse our json");
    let jdk_json: serde_json::Value =
        serde_json::from_slice(&jdk_json_out.stdout).expect("parse jdk json");
    let our_evs = our_json
        .pointer("/recording/events")
        .and_then(serde_json::Value::as_array)
        .expect("our evs");
    let jdk_evs = jdk_json
        .pointer("/recording/events")
        .and_then(serde_json::Value::as_array)
        .expect("jdk evs");
    assert_eq!(our_evs.len(), jdk_evs.len());
    for (a, b) in our_evs.iter().zip(jdk_evs.iter()) {
        assert_eq!(a.get("type"), b.get("type"));
        if a.get("type").and_then(serde_json::Value::as_str) == Some("jdk.JVMInformation") {
            assert_eq!(a.pointer("/values/pid"), b.pointer("/values/pid"));
            assert_eq!(a.pointer("/values/jvmName"), b.pointer("/values/jvmName"));
            assert_eq!(
                a.pointer("/values/jvmVersion"),
                b.pointer("/values/jvmVersion")
            );
        }
    }

    // 3. `print --xml`, `print --exact`, `print --categories JVM`, `metadata`, and `view`
    for args in [
        vec!["print", "--xml", "--events", "jdk.JVMInformation"],
        vec!["print", "--exact", "--events", "jdk.ActiveRecording"],
        vec!["print", "--categories", "JVM"],
        vec!["metadata", "--events", "jdk.JVMInformation"],
        vec!["view", "types"],
        vec!["view", "jvm-information"],
        vec!["view", "events-by-count"],
        vec!["view", "system-properties"],
        vec!["view", "recording"],
        vec!["view", "jdk.InitialSystemProperty"],
    ] {
        let mut cmd = Command::new(jfr_bin);
        cmd.args(&args).arg(&sample);
        let out = cmd.output().expect("run subcommand");
        assert!(
            out.status.success(),
            "jfr {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        assert_ne!(out.stdout, Vec::<u8>::new());
    }

    // 4. Bidirectional `scrub` interop: Ristretto scrubs -> OpenJDK `jfr summary` validates!
    let scrubbed = tmp.path().join("scrubbed.jfr");
    let scrub_out = Command::new(jfr_bin)
        .args([
            "scrub",
            "--exclude-events",
            "jdk.BooleanFlag,jdk.InitialEnvironmentVariable",
            sample.to_str().expect("utf8"),
            scrubbed.to_str().expect("utf8"),
        ])
        .output()
        .expect("our scrub");
    assert!(
        scrub_out.status.success(),
        "scrub stderr: {}",
        String::from_utf8_lossy(&scrub_out.stderr)
    );
    let jdk_verify_scrub = Command::new(&jdk_jfr)
        .args(["summary", scrubbed.to_str().expect("utf8")])
        .output()
        .expect("jdk verify scrubbed");
    assert!(
        jdk_verify_scrub.status.success(),
        "OpenJDK failed to read scrubbed file: {}",
        String::from_utf8_lossy(&jdk_verify_scrub.stderr)
    );
    let scrubbed_rows = parse_summary_rows(&String::from_utf8_lossy(&jdk_verify_scrub.stdout));
    assert!(scrubbed_rows.iter().all(|(n, _, _)| n != "jdk.BooleanFlag"));
    assert!(
        scrubbed_rows
            .iter()
            .all(|(n, _, _)| n != "jdk.InitialEnvironmentVariable")
    );
    assert!(
        scrubbed_rows
            .iter()
            .any(|(n, _, _)| n == "jdk.JVMInformation")
    );

    // 5. Bidirectional `disassemble` + `assemble` interop on 2-chunk recording
    let two_chunks = tmp.path().join("two.jfr");
    let raw_sample = std::fs::read(&sample).expect("read sample");
    let mut doubled = Vec::with_capacity(raw_sample.len() * 2);
    doubled.extend_from_slice(&raw_sample);
    doubled.extend_from_slice(&raw_sample);
    std::fs::write(&two_chunks, &doubled).expect("write two chunks");

    let dis_dir = tmp.path().join("dis");
    let dis_out = Command::new(jfr_bin)
        .args([
            "disassemble",
            "--output",
            dis_dir.to_str().expect("utf8"),
            "--max-chunks",
            "1",
            two_chunks.to_str().expect("utf8"),
        ])
        .output()
        .expect("disassemble");
    assert!(dis_out.status.success());

    let reassembled = tmp.path().join("reassembled.jfr");
    let asm_out = Command::new(jfr_bin)
        .args([
            "assemble",
            dis_dir.to_str().expect("utf8"),
            reassembled.to_str().expect("utf8"),
        ])
        .output()
        .expect("assemble");
    assert!(asm_out.status.success());

    let jdk_verify_asm = Command::new(&jdk_jfr)
        .args(["summary", reassembled.to_str().expect("utf8")])
        .output()
        .expect("jdk verify reassembled");
    assert!(jdk_verify_asm.status.success());
    assert!(String::from_utf8_lossy(&jdk_verify_asm.stdout).contains("Chunks: 2"));

    // 6. Bidirectional `configure` interop: parse real OpenJDK default.jfc, modify, feed back to OpenJDK JVM!
    let jdk_default_jfc = jdk.join("lib/jfr/default.jfc");
    if jdk_default_jfc.is_file() {
        let custom_jfc = tmp.path().join("custom.jfc");
        let cfg_out = Command::new(jfr_bin)
            .args([
                "configure",
                "--input",
                jdk_default_jfc.to_str().expect("utf8"),
                "gc=high",
                "method-profiling=high",
                "locking-threshold=5ms",
                "+com.example.Parity#enabled=true",
                "--output",
                custom_jfc.to_str().expect("utf8"),
            ])
            .output()
            .expect("configure");
        assert!(
            cfg_out.status.success(),
            "configure stderr: {}",
            String::from_utf8_lossy(&cfg_out.stderr)
        );
        let jfc_recording = tmp.path().join("from_custom.jfr");
        let opt = format!(
            "-XX:StartFlightRecording=filename={},dumponexit=true,settings={}",
            jfc_recording.display(),
            custom_jfc.display()
        );
        let java_out = Command::new(jdk.join("bin").join(JAVA_BIN))
            .arg(&opt)
            .arg("-version")
            .output()
            .expect("java with custom jfc");
        assert!(
            java_out.status.success(),
            "OpenJDK rejected custom.jfc: {}",
            String::from_utf8_lossy(&java_out.stderr)
        );
        assert!(jfc_recording.is_file());
    }
}
