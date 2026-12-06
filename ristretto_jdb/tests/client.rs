//! End-to-end integration tests exercising `ristretto_jdb`'s public Rust library (`JdwpClient`,
//! `DebugSession`, `SocketTransport`, `LaunchingConnector`) against a real `OpenJDK` `HotSpot` JVM.

#![cfg(not(target_family = "wasm"))]
#![forbid(unsafe_code)]

use ristretto_jdb::{
    DebugSession, Event, EventKind, InMemoryTransport, JdwpClient, LaunchConfig,
    LaunchingConnector, RequestStatus, SocketTransport, StepDepth, StepSize, TaggedValue,
    WatchKind,
};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;
use tempfile::TempDir;

const DEBUGGEE_SOURCE: &str = r#"interface DebugOps {
    static int plusThree(int x) { return x + 3; }
    static int call(int x) {
        return plusThree(x); // INTERFACE_BREAKPOINT
    }
}
public class Debuggee {
    public static int staticCounter = 10;
    public int counter = 1;
    public String label = "initial";
    public byte small;
    public static long total;
    public short shortValue = -300;
    public short shortSink;
    public char charValue = 60000;
    public int intValue;
    public long longValue;
    public float floatValue;
    public double doubleValue;
    public Object missing;
    public Debuggee() {}
    public Debuggee(boolean fail) { if (fail) throw new IllegalStateException("broken constructor"); }
    public int failCall() { throw new IllegalArgumentException("broken method"); }
    public static int failStatic() { throw new ArithmeticException("broken static method"); }
    public int[] scores = new int[] { 10, 20, 30 };
    private final Object lockObj = new Object();

    public int compute(int x, int y) {
        int product = x * y;
        return product + 1;
    }

    public int helper(int n) {
        int doubled = n * 2;
        return doubled + 5;
    }

    static class Later { static void called() {} }

    public void runWork() {
        int a = 6;
        int b = 7;
        int sum = a + b;
        int res = helper(sum); // LINE_BREAKPOINT
        this.counter = res;
        synchronized (lockObj) {
            staticCounter += this.counter;
        }
        Later.called();
        try {
            throw new IllegalArgumentException("expected-test-exc");
        } catch (IllegalArgumentException ignored) {
            // caught
        }
        System.out.println("RESULT sum=" + sum + " counter=" + this.counter + " score0=" + scores[0]);
    }

    public static void main(String[] args) throws Exception {
        if (DebugOps.call(2) != 5) throw new AssertionError();
        if (args.length != 0) System.err.println(args[0]);
        Thread worker = new Thread(() -> {
            try {
                Thread.sleep(50);
            } catch (InterruptedException ignored) {
            }
        }, "jdb-worker");
        worker.start();
        Debuggee app = new Debuggee();
        app.runWork();
        worker.join();
    }
    // NUMERIC_ORACLES
}
"#;

// Compile each expression into the debuggee so HotSpot supplies its value and JDWP type.
const NUMERIC_EXPRESSIONS: &[(&str, &str)] = &[
    ("float", "16777217 + 1.0f"),
    ("float", "1.0f - 16777217L"),
    ("boolean", "16777217L == 16777216.0f"),
    ("boolean", "16777216.0f < 16777217"),
    ("boolean", "16777217L > 16777216.0d"),
    ("float", "1.0f / -0.0f"),
    ("boolean", "(0.0f / 0.0f) != 0.0f"),
    ("double", "5.25d % 2.0f"),
    ("int", "-1 >>> 33L"),
    ("long", "-1L >>> 33"),
    ("int", "(2147483647 + 1) / -1"),
    ("int", "(2147483647 + 1) % -1"),
    ("long", "(9223372036854775807L + 1L) / -1L"),
    ("long", "(9223372036854775807L + 1L) % -1L"),
    ("int", "(3 << -1) >> 31"),
    ("long", "(3L << -1) >> 63"),
    ("int", "(-7 & 15) ^ (4 | 2)"),
    ("long", "(-7L & 15L) ^ (4L | 2L)"),
    ("boolean", "7 <= 7"),
    ("boolean", "-5L >= 3L"),
    ("boolean", "1.0f >= 0.0f / 0.0f"),
    ("boolean", "0.0d / 0.0d == 0.0d / 0.0d"),
];

