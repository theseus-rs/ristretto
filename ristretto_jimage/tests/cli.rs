//! Integration tests for the `ristretto_jimage` library, writer, `OpenJDK`-compatible `jimage`
//! CLI, and differential parity checks against local `OpenJDK` 25 `jimage` / `jlink` when
//! installed.

#![cfg(feature = "cli")]

use ristretto_jimage::cli::{EXIT_ABNORMAL, EXIT_CMDERR, EXIT_ERROR, EXIT_OK, run};
use ristretto_jimage::{
    Compression, Endian, Error, Image, ImageWriter, IncludeFilter, ResourceEntry,
};
#[cfg(not(target_family = "wasm"))]
use ristretto_test_util::jdk::tool_path;
use std::fs;
use std::io::Write;
#[cfg(not(target_family = "wasm"))]
use std::process::Command;

fn run_cli(args: &[&str]) -> (u8, String, String) {
    let owned: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let code = run(&owned, &mut stdout, &mut stderr);
    (
        code,
        String::from_utf8_lossy(&stdout).into_owned(),
        String::from_utf8_lossy(&stderr).into_owned(),
    )
}

fn create_tempdir() -> std::io::Result<tempfile::TempDir> {
    #[cfg(target_family = "wasm")]
    {
        tempfile::tempdir_in("/tmp")
    }
    #[cfg(not(target_family = "wasm"))]
    {
        tempfile::tempdir()
    }
}

struct FailingWriter;

