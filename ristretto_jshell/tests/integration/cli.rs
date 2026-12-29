//! CLI integration tests for the `jshell` binary (piped I/O, `-J` options, `OpenJDK` 25 parity,
//! and Unix PTY interactive terminal verification).

#![expect(
    clippy::panic_in_result_fn,
    reason = "CLI integration tests use assertions in Result-returning tests"
)]

use std::error::Error;
use std::fs;
use std::io::Write;
use std::process::{Command, Output, Stdio};

fn jshell_bin() -> &'static str {
    env!("CARGO_BIN_EXE_jshell")
}

fn run_cli(args: &[&str], stdin_data: &str) -> Result<Output, Box<dyn Error>> {
    // Each CLI saves its replay history at shutdown. Concurrent sessions need independent stores.
    let prefs = tempfile::tempdir()?;
    let mut child = Command::new(jshell_bin())
        .arg("-J-Xint")
        .arg(format!(
            "-J-Djava.util.prefs.userRoot={}",
            prefs.path().display()
        ))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(stdin_data.as_bytes())?;
    }
    Ok(child.wait_with_output()?)
}

fn normalize_output(text: &str) -> String {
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

#[test]
fn cli_help_version_and_invalid_flag() -> Result<(), Box<dyn Error>> {
    let help = run_cli(&["--help"], "")?;
    assert_eq!(Some(0), help.status.code());
    let help_out = String::from_utf8_lossy(&help.stdout);
    assert!(help_out.contains("Usage:   jshell"));
    assert!(help_out.contains("--class-path"));
    assert!(help_out.contains("--feedback"));

    let help_extra = run_cli(&["-X"], "")?;
    assert_eq!(Some(0), help_extra.status.code());
    let help_extra_out = String::from_utf8_lossy(&help_extra.stdout);
    assert!(help_extra_out.contains("--execution"));
    assert!(help_extra_out.contains("--add-exports"));

    let prefs = tempfile::tempdir()?;
    let version = Command::new(jshell_bin())
        .env("RISTRETTO_LOG", "ristretto_vm::vm::bootstrap=debug")
        .arg(format!(
            "-J-Djava.util.prefs.userRoot={}",
            prefs.path().display()
        ))
        .arg("--version")
        .output()?;
    assert_eq!(Some(0), version.status.code());
    let version_out = String::from_utf8_lossy(&version.stdout);
    assert!(version_out.lines().any(|line| line.starts_with("jshell ")));
    assert!(
        version_out.contains("Class file version Java "),
        "{version_out}"
    );
    assert!(!version_out.contains('\x1b'));

    let invalid = run_cli(&["--unknown-option-for-test"], "")?;
    assert_eq!(Some(1), invalid.status.code());
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&invalid.stdout),
        String::from_utf8_lossy(&invalid.stderr)
    );
    assert!(
        combined.contains("Unknown option"),
        "expected Unknown option diagnostic, got: {combined}"
    );
    Ok(())
}

#[test]
fn cli_launcher_error_paths_and_env_vars() -> Result<(), Box<dyn Error>> {
    // Bare -J fails during split_cli_arguments before booting a VM.
    let bare_j = Command::new(jshell_bin()).arg("-J").output()?;
    assert_eq!(Some(1), bare_j.status.code());
    assert!(
        String::from_utf8_lossy(&bare_j.stderr).contains("-J requires a runtime flag argument")
    );

    // JAVA_VERSION + CLASSPATH + malformed -J option exercises env var parsing and apply_vm_options error.
    let bad_vm_opt = Command::new(jshell_bin())
        .env("JAVA_VERSION", "25")
        .env("CLASSPATH", "/tmp/test.jar")
        .arg("-J-D=bad")
        .output()?;
    assert_eq!(Some(1), bad_vm_opt.status.code());
    assert!(String::from_utf8_lossy(&bad_vm_opt.stderr).contains("invalid system property option"));

    // Invalid RISTRETTO_JDK_HOME fails JShell::new cleanly without network I/O.
    let missing_jdk = tempfile::tempdir()?;
    let vm_fail = Command::new(jshell_bin())
        .env_remove("RISTRETTO_JDK_25_HOME")
        .env_remove("RISTRETTO_JDKS_DIR")
        .env("RISTRETTO_JDK_HOME", missing_jdk.path())
        .arg("--version")
        .output()?;
    assert_eq!(Some(1), vm_fail.status.code());
    assert_ne!(String::from_utf8_lossy(&vm_fail.stderr).trim(), "");
    Ok(())
}