fn find_jdk_bin() -> Option<(PathBuf, PathBuf)> {
    let bin_dir = ristretto_test_util::jdk::find_openjdk_25_bin(&["java", "javac"])?;
    Some((
        ristretto_test_util::jdk::tool_in_bin(&bin_dir, "java"),
        ristretto_test_util::jdk::tool_in_bin(&bin_dir, "javac"),
    ))
}

fn line_number_of(source: &str, marker: &str) -> Option<i32> {
    let (idx, _) = source
        .lines()
        .enumerate()
        .find(|(_, line)| line.contains(marker))?;
    i32::try_from(idx + 1).ok()
}

fn compile_debuggee(javac: &Path) -> std::io::Result<TempDir> {
    let dir = TempDir::new()?;
    let src_path = dir.path().join("Debuggee.java");
    let mut oracles = String::new();
    for (i, (ty, expression)) in NUMERIC_EXPRESSIONS.iter().enumerate() {
        use std::fmt::Write as _;
        writeln!(
            oracles,
            "static {ty} numeric{i}() {{ return {expression}; }}"
        )
        .map_err(std::io::Error::other)?;
    }
    std::fs::write(
        &src_path,
        DEBUGGEE_SOURCE.replace("// NUMERIC_ORACLES", &oracles),
    )?;
    let output = Command::new(javac).arg("-g").arg(&src_path).output()?;
    if !output.status.success() {
        return Err(std::io::Error::other(format!(
            "javac failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    Ok(dir)
}

#[expect(
    clippy::panic_in_result_fn,
    reason = "compares the debugger event queue while notifications are held"
)]
fn resume_with_held_events(session: &DebugSession) -> ristretto_jdb::Result<()> {
    session.client().vm_hold_events()?;
    session.cont()?;
    assert!(session.client().try_recv_event()?.is_none());
    session.client().vm_release_events()
}

#[expect(
    clippy::panic_in_result_fn,
    reason = "Integration test assertion helper"
)]
fn assert_vm_queries(client: &JdwpClient) -> ristretto_jdb::Result<()> {
    assert_eq!(client.vm_id_sizes()?, client.id_sizes());
    let version = client.vm_version()?;
    assert_ne!(version.vm_name, "");
    assert!(version.jdwp_major >= 1);

    let caps = client.vm_capabilities()?;
    assert!(caps.can_watch_field_modification);
    let caps_new = client.vm_capabilities_new()?;
    assert!(caps_new.can_redefine_classes);

    let all_classes = client.vm_all_classes_with_generic()?;
    assert_ne!(all_classes.len(), 0);
    let first = client.vm_create_string("debugger first")?;
    let second = client.vm_create_string("debugger second")?;
    assert_eq!(client.string_value(first)?, "debugger first");
    client.vm_dispose_objects(&[(first, 1)])?;
    assert_eq!(client.string_value(second)?, "debugger second");
    client.vm_dispose_objects(&[(second, 1)])?;
    client.vm_set_default_stratum("Java")?;

    let threads = client.vm_all_threads()?;
    assert_ne!(threads.len(), 0);
    if let Some(&first_thread) = threads.first() {
        let _is_virt = client.thread_is_virtual(first_thread)?;
    }

    let groups = client.vm_top_level_thread_groups()?;
    assert_ne!(groups.len(), 0);

    let cp = client.vm_class_paths()?;
    assert_ne!(cp.classpaths.len(), 0);

    let modules = client.vm_all_modules()?;
    assert_ne!(modules.len(), 0);
    if let Some(&first_mod) = modules.first() {
        let _mod_name = client.module_name(first_mod)?;
    }
    Ok(())
}

