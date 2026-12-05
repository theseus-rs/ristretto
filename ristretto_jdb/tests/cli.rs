//! End-to-end CLI integration tests running the compiled `jdb` binary against a real `OpenJDK`
//! `HotSpot` JVM across launch, `-attach`, `-listenany`, and meta-option modes.

#![cfg(all(feature = "cli", not(target_family = "wasm")))]
#![forbid(unsafe_code)]

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use tempfile::TempDir;

const JDB_BIN: &str = env!("CARGO_BIN_EXE_jdb");

const CLI_DEBUGGEE: &str = r#"public class CliApp {
    public static int shared = 5;
    public int counter = 1;
    public String greeting = "hello";
    public int[] nums = new int[] { 2, 4, 6 };

    public int triple(int v) {
        int out = v * 3;
        return out;
    }

    public void work() {
        int a = 3;
        int b = 4;
        int total = a + b;
        int t = triple(total); // STOP_HERE
        this.counter = t;
        System.out.println("CLI_DONE total=" + total + " counter=" + this.counter);
    }

    public static void main(String[] args) {
        CliApp app = new CliApp();
        app.work();
    }
}
"#;

fn find_jdk_bin() -> Option<(PathBuf, PathBuf)> {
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

    for bin in candidates {
        let java = bin.join(if cfg!(windows) { "java.exe" } else { "java" });
        let javac = bin.join(if cfg!(windows) { "javac.exe" } else { "javac" });
        if java.is_file()
            && javac.is_file()
            && let Ok(out) = Command::new(&javac).arg("--version").output()
            && out.status.success()
            && String::from_utf8_lossy(&out.stdout).contains(" 25.")
        {
            return Some((java, javac));
        }
    }
    None
}

fn line_of(source: &str, marker: &str) -> Option<i32> {
    let (idx, _) = source
        .lines()
        .enumerate()
        .find(|(_, line)| line.contains(marker))?;
    i32::try_from(idx + 1).ok()
}

fn compile_cli_app(javac: &Path) -> std::io::Result<TempDir> {
    let dir = TempDir::new()?;
    let src = dir.path().join("CliApp.java");
    std::fs::write(&src, CLI_DEBUGGEE)?;
    let out = Command::new(javac).arg("-g").arg(&src).output()?;
    if !out.status.success() {
        return Err(std::io::Error::other(format!(
            "javac failed: {}",
            String::from_utf8_lossy(&out.stderr)
        )));
    }
    Ok(dir)
}

#[test]
fn test_cli_help_version_listconnectors_and_errors() {
    let help = Command::new(JDB_BIN)
        .arg("-help")
        .output()
        .expect("jdb -help");
    assert_eq!(help.status.code(), Some(0));
    let help_out = String::from_utf8_lossy(&help.stdout);
    assert!(help_out.contains("Usage: jdb"));
    assert!(help_out.contains("-attach"));
    assert!(help_out.contains("-listenany"));
    assert!(help_out.contains("-listconnectors"));

    let version = Command::new(JDB_BIN)
        .arg("-version")
        .output()
        .expect("jdb -version");
    assert_eq!(version.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&version.stdout).contains("This is jdb version"));

    let connectors = Command::new(JDB_BIN)
        .arg("-listconnectors")
        .output()
        .expect("jdb -listconnectors");
    assert_eq!(connectors.status.code(), Some(0));
    let conn_out = String::from_utf8_lossy(&connectors.stdout);
    assert!(conn_out.contains("com.sun.jdi.SocketAttach"));
    assert!(conn_out.contains("com.sun.jdi.SocketListen"));
    assert!(conn_out.contains("com.sun.jdi.CommandLineLaunch"));

    let bad = Command::new(JDB_BIN)
        .arg("-definitely-not-a-flag")
        .output()
        .expect("bad flag");
    assert_eq!(bad.status.code(), Some(2));
}

