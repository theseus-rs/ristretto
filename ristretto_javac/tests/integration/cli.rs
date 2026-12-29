#[cfg(feature = "ristretto")]
#[path = "../cli/compatibility.rs"]
mod compatibility;
#[cfg(feature = "ristretto")]
#[path = "../cli/option_dispatch.rs"]
mod option_dispatch;

use std::error::Error;
use std::fs;
use std::process::{Command, Output};

#[cfg(feature = "ristretto")]
#[test]
fn native_lint_categories_are_validated() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(dir.path().join("T.java"), "class T {}").expect("source");
    for flag in ["-Xlint:typo", "-Xlint:cast,-typo", "-Xlint:typo,all"] {
        let out = Command::new(env!("CARGO_BIN_EXE_javac"))
            .current_dir(dir.path())
            .args(["--backend=ristretto", flag, "T.java"])
            .output()
            .expect("javac");
        assert_eq!(out.status.code(), Some(2), "{flag}: {out:?}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("typo"));
        assert!(!dir.path().join("T.class").exists());
    }
    let valid = Command::new(env!("CARGO_BIN_EXE_javac"))
        .current_dir(dir.path())
        .args([
            "--backend=ristretto",
            "-Xlint:all,-processing,identity,restricted",
            "T.java",
        ])
        .output()
        .expect("javac");
    assert!(valid.status.success(), "{valid:?}");
    assert!(dir.path().join("T.class").is_file());
}

#[cfg(feature = "ristretto")]
#[test]
fn native_verbose_reports_compilation_on_stderr() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(dir.path().join("T.java"), "class T { String s; }").expect("source");
    let out = Command::new(env!("CARGO_BIN_EXE_javac"))
        .current_dir(dir.path())
        .args(["--backend=ristretto", "-verbose", "T.java"])
        .output()
        .expect("javac");
    assert!(out.status.success(), "{out:?}");
    let log = String::from_utf8_lossy(&out.stderr);
    for part in ["[parsing", "T.java", "[loading", "[wrote", "T.class"] {
        assert!(log.contains(part), "{part} missing from {log}");
    }

    fs::write(
        dir.path().join("Broken.java"),
        "class Broken { Missing m; }",
    )
    .expect("source");
    let failed = Command::new(env!("CARGO_BIN_EXE_javac"))
        .current_dir(dir.path())
        .args([
            "--backend=ristretto",
            "-verbose",
            "-Xstdout",
            "log.txt",
            "Broken.java",
        ])
        .output()
        .expect("javac");
    assert_eq!(failed.status.code(), Some(1));
    let log = fs::read_to_string(dir.path().join("log.txt")).expect("redirected diagnostics");
    assert!(
        log.contains("[parsing Broken.java]") && log.contains("Missing"),
        "{log}"
    );
    assert!(
        !log.contains("[wrote") && !String::from_utf8_lossy(&failed.stderr).contains("[parsing")
    );
}

#[derive(Debug)]
struct JavacResults {
    compilation: Output,
    class_exists: bool,
    class_path_code: Option<i32>,
    class_path_class_exists: bool,
    failure_classic: Output,
    #[cfg(feature = "ristretto")]
    failure_annotated: Output,
    invalid_backend_code: Option<i32>,
}

#[test]
fn javac_success_and_compilation_failure_exit_codes() {
    let results = run_javac().expect("run javac success and failure cases");
    assert_eq!(Some(0), results.compilation.status.code());
    assert!(results.class_exists);
    assert_eq!(Some(0), results.class_path_code);
    assert!(results.class_path_class_exists);

    assert_eq!(Some(1), results.failure_classic.status.code());
    let classic_err = String::from_utf8_lossy(&results.failure_classic.stderr);
    assert!(
        classic_err.contains("Invalid.java:1: error:"),
        "expected classic format:\n{classic_err}"
    );

    #[cfg(feature = "ristretto")]
    {
        assert_eq!(Some(1), results.failure_annotated.status.code());
        let annotated_err = String::from_utf8_lossy(&results.failure_annotated.stderr);
        assert!(
            annotated_err.contains("error[J") && annotated_err.contains("-->"),
            "expected annotated format:\n{annotated_err}"
        );
    }

    assert_eq!(Some(2), results.invalid_backend_code);
}