#[expect(
    clippy::panic_in_result_fn,
    reason = "Integration test assertion helper"
)]
fn verify_eval_and_mutation(session: &mut DebugSession) -> ristretto_jdb::Result<()> {
    let locals = session.locals()?;
    assert!(
        locals
            .iter()
            .any(|v| v.name == "sum" && v.value == TaggedValue::Int(13)),
        "expected sum=13 in locals: {locals:?}"
    );

    let listing = session.list_source(None, 2)?;
    assert!(listing.contains("=>"));
    assert!(listing.contains("LINE_BREAKPOINT"));

    assert_eq!(session.eval("a + b")?, TaggedValue::Int(13));
    for (i, (_, expression)) in NUMERIC_EXPRESSIONS.iter().enumerate() {
        let expected = session.eval(&format!("Debuggee.numeric{i}()"))?;
        assert_eq!(session.eval(expression)?, expected, "{expression}");
    }
    assert_eq!(session.eval("this.scores.length")?, TaggedValue::Int(3));
    assert_eq!(session.eval("this.scores[1]")?, TaggedValue::Int(20));
    assert_eq!(
        session.eval("Debuggee.staticCounter")?,
        TaggedValue::Int(10)
    );
    assert_eq!(session.eval("this.compute(4, 5)")?, TaggedValue::Int(21));
    assert_eq!(session.eval("Math.max(7, 42)")?, TaggedValue::Int(42));
    let concat = session.eval("\"val=\" + this.label")?;
    assert_eq!(session.format_value(&concat), "\"val=initial\"");

    let this_val = session.eval("this")?;
    let dumped_this = session.dump_value(&this_val)?;
    assert!(dumped_this.contains("label: \"initial\""));
    let scores_val = session.eval("this.scores")?;
    assert_eq!(session.dump_value(&scores_val)?, "{ 10, 20, 30 }");

    session.set_expression("this.small = -7")?;
    session.set_expression("Debuggee.total = this.small")?;
    assert_eq!(session.eval("this.small")?, TaggedValue::Byte(-7));
    assert_eq!(session.eval("Debuggee.total")?, TaggedValue::Long(-7));
    session.set_expression("counter = 7")?;
    assert_eq!(session.eval("this.counter")?, TaggedValue::Int(7));
    assert_eq!(session.eval("compute(2, 3)")?, TaggedValue::Int(7));
    assert!(session.set_expression("this.small = true").is_err());
    assert!(session.set_expression("this.missing = 1").is_err());
    assert_eq!(session.eval("this.small")?, TaggedValue::Byte(-7));

    session.set_expression("sum = 50")?;
    assert_eq!(session.eval("sum")?, TaggedValue::Int(50));
    session.set_expression("this.scores[0] = 555")?;
    assert_eq!(session.eval("this.scores[0]")?, TaggedValue::Int(555));
    Ok(())
}

#[expect(
    clippy::panic_in_result_fn,
    reason = "asserts debugger values against HotSpot"
)]
fn verify_field_conversions_and_failed_calls(
    session: &mut DebugSession,
) -> ristretto_jdb::Result<()> {
    for (source, value, destinations) in [
        (
            "small",
            -7,
            &[
                "shortSink",
                "intValue",
                "longValue",
                "floatValue",
                "doubleValue",
            ][..],
        ),
        (
            "shortValue",
            -300,
            &["intValue", "longValue", "floatValue", "doubleValue"][..],
        ),
        (
            "charValue",
            60000,
            &["intValue", "longValue", "floatValue", "doubleValue"][..],
        ),
        (
            "intValue",
            60000,
            &["longValue", "floatValue", "doubleValue"][..],
        ),
        ("longValue", 60000, &["floatValue", "doubleValue"][..]),
        ("floatValue", 60000, &["doubleValue"][..]),
    ] {
        for dest in destinations {
            session.set_expression(&format!("this.{dest} = this.{source}"))?;
            let expression = format!("this.{dest} == {value}");
            assert_eq!(
                session.eval(&expression)?,
                TaggedValue::Boolean(true),
                "{expression}"
            );
        }
    }
    for (expr, expected) in [
        ("1 / 0", "ArithmeticException"),
        ("1 % 0", "ArithmeticException"),
        ("1L / 0L", "ArithmeticException"),
        ("1L % 0L", "ArithmeticException"),
        ("this.failCall()", "IllegalArgumentException"),
        ("Debuggee.failStatic()", "ArithmeticException"),
        ("new Debuggee(true)", "IllegalStateException"),
        ("this.missing.toString()", "NullPointerException"),
        ("this.noSuchMethod()", "noSuchMethod"),
        ("Debuggee.noSuchMethod()", "noSuchMethod"),
    ] {
        let result = session.eval(expr);
        assert!(
            matches!(&result, Err(error) if error.to_string().contains(expected)),
            "{expr}: {result:?}"
        );
    }
    assert_eq!(session.eval("a + b")?, TaggedValue::Int(13));
    Ok(())
}

