//! Integration tests for the `ristretto_jdeps` `OpenJDK` 25 compatible CLI and differential
//! parity checks against local `OpenJDK` 25 `jdeps` when installed.

use ristretto_jdeps::cli::{EXIT_CMDERR, EXIT_ERROR, EXIT_OK, EXIT_SYSERR, run};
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
fn cli_help_version_and_conflict_exit_codes() {
    // No arguments -> usage on stdout, exit 2
    let (code, out, err) = run_cli(&[]);
    assert_eq!(EXIT_CMDERR, code);
    assert!(out.contains("Usage: jdeps <options>"));
    assert_eq!(err, "");

    // Help flags -> exit 0
    for flag in ["-h", "-?", "-help", "--help"] {
        let (code, out, err) = run_cli(&[flag]);
        assert_eq!(EXIT_OK, code, "flag {flag}");
        assert!(out.contains("--print-module-deps"));
        assert_eq!(err, "");
    }

    // Version flags -> exit 0
    for flag in ["-version", "--version"] {
        let (code, out, err) = run_cli(&[flag]);
        assert_eq!(EXIT_OK, code, "flag {flag}");
        assert!(out.trim().starts_with("25."));
        assert_eq!(err, "");
    }

    let (code, out, err) = run_cli(&["-fullversion"]);
    assert_eq!(EXIT_OK, code);
    assert!(out.contains("ristretto"));
    assert_eq!(err, "");

    // Unknown option -> exit 2
    let (code, out, err) = run_cli(&["-not-a-real-flag"]);
    assert_eq!(EXIT_CMDERR, code);
    assert!(err.contains("Error: unknown option: -not-a-real-flag"));
    assert!(out.contains("use --help for a list of possible options"));

    // Missing value -> exit 2
    let (code, _out, err) = run_cli(&["-cp"]);
    assert_eq!(EXIT_CMDERR, code);
    assert!(err.contains("Error: no value given for -cp"));

    // Invalid --multi-release (< 9) -> exit 2
    let (code, _out, err) = run_cli(&["--multi-release", "8"]);
    assert_eq!(EXIT_CMDERR, code);
    assert!(err.contains("Error: invalid argument for option: 8"));

    // Conflicting flag combinations -> exit 2
    for conflicting in [
        &["-s", "-v"][..],
        &["-jdkinternals", "-s"][..],
        &["-jdkinternals", "-p", "java.lang"][..],
        &["--missing-deps", "-s"][..],
        &["-p", "java.lang", "-e", "java\\..*"][..],
        &["--list-deps", "--list-reduced-deps"][..],
        &["--generate-module-info", "/tmp", "-cp", "/tmp"][..],
        &["--generate-open-module", "/tmp", "-dotoutput", "/tmp"][..],
        &["-I"][..],
    ] {
        let (code, _out, err) = run_cli(conflicting);
        assert_eq!(EXIT_CMDERR, code, "conflicting {conflicting:?}");
        assert!(err.contains("Error:"), "expected Error for {conflicting:?}");
    }

    // Nonexistent path -> warning on stderr (suppressed by -q), exit 0
    let (code, _out, err) = run_cli(&["/definitely/does/not/exist/no.jar"]);
    assert_eq!(EXIT_OK, code);
    assert!(err.contains("Warning: Path does not exist:"));

    let (code, _out, err) = run_cli(&["-q", "/definitely/does/not/exist/no.jar"]);
    assert_eq!(EXIT_OK, code);
    assert_eq!(err, "");
}

