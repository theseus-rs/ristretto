//! Bounded subprocess execution with output capture that cannot block on full pipes.

use serde::Serialize;
use std::io::{Result, Seek, SeekFrom, Write};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Debug, Serialize)]
pub struct Output {
    pub command: Vec<String>,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub stdout: String,
    pub stderr: String,
    pub seconds: f64,
}

impl Output {
    /// Whether the process completed successfully within its deadline.
    #[must_use]
    pub fn success(&self) -> bool {
        !self.timed_out && self.exit_code == Some(0)
    }

    /// Require a successful exit, including captured diagnostics on failure.
    ///
    /// # Errors
    /// Returns an error for a failed exit or deadline expiration.
    pub fn require_success(&self) -> Result<()> {
        if self.success() {
            return Ok(());
        }
        Err(std::io::Error::other(format!(
            "Command {:?} failed (exit {:?}, timed out: {})\n{}{}",
            self.command, self.exit_code, self.timed_out, self.stdout, self.stderr
        )))
    }
}

/// Always kill and reap the child, including when polling or reading fails.
struct ReapOnDrop(Child);

impl Drop for ReapOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Run a child with a deadline, file-backed output capture, and unconditional reaping.
///
/// # Errors
/// Returns errors opening capture files, spawning, polling, killing or reading output.
pub fn run(command: &mut Command, timeout: Duration) -> Result<Output> {
    run_with_stdin(command, None, timeout)
}

/// Run a child with optional file-backed stdin, a deadline, file-backed output capture, and
/// unconditional reaping.
///
/// # Errors
/// Returns errors opening capture files, writing stdin, spawning, polling, killing or reading output.
pub fn run_with_stdin(
    command: &mut Command,
    stdin_bytes: Option<&[u8]>,
    timeout: Duration,
) -> Result<Output> {
    let arguments = std::iter::once(command.get_program())
        .chain(command.get_args())
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect();
    // Files avoid both pipe-buffer deadlocks and unbounded reader-thread joins. The fixtures
    // do not spawn descendants; kill + wait contains every timed-out invocation.
    let mut stdout = tempfile::tempfile()?;
    let mut stderr = tempfile::tempfile()?;
    if let Some(bytes) = stdin_bytes {
        let mut stdin = tempfile::tempfile()?;
        stdin.write_all(bytes)?;
        stdin.seek(SeekFrom::Start(0))?;
        command.stdin(Stdio::from(stdin));
    } else {
        command.stdin(Stdio::null());
    }
    command
        .stdout(Stdio::from(stdout.try_clone()?))
        .stderr(Stdio::from(stderr.try_clone()?));
    let start = Instant::now();
    let mut child = ReapOnDrop(command.spawn()?);
    let (status, timed_out) = loop {
        if let Some(status) = child.0.try_wait()? {
            break (status, false);
        }
        if start.elapsed() >= timeout {
            child.0.kill()?;
            break (child.0.wait()?, true);
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let seconds = start.elapsed().as_secs_f64();
    stdout.seek(SeekFrom::Start(0))?;
    stderr.seek(SeekFrom::Start(0))?;
    let mut stdout_bytes = Vec::new();
    let mut stderr_bytes = Vec::new();
    std::io::copy(&mut stdout, &mut stdout_bytes)?;
    std::io::copy(&mut stderr, &mut stderr_bytes)?;
    Ok(Output {
        command: arguments,
        exit_code: status.code(),
        timed_out,
        stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
        stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
        seconds,
    })
}

#[cfg(test)]
#[expect(
    clippy::panic_in_result_fn,
    reason = "subprocess regression tests assert captured outcomes"
)]
mod tests {
    use super::*;
    use std::io::Write;

    const CHILD_MODE: &str = "RISTRETTO_HARNESS_CHILD_MODE";

    #[test]
    #[ignore = "subprocess fixture for process helper tests"]
    #[expect(
        clippy::exit,
        reason = "subprocess test fixture intentionally exits with a non-zero status code"
    )]
    fn child_process() -> Result<()> {
        match std::env::var(CHILD_MODE).as_deref() {
            Ok("sleep") => {
                println!("started");
                std::io::stdout().flush()?;
                std::thread::sleep(Duration::from_secs(30));
            }
            Ok("output") => {
                let bytes = vec![b'x'; 256 * 1024];
                std::io::stdout().write_all(&bytes)?;
                std::io::stderr().write_all(&bytes)?;
                std::process::exit(7);
            }
            Ok("echo_stdin") => {
                let mut buf = Vec::new();
                std::io::Read::read_to_end(&mut std::io::stdin(), &mut buf)?;
                std::io::stdout().write_all(&buf)?;
                std::io::stdout().flush()?;
            }
            _ => {}
        }
        Ok(())
    }

    fn child(mode: &str) -> Result<Command> {
        let mut command = Command::new(std::env::current_exe()?);
        let module = module_path!()
            .split_once("::")
            .map_or("", |(_, module)| module);
        command
            .args([
                "--exact",
                &format!("{module}::child_process"),
                "--ignored",
                "--nocapture",
            ])
            .env(CHILD_MODE, mode);
        Ok(command)
    }

    #[test]
    fn timeout_kills_and_reaps_child() -> Result<()> {
        let output = run(&mut child("sleep")?, Duration::from_millis(200))?;
        assert!(output.timed_out);
        assert!(!output.success());
        assert!(output.seconds < 10.0);
        assert!(output.require_success().is_err());
        Ok(())
    }

    #[test]
    fn captures_both_streams_and_rejects_failed_exit() -> Result<()> {
        let output = run(&mut child("output")?, Duration::from_secs(10))?;
        assert!(!output.timed_out);
        assert_eq!(output.exit_code, Some(7));
        assert!(output.stdout.len() >= 256 * 1024);
        assert!(output.stderr.len() >= 256 * 1024);
        assert!(output.require_success().is_err());
        Ok(())
    }

    #[test]
    fn passes_stdin_and_accepts_successful_exit() -> Result<()> {
        let output = run_with_stdin(
            &mut child("echo_stdin")?,
            Some(b"hello stdin"),
            Duration::from_secs(10),
        )?;
        assert!(!output.timed_out);
        assert!(output.success());
        output.require_success()?;
        assert!(output.stdout.contains("hello stdin"));
        Ok(())
    }
}