#[expect(
    clippy::panic_in_result_fn,
    reason = "Integration test assertion helper"
)]
fn verify_step_watch_and_exception(session: &mut DebugSession) -> ristretto_jdb::Result<()> {
    session.step(StepSize::Line, StepDepth::Into)?;
    let step_in = session.wait_for_stop(Some(Duration::from_secs(10)))?;
    assert!(
        step_in
            .messages
            .iter()
            .any(|m| m.contains("Debuggee.helper()")),
        "expected step into helper(), got: {:?}",
        step_in.messages
    );
    assert_eq!(session.eval("n")?, TaggedValue::Int(50));

    session.step(StepSize::Line, StepDepth::Out)?;
    let step_out = session.wait_for_stop(Some(Duration::from_secs(10)))?;
    assert!(
        step_out
            .messages
            .iter()
            .any(|m| m.contains("Debuggee.runWork()")),
        "expected step out to runWork(), got: {:?}",
        step_out.messages
    );

    session.step(StepSize::Line, StepDepth::Over)?;
    let _step_over = session.wait_for_stop(Some(Duration::from_secs(10)))?;

    assert_eq!(
        session.set_watchpoint("Debuggee", "counter", WatchKind::Modification)?,
        RequestStatus::Active
    );
    let _ = session.catch_exception("java.lang.IllegalArgumentException", true, true)?;

    session.cont()?;
    let wp_hit = session.wait_for_stop(Some(Duration::from_secs(10)))?;
    assert!(
        wp_hit
            .messages
            .iter()
            .any(|m| m.contains("Debuggee.counter") && m.contains("105")),
        "expected watchpoint on counter=105, got: {:?}",
        wp_hit.messages
    );

    session.cont()?;
    let ex_hit = session.wait_for_stop(Some(Duration::from_secs(10)))?;
    assert!(
        ex_hit
            .messages
            .iter()
            .any(|m| m.contains("IllegalArgumentException")),
        "expected IllegalArgumentException event, got: {:?}",
        ex_hit.messages
    );

    session.cont()?;
    let death = session.wait_for_stop(Some(Duration::from_secs(10)))?;
    assert!(death.vm_exited);
    Ok(())
}

#[test]
fn test_hotspot_client_and_session_full_lifecycle() {
    let Some((java, javac)) = find_jdk_bin() else {
        return;
    };
    let dir = compile_debuggee(&javac).expect("compile Debuggee");
    let bp_line = line_number_of(DEBUGGEE_SOURCE, "LINE_BREAKPOINT").expect("bp line");

    // Start HotSpot listening on an ephemeral localhost port with suspend=y.
    let mut child = Command::new(&java)
        .arg("-agentlib:jdwp=transport=dt_socket,server=y,suspend=y,address=127.0.0.1:0")
        .arg("-cp")
        .arg(dir.path())
        .arg("Debuggee")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn hotspot");

    let mut stdout_reader = BufReader::new(child.stdout.take().expect("child stdout"));
    let mut first_line = String::new();
    stdout_reader
        .read_line(&mut first_line)
        .expect("read listening banner");
    let port_str = first_line
        .rsplit_once(':')
        .map(|(_, p)| p.trim().to_string())
        .expect("parse ephemeral jdwp port");
    let address = format!("127.0.0.1:{port_str}");

    let transport = SocketTransport::attach_with_timeout(&address, Some(Duration::from_secs(10)))
        .expect("attach to hotspot");
    let client = JdwpClient::connect(Box::new(transport)).expect("jdwp connect");
    assert_vm_queries(&client).expect("vm queries");

    let mut session = DebugSession::new(client);
    session.set_source_paths(vec![dir.path().to_path_buf()]);

    let start_ev = session
        .wait_for_stop(Some(Duration::from_secs(5)))
        .expect("wait vm_start");
    assert!(session.is_vm_started());
    assert!(start_ev.stopped);

    assert_eq!(
        session
            .set_breakpoint_at_line("Debuggee", bp_line)
            .expect("set deferred bp"),
        RequestStatus::Deferred
    );
    let method_bp_target = ristretto_jdb::BreakpointTarget::Method {
        class_name: "Debuggee".to_string(),
        method_name: "compute".to_string(),
        arg_types: Some(vec!["int".to_string(), "int".to_string()]),
    };
    assert_eq!(
        session
            .set_breakpoint_in_method(
                "Debuggee",
                "compute",
                Some(vec!["int".to_string(), "int".to_string()]),
            )
            .expect("set deferred method bp"),
        RequestStatus::Deferred
    );

    resume_with_held_events(&session).expect("release breakpoint notifications");
    let hit = session
        .wait_for_stop(Some(Duration::from_secs(10)))
        .expect("wait bp");
    assert!(hit.stopped);
    assert!(
        hit.messages
            .iter()
            .any(|m| m.contains("Set deferred breakpoint Debuggee.compute(int,int)")),
        "expected deferred method bp resolved, got: {:?}",
        hit.messages
    );
    assert!(
        hit.messages.iter().any(|m| m.contains("Breakpoint hit:")),
        "expected Breakpoint hit, got: {:?}",
        hit.messages
    );
    session
        .clear_breakpoint(&method_bp_target)
        .expect("clear method bp");

    verify_eval_and_mutation(&mut session).expect("eval and mutation");
    verify_field_conversions_and_failed_calls(&mut session)
        .expect("field conversions and exceptions");
    verify_step_watch_and_exception(&mut session).expect("step watch and exception");

    let mut rest = String::new();
    let mut buf = String::new();
    while stdout_reader.read_line(&mut buf).unwrap_or(0) > 0 {
        rest.push_str(&buf);
        buf.clear();
    }
    let status = child.wait().expect("wait hotspot");
    assert!(status.success(), "hotspot exited with {status}");
    assert!(
        rest.contains("RESULT sum=50 counter=105 score0=555"),
        "expected mutated output from HotSpot, got: {rest:?}"
    );
}

