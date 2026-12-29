//! Integration tests for the `ristretto_jar` `OpenJDK` 25 compatible CLI and differential
//! cross-tool parity checks against local `OpenJDK` 25 `jar`/`javac`/`java` when installed.

#![cfg(feature = "cli")]
#![expect(
    clippy::panic_in_result_fn,
    reason = "integration tests assert observable CLI and archive behavior"
)]

use ristretto_jar::cli::{EXIT_ERROR, EXIT_OK, run};
use ristretto_jar::{INDEX_ENTRY_NAME, MANIFEST_ENTRY_NAME, Manifest, list_jar, validate_jar};
use std::fs;
use std::io::Cursor;
#[cfg(not(target_family = "wasm"))]
use std::path::{Path, PathBuf};
#[cfg(not(target_family = "wasm"))]
use std::process::Command;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn run_cli(args: &[&str]) -> (u8, String, String) {
    let owned: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
    let mut stdin = Cursor::new(Vec::<u8>::new());
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let code = run(&owned, &mut stdin, &mut stdout, &mut stderr);
    (
        code,
        String::from_utf8_lossy(&stdout).into_owned(),
        String::from_utf8_lossy(&stderr).into_owned(),
    )
}

fn run_cli_bytes(args: &[&str], input: &[u8]) -> (u8, Vec<u8>, String) {
    let owned: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
    let mut stdin = Cursor::new(input);
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let code = run(&owned, &mut stdin, &mut stdout, &mut stderr);
    (code, stdout, String::from_utf8_lossy(&stderr).into_owned())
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

#[test]
fn cli_help_version_and_error_exit_codes() {
    // No args -> usage on stderr, exit 1
    let (code, out, err) = run_cli(&[]);
    assert_eq!(EXIT_ERROR, code);
    assert_eq!(out, "");
    assert!(err.contains("Usage: jar"));
    assert!(err.contains("Try `jar --help' for more information."));

    // Help flags -> stdout, exit 0
    for flag in ["--help", "-h", "-?"] {
        let (code, out, err) = run_cli(&[flag]);
        assert_eq!(EXIT_OK, code, "flag {flag}");
        assert!(out.contains("--create"));
        assert!(out.contains("--keep-old-files"));
        assert!(out.contains("--dir"));
        assert!(out.contains("--validate"));
        assert_eq!(err, "");
    }

    // Compatibility help
    let (code, out, err) = run_cli(&["--help:compat"]);
    assert_eq!(EXIT_OK, code);
    assert!(out.contains("Compatibility Interface:"));
    assert_eq!(err, "");

    // Extra help
    let (code, out, err) = run_cli(&["--help-extra"]);
    assert_eq!(EXIT_OK, code);
    assert!(out.contains("--do-not-resolve-by-default"));
    assert!(out.contains("--warn-if-resolved"));
    assert_eq!(err, "");

    // Version
    let (code, out, err) = run_cli(&["--version"]);
    assert_eq!(EXIT_OK, code);
    assert!(out.starts_with("jar 25."));
    assert_eq!(err, "");

    // Unknown option -> exit 1
    let (code, _out, err) = run_cli(&["--unknown-flag"]);
    assert_eq!(EXIT_ERROR, code);
    assert!(err.contains("unrecognized option : --unknown-flag"));

    // Conflicting modes -> exit 1
    let (code, _out, err) = run_cli(&["-c", "-t", "-f", "a.jar"]);
    assert_eq!(EXIT_ERROR, code);
    assert!(err.contains("You may not specify more than one '-cuxtid' options"));

    // Missing mode -> exit 1
    let (code, _out, err) = run_cli(&["-f", "a.jar"]);
    assert_eq!(EXIT_ERROR, code);
    assert!(err.contains("One of options -{ctxuid} must be specified."));

    // Invalid --date -> exit 1
    let (code, _out, err) = run_cli(&["-c", "--date=not-a-date", "-f", "a.jar"]);
    assert_eq!(EXIT_ERROR, code);
    assert!(err.contains("not a valid ISO-8601"));

    // Invalid --release (< 9) -> exit 1
    let (code, _out, err) = run_cli(&["-c", "--release", "8", "-f", "a.jar"]);
    assert_eq!(EXIT_ERROR, code);
    assert!(err.contains("release 8 not valid"));

    // Missing file for -t -> exit 1
    let (code, _out, err) = run_cli(&["-t", "-f", "/definitely/nonexistent/archive.jar"]);
    assert_eq!(EXIT_ERROR, code);
    assert_ne!(err, "");

    // Update without manifest, -e, or files -> exit 1
    let (code, _out, err) = run_cli(&["-u", "-f", "a.jar"]);
    assert_eq!(EXIT_ERROR, code);
    assert!(err.contains("'u' flag requires manifest, 'e' flag or input files to be specified!"));
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end CLI workflow covering create, list, update, extract, compat, streaming, argfile, index, zip-slip, and validate"
)]
fn cli_create_list_update_extract_compat_stream_argfile_and_index() -> TestResult {
    let dir = create_tempdir()?;
    let input_dir = dir.path().join("input");
    fs::create_dir_all(input_dir.join("com/demo"))?;
    fs::write(input_dir.join("com/demo/hello.txt"), b"hello world")?;
    fs::write(input_dir.join("top.txt"), b"top-level")?;

    // 1. Create in nested non-existent parent directory with --date, -e, -v, -J
    let jar_path = dir.path().join("nested/dir/app.jar");
    let jar_str = jar_path.to_str().ok_or("non-utf8 path")?;
    let input_str = input_dir.to_str().ok_or("non-utf8 path")?;
    let (code, out, err) = run_cli(&[
        "-J-Xmx128m",
        "--create",
        "--verbose",
        "--file",
        jar_str,
        "--main-class=com.demo.Main",
        "--date=2022-02-12T12:30:00Z",
        "-C",
        input_str,
        ".",
    ]);
    assert_eq!(EXIT_OK, code, "err={err}");
    assert!(out.contains("added manifest"));
    assert!(out.contains("adding: com/demo/hello.txt"));
    assert!(jar_path.is_file());

    // 2. List (-t and -tvf)
    let (code, out, err) = run_cli(&["-t", "-f", jar_str]);
    assert_eq!(EXIT_OK, code, "err={err}");
    assert!(out.contains("META-INF/MANIFEST.MF\n"));
    assert!(out.contains("com/demo/hello.txt\n"));

    let (code, out_v, err) = run_cli(&["tvf", jar_str]);
    assert_eq!(EXIT_OK, code, "err={err}");
    assert!(out_v.contains("2022 META-INF/MANIFEST.MF"));
    assert!(out_v.contains("11 "));

    // 3. Update (-u) adding a new resource and merging a manifest
    let extra_file = dir.path().join("extra.txt");
    fs::write(&extra_file, b"extra-content")?;
    let mf_file = dir.path().join("custom.mf");
    fs::write(&mf_file, b"Implementation-Title: Demo\n")?;
    let (code, out, err) = run_cli(&[
        "--update",
        "-v",
        "-f",
        jar_str,
        "-m",
        mf_file.to_str().ok_or("non-utf8")?,
        "-C",
        dir.path().to_str().ok_or("non-utf8")?,
        "extra.txt",
    ]);
    assert_eq!(EXIT_OK, code, "err={err}");
    assert!(out.contains("updated manifest"));
    assert!(out.contains("adding: extra.txt"));

    // 4. Generate index (-i)
    let (code, _out, err) = run_cli(&["-i", jar_str]);
    assert_eq!(EXIT_OK, code, "err={err}");
    assert!(err.contains("deprecated"));
    let entries = list_jar(&jar_path)?;
    assert!(entries.iter().any(|e| e.name == INDEX_ENTRY_NAME));

    // 5. Extract with --dir and -k (--keep-old-files)
    let extract_dir = dir.path().join("extracted");
    let extract_str = extract_dir.to_str().ok_or("non-utf8")?;
    let (code, out, err) = run_cli(&["-x", "-v", "-f", jar_str, "--dir", extract_str]);
    assert_eq!(EXIT_OK, code, "err={err}");
    assert!(out.contains("extracting to directory:"));
    assert!(out.contains("inflated: com/demo/hello.txt"));
    assert_eq!(
        fs::read(extract_dir.join("com/demo/hello.txt"))?,
        b"hello world"
    );

    // Modify extracted file and re-extract with -k -> must preserve existing file
    fs::write(extract_dir.join("com/demo/hello.txt"), b"modified")?;
    let (code, out, err) = run_cli(&["-x", "-v", "-k", "-f", jar_str, "--dir", extract_str]);
    assert_eq!(EXIT_OK, code, "err={err}");
    assert!(out.contains("  skipped: com/demo/hello.txt exists"));
    assert_eq!(
        fs::read(extract_dir.join("com/demo/hello.txt"))?,
        b"modified"
    );

    // Extract conflict: both --dir and -C
    let (code, _out, err) =
        run_cli(&["-x", "-f", jar_str, "--dir", extract_str, "-C", extract_str]);
    assert_eq!(EXIT_ERROR, code);
    assert!(err.contains("more than one '--dir' or '-C'"));

    // 6. Legacy compatibility mode: cvfme conflict & cvfm / cvfe / -M / -0
    let conflict_mf = dir.path().join("conflict.mf");
    fs::write(&conflict_mf, b"Main-Class: old.Main\n")?;
    let (code, _out, err) = run_cli(&[
        "cvfme",
        dir.path().join("bad.jar").to_str().ok_or("non-utf8")?,
        conflict_mf.to_str().ok_or("non-utf8")?,
        "new.Main",
        "-C",
        input_str,
        "top.txt",
    ]);
    assert_eq!(EXIT_ERROR, code);
    assert!(err.contains("cannot be specified together"));

    let compat_jar = dir.path().join("compat.jar");
    let compat_str = compat_jar.to_str().ok_or("non-utf8")?;
    let (code, _out, err) = run_cli(&[
        "c0fme",
        compat_str,
        mf_file.to_str().ok_or("non-utf8")?,
        "com.demo.CompatMain",
        "-C",
        input_str,
        "top.txt",
    ]);
    assert_eq!(EXIT_OK, code, "err={err}");
    let compat_entries = list_jar(&compat_jar)?;
    assert!(
        compat_entries
            .iter()
            .all(|e| e.compression == ristretto_jar::Compression::Stored)
    );

    let nomf_jar = dir.path().join("nomf.jar");
    let (code, _out, err) = run_cli(&[
        "cMf",
        nomf_jar.to_str().ok_or("non-utf8")?,
        "-C",
        input_str,
        "top.txt",
    ]);
    assert_eq!(EXIT_OK, code, "err={err}");
    let nomf_entries = list_jar(&nomf_jar)?;
    assert!(!nomf_entries.iter().any(|e| e.name == MANIFEST_ENTRY_NAME));

    // 7. Stdin / stdout archive streaming (create -> list -> validate -> extract)
    let (code, streamed_jar, err) = run_cli_bytes(&["-c", "-C", input_str, "top.txt"], &[]);
    assert_eq!(EXIT_OK, code, "err={err}");
    assert_ne!(streamed_jar.len(), 0);

    let (code, list_bytes, err) = run_cli_bytes(&["-t"], &streamed_jar);
    assert_eq!(EXIT_OK, code, "err={err}");
    assert!(String::from_utf8(list_bytes)?.contains("top.txt"));

    let (code, _out, err) = run_cli_bytes(&["--validate"], &streamed_jar);
    assert_eq!(EXIT_OK, code, "err={err}");

    let stream_ext = dir.path().join("stream_ext");
    let (code, _out, err) = run_cli_bytes(
        &["-x", "-C", stream_ext.to_str().ok_or("non-utf8")?],
        &streamed_jar,
    );
    assert_eq!(EXIT_OK, code, "err={err}");
    assert_eq!(fs::read(stream_ext.join("top.txt"))?, b"top-level");

    // 8. `@argfile` expansion
    let argfile = dir.path().join("jar.args");
    let at_jar = dir.path().join("from_argfile.jar");
    fs::write(
        &argfile,
        format!(
            "# create from argfile\r\n\"--cre\\\r\n   ate\r\n--file \"{}\"\n-C \"{}\" top.txt\n",
            at_jar.display().to_string().replace('\\', "\\\\"),
            input_dir.display().to_string().replace('\\', "\\\\"),
        ),
    )?;
    let (code, _out, err) = run_cli(&[&format!("@{}", argfile.display())]);
    assert_eq!(EXIT_OK, code, "err={err}");
    assert!(list_jar(&at_jar)?.iter().any(|e| e.name == "top.txt"));

    // Verify manifest merged properly in app.jar
    let mut app_zip = zip::ZipArchive::new(fs::File::open(&jar_path)?)?;
    let mut mf_text = String::new();
    std::io::Read::read_to_string(&mut app_zip.by_name(MANIFEST_ENTRY_NAME)?, &mut mf_text)?;
    let parsed_mf = Manifest::parse(&mf_text)?;
    assert_eq!(parsed_mf.main_class(), Some("com.demo.Main"));
    assert_eq!(parsed_mf.attribute("Implementation-Title"), Some("Demo"));

    // Validate passes cleanly on app.jar
    assert!(validate_jar(&jar_path)?.is_valid());

    // 9. Zip-slip protection via CLI `-x`
    let evil_jar = dir.path().join("evil.jar");
    {
        let f = fs::File::create(&evil_jar)?;
        let mut z = zip::ZipWriter::new(f);
        let opts = zip::write::SimpleFileOptions::default();
        z.start_file("../escaped.txt", opts)?;
        std::io::Write::write_all(&mut z, b"evil")?;
        z.finish()?;
    }
    let safe_out = dir.path().join("safe_out");
    fs::create_dir_all(&safe_out)?;
    let (code, _out, err) = run_cli(&[
        "-x",
        "-f",
        evil_jar.to_str().ok_or("non-utf8")?,
        "--dir",
        safe_out.to_str().ok_or("non-utf8")?,
    ]);
    assert_eq!(EXIT_ERROR, code);
    assert!(err.contains("path traversal"));
    assert!(!dir.path().join("escaped.txt").exists());

    // 10. Validate rejects duplicate ZIP entries (craft raw ZIP with two `dup.txt` entries by
    // renaming `duq.txt` -> `dup.txt` in both local file header and central directory).
    let dup_jar = dir.path().join("dup.jar");
    {
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut z = zip::ZipWriter::new(&mut cursor);
            let opts = zip::write::SimpleFileOptions::default();
            z.start_file("dup.txt", opts)?;
            std::io::Write::write_all(&mut z, b"one")?;
            z.start_file("duq.txt", opts)?;
            std::io::Write::write_all(&mut z, b"two")?;
            z.finish()?;
        }
        let mut raw = cursor.into_inner();
        let needle = b"duq.txt";
        let replacement = b"dup.txt";
        let mut i = 0usize;
        while i + needle.len() <= raw.len() {
            if raw.get(i..i + needle.len()) == Some(needle.as_slice()) {
                if let Some(slot) = raw.get_mut(i..i + needle.len()) {
                    slot.copy_from_slice(replacement);
                }
                i += needle.len();
            } else {
                i += 1;
            }
        }
        fs::write(&dup_jar, raw)?;
    }
    let (code, _out, err) = run_cli(&["--validate", "-f", dup_jar.to_str().ok_or("non-utf8")?]);
    assert_eq!(EXIT_ERROR, code);
    assert!(err.contains("central directory entries found for dup.txt"));
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn cli_binary_smoke_test() -> TestResult {
    let dir = create_tempdir()?;
    let jar_bin = env!("CARGO_BIN_EXE_jar");

    let ver = Command::new(jar_bin).arg("--version").output()?;
    assert!(ver.status.success());
    assert!(String::from_utf8(ver.stdout)?.starts_with("jar 25."));

    let src = dir.path().join("sample.txt");
    fs::write(&src, b"binary-smoke")?;
    let out_jar = dir.path().join("smoke.jar");

    let create = Command::new(jar_bin)
        .args([
            "cf",
            out_jar.to_str().ok_or("non-utf8")?,
            "-C",
            dir.path().to_str().ok_or("non-utf8")?,
            "sample.txt",
        ])
        .output()?;
    assert!(
        create.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&create.stderr)
    );

    let list = Command::new(jar_bin)
        .args(["tf", out_jar.to_str().ok_or("non-utf8")?])
        .output()?;
    assert!(list.status.success());
    assert!(String::from_utf8(list.stdout)?.contains("sample.txt"));
    Ok(())
}

