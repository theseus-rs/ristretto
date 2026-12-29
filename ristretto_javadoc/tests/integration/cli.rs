//! Integration tests for the `javadoc` CLI binary (`CARGO_BIN_EXE_javadoc`) and `OpenJDK` 25
//! differential parity checks.

#![expect(
    clippy::panic_in_result_fn,
    reason = "integration tests use assertions inside Result-returning tests"
)]

use std::collections::BTreeSet;
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use walkdir::WalkDir;

const JAVADOC_BIN: &str = env!("CARGO_BIN_EXE_javadoc");

fn local_openjdk_25_javadoc() -> Option<PathBuf> {
    ristretto_test_util::jdk::find_openjdk_25_tool("javadoc")
}

fn collect_relative_files(root: &Path) -> Result<BTreeSet<String>, Box<dyn Error>> {
    let mut files = BTreeSet::new();
    for entry in WalkDir::new(root) {
        let entry = entry?;
        if !entry.file_type().is_dir() {
            let relative = entry.path().strip_prefix(root)?;
            files.insert(relative.to_string_lossy().replace('\\', "/"));
        }
    }
    Ok(files)
}

#[test]
fn test_cli_help_version_and_error_exit_codes() -> Result<(), Box<dyn Error>> {
    // --version with -J options
    let version = Command::new(JAVADOC_BIN)
        .env("RISTRETTO_LOG", "ristretto_vm::vm::bootstrap=debug")
        .args(["-J-Duser.language=en", "-J-Xmx256m", "--version"])
        .output()?;
    assert_eq!(Some(0), version.status.code());
    let version_stdout = String::from_utf8_lossy(&version.stdout);
    assert!(
        version_stdout.contains("Class file version Java "),
        "{version_stdout}"
    );
    assert!(!version_stdout.contains('\x1b'));
    assert!(
        version_stdout
            .lines()
            .any(|line| line.starts_with("javadoc ")),
        "unexpected --version output: {version_stdout:?}"
    );

    // --help
    let help = Command::new(JAVADOC_BIN).arg("--help").output()?;
    assert_eq!(Some(0), help.status.code());
    let help_stdout = String::from_utf8_lossy(&help.stdout);
    assert!(help_stdout.contains("Usage:"));
    assert!(help_stdout.contains("-d <directory>"));

    // No arguments -> exit code 2 (CMDERR)
    let no_args = Command::new(JAVADOC_BIN).output()?;
    assert_eq!(Some(2), no_args.status.code());

    // Invalid flag -> exit code 1 (ERROR)
    let bad_flag = Command::new(JAVADOC_BIN)
        .arg("--unknown-javadoc-flag")
        .output()?;
    assert_eq!(Some(1), bad_flag.status.code());

    // Missing source -> exit code 1 (ERROR)
    let missing = Command::new(JAVADOC_BIN)
        .arg("/nonexistent/MissingSource.java")
        .output()?;
    assert_eq!(Some(1), missing.status.code());

    // Bare -J -> exit code 1
    let bare_j = Command::new(JAVADOC_BIN)
        .args(["-J", "--version"])
        .output()?;
    assert_eq!(Some(1), bare_j.status.code());
    let bare_j_stderr = String::from_utf8_lossy(&bare_j.stderr);
    assert!(bare_j_stderr.contains("The -J option should not be followed by a space"));

    // Verify exact exit-code parity against local OpenJDK 25 javadoc when installed, reusing the
    // exit codes captured above without spawning Ristretto a second time for the same cases.
    if let Some(openjdk_javadoc) = local_openjdk_25_javadoc() {
        let cases: [(&[&str], Option<i32>); 6] = [
            (
                &["-J-Duser.language=en", "-J-Xmx256m", "--version"],
                version.status.code(),
            ),
            (&["--help"], help.status.code()),
            (&[], no_args.status.code()),
            (&["--unknown-javadoc-flag"], bad_flag.status.code()),
            (&["/nonexistent/MissingSource.java"], missing.status.code()),
            (&["-J", "--version"], bare_j.status.code()),
        ];
        for (args, ristretto_code) in cases {
            let jdk_status = Command::new(&openjdk_javadoc).args(args).output()?.status;
            assert_eq!(
                jdk_status.code(),
                ristretto_code,
                "exit code mismatch for args {args:?}"
            );
        }
    }

    Ok(())
}

