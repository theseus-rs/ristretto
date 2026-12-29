//! CLI integration tests and `OpenJDK` differential parity tests for `ristretto_jfr`.

use ristretto_jfr::cli::{EXIT_ERROR, EXIT_SUCCESS, run};
#[cfg(not(target_family = "wasm"))]
use ristretto_test_util::jdk::tool_path;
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

/// Locates an installed `OpenJDK` 25 home containing both `bin/java` and `bin/jfr`, if present.
#[cfg(not(target_family = "wasm"))]
fn find_openjdk_home() -> Option<PathBuf> {
    ristretto_test_util::jdk::find_openjdk_25_home(&["java", "jfr"], &[])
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
fn recording_commands_explain_invalid_arguments_before_opening_files() {
    let cases: &[(&[&str], &str)] = &[
        (
            &["print", "--json", "--exact"],
            "--exact cannot be combined",
        ),
        (&["print", "--json", "--xml"], "only one output format"),
        (&["print", "--stack-depth=-1"], "invalid --stack-depth"),
        (
            &["print", "first.jfr", "second.jfr"],
            "unexpected argument 'second.jfr'",
        ),
        (
            &["metadata", "--categories"],
            "missing value for option '--categories'",
        ),
        (
            &["metadata", "a.jfr", "b.jfr"],
            "unexpected argument 'b.jfr'",
        ),
        (
            &["summary", "a.jfr", "b.jfr"],
            "unexpected argument 'b.jfr'",
        ),
        (&["assemble", "repository"], "expected <repository> <file>"),
        (
            &["assemble", "repo", "a.jfr", "b.jfr"],
            "unexpected argument 'b.jfr'",
        ),
        (&["disassemble", "--max-chunks=one"], "invalid --max-chunks"),
        (
            &["disassemble", "--output", "dir"],
            "missing recording file",
        ),
        (
            &["disassemble", "a.jfr", "b.jfr"],
            "unexpected argument 'b.jfr'",
        ),
        (
            &["scrub", "--exclude-categories=Runtime"],
            "missing input file",
        ),
        (
            &[
                "scrub",
                "--include-threads",
                "worker",
                "a.jfr",
                "b.jfr",
                "c.jfr",
            ],
            "unexpected argument 'c.jfr'",
        ),
        (&["view", "--width=thin"], "invalid --width"),
        (&["view", "--cell-height=-2"], "invalid --cell-height"),
        (
            &["view", "--truncate=middle"],
            "expected 'beginning' or 'end'",
        ),
        (
            &["view", "--verbose", "--truncate=beginning", "types"],
            "expected <view> <file>",
        ),
        (
            &["view", "--truncate=end", "types", "a.jfr", "b.jfr"],
            "unexpected argument 'b.jfr'",
        ),
        (&["configure", "nonspecific"], "expected option=value"),
    ];
    for &(args, diagnostic) in cases {
        let (code, stdout, stderr) = run_in_process(args, "");
        assert_eq!(code, EXIT_ERROR, "{args:?}");
        assert!(stdout.is_empty(), "{args:?}: {stdout}");
        assert!(stderr.contains(diagnostic), "{args:?}: {stderr}");
    }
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

#[test]
fn configure_expands_empty_controls_and_updates_bound_settings() {
    let tmp = create_tempdir().expect("tempdir");
    let input = tmp.path().join("controls.jfc");
    let output = tmp.path().join("capture.jfc");
    std::fs::write(
        &input,
        r#"<configuration version="2.0" label="Latency">
        <event name="jdk.ThreadSleep">
            <setting name="enabled" control="capture"/>
            <setting name="threshold" control="latency"/>
        </event>
        <control>
            <flag name="capture" label="Capture"/>
            <text name="latency" label="Latency" contentType="timespan"
                  minimum="0 s" description="Minimum length"/>
        </control>
    </configuration>"#,
    )
    .expect("write configuration");
    let (status, _, error) = run_in_process(
        &[
            "configure",
            "--input",
            input.to_str().expect("UTF-8 path"),
            "capture=true",
            "latency=25ms",
            "--output",
            output.to_str().expect("UTF-8 path"),
        ],
        "",
    );
    assert_eq!(status, EXIT_SUCCESS, "{error}");
    let xml = std::fs::read_to_string(output).expect("read configured file");
    let config = ristretto_jfr::Configuration::parse_xml(&xml).expect("parse configured output");
    let settings = &config
        .events
        .get("jdk.ThreadSleep")
        .expect("sleep event")
        .settings;
    for (setting, control, value) in [
        ("enabled", "capture", "true"),
        ("threshold", "latency", "25 ms"),
    ] {
        let actual = settings.get(setting).expect("bound setting");
        assert_eq!(actual.control.as_deref(), Some(control));
        assert_eq!(actual.value, value);
    }
    for attribute in [
        r#"minimum="0 s""#,
        r#"description="Minimum length""#,
        r#"contentType="timespan""#,
    ] {
        assert!(xml.contains(attribute), "{xml}");
    }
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
    let opt = format!(
        "-XX:StartFlightRecording=filename={},dumponexit=true,settings=default",
        sample.display()
    );
    let output = Command::new(tool_path(&jdk, "java"))
        .arg(&opt)
        .arg("-version")
        .output()
        .expect("start OpenJDK flight recording");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        sample.is_file(),
        "OpenJDK did not write {}",
        sample.display()
    );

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

    for args in [
        vec!["assemble", "dis", "reassembled.jfr"],
        vec![
            "disassemble",
            "--output",
            "dis",
            "--max-chunks",
            "1",
            "two.jfr",
        ],
    ] {
        let oracle = Command::new(&jdk_jfr)
            .args(&args)
            .current_dir(tmp.path())
            .output()
            .expect("JDK collision");
        let actual = Command::new(jfr_bin)
            .args(&args)
            .current_dir(tmp.path())
            .output()
            .expect("Ristretto collision");
        assert_eq!(oracle.status.code(), Some(1));
        assert_eq!(actual.status.code(), oracle.status.code());
        assert_eq!(
            String::from_utf8_lossy(&actual.stderr).trim_end(),
            String::from_utf8_lossy(&oracle.stderr).trim_end()
        );
    }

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
fn test_views_group_recorded_runtime_events() {
    use ristretto_jfr::{Recording, ViewOptions, render_view};

    let Some(jdk) = find_openjdk_home() else {
        return;
    };
    let dir = TempDir::new().expect("temporary recording directory");
    let source = dir.path().join("ViewEvents.java");
    std::fs::write(&source, include_str!("../fixtures/ViewEvents.java"))
        .expect("write recording program");

    let output = Command::new(tool_path(&jdk, "java"))
        .args([
            "-Dristretto.view.profile=fixture",
            "-XX:-UsePerfData",
            "-XX:+UseSerialGC",
            "-XX:+TieredCompilation",
            "-XX:+UseTLAB",
            "-XX:MinTLABSize=4096",
            "-Xms32m",
            "-Xmx64m",
        ])
        .arg(&source)
        .current_dir(dir.path())
        .output()
        .expect("record OpenJDK events");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    check_scrubbed_notes(&jdk, dir.path()).expect("compare scrubbed recordings");
    let bytes = std::fs::read(dir.path().join("views.jfr")).expect("read recording");
    let recording = Recording::from_bytes(&bytes).expect("parse recorded events");
    let options = ViewOptions {
        width: Some(240),
        ..ViewOptions::default()
    };
    let reference = String::from_utf8(output.stdout).expect("recording program output");
    let allocated = reference
        .lines()
        .find_map(|line| line.strip_prefix("allocated="))
        .expect("allocation size measured by OpenJDK");
    for (name, group) in [
        ("allocation-by-class", "ViewEvents$AllocationSlot[]"),
        ("allocation-by-site", "ViewEvents.recordAllocations()"),
        ("allocation-by-thread", "view-allocator"),
    ] {
        let view = render_view(&recording, name, &options).expect("allocation view");
        let row = view
            .lines()
            .find_map(|line| line.strip_prefix(group))
            .expect(group);
        assert!(row.trim_start().starts_with(allocated), "{name}: {row}");
    }
    check_recorded_vm_and_latencies(&recording, &options, &reference)
        .expect("recorded durations and VM information");
    check_runtime_views(&recording, &options, &jdk, &dir.path().join("views.jfr"))
        .expect("recorded runtime views");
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
    reason = "compares the retained events against OpenJDK"
)]
fn check_scrubbed_notes(jdk: &Path, dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let notes = |file: &Path| -> Result<Vec<i64>, Box<dyn std::error::Error>> {
        let recording = ristretto_jfr::Recording::open(file)?;
        let mut sequences: Vec<i64> = recording
            .events()?
            .iter()
            .filter(|event| event.type_name == "ristretto.ReportNote")
            .map(|event| event.get_i64("sequence").ok_or("missing note sequence"))
            .collect::<Result<_, _>>()?;
        sequences.sort_unstable();
        Ok(sequences)
    };
    let input = dir.join("views.jfr");
    assert_eq!(notes(&input)?, [1, 2]);
    let cases: [([&str; 4], &[i64]); 3] = [
        (
            [
                "--include-categories",
                "Fixture",
                "--exclude-threads",
                "main",
            ],
            &[2],
        ),
        (
            [
                "--exclude-categories",
                "Fixture",
                "--include-threads",
                "main",
            ],
            &[],
        ),
        (
            [
                "--include-threads",
                "main",
                "--include-events",
                "ristretto.ReportNote",
            ],
            &[1],
        ),
    ];
    for (index, (arguments, expected)) in cases.into_iter().enumerate() {
        for (name, tool) in [
            ("jdk", tool_path(jdk, "jfr")),
            ("ristretto", PathBuf::from(env!("CARGO_BIN_EXE_jfr"))),
        ] {
            let out = dir.join(format!("{name}-{index}.jfr"));
            let result = Command::new(tool)
                .arg("scrub")
                .args(arguments)
                .arg(&input)
                .arg(&out)
                .output()?;
            assert!(
                result.status.success(),
                "{name}: {}",
                String::from_utf8_lossy(&result.stderr)
            );
            assert_eq!(notes(&out)?, expected, "{name} {arguments:?}");
        }
    }
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[expect(
    clippy::panic_in_result_fn,
    reason = "asserts OpenJDK recording values"
)]
fn check_recorded_vm_and_latencies(
    recording: &ristretto_jfr::Recording,
    options: &ristretto_jfr::ViewOptions,
    reference: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let expected = |name| {
        reference
            .lines()
            .find_map(|line| line.strip_prefix(name))
            .ok_or("missing reference value")
    };
    let vm = ristretto_jfr::render_view(recording, "jvm-information", options)?;
    let pid = format!("PID: {}", expected("vm-pid=")?);
    assert!(vm.lines().any(|line| line.trim() == pid), "{vm}");
    assert!(vm.contains("-Dristretto.view.profile=fixture"), "{vm}");
    let view = ristretto_jfr::render_view(recording, "latencies-by-type", options)?;
    let row = view
        .lines()
        .find_map(|line| line.strip_prefix("Report Delay"))
        .ok_or("missing timed custom event")?;
    let mut durations = Vec::new();
    for nanos in expected("delay-nanos=")?.split_whitespace() {
        durations.push(ristretto_jfr::format::format_duration_text(
            nanos.parse()?,
            false,
        ));
    }
    let fields = row.split_whitespace().collect::<Vec<_>>().join(" ");
    assert_eq!(fields, format!("2 {}", durations.join(" ")));
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[expect(
    clippy::panic_in_result_fn,
    reason = "asserts the contents of the recorded views"
)]
fn check_runtime_views(
    recording: &ristretto_jfr::Recording,
    options: &ristretto_jfr::ViewOptions,
    jdk: &Path,
    recording_path: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let view = |name| ristretto_jfr::render_view(recording, name, options);
    for (name, group) in [
        ("contention-by-class", "ViewEvents$ContendedLock"),
        ("contention-by-thread", "view-contender"),
        ("contention-by-site", "ViewEvents.lambda$recordContention$"),
    ] {
        let oracle = Command::new(tool_path(jdk, "jfr"))
            .args(["view", "--width", "240", name])
            .arg(recording_path)
            .output()?;
        assert!(
            oracle.status.success(),
            "{}",
            String::from_utf8_lossy(&oracle.stderr)
        );
        let count = |output: &str| {
            output
                .lines()
                .find(|line| line.trim_start().starts_with(group))
                // The method label may contain spaces between parameter types.
                .and_then(|row| {
                    row.split_whitespace()
                        .find_map(|field| field.parse::<usize>().ok())
                })
                .ok_or_else(|| format!("missing count for {group} in {name}: {output}"))
        };
        let expected = count(&String::from_utf8_lossy(&oracle.stdout))?;
        assert!(expected > 0, "no recorded contention for {group}");
        assert_eq!(count(&view(name)?)?, expected, "{name}: {group}");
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
    let gc = view("gc")?;
    assert!(
        gc.lines()
            .any(|line| line.contains("SerialOld") && line.contains("System.gc()")),
        "{gc}"
    );
    assert!(view("gc-configuration")?.contains("Old Garbage Collector: SerialOld"));
    assert!(view("compiler-configuration")?.contains("Tiered Compilation: true"));
    let tlabs = view("tlabs")?;
    assert!(
        tlabs.contains("TLABs Used: true") && tlabs.contains("Minimum TLAB Size: 4.0 kB"),
        "{tlabs}"
    );
    assert!(view("heap-configuration")?.contains("Maximum Heap Size: 64.0 MB"));
    let reads = view("file-reads-by-path")?;
    assert!(
        reads
            .lines()
            .any(|line| line.contains("view-payload.bin") && line.contains("48 bytes")),
        "{reads}"
    );
    for (name, bytes) in [
        ("socket-reads-by-host", "24"),
        ("socket-writes-by-host", "36"),
    ] {
        let sockets = view(name)?;
        let row = sockets
            .lines()
            .find(|line| line.starts_with("view-loopback"))
            .ok_or_else(|| format!("missing loopback host in {name}"))?;
        assert!(
            row.split_whitespace().skip(2).take(2).eq([bytes, "bytes"]),
            "{row}"
        );
    }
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

#[cfg(not(target_family = "wasm"))]
#[test]
fn printed_event_units_and_encodings_match_openjdk() {
    let Some(jdk) = find_openjdk_home() else {
        return;
    };
    let dir = TempDir::new().expect("recording directory");
    let source = dir.path().join("Units.java");
    std::fs::write(&source, include_str!("../fixtures/Units.java"))
        .expect("write recording program");
    let recording = dir.path().join("units.jfr");
    let output = Command::new(tool_path(&jdk, "java"))
        .arg(&source)
        .arg(&recording)
        .output()
        .expect("record events");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    for mode in [None, Some("--exact"), Some("--json"), Some("--xml")] {
        let mut args = vec!["print"];
        args.extend(mode);
        args.extend([
            "--events",
            "test.Units",
            recording.to_str().expect("recording path"),
        ]);
        let reference = Command::new(tool_path(&jdk, "jfr"))
            .arg("-J-Dstdout.encoding=UTF-8")
            .args(&args)
            .output()
            .expect("OpenJDK jfr print");
        assert!(
            reference.status.success(),
            "{}",
            String::from_utf8_lossy(&reference.stderr)
        );
        let (code, output, err) = run_in_process(&args, "");
        assert_eq!(code, EXIT_SUCCESS, "{err}");
        let expected = String::from_utf8(reference.stdout).expect("OpenJDK output");
        if mode == Some("--json") {
            let parse = |s: &str| serde_json::from_str::<serde_json::Value>(s).expect("valid JSON");
            assert_eq!(parse(&output), parse(&expected));
        } else {
            assert_eq!(
                output.lines().collect::<Vec<_>>(),
                expected.lines().collect::<Vec<_>>(),
                "{mode:?}"
            );
        }
    }

    let args = [
        "view",
        "--width",
        "420",
        "test.Units",
        recording.to_str().expect("recording path"),
    ];
    let reference = Command::new(tool_path(&jdk, "jfr"))
        .arg("-J-Dstdout.encoding=UTF-8")
        .args(args)
        .output()
        .expect("OpenJDK jfr view");
    assert!(
        reference.status.success(),
        "{}",
        String::from_utf8_lossy(&reference.stderr)
    );
    let expected = String::from_utf8(reference.stdout).expect("reference table");
    let (code, actual, errors) = run_in_process(&args, "");
    assert_eq!(code, EXIT_SUCCESS, "{errors}");
    let expected = event_table_cells(&expected);
    assert_eq!(expected.len(), 7, "header and six events");
    assert_eq!(event_table_cells(&actual), expected);
}

#[cfg(not(target_family = "wasm"))]
fn event_table_cells(output: &str) -> Vec<Vec<&str>> {
    output
        .lines()
        .skip_while(|line| !line.trim_start().starts_with("Start Time"))
        .filter(|line| !line.trim().is_empty() && !line.starts_with('-'))
        .map(|line| line.split_whitespace().collect())
        .collect()
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn configure_merges_disjoint_inputs_and_rejects_ambiguous_controls() {
    let Some(jdk) = find_openjdk_home() else {
        return;
    };
    let dir = TempDir::new().expect("temporary configuration directory");
    let inputs = dir.path().join("controls.jfc");
    std::fs::write(&inputs, include_str!("../fixtures/Controls.jfc")).expect("control input");
    std::fs::write(
        dir.path().join("events.jfc"),
        r#"<configuration version="2.0" label="Events">
        <event name="jdk.ThreadEnd"><setting name="enabled">false</setting></event>
        </configuration>"#,
    )
    .expect("second input");
    for (args, enabled) in [
        (["enable=true", "mode=on", "override=false"], true),
        (["enable=true", "mode=off", "override=true"], true),
        (["enable=false", "mode=on", "override=true"], false),
    ] {
        for (tool, file) in [
            (tool_path(&jdk, "jfr"), "reference.jfc"),
            (PathBuf::from(env!("CARGO_BIN_EXE_jfr")), "actual.jfc"),
        ] {
            let output = Command::new(tool)
                .current_dir(dir.path())
                .args(["configure", "--input", "controls.jfc,events.jfc"])
                .args(args)
                .args([
                    "sampling-period=8us",
                    "jdk.ThreadEnd#enabled=true",
                    "--output",
                    file,
                ])
                .output()
                .expect("configure");
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let config = ristretto_jfr::Configuration::from_file(dir.path().join(file))
                .expect("configuration output");
            let setting = |event: &str, name: &str| {
                config
                    .events
                    .get(event)
                    .and_then(|event| event.settings.get(name))
                    .map(|value| value.value.as_str())
            };
            assert_eq!(
                setting("jdk.ExecutionSample", "enabled"),
                Some(if enabled { "true" } else { "false" })
            );
            assert_eq!(setting("jdk.ExecutionSample", "period"), Some("8 us"));
            assert_eq!(setting("jdk.ThreadEnd", "enabled"), Some("true"));
        }
    }
    for tool in [
        tool_path(&jdk, "jfr"),
        PathBuf::from(env!("CARGO_BIN_EXE_jfr")),
    ] {
        let output = Command::new(tool)
            .current_dir(dir.path())
            .args([
                "configure",
                "--input",
                "controls.jfc,controls.jfc",
                "--output",
                "ambiguous.jfc",
            ])
            .output()
            .expect("conflicting inputs");
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("multiple files"));
        assert!(!dir.path().join("ambiguous.jfc").exists());
    }
}

fn build_minimal_cli_chunk(start_nanos: i64) -> Vec<u8> {
    use ristretto_jfr::leb128::{write_i64, write_sized_record, write_string};
    use ristretto_jfr::{
        CHUNK_HEADER_SIZE, ChunkHeader, FEATURE_COMPRESSED_INTEGERS, FEATURE_FINAL_CHUNK,
        FILE_STATE_COMPLETE, Metadata,
    };

    let metadata = Metadata::built_in_default();
    let meta_payload = metadata.to_binary(true);
    let mut meta_body = Vec::new();
    write_i64(&mut meta_body, 0, true);
    write_i64(&mut meta_body, 0, true);
    write_i64(&mut meta_body, 0, true);
    write_i64(&mut meta_body, 0, true);
    meta_body.extend_from_slice(&meta_payload);
    let mut meta_rec = Vec::new();
    write_sized_record(&mut meta_rec, &meta_body, true);

    let os_id = metadata
        .get_by_name("jdk.OSInformation")
        .map_or(103, |td| td.id);
    let mut os_body = Vec::new();
    write_i64(&mut os_body, os_id, true);
    write_i64(&mut os_body, 1_000, true);
    write_string(&mut os_body, Some("Linux 6.0"), true);
    let mut os_rec = Vec::new();
    write_sized_record(&mut os_rec, &os_body, true);

    let jvm_id = metadata
        .get_by_name("jdk.JVMInformation")
        .map_or(102, |td| td.id);
    let mut jvm_body = Vec::new();
    write_i64(&mut jvm_body, jvm_id, true);
    write_i64(&mut jvm_body, 2_000, true);
    write_string(&mut jvm_body, Some("Ristretto"), true);
    write_string(&mut jvm_body, Some("25"), true);
    write_string(&mut jvm_body, Some("-Xmx1g"), true);
    write_string(&mut jvm_body, Some(""), true);
    write_string(&mut jvm_body, Some("App"), true);
    write_i64(&mut jvm_body, 1_700_000_000_000, true);
    write_i64(&mut jvm_body, 42, true);
    let mut jvm_rec = Vec::new();
    write_sized_record(&mut jvm_rec, &jvm_body, true);

    let mut chunk = vec![0u8; CHUNK_HEADER_SIZE];
    let meta_offset = chunk.len() as u64;
    chunk.extend_from_slice(&meta_rec);
    chunk.extend_from_slice(&os_rec);
    chunk.extend_from_slice(&jvm_rec);

    let header = ChunkHeader {
        major_version: 2,
        minor_version: 1,
        chunk_size: chunk.len() as u64,
        constant_pool_offset: 0,
        metadata_offset: meta_offset,
        start_nanos,
        duration_nanos: 1_000_000_000,
        start_ticks: 0,
        ticks_per_second: 1_000_000_000,
        file_state: FILE_STATE_COMPLETE,
        features: FEATURE_COMPRESSED_INTEGERS | FEATURE_FINAL_CHUNK,
    };
    if let Some(slot) = chunk.get_mut(..CHUNK_HEADER_SIZE) {
        slot.copy_from_slice(&header.encode());
    }
    chunk
}

#[test]
fn test_cli_in_process_recording_commands_and_errors() {
    let tmp = create_tempdir().expect("tempdir");
    let c1 = build_minimal_cli_chunk(1_700_000_000_000_000_000);
    let c2 = build_minimal_cli_chunk(1_700_000_005_000_000_000);
    let single_path = tmp.path().join("single.jfr");
    std::fs::write(&single_path, &c1).expect("write single");
    let single = single_path.to_str().expect("utf8");

    // help: bare `help` and unknown topic
    let (code, out, err) = run_in_process(&["help"], "");
    assert_eq!(code, EXIT_SUCCESS, "{err}");
    assert!(out.contains("Commands:"));
    let (code, _, err) = run_in_process(&["help", "no-such-cmd"], "");
    assert_eq!(code, EXIT_ERROR);
    assert!(err.contains("unknown command 'no-such-cmd'"));

    // print: all format flags, --categories, --events, --stack-depth, --unknown, missing file
    let (code, out, err) = run_in_process(&["print", "--categories", "JVM", single], "");
    assert_eq!(code, EXIT_SUCCESS, "{err}");
    assert!(out.contains("jdk.JVMInformation"));
    let (code, _, err) = run_in_process(
        &[
            "print",
            "--exact",
            "--events",
            "jdk.JVMInformation",
            "--stack-depth",
            "2",
            single,
        ],
        "",
    );
    assert_eq!(code, EXIT_SUCCESS, "{err}");
    let (code, _, err) = run_in_process(&["print", "--json", single], "");
    assert_eq!(code, EXIT_SUCCESS, "{err}");
    let (code, _, err) = run_in_process(&["print", "--xml", single], "");
    assert_eq!(code, EXIT_SUCCESS, "{err}");
    let (code, _, err) = run_in_process(&["print", "--bogus", single], "");
    assert_eq!(code, EXIT_ERROR);
    assert!(err.contains("unknown option '--bogus'"));
    let (code, _, err) = run_in_process(&["print", "--json"], "");
    assert_eq!(code, EXIT_ERROR);
    assert!(err.contains("missing file"));

    // summary & metadata in-process
    let (code, out, err) = run_in_process(&["summary", single], "");
    assert_eq!(code, EXIT_SUCCESS, "{err}");
    assert!(out.contains("Version: 2.1"));
    assert!(out.contains("jdk.JVMInformation"));

    let (code, out, err) = run_in_process(&["metadata"], "");
    assert_eq!(code, EXIT_SUCCESS, "{err}");
    assert!(out.contains("class JVMInformation"));
    let (code, out, err) = run_in_process(&["metadata", "--categories", "OS", single], "");
    assert_eq!(code, EXIT_SUCCESS, "{err}");
    assert!(out.contains("class OSInformation"));
    let (code, _, err) = run_in_process(&["metadata", "--bogus"], "");
    assert_eq!(code, EXIT_ERROR);
    assert!(err.contains("unknown option '--bogus'"));

    // view in-process (all options + unknown option)
    let (code, _, err) = run_in_process(
        &[
            "view",
            "--verbose",
            "--width",
            "80",
            "--cell-height",
            "2",
            "--truncate",
            "beginning",
            "types",
            single,
        ],
        "",
    );
    assert_eq!(code, EXIT_SUCCESS, "{err}");
    let (code, _, err) = run_in_process(&["view", "--bogus", "types", single], "");
    assert_eq!(code, EXIT_ERROR);
    assert!(err.contains("unknown option '--bogus'"));

    // assemble: success and error in-process
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).expect("repo dir");
    std::fs::write(repo.join("chunk1.jfr"), &c1).expect("chunk1");
    std::fs::write(repo.join("chunk2.jfr"), &c2).expect("chunk2");
    let assembled = tmp.path().join("assembled.jfr");
    let (code, out, err) = run_in_process(
        &[
            "assemble",
            repo.to_str().expect("utf8"),
            assembled.to_str().expect("utf8"),
        ],
        "",
    );
    assert_eq!(code, EXIT_SUCCESS, "{err}");
    assert!(out.contains("Assembling files..."));
    assert!(out.contains("Finished."));
    let missing_repo = tmp.path().join("missing_repo");
    let (code, _, err) = run_in_process(
        &[
            "assemble",
            missing_repo.to_str().expect("utf8"),
            assembled.to_str().expect("utf8"),
        ],
        "",
    );
    assert_eq!(code, EXIT_ERROR);
    assert!(err.contains("jfr assemble:"));
}

#[test]
fn test_cli_in_process_disassemble_scrub_and_configure() {
    let tmp = create_tempdir().expect("tempdir");
    let c1 = build_minimal_cli_chunk(1_700_000_000_000_000_000);
    let c2 = build_minimal_cli_chunk(1_700_000_005_000_000_000);
    let single_path = tmp.path().join("single.jfr");
    let multi_path = tmp.path().join("multi.jfr");
    std::fs::write(&single_path, &c1).expect("write single");
    std::fs::write(&multi_path, [c1.as_slice(), c2.as_slice()].concat()).expect("write multi");
    let single = single_path.to_str().expect("utf8");
    let multi = multi_path.to_str().expect("utf8");

    // disassemble: --max-chunks, --max-size, --unknown, and error in-process
    let dis_chunks_dir = tmp.path().join("dis_chunks");
    let (code, out, err) = run_in_process(
        &[
            "disassemble",
            "--output",
            dis_chunks_dir.to_str().expect("utf8"),
            "--max-chunks",
            "1",
            multi,
        ],
        "",
    );
    assert_eq!(code, EXIT_SUCCESS, "{err}");
    assert!(out.contains("File consists of 2 chunks"));
    assert!(out.contains("Writing "));

    let dis_size_dir = tmp.path().join("dis_size");
    let (code, out, err) = run_in_process(
        &[
            "disassemble",
            "--output",
            dis_size_dir.to_str().expect("utf8"),
            "--max-size",
            "100",
            multi,
        ],
        "",
    );
    assert_eq!(code, EXIT_SUCCESS, "{err}");
    assert!(out.contains("split into 2 files"));

    let (code, _, err) = run_in_process(&["disassemble", "--bogus", multi], "");
    assert_eq!(code, EXIT_ERROR);
    assert!(err.contains("unknown option '--bogus'"));
    let (code, _, err) = run_in_process(
        &[
            "disassemble",
            "--output",
            dis_size_dir.to_str().expect("utf8"),
            "--max-chunks",
            "5",
            single,
        ],
        "",
    );
    assert_eq!(code, EXIT_ERROR);
    assert!(err.contains("jfr disassemble:"));

    // scrub: all 6 filter flags, explicit output, default output, and unknown option in-process
    let scrubbed = tmp.path().join("scrubbed.jfr");
    let (code, out, err) = run_in_process(
        &[
            "scrub",
            "--include-events",
            "jdk.*",
            "--exclude-events",
            "jdk.OSInformation",
            "--include-categories",
            "JVM,OS",
            "--exclude-categories",
            "Flight Recorder",
            "--exclude-threads",
            "ignored",
            single,
            scrubbed.to_str().expect("utf8"),
        ],
        "",
    );
    assert_eq!(code, EXIT_SUCCESS, "{err}");
    assert!(out.contains("Scrubbed recording file written to:"));
    assert!(out.contains("jdk.OSInformation 1/1"));

    let (code, _, err) = run_in_process(&["scrub", "--include-threads", "worker", single], "");
    assert_eq!(code, EXIT_SUCCESS, "{err}");
    assert!(tmp.path().join("single-scrubbed.jfr").exists());

    let (code, _, err) = run_in_process(&["scrub", "--bogus", single], "");
    assert_eq!(code, EXIT_ERROR);
    assert!(err.contains("unknown option '--bogus'"));
}

#[test]
fn test_cli_in_process_configure_variants_and_interactive() {
    let tmp = create_tempdir().expect("tempdir");

    let (code, _, err) = run_in_process(&["configure", "--bogus"], "");
    assert_eq!(code, EXIT_ERROR);
    assert!(err.contains("unknown option '--bogus'"));

    let cfg_default = tmp.path().join("cfg_default.jfc");
    let (code, out, err) = run_in_process(
        &[
            "configure",
            "--verbose",
            "--output",
            cfg_default.to_str().expect("utf8"),
            "jdk.ThreadStart#enabled=false",
            "gc=high",
        ],
        "",
    );
    assert_eq!(code, EXIT_SUCCESS, "{err}");
    assert!(out.contains("jdk.ThreadStart#enabled = true -> false"));
    assert!(out.contains("jdk.GCPhaseParallel#enabled = false -> true"));

    let cfg_quiet = tmp.path().join("cfg_quiet.jfc");
    let (code, _, err) = run_in_process(
        &[
            "configure",
            "--input",
            "default,none",
            "--output",
            cfg_quiet.to_str().expect("utf8"),
            "jdk.ThreadStart#enabled=false",
        ],
        "",
    );
    assert_eq!(code, EXIT_SUCCESS, "{err}");

    let cfg_profile = tmp.path().join("cfg_profile.jfc");
    let (code, _, err) = run_in_process(
        &[
            "configure",
            "--input",
            "profile",
            "--output",
            cfg_profile.to_str().expect("utf8"),
        ],
        "",
    );
    assert_eq!(code, EXIT_SUCCESS, "{err}");

    let (code, _, err) = run_in_process(
        &[
            "configure",
            "--input",
            "definitely_missing.jfc",
            "--output",
            cfg_profile.to_str().expect("utf8"),
        ],
        "",
    );
    assert_eq!(code, EXIT_ERROR);
    assert!(err.contains("could not find input configuration file"));

    let interactive_in = tmp.path().join("interactive_in.jfc");
    let interactive_out = tmp.path().join("interactive_out.jfc");
    std::fs::write(
        &interactive_in,
        r#"<configuration version="2.0" label="Interactive">
  <event name="jdk.ThreadSleep">
    <setting name="enabled" control="capture">false</setting>
    <setting name="threshold" control="latency">20 ms</setting>
  </event>
  <control>
    <flag name="capture" label="Capture">false</flag>
    <text name="latency" label="Latency" contentType="timespan">20 ms</text>
  </control>
</configuration>"#,
    )
    .expect("write interactive jfc");
    let (code, out, err) = run_in_process(
        &[
            "configure",
            "--interactive",
            "--input",
            interactive_in.to_str().expect("utf8"),
            "--output",
            interactive_out.to_str().expect("utf8"),
        ],
        "true\n5ms\n",
    );
    assert_eq!(code, EXIT_SUCCESS, "{err}");
    assert!(out.contains("Capture (true/false) [false]: "));
    assert!(out.contains("Latency [20 ms]: "));
    let updated = ristretto_jfr::Configuration::from_file(&interactive_out).expect("parse updated");
    let sleep_ev = updated.events.get("jdk.ThreadSleep").expect("ThreadSleep");
    assert_eq!(
        sleep_ev.settings.get("enabled").map(|s| s.value.as_str()),
        Some("true")
    );
    assert_eq!(
        sleep_ev.settings.get("threshold").map(|s| s.value.as_str()),
        Some("5 ms")
    );
}