#[test]
fn cli_files_jars_multi_release_argfile_dotoutput_and_jmod() {
    let dir = create_tempdir().unwrap();
    let min_bytes = include_bytes!("../../../classes/Minimum.class");
    let jdbc_bytes = include_bytes!("../../../classes/JDBC.class");
    let simple_bytes = include_bytes!("../../../classes/Simple.class");

    let min_path = dir.path().join("Minimum.class");
    fs::write(&min_path, min_bytes).unwrap();

    // Direct .class file + -J passthrough + -P profile
    let (code, out, err) = run_cli(&["-J-Xmx256m", "-P", "-v", min_path.to_str().unwrap()]);
    assert_eq!(EXIT_OK, code);
    assert_eq!(err, "");
    assert!(out.contains("Minimum.class -> java.base"));
    assert!(out.contains("java.base (compact1)"));

    // Multi-release JAR: base has Minimum.class as Demo.class, v21 has JDBC.class as Demo.class
    let mr_jar = dir.path().join("mr.jar");
    {
        let file = File::create(&mr_jar).unwrap();
        let mut zip = ZipWriter::new(file);
        let opts = SimpleFileOptions::default();
        zip.start_file("META-INF/MANIFEST.MF", opts).unwrap();
        zip.write_all(b"Manifest-Version: 1.0\nMulti-Release: true\n")
            .unwrap();
        zip.start_file("Demo.class", opts).unwrap();
        zip.write_all(min_bytes).unwrap();
        zip.start_file("META-INF/versions/21/Demo.class", opts)
            .unwrap();
        zip.write_all(jdbc_bytes).unwrap();
        zip.finish().unwrap();
    }

    // Without --multi-release -> error exit 2
    let (code, _out, err) = run_cli(&[mr_jar.to_str().unwrap()]);
    assert_eq!(EXIT_CMDERR, code);
    assert!(err.contains("is a multi-release jar file but --multi-release option is not set"));

    // --multi-release base -> only java.base (Minimum)
    let (code, out, err) = run_cli(&["--multi-release", "base", "-s", mr_jar.to_str().unwrap()]);
    assert_eq!(EXIT_OK, code);
    assert_eq!(err, "");
    assert!(out.contains("mr.jar -> java.base"));
    assert!(!out.contains("java.sql"));

    // --multi-release 21 -> picks version 21 (JDBC -> java.sql)
    let (code, out, err) = run_cli(&["--multi-release=21", "-s", mr_jar.to_str().unwrap()]);
    assert_eq!(EXIT_OK, code);
    assert_eq!(err, "");
    assert!(out.contains("mr.jar -> java.base"));
    assert!(out.contains("mr.jar -> java.sql"));

    // Simple.class references SimpleInterface (missing when analyzed alone)
    let simple_path = dir.path().join("Simple.class");
    fs::write(&simple_path, simple_bytes).unwrap();

    // --list-deps without --ignore-missing-deps -> exit 1
    let (code, _out, err) = run_cli(&["--list-deps", simple_path.to_str().unwrap()]);
    assert_eq!(EXIT_ERROR, code);
    assert!(err.contains("Error: Missing dependencies"));
    assert!(err.contains("SimpleInterface"));

    // --print-module-deps with --ignore-missing-deps -> exit 0
    let (code, out, err) = run_cli(&[
        "--print-module-deps",
        "--ignore-missing-deps",
        simple_path.to_str().unwrap(),
    ]);
    assert_eq!(EXIT_OK, code);
    assert_eq!(err, "");
    assert_eq!(out.trim(), "java.base");

    // -dotoutput writes archive.dot + summary.dot
    let dot_dir = dir.path().join("dots");
    let (code, _out, err) = run_cli(&[
        "-dotoutput",
        dot_dir.to_str().unwrap(),
        "--multi-release",
        "21",
        mr_jar.to_str().unwrap(),
    ]);
    assert_eq!(EXIT_OK, code);
    assert_eq!(err, "");
    let summary_dot = fs::read_to_string(dot_dir.join("summary.dot")).unwrap();
    let archive_dot = fs::read_to_string(dot_dir.join("mr.jar.dot")).unwrap();
    assert!(summary_dot.contains("digraph \"summary\""));
    assert!(summary_dot.contains("java.sql"));
    assert!(archive_dot.contains("digraph \"mr.jar\""));

    // @argfile expansion
    let argfile = dir.path().join("args.txt");
    let escaped_path = min_path.display().to_string().replace('\\', "\\\\");
    fs::write(
        &argfile,
        format!("# jdeps argfile\n-s\n\"{escaped_path}\"\n"),
    )
    .unwrap();
    let at_arg = format!("@{}", argfile.display());
    let (code, out, err) = run_cli(&[&at_arg]);
    assert_eq!(EXIT_OK, code);
    assert_eq!(err, "");
    assert_eq!(out, "Minimum.class -> java.base\n");

    // .jmod archive loading
    let jmod_path = dir.path().join("sample.jmod");
    {
        let file = File::create(&jmod_path).unwrap();
        let mut zip = ZipWriter::new(file);
        let opts = SimpleFileOptions::default();
        zip.start_file("classes/JDBC.class", opts).unwrap();
        zip.write_all(jdbc_bytes).unwrap();
        zip.finish().unwrap();
    }
    let (code, out, err) = run_cli(&["-s", jmod_path.to_str().unwrap()]);
    assert_eq!(EXIT_OK, code);
    assert_eq!(err, "");
    assert!(out.contains("sample.jmod -> java.base"));
    assert!(out.contains("sample.jmod -> java.sql"));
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
fn cli_reports_syserr_on_stdout_write_failure() {
    let dir = create_tempdir().unwrap();
    let min_path = dir.path().join("Minimum.class");
    fs::write(&min_path, include_bytes!("../../../classes/Minimum.class")).unwrap();
    let args = vec!["-s".to_string(), min_path.display().to_string()];
    let mut stderr = Vec::new();
    let code = run(&args, &mut FailingWriter, &mut stderr);
    assert_eq!(EXIT_SYSERR, code);
    assert!(String::from_utf8_lossy(&stderr).contains("simulated write error"));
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
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "builds Java 25 test fixtures and verifies full differential parity across 29 modes"
)]
fn differential_parity_against_openjdk25_jdeps() {
    let Some(jdk_bin) = ristretto_test_util::jdk::find_openjdk_25_home(
        &["jdeps", "javac", "jar"],
        &["lib/modules"],
    )
    .map(|home| home.join("bin")) else {
        return;
    };
    let jdk_jdeps = ristretto_test_util::jdk::tool_in_bin(&jdk_bin, "jdeps");
    let jdk_javac = ristretto_test_util::jdk::tool_in_bin(&jdk_bin, "javac");
    let jdk_jar = ristretto_test_util::jdk::tool_in_bin(&jdk_bin, "jar");
    let our_jdeps = PathBuf::from(env!("CARGO_BIN_EXE_jdeps"));

    let tmp = create_tempdir().unwrap();
    let root = tmp.path();

    // 1. Build library JAR (`mylib.jar`) depending on `java.sql` (which requires transitive `java.logging`)
    let lib_src = root.join("libsrc/com/lib");
    let lib_out = root.join("libout");
    fs::create_dir_all(&lib_src).unwrap();
    fs::create_dir_all(&lib_out).unwrap();
    fs::write(
        lib_src.join("Helper.java"),
        "package com.lib;\nimport java.sql.Connection;\npublic class Helper {\n    public Connection conn;\n    public static String greet() { return \"hi\"; }\n}\n",
    )
    .unwrap();
    assert_eq!(
        0,
        run_bin(
            &jdk_javac,
            &[
                "-d",
                lib_out.to_str().unwrap(),
                lib_src.join("Helper.java").to_str().unwrap(),
            ]
        )
        .0
    );
    let mylib_jar = root.join("mylib.jar");
    assert_eq!(
        0,
        run_bin(
            &jdk_jar,
            &[
                "cf",
                mylib_jar.to_str().unwrap(),
                "-C",
                lib_out.to_str().unwrap(),
                ".",
            ]
        )
        .0
    );

    // 2. Build multi-package app JAR (`app.jar`) referencing `mylib.jar` + `java.logging` + `java.base`
    let api_src = root.join("src/com/example/api");
    let impl_src = root.join("src/com/example/impl");
    let app_out = root.join("out");
    fs::create_dir_all(&api_src).unwrap();
    fs::create_dir_all(&impl_src).unwrap();
    fs::create_dir_all(&app_out).unwrap();
    fs::write(
        api_src.join("Service.java"),
        "package com.example.api;\nimport java.util.List;\nimport java.io.IOException;\npublic interface Service {\n    List<String> items() throws IOException;\n}\n",
    )
    .unwrap();
    fs::write(
        impl_src.join("ServiceImpl.java"),
        "package com.example.impl;\nimport com.example.api.Service;\nimport com.lib.Helper;\nimport java.util.ArrayList;\nimport java.util.List;\nimport java.util.logging.Logger;\nimport java.io.IOException;\npublic class ServiceImpl implements Service {\n    private Logger logger = Logger.getLogger(\"test\");\n    public List<String> items() throws IOException {\n        Helper.greet();\n        return new ArrayList<>();\n    }\n}\n",
    )
    .unwrap();
    assert_eq!(
        0,
        run_bin(
            &jdk_javac,
            &[
                "-cp",
                mylib_jar.to_str().unwrap(),
                "-d",
                app_out.to_str().unwrap(),
                api_src.join("Service.java").to_str().unwrap(),
                impl_src.join("ServiceImpl.java").to_str().unwrap(),
            ]
        )
        .0
    );
    let app_jar = root.join("app.jar");
    assert_eq!(
        0,
        run_bin(
            &jdk_jar,
            &[
                "cf",
                app_jar.to_str().unwrap(),
                "-C",
                app_out.to_str().unwrap(),
                ".",
            ]
        )
        .0
    );

    // 3. Build JDK-internals JAR (`internal.jar`) using `sun.misc.Unsafe` and `sun.security.x509.X500Name`
    let int_src = root.join("intsrc/com/intuse");
    let int_out = root.join("intout");
    fs::create_dir_all(&int_src).unwrap();
    fs::create_dir_all(&int_out).unwrap();
    fs::write(
        int_src.join("InternalUser.java"),
        "package com.intuse;\nimport sun.misc.Unsafe;\nimport sun.security.x509.X500Name;\npublic class InternalUser {\n    public static Object test() throws Exception {\n        Class<?> c1 = Unsafe.class;\n        X500Name name = new X500Name(\"CN=Test\");\n        return c1.toString() + name.toString();\n    }\n}\n",
    )
    .unwrap();
    assert_eq!(
        0,
        run_bin(
            &jdk_javac,
            &[
                "--add-exports",
                "java.base/sun.security.x509=ALL-UNNAMED",
                "-d",
                int_out.to_str().unwrap(),
                int_src.join("InternalUser.java").to_str().unwrap(),
            ]
        )
        .0
    );
    let internal_jar = root.join("internal.jar");
    assert_eq!(
        0,
        run_bin(
            &jdk_jar,
            &[
                "cf",
                internal_jar.to_str().unwrap(),
                "-C",
                int_out.to_str().unwrap(),
                ".",
            ]
        )
        .0
    );

    // 4. Build Multi-Release JAR (`mr.jar`)
    let mr_manifest = root.join("mr_manifest.txt");
    fs::write(&mr_manifest, "Multi-Release: true\n").unwrap();
    let mr_jar = root.join("mr.jar");
    assert_eq!(
        0,
        run_bin(
            &jdk_jar,
            &[
                "cfm",
                mr_jar.to_str().unwrap(),
                mr_manifest.to_str().unwrap(),
                "-C",
                app_out.to_str().unwrap(),
                ".",
            ]
        )
        .0
    );

    let app_str = app_jar.to_str().unwrap();
    let lib_str = mylib_jar.to_str().unwrap();
    let int_str = internal_jar.to_str().unwrap();
    let mr_str = mr_jar.to_str().unwrap();
    let jdk_home = jdk_bin.parent().unwrap().to_str().unwrap();

    // Compare stdout & exit code across every major OpenJDK 25 mode:
    let cases: Vec<(&str, Vec<&str>)> = vec![
        ("default (missing cp)", vec!["--system", jdk_home, app_str]),
        (
            "default (with cp)",
            vec!["--system", jdk_home, "-cp", lib_str, app_str],
        ),
        (
            "-s",
            vec!["--system", jdk_home, "-s", "-cp", lib_str, app_str],
        ),
        (
            "-v",
            vec!["--system", jdk_home, "-v", "-cp", lib_str, app_str],
        ),
        (
            "-verbose:package",
            vec![
                "--system",
                jdk_home,
                "-verbose:package",
                "-cp",
                lib_str,
                app_str,
            ],
        ),
        (
            "-verbose:class",
            vec![
                "--system",
                jdk_home,
                "-verbose:class",
                "-cp",
                lib_str,
                app_str,
            ],
        ),
        (
            "-apionly",
            vec!["--system", jdk_home, "-apionly", "-cp", lib_str, app_str],
        ),
        (
            "-apionly -v",
            vec![
                "--system", jdk_home, "-apionly", "-v", "-cp", lib_str, app_str,
            ],
        ),
        (
            "-R -s",
            vec!["--system", jdk_home, "-R", "-s", "-cp", lib_str, app_str],
        ),
        (
            "--list-deps",
            vec!["--system", jdk_home, "--list-deps", "-cp", lib_str, app_str],
        ),
        (
            "--list-reduced-deps",
            vec![
                "--system",
                jdk_home,
                "--list-reduced-deps",
                "-cp",
                lib_str,
                app_str,
            ],
        ),
        (
            "--print-module-deps",
            vec![
                "--system",
                jdk_home,
                "--print-module-deps",
                "-cp",
                lib_str,
                app_str,
            ],
        ),
        (
            "--missing-deps",
            vec!["--system", jdk_home, "--missing-deps", app_str],
        ),
        (
            "-jdkinternals",
            vec!["--system", jdk_home, "-jdkinternals", int_str],
        ),
        (
            "--list-deps internal",
            vec!["--system", jdk_home, "--list-deps", int_str],
        ),
        (
            "--print-module-deps internal",
            vec!["--system", jdk_home, "--print-module-deps", int_str],
        ),
        (
            "--multi-release 21",
            vec![
                "--system",
                jdk_home,
                "--multi-release",
                "21",
                "-cp",
                lib_str,
                mr_str,
            ],
        ),
        (
            "--multi-release base",
            vec![
                "--system",
                jdk_home,
                "--multi-release",
                "base",
                "-cp",
                lib_str,
                mr_str,
            ],
        ),
        (
            "inverse package",
            vec![
                "--system",
                jdk_home,
                "--inverse",
                "-p",
                "com.lib",
                "-cp",
                lib_str,
                app_str,
            ],
        ),
        (
            "inverse transitive references",
            vec![
                "--system",
                jdk_home,
                "--inverse",
                "-e",
                "java[.]sql[.]Connection",
                "-cp",
                lib_str,
                app_str,
            ],
        ),
        (
            "inverse API references",
            vec![
                "--system",
                jdk_home,
                "--inverse",
                "-apionly",
                "-e",
                "java[.]sql[.]Connection",
                "-cp",
                lib_str,
                app_str,
            ],
        ),
        (
            "-p com.lib",
            vec![
                "--system", jdk_home, "-p", "com.lib", "-cp", lib_str, app_str,
            ],
        ),
        (
            "-e regex",
            vec![
                "--system",
                jdk_home,
                "-e",
                "java\\.util.*",
                "-cp",
                lib_str,
                app_str,
            ],
        ),
        (
            "-f exclude",
            vec![
                "--system",
                jdk_home,
                "-f",
                "java\\..*",
                "-cp",
                lib_str,
                app_str,
            ],
        ),
        (
            "-include",
            vec![
                "--system",
                jdk_home,
                "-include",
                "com\\.example\\.api\\..*",
                "-cp",
                lib_str,
                app_str,
            ],
        ),
        (
            "-filter:archive",
            vec![
                "--system",
                jdk_home,
                "-filter:archive",
                "-cp",
                lib_str,
                app_str,
            ],
        ),
        (
            "-m java.logging -s",
            vec!["--system", jdk_home, "-m", "java.logging", "-s"],
        ),
        (
            "--check java.sql",
            vec!["--system", jdk_home, "--check", "java.sql"],
        ),
        (
            "--check java.management",
            vec!["--system", jdk_home, "--check", "java.management"],
        ),
        (
            "-I -p java.lang",
            vec!["--system", jdk_home, "-I", "-p", "java.lang", int_str],
        ),
    ];

    for (label, args) in &cases {
        let (jdk_code, jdk_out, jdk_err) = run_bin(&jdk_jdeps, args);
        let (our_code, our_out, our_err) = run_bin(&our_jdeps, args);
        assert_eq!(
            jdk_code, our_code,
            "exit code mismatch for `{label}` (jdk_err={jdk_err}, our_err={our_err})"
        );
        assert_eq!(
            jdk_out, our_out,
            "stdout mismatch for `{label}`:\n--- JDK ---\n{jdk_out}\n--- OURS ---\n{our_out}"
        );
    }

    // 5. Differential parity on `-dotoutput`
    let jdk_dots = root.join("jdk_dots");
    let our_dots = root.join("our_dots");
    assert_eq!(
        0,
        run_bin(
            &jdk_jdeps,
            &[
                "--system",
                jdk_home,
                "-dotoutput",
                jdk_dots.to_str().unwrap(),
                "-cp",
                lib_str,
                app_str
            ]
        )
        .0
    );
    assert_eq!(
        0,
        run_bin(
            &our_jdeps,
            &[
                "--system",
                jdk_home,
                "-dotoutput",
                our_dots.to_str().unwrap(),
                "-cp",
                lib_str,
                app_str
            ]
        )
        .0
    );
    for file_name in ["app.jar.dot", "summary.dot"] {
        assert_eq!(
            fs::read_to_string(jdk_dots.join(file_name))
                .unwrap()
                .replace("\r\n", "\n"),
            fs::read_to_string(our_dots.join(file_name))
                .unwrap()
                .replace("\r\n", "\n"),
            "DOT mismatch for {file_name}"
        );
    }

    // 6. Differential parity on `--generate-module-info` and `--generate-open-module`
    let providers = lib_src.join("Tasks.java");
    fs::write(
        &providers,
        "package com.lib;
            public class Tasks {
                public interface Work extends Runnable {}
                public static class First implements Work { public void run() {} }
                public static class Second extends First {}
            }",
    )
    .unwrap();
    let (code, _, err) = run_bin(
        &jdk_javac,
        &["-d", lib_out.to_str().unwrap(), providers.to_str().unwrap()],
    );
    assert_eq!(code, 0, "{err}");
    let services = lib_out.join("META-INF/services");
    fs::create_dir_all(&services).unwrap();
    fs::write(
        services.join("java.lang.Runnable"),
        "# registered tasks\ncom.lib.Tasks$Second\ncom.lib.Tasks$First # fallback\n",
    )
    .unwrap();
    fs::write(services.join("com.lib.Tasks$Work"), "com.lib.Tasks$First\n").unwrap();
    let (code, _, err) = run_bin(
        &jdk_jar,
        &["uf", lib_str, "-C", lib_out.to_str().unwrap(), "."],
    );
    assert_eq!(code, 0, "{err}");
    for flag in ["--generate-module-info", "--generate-open-module"] {
        let jdk_gen = root.join(format!("jdk_{flag}"));
        let our_gen = root.join(format!("our_{flag}"));
        assert_eq!(
            0,
            run_bin(
                &jdk_jdeps,
                &[
                    "--system",
                    jdk_home,
                    flag,
                    jdk_gen.to_str().unwrap(),
                    lib_str
                ]
            )
            .0
        );
        assert_eq!(
            0,
            run_bin(
                &our_jdeps,
                &[
                    "--system",
                    jdk_home,
                    flag,
                    our_gen.to_str().unwrap(),
                    lib_str
                ]
            )
            .0
        );
        assert_eq!(
            fs::read_to_string(jdk_gen.join("mylib/module-info.java"))
                .unwrap()
                .replace("\r\n", "\n"),
            fs::read_to_string(our_gen.join("mylib/module-info.java"))
                .unwrap()
                .replace("\r\n", "\n"),
            "module-info.java mismatch for {flag}"
        );
    }
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn automatic_module_resolution_uses_only_main_manifest_attributes() {
    use ristretto_test_util::jdk::{find_openjdk_25_home, tool_path};

    let Some(jdk) = find_openjdk_25_home(&["javac", "jdeps"], &["lib/modules"]) else {
        return;
    };
    let dir = create_tempdir().unwrap();
    let src = dir.path().join("Client.java");
    fs::write(
        &src,
        "package demo; public class Client { public java.util.List<String> values; }",
    )
    .unwrap();
    let (status, _, err) = run_bin(
        &tool_path(&jdk, "javac"),
        &["-d", dir.path().to_str().unwrap(), src.to_str().unwrap()],
    );
    assert_eq!(status, 0, "{err}");
    let class = fs::read(dir.path().join("demo/Client.class")).unwrap();
    let archive = dir.path().join("client-data-1.2.jar");
    let mut zip = ZipWriter::new(File::create(&archive).unwrap());
    let options = SimpleFileOptions::default();
    zip.start_file("META-INF/MANIFEST.MF", options).unwrap();
    zip.write_all(b"Manifest-Version: 1.0\r\nAutomatic-Module-Name: demo.\r\n client\r\n\r\nName: demo/Client.class\r\nMulti-Release: true\r\nAutomatic-Module-Name: other.client\r\n\r\n").unwrap();
    zip.start_file("demo/Client.class", options).unwrap();
    zip.write_all(&class).unwrap();
    drop(zip.finish().unwrap());

    for mode in ["-s", "--print-module-deps"] {
        let args = [
            "--system",
            jdk.to_str().unwrap(),
            "--module-path",
            archive.to_str().unwrap(),
            mode,
            "-m",
            "demo.client",
        ];
        let (status, expected, err) = run_bin(&tool_path(&jdk, "jdeps"), &args);
        assert_eq!(status, 0, "{err}");
        assert!(expected.contains("java.base"), "{expected}");
        let (status, actual, err) = run_cli(&args);
        assert_eq!(status, EXIT_OK, "{err}");
        assert_eq!(actual, expected, "{mode}");
    }
}

#[cfg(not(target_family = "wasm"))]
fn assert_module_locations(jdk: &Path, modules: &Path) {
    let args = [
        "--system",
        &jdk.to_string_lossy(),
        "--module-path",
        &modules.to_string_lossy(),
        "--check",
        "demo.api,demo.app",
    ];
    let (status, expected, err) =
        run_bin(&ristretto_test_util::jdk::tool_path(jdk, "jdeps"), &args);
    assert_eq!(status, 0, "{err}");
    let (status, actual, err) = run_cli(&args);
    assert_eq!(status, EXIT_OK, "{err}");
    for name in ["demo.api", "demo.app"] {
        let prefix = format!("{name} (file:");
        let header = expected.lines().find(|line| line.starts_with(&prefix));
        assert!(
            header.is_some_and(|line| line.contains("modules%20%231")),
            "{expected}"
        );
        assert_eq!(
            actual.lines().find(|line| line.starts_with(&prefix)),
            header,
            "{actual}"
        );
    }
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn module_path_finds_dependencies_in_jars_and_exploded_modules() {
    use ristretto_test_util::jdk::{find_openjdk_25_home, tool_path};
    let Some(jdk) = find_openjdk_25_home(&["jdeps", "javac", "jar", "jmod"], &["lib/modules"])
    else {
        return;
    };
    let workspace = create_tempdir().unwrap();
    let src = workspace.path().join("src");
    for (file, content) in [
        (
            "demo.api/module-info.java",
            "module demo.api { exports demo.api; }",
        ),
        (
            "demo.api/demo/api/Service.java",
            "package demo.api; public interface Service { String greet(); }",
        ),
        (
            "demo.app/module-info.java",
            "module demo.app { requires demo.api; uses demo.api.Service; }",
        ),
        (
            "demo.app/demo/app/Client.java",
            "package demo.app; public class Client { public demo.api.Service service; }",
        ),
    ] {
        let path = src.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }
    let classes = workspace.path().join("classes");
    let (code, _, err) = run_bin(
        &tool_path(&jdk, "javac"),
        &[
            "--module-source-path",
            src.to_str().unwrap(),
            "-d",
            classes.to_str().unwrap(),
            "-m",
            "demo.api,demo.app",
        ],
    );
    assert_eq!(code, 0, "{err}");
    let modules = workspace.path().join("modules #1");
    fs::create_dir_all(&modules).unwrap();
    let app = modules.join("demo.app");
    fs::rename(classes.join("demo.app"), &app).unwrap();
    let archive = modules.join("api.jar");
    let (code, _, err) = run_bin(
        &tool_path(&jdk, "jar"),
        &[
            "--create",
            "--file",
            archive.to_str().unwrap(),
            "-C",
            classes.join("demo.api").to_str().unwrap(),
            ".",
        ],
    );
    assert_eq!(code, 0, "{err}");
    assert_module_locations(&jdk, &modules);
    #[cfg(unix)]
    {
        let alias = workspace.path().join("linked modules #1");
        std::os::unix::fs::symlink(&modules, &alias).unwrap();
        assert_module_locations(&jdk, &alias);
    }
    let explicit = std::env::join_paths([&app, &archive]).unwrap();
    for path in [modules.to_str().unwrap(), explicit.to_str().unwrap()] {
        for mode in ["-s", "--list-deps", "--print-module-deps"] {
            let args = [
                "--system",
                jdk.to_str().unwrap(),
                "--module-path",
                path,
                mode,
                "-m",
                "demo.app",
            ];
            let (jdk_status, expected, jdk_error) = run_bin(&tool_path(&jdk, "jdeps"), &args);
            assert_eq!(jdk_status, 0, "{jdk_error}");
            assert!(expected.contains("demo.api"), "{expected}");
            let (status, out, err) = run_cli(&args);
            assert_eq!(status, EXIT_OK, "{err}");
            assert_eq!(out, expected, "{mode} {path}");
        }
    }

    assert_jmod_dependencies(&jdk, &app, &archive, workspace.path());
}

#[cfg(not(target_family = "wasm"))]
fn assert_jmod_dependencies(jdk: &Path, app: &Path, archive: &Path, workspace: &Path) {
    use ristretto_test_util::jdk::tool_path;

    // Ristretto also accepts a packaged JMOD as a target. Compare its class section
    // with the same exploded module analyzed by the reference jdeps.
    let jmod = workspace.join("demo.app.jmod");
    let app_path = app.to_string_lossy();
    let module_path = archive.to_string_lossy();
    let system = jdk.to_string_lossy();
    let jmod_path = jmod.to_string_lossy();
    let (status, _, err) = run_bin(
        &tool_path(jdk, "jmod"),
        &["create", "--class-path", &app_path, &jmod_path],
    );
    assert_eq!(status, 0, "{err}");
    for mode in ["--list-deps", "--list-reduced-deps", "--print-module-deps"] {
        let args = |target| {
            [
                mode,
                "--system",
                &system,
                "--module-path",
                &module_path,
                target,
            ]
        };
        let (status, reference, err) = run_bin(&tool_path(jdk, "jdeps"), &args(&app_path));
        assert_eq!(status, 0, "{err}");
        assert!(reference.contains("demo.api"), "{reference}");
        let (status, result, err) = run_cli(&args(&jmod_path));
        assert_eq!(status, EXIT_OK, "{err}");
        assert_eq!(result, reference, "{mode}");
    }
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn upgrade_module_path_takes_precedence_over_the_application_module() {
    use ristretto_test_util::jdk::{find_openjdk_25_home, tool_path};
    let Some(jdk) = find_openjdk_25_home(&["jdeps", "javac"], &["lib/modules"]) else {
        return;
    };
    let workspace = create_tempdir().unwrap();
    for (variant, dependency, field_type) in [
        ("base", "java.sql", "java.sql.Connection"),
        ("upgrade", "java.logging", "java.util.logging.Logger"),
    ] {
        let variant = workspace.path().join(variant);
        let src = variant.join("src");
        fs::create_dir_all(src.join("demo/api")).unwrap();
        let descriptor = src.join("module-info.java");
        let class = src.join("demo/api/Api.java");
        fs::write(
            &descriptor,
            format!("module demo.api {{ requires {dependency}; exports demo.api; }}"),
        )
        .unwrap();
        fs::write(
            &class,
            format!("package demo.api; public class Api {{ public {field_type} value; }}"),
        )
        .unwrap();
        let (status, _, err) = run_bin(
            &tool_path(&jdk, "javac"),
            &[
                "-d",
                variant.join("module").to_str().unwrap(),
                descriptor.to_str().unwrap(),
                class.to_str().unwrap(),
            ],
        );
        assert_eq!(status, 0, "{err}");
    }

    let base = workspace.path().join("base/module");
    let upgrade = workspace.path().join("upgrade/module");
    for (option, argument, dependency) in [
        ("--add-modules", "demo.api", "java.sql"),
        (
            "--upgrade-module-path",
            upgrade.to_str().unwrap(),
            "java.logging",
        ),
    ] {
        let args = [
            "--system",
            jdk.to_str().unwrap(),
            "--print-module-deps",
            "--module-path",
            base.to_str().unwrap(),
            option,
            argument,
            "-m",
            "demo.api",
        ];
        let (status, reference, err) = run_bin(&tool_path(&jdk, "jdeps"), &args);
        assert_eq!(status, 0, "{err}");
        assert_eq!(reference.trim(), format!("java.base,{dependency}"));
        let (status, our_output, err) = run_cli(&args);
        assert_eq!(status, EXIT_OK, "{err}");
        assert_eq!(our_output, reference, "{option}");
    }
}

#[cfg(unix)]
#[test]
#[expect(
    clippy::panic_in_result_fn,
    reason = "asserts CLI output while propagating filesystem errors"
)]
fn cached_system_modules_match_an_explicit_jdk() -> std::io::Result<()> {
    let Some(bin) = ristretto_test_util::jdk::find_openjdk_25_bin(&["jdeps"]) else {
        return Ok(());
    };
    let jdk = bin.parent().expect("JDK home");
    let home = create_tempdir()?;
    let cache = home.path().join(".ristretto");
    let platform = cache.join("platform");
    fs::create_dir_all(platform.join("incomplete"))?;
    fs::write(cache.join("download.lock"), "")?;
    let binary = env!("CARGO_BIN_EXE_jdeps");
    let run = |explicit| {
        let mut command = Command::new(binary);
        command.env("HOME", home.path()).env_remove("JAVA_HOME");
        if explicit {
            command.arg("--system").arg(jdk);
        }
        command.args(["--check", "java.logging"]).output()
    };
    let expected = run(true)?;
    assert!(
        expected.status.success(),
        "{}",
        String::from_utf8_lossy(&expected.stderr)
    );
    assert!(String::from_utf8_lossy(&expected.stdout).contains("jrt:/java.logging"));
    for version in ["25.0.1+8", "25"] {
        let cached = platform.join(version);
        std::os::unix::fs::symlink(jdk, &cached)?;
        let actual = run(false)?;
        assert!(
            actual.status.success(),
            "{}",
            String::from_utf8_lossy(&actual.stderr)
        );
        assert_eq!(actual.stdout, expected.stdout, "cached JDK {version}");
        fs::remove_file(cached)?;
    }
    Ok(())
}

#[test]
fn cli_covers_all_remaining_flags_and_error_paths() {
    let dir = create_tempdir().unwrap();
    let min_bytes = include_bytes!("../../../classes/Minimum.class");
    let min_path = dir.path().join("Minimum.class");
    fs::write(&min_path, min_bytes).unwrap();
    let min_str = min_path.to_str().unwrap();

    // Missing @argfile -> EXIT_CMDERR
    let (code, _, err) = run_cli(&["@/definitely/nonexistent/argfile.txt"]);
    assert_eq!(code, EXIT_CMDERR);
    assert!(err.contains("Error:"));

    // Invalid --system -> EXIT_CMDERR
    let (code, _, err) = run_cli(&["--system", "/definitely/missing/jdk", min_str]);
    assert_eq!(code, EXIT_CMDERR);
    assert!(err.contains("invalid value for --system"));

    // Unknown module (-m) -> EXIT_ERROR
    let (code, _, err) = run_cli(&["--system", "none", "-m", "no.such.mod"]);
    assert_eq!(code, EXIT_ERROR);
    assert!(err.contains("Module not found"));

    // Invalid regex (-e) -> EXIT_ERROR
    let (code, _, err) = run_cli(&["--system", "none", "-e", "[unclosed", min_str]);
    assert_eq!(code, EXIT_ERROR);
    assert!(err.contains("Error:"));

    // --generate-module-info and -dotoutput pointing to a regular file -> EXIT_SYSERR
    let blocker = dir.path().join("blocker_file");
    fs::write(&blocker, "not a directory").unwrap();
    let blocker_str = blocker.to_str().unwrap();
    let (code, _, err) = run_cli(&["--generate-module-info", blocker_str, min_str]);
    assert_eq!(code, EXIT_SYSERR);
    assert!(err.contains("Error:"));

    let (code, _, err) = run_cli(&["-dotoutput", blocker_str, min_str]);
    assert_eq!(code, EXIT_SYSERR);
    assert!(err.contains("Error:"));

    // Bare `-J` and unexpected inline `=value` on boolean flag -> EXIT_CMDERR
    let (code, _, err) = run_cli(&["-J"]);
    assert_eq!(code, EXIT_CMDERR);
    assert!(err.contains("invalid use of option: -J"));

    let (code, _, err) = run_cli(&["--help=unexpected"]);
    assert_eq!(code, EXIT_CMDERR);
    assert!(err.contains("invalid use of option: --help"));

    // --missing-deps with -p -> conflict error
    let (code, _, err) = run_cli(&["--missing-deps", "-p", "java.lang", min_str]);
    assert_eq!(code, EXIT_CMDERR);
    assert!(err.contains("--missing-deps"));

    // Precedence of -h over -version and -version over -fullversion
    let (code, out, _) = run_cli(&["-h", "-version"]);
    assert_eq!(code, EXIT_OK);
    assert!(out.contains("Usage: jdeps"));

    let (code, out, _) = run_cli(&["-version", "-fullversion"]);
    assert_eq!(code, EXIT_OK);
    assert!(!out.contains("ristretto"));

    // `--`, `-filter:*`, `-filter:archive -v`, `-filter:archive -R`, `--no-recursive`,
    // `--compile-time`, `--require`, empty `-cp ""`, and `--multi-release runtime`
    for args in [
        &["-s", "--", min_str][..],
        &["-filter:archive", "-v", min_str][..],
        &["-filter:archive", "-R", min_str][..],
        &["-filter:package", min_str][..],
        &["-filter:module", min_str][..],
        &["-filter:none", min_str][..],
        &["--no-recursive", "--list-deps", min_str][..],
        &["--compile-time", "-s", min_str][..],
        &["--require", "java.base", min_str][..],
        &["-cp", "", "-s", min_str][..],
        &["--multi-release", "runtime", "-s", min_str][..],
    ] {
        let (code, _, err) = run_cli(args);
        assert_eq!(code, EXIT_OK, "args={args:?}, err={err}");
    }
}

#[cfg(unix)]
#[test]
fn fallback_to_builtin_jdk_when_no_java_home_or_cache_exists() {
    let dir = create_tempdir().unwrap();
    let min_path = dir.path().join("Minimum.class");
    fs::write(&min_path, include_bytes!("../../../classes/Minimum.class")).unwrap();
    let empty_home = dir.path().join("empty_home");
    fs::create_dir_all(&empty_home).unwrap();
    let binary = env!("CARGO_BIN_EXE_jdeps");

    // 1. Neither JAVA_HOME nor ~/.ristretto exists -> built-in JDK fallback
    let out1 = Command::new(binary)
        .env("HOME", &empty_home)
        .env_remove("JAVA_HOME")
        .args(["-s", min_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out1.status.success());
    assert!(String::from_utf8_lossy(&out1.stdout).contains("Minimum.class -> java.base"));

    // 2. JAVA_HOME points to a non-JDK dir -> skips JAVA_HOME and falls back
    let out2 = Command::new(binary)
        .env("HOME", &empty_home)
        .env("JAVA_HOME", &empty_home)
        .args(["-s", min_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out2.status.success());

    // 3. ~/.ristretto has non-JDK subdirs and a JDK 8 rt.jar layout
    let rt_home = dir.path().join("rt_home");
    let platform = rt_home.join(".ristretto/platform");
    fs::create_dir_all(platform.join("not_a_jdk")).unwrap();
    fs::create_dir_all(platform.join("jdk8/lib")).unwrap();
    fs::write(platform.join("jdk8/lib/rt.jar"), b"").unwrap();
    let out3 = Command::new(binary)
        .env("HOME", &rt_home)
        .env_remove("JAVA_HOME")
        .args(["-s", min_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out3.status.success());
    assert!(String::from_utf8_lossy(&out3.stdout).contains("Minimum.class -> java.base"));
}