#[cfg(feature = "openjdk")]
#[test]
fn javac_openjdk_backend_logs_vm_bootstrap() {
    let temporary_directory = tempfile::tempdir().expect("tempdir");
    let classes = temporary_directory.path().join("classes");
    fs::create_dir_all(&classes).expect("mkdir");
    let valid_source = temporary_directory.path().join("ValidJdk.java");
    fs::write(&valid_source, "public class ValidJdk {}").expect("write");

    let compilation = Command::new(env!("CARGO_BIN_EXE_javac"))
        .env("RISTRETTO_LOG", "ristretto_vm::vm::bootstrap=debug")
        .arg("--backend=openjdk")
        .arg("-d")
        .arg(&classes)
        .arg(&valid_source)
        .output()
        .expect("run javac --backend=openjdk");
    assert_eq!(Some(0), compilation.status.code());
    let trace = String::from_utf8_lossy(&compilation.stdout);
    assert!(trace.contains("Class file version Java "), "{trace}");
    assert!(!trace.contains('\x1b'));
    assert!(classes.join("ValidJdk.class").is_file());
}

#[test]
fn javac_cli_flags_env_vars_and_info_options() {
    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("CliInfo.java");
    fs::write(&src, "public class CliInfo {}").expect("write");

    let run = |args: &[&str], envs: &[(&str, &str)]| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_javac"));
        cmd.args(args);
        for (k, v) in envs {
            cmd.env(k, v);
        }
        cmd.output().expect("run javac")
    };

    // `-version` and `-help` via sync fast path
    let ver = run(&["-version"], &[]);
    assert_eq!(Some(0), ver.status.code());
    assert!(String::from_utf8_lossy(&ver.stdout).contains("javac "));

    let help = run(&["-help"], &[]);
    assert_eq!(Some(0), help.status.code());
    assert!(String::from_utf8_lossy(&help.stdout).contains("Usage: javac"));

    // Missing source files & invalid flag via sync fast path
    assert_eq!(Some(2), run(&[], &[]).status.code());
    assert_eq!(Some(2), run(&["--totally-invalid-flag"], &[]).status.code());

    // Separate-arg `--backend` and `--error-format` forms + missing value / invalid value errors
    let out_dir = dir.path().join("out");
    fs::create_dir_all(&out_dir).expect("mkdir");
    #[cfg(feature = "ristretto")]
    let (default_backend_name, default_err_fmt) = ("ristretto", "annotated");
    #[cfg(all(not(feature = "ristretto"), feature = "openjdk"))]
    let (default_backend_name, default_err_fmt) = ("openjdk", "classic");
    let ok_sep = run(
        &[
            "--backend",
            default_backend_name,
            "--error-format",
            default_err_fmt,
            "-d",
            out_dir.to_str().expect("utf8"),
            src.to_str().expect("utf8"),
        ],
        &[],
    );
    assert_eq!(Some(0), ok_sep.status.code());
    assert_eq!(Some(2), run(&["--backend"], &[]).status.code());
    assert_eq!(Some(2), run(&["--backend", "bogus"], &[]).status.code());
    assert_eq!(Some(2), run(&["--error-format"], &[]).status.code());
    assert_eq!(
        Some(2),
        run(&["--error-format", "bogus"], &[]).status.code()
    );
    assert_eq!(Some(2), run(&["--error-format=bogus"], &[]).status.code());

    // Environment variable overrides (valid & invalid)
    assert_eq!(
        Some(2),
        run(&["-version"], &[("RISTRETTO_JAVAC_BACKEND", "bogus")])
            .status
            .code()
    );
    assert_eq!(
        Some(2),
        run(&["-version"], &[("RISTRETTO_ERROR_FORMAT", "bogus")])
            .status
            .code()
    );
    let ok_env = run(
        &["-version"],
        &[
            ("RISTRETTO_JAVAC_BACKEND", default_backend_name),
            ("RISTRETTO_ERROR_FORMAT", default_err_fmt),
        ],
    );
    assert_eq!(Some(0), ok_env.status.code());

    // Async Tokio path via `RISTRETTO_LOG=warn` + `JAVA_VERSION` + `CLASSPATH`
    let async_ok = run(
        &[
            "-d",
            out_dir.to_str().expect("utf8"),
            src.to_str().expect("utf8"),
        ],
        &[
            ("RISTRETTO_LOG", "warn"),
            ("JAVA_VERSION", "25"),
            ("CLASSPATH", out_dir.to_str().expect("utf8")),
        ],
    );
    assert_eq!(Some(0), async_ok.status.code());
    let async_err = run(&["--invalid-async-flag"], &[("RISTRETTO_LOG", "warn")]);
    assert_eq!(Some(2), async_err.status.code());
}