#[test]
fn test_cli_launch_interactive_full_session() {
    let Some((java, javac)) = find_jdk_bin() else {
        return;
    };
    let dir = compile_cli_app(&javac).expect("compile CliApp");
    let stop_line = line_of(CLI_DEBUGGEE, "STOP_HERE").expect("stop line");

    let script = format!(
        "\
stop at CliApp:{stop_line}
run
where
wherei
locals
list
print a + b
eval this.triple(5)
dump this
dump this.nums
set total = 10
print total
step
locals
step up
next
threads
threadgroups
classes
class CliApp
methods CliApp
fields CliApp
classpath
watch CliApp.counter
cont
cont
"
    );

    let mut child = Command::new(JDB_BIN)
        .env("JDB_JAVA_BIN", &java)
        .arg("-sourcepath")
        .arg(dir.path())
        .arg("-classpath")
        .arg(dir.path())
        .arg("CliApp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn jdb");

    {
        let mut stdin = child.stdin.take().expect("stdin");
        stdin.write_all(script.as_bytes()).expect("write script");
    }
    let output = child.wait_with_output().expect("wait jdb");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(0),
        "jdb exited with {:?}\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}",
        output.status.code()
    );
    assert!(
        stdout.contains("Deferring breakpoint CliApp:"),
        "stdout:\n{stdout}"
    );
    assert!(
        stdout.contains("Breakpoint hit: \"thread=main\", CliApp.work()"),
        "stdout:\n{stdout}"
    );
    assert!(
        stdout.contains("[1] CliApp.work (CliApp.java:"),
        "stdout:\n{stdout}"
    );
    assert!(stdout.contains("total = 7"), "stdout:\n{stdout}");
    assert!(stdout.contains("a + b = 7"), "stdout:\n{stdout}");
    assert!(stdout.contains("this.triple(5) = 15"), "stdout:\n{stdout}");
    assert!(stdout.contains("greeting: \"hello\""), "stdout:\n{stdout}");
    assert!(stdout.contains("{ 2, 4, 6 }"), "stdout:\n{stdout}");
    assert!(stdout.contains("total = 10"), "stdout:\n{stdout}");
    assert!(stdout.contains("CliApp.triple()"), "stdout:\n{stdout}");
    assert!(stdout.contains("v = 10"), "stdout:\n{stdout}");
    assert!(stdout.contains("** classes list **"), "stdout:\n{stdout}");
    assert!(stdout.contains("Class: CliApp"), "stdout:\n{stdout}");
    assert!(stdout.contains("CliApp triple(int)"), "stdout:\n{stdout}");
    assert!(stdout.contains("int counter"), "stdout:\n{stdout}");
    assert!(
        stdout.contains("Field (CliApp.counter) is modified, will be 30:"),
        "stdout:\n{stdout}"
    );
    assert!(
        stdout.contains("The application exited"),
        "stdout:\n{stdout}"
    );
    assert!(
        stdout.contains("CLI_DONE total=10 counter=30"),
        "stdout:\n{stdout}"
    );
}