/// Locate a locally installed `OpenJDK` 25 JDK bin directory (if available).
#[cfg(not(target_family = "wasm"))]
fn find_openjdk25_bin() -> Option<PathBuf> {
    ristretto_test_util::jdk::find_openjdk_25_bin(&["jar", "javac", "java"])
}

#[cfg(not(target_family = "wasm"))]
fn run_tool(bin: &Path, tool: &str, args: &[&str]) -> std::io::Result<std::process::Output> {
    Command::new(ristretto_test_util::jdk::tool_in_bin(bin, tool))
        .args(args)
        .output()
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn list_and_extract_match_openjdk_entry_prefixes() -> TestResult {
    let Some(jdk_bin) = find_openjdk25_bin() else {
        return Ok(());
    };
    let temp = create_tempdir()?;
    let root = temp.path();
    let input = root.join("input");
    let entries = ["pkg/alpha", "pkg/alphabet", "pkg2/beta"];
    for entry in entries {
        let path = input.join(entry);
        fs::create_dir_all(path.parent().ok_or("missing parent")?)?;
        fs::write(path, entry)?;
    }
    let archive = root.join("items.jar");
    let archive = archive.to_str().ok_or("archive path")?;
    let created = run_tool(
        &jdk_bin,
        "jar",
        &[
            "cf",
            archive,
            "-C",
            input.to_str().ok_or("input path")?,
            ".",
        ],
    )?;
    assert!(created.status.success());
    for (i, filters) in [
        &["pkg"][..],
        &["pkg/"][..],
        &["pkg/alpha", "pkg2/b"][..],
        &["missing"][..],
    ]
    .into_iter()
    .enumerate()
    {
        let mut args = vec!["tf", archive];
        args.extend_from_slice(filters);
        let oracle = run_tool(&jdk_bin, "jar", &args)?;
        assert!(oracle.status.success());
        let (status, listing, err) = run_cli(&args);
        assert_eq!(status, EXIT_OK, "{err}");
        assert_eq!(
            listing.lines().collect::<Vec<_>>(),
            String::from_utf8(oracle.stdout)?
                .lines()
                .collect::<Vec<_>>(),
            "{filters:?}"
        );
        for (tool, is_openjdk) in [("expected", true), ("actual", false)] {
            let destination = root.join(format!("{tool}-{i}"));
            fs::create_dir_all(&destination)?;
            let mut extract = vec![
                "--extract",
                "--file",
                archive,
                "--dir",
                destination.to_str().ok_or("destination path")?,
            ];
            extract.extend_from_slice(filters);
            if is_openjdk {
                assert!(run_tool(&jdk_bin, "jar", &extract)?.status.success());
            } else {
                let (status, _, err) = run_cli(&extract);
                assert_eq!(status, EXIT_OK, "{err}");
            }
        }
        for entry in entries {
            let read = |tool: &str| {
                fs::read(root.join(format!("{tool}-{i}")).join(entry)).map_err(|err| err.kind())
            };
            assert_eq!(read("expected"), read("actual"), "{entry}, {filters:?}");
        }
    }
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end differential parity test across executable, multi-release, modular, and hashed JARs against OpenJDK 25"
)]
fn openjdk25_differential_and_cross_tool_parity() -> TestResult {
    let Some(jdk_bin) = find_openjdk25_bin() else {
        return Ok(());
    };
    let dir = create_tempdir()?;
    let root = dir.path();

    // -------------------------------------------------------------------------
    // 1. Executable JAR created by ristretto_jar -> verified & run by OpenJDK 25
    // -------------------------------------------------------------------------
    let hello_src = root.join("hello_src/com/example");
    let hello_cls = root.join("hello_cls");
    fs::create_dir_all(&hello_src)?;
    fs::create_dir_all(&hello_cls)?;
    let hello_java = hello_src.join("Hello.java");
    fs::write(
        &hello_java,
        "package com.example;\npublic class Hello {\n    public static void main(String[] args) {\n        System.out.println(\"HELLO-RISTRETTO-JAR\");\n    }\n}\n",
    )?;
    let javac = run_tool(
        &jdk_bin,
        "javac",
        &[
            "-d",
            hello_cls.to_str().ok_or("non-utf8")?,
            hello_java.to_str().ok_or("non-utf8")?,
        ],
    )?;
    assert!(
        javac.status.success(),
        "javac failed: {}",
        String::from_utf8_lossy(&javac.stderr)
    );

    let r_hello_jar = root.join("r-hello-1.0.jar");
    let r_hello_str = r_hello_jar.to_str().ok_or("non-utf8")?;
    let (code, _out, err) = run_cli(&[
        "--create",
        "--file",
        r_hello_str,
        "--main-class",
        "com.example.Hello",
        "--date=2024-06-15T08:00:00Z",
        "-C",
        hello_cls.to_str().ok_or("non-utf8")?,
        ".",
    ]);
    assert_eq!(EXIT_OK, code, "ristretto create failed: {err}");

    // Verify with OpenJDK 25 `jar -tf`, `jar --validate`, `jar -d`, and `java -jar`!
    let jdk_list = run_tool(&jdk_bin, "jar", &["-tf", r_hello_str])?;
    assert!(jdk_list.status.success());
    let (r_code, r_list, _) = run_cli(&["-tf", r_hello_str]);
    assert_eq!(EXIT_OK, r_code);
    assert_eq!(
        String::from_utf8(jdk_list.stdout)?.replace("\r\n", "\n"),
        r_list
    );

    let jdk_validate = run_tool(&jdk_bin, "jar", &["--validate", "-f", r_hello_str])?;
    assert!(
        jdk_validate.status.success(),
        "OpenJDK validate failed: {}",
        String::from_utf8_lossy(&jdk_validate.stderr)
    );

    let jdk_desc = run_tool(&jdk_bin, "jar", &["-d", "-f", r_hello_str])?;
    assert!(jdk_desc.status.success());
    let (desc_code, r_desc, desc_err) = run_cli(&["-d", "-f", r_hello_str]);
    assert_eq!(EXIT_OK, desc_code, "err={desc_err}");
    assert_eq!(
        String::from_utf8(jdk_desc.stdout)?.replace("\r\n", "\n"),
        r_desc,
        "automatic module --describe-module parity mismatch"
    );

    let java_run = run_tool(&jdk_bin, "java", &["-jar", r_hello_str])?;
    assert!(
        java_run.status.success(),
        "java -jar failed: {}",
        String::from_utf8_lossy(&java_run.stderr)
    );
    assert_eq!(
        String::from_utf8(java_run.stdout)?.trim(),
        "HELLO-RISTRETTO-JAR"
    );

    // -------------------------------------------------------------------------
    // 2. Multi-Release JAR created by ristretto_jar -> validated & run by OpenJDK 25
    // -------------------------------------------------------------------------
    let mr_base_src = root.join("mr_base_src/com/mr");
    let mr_21_src = root.join("mr_21_src/com/mr");
    let mr_base_cls = root.join("mr_base_cls");
    let mr_21_cls = root.join("mr_21_cls");
    fs::create_dir_all(&mr_base_src)?;
    fs::create_dir_all(&mr_21_src)?;
    fs::create_dir_all(&mr_base_cls)?;
    fs::create_dir_all(&mr_21_cls)?;
    fs::write(
        mr_base_src.join("Ver.java"),
        "package com.mr;\npublic class Ver {\n    public static String tag() { return \"base-11\"; }\n    public static void main(String[] args) { System.out.println(tag()); }\n}\n",
    )?;
    fs::write(
        mr_21_src.join("Ver.java"),
        "package com.mr;\npublic class Ver {\n    public static String tag() { return \"mr-21\"; }\n    public static void main(String[] args) { System.out.println(tag()); }\n}\n",
    )?;

    assert!(
        run_tool(
            &jdk_bin,
            "javac",
            &[
                "--release",
                "11",
                "-d",
                mr_base_cls.to_str().ok_or("non-utf8")?,
                mr_base_src.join("Ver.java").to_str().ok_or("non-utf8")?,
            ],
        )?
        .status
        .success()
    );
    assert!(
        run_tool(
            &jdk_bin,
            "javac",
            &[
                "--release",
                "21",
                "-d",
                mr_21_cls.to_str().ok_or("non-utf8")?,
                mr_21_src.join("Ver.java").to_str().ok_or("non-utf8")?,
            ],
        )?
        .status
        .success()
    );

    let mr_jar = root.join("mr.jar");
    let mr_str = mr_jar.to_str().ok_or("non-utf8")?;
    let (code, _out, err) = run_cli(&[
        "--create",
        "--file",
        mr_str,
        "--main-class",
        "com.mr.Ver",
        "-C",
        mr_base_cls.to_str().ok_or("non-utf8")?,
        ".",
        "--release",
        "21",
        "-C",
        mr_21_cls.to_str().ok_or("non-utf8")?,
        ".",
    ]);
    assert_eq!(EXIT_OK, code, "MR create failed: {err}");

    let jdk_mr_val = run_tool(&jdk_bin, "jar", &["--validate", "-f", mr_str])?;
    assert!(
        jdk_mr_val.status.success(),
        "OpenJDK MR validate failed: {}",
        String::from_utf8_lossy(&jdk_mr_val.stderr)
    );
    let java_mr_run = run_tool(&jdk_bin, "java", &["-jar", mr_str])?;
    assert!(java_mr_run.status.success());
    assert_eq!(String::from_utf8(java_mr_run.stdout)?.trim(), "mr-21");

    // -------------------------------------------------------------------------
    // 3. Modular JAR + --hash-modules + ModuleResolution created by ristretto_jar
    //    -> byte-exact SHA-256 hash & --describe-module parity + java -m execution!
    // -------------------------------------------------------------------------
    let mods_dir = root.join("mods");
    fs::create_dir_all(&mods_dir)?;

    let alpha_src = root.join("alpha_src/com/alpha/api");
    let alpha_int = root.join("alpha_src/com/alpha/internal");
    let alpha_cls = root.join("alpha_cls");
    fs::create_dir_all(&alpha_src)?;
    fs::create_dir_all(&alpha_int)?;
    fs::create_dir_all(&alpha_cls)?;
    fs::write(
        root.join("alpha_src/module-info.java"),
        "open module com.alpha {\n    exports com.alpha.api;\n}\n",
    )?;
    fs::write(
        alpha_src.join("Api.java"),
        "package com.alpha.api;\nimport com.alpha.internal.Helper;\npublic class Api {\n    public static void main(String[] args) {\n        System.out.println(Helper.msg());\n    }\n}\n",
    )?;
    fs::write(
        alpha_int.join("Helper.java"),
        "package com.alpha.internal;\npublic class Helper {\n    public static String msg() { return \"MODULAR-OK\"; }\n}\n",
    )?;

    assert!(
        run_tool(
            &jdk_bin,
            "javac",
            &[
                "-d",
                alpha_cls.to_str().ok_or("non-utf8")?,
                root.join("alpha_src/module-info.java")
                    .to_str()
                    .ok_or("non-utf8")?,
                alpha_src.join("Api.java").to_str().ok_or("non-utf8")?,
                alpha_int.join("Helper.java").to_str().ok_or("non-utf8")?,
            ],
        )?
        .status
        .success()
    );

    let alpha_jar = mods_dir.join("alpha.jar");
    let alpha_str = alpha_jar.to_str().ok_or("non-utf8")?;
    let (code, _out, err) = run_cli(&[
        "--create",
        "--file",
        alpha_str,
        "--module-version",
        "1.2.3",
        "--main-class",
        "com.alpha.api.Api",
        "-C",
        alpha_cls.to_str().ok_or("non-utf8")?,
        ".",
    ]);
    assert_eq!(EXIT_OK, code, "alpha jar create failed: {err}");

    // Build dependent module com.beta using OpenJDK javac & OpenJDK jar
    let beta_src = root.join("beta_src/com/beta");
    let beta_cls = root.join("beta_cls");
    fs::create_dir_all(beta_src.join("detail"))?;
    fs::create_dir_all(&beta_cls)?;
    fs::write(
        root.join("beta_src/module-info.java"),
        "module com.beta {
            requires transitive com.alpha;
            requires static java.logging;
            exports com.beta to com.alpha;
            opens com.beta to java.logging, com.alpha;
            opens com.beta.detail;
            uses java.lang.Runnable;
            provides java.lang.Runnable with com.beta.Beta.Second, com.beta.Beta.First;
        }",
    )?;
    fs::write(
        beta_src.join("Beta.java"),
        "package com.beta; public class Beta {
            public static class First implements Runnable { public void run() {} }
            public static class Second implements Runnable { public void run() {} }
        }",
    )?;
    fs::write(
        beta_src.join("detail/Marker.java"),
        "package com.beta.detail; public class Marker {}",
    )?;
    assert!(
        run_tool(
            &jdk_bin,
            "javac",
            &[
                "--module-path",
                mods_dir.to_str().ok_or("non-utf8")?,
                "-d",
                beta_cls.to_str().ok_or("non-utf8")?,
                root.join("beta_src/module-info.java")
                    .to_str()
                    .ok_or("non-utf8")?,
                beta_src.join("Beta.java").to_str().ok_or("non-utf8")?,
                beta_src
                    .join("detail/Marker.java")
                    .to_str()
                    .ok_or("non-utf8")?,
            ],
        )?
        .status
        .success()
    );
    let beta_jar = mods_dir.join("beta.jar");
    let beta_str = beta_jar.to_str().ok_or("non-utf8")?;
    assert!(
        run_tool(
            &jdk_bin,
            "jar",
            &[
                "--create",
                "--file",
                beta_str,
                "--module-version",
                "2.0",
                "-C",
                beta_cls.to_str().ok_or("non-utf8")?,
                ".",
            ],
        )?
        .status
        .success()
    );

    // Recreate alpha.jar with ristretto_jar --hash-modules + --do-not-resolve-by-default + --warn-if-resolved
    fs::remove_file(&alpha_jar)?;
    let (code, _out, err) = run_cli(&[
        "--create",
        "--file",
        alpha_str,
        "--module-version",
        "1.2.3",
        "--main-class",
        "com.alpha.api.Api",
        "--module-path",
        mods_dir.to_str().ok_or("non-utf8")?,
        "--hash-modules",
        r"com\.beta",
        "--do-not-resolve-by-default",
        "--warn-if-resolved",
        "deprecated",
        "-C",
        alpha_cls.to_str().ok_or("non-utf8")?,
        ".",
    ]);
    assert_eq!(EXIT_OK, code, "alpha hashed jar create failed: {err}");

    // Compare OpenJDK `jar -d` vs ristretto_jar `-d` on BOTH ristretto-built alpha.jar and
    // OpenJDK-built beta.jar!
    for target in [alpha_str, beta_str] {
        let jdk_d = run_tool(&jdk_bin, "jar", &["-d", "-f", target])?;
        assert!(
            jdk_d.status.success(),
            "OpenJDK -d failed for {target}: {}",
            String::from_utf8_lossy(&jdk_d.stderr)
        );
        let (mod_code, r_d, mod_err) = run_cli(&["-d", "-f", target]);
        assert_eq!(
            EXIT_OK, mod_code,
            "ristretto -d failed for {target}: {mod_err}"
        );
        assert_eq!(
            String::from_utf8(jdk_d.stdout)?.replace("\r\n", "\n"),
            r_d,
            "describe-module parity mismatch for {target}"
        );
    }

    // Verify OpenJDK `jar --create --hash-modules` produces the EXACT SAME SHA-256 hash for com.beta!
    let jdk_alpha_jar = root.join("jdk-alpha.jar");
    let jdk_alpha_str = jdk_alpha_jar.to_str().ok_or("non-utf8")?;
    assert!(
        run_tool(
            &jdk_bin,
            "jar",
            &[
                "--create",
                "--file",
                jdk_alpha_str,
                "--module-version",
                "1.2.3",
                "--main-class",
                "com.alpha.api.Api",
                "--module-path",
                mods_dir.to_str().ok_or("non-utf8")?,
                "--hash-modules",
                r"com\.beta",
                "-C",
                alpha_cls.to_str().ok_or("non-utf8")?,
                ".",
            ],
        )?
        .status
        .success()
    );
    let (_, r_alpha_desc, _) = run_cli(&["-d", "-f", alpha_str]);
    let (_, jdk_alpha_desc, _) = run_cli(&["-d", "-f", jdk_alpha_str]);
    let extract_hash_line = |text: &str| {
        text.lines()
            .find(|line| line.starts_with("hashes com.beta "))
            .map(ToOwned::to_owned)
    };
    assert_eq!(
        extract_hash_line(&r_alpha_desc),
        extract_hash_line(&jdk_alpha_desc),
        "SHA-256 ModuleHashes digest must match OpenJDK 25 byte-for-byte"
    );

    // Execute the ristretto_jar-built modular JAR on OpenJDK 25 JVM with `java -p ... -m com.alpha`!
    let java_mod_run = run_tool(
        &jdk_bin,
        "java",
        &[
            "--module-path",
            mods_dir.to_str().ok_or("non-utf8")?,
            "-m",
            "com.alpha",
        ],
    )?;
    assert!(
        java_mod_run.status.success(),
        "java -m com.alpha failed: {}",
        String::from_utf8_lossy(&java_mod_run.stderr)
    );
    assert_eq!(String::from_utf8(java_mod_run.stdout)?.trim(), "MODULAR-OK");

    // -------------------------------------------------------------------------
    // 4. OpenJDK 25 created JAR -> list, validate, update, extract with ristretto_jar
    // -------------------------------------------------------------------------
    let (code, jdk_beta_list, err) = run_cli(&["-tf", beta_str]);
    assert_eq!(EXIT_OK, code, "err={err}");
    assert!(jdk_beta_list.contains("module-info.class"));
    assert!(jdk_beta_list.contains("com/beta/Beta.class"));

    let (code, _out, err) = run_cli(&["--validate", "-f", beta_str]);
    assert_eq!(EXIT_OK, code, "validate beta failed: {err}");

    let beta_ext = root.join("beta_ext");
    let (code, _out, err) = run_cli(&[
        "-x",
        "-f",
        beta_str,
        "--dir",
        beta_ext.to_str().ok_or("non-utf8")?,
    ]);
    assert_eq!(EXIT_OK, code, "extract beta failed: {err}");
    assert!(beta_ext.join("com/beta/Beta.class").is_file());

    let extra_note = root.join("note.txt");
    fs::write(&extra_note, b"added-by-ristretto")?;
    let (code, _out, err) = run_cli(&[
        "-u",
        "-f",
        beta_str,
        "-C",
        root.to_str().ok_or("non-utf8")?,
        "note.txt",
    ]);
    assert_eq!(EXIT_OK, code, "update beta failed: {err}");
    let jdk_reval = run_tool(&jdk_bin, "jar", &["--validate", "-f", beta_str])?;
    assert!(
        jdk_reval.status.success(),
        "OpenJDK validate after ristretto update failed: {}",
        String::from_utf8_lossy(&jdk_reval.stderr)
    );
    let jdk_relist = run_tool(&jdk_bin, "jar", &["-tf", beta_str])?;
    assert!(String::from_utf8(jdk_relist.stdout)?.contains("note.txt"));

    // -------------------------------------------------------------------------
    // 5. Invalid MR JAR creation abort + stdin -d + Automatic-Module-Name parity
    // -------------------------------------------------------------------------
    let extra_src = root.join("extra_mr_src/com/mr");
    let extra_cls = root.join("extra_mr_cls");
    fs::create_dir_all(&extra_src)?;
    fs::create_dir_all(&extra_cls)?;
    fs::write(
        extra_src.join("NewPublic.java"),
        "package com.mr;\npublic class NewPublic {}\n",
    )?;
    assert!(
        run_tool(
            &jdk_bin,
            "javac",
            &[
                "--release",
                "21",
                "-d",
                extra_cls.to_str().ok_or("non-utf8")?,
                extra_src
                    .join("NewPublic.java")
                    .to_str()
                    .ok_or("non-utf8")?,
            ],
        )?
        .status
        .success()
    );
    let invalid_mr = root.join("invalid_mr.jar");
    let (code, _out, err) = run_cli(&[
        "--create",
        "--file",
        invalid_mr.to_str().ok_or("non-utf8")?,
        "-C",
        mr_base_cls.to_str().ok_or("non-utf8")?,
        ".",
        "--release",
        "21",
        "-C",
        extra_cls.to_str().ok_or("non-utf8")?,
        ".",
    ]);
    assert_eq!(EXIT_ERROR, code);
    assert!(err.contains("new public class not found in base entries"));
    assert!(!invalid_mr.exists());

    // Stdin --describe-module on modular JAR (no location URI)
    let beta_bytes = fs::read(&beta_jar)?;
    let (code, stdin_desc_bytes, err) = run_cli_bytes(&["-d"], &beta_bytes);
    assert_eq!(EXIT_OK, code, "stdin -d failed: {err}");
    let stdin_desc = String::from_utf8(stdin_desc_bytes)?;
    assert!(stdin_desc.starts_with("com.beta@2.0\n"));
    assert!(stdin_desc.contains("qualified exports com.beta to com.alpha\n"));

    // Automatic-Module-Name manifest header parity
    let auto_mf = root.join("auto.mf");
    fs::write(&auto_mf, b"Automatic-Module-Name: org.ristretto.custom\n")?;
    let auto_jar = root.join("weird-name-3.4.jar");
    let auto_str = auto_jar.to_str().ok_or("non-utf8")?;
    let (code, _out, err) = run_cli(&[
        "-c",
        "-f",
        auto_str,
        "-m",
        auto_mf.to_str().ok_or("non-utf8")?,
        "-C",
        hello_cls.to_str().ok_or("non-utf8")?,
        ".",
    ]);
    assert_eq!(EXIT_OK, code, "auto jar create failed: {err}");
    let jdk_auto_desc = run_tool(&jdk_bin, "jar", &["-d", "-f", auto_str])?;
    assert!(jdk_auto_desc.status.success());
    let (r_auto_code, r_auto_desc, _) = run_cli(&["-d", "-f", auto_str]);
    assert_eq!(EXIT_OK, r_auto_code);
    assert_eq!(
        String::from_utf8(jdk_auto_desc.stdout)?.replace("\r\n", "\n"),
        r_auto_desc
    );

    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn multi_release_module_dependencies_match_openjdk_validation() -> TestResult {
    use std::io::Write;
    use zip::ZipWriter;
    use zip::write::SimpleFileOptions;

    let Some(bin) = find_openjdk25_bin() else {
        return Ok(());
    };
    let work = create_tempdir()?;
    let source = work.path().join("module-info.java");
    let classes = work.path().join("classes");
    let dependency = work.path().join("dependency");
    let compile = |body: &str, dest: &Path| -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        fs::write(&source, body)?;
        fs::create_dir_all(dest)?;
        let output = run_tool(
            &bin,
            "javac",
            &[
                "--release",
                "11",
                "--module-path",
                dependency.to_str().ok_or("module path")?,
                "-d",
                dest.to_str().ok_or("classes path")?,
                source.to_str().ok_or("source path")?,
            ],
        )?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(fs::read(dest.join("module-info.class"))?)
    };
    compile("module demo.dep {}", &dependency)?;
    let plain = compile("module demo {}", &classes)?;
    let open = compile("open module demo {}", &classes)?;
    let uses = compile("module demo { uses java.lang.Runnable; }", &classes)?;
    let platform = compile("module demo { requires java.sql; }", &classes)?;
    let transitive = compile("module demo { requires transitive java.sql; }", &classes)?;
    let other = compile("module demo { requires demo.dep; }", &classes)?;

    for (base, overlay, valid) in [
        (&plain, &open, true),
        (&plain, &uses, true),
        (&uses, &plain, true),
        (&plain, &platform, true),
        (&platform, &plain, true),
        (&plain, &transitive, false),
        (&plain, &other, false),
        (&other, &plain, false),
    ] {
        // A modular multi-release JAR may place its first descriptor under META-INF/versions.
        for first in [
            "module-info.class",
            "META-INF/versions/11/module-info.class",
        ] {
            let archive = work.path().join("demo.jar");
            let mut zip = ZipWriter::new(fs::File::create(&archive)?);
            let options = SimpleFileOptions::default();
            zip.start_file("META-INF/MANIFEST.MF", options)?;
            zip.write_all(b"Manifest-Version: 1.0\r\nMulti-Release: true\r\n\r\n")?;
            zip.start_file(first, options)?;
            zip.write_all(base)?;
            zip.start_file("META-INF/versions/21/module-info.class", options)?;
            zip.write_all(overlay)?;
            zip.finish()?;
            let args = [
                "--validate",
                "--file",
                archive.to_str().ok_or("archive path")?,
            ];
            let reference = run_tool(&bin, "jar", &args)?;
            assert_eq!(
                reference.status.success(),
                valid,
                "{}",
                String::from_utf8_lossy(&reference.stderr)
            );
            let (code, _, err) = run_cli(&args);
            assert_eq!(code == EXIT_OK, valid, "{first}: {err}");
        }
    }
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn new_versioned_classes_respect_module_package_visibility() -> TestResult {
    use std::io::Write;
    use zip::ZipWriter;
    use zip::write::SimpleFileOptions;

    let Some(bin) = find_openjdk25_bin() else {
        return Ok(());
    };
    let work = create_tempdir()?;
    let root = work.path();
    let descriptor = root.join("module-info.java");
    fs::write(&descriptor, "module example { exports api; opens spi; }")?;
    let mut args = vec![descriptor];
    for pkg in ["api", "spi", "impl"] {
        fs::create_dir_all(root.join(pkg))?;
        for (name, visibility) in [("Anchor", "public"), ("Extra", "public"), ("Helper", "")] {
            let path = root.join(pkg).join(format!("{name}.java"));
            fs::write(
                &path,
                format!("package {pkg}; {visibility} class {name} {{}}"),
            )?;
            args.push(path);
        }
    }
    let compilation = Command::new(ristretto_test_util::jdk::tool_in_bin(&bin, "javac"))
        .args(["--release", "11"])
        .args(&args)
        .output()?;
    assert!(
        compilation.status.success(),
        "{}",
        String::from_utf8_lossy(&compilation.stderr)
    );
    let packaged = root.join("base.jar");
    let mut jar = Command::new(ristretto_test_util::jdk::tool_in_bin(&bin, "jar"));
    jar.args(["--create", "--file"]).arg(&packaged);
    for name in [
        "module-info.class",
        "api/Anchor.class",
        "spi/Anchor.class",
        "impl/Anchor.class",
    ] {
        jar.arg("-C").arg(root).arg(name);
    }
    let output = jar.output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut base = zip::ZipArchive::new(fs::File::open(packaged)?)?;
    let mut descriptor_with_packages = Vec::new();
    std::io::Read::read_to_end(
        &mut base.by_name("module-info.class")?,
        &mut descriptor_with_packages,
    )?;
    let bare_descriptor = fs::read(root.join("module-info.class"))?;
    for (pkg, class, descriptor, valid) in [
        ("api", "Extra", &descriptor_with_packages, false),
        ("spi", "Extra", &descriptor_with_packages, false),
        ("impl", "Extra", &descriptor_with_packages, true),
        ("impl", "Anchor", &descriptor_with_packages, true),
        ("impl", "Extra", &bare_descriptor, false),
        ("api", "Helper", &bare_descriptor, true),
    ] {
        let path = root.join("versioned.jar");
        let options = SimpleFileOptions::default();
        let mut zip = ZipWriter::new(fs::File::create(&path)?);
        zip.start_file("META-INF/MANIFEST.MF", options)?;
        zip.write_all(b"Manifest-Version: 1.0\r\nMulti-Release: true\r\n\r\n")?;
        zip.start_file("module-info.class", options)?;
        zip.write_all(descriptor)?;
        for name in ["api/Anchor.class", "spi/Anchor.class", "impl/Anchor.class"] {
            zip.start_file(name, options)?;
            zip.write_all(&fs::read(root.join(name))?)?;
        }
        let entry = format!("{pkg}/{class}.class");
        zip.start_file(format!("META-INF/versions/11/{entry}"), options)?;
        zip.write_all(&fs::read(root.join(&entry))?)?;
        drop(zip.finish()?);
        assert_versioned_class_validation(&bin, &path, &entry, valid)?;
    }
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
fn assert_versioned_class_validation(
    bin: &Path,
    path: &Path,
    entry: &str,
    valid: bool,
) -> TestResult {
    let reference = run_tool(
        bin,
        "jar",
        &["--validate", "--file", path.to_str().ok_or("jar path")?],
    )?;
    assert_eq!(
        reference.status.success(),
        valid,
        "{entry}: {}",
        String::from_utf8_lossy(&reference.stderr)
    );
    let report = validate_jar(path)?;
    assert_eq!(report.is_valid(), valid, "{entry}: {report:?}");
    if valid {
        let (status, out, err) =
            run_cli(&["--validate", "--file", path.to_str().ok_or("jar path")?]);
        assert_eq!(status, EXIT_OK);
        assert_eq!(out.as_bytes(), reference.stdout);
        assert_eq!(
            err,
            String::from_utf8_lossy(&reference.stderr).replace("\r\n", "\n")
        );
    }
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn versioned_class_member_modifiers_and_exceptions_match_openjdk() -> TestResult {
    use std::io::Write;
    use zip::{ZipWriter, write::SimpleFileOptions};

    let Some(bin) = find_openjdk25_bin() else {
        return Ok(());
    };
    let dir = create_tempdir()?;
    let source = dir.path().join("Api.java");
    let compile = |field: &str,
                   method: &str,
                   exceptions: &str,
                   body: &str|
     -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        fs::write(
            &source,
            format!(
                "public class Api {{ public {field} int count; public {method} int value() throws {exceptions} {{ {body} }} }}"
            ),
        )?;
        let result = run_tool(
            &bin,
            "javac",
            &["--release", "11", source.to_str().ok_or("source path")?],
        )?;
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        Ok(fs::read(dir.path().join("Api.class"))?)
    };
    let exceptions = "java.io.IOException, java.sql.SQLException";
    let base = compile("volatile", "synchronized", exceptions, "return 1;")?;
    for (field, method, thrown, valid) in [
        (
            "volatile",
            "synchronized",
            "java.sql.SQLException, java.io.IOException",
            true,
        ),
        ("volatile", "synchronized", "java.io.IOException", false),
        ("volatile", "", exceptions, false),
        ("", "synchronized", exceptions, false),
    ] {
        let versioned = compile(field, method, thrown, "return 2;")?;
        let archive = dir.path().join("release.jar");
        let mut writer = ZipWriter::new(fs::File::create(&archive)?);
        let options = SimpleFileOptions::default();
        writer.start_file("META-INF/MANIFEST.MF", options)?;
        writer.write_all(b"Manifest-Version: 1.0\r\nMulti-Release: true\r\n\r\n")?;
        writer.start_file("Api.class", options)?;
        writer.write_all(&base)?;
        writer.start_file("META-INF/versions/11/Api.class", options)?;
        writer.write_all(&versioned)?;
        drop(writer.finish()?);
        let reference = run_tool(
            &bin,
            "jar",
            &[
                "--validate",
                "--file",
                archive.to_str().ok_or("archive path")?,
            ],
        )?;
        assert_eq!(
            reference.status.success(),
            valid,
            "{field} {method} throws {thrown}: {}",
            String::from_utf8_lossy(&reference.stderr)
        );
        let report = validate_jar(&archive)?;
        assert_eq!(
            report.is_valid(),
            valid,
            "{field} {method} throws {thrown}: {report:?}"
        );
    }
    Ok(())
}

#[test]
fn verbose_archive_streams_preserve_existing_entries_and_replace_requested_files() -> TestResult {
    let dir = create_tempdir()?;
    let root = dir.path().to_str().ok_or("non-UTF-8 test directory")?;
    fs::write(dir.path().join("keep"), b"unchanged")?;
    fs::write(dir.path().join("replace"), b"old")?;
    let (code, bytes, err) = run_cli_bytes(&["cv", "-C", root, "keep", "-C", root, "replace"], &[]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(err.is_empty(), "{err}");

    fs::write(dir.path().join("replace"), b"updated")?;
    fs::write(dir.path().join("extra"), b"new")?;
    let (code, updated, err) = run_cli_bytes(
        &[
            "--update",
            "--verbose",
            "--no-compress",
            "-C",
            root,
            "replace",
            "-C",
            root,
            "extra",
        ],
        &bytes,
    );
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(err.is_empty(), "{err}");

    let mut archive = zip::ZipArchive::new(Cursor::new(updated))?;
    for (name, contents, compression) in [
        ("keep", "unchanged", zip::CompressionMethod::Deflated),
        ("replace", "updated", zip::CompressionMethod::Stored),
        ("extra", "new", zip::CompressionMethod::Stored),
    ] {
        let mut entry = archive.by_name(name)?;
        assert_eq!(entry.compression(), compression, "{name}");
        let mut actual = String::new();
        std::io::Read::read_to_string(&mut entry, &mut actual)?;
        assert_eq!(actual, contents, "{name}");
    }
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn describe_module_selects_versioned_descriptors_from_files_and_streams() -> TestResult {
    use std::io::Write;
    use std::process::Stdio;
    use zip::{ZipWriter, write::SimpleFileOptions};

    let Some(bin) = find_openjdk25_bin() else {
        return Ok(());
    };
    let work = create_tempdir()?;
    let source = work.path().join("module-info.java");
    fs::write(&source, "module demo {}")?;
    let compile = |version: &str| -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        let output = run_tool(
            &bin,
            "javac",
            &[
                "--release",
                version,
                "--module-version",
                version,
                "-d",
                work.path().to_str().ok_or("classes path")?,
                source.to_str().ok_or("source path")?,
            ],
        )?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(fs::read(work.path().join("module-info.class"))?)
    };
    let base = compile("9")?;
    let v17 = compile("17")?;
    let v25 = compile("25")?;

    let path = work.path().join("demo #archive.jar");
    let path_arg = path.to_str().ok_or("archive path")?;
    for (with_root, manifest_flag) in [(true, true), (false, true), (false, false)] {
        let mut archive = ZipWriter::new(fs::File::create(&path)?);
        let options = SimpleFileOptions::default();
        archive.start_file("META-INF/MANIFEST.MF", options)?;
        write!(
            archive,
            "Manifest-Version: 1.0\r\nMulti-Release: {manifest_flag}\r\n\r\n"
        )?;
        for (bytes, entry) in [
            (&v25, "META-INF/versions/25/module-info.class"),
            (&v17, "META-INF/versions/17/module-info.class"),
        ] {
            archive.start_file(entry, options)?;
            archive.write_all(bytes)?;
        }
        if with_root {
            archive.start_file("module-info.class", options)?;
            archive.write_all(&base)?;
        }
        archive.finish()?;
        for release in [None, Some("9"), Some("21"), Some("25")] {
            for from_stdin in [false, true] {
                let mut args = vec!["--describe-module"];
                if !from_stdin {
                    args.extend(["--file", path_arg]);
                }
                if let Some(v) = release {
                    args.extend(["--release", v]);
                }
                let mut oracle = Command::new(ristretto_test_util::jdk::tool_in_bin(&bin, "jar"));
                oracle.args(&args);
                if from_stdin {
                    oracle.stdin(Stdio::from(fs::File::open(&path)?));
                }
                let expected = oracle.output()?;
                let (status, stdout, stderr) = run_cli_bytes(&args, &fs::read(&path)?);
                assert_eq!(expected.status.code(), Some(i32::from(status)));
                assert_eq!(
                    String::from_utf8(stdout)?,
                    String::from_utf8(expected.stdout)?.replace("\r\n", "\n"),
                    "{args:?}"
                );
                assert_eq!(
                    stderr,
                    String::from_utf8(expected.stderr)?.replace("\r\n", "\n"),
                    "{args:?}"
                );
            }
        }
    }
    Ok(())
}

#[test]
fn cli_rejects_missing_or_incompatible_option_values() {
    for (args, diagnostic) in [
        (&["-J"][..], "invalid use of option: -J"),
        (&["create"], "unrecognized option : create"),
        (&["-cf"], "option -f requires an argument"),
        (
            &["--create", "--file"],
            "option --file requires an argument",
        ),
        (&["--create=true"], "does not accept an argument"),
        (
            &["--create", "--release", "latest"],
            "release latest not valid",
        ),
        (
            &["--create", "-C", "classes"],
            "-C requires a directory and file argument",
        ),
    ] {
        let (code, stdout, stderr) = run_cli(args);
        assert_eq!(code, EXIT_ERROR, "{args:?}");
        assert!(stdout.is_empty(), "{args:?}: {stdout}");
        assert!(stderr.contains(diagnostic), "{args:?}: {stderr}");
    }
}

#[test]
fn compact_extract_honors_keep_old_files_in_the_requested_directory() -> TestResult {
    let dir = create_tempdir()?;
    fs::write(dir.path().join("-notes"), b"archive contents")?;
    let source = dir.path().to_str().expect("UTF-8 test directory");
    let (code, bytes, stderr) = run_cli_bytes(
        &["--create", "--no-manifest", "-C", source, "./-notes"],
        &[],
    );
    assert_eq!(code, EXIT_OK, "{stderr}");
    let (code, stdout, stderr) = run_cli_bytes(&["t"], &bytes);
    assert_eq!(code, EXIT_OK, "{stderr}");
    assert_eq!(String::from_utf8(stdout)?.trim(), "-notes");

    let extracted = dir.path().join("extracted");
    fs::create_dir_all(&extracted)?;
    let dest = extracted.to_str().expect("UTF-8 test directory");
    let entry = extracted.join("-notes");
    fs::write(&entry, b"local edits")?;
    let (code, _, stderr) = run_cli_bytes(&["xk", "-C", dest], &bytes);
    assert_eq!(code, EXIT_OK, "{stderr}");
    assert_eq!(fs::read(&entry)?, b"local edits");
    let (code, _, stderr) = run_cli_bytes(&["x", "-C", dest], &bytes);
    assert_eq!(code, EXIT_OK, "{stderr}");
    assert_eq!(fs::read(&entry)?, b"archive contents");
    Ok(())
}

struct FailingWriter;

impl std::io::Write for FailingWriter {
    fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
        Err(std::io::Error::new(
            std::io::ErrorKind::BrokenPipe,
            "simulated write failure",
        ))
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Err(std::io::Error::new(
            std::io::ErrorKind::BrokenPipe,
            "simulated flush failure",
        ))
    }
}

fn run_cli_failing_stdout(args: &[&str], input: &[u8]) -> (u8, String) {
    let owned: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
    let mut stdin = Cursor::new(input);
    let mut stdout = FailingWriter;
    let mut stderr = Vec::new();
    let code = run(&owned, &mut stdin, &mut stdout, &mut stderr);
    (code, String::from_utf8_lossy(&stderr).into_owned())
}

fn build_minimal_module_info_bytes(name: &str) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    use ristretto_classfile::attributes::{Attribute, ModuleAccessFlags, ModuleAttribute};
    use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, JAVA_25};

    let mut cp = ConstantPool::default();
    let this_class = cp.add_class("module-info")?;
    let mod_idx = cp.add_module(name)?;
    let attr_name = cp.add_utf8("Module")?;
    let cf = ClassFile {
        version: JAVA_25,
        constant_pool: cp,
        access_flags: ClassAccessFlags::MODULE,
        this_class,
        attributes: vec![Attribute::Module {
            name_index: attr_name,
            module: Box::new(ModuleAttribute {
                module_name_index: mod_idx,
                flags: ModuleAccessFlags::empty(),
                version_index: 0,
                requires: vec![],
                exports: vec![],
                opens: vec![],
                uses: vec![],
                provides: vec![],
            }),
        }],
        ..ClassFile::default()
    };
    let mut bytes = Vec::new();
    cf.to_bytes(&mut bytes)?;
    Ok(bytes)
}

