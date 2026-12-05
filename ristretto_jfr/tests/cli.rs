//! CLI integration tests and `OpenJDK` differential parity tests for `ristretto_jfr`.

#![cfg(feature = "cli")]

use ristretto_jfr::cli::{EXIT_ERROR, EXIT_SUCCESS, run};
#[cfg(not(target_family = "wasm"))]
use ristretto_test_util::jdk::{cached_jdk_home, tool_path};
use std::io::Cursor;
#[cfg(not(target_family = "wasm"))]
use std::path::{Path, PathBuf};
#[cfg(not(target_family = "wasm"))]
use std::process::Command;
use tempfile::TempDir;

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

/// Locates an installed `OpenJDK` home containing both `bin/java` and `bin/jfr`, if present.
#[cfg(not(target_family = "wasm"))]
fn find_openjdk_home() -> Option<PathBuf> {
    [
        std::env::var_os("RISTRETTO_JDK_25_HOME").map(PathBuf::from),
        std::env::var_os("JAVA_HOME").map(PathBuf::from),
    ]
    .into_iter()
    .flatten()
    .chain([25, 21, 17].into_iter().filter_map(cached_jdk_home))
    .find(|home| tool_path(home, "java").is_file() && tool_path(home, "jfr").is_file())
}

#[cfg(not(target_family = "wasm"))]
fn generate_openjdk_recording(jdk: &Path, out_file: &Path) -> bool {
    let opt = format!(
        "-XX:StartFlightRecording=filename={},dumponexit=true,settings=default",
        out_file.display()
    );
    Command::new(tool_path(jdk, "java"))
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
    ristretto_test_util::init_wasi_tempdir();
    let tmp = TempDir::new().expect("tempdir");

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
    let tmp = TempDir::new().expect("tempdir");
    let sample = tmp.path().join("sample.jfr");
    if !generate_openjdk_recording(&jdk, &sample) {
        return;
    }

    let jfr_bin = env!("CARGO_BIN_EXE_jfr");
    let jdk_jfr = tool_path(&jdk, "jfr");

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
    let mut jdk_rows = parse_summary_rows(&String::from_utf8_lossy(&jdk_sum.stdout));
    // OpenJDK 17 labels the reserved type ID 1 "CheckPoint". Newer tools spell it "Checkpoint".
    if let Some((name, _, _)) = jdk_rows
        .iter_mut()
        .find(|(name, _, _)| name == "jdk.CheckPoint")
    {
        *name = "jdk.Checkpoint".to_string();
        jdk_rows.sort();
    }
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
        let java_out = Command::new(tool_path(&jdk, "java"))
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

#[cfg(not(target_family = "wasm"))]
#[test]
fn test_views_group_recorded_file_writes_and_exceptions() {
    use ristretto_jfr::{Recording, ViewOptions, render_view};

    let Some(jdk) = find_openjdk_home() else {
        return;
    };
    let dir = TempDir::new().expect("temporary recording directory");
    let source = dir.path().join("ViewEvents.java");
    std::fs::write(&source, include_str!("fixtures/ViewEvents.java"))
        .expect("write recording program");

    let output = Command::new(tool_path(&jdk, "java"))
        .args(["-Dristretto.view.profile=fixture", "-XX:-UsePerfData"])
        .arg(&source)
        .current_dir(dir.path())
        .output()
        .expect("record OpenJDK events");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let bytes = std::fs::read(dir.path().join("views.jfr")).expect("read recording");
    let recording = Recording::from_bytes(&bytes).expect("parse recorded events");
    let options = ViewOptions {
        width: Some(240),
        ..ViewOptions::default()
    };
    check_runtime_views(&recording, &options).expect("recorded runtime views");
    let writes = render_view(&recording, "file-writes-by-path", &options).expect("write totals");
    let row = writes
        .lines()
        .find(|row| row.contains("view-payload.bin"))
        .expect("recorded file");
    let fields: Vec<_> = row.split_whitespace().collect();
    assert_eq!(
        fields.get(1..4),
        Some(["2", "48", "bytes"].as_slice()),
        "{row}"
    );

    let exceptions = render_view(&recording, "exception-by-message", &options).expect("exceptions");
    let row = exceptions
        .lines()
        .find(|row| row.contains("view-test-message"))
        .expect("message");
    assert!(row.contains("java.lang.IllegalStateException"), "{row}");
    assert_eq!(row.split_whitespace().last(), Some("3"), "{row}");
    let sites = render_view(&recording, "exception-by-site", &options).expect("exception sites");
    let site =
        reference_exception_site(&jdk, &dir.path().join("views.jfr")).expect("OpenJDK top frame");
    assert!(sites.contains(&site), "{sites}");
}

#[cfg(not(target_family = "wasm"))]
#[expect(
    clippy::panic_in_result_fn,
    reason = "asserts the contents of the recorded views"
)]
fn check_runtime_views(
    recording: &ristretto_jfr::Recording,
    options: &ristretto_jfr::ViewOptions,
) -> Result<(), Box<dyn std::error::Error>> {
    let view = |name| ristretto_jfr::render_view(recording, name, options);
    for (name, group) in [
        ("contention-by-class", "ViewEvents$ContendedLock"),
        ("contention-by-thread", "view-contender"),
        ("contention-by-site", "ViewEvents.lambda$"),
    ] {
        let result = view(name)?;
        let row = result
            .lines()
            .find(|line| line.contains(group))
            .ok_or_else(|| format!("missing {group} in {name}"))?;
        assert_eq!(row.split_whitespace().nth(1), Some("1"), "{row}");
    }
    assert!(view("system-properties")?.lines().any(|line| {
        line.split_whitespace()
            .eq(["ristretto.view.profile", "fixture"])
    }));
    assert!(
        view("jvm-flags")?
            .lines()
            .any(|line| line.split_whitespace().take(2).eq(["UsePerfData", "false"]))
    );
    let system = view("system-information")?;
    for label in ["OS Version", "Cores", "Hardware Threads", "Total Memory"] {
        assert!(system.contains(label), "missing {label} in {system}");
    }
    let allocation = view("thread-allocation")?;
    assert!(
        allocation
            .lines()
            .any(|line| line.split_whitespace().next() == Some("main")),
        "{allocation}"
    );
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
fn reference_exception_site(
    jdk: &Path,
    recording: &Path,
) -> Result<String, Box<dyn std::error::Error>> {
    let reference = Command::new(tool_path(jdk, "jfr"))
        .args(["print", "--json", "--events", "jdk.JavaExceptionThrow"])
        .arg(recording)
        .output()?;
    if !reference.status.success() {
        return Err(String::from_utf8_lossy(&reference.stderr)
            .into_owned()
            .into());
    }
    let json: serde_json::Value = serde_json::from_slice(&reference.stdout)?;
    let event = json
        .pointer("/recording/events")
        .and_then(serde_json::Value::as_array)
        .ok_or("missing events")?
        .iter()
        .find(|event| {
            event
                .pointer("/values/message")
                .and_then(serde_json::Value::as_str)
                == Some("view-test-message")
        })
        .ok_or("missing recorded exception")?;
    let method = event
        .pointer("/values/stackTrace/frames/0/method")
        .ok_or("missing top frame")?;
    let class = method
        .pointer("/type/name")
        .and_then(serde_json::Value::as_str)
        .ok_or("missing class name")?
        .replace('/', ".");
    let name = method
        .get("name")
        .and_then(serde_json::Value::as_str)
        .ok_or("missing method name")?;
    Ok(format!("{class}.{name}("))
}
