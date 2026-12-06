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
    public int touches;
    public boolean touch() { touches++; return true; }
    public String greeting = "hello";
    public int[] nums = new int[] { 2, 4, 6 };

    public static int plusShared(int v) { return v + shared; }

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
        System.out.println("CLI_DONE total=" + total + " counter=" + this.counter
            + " interrupted=" + Thread.currentThread().isInterrupted());
    }

    public static void main(String[] args) {
        CliApp app = new CliApp();
        app.work();
    }
}
"#;

const EVENT_DEBUGGEE: &str = r#"public class EventApp {
    static class Problem extends RuntimeException {}
    int value;
    Thread contender;
    volatile boolean done;
    synchronized void change() {
        contender = new Thread(() -> {
            synchronized (this) {}
            while (!done) Thread.yield();
        }, "event-contender");
        contender.start();
        long deadline = System.nanoTime() + 10_000_000_000L;
        while (contender.getState() != Thread.State.BLOCKED) {
            if (System.nanoTime() > deadline) throw new AssertionError("contender did not block");
            Thread.yield();
        }
        synchronized (this) {
            value += 7;
            try { throw new Problem(); }
            catch (Problem expected) { value = 8; }
        }
    }
    public static void main(String[] args) throws InterruptedException {
        EventApp app = new EventApp();
        app.change();
        app.done = true;
        app.contender.join();
        System.out.println("EVENT_DONE " + app.value);
    }
}
"#;

fn find_jdk_bin() -> Option<(PathBuf, PathBuf)> {
    let bin_dir = ristretto_test_util::jdk::find_openjdk_25_bin(&["java", "javac"])?;
    Some((
        ristretto_test_util::jdk::tool_in_bin(&bin_dir, "java"),
        ristretto_test_util::jdk::tool_in_bin(&bin_dir, "javac"),
    ))
}

fn line_of(source: &str, marker: &str) -> Option<i32> {
    let (idx, _) = source
        .lines()
        .enumerate()
        .find(|(_, line)| line.contains(marker))?;
    i32::try_from(idx + 1).ok()
}

