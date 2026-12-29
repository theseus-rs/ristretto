//! Integration tests for the `ristretto_jdeprscan` `OpenJDK` 25 compatible CLI and differential
//! parity checks against local `OpenJDK` 25 `jdeprscan` when installed.

use ristretto_jdeprscan::DeprecatedCatalog;
#[cfg(not(target_family = "wasm"))]
use ristretto_jdeprscan::DeprecatedKind;
use ristretto_jdeprscan::cli::{EXIT_ERROR, EXIT_OK, run};
#[cfg(not(target_family = "wasm"))]
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write;
#[cfg(not(target_family = "wasm"))]
use std::path::{Path, PathBuf};
#[cfg(not(target_family = "wasm"))]
use std::process::Command;
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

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

#[test]
fn cli_help_version_list_and_error_exit_codes() {
    // No arguments -> short usage on stderr, exit 1
    let (code, out, err) = run_cli(&[]);
    assert_eq!(EXIT_ERROR, code);
    assert_eq!(out, "");
    assert!(err.contains("Usage: jdeprscan [options] {dir|jar|class} ..."));

    // Help flags -> full help on stdout, exit 0
    for flag in ["-?", "-h", "--help"] {
        let (code, out, err) = run_cli(&[flag]);
        assert_eq!(EXIT_OK, code, "flag {flag}");
        assert!(out.contains("java.lang.Thread$State"));
        assert!(out.contains("--for-removal"));
        assert_eq!(err, "");
    }

    // -J passthrough works with help and list
    let (code, out, err) = run_cli(&["-J-Xmx128m", "--help"]);
    assert_eq!(EXIT_OK, code);
    assert!(out.contains("Usage: jdeprscan"));
    assert_eq!(err, "");

    // Version flags -> stdout, exit 0
    let (code, out, err) = run_cli(&["--version"]);
    assert_eq!(EXIT_OK, code);
    assert!(out.trim().starts_with("25."));
    assert_eq!(err, "");

    let (code, out, err) = run_cli(&["--full-version"]);
    assert_eq!(EXIT_OK, code);
    assert!(out.contains("ristretto"));
    assert_eq!(err, "");

    // --list and -l -> exit 0
    for args in [
        &["-l"][..],
        &["--list", "--release", "8"][..],
        &["--list", "--release", "11"][..],
        &["--list", "--for-removal", "--release", "25"][..],
    ] {
        let (code, out, err) = run_cli(args);
        assert_eq!(EXIT_OK, code, "args {args:?}");
        assert_ne!(out, "");
        assert_eq!(err, "");
    }

    // Invalid option combinations -> short usage on stderr, exit 1
    for bad in [
        &["--unknown-flag"][..],
        &["-J"][..],
        &["--for-removal", "--release", "6", "--list"][..],
        &["--for-removal", "--release", "7", "--list"][..],
        &["--for-removal", "--release", "8", "--list"][..],
        &["--for-removal", "--release", "8", "Foo.class"][..],
        &["--release", "7", "--list"][..],
        &["--release", "26", "--list"][..],
        &["--release", "abc", "--list"][..],
        &["--release"][..],
        &["--class-path"][..],
        &["--list", "Foo.class"][..],
        &["-l", "some.jar"][..],
    ] {
        let (code, out, err) = run_cli(bad);
        assert_eq!(EXIT_ERROR, code, "expected EXIT_ERROR for {bad:?}");
        assert_eq!(out, "", "expected empty stdout for {bad:?}");
        assert!(
            err.contains("Usage: jdeprscan [options] {dir|jar|class} ..."),
            "expected usage on stderr for {bad:?}, got: {err}"
        );
    }

    // Nonexistent .jar / .class -> `error: cannot find file ...`, exit 1
    let (code, _out, err) = run_cli(&["/definitely/missing/demo.jar"]);
    assert_eq!(EXIT_ERROR, code);
    assert_eq!(
        err,
        "error: cannot find file /definitely/missing/demo.jar\n"
    );

    let (code, _out, err) = run_cli(&["/definitely/missing/Demo.class"]);
    assert_eq!(EXIT_ERROR, code);
    assert_eq!(
        err,
        "error: cannot find file /definitely/missing/Demo.class\n"
    );

    // Nonexistent class name -> `error: cannot find class ...`, exit 1
    let (code, _out, err) = run_cli(&["com.example.NoSuch$Nested"]);
    assert_eq!(EXIT_ERROR, code);
    assert_eq!(err, "error: cannot find class com/example/NoSuch$Nested\n");
}