#[test]
fn test_cli_launcher_error_paths_and_env_vars() -> Result<(), Box<dyn Error>> {
    // JAVA_VERSION + CLASSPATH + invalid -J option exercises env handling and apply_vm_options error.
    let bad_vm_opt = Command::new(JAVADOC_BIN)
        .env("JAVA_VERSION", "25")
        .env("CLASSPATH", "/tmp/test.jar")
        .args(["-J-Xmxbad", "--version"])
        .output()?;
    assert_eq!(Some(1), bad_vm_opt.status.code());
    assert!(String::from_utf8_lossy(&bad_vm_opt.stderr).contains("Invalid maximum heap size"));

    // -J-Xss1 passes parse_memory_size but fails ConfigurationBuilder::build().
    let bad_stack = Command::new(JAVADOC_BIN)
        .args(["-J-Xss1", "--version"])
        .output()?;
    assert_eq!(Some(3), bad_stack.status.code());
    assert!(String::from_utf8_lossy(&bad_stack.stderr).contains("Maximum Java stack size"));

    // Invalid RISTRETTO_JDK_HOME fails Javadoc::new cleanly without network I/O.
    let missing_jdk = tempfile::tempdir()?;
    let vm_fail = Command::new(JAVADOC_BIN)
        .env_remove("RISTRETTO_JDK_25_HOME")
        .env_remove("RISTRETTO_JDKS_DIR")
        .env("RISTRETTO_JDK_HOME", missing_jdk.path())
        .arg("--version")
        .output()?;
    assert_eq!(Some(3), vm_fail.status.code());
    assert_ne!(String::from_utf8_lossy(&vm_fail.stderr).trim(), "");
    Ok(())
}

#[test]
fn test_cli_generates_html_docs_with_openjdk_parity() -> Result<(), Box<dyn Error>> {
    let temp_dir = tempfile::tempdir()?;
    let src_dir = temp_dir.path().join("src").join("demo");
    fs::create_dir_all(&src_dir)?;

    fs::write(
        src_dir.join("Greeter.java"),
        r#"package demo;

/**
 * Produces localized greetings.
 *
 * @author Alice
 * @version 1.0
 * @since 1.0
 */
public class Greeter {
    /**
     * Create a new greeter.
     */
    public Greeter() {}

    /**
     * Greet a named recipient.
     *
     * @param name recipient name
     * @return greeting message
     * @throws IllegalArgumentException if {@code name} is blank
     */
    public String greet(String name) {
        if (name == null || name.isBlank()) {
            throw new IllegalArgumentException("name required");
        }
        return "Hello, " + name + "!";
    }
}
"#,
    )?;

    let out_dir = temp_dir.path().join("out");
    let source_root = temp_dir.path().join("src");
    let output = Command::new(JAVADOC_BIN)
        .arg("-J-Duser.language=en")
        .arg("-d")
        .arg(&out_dir)
        .arg("-sourcepath")
        .arg(&source_root)
        .arg("-doctitle")
        .arg("Demo API")
        .arg("-windowtitle")
        .arg("Demo")
        .arg("-author")
        .arg("-version")
        .arg("demo")
        .output()?;

    assert_eq!(
        Some(0),
        output.status.code(),
        "javadoc CLI failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let greeter_html = fs::read_to_string(out_dir.join("demo/Greeter.html"))?;
    assert!(greeter_html.contains("Produces localized greetings."));
    assert!(greeter_html.contains("Greet a named recipient."));
    assert!(greeter_html.contains("Alice"));
    assert!(greeter_html.contains("IllegalArgumentException"));
    assert!(out_dir.join("index.html").is_file());
    assert!(out_dir.join("allclasses-index.html").is_file());
    assert!(out_dir.join("overview-tree.html").is_file());

    if let Some(openjdk_javadoc) = local_openjdk_25_javadoc() {
        let jdk_out = temp_dir.path().join("out-jdk");
        let jdk_output = Command::new(&openjdk_javadoc)
            .arg("-J-Duser.language=en")
            .arg("-d")
            .arg(&jdk_out)
            .arg("-sourcepath")
            .arg(&source_root)
            .arg("-doctitle")
            .arg("Demo API")
            .arg("-windowtitle")
            .arg("Demo")
            .arg("-author")
            .arg("-version")
            .arg("demo")
            .output()?;
        assert_eq!(Some(0), jdk_output.status.code());

        assert_eq!(
            collect_relative_files(&jdk_out)?,
            collect_relative_files(&out_dir)?,
            "CLI generated file set must match OpenJDK 25"
        );
        assert_eq!(
            fs::read_to_string(jdk_out.join("type-search-index.js"))?,
            fs::read_to_string(out_dir.join("type-search-index.js"))?
        );
        assert_eq!(
            fs::read_to_string(jdk_out.join("member-search-index.js"))?,
            fs::read_to_string(out_dir.join("member-search-index.js"))?
        );
    }

    Ok(())
}