fn run_javac() -> Result<JavacResults, Box<dyn Error>> {
    let temporary_directory = tempfile::tempdir()?;
    let classes = temporary_directory.path().join("classes");
    fs::create_dir_all(&classes)?;

    let valid_source = temporary_directory.path().join("Valid.java");
    fs::write(&valid_source, "public class Valid {}")?;
    let compilation = Command::new(env!("CARGO_BIN_EXE_javac"))
        .arg("-d")
        .arg(&classes)
        .arg(&valid_source)
        .output()?;
    let class_exists = classes.join("Valid.class").is_file();

    let class_path_source = temporary_directory.path().join("UsesValid.java");
    fs::write(
        &class_path_source,
        "public class UsesValid { private Valid value; }",
    )?;
    let class_path_status = Command::new(env!("CARGO_BIN_EXE_javac"))
        .env("CLASSPATH", &classes)
        .arg("-d")
        .arg(&classes)
        .arg(&class_path_source)
        .status()?;
    let class_path_code = class_path_status.code();
    let class_path_class_exists = classes.join("UsesValid.class").is_file();

    let invalid_source = temporary_directory.path().join("Invalid.java");
    fs::write(&invalid_source, "public class Invalid { not Java }")?;
    let failure_classic = Command::new(env!("CARGO_BIN_EXE_javac"))
        .arg(&invalid_source)
        .output()?;
    #[cfg(feature = "ristretto")]
    let failure_annotated = Command::new(env!("CARGO_BIN_EXE_javac"))
        .arg("--error-format=annotated")
        .arg(&invalid_source)
        .output()?;

    let invalid_backend = Command::new(env!("CARGO_BIN_EXE_javac"))
        .arg("--backend=unknown")
        .arg(&valid_source)
        .output()?;

    Ok(JavacResults {
        compilation,
        class_exists,
        class_path_code,
        class_path_class_exists,
        failure_classic,
        #[cfg(feature = "ristretto")]
        failure_annotated,
        invalid_backend_code: invalid_backend.status.code(),
    })
}

#[test]
fn default_source_path_and_missing_source_status() {
    let tmp = tempfile::tempdir().expect("directory");
    fs::write(tmp.path().join("Use.java"), "class Use { Dep d; }").expect("client");
    fs::write(tmp.path().join("Dep.java"), "class Dep {}").expect("dependency");
    let compile = |arg: &str| {
        Command::new(env!("CARGO_BIN_EXE_javac"))
            .env_remove("CLASSPATH")
            .current_dir(tmp.path())
            .arg(arg)
            .output()
            .expect("javac")
    };
    let output = compile("Use.java");
    assert!(output.status.success(), "{output:?}");
    assert!(tmp.path().join("Dep.class").is_file());
    assert_eq!(compile("Missing.java").status.code(), Some(2));
}

#[test]
fn diagnostic_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(dir.path().join("Bad.java"), "class Bad {Missing field;}").expect("source");
    for logged in [false, true] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_javac"));
        cmd.current_dir(dir.path())
            .env_remove("RUST_LOG")
            .env_remove("RISTRETTO_LOG");
        if logged {
            cmd.env("RISTRETTO_LOG", "warn");
        }
        let out = cmd
            .args(["-Xstdout", "diagnostics.txt", "Bad.java"])
            .output()
            .expect("javac");
        assert_eq!(out.status.code(), Some(1));
        assert!(out.stderr.is_empty(), "{out:?}");
        let path = dir.path().join("diagnostics.txt");
        assert!(
            fs::read_to_string(&path)
                .expect("diagnostics")
                .contains("Bad.java:1: error:")
        );
        fs::remove_file(path).expect("remove");
    }
}