#[test]
fn cli_scans_class_dir_jar_and_custom_catalog_loaders() {
    let dir = create_tempdir().unwrap();
    let min_bytes = include_bytes!("../../../classes/Minimum.class");

    // Empty directory -> header only, exit 0
    let empty_dir = dir.path().join("empty");
    fs::create_dir_all(&empty_dir).unwrap();
    let (code, out, err) = run_cli(&[empty_dir.to_str().unwrap()]);
    assert_eq!(EXIT_OK, code);
    assert_eq!(out, format!("Directory {}:\n", empty_dir.display()));
    assert_eq!(err, "");

    // Clean class file in directory + JAR
    let classes_dir = dir.path().join("classes");
    fs::create_dir_all(&classes_dir).unwrap();
    let min_path = classes_dir.join("Minimum.class");
    fs::write(&min_path, min_bytes).unwrap();

    let (code, out, err) = run_cli(&["-v", min_path.to_str().unwrap()]);
    assert_eq!(EXIT_OK, code);
    assert_eq!(out, "Processing class Minimum...\n");
    assert_eq!(err, "");

    // Class name lookup via --class-path
    let (code, out, err) = run_cli(&[
        "-v",
        "--class-path",
        classes_dir.to_str().unwrap(),
        "Minimum",
    ]);
    assert_eq!(EXIT_OK, code);
    assert_eq!(out, "Processing class Minimum...\n");
    assert_eq!(err, "");

    // JAR archive
    let jar_path = dir.path().join("clean.jar");
    {
        let file = File::create(&jar_path).unwrap();
        let mut zip = ZipWriter::new(file);
        let opts = SimpleFileOptions::default();
        zip.start_file("Minimum.class", opts).unwrap();
        zip.write_all(min_bytes).unwrap();
        zip.finish().unwrap();
    }
    let (code, out, err) = run_cli(&["-v", jar_path.to_str().unwrap()]);
    assert_eq!(EXIT_OK, code);
    assert_eq!(
        out,
        format!(
            "Jar file {}:\nProcessing class Minimum...\n",
            jar_path.display()
        )
    );
    assert_eq!(err, "");

    // Custom catalog loaders (directory and JAR)
    let dir_catalog = DeprecatedCatalog::from_directory(&classes_dir).unwrap();
    assert!(dir_catalog.is_empty());
    let jar_catalog = DeprecatedCatalog::from_jar(&jar_path).unwrap();
    assert!(jar_catalog.is_empty());

    // Corrupt .class and corrupt .jar -> exit 1
    let bad_cls = dir.path().join("Corrupt.class");
    fs::write(&bad_cls, b"not bytecode").unwrap();
    let (code, _out, err) = run_cli(&[bad_cls.to_str().unwrap()]);
    assert_eq!(EXIT_ERROR, code);
    assert!(err.starts_with("error: "));

    let bad_jar = dir.path().join("corrupt.jar");
    fs::write(&bad_jar, b"not a zip").unwrap();
    let (code, _out, err) = run_cli(&[bad_jar.to_str().unwrap()]);
    assert_eq!(EXIT_ERROR, code);
    assert!(err.starts_with("error: "));
}

struct FailingWriter;

