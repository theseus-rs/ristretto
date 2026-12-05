//! Library integration tests for `ristretto_jshell`.

#![cfg(not(target_family = "wasm"))]
#![expect(
    clippy::panic_in_result_fn,
    reason = "integration tests use assertions in Result-returning async tests"
)]

use ristretto_javac::Compiler;
use ristretto_jshell::{ConfigurationBuilder, FeedbackMode, JShell, JShellError, JShellOptions};
use std::io::Cursor;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use tokio::sync::Mutex;

fn normalize_jshell_output(text: &str) -> String {
    text.replace("\r\n", "\n")
        .lines()
        .map(|line| {
            if line.starts_with("|  Welcome to JShell -- Version ") {
                "|  Welcome to JShell -- Version <VERSION>"
            } else if line.starts_with("jshell ") {
                "jshell <VERSION>"
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn openjdk_25_jshell_path() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        let base = PathBuf::from(home).join(".ristretto");
        let platform = match (std::env::consts::OS, std::env::consts::ARCH) {
            ("linux", "x86_64") => Some("linux-x64"),
            ("linux", "aarch64") => Some("linux-aarch64"),
            ("macos", "aarch64") => Some("macos-aarch64"),
            ("macos", "x86_64") => Some("macos-x64"),
            ("windows", "x86_64") => Some("windows-x64"),
            ("windows", "aarch64") => Some("windows-aarch64"),
            _ => None,
        };
        if let Some(platform) = platform {
            let root = base.join(platform).join("25");
            if cfg!(target_os = "macos") {
                candidates.push(root.join("Contents/Home/bin"));
            }
            candidates.push(root.join("bin"));
        }
    }
    if let Some(java_home) = std::env::var_os("JAVA_HOME") {
        candidates.push(PathBuf::from(java_home).join("bin"));
    }

    let exe = if cfg!(windows) {
        "jshell.exe"
    } else {
        "jshell"
    };
    for bin in candidates {
        let candidate = bin.join(exe);
        if candidate.is_file()
            && let Ok(out) = Command::new(&candidate).arg("--version").output()
            && out.status.success()
            && String::from_utf8_lossy(&out.stdout).contains("25.")
        {
            return Some(candidate);
        }
    }
    None
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "reuses a single warm JShell VM across snippet, command, feedback, startup, classpath, and flag checks"
)]
async fn library_eval_script_covers_snippets_commands_modes_startup_and_classpath()
-> Result<(), Box<dyn std::error::Error>> {
    let config = ConfigurationBuilder::new().interpreted(true).build()?;
    let jshell = JShell::new(config).await?;

    // 1. Expressions, variables, methods, classes, records, imports, multi-line snippets,
    //    and slash commands (/vars, /methods, /types, /imports, /list, /drop, /reset, /exit).
    let script = concat!(
        "1 + 2\n",
        "int x = 42;\n",
        "x * 2\n",
        "int square(int n) {\n",
        "    return n * n;\n",
        "}\n",
        "square(7)\n",
        "record Point(int a, int b) {\n",
        "    int sum() { return a + b; }\n",
        "}\n",
        "new Point(3, 4).sum()\n",
        "class Greeter {\n",
        "    String hello(String name) { return \"Hello \" + name; }\n",
        "}\n",
        "new Greeter().hello(\"Ristretto\")\n",
        "import java.util.List;\n",
        "List.of(10, 20, 30).size()\n",
        "/vars\n",
        "/methods\n",
        "/types\n",
        "/imports\n",
        "/list\n",
        "/drop x\n",
        "/vars\n",
        "/reset\n",
        "/vars\n",
        "/exit\n",
    );
    let options = JShellOptions::new()
        .with_feedback(FeedbackMode::Normal)
        .with_no_startup(true);
    let output = jshell.eval_script(script, &options).await?;
    assert!(
        output.is_success(),
        "eval_script failed (code {}): stderr={}",
        output.exit_code,
        output.stderr
    );
    assert!(
        output.stdout.contains("$1 ==> 3"),
        "stdout:\n{}",
        output.stdout
    );
    assert!(
        output.stdout.contains("x ==> 42"),
        "stdout:\n{}",
        output.stdout
    );
    assert!(
        output.stdout.contains("==> 84"),
        "stdout:\n{}",
        output.stdout
    );
    assert!(
        output.stdout.contains("created method square(int)"),
        "stdout:\n{}",
        output.stdout
    );
    assert!(
        output.stdout.contains("==> 49"),
        "stdout:\n{}",
        output.stdout
    );
    assert!(
        output.stdout.contains("created record Point"),
        "stdout:\n{}",
        output.stdout
    );
    assert!(
        output.stdout.contains("==> 7"),
        "stdout:\n{}",
        output.stdout
    );
    assert!(
        output.stdout.contains("created class Greeter"),
        "stdout:\n{}",
        output.stdout
    );
    assert!(
        output.stdout.contains("==> \"Hello Ristretto\""),
        "stdout:\n{}",
        output.stdout
    );
    assert!(
        output.stdout.contains("==> 3"),
        "stdout:\n{}",
        output.stdout
    );
    assert!(
        output.stdout.contains("|    int x = 42"),
        "stdout:\n{}",
        output.stdout
    );
    assert!(
        output.stdout.contains("|    int square(int)"),
        "stdout:\n{}",
        output.stdout
    );
    assert!(
        output.stdout.contains("|    record Point"),
        "stdout:\n{}",
        output.stdout
    );
    assert!(
        output.stdout.contains("|    class Greeter"),
        "stdout:\n{}",
        output.stdout
    );
    assert!(
        output.stdout.contains("|    import java.util.List"),
        "stdout:\n{}",
        output.stdout
    );
    assert!(
        output.stdout.contains("|  dropped variable x"),
        "stdout:\n{}",
        output.stdout
    );
    assert!(
        output.stdout.contains("|  Resetting state."),
        "stdout:\n{}",
        output.stdout
    );
    assert!(
        output.stdout.contains("|  Goodbye"),
        "stdout:\n{}",
        output.stdout
    );

    // 2. Startup script (--startup <file>).
    let temp = tempfile::tempdir()?;
    let startup_file = temp.path().join("init.jsh");
    std::fs::write(&startup_file, "int magicNumber() { return 1337; }\n")?;
    let startup_options = JShellOptions::new()
        .with_feedback(FeedbackMode::Concise)
        .with_startup(startup_file.to_string_lossy());
    let startup_out = jshell
        .eval_script("magicNumber()\n/exit\n", &startup_options)
        .await?;
    assert!(startup_out.is_success());
    assert!(
        startup_out.stdout.contains("==> 1337"),
        "stdout:\n{}",
        startup_out.stdout
    );

    // 3. Feedback modes: silent (-s), concise (-q), verbose (-v) plus System.out/System.err capture.
    let silent_out = jshell
        .eval_script(
            "System.out.println(\"CAPTURED_\" + (40 + 2));\nSystem.err.println(\"ERR_\" + (3 + 4));\n/exit\n",
            &JShellOptions::new()
                .with_feedback(FeedbackMode::Silent)
                .with_no_startup(true),
        )
        .await?;
    assert!(silent_out.is_success());
    assert!(
        silent_out.stdout.contains("CAPTURED_42"),
        "expected computed System.out output in stdout: {}",
        silent_out.stdout
    );
    assert!(
        silent_out.stderr.contains("ERR_7"),
        "expected computed System.err output in stderr: {}",
        silent_out.stderr
    );
    assert!(
        !silent_out.stdout.contains("Welcome to JShell"),
        "silent mode should suppress banner: {}",
        silent_out.stdout
    );

    let verbose_out = jshell
        .eval_script(
            "10 + 5\n/exit\n",
            &JShellOptions::new()
                .with_feedback(FeedbackMode::Verbose)
                .with_no_startup(true),
        )
        .await?;
    assert!(verbose_out.is_success());
    assert!(verbose_out.stdout.contains("$1 ==> 15"));
    assert!(
        verbose_out
            .stdout
            .contains("created scratch variable $1 : int"),
        "verbose mode output:\n{}",
        verbose_out.stdout
    );

    // 4. --class-path loading an external compiled class in a named package.
    let classes_dir = temp.path().join("classes");
    std::fs::create_dir_all(&classes_dir)?;
    let compiler_config = ConfigurationBuilder::new().interpreted(true).build()?;
    let compiler = Compiler::new(compiler_config).await?;
    let classes = compiler
        .compile_source(
            "demo.HelperLib",
            "package demo; public class HelperLib { public static int answer() { return 9001; } }",
        )
        .await?;
    for (name, bytes) in &classes {
        let rel_path = name.replace('.', "/");
        let path = classes_dir.join(format!("{rel_path}.class"));
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, bytes)?;
    }
    compiler.shutdown().await?;

    let cp_options = JShellOptions::new()
        .add_class_path(&classes_dir)
        .with_feedback(FeedbackMode::Concise)
        .with_no_startup(true);
    let cp_out = jshell
        .eval_script("demo.HelperLib.answer()\n/exit\n", &cp_options)
        .await?;
    assert!(cp_out.is_success(), "stderr: {}", cp_out.stderr);
    assert!(
        cp_out.stdout.contains("==> 9001"),
        "classpath stdout:\n{}",
        cp_out.stdout
    );

    // 5. --help, --version, --help-extra, and invalid flag.
    let help_out = jshell
        .eval_script("", &JShellOptions::new().with_extra_arg("--help"))
        .await?;
    assert!(help_out.is_success());
    assert!(help_out.stdout.contains("Usage:   jshell"));

    let version_out = jshell
        .eval_script("", &JShellOptions::new().with_extra_arg("--version"))
        .await?;
    assert!(version_out.is_success());
    assert!(version_out.stdout.trim().starts_with("jshell "));

    let invalid_out = jshell
        .eval_script(
            "",
            &JShellOptions::new().with_extra_arg("--not-a-valid-jshell-option"),
        )
        .await?;
    assert_eq!(1, invalid_out.exit_code);
    assert!(
        invalid_out.stderr.contains("Unknown option")
            || invalid_out.stdout.contains("Unknown option"),
        "expected Unknown option, stdout={:?} stderr={:?}",
        invalid_out.stdout,
        invalid_out.stderr
    );

    // 6. Verify shutdown releases the VM.
    let vm_weak = Arc::downgrade(jshell.vm());
    jshell.shutdown().await?;
    assert!(vm_weak.upgrade().is_none(), "JShell VM survived shutdown");
    Ok(())
}