#[test]
fn javac_feature_gated_backend_and_format_flags() {
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_javac"))
            .args(args)
            .output()
            .expect("run javac")
    };

    #[cfg(not(feature = "openjdk"))]
    {
        let disabled = run(&["--backend=openjdk", "-version"]);
        assert_eq!(Some(2), disabled.status.code(), "{disabled:?}");
        assert!(String::from_utf8_lossy(&disabled.stderr).contains("openjdk"));
    }
    #[cfg(not(feature = "ristretto"))]
    {
        let disabled = run(&["--backend=ristretto", "-version"]);
        assert_eq!(Some(2), disabled.status.code(), "{disabled:?}");
        assert!(String::from_utf8_lossy(&disabled.stderr).contains("ristretto"));
        let annotated_disabled = run(&["--error-format=annotated", "-version"]);
        assert_eq!(
            Some(2),
            annotated_disabled.status.code(),
            "{annotated_disabled:?}"
        );
        assert!(String::from_utf8_lossy(&annotated_disabled.stderr).contains("ristretto"));
    }
    let _ = run;
}

#[test]
fn cli_format_overrides_invalid_environment() {
    for flags in [
        &["--error-format=classic"][..],
        &["--error-format", "classic"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_javac"))
            .env("RISTRETTO_ERROR_FORMAT", "json")
            .args(flags)
            .arg("-version")
            .output()
            .expect("run javac");
        assert!(output.status.success(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stdout).contains("javac "));
    }

    #[cfg(feature = "ristretto")]
    let valid_backend = "ristretto";
    #[cfg(all(not(feature = "ristretto"), feature = "openjdk"))]
    let valid_backend = "openjdk";
    for flags in [
        vec![format!("--backend={valid_backend}")],
        vec!["--backend".to_string(), valid_backend.to_string()],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_javac"))
            .env("RISTRETTO_JAVAC_BACKEND", "bogus")
            .args(&flags)
            .arg("-version")
            .output()
            .expect("run javac");
        assert!(output.status.success(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stdout).contains("javac "));
    }
}

#[test]
fn invalid_version() {
    for logged in [false, true] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_javac"));
        cmd.env_remove("RUST_LOG").env_remove("RISTRETTO_LOG");
        if logged {
            cmd.env("RISTRETTO_LOG", "warn");
        }
        let out = cmd
            .env("JAVA_VERSION", "not-a-version")
            .arg("-version")
            .output()
            .expect("javac");
        assert!(!out.status.success(), "{out:?}");
    }
}

#[cfg(feature = "ristretto")]
#[test]
fn javac_cli_explain_and_color_flags() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bad = dir.path().join("ColorErr.java");
    fs::write(&bad, "class ColorErr { int x = \"oops\"; }\n").expect("write");

    // `--explain J0200` and `--explain=J0302` succeed with full explanation on stdout.
    for (args, expected_prefix) in [
        (&["--explain", "J0200"][..], "J0200:"),
        (&["--explain=J0302"][..], "J0302:"),
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_javac"))
            .args(args)
            .output()
            .expect("javac --explain");
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.starts_with(expected_prefix) && stdout.contains("Fix:"),
            "{stdout}"
        );
    }

    // Unknown `--explain` code exits with 2.
    let unknown = Command::new(env!("CARGO_BIN_EXE_javac"))
        .args(["--explain", "J9999"])
        .output()
        .expect("javac --explain J9999");
    assert_eq!(unknown.status.code(), Some(2), "{unknown:?}");
    assert!(
        String::from_utf8_lossy(&unknown.stderr).contains("unknown diagnostic code"),
        "{unknown:?}"
    );

    // `--color=always` emits ANSI escape sequences; `--color=never` and `NO_COLOR=1 --color=auto` omit them.
    let always = Command::new(env!("CARGO_BIN_EXE_javac"))
        .args(["--error-format=annotated", "--color=always"])
        .arg(&bad)
        .output()
        .expect("javac --color=always");
    assert_eq!(always.status.code(), Some(1), "{always:?}");
    assert!(
        String::from_utf8_lossy(&always.stderr).contains("\x1b["),
        "expected ANSI escapes:\n{}",
        String::from_utf8_lossy(&always.stderr)
    );

    let never = Command::new(env!("CARGO_BIN_EXE_javac"))
        .args(["--error-format=annotated", "--color=never"])
        .arg(&bad)
        .output()
        .expect("javac --color=never");
    assert_eq!(never.status.code(), Some(1), "{never:?}");
    assert!(!String::from_utf8_lossy(&never.stderr).contains("\x1b["));

    let auto_no_color = Command::new(env!("CARGO_BIN_EXE_javac"))
        .env("NO_COLOR", "1")
        .args(["--error-format=annotated", "--color=auto"])
        .arg(&bad)
        .output()
        .expect("javac --color=auto");
    assert_eq!(auto_no_color.status.code(), Some(1), "{auto_no_color:?}");
    assert!(!String::from_utf8_lossy(&auto_no_color.stderr).contains("\x1b["));

    let invalid_color = Command::new(env!("CARGO_BIN_EXE_javac"))
        .args(["--color=neon"])
        .arg(&bad)
        .output()
        .expect("javac --color=neon");
    assert_eq!(invalid_color.status.code(), Some(2), "{invalid_color:?}");

    let help = Command::new(env!("CARGO_BIN_EXE_javac"))
        .arg("-help")
        .output()
        .expect("javac -help");
    assert_eq!(help.status.code(), Some(0), "{help:?}");
    let help_text = String::from_utf8_lossy(&help.stdout);
    assert!(
        help_text.contains("--color=auto|always|never"),
        "{help_text}"
    );
    assert!(help_text.contains("--explain=<code>"), "{help_text}");
}