impl Write for FailingWriter {
    fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
        Err(std::io::Error::other("simulated write error"))
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn cli_reports_error_on_stdout_write_failure() {
    for args in [
        &["--help"][..],
        &["--version"][..],
        &["--full-version"][..],
        &["--list", "--release", "25"][..],
    ] {
        let owned: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
        let mut stderr = Vec::new();
        let code = run(&owned, &mut FailingWriter, &mut stderr);
        assert_eq!(EXIT_ERROR, code, "args={args:?}");
        assert!(String::from_utf8_lossy(&stderr).contains("simulated write error"));
    }

    let dir = create_tempdir().unwrap();
    let min_path = dir.path().join("Minimum.class");
    fs::write(&min_path, include_bytes!("../../../classes/Minimum.class")).unwrap();
    let owned = vec!["-v".to_string(), min_path.to_str().unwrap().to_string()];
    let mut stderr = Vec::new();
    let code = run(&owned, &mut FailingWriter, &mut stderr);
    assert_eq!(EXIT_ERROR, code);
    assert!(String::from_utf8_lossy(&stderr).contains("simulated write error"));
}

#[test]
fn cli_error_paths_and_argument_edge_cases() {
    let dir = create_tempdir().unwrap();
    let min_bytes = include_bytes!("../../../classes/Minimum.class");

    // `-v` with no targets -> EXIT_ERROR
    let (code, _, err) = run_cli(&["-v"]);
    assert_eq!(EXIT_ERROR, code);
    assert!(err.contains("Usage: jdeprscan"));

    // `--` separator and empty `--class-path ""`
    let min_path = dir.path().join("Minimum.class");
    fs::write(&min_path, min_bytes).unwrap();
    let (code, _, err) = run_cli(&["--class-path", "", "--", min_path.to_str().unwrap()]);
    assert_eq!(EXIT_OK, code, "err={err}");

    // Directory containing a corrupt .class file
    let bad_dir = dir.path().join("bad_dir");
    fs::create_dir_all(&bad_dir).unwrap();
    fs::write(bad_dir.join("Corrupt.class"), b"not a class").unwrap();
    let (code, _, err) = run_cli(&[bad_dir.to_str().unwrap()]);
    assert_eq!(EXIT_ERROR, code);
    assert!(err.contains("error:"));

    // Class name resolved via --class-path whose .class bytes are corrupt
    let (code, _, err) = run_cli(&["--class-path", bad_dir.to_str().unwrap(), "Corrupt"]);
    assert_eq!(EXIT_ERROR, code);
    assert!(err.contains("error:"));

    // JAR containing a corrupt .class file
    let bad_jar = dir.path().join("bad_entry.jar");
    {
        let file = File::create(&bad_jar).unwrap();
        let mut zip = ZipWriter::new(file);
        let opts = SimpleFileOptions::default();
        zip.start_file("Bad.class", opts).unwrap();
        zip.write_all(b"corrupt").unwrap();
        zip.finish().unwrap();
    }
    let (code, _, err) = run_cli(&[bad_jar.to_str().unwrap()]);
    assert_eq!(EXIT_ERROR, code);
    assert!(err.contains("error:"));

    // Directory containing a broken symlink `.class` triggers load_directory_classes I/O error
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let sym_dir = dir.path().join("sym_dir");
        fs::create_dir_all(&sym_dir).unwrap();
        std::os::unix::fs::symlink(
            dir.path().join("nonexistent_target"),
            sym_dir.join("Broken.class"),
        )
        .unwrap();
        let (code, _, err) = run_cli(&[sym_dir.to_str().unwrap()]);
        assert_eq!(EXIT_ERROR, code);
        assert!(err.contains("error:"));

        // Unreadable .class file triggers fs::read error in single-class branch (for non-root)
        let locked = dir.path().join("Locked.class");
        fs::write(&locked, min_bytes).unwrap();
        let _ = fs::set_permissions(&locked, fs::Permissions::from_mode(0o000));
        let _ = run_cli(&[locked.to_str().unwrap()]);
        let _ = fs::set_permissions(&locked, fs::Permissions::from_mode(0o644));
    }
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn cli_binary_jdk_home_discovery_paths() {
    let dir = create_tempdir().unwrap();
    let our_bin = PathBuf::from(env!("CARGO_BIN_EXE_jdeprscan"));
    let min_path = dir.path().join("Minimum.class");
    fs::write(&min_path, include_bytes!("../../../classes/Minimum.class")).unwrap();
    let min_str = min_path.to_str().unwrap();

    // Build a minimal valid synthetic JImage file
    let mut writer = ristretto_jimage::ImageWriter::new();
    writer
        .add_resource(
            "/java.base/Minimum.class",
            include_bytes!("../../../classes/Minimum.class").to_vec(),
        )
        .unwrap();
    let jimage_bytes = writer.to_bytes().unwrap();

    // 1. RISTRETTO_JDK_25_HOME valid
    let jdk_env = dir.path().join("jdk_env");
    fs::create_dir_all(jdk_env.join("lib")).unwrap();
    fs::write(jdk_env.join("lib/modules"), &jimage_bytes).unwrap();
    let out = Command::new(&our_bin)
        .env("RISTRETTO_JDK_25_HOME", &jdk_env)
        .arg(min_str)
        .output()
        .unwrap();
    assert!(out.status.success());

    // 2. RISTRETTO_JDK_25_HOME & JAVA_HOME missing/invalid, HOME has no .ristretto dir
    let empty_home = dir.path().join("empty_home");
    fs::create_dir_all(&empty_home).unwrap();
    let out = Command::new(&our_bin)
        .env("RISTRETTO_JDK_25_HOME", &empty_home)
        .env("JAVA_HOME", &empty_home)
        .env("HOME", &empty_home)
        .arg(min_str)
        .output()
        .unwrap();
    assert!(out.status.success());

    // 3. HOME/.ristretto with a non-dir file AND preferred version "25"
    let pref_home = dir.path().join("pref_home");
    fs::create_dir_all(pref_home.join(".ristretto/linux-x64/25/lib")).unwrap();
    fs::write(pref_home.join(".ristretto/not_a_dir"), b"x").unwrap();
    fs::write(
        pref_home.join(".ristretto/linux-x64/25/lib/modules"),
        &jimage_bytes,
    )
    .unwrap();
    let out = Command::new(&our_bin)
        .env_remove("RISTRETTO_JDK_25_HOME")
        .env_remove("JAVA_HOME")
        .env("HOME", &pref_home)
        .arg(min_str)
        .output()
        .unwrap();
    assert!(out.status.success());

    // 4. HOME/.ristretto with only a non-preferred version "24" and a non-JDK sibling dir
    let alt_home = dir.path().join("alt_home");
    fs::create_dir_all(alt_home.join(".ristretto/linux-x64/24/lib")).unwrap();
    fs::create_dir_all(alt_home.join(".ristretto/linux-x64/not_a_jdk")).unwrap();
    fs::write(
        alt_home.join(".ristretto/linux-x64/24/lib/modules"),
        &jimage_bytes,
    )
    .unwrap();
    let out = Command::new(&our_bin)
        .env_remove("RISTRETTO_JDK_25_HOME")
        .env_remove("JAVA_HOME")
        .env("HOME", &alt_home)
        .arg(min_str)
        .output()
        .unwrap();
    assert!(out.status.success());
}

#[cfg(not(target_family = "wasm"))]
#[expect(
    clippy::expect_used,
    reason = "integration test helper fails immediately if a subprocess binary cannot spawn"
)]
fn run_bin(binary: &Path, args: &[&str]) -> (i32, String, String) {
    let output = Command::new(binary)
        .args(args)
        .output()
        .expect("failed to execute binary");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n"),
        String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n"),
    )
}