impl Write for FailingWriter {
    fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
        Err(std::io::Error::other("simulated write failure"))
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct FailAfterNLines {
    lines_left: usize,
}

impl Write for FailAfterNLines {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.lines_left == 0 {
            return Err(std::io::Error::other("simulated delayed write failure"));
        }
        for &b in buf {
            if b == b'\n' {
                self.lines_left = self.lines_left.saturating_sub(1);
            }
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn build_corrupt_attr_jimage() -> Vec<u8> {
    let mut raw = Vec::new();
    raw.extend_from_slice(&[0xDA, 0xDA, 0xFE, 0xCA]); // LE magic
    raw.extend_from_slice(&0x0001_0000u32.to_le_bytes()); // version 1.0
    raw.extend_from_slice(&0u32.to_le_bytes()); // flags
    raw.extend_from_slice(&1u32.to_le_bytes()); // resource_count
    raw.extend_from_slice(&1u32.to_le_bytes()); // table_length
    raw.extend_from_slice(&4u32.to_le_bytes()); // locations_size
    raw.extend_from_slice(&4u32.to_le_bytes()); // strings_size
    raw.extend_from_slice(&(-1i32).to_le_bytes()); // redirect[0]
    raw.extend_from_slice(&1u32.to_le_bytes()); // offsets[0] = 1
    raw.extend_from_slice(&[0, 9 << 3, 0, 0]); // invalid attribute type 9 at offset 1
    raw.extend_from_slice(&[0, 0, 0, 0]); // strings
    raw
}

fn build_traversal_jimage() -> Vec<u8> {
    let strings = b"\0evil\0../escape\0pwn\0txt\0".to_vec();
    let payload = b"escaped".to_vec();
    let mut attr_data = vec![0u8];
    for (kind, val) in [(1u8, 1u8), (2, 6), (3, 16), (4, 20), (7, 7)] {
        attr_data.push(kind << 3);
        attr_data.push(val);
    }
    attr_data.push(0);

    let mut raw = Vec::new();
    raw.extend_from_slice(&[0xDA, 0xDA, 0xFE, 0xCA]);
    raw.extend_from_slice(&0x0001_0000u32.to_le_bytes());
    raw.extend_from_slice(&0u32.to_le_bytes());
    raw.extend_from_slice(&1u32.to_le_bytes());
    raw.extend_from_slice(&1u32.to_le_bytes());
    let attr_len = u32::try_from(attr_data.len()).unwrap_or(0);
    let strings_len = u32::try_from(strings.len()).unwrap_or(0);
    raw.extend_from_slice(&attr_len.to_le_bytes());
    raw.extend_from_slice(&strings_len.to_le_bytes());
    raw.extend_from_slice(&(-1i32).to_le_bytes());
    raw.extend_from_slice(&1u32.to_le_bytes());
    raw.extend_from_slice(&attr_data);
    raw.extend_from_slice(&strings);
    raw.extend_from_slice(&payload);
    raw
}

#[test]
fn cli_write_failures_and_corrupt_image_error_paths() {
    let dir = create_tempdir().unwrap();

    // Valid image with a corrupt .class entry
    let valid_path = dir.path().join("valid.modules");
    let mut writer = ImageWriter::new();
    writer
        .add_resource("/demo.app/Bad.class", b"not bytecode".to_vec())
        .unwrap();
    writer.write_to_file(&valid_path).unwrap();
    let valid_str = valid_path.to_str().unwrap();

    // Unsupported version image (valid magic, non-InvalidMagicBytes error)
    let bad_ver_path = dir.path().join("bad_ver.modules");
    let mut bad_ver = vec![0xDA, 0xDA, 0xFE, 0xCA];
    bad_ver.extend_from_slice(&0x0002_0000u32.to_le_bytes());
    bad_ver.extend_from_slice(&[0u8; 20]);
    fs::write(&bad_ver_path, &bad_ver).unwrap();
    let (code, out, _) = run_cli(&["info", bad_ver_path.to_str().unwrap()]);
    assert_eq!(EXIT_CMDERR, code);
    assert!(out.contains("Unable to open"));
    assert!(out.contains("Version not supported"));

    // Corrupt attribute image triggers error arms in list, extract, verify
    let corrupt_attr_path = dir.path().join("corrupt_attr.modules");
    fs::write(&corrupt_attr_path, build_corrupt_attr_jimage()).unwrap();
    let corrupt_str = corrupt_attr_path.to_str().unwrap();
    let extract_dir = dir.path().join("out");
    for args in [
        &["list", corrupt_str][..],
        &["verify", corrupt_str][..],
        &[
            "extract",
            &format!("--dir={}", extract_dir.display()),
            corrupt_str,
        ][..],
    ] {
        let (code, out, _) = run_cli(args);
        assert_eq!(EXIT_CMDERR, code, "args={args:?}");
        assert!(out.contains("Unable to open"), "out={out}");
    }

    // Path traversal error path in CLI extract
    let traversal_path = dir.path().join("traversal.modules");
    fs::write(&traversal_path, build_traversal_jimage()).unwrap();
    let (code, out, _) = run_cli(&[
        "extract",
        &format!("--dir={}", extract_dir.display()),
        traversal_path.to_str().unwrap(),
    ]);
    assert_eq!(EXIT_CMDERR, code);
    assert!(out.contains("Path traversal detected"));

    // `--full-version --version` keeps full version, and `info --version <file>` runs both
    let (code, out, _) = run_cli(&["--full-version", "--version"]);
    assert_eq!(EXIT_OK, code);
    assert!(out.contains("ristretto"));

    let (code, out, _) = run_cli(&["info", "--version", valid_str]);
    assert_eq!(EXIT_OK, code);
    assert!(out.contains("25."));
    assert!(out.contains("Major Version:"));

    // FailingWriter across empty args, --help, info, list, verify, and report_bad_args
    for args in [
        &[][..],
        &["--help"][..],
        &["info", valid_str][..],
        &["list", valid_str][..],
        &["verify", valid_str][..],
        &["bogus"][..],
    ] {
        let owned: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
        let mut stderr = Vec::new();
        let code = run(&owned, &mut FailingWriter, &mut stderr);
        assert_eq!(EXIT_ABNORMAL, code, "args={args:?}");
        assert!(String::from_utf8_lossy(&stderr).contains("simulated write failure"));
    }

    // Delayed write failure: verify header succeeds, failure line fails
    let mut stderr = Vec::new();
    let code = run(
        &["verify".to_string(), valid_str.to_string()],
        &mut FailAfterNLines { lines_left: 1 },
        &mut stderr,
    );
    assert_eq!(EXIT_ABNORMAL, code);
    assert!(String::from_utf8_lossy(&stderr).contains("simulated delayed write failure"));

    // Delayed write failure: report_bad_args message succeeds, SHORT_USAGE write fails
    let mut stderr = Vec::new();
    let code = run(
        &["list".to_string(), "--bogus".to_string()],
        &mut FailAfterNLines { lines_left: 1 },
        &mut stderr,
    );
    assert_eq!(EXIT_ABNORMAL, code);
    assert!(String::from_utf8_lossy(&stderr).contains("simulated delayed write failure"));
}

#[test]
fn cli_help_and_version() {
    // No arguments -> short usage on stdout, exit 4
    let (code, out, err) = run_cli(&[]);
    assert_eq!(EXIT_ABNORMAL, code);
    assert!(out.contains("Usage: jimage <extract | info | list | verify>"));
    assert!(out.contains("use -h or --help for a list of possible options."));
    assert_eq!(err, "");

    // Help aliases -> stdout, exit 0
    for flag in ["--help", "-h", "-?"] {
        let (code, out, err) = run_cli(&[flag]);
        assert_eq!(EXIT_OK, code, "flag {flag}");
        assert!(out.contains("Possible options include:"));
        assert!(out.contains("--include <pattern-list>"));
        assert_eq!(err, "");
    }

    // Subcommand-specific help -> stdout, exit 0
    for (task, snippet) in [
        ("extract", "  extract  - Extract all jimage entries"),
        ("info", "  info     - Prints detailed information"),
        ("list", "  list     - Prints the names of all the entries"),
        (
            "verify",
            "  verify   - Reports errors on any .class entries",
        ),
    ] {
        let (code, out, err) = run_cli(&[task, "--help"]);
        assert_eq!(EXIT_OK, code, "task {task}");
        assert!(out.starts_with(snippet), "got: {out:?}");
        assert_eq!(err, "");
    }

    // Version flags -> stdout, exit 0
    let (code, out, err) = run_cli(&["--version"]);
    assert_eq!(EXIT_OK, code);
    assert!(out.trim().starts_with("25."));
    assert_eq!(err, "");

    let (code, out, err) = run_cli(&["--full-version"]);
    assert_eq!(EXIT_OK, code);
    assert!(out.contains("ristretto"));
    assert_eq!(err, "");

    // `-J<vm-option>` launcher flag stripped cleanly
    let (code, out, err) = run_cli(&["-J-Xmx128m", "--version"]);
    assert_eq!(EXIT_OK, code);
    assert!(out.trim().starts_with("25."));
    assert_eq!(err, "");

    // `--version` with task and no files exits 0
    let (code, out, _) = run_cli(&["list", "--version"]);
    assert_eq!(EXIT_OK, code);
    assert!(out.trim().starts_with("25."));

    // `--version` without task plus positional arg -> exit 2
    let (code, out, _) = run_cli(&["--version", "foo"]);
    assert_eq!(EXIT_CMDERR, code);
    assert!(
        out.contains("Error: task must be one of <extract | info | list | verify>: --version foo")
    );

    // Help takes precedence over --version
    let (code, out, _) = run_cli(&["--version", "--help"]);
    assert_eq!(EXIT_OK, code);
    assert!(out.contains("Possible options include:"));
}

#[test]
fn cli_errors_and_exit_codes() {
    // Unknown task -> exit 2
    let (code, out, _) = run_cli(&["bogus"]);
    assert_eq!(EXIT_CMDERR, code);
    assert!(
        out.contains("Error: task must be one of <extract | info | list | verify>: <unspecified>")
    );

    // Missing jimage -> exit 2
    let (code, out, _) = run_cli(&["info"]);
    assert_eq!(EXIT_CMDERR, code);
    assert!(out.contains("Error: no jimage provided"));

    // Nonexistent jimage -> exit 2
    let dir = create_tempdir().unwrap();
    let missing = dir.path().join("missing.modules");
    let argument = format!("{}/missing.modules", dir.path().display());
    let (code, out, _) = run_cli(&["info", &argument]);
    assert_eq!(EXIT_CMDERR, code);
    assert_eq!(
        out,
        format!("Error: not a jimage file: {}\n", missing.display())
    );

    // Directory passed as jimage -> exit 2
    let dir_str = dir.path().to_str().unwrap();
    let (code, out, _) = run_cli(&["info", dir_str]);
    assert_eq!(EXIT_CMDERR, code);
    assert!(out.contains(&format!("Error: not a jimage file: {dir_str}")));

    // Invalid magic jimage -> exit 2
    let bad_file = dir.path().join("bad.jimage");
    fs::write(&bad_file, [0u8; 32]).unwrap();
    let bad_str = bad_file.to_str().unwrap();
    let (code, out, _) = run_cli(&["info", bad_str]);
    assert_eq!(EXIT_CMDERR, code);
    assert!(out.contains(&format!(
        "Error: Unable to open {bad_str}: \"{bad_str}\" is not an image file"
    )));

    // Unknown option -> exit 2 + short usage
    let (code, out, _) = run_cli(&["list", "--bogus"]);
    assert_eq!(EXIT_CMDERR, code);
    assert!(out.contains("Error: unknown option: --bogus"));
    assert!(out.contains("use -h or --help for a list of possible options."));

    // Missing option value -> exit 2 + short usage
    for args in [
        &["extract", "--dir"][..],
        &["extract", "--dir="][..],
        &["list", "--include"][..],
        &["list", "--include="][..],
    ] {
        let (code, out, _) = run_cli(args);
        assert_eq!(EXIT_CMDERR, code, "args={args:?}");
        assert!(out.contains("Error: no value given for"));
        assert!(out.contains("use -h or --help for a list of possible options."));
    }

    // Ambiguous `--opt --val` without `=` -> exit 2
    let (code, out, _) = run_cli(&["extract", "--dir", "--foo"]);
    assert_eq!(EXIT_CMDERR, code);
    assert!(out.contains(
        "Error: value for option --dir starts with \"--\" should use --dir=<value> format"
    ));

    // Invalid `--include` pattern -> exit 2
    let (code, out, _) = run_cli(&["list", "--include=regex:[broken", bad_str]);
    assert_eq!(EXIT_CMDERR, code);
    assert!(out.contains("Error: Invalid pattern:"));

    // Failing stdout writer -> exit 4 + diagnostic on stderr
    let mut err_buf = Vec::new();
    let code = run(&["--version".to_string()], &mut FailingWriter, &mut err_buf);
    assert_eq!(EXIT_ABNORMAL, code);
    assert!(String::from_utf8_lossy(&err_buf).contains("simulated write failure"));
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end integration test covering writer, info, list, extract, verify, and argfiles"
)]
fn cli_writer_info_list_extract_verify_and_argfiles() {
    let dir = create_tempdir().unwrap();
    let min_bytes = include_bytes!("../../classes/Minimum.class");
    let simple_bytes = include_bytes!("../../classes/Simple.class");

    let image_path = dir.path().join("test.modules");
    let mut writer = ImageWriter::new()
        .endian(Endian::Little)
        .compression(Compression::ZIP_DEFAULT);
    writer
        .add_entry(
            ResourceEntry::new(
                "/demo.app/module-info.class",
                b"not-checked-by-verify".to_vec(),
            )
            .with_compression(Compression::None),
        )
        .unwrap();
    writer
        .add_resource("/demo.app/pkg/Minimum.class", min_bytes.to_vec())
        .unwrap();
    writer
        .add_resource("/demo.app/pkg/Simple.class", simple_bytes.to_vec())
        .unwrap();
    writer
        .add_resource("/demo.app/pkg/Corrupt.class", b"not a valid class".to_vec())
        .unwrap();
    writer
        .add_resource(
            "/demo.extra/data/hello.txt",
            b"Hello from compressed JImage!\n".repeat(16),
        )
        .unwrap();
    writer.write_to_file(&image_path).unwrap();

    let img_str = image_path.to_str().unwrap();

    // Case-insensitive `INFO`
    let (code, out, err) = run_cli(&["INFO", img_str]);
    assert_eq!(EXIT_OK, code);
    assert_eq!(err, "");
    assert!(out.contains(" Major Version:  1"));
    assert!(out.contains(" Minor Version:  0"));
    assert!(out.contains(" Flags:          0"));

    // `list`
    let (code, out, err) = run_cli(&["list", img_str]);
    assert_eq!(EXIT_OK, code);
    assert_eq!(err, "");
    assert!(out.contains(&format!("jimage: {img_str}\n\nModule: demo.app\n")));
    assert!(out.contains("    module-info.class\n"));
    assert!(out.contains("    pkg/Minimum.class\n"));
    assert!(out.contains("Module: demo.extra\n"));
    assert!(out.contains("    data/hello.txt\n"));
    // Tree info resources must not appear in `jimage list`.
    assert!(!out.contains("Module: modules"));
    assert!(!out.contains("Module: packages"));

    // `list --verbose --include=...`
    let (code, out, _) = run_cli(&[
        "list",
        "--verbose",
        "--include=/demo.extra/**,regex:.*/Minimum\\.class",
        img_str,
    ]);
    assert_eq!(EXIT_OK, code);
    assert!(out.contains("Offset       Size       Compressed Entry"));
    assert!(out.contains("pkg/Minimum.class"));
    assert!(out.contains("data/hello.txt"));
    assert!(!out.contains("pkg/Simple.class"));

    // `extract --dir=<out>`
    let out_dir = dir.path().join("extracted");
    let (code, out, err) = run_cli(&[
        "extract",
        &format!("--dir={}", out_dir.display()),
        "--include=/demo.app/pkg/Minimum.class,/demo.extra/data/hello.txt",
        img_str,
    ]);
    assert_eq!(EXIT_OK, code, "out={out} err={err}");
    assert_eq!(out, "");
    assert_eq!(err, "");
    assert_eq!(
        fs::read(out_dir.join("demo.app/pkg/Minimum.class")).unwrap(),
        min_bytes
    );
    assert_eq!(
        fs::read(out_dir.join("demo.extra/data/hello.txt")).unwrap(),
        b"Hello from compressed JImage!\n".repeat(16)
    );
    assert!(!out_dir.join("demo.app/pkg/Simple.class").exists());

    // `extract` fails cleanly when target dir is an existing file
    let blocking_file = dir.path().join("not_a_dir");
    fs::write(&blocking_file, b"file").unwrap();
    let (code, out, _) = run_cli(&["extract", "--dir", blocking_file.to_str().unwrap(), img_str]);
    assert_eq!(EXIT_CMDERR, code);
    assert!(out.contains("Error: cannot create directory"));

    // `verify` reports corrupt `.class`, passes valid `.class`, and skips `module-info.class`
    let (code, out, err) = run_cli(&["verify", img_str]);
    assert_eq!(EXIT_OK, code);
    assert_eq!(err, "");
    assert_eq!(
        out,
        format!("jimage: {img_str}\nError(s) in Class: /demo.app/pkg/Corrupt.class\n")
    );

    // Library `Image::verify` returns structured report
    let image = Image::from_file(&image_path).unwrap();
    let report = image.verify(None).unwrap();
    assert!(!report.is_ok());
    assert_eq!(report.verified_count(), 2);
    assert_eq!(report.failures().len(), 1);
    assert_eq!(
        report.failures().first().unwrap().entry(),
        "/demo.app/pkg/Corrupt.class"
    );

    let valid_filter = IncludeFilter::parse("**/Minimum.class,**/Simple.class").unwrap();
    let valid_report = image.verify(Some(&valid_filter)).unwrap();
    assert!(valid_report.is_ok());
    assert_eq!(valid_report.verified_count(), 2);

    // `@argfile` expansion (comments, quotes, escapes, missing file, recursion limit)
    let argfile = dir.path().join("jimage.args");
    let escaped_img = img_str.replace('\\', "\\\\");
    fs::write(
        &argfile,
        format!("# test argfile\r\n\"in\\\r\n   fo\r\n\"{escaped_img}\"\n"),
    )
    .unwrap();
    let (code, out, err) = run_cli(&[&format!("@{}", argfile.display())]);
    assert_eq!(EXIT_OK, code, "err={err}");
    assert!(out.contains(" Major Version:  1"));

    let (code, _, err) = run_cli(&["@/definitely/nonexistent/jimage.args"]);
    assert_eq!(EXIT_ERROR, code);
    assert!(err.contains("Error: could not open `/definitely/nonexistent/jimage.args'"));

    let loop_file = dir.path().join("loop.args");
    fs::write(&loop_file, format!("@{}", loop_file.display())).unwrap();
    let (code, _, err) = run_cli(&[&format!("@{}", loop_file.display())]);
    assert_eq!(EXIT_ERROR, code);
    assert!(err.contains("argument file nesting too deep"));
}

#[test]
fn extract_rejects_path_traversal_in_crafted_jimage() {
    // Build a minimal JImage whose single entry name contains `..` in its parent path.
    let strings = b"\0evil\0../escape\0pwn\0txt\0".to_vec();
    let payload = b"escaped".to_vec();
    let mut attr_data = vec![0u8]; // sentinel byte at offset 0
    // module="evil" (1), parent="../escape" (6), base="pwn" (16), ext="txt" (20), offset=0, size=7
    let mut attrs = Vec::new();
    for (kind, val) in [(1u8, 1u8), (2, 6), (3, 16), (4, 20), (7, 7)] {
        attrs.push(kind << 3);
        attrs.push(val);
    }
    attrs.push(0);
    attr_data.extend_from_slice(&attrs);

    let mut raw = Vec::new();
    raw.extend_from_slice(&[0xDA, 0xDA, 0xFE, 0xCA]); // LE magic
    raw.extend_from_slice(&0x0001_0000u32.to_le_bytes()); // version 1.0
    raw.extend_from_slice(&0u32.to_le_bytes()); // flags
    raw.extend_from_slice(&1u32.to_le_bytes()); // resource_count
    raw.extend_from_slice(&1u32.to_le_bytes()); // table_length
    let attr_len = u32::try_from(attr_data.len()).unwrap_or(0);
    let strings_len = u32::try_from(strings.len()).unwrap_or(0);
    raw.extend_from_slice(&attr_len.to_le_bytes());
    raw.extend_from_slice(&strings_len.to_le_bytes());
    raw.extend_from_slice(&(-1i32).to_le_bytes()); // redirect[0] = -1 -> slot 0
    raw.extend_from_slice(&1u32.to_le_bytes()); // offsets[0] = 1
    raw.extend_from_slice(&attr_data);
    raw.extend_from_slice(&strings);
    raw.extend_from_slice(&payload);

    let image = Image::from_bytes(raw).unwrap();
    let dir = create_tempdir().unwrap();
    let target = dir.path().join("sandbox");
    fs::create_dir_all(&target).unwrap();

    let err = image
        .extract_to(&target)
        .expect_err("path traversal must be rejected");
    assert!(matches!(err, Error::PathTraversal(_)));
    assert!(!dir.path().join("escape").exists());
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn cli_binary_executes_successfully() {
    let output = Command::new(env!("CARGO_BIN_EXE_jimage"))
        .arg("--version")
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.trim().starts_with("25."));

    let dir = create_tempdir().unwrap();
    let img_path = dir.path().join("bin_test.modules");
    let mut writer = ImageWriter::new();
    writer
        .add_resource("/demo.mod/hello.txt", b"hello".to_vec())
        .unwrap();
    writer.write_to_file(&img_path).unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_jimage"))
        .args(["info", img_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains(" Major Version:  1"));
}

#[cfg(not(target_family = "wasm"))]
fn jdk_text(bytes: Vec<u8>) -> Result<String, std::string::FromUtf8Error> {
    Ok(String::from_utf8(bytes)?.replace("\r\n", "\n"))
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn differential_parity_with_openjdk_25_jimage() {
    let Some(jdk25) = ristretto_test_util::jdk::find_openjdk_25_home(
        &["jimage", "jlink", "java"],
        &["lib/modules"],
    ) else {
        // OpenJDK 25 is not pre-installed in every CI container; skip gracefully.
        return;
    };
    let jdk_jimage = tool_path(&jdk25, "jimage");
    let modules_path = jdk25.join("lib/modules");
    let modules_str = modules_path.to_str().unwrap();

    // 1. Help & usage & error parity
    let missing_dir = create_tempdir().unwrap();
    let missing_image = missing_dir.path().join("missing.modules");
    let cases: &[&[&str]] = &[
        &[],
        &["--help"],
        &["-h"],
        &["-?"],
        &["extract", "--help"],
        &["info", "--help"],
        &["list", "--help"],
        &["verify", "--help"],
        &["bogus"],
        &["info"],
        &["info", missing_image.to_str().unwrap()],
        &["list", "--bogus"],
        &["extract", "--dir"],
        &["extract", "--dir", "--foo"],
    ];
    for args in cases {
        let jdk_out = Command::new(&jdk_jimage).args(*args).output().unwrap();
        let expected_code = u8::try_from(jdk_out.status.code().unwrap()).unwrap();
        let expected_stdout = jdk_text(jdk_out.stdout).unwrap();
        let expected_stderr = jdk_text(jdk_out.stderr).unwrap();

        let (actual_code, actual_stdout, actual_stderr) = run_cli(args);
        assert_eq!(
            expected_code, actual_code,
            "exit code mismatch for {args:?}"
        );
        assert_eq!(
            expected_stdout, actual_stdout,
            "stdout mismatch for {args:?}"
        );
        assert_eq!(
            expected_stderr, actual_stderr,
            "stderr mismatch for {args:?}"
        );
    }

    // 2. `jimage info` exact parity on JDK 25 `lib/modules` (single & multi-file)
    for args in [
        &["info", modules_str][..],
        &["info", modules_str, modules_str][..],
    ] {
        let jdk_out = Command::new(&jdk_jimage).args(args).output().unwrap();
        assert!(jdk_out.status.success());
        let expected = jdk_text(jdk_out.stdout).unwrap();

        let (code, actual, err) = run_cli(args);
        assert_eq!(EXIT_OK, code, "err={err}");
        assert_eq!(expected, actual, "info mismatch for {args:?}");
    }

    // 3. `jimage list` and `jimage list --verbose` exact parity across ALL 30,000+ JDK 25 entries
    for args in [
        &["list", modules_str][..],
        &["list", "--verbose", modules_str][..],
        &[
            "list",
            "--include=/java.base/java/lang/Obj*.class",
            modules_str,
        ][..],
        &["list", "--include=**/Object.class", modules_str][..],
        &["list", "--include=/*/Object.class", modules_str][..],
        &[
            "list",
            "--include=regex:/java\\.base/java/lang/S.*\\.class",
            modules_str,
        ][..],
        &[
            "list",
            "--verbose",
            "--include=/java.base/java/lang/Object.class,/java.base/java/lang/String.class",
            modules_str,
        ][..],
    ] {
        let jdk_out = Command::new(&jdk_jimage).args(args).output().unwrap();
        assert!(
            jdk_out.status.success(),
            "OpenJDK jimage failed for {args:?}"
        );
        let expected = jdk_text(jdk_out.stdout).unwrap();

        let (code, actual, err) = run_cli(args);
        assert_eq!(EXIT_OK, code, "our jimage failed for {args:?}: {err}");
        let mut lines = actual.split_inclusive('\n');
        for (index, expected_line) in expected.split_inclusive('\n').enumerate() {
            assert_eq!(
                Some(expected_line),
                lines.next(),
                "list line {} for {args:?}",
                index + 1
            );
        }
        assert_eq!(
            None,
            lines.next(),
            "unexpected trailing output for {args:?}"
        );
    }

    // 4. `jimage extract` parity on a filtered subset of JDK 25 `lib/modules`
    let dir = create_tempdir().unwrap();
    let jdk_extract_dir = dir.path().join("jdk_extract");
    let our_extract_dir = dir.path().join("our_extract");
    let include_arg = "--include=/java.base/java/lang/Obj*.class,/java.base/java/lang/String.class";

    let jdk_out = Command::new(&jdk_jimage)
        .args([
            "extract",
            &format!("--dir={}", jdk_extract_dir.display()),
            include_arg,
            modules_str,
        ])
        .output()
        .unwrap();
    assert!(jdk_out.status.success());

    let (code, out, err) = run_cli(&[
        "extract",
        &format!("--dir={}", our_extract_dir.display()),
        include_arg,
        modules_str,
    ]);
    assert_eq!(EXIT_OK, code, "out={out} err={err}");
    assert_eq!(jdk_text(jdk_out.stdout).unwrap(), out);
    for rel in [
        "java.base/java/lang/Object.class",
        "java.base/java/lang/String.class",
    ] {
        assert_eq!(
            fs::read(jdk_extract_dir.join(rel)).unwrap(),
            fs::read(our_extract_dir.join(rel)).unwrap(),
            "extracted bytes mismatch for {rel}"
        );
    }

    // 5. `jimage verify` parity on JDK 25 `lib/modules`
    let jdk_verify = Command::new(&jdk_jimage)
        .args([
            "verify",
            "--include=/java.base/java/lang/*.class",
            modules_str,
        ])
        .output()
        .unwrap();
    assert!(jdk_verify.status.success());
    let expected_verify = jdk_text(jdk_verify.stdout).unwrap();

    let (code, actual_verify, err) = run_cli(&[
        "verify",
        "--include=/java.base/java/lang/*.class",
        modules_str,
    ]);
    assert_eq!(EXIT_OK, code, "err={err}");
    assert_eq!(expected_verify, actual_verify);
}

#[cfg(not(target_family = "wasm"))]
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "verifies uncompressed, zip-6, jlink zip-6, and HotSpot JVM boot parity against OpenJDK 25"
)]
fn round_trip_writer_and_zip_compression_parity_with_openjdk_25() {
    let Some(jdk25) = ristretto_test_util::jdk::find_openjdk_25_home(
        &["jimage", "jlink", "java"],
        &["lib/modules"],
    ) else {
        return;
    };
    let jdk_jimage = tool_path(&jdk25, "jimage");
    let jdk_jlink = tool_path(&jdk25, "jlink");
    let min_bytes = include_bytes!("../../classes/Minimum.class");
    let simple_bytes = include_bytes!("../../classes/Simple.class");
    let dir = create_tempdir().unwrap();

    // 1. Write uncompressed AND zip-6 compressed JImages using `ImageWriter` and validate them
    //    with BOTH `ristretto_jimage` AND OpenJDK 25 `jimage info / list / extract / verify`!
    for (label, compression) in [
        ("uncompressed", Compression::None),
        ("zip6", Compression::zip(6).unwrap()),
    ] {
        let jimage_path = dir.path().join(format!("written_{label}.modules"));
        let mut writer = ImageWriter::new()
            .endian(Endian::native())
            .compression(compression);
        writer
            .add_resource("/app.core/module-info.class", b"dummy-module-info".to_vec())
            .unwrap();
        writer
            .add_resource("/app.core/demo/Minimum.class", min_bytes.to_vec())
            .unwrap();
        writer
            .add_resource("/app.core/demo/sub/Simple.class", simple_bytes.to_vec())
            .unwrap();
        writer
            .add_resource(
                "/app.core/demo/Broken.class",
                b"corrupt-class-bytes".to_vec(),
            )
            .unwrap();
        writer
            .add_resource(
                "/app.util/META-INF/services/Demo",
                b"demo.Minimum\ndemo.sub.Simple\n".repeat(10),
            )
            .unwrap();
        writer.write_to_file(&jimage_path).unwrap();
        let path_str = jimage_path.to_str().unwrap();

        // Read back with ristretto_jimage::Image
        let image = Image::from_file(&jimage_path).unwrap();
        assert_eq!(
            image
                .get_resource("/app.core/demo/Minimum.class")
                .unwrap()
                .data(),
            min_bytes
        );
        assert_eq!(
            image
                .get_resource("/app.core/demo/sub/Simple.class")
                .unwrap()
                .data(),
            simple_bytes
        );

        // Compare `info`, `list`, `list --verbose`, `verify` against OpenJDK 25 `jimage`!
        for sub_args in [
            &["info", path_str][..],
            &["list", path_str][..],
            &["list", "--verbose", path_str][..],
            &["verify", path_str][..],
        ] {
            let jdk_out = Command::new(&jdk_jimage).args(sub_args).output().unwrap();
            assert!(
                jdk_out.status.success(),
                "OpenJDK 25 jimage failed on {label} with {sub_args:?}: stdout={} stderr={}",
                String::from_utf8_lossy(&jdk_out.stdout),
                String::from_utf8_lossy(&jdk_out.stderr)
            );
            let expected = jdk_text(jdk_out.stdout).unwrap();

            let (code, actual, err) = run_cli(sub_args);
            assert_eq!(
                EXIT_OK, code,
                "our jimage failed on {label} {sub_args:?}: {err}"
            );
            assert_eq!(expected, actual, "parity mismatch on {label} {sub_args:?}");
        }

        // OpenJDK 25 `jimage extract` must cleanly decompress and extract EVERY resource!
        let jdk_extracted = dir.path().join(format!("jdk_out_{label}"));
        let jdk_extract = Command::new(&jdk_jimage)
            .args([
                "extract",
                &format!("--dir={}", jdk_extracted.display()),
                path_str,
            ])
            .output()
            .unwrap();
        assert!(
            jdk_extract.status.success(),
            "OpenJDK 25 jimage extract failed on {label}: {}",
            String::from_utf8_lossy(&jdk_extract.stdout)
        );
        assert_eq!(
            fs::read(jdk_extracted.join("app.core/demo/Minimum.class")).unwrap(),
            min_bytes
        );
        assert_eq!(
            fs::read(jdk_extracted.join("app.core/demo/sub/Simple.class")).unwrap(),
            simple_bytes
        );
        assert_eq!(
            fs::read(jdk_extracted.join("app.util/META-INF/services/Demo")).unwrap(),
            b"demo.Minimum\ndemo.sub.Simple\n".repeat(10)
        );
    }

    // 2. Also create a real compressed JDK runtime image with OpenJDK 25 `jlink --compress=zip-6`
    //    and verify our reader & CLI match OpenJDK 25 `jimage` byte-for-byte!
    if jdk_jlink.is_file() {
        let linked_dir = dir.path().join("linked_zip6");
        let jlink_out = Command::new(&jdk_jlink)
            .args([
                "--add-modules",
                "java.base",
                "--compress=zip-6",
                "--output",
                linked_dir.to_str().unwrap(),
            ])
            .output()
            .unwrap();
        assert!(
            jlink_out.status.success(),
            "jlink failed: {}",
            String::from_utf8_lossy(&jlink_out.stderr)
        );

        let compressed_modules = linked_dir.join("lib/modules");
        let comp_str = compressed_modules.to_str().unwrap();

        for sub_args in [
            &["info", comp_str][..],
            &[
                "list",
                "--verbose",
                "--include=/java.base/java/lang/Obj*.class,/java.base/java/lang/String.class",
                comp_str,
            ][..],
            &["verify", "--include=/java.base/java/lang/*.class", comp_str][..],
        ] {
            let jdk_out = Command::new(&jdk_jimage).args(sub_args).output().unwrap();
            assert!(jdk_out.status.success());
            let expected = jdk_text(jdk_out.stdout).unwrap();

            let (code, actual, err) = run_cli(sub_args);
            assert_eq!(EXIT_OK, code, "err={err}");
            assert_eq!(expected, actual, "jlink zip-6 mismatch for {sub_args:?}");
        }

        // Verify transparent decompression matches uncompressed JDK 25 `lib/modules` bytes!
        let compressed_img = Image::from_file(&compressed_modules).unwrap();
        let uncompressed_img = Image::from_file(&jdk25.join("lib/modules")).unwrap();
        for res_path in [
            "/java.base/java/lang/Object.class",
            "/java.base/java/lang/String.class",
            "/java.base/java/util/HashMap.class",
        ] {
            let compressed_res = compressed_img.get_resource(res_path).unwrap();
            let uncompressed_res = uncompressed_img.get_resource(res_path).unwrap();
            assert!(compressed_res.compressed_size() > 0);
            assert_eq!(compressed_res.data(), uncompressed_res.data());
        }

        // 3. Rewrite the `jlink` runtime's `lib/modules` completely using OUR `ImageWriter`
        //    (with ZIP-6 compression + synthesized `/modules` and `/packages` trees) and boot
        //    OpenJDK 25 `java` directly from our generated JImage!
        let mut rebuilt = ImageWriter::new()
            .endian(Endian::native())
            .compression(Compression::zip(6).unwrap());
        for entry in compressed_img.list_entries().unwrap() {
            let res = compressed_img.get_resource(entry.full_name()).unwrap();
            rebuilt
                .add_resource(entry.full_name(), res.data().to_vec())
                .unwrap();
        }
        drop(compressed_img);
        rebuilt.write_to_file(&compressed_modules).unwrap();

        let boot_java = tool_path(&linked_dir, "java");
        let version_out = Command::new(&boot_java).arg("-version").output().unwrap();
        assert!(
            version_out.status.success(),
            "OpenJDK 25 java failed to boot from ImageWriter lib/modules: stdout={} stderr={}",
            String::from_utf8_lossy(&version_out.stdout),
            String::from_utf8_lossy(&version_out.stderr)
        );
        let list_mods = Command::new(&boot_java)
            .arg("--list-modules")
            .output()
            .unwrap();
        assert!(
            list_mods.status.success(),
            "OpenJDK 25 java --list-modules failed on ImageWriter lib/modules: {}",
            String::from_utf8_lossy(&list_mods.stderr)
        );
        assert!(String::from_utf8_lossy(&list_mods.stdout).contains("java.base"));
    }
}