#[test]
fn test_hotspot_launching_connector() {
    let Some((java, javac)) = find_jdk_bin() else {
        return;
    };
    let dir = compile_debuggee(&javac).expect("compile Debuggee");
    let bp_line = line_number_of(DEBUGGEE_SOURCE, "LINE_BREAKPOINT").expect("bp line");

    let mut cfg = LaunchConfig::new("Debuggee");
    cfg.java_bin = Some(java);
    cfg.vm_options = vec!["-cp".to_string(), dir.path().to_string_lossy().into_owned()];
    let (transport, proc_handle) = LaunchingConnector::launch(&cfg).expect("launch hotspot");
    let client = JdwpClient::connect(Box::new(transport)).expect("connect");
    let mut session = DebugSession::new(client);

    // Wait for VM_START.
    let _ = session
        .wait_for_stop(Some(Duration::from_secs(5)))
        .expect("vm_start");
    assert_eq!(
        session
            .set_breakpoint_at_line("Debuggee", bp_line)
            .expect("deferred bp"),
        RequestStatus::Deferred
    );
    let interface_line = line_number_of(DEBUGGEE_SOURCE, "INTERFACE_BREAKPOINT").expect("line");
    session
        .set_breakpoint_at_line("DebugOps", interface_line)
        .expect("defer interface breakpoint");
    session.cont().expect("resume to interface method");
    let timeout = Some(Duration::from_secs(10));
    session
        .wait_for_stop(timeout)
        .expect("interface breakpoint");
    for expression in ["DebugOps.plusThree(x)", "plusThree(x)"] {
        assert_eq!(
            session
                .eval(expression)
                .expect("invoke static interface method"),
            TaggedValue::Int(5),
            "{expression}"
        );
    }
    session.cont().expect("cont");
    let hit = session
        .wait_for_stop(Some(Duration::from_secs(10)))
        .expect("bp hit");
    assert!(hit.stopped);
    assert_eq!(session.eval("sum").expect("sum"), TaggedValue::Int(13));
    assert_eq!(
        session
            .set_breakpoint_in_method("Debuggee", "helper", None)
            .expect("active breakpoint"),
        RequestStatus::Active
    );
    assert_eq!(
        session
            .set_breakpoint_in_method("Debuggee$Later", "called", None)
            .expect("deferred breakpoint"),
        RequestStatus::Deferred
    );
    assert_eq!(
        session
            .catch_exception("*", true, false)
            .expect("catch thrown exceptions"),
        RequestStatus::Active
    );
    session
        .clear_all_breakpoints()
        .expect("clear active and deferred breakpoints");
    assert!(session.breakpoints().is_empty());
    assert_eq!(session.exception_catches().len(), 1);
    session
        .cont()
        .expect("resume past both cleared breakpoints");
    let exception = session
        .wait_for_stop(timeout)
        .expect("wait for caught exception");
    assert!(
        exception
            .messages
            .iter()
            .any(|message| message.contains("IllegalArgumentException")),
        "{:?}",
        exception.messages
    );
    session
        .ignore_exception("*")
        .expect("remove exception request");
    session.cont().expect("cont exit");
    let end = session
        .wait_for_stop(Some(Duration::from_secs(10)))
        .expect("vm death");
    assert!(end.vm_exited);

    let (status, out, err) = proc_handle.wait_with_output().expect("wait child");
    assert!(
        status.success(),
        "launched jvm failed: {}",
        String::from_utf8_lossy(&err)
    );
    let out_str = String::from_utf8_lossy(&out);
    assert!(
        out_str.contains("RESULT sum=13 counter=31 score0=10"),
        "unexpected launched stdout: {out_str:?}"
    );
}