#[cfg(feature = "ristretto")]
#[test]
fn diagnostic_format_names_and_precedence() {
    let dir = tempfile::tempdir().expect("private compilation directory");
    fs::write(
        dir.path().join("Failure.java"),
        "class Failure { int n = false; }",
    )
    .expect("source");
    let run = |args: &[&str], env: Option<&str>| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_javac"));
        cmd.current_dir(dir.path())
            .env_remove("RISTRETTO_ERROR_FORMAT")
            .env_remove("RISTRETTO_LOG")
            .env_remove("RUST_LOG")
            .arg("--backend=ristretto")
            .arg("--color=never")
            .args(args);
        if let Some(value) = env {
            cmd.env("RISTRETTO_ERROR_FORMAT", value);
        }
        cmd.output().expect("run compiler")
    };

    let classic = "Failure.java:1: error: incompatible types: boolean cannot be converted to int";
    let annotated = "error[J0210]: incompatible types: required `int`, provided `boolean`";
    for (args, env, expected) in [
        (&["Failure.java"][..], None, classic),
        (&["Failure.java"], Some("classic"), classic),
        (&["Failure.java"], Some("annotated"), annotated),
        (
            &["--error-format=classic", "Failure.java"],
            Some("annotated"),
            classic,
        ),
        (
            &["--error-format", "annotated", "Failure.java"],
            Some("classic"),
            annotated,
        ),
    ] {
        let out = run(args, env);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{stderr}");
        assert_eq!(stderr.lines().next(), Some(expected), "{stderr}");
    }
    let help = run(&["-help"], None);
    assert!(String::from_utf8_lossy(&help.stdout).contains("--error-format=classic|annotated"));
    for (args, env, expected) in [
        (
            &["--error-format"][..],
            None,
            "error: --error-format requires an argument ('classic' or 'annotated')",
        ),
        (
            &["--error-format=json"],
            None,
            "error: invalid error format 'json'; expected 'classic' or 'annotated'",
        ),
        (
            &["Failure.java"],
            Some("json"),
            "error: invalid error format 'json'; expected 'classic' or 'annotated'",
        ),
    ] {
        let out = run(args, env);
        assert_eq!(out.status.code(), Some(2));
        assert_eq!(String::from_utf8_lossy(&out.stderr).trim(), expected);
    }
}

#[cfg(feature = "ristretto")]
#[test]
fn javac_cli_separate_color_and_explain_error_flags() {
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_javac"))
            .args(args)
            .output()
            .expect("run javac")
    };

    // `--color` missing value, valid separate value, and invalid separate value
    let missing_color = run(&["--color"]);
    assert_eq!(missing_color.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&missing_color.stderr).contains("--color requires an argument")
    );

    let valid_sep_color = run(&["--color", "never", "-version"]);
    assert_eq!(valid_sep_color.status.code(), Some(0));

    let invalid_sep_color = run(&["--color", "neon", "-version"]);
    assert_eq!(invalid_sep_color.status.code(), Some(2));

    // `--explain` missing value and `--explain=` unknown code
    let missing_explain = run(&["--explain"]);
    assert_eq!(missing_explain.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&missing_explain.stderr)
            .contains("--explain requires a diagnostic code")
    );

    let unknown_eq_explain = run(&["--explain=J9999"]);
    assert_eq!(unknown_eq_explain.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&unknown_eq_explain.stderr).contains("unknown diagnostic code")
    );
}