#[test]
fn cli_piped_evaluation_dash_j_startup_and_feedback_modes() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let startup = temp.path().join("startup.jsh");
    fs::write(&startup, "int greetCode() { return 2025; }\n")?;
    let startup_str = startup.to_string_lossy().into_owned();

    let script = concat!(
        "1 + 2\n",
        "int x = 42;\n",
        "x * 2\n",
        "greetCode()\n",
        "System.getProperty(\"ristretto.test.prop\")\n",
        "/vars\n",
        "/methods\n",
        "/exit\n",
    );
    let output = run_cli(
        &[
            "-J-Dristretto.test.prop=from-dash-J",
            "--startup",
            &startup_str,
            "--feedback",
            "concise",
        ],
        script,
    )?;
    assert_eq!(
        Some(0),
        output.status.code(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("$1 ==> 3"), "stdout:\n{stdout}");
    assert!(
        !stdout.contains("x ==> 42"),
        "concise mode omits var declaration echo:\n{stdout}"
    );
    assert!(stdout.contains("==> 84"), "stdout:\n{stdout}");
    assert!(stdout.contains("==> 2025"), "stdout:\n{stdout}");
    assert!(stdout.contains("==> \"from-dash-J\""), "stdout:\n{stdout}");
    assert!(stdout.contains("|    int x = 42"), "stdout:\n{stdout}");
    assert!(stdout.contains("|    int greetCode()"), "stdout:\n{stdout}");

    // Normal mode echoes variable declarations (`x ==> 42`) and banner.
    let normal = run_cli(&["--no-startup"], "int x = 42;\n/exit\n")?;
    assert_eq!(Some(0), normal.status.code());
    let normal_stdout = String::from_utf8_lossy(&normal.stdout);
    assert!(
        normal_stdout.contains("Welcome to JShell"),
        "stdout:\n{normal_stdout}"
    );
    assert!(
        normal_stdout.contains("x ==> 42"),
        "stdout:\n{normal_stdout}"
    );
    assert!(
        normal_stdout.contains("Goodbye"),
        "stdout:\n{normal_stdout}"
    );

    // Short concise flag (-q).
    let quiet = run_cli(&["-q", "--no-startup"], "10 + 20\n/exit\n")?;
    assert_eq!(Some(0), quiet.status.code());
    let quiet_stdout = String::from_utf8_lossy(&quiet.stdout);
    assert!(
        quiet_stdout.contains("$1 ==> 30"),
        "stdout:\n{quiet_stdout}"
    );
    assert!(
        !quiet_stdout.contains("Welcome to JShell"),
        "stdout:\n{quiet_stdout}"
    );

    // Silent mode (-s)
    let silent = run_cli(
        &["-s", "--no-startup"],
        "System.out.println(\"SILENT_OK\");\n/exit\n",
    )?;
    assert_eq!(Some(0), silent.status.code());
    let silent_stdout = String::from_utf8_lossy(&silent.stdout);
    assert!(silent_stdout.contains("SILENT_OK"));
    assert!(!silent_stdout.contains("Welcome to JShell"));

    // Verbose mode (-v)
    let verbose = run_cli(&["-v", "--no-startup"], "2 + 3\n/exit\n")?;
    assert_eq!(Some(0), verbose.status.code());
    let verbose_stdout = String::from_utf8_lossy(&verbose.stdout);
    assert!(verbose_stdout.contains("$1 ==> 5"));
    assert!(verbose_stdout.contains("created scratch variable $1 : int"));
    Ok(())
}