#[test]
fn launching_connector_forwards_process_output_to_independent_writers() {
    let Some((java, javac)) = find_jdk_bin() else {
        return;
    };
    let dir = compile_debuggee(&javac).expect("compile Debuggee");
    let mut config = LaunchConfig::new("Debuggee");
    config.java_bin = Some(java);
    config.vm_options = vec!["-cp".into(), dir.path().display().to_string()];
    config.args = vec!["debuggee diagnostic".into()];
    let stdout = dir.path().join("stdout");
    let stderr = dir.path().join("stderr");
    let (transport, process) = LaunchingConnector::launch_with_io(
        &config,
        Some(Box::new(
            std::fs::File::create(&stdout).expect("stdout sink"),
        )),
        Some(Box::new(
            std::fs::File::create(&stderr).expect("stderr sink"),
        )),
    )
    .expect("launch with output streams");
    let mut session = DebugSession::new(JdwpClient::connect(Box::new(transport)).expect("connect"));
    session
        .wait_for_stop(Some(Duration::from_secs(10)))
        .expect("VM start");
    session.cont().expect("resume debuggee");
    let end = session
        .wait_for_stop(Some(Duration::from_secs(10)))
        .expect("VM death");
    assert!(end.vm_exited);
    let (status, captured_out, captured_err) = process.wait_with_output().expect("wait for pipes");
    assert!(status.success());
    assert!(captured_out.is_empty() && captured_err.is_empty());
    let output = std::fs::read_to_string(stdout).expect("debuggee stdout");
    assert!(output.contains("RESULT sum=13 counter=31 score0=10"));
    assert!(!output.contains("debuggee diagnostic"));
    let diagnostic = std::fs::read_to_string(stderr).expect("debuggee stderr");
    assert!(diagnostic.lines().any(|line| line == "debuggee diagnostic"));
    assert!(!diagnostic.contains("RESULT sum="));
}

#[test]
fn launching_connector_reports_spawn_and_vm_startup_failures() {
    let dir = TempDir::new().expect("temporary launcher directory");
    let mut config = LaunchConfig::new("Debuggee");
    config.java_bin = Some(dir.path().join("missing-launcher"));
    assert!(
        matches!(LaunchingConnector::launch(&config), Err(ristretto_jdb::Error::Io(err))
        if err.kind() == std::io::ErrorKind::NotFound && err.to_string().contains("missing-launcher"))
    );
    let Some((java, _)) = find_jdk_bin() else {
        return;
    };
    config.java_bin = Some(java);
    config.vm_options = vec!["-XX:UnknownRistrettoDebuggerOption".into()];
    assert!(
        matches!(LaunchingConnector::launch(&config), Err(ristretto_jdb::Error::Handshake(message))
        if message.contains("UnknownRistrettoDebuggerOption"))
    );
}