#[test]
fn cli_create_list_extract_validate_and_index_error_paths() -> TestResult {
    let dir = create_tempdir()?;
    let root = dir.path();
    let sample = root.join("sample.txt");
    fs::write(&sample, b"hello")?;
    let root_str = root.to_str().ok_or("non-utf8")?;

    let bad_mf = root.join("bad.mf");
    fs::write(&bad_mf, b"Bad Header!: value\n")?;
    let bad_mf_str = bad_mf.to_str().ok_or("non-utf8")?;

    let out_jar = root.join("out.jar");
    let out_str = out_jar.to_str().ok_or("non-utf8")?;

    let (code, plain_jar, err) = run_cli_bytes(&["-c", "-C", root_str, "sample.txt"], &[]);
    assert_eq!(code, EXIT_OK, "{err}");
    let (code, _, err) = run_cli_bytes(&["-d"], &plain_jar);
    assert_eq!(code, EXIT_OK);
    assert!(err.contains("Module descriptor not found"));

    // Error paths across argfile, describe, create, extract, index, and validate.
    let blocked_path = sample.join("sub/blocked.jar");
    let blocked_str = blocked_path.to_str().ok_or("non-utf8")?;
    for args in [
        &["@/definitely/nonexistent/argfile.list"][..],
        &["-d", "-f", "/definitely/nonexistent.jar"][..],
        &["-c", "-f", out_str, "-m", "/nonexistent.mf"][..],
        &["-c", "-f", out_str, "-m", bad_mf_str][..],
        &["-c", "-f", out_str, "/definitely/missing_input.txt"][..],
        &[
            "-c",
            "-f",
            out_str,
            "--module-version",
            "1.0",
            "-C",
            root_str,
            "sample.txt",
        ][..],
        &["-c", "-f", blocked_str, "-C", root_str, "sample.txt"][..],
        &["-c", "-f", root_str, "-C", root_str, "sample.txt"][..],
        &["-x", "-f", "/definitely/nonexistent.jar"][..],
        &["-i", "/definitely/nonexistent.jar"][..],
        &["--validate", "-f", "/definitely/nonexistent.jar"][..],
    ] {
        let (code, _, err) = run_cli(args);
        assert_eq!(code, EXIT_ERROR, "{args:?}");
        assert_ne!(err, "", "{args:?}");
    }

    // Invalid multi-release JAR streaming to stdout (no -f).
    fs::write(root.join("Bad.class"), b"not-a-class")?;
    let (code, _, err) =
        run_cli_bytes(&["-c", "--release", "11", "-C", root_str, "Bad.class"], &[]);
    assert_eq!(code, EXIT_ERROR);
    assert!(err.contains("invalid class file"));

    // Failing stdout writer on create and list.
    let (code, err) = run_cli_failing_stdout(&["-c", "-C", root_str, "sample.txt"], &[]);
    assert_eq!(code, EXIT_ERROR);
    assert!(err.contains("simulated write failure"));

    let (code, err) = run_cli_failing_stdout(&["-t"], &plain_jar);
    assert_eq!(code, EXIT_ERROR);
    assert!(err.contains("simulated write failure"));

    // List and validate on invalid ZIP bytes from stdin.
    let (code, _, err) = run_cli_bytes(&["-t"], b"not a zip");
    assert_eq!(code, EXIT_ERROR);
    assert_ne!(err, "");

    let (code, _, err) = run_cli_bytes(&["--validate"], b"not a zip");
    assert_eq!(code, EXIT_ERROR);
    assert_ne!(err, "");

    // Extract with default target dir (".") and a non-matching filter writes nothing to disk.
    let (code, _, err) = run_cli_bytes(&["-x", "does_not_exist_entry"], &plain_jar);
    assert_eq!(code, EXIT_OK, "{err}");
    Ok(())
}