#[test]
fn test_cli_attach_to_hotspot() {
    let Some((java, javac)) = find_jdk_bin() else {
        return;
    };
    let dir = compile_cli_app(&javac).expect("compile CliApp");
    let stop_line = line_of(CLI_DEBUGGEE, "STOP_HERE").expect("stop line");

    let mut jvm = Command::new(&java)
        .arg("-agentlib:jdwp=transport=dt_socket,server=y,suspend=y,address=127.0.0.1:0")
        .arg("-cp")
        .arg(dir.path())
        .arg("CliApp")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn hotspot");

    let mut jvm_out = BufReader::new(jvm.stdout.take().expect("jvm stdout"));
    let mut banner = String::new();
    jvm_out.read_line(&mut banner).expect("read banner");
    let port = banner
        .rsplit_once(':')
        .map(|(_, p)| p.trim().to_string())
        .expect("parse port");

    let script = format!("stop at CliApp:{stop_line}\ncont\nprint total\ncont\n");
    let mut jdb = Command::new(JDB_BIN)
        .arg("-attach")
        .arg(format!("127.0.0.1:{port}"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn jdb -attach");
    {
        let mut stdin = jdb.stdin.take().expect("stdin");
        stdin.write_all(script.as_bytes()).expect("write script");
    }
    let out = jdb.wait_with_output().expect("wait jdb");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "STDOUT:\n{stdout}\nSTDERR:\n{stderr}"
    );
    assert!(stdout.contains("Breakpoint hit:"), "stdout:\n{stdout}");
    assert!(stdout.contains("total = 7"), "stdout:\n{stdout}");
    assert!(
        stdout.contains("The application exited"),
        "stdout:\n{stdout}"
    );

    let status = jvm.wait().expect("wait jvm");
    assert!(status.success());
}

#[test]
fn test_cli_listenany_from_hotspot() {
    let Some((java, javac)) = find_jdk_bin() else {
        return;
    };
    let dir = compile_cli_app(&javac).expect("compile CliApp");
    let stop_line = line_of(CLI_DEBUGGEE, "STOP_HERE").expect("stop line");

    let mut jdb = Command::new(JDB_BIN)
        .arg("-listenany")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn jdb -listenany");

    let mut jdb_stdout = BufReader::new(jdb.stdout.take().expect("jdb stdout"));
    let mut listen_addr = String::new();
    let mut line = String::new();
    while jdb_stdout.read_line(&mut line).expect("read jdb line") > 0 {
        if let Some(addr) = line.strip_prefix("Listening at address:") {
            listen_addr = addr.trim().to_string();
            break;
        }
        line.clear();
    }
    assert_ne!(listen_addr, "", "jdb did not report listening address");

    let jvm = Command::new(&java)
        .arg(format!(
            "-agentlib:jdwp=transport=dt_socket,server=n,suspend=y,address={listen_addr}"
        ))
        .arg("-cp")
        .arg(dir.path())
        .arg("CliApp")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn hotspot connecting to jdb");

    {
        let mut stdin = jdb.stdin.take().expect("jdb stdin");
        let script = format!("stop at CliApp:{stop_line}\ncont\nprint greeting\ncont\n");
        stdin.write_all(script.as_bytes()).expect("write script");
    }

    let mut rest_out = String::new();
    let mut buf = String::new();
    while jdb_stdout.read_line(&mut buf).unwrap_or(0) > 0 {
        rest_out.push_str(&buf);
        buf.clear();
    }
    let jdb_status = jdb.wait().expect("wait jdb");
    let jvm_out = jvm.wait_with_output().expect("wait jvm");
    assert_eq!(jdb_status.code(), Some(0), "jdb output:\n{rest_out}");
    assert!(jvm_out.status.success());
    assert!(
        rest_out.contains("Breakpoint hit:"),
        "jdb output:\n{rest_out}"
    );
    assert!(
        rest_out.contains("greeting = \"hello\""),
        "jdb output:\n{rest_out}"
    );
    assert!(
        rest_out.contains("The application exited"),
        "jdb output:\n{rest_out}"
    );
}

#[test]
fn test_cli_meta_and_advanced_commands() {
    let Some((java, javac)) = find_jdk_bin() else {
        return;
    };
    let dir = compile_cli_app(&javac).expect("compile CliApp");
    let stop_line = line_of(CLI_DEBUGGEE, "STOP_HERE").expect("stop line");
    let class_file = dir.path().join("CliApp.class");

    let cmd_file = dir.path().join("commands.jdb");
    std::fs::write(&cmd_file, "# comment from command file\nuse\nexclude\n")
        .expect("write cmd file");

    let script = format!(
        "\
# initial comment
stop at CliApp:{stop_line}
stop
monitor print total
monitor
run
up 1
down 1
threadlocks
lock this
disablegc this
enablegc this
read {}
redefine CliApp {}
unmonitor 1
clear CliApp:{stop_line}
clear
repeat on
repeat off
help
version
connectors
cont
",
        cmd_file.display(),
        class_file.display()
    );

    let mut child = Command::new(JDB_BIN)
        .env("JDB_JAVA_BIN", &java)
        .arg("-sourcepath")
        .arg(dir.path())
        .arg("-classpath")
        .arg(dir.path())
        .arg("CliApp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn jdb");
    {
        let mut stdin = child.stdin.take().expect("stdin");
        stdin.write_all(script.as_bytes()).expect("write script");
    }
    let out = child.wait_with_output().expect("wait jdb");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "STDOUT:\n{stdout}\nSTDERR:\n{stderr}"
    );
    assert!(stdout.contains("1: print total"), "stdout:\n{stdout}");
    assert!(stdout.contains("total = 7"), "stdout:\n{stdout}");
    assert!(stdout.contains("[2] CliApp.main"), "stdout:\n{stdout}");
    assert!(
        stdout.contains("Monitor information for thread main"),
        "stdout:\n{stdout}"
    );
    assert!(
        stdout.contains("Monitor information for instance of CliApp"),
        "stdout:\n{stdout}"
    );
    assert!(
        stdout.contains("GC Disabled for this:"),
        "stdout:\n{stdout}"
    );
    assert!(stdout.contains("GC Enabled for this:"), "stdout:\n{stdout}");
    assert!(
        stdout.contains("Redefined class CliApp"),
        "stdout:\n{stdout}"
    );
    assert!(
        stdout.contains("Unmonitoring 1: print total"),
        "stdout:\n{stdout}"
    );
    assert!(
        stdout.contains("Removed: breakpoint CliApp:"),
        "stdout:\n{stdout}"
    );
    assert!(stdout.contains("No breakpoints set."), "stdout:\n{stdout}");
    assert!(stdout.contains("Repeat is on."), "stdout:\n{stdout}");
    assert!(stdout.contains("Repeat is off."), "stdout:\n{stdout}");
    assert!(stdout.contains("** command list **"), "stdout:\n{stdout}");
    assert!(
        stdout.contains("The application exited"),
        "stdout:\n{stdout}"
    );
}