fn compile_app(javac: &Path, class_name: &str, source: &str) -> std::io::Result<TempDir> {
    let dir = TempDir::new()?;
    let src = dir.path().join(format!("{class_name}.java"));
    std::fs::write(&src, source)?;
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

fn interactive_session_script(stop_line: i32) -> String {
    format!(
        "\
stop at CliApp:{stop_line}
run
where
wherei
locals
list
print a + b
print false && touch()
print true || touch()
print this.touches
print true & touch()
print false | touch()
print true ^ touch()
print this.touches
set counter = 8
set shared = 9
print triple(counter)
print plusShared(2)
print this.plusShared(3)
print CliApp.plusShared(4)
eval this.triple(5)
dump this
dump this.nums
set this.counter = 11
set CliApp.shared = 19
set this.nums[1] = 12
print this.greeting + this.nums[1]
eval new CliApp().triple(3)
set total = counter + CliApp.shared + this.nums[1]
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
    )
}

#[test]
fn test_cli_launch_interactive_full_session() {
    let Some((java, javac)) = find_jdk_bin() else {
        return;
    };
    let dir = compile_app(&javac, "CliApp", CLI_DEBUGGEE).expect("compile CliApp");
    let stop_line = line_of(CLI_DEBUGGEE, "STOP_HERE").expect("stop line");

    let script = interactive_session_script(stop_line);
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
    assert!(
        output.status.success(),
        "debugger failed: {stdout}\n{stderr}"
    );
    for expected in [
        "Deferring breakpoint CliApp:",
        "Breakpoint hit: \"thread=main\", CliApp.work()",
        "[1] CliApp.work (CliApp.java:",
        "total = 7",
        "a + b = 7",
        "false && touch() = false",
        "true || touch() = true",
        "this.touches = 0",
        "true & touch() = true",
        "false | touch() = true",
        "true ^ touch() = false",
        "this.touches = 3",
        "triple(counter) = 24",
        "plusShared(2) = 11",
        "this.plusShared(3) = 12",
        "CliApp.plusShared(4) = 13",
        "this.triple(5) = 15",
        "greeting: \"hello\"",
        "{ 2, 4, 6 }",
        r#"this.greeting + this.nums[1] = "hello12""#,
        "new CliApp().triple(3) = 9",
        "total = 42",
        "CliApp.triple()",
        "v = 42",
        "** classes list **",
        "Class: CliApp",
        "CliApp triple(int)",
        "int counter",
        "Field (CliApp.counter) is modified, will be 126:",
        "The application exited",
        "CLI_DONE total=42 counter=126",
    ] {
        assert!(
            stdout.contains(expected),
            "missing {expected:?} in debugger output:\n{stdout}"
        );
    }
}

#[test]
fn deferred_events_identify_field_access_exception_and_monitor_owner() {
    let Some((java, javac)) = find_jdk_bin() else {
        return;
    };
    let dir = compile_app(&javac, "EventApp", EVENT_DEBUGGEE).expect("compile event fixture");
    let mut child = Command::new(JDB_BIN)
        .env("JDB_JAVA_BIN", java)
        .arg("-classpath")
        .arg(dir.path())
        .arg("EventApp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("launch debugger");
    let script = b"watch all EventApp.value
catch caught EventApp$Problem
monitor threadlocks
run
lock this
cont
unwatch all EventApp.value
cont
print this.value
ignore caught EventApp$Problem
unmonitor 1
trace method exits
cont
untrace methods
cont
";
    child
        .stdin
        .take()
        .expect("debugger stdin")
        .write_all(script)
        .expect("write debugger commands");
    let output = child.wait_with_output().expect("wait for debugger");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    for message in [
        "Set deferred watchpoint EventApp.value",
        "Field (EventApp.value) access encountered",
        "Field (EventApp.value) is modified, will be 7",
        "Owned by: main, entry count: 2",
        "Waiting thread: event-contender",
        "Removed: watchpoint EventApp.value",
        "Exception occurred: EventApp$Problem (caught)",
        "this.value = 7",
        "Removed: exception catch EventApp$Problem",
        "Method exited: return value = <void value>, \"thread=main\", EventApp.change()",
        "EVENT_DONE 8",
    ] {
        assert!(stdout.contains(message), "missing {message} in {stdout}");
    }
    assert_eq!(
        stdout
            .matches("Owned monitor: instance of EventApp")
            .count(),
        3,
        "{stdout}"
    );
    assert_eq!(
        stdout.matches("Field (EventApp.value)").count(),
        2,
        "{stdout}"
    );
}

#[test]
fn overloaded_breakpoints_distinguish_array_and_varargs_signatures() {
    let Some((java, javac)) = find_jdk_bin() else {
        return;
    };
    let source = r#"public class Overload {
        static int apply(String[] names, int[][] values) { return names.length + values[0][0]; }
        static int apply(String one) { return one.length(); }
        static int apply(int... values) { return values[0]; }
        public static void main(String[] args) {
            System.out.println("total " + (apply("hello") + apply(new String[]{"one"}, new int[][]{{27}}) + apply(3, 7)));
        }
    }"#;
    let dir = compile_app(&javac, "Overload", source).expect("compile overloads");
    let mut child = Command::new(JDB_BIN)
        .env("JDB_JAVA_BIN", java)
        .arg("-classpath")
        .arg(dir.path())
        .arg("Overload")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("launch debugger");
    let script = b"stop in Overload.main
run
stop in Overload.apply
stop in Overload.apply(int...)
stop in Overload.apply(java.lang.String[], int[][])
cont
print values[0][0]
cont
print values[1]
cont
";
    child
        .stdin
        .take()
        .expect("debugger input")
        .write_all(script)
        .expect("write commands");
    let output = child.wait_with_output().expect("debugger output");
    let text = String::from_utf8_lossy(&output.stdout);
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{text}\n{errors}");
    assert!(
        text.contains("overloaded") || errors.contains("overloaded"),
        "{text}\n{errors}"
    );
    assert_eq!(text.matches("Breakpoint hit:").count(), 3, "{text}");
    for expected in ["values[0][0] = 27", "values[1] = 7", "total 36"] {
        assert!(
            text.contains(expected),
            "missing {expected} in {text}\n{errors}"
        );
    }
}

#[test]
fn read_and_write_watchpoints_can_be_removed_independently() {
    let Some((java, javac)) = find_jdk_bin() else {
        return;
    };
    let source = r#"public class Fields {
        static int value;
        public static void main(String[] args) {
            value = 13;
            value += 4;
            System.out.println("final value " + value);
        }
    }"#;
    let dir = compile_app(&javac, "Fields", source).expect("compile watchpoint fixture");
    for (initial, clear, reinstall, expected) in [
        (
            "watch all Fields.value",
            "unwatch access Fields.value",
            "watch access Fields.value",
            "is modified, will be 13",
        ),
        (
            "watch access Fields.value\nwatch Fields.value",
            "unwatch Fields.value",
            "watch Fields.value",
            "access encountered",
        ),
    ] {
        let mut child = Command::new(JDB_BIN)
            .env("JDB_JAVA_BIN", &java)
            .arg("-classpath")
            .arg(dir.path())
            .arg("Fields")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("launch debugger");
        // Reinstall the other watch while suspended, then remove both active requests.
        let script =
            format!("{initial}\n{clear}\nrun\n{reinstall}\nunwatch all Fields.value\ncont\n");
        child
            .stdin
            .take()
            .expect("debugger stdin")
            .write_all(script.as_bytes())
            .expect("commands");
        let output = child.wait_with_output().expect("wait for debugger");
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "{text}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            text.contains(&format!("Field (Fields.value) {expected}")),
            "{text}"
        );
        assert_eq!(text.matches("Field (Fields.value)").count(), 1, "{text}");
        assert!(text.contains("final value 17"), "{text}");
    }
}