#[test]
fn cli_update_error_paths_and_hash_modules() -> TestResult {
    let dir = create_tempdir()?;
    let root = dir.path();
    let root_str = root.to_str().ok_or("non-utf8")?;
    fs::write(root.join("a.txt"), b"a")?;

    let valid_jar = root.join("valid.jar");
    let valid_str = valid_jar.to_str().ok_or("non-utf8")?;
    let (code, _, err) = run_cli(&["-c", "-f", valid_str, "-C", root_str, "a.txt"]);
    assert_eq!(code, EXIT_OK, "{err}");

    let bad_mf = root.join("bad.mf");
    fs::write(&bad_mf, b"Bad Header!: x\n")?;
    let conflict_mf = root.join("main.mf");
    fs::write(&conflict_mf, b"Main-Class: first.Main\n")?;

    for args in [
        &["-u", "-f", "/definitely/nonexistent.jar", "-e", "Main"][..],
        &["-u", "-f", valid_str, "-m", "/definitely/missing.mf"][..],
        &[
            "-u",
            "-f",
            valid_str,
            "-m",
            bad_mf.to_str().ok_or("non-utf8")?,
        ][..],
        &["-u", "-f", valid_str, "/definitely/missing_input.txt"][..],
        &[
            "-u",
            "-f",
            valid_str,
            "-m",
            conflict_mf.to_str().ok_or("non-utf8")?,
            "-e",
            "other.Main",
        ][..],
        &["-u", "-f", valid_str, "--module-version", "1.0"][..],
    ] {
        let (code, _, err) = run_cli(args);
        assert_eq!(code, EXIT_ERROR, "{args:?}");
        assert_ne!(err, "", "{args:?}");
    }

    // Update with --hash-modules on a modular JAR exercises CLI hash_modules wiring.
    let mod_jar = root.join("mod.jar");
    let mod_str = mod_jar.to_str().ok_or("non-utf8")?;
    fs::write(
        root.join("module-info.class"),
        build_minimal_module_info_bytes("demo.mod")?,
    )?;
    let (code, _, err) = run_cli(&["-c", "-f", mod_str, "-C", root_str, "module-info.class"]);
    assert_eq!(code, EXIT_OK, "{err}");
    let (code, _, err) = run_cli(&[
        "-u",
        "-f",
        mod_str,
        "--hash-modules",
        r"demo\..*",
        "-p",
        root_str,
    ]);
    assert_eq!(code, EXIT_OK, "{err}");

    // Streaming update to FailingWriter stdout.
    let jar_bytes = fs::read(&valid_jar)?;
    let (code, err) = run_cli_failing_stdout(&["-u", "-e", "com.Main"], &jar_bytes);
    assert_eq!(code, EXIT_ERROR);
    assert!(err.contains("simulated write failure"));

    // Read-only JAR file makes fs::write fail on update (Unix non-root).
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let ro_jar = root.join("readonly.jar");
        fs::write(&ro_jar, &jar_bytes)?;
        fs::set_permissions(&ro_jar, fs::Permissions::from_mode(0o444))?;
        let (code, _, _err) = run_cli(&[
            "-u",
            "-f",
            ro_jar.to_str().ok_or("non-utf8")?,
            "-e",
            "com.Main",
        ]);
        fs::set_permissions(&ro_jar, fs::Permissions::from_mode(0o644))?;
        assert_eq!(code, EXIT_ERROR);
    }
    Ok(())
}