#[tokio::test]
async fn library_run_and_run_with_options_use_virtualized_vm_streams()
-> Result<(), Box<dyn std::error::Error>> {
    let stdout_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let stderr_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let config = ConfigurationBuilder::new()
        .interpreted(true)
        .stdin(Arc::new(Mutex::new(Cursor::new(
            b"6 * 7\n/exit\n".to_vec(),
        ))))
        .stdout(stdout_buf.clone())
        .stderr(stderr_buf.clone())
        .build()?;
    let jshell = JShell::new(config).await?;

    jshell.run(&["-q", "--no-startup"]).await?;
    let stdout = String::from_utf8(stdout_buf.lock().await.clone())?;
    assert!(stdout.contains("$1 ==> 42"), "stdout:\n{stdout}");

    let err = jshell
        .run_with_options(&JShellOptions::new().with_extra_arg("--bad-flag-xyz"))
        .await
        .expect_err("expected error for invalid flag");
    assert!(matches!(err, JShellError::ExecutionFailed { exit_code: 1 }));
    assert_eq!(1, err.exit_code());

    jshell.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn differential_parity_against_openjdk_25() -> Result<(), Box<dyn std::error::Error>> {
    let Some(openjdk_jshell) = openjdk_25_jshell_path() else {
        return Ok(());
    };

    let config = ConfigurationBuilder::new().interpreted(true).build()?;
    let jshell = JShell::new(config).await?;

    let script = concat!(
        "1 + 2\n",
        "int a = 10;\n",
        "int b = 32;\n",
        "a + b\n",
        "int dbl(int v) { return v * 2; }\n",
        "dbl(21)\n",
        "record Pair(int first, int second) {}\n",
        "new Pair(1, 2)\n",
        "/vars\n",
        "/methods\n",
        "/types\n",
        "/drop a\n",
        "/exit\n",
    );

    // Compare across concise (-q) and silent (-s) feedback modes.
    for (flag, mode) in [("-q", FeedbackMode::Concise), ("-s", FeedbackMode::Silent)] {
        let jdk_output = Command::new(&openjdk_jshell)
            .args(["--execution", "local", flag, "--no-startup", "-"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .and_then(|mut child| {
                use std::io::Write;
                if let Some(mut stdin) = child.stdin.take() {
                    stdin.write_all(script.as_bytes())?;
                }
                child.wait_with_output()
            })?;

        let ristretto_out = jshell
            .eval_script(
                script,
                &JShellOptions::new()
                    .with_feedback(mode)
                    .with_no_startup(true)
                    .with_script("-"),
            )
            .await?;

        assert_eq!(
            jdk_output.status.code(),
            Some(ristretto_out.exit_code),
            "exit code mismatch for mode {flag}"
        );
        let jdk_stdout = normalize_jshell_output(&String::from_utf8_lossy(&jdk_output.stdout));
        let ristretto_stdout = normalize_jshell_output(&ristretto_out.stdout);
        assert_eq!(
            jdk_stdout, ristretto_stdout,
            "stdout mismatch against OpenJDK 25 for mode {flag}"
        );
    }

    jshell.shutdown().await?;
    Ok(())
}