#[cfg(feature = "ristretto")]
fn host_platform_dir_name() -> &'static str {
    match std::env::consts::OS {
        "macos" => {
            if std::env::consts::ARCH == "x86_64" {
                "macos-x64"
            } else {
                "macos-aarch64"
            }
        }
        "windows" => {
            if std::env::consts::ARCH == "x86" {
                "windows-x86"
            } else {
                "windows-x64"
            }
        }
        _ => {
            if std::env::consts::ARCH == "aarch64" {
                "linux-aarch64"
            } else {
                "linux-x64"
            }
        }
    }
}

#[cfg(feature = "ristretto")]
#[test]
fn javac_cli_runtime_jdk_discovery_env_paths() {
    let dir = tempfile::tempdir().expect("tempdir");
    let platform = host_platform_dir_name();

    let make_synthetic_jdk = |root: &std::path::Path, version: &str| {
        fs::create_dir_all(root.join("lib")).expect("mkdir");
        fs::write(root.join("lib/modules"), b"jimg").expect("modules");
        fs::write(root.join("version.txt"), format!("{version}\n")).expect("version.txt");
    };

    let base_cmd = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_javac"));
        for var in [
            "RISTRETTO_JDK_25_HOME",
            "RISTRETTO_JDK_23_HOME",
            "RISTRETTO_JDKS_DIR",
            "RISTRETTO_JDK_HOME",
            "JAVA_HOME",
            "HOME",
            "USERPROFILE",
            "RISTRETTO_LOG",
            "RUST_LOG",
            "JAVA_VERSION",
        ] {
            cmd.env_remove(var);
        }
        cmd
    };

    // 1. RISTRETTO_JDKS_DIR/<requested> override
    let jdks_dir = dir.path().join("jdks");
    make_synthetic_jdk(&jdks_dir.join("25"), "25.0.1");
    let out1 = base_cmd()
        .env("RISTRETTO_JDKS_DIR", &jdks_dir)
        .env("JAVA_VERSION", "25")
        .arg("-version")
        .output()
        .expect("jdks_dir");
    assert!(out1.status.success(), "{out1:?}");
    assert!(String::from_utf8_lossy(&out1.stdout).contains("javac 25"));

    // 2. USERPROFILE fallback when HOME is unset
    let user_profile = dir.path().join("userprofile");
    make_synthetic_jdk(
        &user_profile.join(".ristretto").join(platform).join("25"),
        "25.0.2",
    );
    let out2 = base_cmd()
        .env("USERPROFILE", &user_profile)
        .env("JAVA_VERSION", "25")
        .arg("-version")
        .output()
        .expect("userprofile");
    assert!(out2.status.success(), "{out2:?}");

    // 3. Directory scan for non-LTS version (23) with multiple patch directories
    let scan_home = dir.path().join("scan_home");
    let scan_plat = scan_home.join(".ristretto").join(platform);
    make_synthetic_jdk(&scan_plat.join("23.0.1"), "23.0.1");
    make_synthetic_jdk(&scan_plat.join("23.0.2"), "23.0.2");
    fs::create_dir_all(scan_plat.join("unrelated")).expect("mkdir");
    let out3 = base_cmd()
        .env("HOME", &scan_home)
        .env("JAVA_VERSION", "23")
        .arg("-version")
        .output()
        .expect("scan");
    assert!(out3.status.success(), "{out3:?}");
    assert!(String::from_utf8_lossy(&out3.stdout).contains("javac 23"));

    // 4. JAVA_HOME fallback when HOME has no cached JDK
    let empty_home = dir.path().join("empty_home");
    fs::create_dir_all(&empty_home).expect("mkdir");
    let java_home = dir.path().join("explicit_java_home");
    make_synthetic_jdk(&java_home, "25.0.3");
    let out4 = base_cmd()
        .env("HOME", &empty_home)
        .env("JAVA_HOME", &java_home)
        .env("JAVA_VERSION", "25")
        .arg("-version")
        .output()
        .expect("java_home");
    assert!(out4.status.success(), "{out4:?}");
}