#[test]
fn removing_a_monitor_preserves_the_other_monitor_ids() {
    let Some(bin) = ristretto_test_util::jdk::find_openjdk_25_bin(&["java", "jdb"]) else {
        return;
    };
    let java = ristretto_test_util::jdk::tool_in_bin(&bin, "java");
    let reference = ristretto_test_util::jdk::tool_in_bin(&bin, "jdb");
    let script = b"monitor print 11\nmonitor print 22\nunmonitor 1\nmonitor print 33\nmonitor\nunmonitor 2\nunmonitor 3\nmonitor print 44\nmonitor\nquit\n";
    for debugger in [reference.as_path(), Path::new(JDB_BIN)] {
        let mut child = Command::new(debugger)
            .env("JDB_JAVA_BIN", &java)
            .args(["-launch", "com.sun.tools.javac.Main"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("launch debugger");
        child
            .stdin
            .take()
            .expect("debugger stdin")
            .write_all(script)
            .expect("send monitor commands");
        let output = child.wait_with_output().expect("wait for debugger");
        let text = String::from_utf8_lossy(&output.stdout);
        let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(output.status.success(), "{debugger:?}: {output:?}");
        for expected in ["2: print 22", "3: print 33", "4: print 44"] {
            assert!(normalized.contains(expected), "{debugger:?}: {text}");
        }
    }
}

#[test]
fn test_cli_attach_to_hotspot() {
    let Some((java, javac)) = find_jdk_bin() else {
        return;
    };
    let dir = compile_app(&javac, "CliApp", CLI_DEBUGGEE).expect("compile CliApp");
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
    let dir = compile_app(&javac, "CliApp", CLI_DEBUGGEE).expect("compile CliApp");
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
fn attached_session_selects_threads_groups_and_frames() {
    use ristretto_jdb::{DebugSession, JdwpClient, LaunchConfig, LaunchingConnector};
    use std::io::Cursor;
    use std::time::Duration;

    let Some((java, javac)) = find_jdk_bin() else {
        return;
    };
    let dir = compile_app(&javac, "CliApp", CLI_DEBUGGEE).expect("compile CliApp");
    let mut cfg = LaunchConfig::new("CliApp");
    cfg.java_bin = Some(java);
    cfg.vm_options = vec!["-cp".into(), dir.path().to_string_lossy().into_owned()];
    let (transport, debuggee) = LaunchingConnector::launch(&cfg).expect("launch");
    let client = JdwpClient::connect(Box::new(transport)).expect("JDWP");
    let mut session = DebugSession::new(client);
    let timeout = Some(Duration::from_secs(10));
    session.wait_for_stop(timeout).expect("VM start");
    let line = line_of(CLI_DEBUGGEE, "STOP_HERE").expect("breakpoint line");
    session
        .set_breakpoint_at_line("CliApp", line)
        .expect("breakpoint");
    session.cont().expect("resume");
    session.wait_for_stop(timeout).expect("breakpoint event");
    let thread = session.current_thread().expect("event thread");
    let script = format!(
        "threadgroup main
threads
thread 0x{thread:x}
suspend
suspend 0x{thread:x}
resume 0x{thread:x}
resume
where 0x{thread:x}
wherei all
threadgroup missing-group
threadgroup
interrupt 0x{thread:x}
print total
cont
"
    );
    let mut output = Vec::new();
    let mut errors = Vec::new();
    assert_eq!(
        ristretto_jdb::cli::run_with_session(
            session,
            Cursor::new(script),
            &mut output,
            &mut errors
        ),
        0
    );
    let stdout = String::from_utf8(output).expect("debugger output");
    for expected in [
        "Current threadgroup set to main",
        "Group main:",
        "Current thread set to \"main\"",
        "CliApp.work (CliApp.java:",
        "CliApp.main (CliApp.java:",
        "ThreadGroup 'missing-group' not found",
        "Current threadgroup reset to top-level.",
        "All threads suspended.",
        "All threads resumed.",
        "Interrupted thread 0x",
        "total = 7",
        "The application exited",
    ] {
        assert!(stdout.contains(expected), "{expected} in {stdout}");
    }
    assert_eq!(String::from_utf8_lossy(&errors), "");
    let (status, out, _) = debuggee.wait_with_output().expect("wait for debuggee");
    assert!(status.success());
    assert!(String::from_utf8_lossy(&out).contains("CLI_DONE total=7 counter=21 interrupted=true"));
}

#[test]
fn test_cli_meta_and_advanced_commands() {
    let Some((java, javac)) = find_jdk_bin() else {
        return;
    };
    let dir = compile_app(&javac, "CliApp", CLI_DEBUGGEE).expect("compile CliApp");
    let stop_line = line_of(CLI_DEBUGGEE, "STOP_HERE").expect("stop line");
    let class_file = dir.path().join("CliApp.class");

    let cmd_file = dir.path().join("commands.jdb");
    std::fs::write(&cmd_file, "# commands read at a breakpoint\nuse debugger-sources\nuse\nexclude example.*, internal.*\nexclude\nexclude none\ndbgtrace 0x0\n")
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
stop in CliApp.triple(int)
stop
clear CliApp.triple(int)
catch caught java.lang.RuntimeException
ignore caught java.lang.RuntimeException
trace go method exits
untrace methods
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
    for message in [
        "debugger-sources",
        "example.*, internal.*",
        "dbgtrace flags set to 0",
        "Set breakpoint CliApp.triple(int)",
        "Removed: breakpoint CliApp.triple(int)",
        "Set catch java.lang.RuntimeException",
        "Removed: exception catch java.lang.RuntimeException",
        "Method tracing enabled.",
        "Method tracing disabled.",
        "1: print total",
        "total = 7",
        "[2] CliApp.main",
        "Monitor information for thread main",
        "Monitor information for instance of CliApp",
        "GC Disabled for this:",
        "GC Enabled for this:",
        "Redefined class CliApp",
        "Unmonitoring 1: print total",
        "Removed: breakpoint CliApp:",
        "No breakpoints set.",
        "Repeat is on.",
        "Repeat is off.",
        "** command list **",
        "The application exited",
    ] {
        assert!(
            stdout.contains(message),
            "missing {message} in {stdout}\n{stderr}"
        );
    }
}

#[test]
fn popping_a_stepped_frame_repeats_the_call_and_stop_delivers_the_selected_throwable() {
    use ristretto_jdb::{DebugSession, JdwpClient, LaunchConfig, LaunchingConnector};
    use std::io::Cursor;
    use std::time::Duration;

    let Some((java, javac)) = find_jdk_bin() else {
        return;
    };
    let source = r#"public class Replay {
        static int calls;
        static int read(RuntimeException problem) {
            calls++;
            return calls + 2; // BREAK
        }
        public static void main(String[] args) {
            RuntimeException problem = new IllegalStateException("from debugger");
            try { System.out.println("unexpected result " + read(problem)); }
            catch (RuntimeException caught) {
                System.out.println("calls=" + calls + " same=" + (caught == problem));
            }
        }
    }"#;
    let dir = compile_app(&javac, "Replay", source).expect("compile Replay");
    let mut cfg = LaunchConfig::new("Replay");
    cfg.java_bin = Some(java);
    cfg.vm_options = vec!["-cp".into(), dir.path().to_string_lossy().into_owned()];
    let (transport, process) = LaunchingConnector::launch(&cfg).expect("launch");
    let client = JdwpClient::connect(Box::new(transport)).expect("JDWP handshake");
    let mut session = DebugSession::new(client);
    let timeout = Some(Duration::from_secs(10));
    session.wait_for_stop(timeout).expect("VM start");
    let line = line_of(source, "// BREAK").expect("return statement");
    session
        .set_breakpoint_at_line("Replay", line)
        .expect("breakpoint");
    session.cont().expect("continue");
    session.wait_for_stop(timeout).expect("first call");
    let thread = session.current_thread().expect("event thread");
    let script = format!(
        "print calls\nstepi\npop\nwhere\ncont\nprint calls\nclear Replay:{line}\nkill 0x{thread:x} problem\ncont\n"
    );
    let mut output = Vec::new();
    let mut errors = Vec::new();
    assert_eq!(
        ristretto_jdb::cli::run_with_session(
            session,
            Cursor::new(script),
            &mut output,
            &mut errors
        ),
        0
    );
    let output = String::from_utf8(output).expect("debugger output");
    assert!(
        errors.is_empty(),
        "{}\n{output}",
        String::from_utf8_lossy(&errors)
    );
    for expected in [
        "calls = 1",
        "Step completed:",
        "Popped frame.",
        "[1] Replay.main",
        "calls = 2",
        "killed thread 0x",
        "The application exited",
    ] {
        assert!(output.contains(expected), "{expected} in {output}");
    }
    let (status, stdout, stderr) = process.wait_with_output().expect("wait for Replay");
    assert!(status.success(), "{}", String::from_utf8_lossy(&stderr));
    assert_eq!(String::from_utf8_lossy(&stdout).trim(), "calls=2 same=true");
}