#[cfg(not(target_family = "wasm"))]
fn line_multiset(text: &str) -> BTreeMap<&str, usize> {
    let mut map = BTreeMap::new();
    for line in text.lines() {
        *map.entry(line).or_insert(0) += 1;
    }
    map
}

#[cfg(not(target_family = "wasm"))]
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "verifies full OpenJDK 25 differential parity across --list, --for-removal, scanning, overrides, MR JARs, --class-path, --verbose, and errors"
)]
fn differential_parity_against_openjdk25_jdeprscan() {
    let Some(jdk_home) = ristretto_test_util::jdk::find_openjdk_25_home(
        &["jdeprscan", "javac", "jar"],
        &["lib/modules"],
    ) else {
        return;
    };
    let jdk_bin = jdk_home.join("bin");
    let jdk_jdeprscan = ristretto_test_util::jdk::tool_in_bin(&jdk_bin, "jdeprscan");
    let jdk_javac = ristretto_test_util::jdk::tool_in_bin(&jdk_bin, "javac");
    let jdk_jar = ristretto_test_util::jdk::tool_in_bin(&jdk_bin, "jar");
    let our_jdeprscan = PathBuf::from(env!("CARGO_BIN_EXE_jdeprscan"));

    // Also verify `find_openjdk_25_tool("jdeprscan")` locates the same tool when JDK 25 is installed
    assert!(ristretto_test_util::jdk::find_openjdk_25_tool("jdeprscan").is_some());

    // 1. Verify `--list` exact multiset parity across releases 8, 11, 17, 21, 25 and `--for-removal`
    let list_cases: Vec<(&str, Vec<&str>)> = vec![
        ("--list --release 8", vec!["--list", "--release", "8"]),
        ("--list --release 11", vec!["--list", "--release", "11"]),
        ("--list --release 17", vec!["--list", "--release", "17"]),
        ("--list --release 21", vec!["--list", "--release", "21"]),
        ("--list --release 25", vec!["--list", "--release", "25"]),
        (
            "--list --for-removal --release 9",
            vec!["--list", "--for-removal", "--release", "9"],
        ),
        (
            "--list --for-removal --release 11",
            vec!["--list", "--for-removal", "--release", "11"],
        ),
        (
            "--list --for-removal --release 17",
            vec!["--list", "--for-removal", "--release", "17"],
        ),
        (
            "--list --for-removal --release 21",
            vec!["--list", "--for-removal", "--release", "21"],
        ),
        (
            "--list --for-removal --release 25",
            vec!["--list", "--for-removal", "--release", "25"],
        ),
    ];
    std::thread::scope(|scope| {
        for chunk in list_cases.chunks(3) {
            let jdk_ref = &jdk_jdeprscan;
            let our_ref = &our_jdeprscan;
            scope.spawn(move || {
                for (label, args) in chunk {
                    let (jdk_code, jdk_out, _) = run_bin(jdk_ref, args);
                    let (our_code, our_out, our_err) = run_bin(our_ref, args);
                    assert_eq!(jdk_code, 0, "jdk failed for {label}");
                    assert_eq!(our_code, 0, "our_err={our_err} for {label}");
                    assert_eq!(our_err, "", "unexpected stderr for {label}");
                    assert_eq!(
                        line_multiset(&jdk_out),
                        line_multiset(&our_out),
                        "{label} mismatch"
                    );
                }
            });
        }
    });

    // 2. Verify custom JImage catalog loading against live JDK 25 `lib/modules`
    let jimage_catalog = DeprecatedCatalog::from_jimage(&jdk_home.join("lib/modules")).unwrap();
    assert!(jimage_catalog.len() >= 700);
    let url_perm = jimage_catalog
        .find_type("java/net/URLPermission", true)
        .unwrap();
    assert_eq!(url_perm.kind, DeprecatedKind::Class);
    assert_eq!(url_perm.since, "25");
    assert!(url_perm.for_removal);

    // 3. Compile real Java 25 test fixtures covering every deprecation category
    let tmp = create_tempdir().unwrap();
    let root = tmp.path();
    let src = root.join("src/com/demo");
    let out = root.join("classes");
    fs::create_dir_all(&src).unwrap();
    fs::create_dir_all(&out).unwrap();

    fs::write(
        src.join("DeprCases.java"),
        r#"package com.demo;
import java.io.LineNumberInputStream;
import java.io.StringBufferInputStream;
import java.net.URL;
import java.security.AccessController;
import java.security.PrivilegedAction;
import java.util.Date;
import java.util.Locale;
import java.util.Observable;
import java.util.Observer;
import javax.management.openmbean.OpenType;
import javax.net.ssl.SSLSession;

public class DeprCases extends Observable implements Observer {
    public LineNumberInputStream depField;
    public Observable[] depArrayField;

    public Date runAll(SSLSession ssl, int y, int m, int d) throws Exception {
        Date dt = new Date(y, m, d);
        int yr = dt.getYear();
        Integer boxed = new Integer(yr);
        URL u = new URL("https://example.com");
        Locale l = new Locale("en", "US");
        SecurityManager sm = System.getSecurityManager();
        long id = Thread.currentThread().getId();
        String[] allowed = OpenType.ALLOWED_CLASSNAMES;
        Object certs = ssl.getPeerCertificateChain();
        AccessController.doPrivileged((PrivilegedAction<Object>) () -> null);
        return (boxed != null && u != null && l != null && sm == null && id >= 0 && allowed != null && certs != null) ? dt : dt;
    }

    @Override
    protected void finalize() throws Throwable {
        super.finalize();
    }

    @Override
    public void update(Observable o, Object arg) {}

    public StringBufferInputStream methodSig(LineNumberInputStream in) {
        return null;
    }

    public static class Nested {
        public Object make() {
            return new Double(1.0);
        }
    }
}
"#,
    )
    .unwrap();

    fs::write(
        src.join("BaseDate.java"),
        "package com.demo;\nimport java.util.Date;\npublic class BaseDate extends Date {}\n",
    )
    .unwrap();

    fs::write(
        src.join("SubDate.java"),
        "package com.demo;\npublic class SubDate extends BaseDate {\n    @Override public int getMonth() { return 1; }\n}\n",
    )
    .unwrap();

    fs::write(
        src.join("MidDate.java"),
        "package com.demo;\nimport java.util.Date;\npublic class MidDate extends Date {\n    @Override public int getYear() { return 1; }\n}\n",
    )
    .unwrap();

    fs::write(
        src.join("LeafDate.java"),
        "package com.demo;\npublic class LeafDate extends MidDate {\n    @Override public int getYear() { return 2; }\n}\n",
    )
    .unwrap();

    fs::write(
        src.join("SubCol.java"),
        "package com.demo;\nimport javax.swing.table.TableColumn;\npublic class SubCol extends TableColumn {\n    public int readCount() { return this.resizedPostingDisableCount; }\n}\n",
    )
    .unwrap();

    fs::write(
        src.join("IfaceImpl.java"),
        "package com.demo;\nimport javax.net.ssl.SSLSession;\nimport javax.security.cert.X509Certificate;\npublic abstract class IfaceImpl implements SSLSession {\n    @Override public X509Certificate[] getPeerCertificateChain() { return null; }\n}\n",
    )
    .unwrap();

    fs::write(
        src.join("MyIface.java"),
        "package com.demo;\nimport java.util.Observer;\nimport java.util.Observable;\npublic interface MyIface extends Observer {\n    Observable FIELD = null;\n}\n",
    )
    .unwrap();

    fs::write(
        src.join("MyEnum.java"),
        "package com.demo;\nimport java.util.Date;\npublic enum MyEnum {\n    A;\n    public int y() { return new Date().getYear(); }\n}\n",
    )
    .unwrap();

    fs::write(
        src.join("Extra.java"),
        "package com.demo;\nimport java.util.Date;\nimport java.util.Observable;\nimport java.util.function.Function;\nimport javax.security.cert.CertificateException;\npublic class Extra {\n    public void ref() { Function<Date, Integer> f = Date::getYear; f.apply(new Date()); }\n    public void ex() throws CertificateException {}\n    public record MyRec(Date d, Observable obs) {}\n}\n",
    )
    .unwrap();

    let (jc_code, _, jc_err) = run_bin(
        &jdk_javac,
        &[
            "-d",
            out.to_str().unwrap(),
            src.join("DeprCases.java").to_str().unwrap(),
            src.join("BaseDate.java").to_str().unwrap(),
            src.join("SubDate.java").to_str().unwrap(),
            src.join("MidDate.java").to_str().unwrap(),
            src.join("LeafDate.java").to_str().unwrap(),
            src.join("SubCol.java").to_str().unwrap(),
            src.join("IfaceImpl.java").to_str().unwrap(),
            src.join("MyIface.java").to_str().unwrap(),
            src.join("MyEnum.java").to_str().unwrap(),
            src.join("Extra.java").to_str().unwrap(),
        ],
    );
    assert_eq!(jc_code, 0, "javac failed: {jc_err}");

    let demo_jar = root.join("demo.jar");
    assert_eq!(
        0,
        run_bin(
            &jdk_jar,
            &[
                "cf",
                demo_jar.to_str().unwrap(),
                "-C",
                out.to_str().unwrap(),
                "."
            ]
        )
        .0
    );

    // Separate BaseDate / SubDate dirs to test missing superclass vs --class-path resolution
    let sub_only = root.join("sub_only");
    fs::create_dir_all(sub_only.join("com/demo")).unwrap();
    fs::copy(
        out.join("com/demo/SubDate.class"),
        sub_only.join("com/demo/SubDate.class"),
    )
    .unwrap();

    // Multi-release JAR with distinct deprecated APIs in base, 17, and 21
    for (ver, expr) in [
        ("base", "new Integer(1)"),
        ("17", "new Double(1.0)"),
        ("21", "new Long(1L)"),
    ] {
        let sdir = root.join(format!("mr_{ver}_s/m"));
        let odir = root.join(format!("mr_{ver}_o"));
        fs::create_dir_all(&sdir).unwrap();
        fs::create_dir_all(&odir).unwrap();
        fs::write(
            sdir.join("MrDiff.java"),
            format!("package m; public class MrDiff {{ public Object f() {{ return {expr}; }} }}"),
        )
        .unwrap();
        let rel = if ver == "base" { "8" } else { ver };
        assert_eq!(
            0,
            run_bin(
                &jdk_javac,
                &[
                    "--release",
                    rel,
                    "-d",
                    odir.to_str().unwrap(),
                    sdir.join("MrDiff.java").to_str().unwrap(),
                ]
            )
            .0
        );
    }
    let mr_jar = root.join("mr.jar");
    assert_eq!(
        0,
        run_bin(
            &jdk_jar,
            &[
                "--create",
                "--file",
                mr_jar.to_str().unwrap(),
                "-C",
                root.join("mr_base_o").to_str().unwrap(),
                ".",
                "--release",
                "17",
                "-C",
                root.join("mr_17_o").to_str().unwrap(),
                ".",
                "--release",
                "21",
                "-C",
                root.join("mr_21_o").to_str().unwrap(),
                ".",
            ]
        )
        .0
    );

    let out_str = out.to_str().unwrap();
    let jar_str = demo_jar.to_str().unwrap();
    let mr_str = mr_jar.to_str().unwrap();
    let sub_only_str = sub_only.to_str().unwrap();
    let depr_cls = out.join("com/demo/DeprCases.class");
    let depr_cls_str = depr_cls.to_str().unwrap();
    let nested_cls = out.join("com/demo/DeprCases$Nested.class");
    let nested_cls_str = nested_cls.to_str().unwrap();
    let subcol_cls = out.join("com/demo/SubCol.class");
    let subcol_cls_str = subcol_cls.to_str().unwrap();
    let leaf_cls = out.join("com/demo/LeafDate.class");
    let leaf_cls_str = leaf_cls.to_str().unwrap();
    let iface_impl_cls = out.join("com/demo/IfaceImpl.class");
    let iface_impl_str = iface_impl_cls.to_str().unwrap();
    let myiface_cls = out.join("com/demo/MyIface.class");
    let myiface_str = myiface_cls.to_str().unwrap();
    let myenum_cls = out.join("com/demo/MyEnum.class");
    let myenum_str = myenum_cls.to_str().unwrap();
    let extra_cls = out.join("com/demo/Extra.class");
    let extra_str = extra_cls.to_str().unwrap();

    // Exact byte-for-byte stdout + exit code parity cases!
    let exact_cases: Vec<(&str, Vec<&str>)> = vec![
        ("DeprCases.class default", vec![depr_cls_str]),
        (
            "DeprCases.class --for-removal",
            vec!["--for-removal", depr_cls_str],
        ),
        (
            "DeprCases.class --release 11",
            vec!["--release", "11", depr_cls_str],
        ),
        (
            "DeprCases.class --release 17",
            vec!["--release", "17", depr_cls_str],
        ),
        (
            "DeprCases.class --release 21 --for-removal",
            vec!["--release", "21", "--for-removal", depr_cls_str],
        ),
        ("Nested.class", vec![nested_cls_str]),
        ("SubCol.class (inherited field)", vec![subcol_cls_str]),
        (
            "LeafDate.class (intermediate override stops propagation)",
            vec!["--class-path", out_str, leaf_cls_str],
        ),
        ("IfaceImpl.class (interface override)", vec![iface_impl_str]),
        ("MyIface.class", vec![myiface_str]),
        ("MyEnum.class", vec![myenum_str]),
        ("Extra.class (method ref + throws)", vec![extra_str]),
        ("demo.jar default", vec![jar_str]),
        ("demo.jar --for-removal", vec!["--for-removal", jar_str]),
        ("demo.jar --release 11", vec!["--release", "11", jar_str]),
        ("demo.jar --release 21", vec!["--release", "21", jar_str]),
        ("mr.jar --release 11", vec!["--release", "11", mr_str]),
        ("mr.jar --release 17", vec!["--release", "17", mr_str]),
        ("mr.jar --release 21", vec!["--release", "21", mr_str]),
        ("mr.jar --release 25", vec!["--release", "25", mr_str]),
        (
            "class name nested via --class-path",
            vec!["--class-path", out_str, "com.demo.DeprCases$Nested"],
        ),
        (
            "class name from JAR --class-path",
            vec!["--class-path", jar_str, "com.demo.DeprCases"],
        ),
        ("JDK class java.util.Date", vec!["java.util.Date"]),
        (
            "JDK class java.util.Observable",
            vec!["java.util.Observable"],
        ),
        (
            "JDK nested java.lang.Thread$State",
            vec!["java.lang.Thread$State"],
        ),
        (
            "SubDate without --class-path (missing BaseDate)",
            vec![sub_only_str],
        ),
        (
            "SubDate with --class-path",
            vec!["--class-path", out_str, sub_only_str],
        ),
    ];

    std::thread::scope(|scope| {
        for chunk in exact_cases.chunks(7) {
            let jdk_ref = &jdk_jdeprscan;
            let our_ref = &our_jdeprscan;
            scope.spawn(move || {
                for (label, args) in chunk {
                    let (jdk_code, jdk_out, jdk_err) = run_bin(jdk_ref, args);
                    let (our_code, our_out, our_err) = run_bin(our_ref, args);
                    assert_eq!(
                        jdk_code, our_code,
                        "exit code mismatch for `{label}` (jdk_err={jdk_err}, our_err={our_err})"
                    );
                    assert_eq!(
                        jdk_out, our_out,
                        "stdout mismatch for `{label}`:\n--- JDK ---\n{jdk_out}\n--- OURS ---\n{our_out}"
                    );
                    assert_eq!(
                        jdk_err, our_err,
                        "stderr mismatch for `{label}`:\n--- JDK ---\n{jdk_err}\n--- OURS ---\n{our_err}"
                    );
                }
            });
        }
    });

    // Directory scanning (directory walk order is OS-dependent in JDK, so compare header + line multiset)
    for args in [
        vec![out_str],
        vec!["--for-removal", out_str],
        vec!["--release", "11", out_str],
    ] {
        let (jdk_code, jdk_out, jdk_err) = run_bin(&jdk_jdeprscan, &args);
        let (our_code, our_out, our_err) = run_bin(&our_jdeprscan, &args);
        assert_eq!(jdk_code, our_code);
        assert_eq!(jdk_err, our_err);
        assert_eq!(jdk_out.lines().next(), our_out.lines().next());
        assert_eq!(line_multiset(&jdk_out), line_multiset(&our_out));
    }

    // Verbose scanning prints `Processing class ...` before each scanned class
    let (our_code, our_out, our_err) = run_bin(&our_jdeprscan, &["-v", depr_cls_str]);
    assert_eq!(our_code, 0);
    assert_eq!(our_err, "");
    assert!(our_out.starts_with("Processing class com/demo/DeprCases...\n"));
    assert!(
        our_out.contains("class com/demo/DeprCases extends deprecated class java/util/Observable ")
    );

    // Error cases parity
    for (label, args) in [
        ("missing jar", vec!["/nonexistent/path/missing.jar"]),
        (
            "missing class file",
            vec!["/nonexistent/path/Missing.class"],
        ),
        ("missing class name", vec!["com.nonexistent.Missing$Inner"]),
        (
            "--for-removal --release 8",
            vec!["--for-removal", "--release", "8", "--list"],
        ),
        ("--list with positional arg", vec!["--list", depr_cls_str]),
        ("invalid release 26", vec!["--release", "26", "--list"]),
    ] {
        let (jdk_code, jdk_out, jdk_err) = run_bin(&jdk_jdeprscan, &args);
        let (our_code, our_out, our_err) = run_bin(&our_jdeprscan, &args);
        assert_eq!(jdk_code, our_code, "exit code mismatch for `{label}`");
        assert_eq!(jdk_out, our_out, "stdout mismatch for `{label}`");
        assert_eq!(jdk_err, our_err, "stderr mismatch for `{label}`");
    }
}