fn run_mock_deferred_server(
    mut srv_r: Box<dyn ristretto_jdb::TransportReader>,
    mut srv_w: Box<dyn ristretto_jdb::TransportWriter>,
    sizes: ristretto_jdb::IdSizes,
) -> ristretto_jdb::Result<()> {
    use ristretto_jdb::{
        ClassStatus, CommandPacket, CommandSet, CompositeEvent, Packet, PacketWriter, ReplyPacket,
        SuspendPolicy, TypeTag,
    };

    let pkt = srv_r.read_packet()?;
    let mut w = PacketWriter::new(sizes);
    w.write_i32(0);
    srv_w.write_packet(&Packet::Reply(ReplyPacket::ok(pkt.id(), w.into_bytes())))?;

    let pkt = srv_r.read_packet()?;
    let mut w = PacketWriter::new(sizes);
    w.write_i32(11);
    srv_w.write_packet(&Packet::Reply(ReplyPacket::ok(pkt.id(), w.into_bytes())))?;

    let mut ew = PacketWriter::new(sizes);
    ew.write_composite_event(&CompositeEvent {
        suspend_policy: SuspendPolicy::All,
        events: vec![Event::ClassPrepare {
            request_id: 11,
            thread: 1,
            ref_type_tag: TypeTag::Class,
            type_id: 500,
            signature: "LDemo;".to_string(),
            status: ClassStatus(ClassStatus::PREPARED),
        }],
    })?;
    srv_w.write_packet(&Packet::Command(CommandPacket::new(
        1000,
        CommandSet::Event,
        100,
        ew.into_bytes(),
    )))?;

    let pkt = srv_r.read_packet()?;
    let mut w = PacketWriter::new(sizes);
    w.write_i32(1);
    w.write_method_id(600)?;
    w.write_string("main")?;
    w.write_string("([Ljava/lang/String;)V")?;
    w.write_string("")?;
    w.write_u32(0x0009);
    srv_w.write_packet(&Packet::Reply(ReplyPacket::ok(pkt.id(), w.into_bytes())))?;

    let pkt = srv_r.read_packet()?;
    let mut w = PacketWriter::new(sizes);
    w.write_i64(0);
    w.write_i64(10);
    w.write_i32(1);
    w.write_i64(4);
    w.write_i32(12);
    srv_w.write_packet(&Packet::Reply(ReplyPacket::ok(pkt.id(), w.into_bytes())))?;

    let pkt = srv_r.read_packet()?;
    let mut w = PacketWriter::new(sizes);
    w.write_i32(12);
    srv_w.write_packet(&Packet::Reply(ReplyPacket::ok(pkt.id(), w.into_bytes())))?;

    let pkt = srv_r.read_packet()?;
    srv_w.write_packet(&Packet::Reply(ReplyPacket::ok(pkt.id(), Vec::new())))?;

    let pkt = srv_r.read_packet()?;
    srv_w.write_packet(&Packet::Reply(ReplyPacket::ok(pkt.id(), Vec::new())))?;

    let mut dw = PacketWriter::new(sizes);
    dw.write_composite_event(&CompositeEvent {
        suspend_policy: SuspendPolicy::None,
        events: vec![Event::VmDeath { request_id: 0 }],
    })?;
    srv_w.write_packet(&Packet::Command(CommandPacket::new(
        1001,
        CommandSet::Event,
        100,
        dw.into_bytes(),
    )))?;
    Ok(())
}

#[test]
fn test_in_memory_session_deferred_and_event_processing() {
    use ristretto_jdb::{IdSizes, Transport};

    let (client_end, server_end) = InMemoryTransport::pair();
    let (srv_r, srv_w) = Box::new(server_end).split().expect("split");
    let sizes = IdSizes::default();

    let server = std::thread::spawn(move || {
        run_mock_deferred_server(srv_r, srv_w, sizes).expect("mock server");
    });

    let client = JdwpClient::from_transport(Box::new(client_end), sizes).expect("client");
    let mut session = DebugSession::new(client);
    assert_eq!(
        session
            .set_breakpoint_at_line("Demo", 12)
            .expect("deferred"),
        RequestStatus::Deferred
    );
    let processed = session
        .wait_for_stop(Some(Duration::from_secs(5)))
        .expect("wait");
    assert!(processed.vm_exited);
    assert!(
        processed
            .messages
            .iter()
            .any(|m| m.contains("Set deferred breakpoint Demo:12"))
    );
    assert!(session.breakpoints().first().is_some_and(|bp| bp.resolved));
    let _ = EventKind::Breakpoint;
    server.join().expect("server thread");
}