#[tokio::test]
async fn cli_class_path_loads_compiled_class() -> Result<(), Box<dyn Error>> {
    let temp = tempfile::tempdir()?;
    let classes_dir = temp.path().join("classes");
    fs::create_dir_all(&classes_dir)?;

    let compiler_config = ristretto_jshell::ConfigurationBuilder::new()
        .interpreted(true)
        .build()?;
    let compiler = ristretto_javac::Compiler::new(compiler_config).await?;
    let classes = compiler
        .compile_source(
            "demo.CliHelper",
            "package demo; public class CliHelper { public static String tag() { return \"CLI_CP_OK\"; } }",
        )
        .await?;
    for (name, bytes) in &classes {
        let path = classes_dir.join(format!("{}.class", name.replace('.', "/")));
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, bytes)?;
    }
    compiler.shutdown().await?;

    let cp_arg = classes_dir.to_string_lossy().into_owned();
    let output = run_cli(
        &["--class-path", &cp_arg, "-q", "--no-startup"],
        "demo.CliHelper.tag()\n/exit\n",
    )?;
    assert_eq!(
        Some(0),
        output.status.code(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("==> \"CLI_CP_OK\""), "stdout:\n{stdout}");
    Ok(())
}

#[test]
fn cli_differential_parity_with_openjdk_25() -> Result<(), Box<dyn Error>> {
    let Some(openjdk_jshell) = ristretto_test_util::jdk::find_openjdk_25_tool("jshell") else {
        return Ok(());
    };

    let script = concat!(
        "1 + 2\n",
        "int x = 21;\n",
        "x * 2\n",
        "record Boxed(String value) {}\n",
        "new Boxed(\"ok\").value()\n",
        "/vars\n",
        "/types\n",
        "/drop x\n",
        "/reset\n",
        "/exit\n",
    );

    let ristretto = run_cli(&["-q", "--no-startup", "-"], script)?;
    let prefs = tempfile::tempdir()?;
    let mut jdk_child = Command::new(&openjdk_jshell)
        .arg(format!(
            "-J-Djava.util.prefs.userRoot={}",
            prefs.path().display()
        ))
        .args(["--execution", "local", "-q", "--no-startup", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Some(mut stdin) = jdk_child.stdin.take() {
        stdin.write_all(script.as_bytes())?;
    }
    let jdk = jdk_child.wait_with_output()?;

    assert_eq!(jdk.status.code(), ristretto.status.code());
    assert_eq!(
        normalize_output(&String::from_utf8_lossy(&jdk.stdout)),
        normalize_output(&String::from_utf8_lossy(&ristretto.stdout))
    );

    // Also verify invalid flag exit code parity.
    let ristretto_bad = run_cli(&["--invalid-flag-parity"], "")?;
    let jdk_bad = Command::new(&openjdk_jshell)
        .args(["--execution", "local", "--invalid-flag-parity"])
        .output()?;
    assert_eq!(jdk_bad.status.code(), ristretto_bad.status.code());
    Ok(())
}

#[cfg(unix)]
#[expect(
    unsafe_code,
    reason = "Unix PTY integration test opens a real pseudo-terminal with libc"
)]
fn open_unix_pty() -> Option<(std::os::fd::OwnedFd, std::os::fd::OwnedFd)> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    // SAFETY: Standard POSIX PTY allocation sequence (`posix_openpt` / `grantpt` /
    // `unlockpt` / `ptsname` / `open` / `ioctl(TIOCSWINSZ)`).
    unsafe {
        let master = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC);
        if master < 0 {
            return None;
        }
        let master = OwnedFd::from_raw_fd(master);
        if libc::grantpt(master.as_raw_fd()) != 0 || libc::unlockpt(master.as_raw_fd()) != 0 {
            return None;
        }
        let name = libc::ptsname(master.as_raw_fd());
        if name.is_null() {
            return None;
        }
        let slave = libc::open(name, libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC);
        if slave < 0 {
            return None;
        }
        let ws = libc::winsize {
            ws_row: 24,
            ws_col: 80,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let _ = libc::ioctl(slave, libc::TIOCSWINSZ, &raw const ws);
        Some((master, OwnedFd::from_raw_fd(slave)))
    }
}