#[test]
fn cli_flag_parsing_clusters_separators_and_edge_cases() -> TestResult {
    let dir = create_tempdir()?;
    let root = dir.path();
    let root_str = root.to_str().ok_or("non-utf8")?;
    fs::write(root.join("item.txt"), b"item")?;

    // Unrecognized single-dash multi-letter option, invalid --warn-if-resolved.
    let (code, _, err) = run_cli(&["-xyz"]);
    assert_eq!(code, EXIT_ERROR);
    assert!(err.contains("unrecognized option : -xyz"));

    let (code, _, err) = run_cli(&["-c", "--warn-if-resolved", "bogus"]);
    assert_eq!(code, EXIT_ERROR);
    assert!(err.contains("invalid value for --warn-if-resolved"));

    // Dangling -C with --help succeeds cleanly (ignored for help modes).
    let (code, out, _) = run_cli(&["-C", root_str, "--help"]);
    assert_eq!(code, EXIT_OK);
    assert!(out.contains("--create"));

    // Help flag inside short cluster and repeated same mode (-c -c).
    let (code, out, _) = run_cli(&["hv"]);
    assert_eq!(code, EXIT_OK);
    assert!(out.contains("--create"));

    let first_jar = root.join("cluster.jar");
    let first_jar_str = first_jar.to_str().ok_or("non-utf8")?;

    // Create using standalone -P, repeated -c, and -- literal separator.
    let (code, _, err) = run_cli(&[
        "-c",
        "-c",
        "-P",
        "-f",
        first_jar_str,
        "-C",
        root_str,
        "--",
        "item.txt",
    ]);
    assert_eq!(code, EXIT_OK, "{err}");

    // Short clusters for cPf, cpf, uf, df, iv.
    let preserve_jar = root.join("cluster_preserve.jar");
    let preserve_jar_str = preserve_jar.to_str().ok_or("non-utf8")?;
    let (code, _, err) = run_cli(&["cPf", preserve_jar_str, "-C", root_str, "item.txt"]);
    assert_eq!(code, EXIT_OK, "{err}");

    let modpath_jar = root.join("cluster_modpath.jar");
    let modpath_jar_str = modpath_jar.to_str().ok_or("non-utf8")?;
    let (code, _, err) = run_cli(&["cpf", root_str, modpath_jar_str, "-C", root_str, "item.txt"]);
    assert_eq!(code, EXIT_OK, "{err}");

    let (code, _, err) = run_cli(&["uf", modpath_jar_str, "-e", "com.ClusterMain"]);
    assert_eq!(code, EXIT_OK, "{err}");

    let (code, out, err) = run_cli(&["df", modpath_jar_str]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(out.contains("cluster.modpath automatic"));

    let (code, _, err) = run_cli(&["iv", modpath_jar_str]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(err.contains("deprecated"));

    // Dangling `-C dir` appearing BEFORE `-x` extracts into `dir`.
    let ext_dir = root.join("before_x");
    let (code, _, err) = run_cli(&[
        "-C",
        ext_dir.to_str().ok_or("non-utf8")?,
        "-x",
        "-f",
        modpath_jar_str,
    ]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert_eq!(fs::read(ext_dir.join("item.txt"))?, b"item");
    Ok(())
}