#[cfg(unix)]
#[expect(
    unsafe_code,
    reason = "Unix PTY integration test reads available bytes using libc::poll/read"
)]
fn read_pty_chunk(
    master_raw: i32,
    timeout_ms: i32,
    out: &mut Vec<u8>,
) -> Result<bool, Box<dyn Error>> {
    let mut pollfd = libc::pollfd {
        fd: master_raw,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: `pollfd` points to a single valid `libc::pollfd`.
    let ready = unsafe { libc::poll(&raw mut pollfd, 1, timeout_ms) };
    if ready <= 0 || (pollfd.revents & libc::POLLIN) == 0 {
        return Ok(false);
    }
    let mut buf = [0u8; 4096];
    // SAFETY: `buf` is a valid writable byte buffer of length 4096.
    let n = unsafe { libc::read(master_raw, buf.as_mut_ptr().cast(), buf.len()) };
    if n <= 0 {
        return Ok(false);
    }
    let count = usize::try_from(n)?;
    if let Some(slice) = buf.get(..count) {
        out.extend_from_slice(slice);
    }
    Ok(true)
}

#[cfg(unix)]
#[test]
#[expect(
    unsafe_code,
    reason = "Unix PTY integration test writes commands to a real pseudo-terminal with libc"
)]
fn cli_interactive_unix_pty_session() -> Result<(), Box<dyn Error>> {
    use std::io::Read;
    use std::os::fd::AsRawFd;
    use std::time::{Duration, Instant};

    let Some((master_fd, slave_fd)) = open_unix_pty() else {
        // Some restricted sandboxes disallow /dev/ptmx; skip gracefully in that case.
        return Ok(());
    };

    let stdin_fd = slave_fd.try_clone()?;
    let stdout_fd = slave_fd.try_clone()?;
    let prefs = tempfile::tempdir()?;
    let mut child = Command::new(jshell_bin())
        .arg(format!(
            "-J-Djava.util.prefs.userRoot={}",
            prefs.path().display()
        ))
        .args(["-J-Xint", "--no-startup"])
        .env("TERM", "xterm-256color")
        .stdin(Stdio::from(stdin_fd))
        .stdout(Stdio::from(stdout_fd))
        .stderr(Stdio::piped())
        .spawn()?;
    drop(slave_fd);

    let master_raw = master_fd.as_raw_fd();
    let mut captured = Vec::new();
    let mut sent_stage = 0u8;
    let deadline = Instant::now() + Duration::from_secs(180);

    while Instant::now() < deadline {
        let _ = read_pty_chunk(master_raw, 200, &mut captured)?;

        let text = String::from_utf8_lossy(&captured);
        if sent_stage == 0 && text.contains("jshell>") {
            let cmd = b"1 + 2\r";
            // SAFETY: `cmd` points to valid readable bytes.
            let _ = unsafe { libc::write(master_raw, cmd.as_ptr().cast(), cmd.len()) };
            sent_stage = 1;
        } else if sent_stage == 1 && text.contains("$1 ==> 3") {
            let cmd = b"/exit\r";
            // SAFETY: `cmd` points to valid readable bytes.
            let _ = unsafe { libc::write(master_raw, cmd.as_ptr().cast(), cmd.len()) };
            sent_stage = 2;
        }

        if let Some(status) = child.try_wait()? {
            while read_pty_chunk(master_raw, 100, &mut captured)? {}
            let mut stderr_text = String::new();
            if let Some(mut stderr) = child.stderr.take() {
                let _ = stderr.read_to_string(&mut stderr_text);
            }
            let output_text = String::from_utf8_lossy(&captured);
            assert_eq!(
                Some(0),
                status.code(),
                "PTY session exited non-zero: stderr={stderr_text:?}, pty={output_text:?}"
            );
            assert!(
                output_text.contains("jshell>"),
                "missing jshell prompt in PTY output: {output_text:?}"
            );
            assert!(
                output_text.contains("$1 ==> 3"),
                "missing evaluation result in PTY output: {output_text:?}"
            );
            assert!(
                output_text.contains("Goodbye"),
                "missing Goodbye in PTY output: {output_text:?}"
            );
            return Ok(());
        }
    }

    let _ = child.kill();
    let _ = child.wait();
    panic!(
        "PTY session timed out; captured output so far: {:?}",
        String::from_utf8_lossy(&captured)
    );
}
