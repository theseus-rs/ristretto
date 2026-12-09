//! End-to-end integration tests for JVMTI, JDWP wire protocol, real `OpenJDK` `jdb`
//! interoperability, and native C-ABI `-agentpath` agents.
#![cfg(not(target_family = "wasm"))]
#![expect(
    clippy::panic_in_result_fn,
    reason = "integration tests use assertions in Result-returning tests"
)]

mod common;

#[path = "fixtures/jvmti/debugger_metadata.rs"]
mod debugger_metadata;

use parking_lot::Mutex;
use ristretto_vm::Error::InternalError;
use ristretto_vm::jdwp::protocol::{
    CommandPacket, FLAGS_NONE, JDWP_HANDSHAKE, PacketReader, PacketWriter, ReplyPacket,
    command_set, error_code, event_kind, modifier_kind, suspend_policy, tag,
};
use ristretto_vm::jvmti::{
    JvmtiCapabilities, JvmtiEnv, JvmtiError, JvmtiEvent, JvmtiEventCallbacks, JvmtiEventData,
    JvmtiPhase, StepDepth, StepSize,
};
use ristretto_vm::{
    ClassPath, ConfigurationBuilder, DEFAULT_JAVA_VERSION, JdwpOptions, Result, VM, Value,
};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

async fn jdk_home() -> Result<PathBuf> {
    let (home, _version, _loader) =
        ristretto_classloader::runtime::version_class_loader(DEFAULT_JAVA_VERSION).await?;
    Ok(home)
}

fn compile_java(
    jdk_home: &Path,
    dir: &Path,
    file_name: &str,
    source: &str,
    debug_info: &str,
) -> Result<()> {
    let java_path = dir.join(file_name);
    std::fs::write(&java_path, source)?;
    let output = common::java::command(jdk_home, "javac")
        .arg(debug_info)
        .arg("-d")
        .arg(dir)
        .arg(&java_path)
        .output()?;
    if !output.status.success() {
        return Err(InternalError(format!(
            "javac {debug_info} failed for {file_name}:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    Ok(())
}

fn compile_java_with_debug_info(
    jdk_home: &Path,
    dir: &Path,
    file_name: &str,
    source: &str,
) -> Result<()> {
    compile_java(jdk_home, dir, file_name, source, "-g")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn jvmti_interrupt_and_stop_are_visible_to_the_target_thread() -> Result<()> {
    use ristretto_vm::jvmti::JVMTI_THREAD_STATE_INTERRUPTED;
    let temp = tempfile::tempdir()?;
    compile_java_with_debug_info(
        &jdk_home().await?,
        temp.path(),
        "ThreadControl.java",
        "public class ThreadControl {
            public static volatile boolean entered, finished;
            public static Throwable waitForStop() {
                try {
                    entered = true;
                    while (!finished) Thread.yield();
                    return null;
                } catch (Throwable e) { return e; }
            }
        }",
    )?;
    let config = ConfigurationBuilder::new()
        .class_path(ClassPath::from(&[temp.path()]))
        .interpreted(true)
        .build()?;
    let vm = VM::new(config).await?;
    let class = vm.class("ThreadControl").await?;
    let signal = vm
        .object("java/lang/IllegalStateException", "", &[] as &[Value])
        .await?;
    let current = vm
        .try_invoke(
            "java/lang/Thread",
            "currentThread()Ljava/lang/Thread;",
            &[] as &[Value],
        )
        .await?;
    let env = vm.jvmti_env();
    let mut thread_id = None;
    for thread in env.get_all_threads().await.expect("live threads") {
        if thread.java_object().await == current {
            thread_id = Some(thread.id());
            break;
        }
    }
    let id = thread_id.expect("current thread registered with JVMTI");
    env.interrupt_thread(id).await.expect("interrupt");
    assert_ne!(
        env.get_thread_state(id).await.expect("state") & JVMTI_THREAD_STATE_INTERRUPTED,
        0
    );
    assert_eq!(
        vm.try_invoke("java/lang/Thread", "interrupted()Z", &[] as &[Value])
            .await?,
        Value::from(true)
    );
    assert_eq!(
        env.get_thread_state(id).await.expect("state") & JVMTI_THREAD_STATE_INTERRUPTED,
        0
    );
    assert_eq!(
        env.stop_thread(id, Value::Object(None)).await,
        Err(JvmtiError::InvalidObject)
    );
    assert_eq!(
        env.interrupt_thread(u64::MAX).await,
        Err(JvmtiError::InvalidThread)
    );
    assert_eq!(
        env.stop_thread(u64::MAX, signal.clone()).await,
        Err(JvmtiError::InvalidThread)
    );
    let running = tokio::spawn(async move {
        vm.try_invoke(
            "ThreadControl",
            "waitForStop()Ljava/lang/Throwable;",
            &[] as &[Value],
        )
        .await
    });
    let observed = tokio::time::timeout(Duration::from_secs(15), async {
        while class.static_value("entered")?.as_i32()? == 0 {
            tokio::task::yield_now().await;
        }
        env.stop_thread(id, signal.clone())
            .await
            .expect("stop target");
        running.await.map_err(|e| InternalError(e.to_string()))?
    })
    .await;
    class.set_static_value("finished", Value::from(true))?;
    assert_eq!(observed.expect("target caught asynchronous stop")?, signal);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn jvmti_observes_virtual_thread_yield_and_remount() -> Result<()> {
    use JvmtiEvent::{
        VirtualThreadEnd, VirtualThreadMount, VirtualThreadStart, VirtualThreadUnmount,
    };
    let temp = tempfile::tempdir()?;
    compile_java_with_debug_info(
        &jdk_home().await?,
        temp.path(),
        "YieldingThread.java",
        "
public class YieldingThread {
    public static Thread run() throws InterruptedException {
        Thread child = Thread.startVirtualThread(Thread::yield);
        child.join();
        return child;
    }
}
",
    )?;
    let config = ConfigurationBuilder::new()
        .java_version(DEFAULT_JAVA_VERSION)
        .class_path(ClassPath::from(&[temp.path()]))
        .interpreted(true)
        .build()?;
    let vm = VM::new(config).await?;
    let env = vm.jvmti_env();
    env.add_capabilities(JvmtiCapabilities::CAN_SUPPORT_VIRTUAL_THREADS)
        .map_err(|e| InternalError(e.to_string()))?;
    let events = Arc::new(Mutex::new(Vec::new()));
    let captured = events.clone();
    env.set_event_callbacks(JvmtiEventCallbacks::with_handler(
        move |event| match event {
            JvmtiEventData::VirtualThreadStart { virtual_thread, .. }
            | JvmtiEventData::VirtualThreadEnd { virtual_thread, .. }
            | JvmtiEventData::VirtualThreadMount { virtual_thread, .. }
            | JvmtiEventData::VirtualThreadUnmount { virtual_thread, .. } => {
                captured
                    .lock()
                    .push((virtual_thread.clone(), event.event_kind()));
            }
            _ => {}
        },
    ));
    for event in [
        VirtualThreadStart,
        VirtualThreadEnd,
        VirtualThreadMount,
        VirtualThreadUnmount,
    ] {
        env.set_event_notification_mode(true, event, None)
            .map_err(|e| InternalError(e.to_string()))?;
    }
    let child = tokio::time::timeout(
        Duration::from_secs(30),
        vm.try_invoke("YieldingThread", "run()Ljava/lang/Thread;", &[] as &[Value]),
    )
    .await
    .map_err(|e| InternalError(e.to_string()))??;
    vm.wait_for_non_daemon_threads().await?;
    let observed: Vec<_> = events
        .lock()
        .iter()
        .filter(|(object, _)| object == &child)
        .map(|(_, kind)| *kind)
        .collect();
    let mut lifecycle = observed.iter();
    for expected in [
        VirtualThreadStart,
        VirtualThreadUnmount,
        VirtualThreadMount,
        VirtualThreadEnd,
    ] {
        assert!(
            lifecycle.any(|actual| *actual == expected),
            "{expected:?} in {observed:?}"
        );
    }
    Ok(())
}

// ===========================================================================
// 1. In-process Rust JVMTI agent full lifecycle & inspection test
// ===========================================================================

#[expect(
    clippy::too_many_lines,
    reason = "comprehensive JVMTI scenario verifying breakpoints, stepping, watches, locals, exceptions, redefinition, early return, and pop frame"
)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn jvmti_agent_full_lifecycle_and_inspection() -> Result<()> {
    let jdk_home = jdk_home().await?;
    let temp = tempfile::tempdir()?;
    let source = r#"
public class JvmtiTarget {
    public static int watchedStatic = 5;
    public static int popCount = 0;
    public int watchedField = 10;

    public synchronized int helper(int a, int b) {
        int s = a + b;
        int out = s * 2;
        return out;
    }

    public int runAll() {
        int r1 = helper(3, 4);
        int prev = this.watchedField;
        this.watchedField = 42;
        int caughtVal = 0;
        try {
            throw new IllegalArgumentException("boom");
        } catch (IllegalArgumentException e) {
            caughtVal = 7;
        }
        return r1 + prev + this.watchedField + caughtVal;
    }

    public static int redefinable() {
        return 111;
    }

    public static int earlyReturnTarget() {
        int x = 1;
        return x + 1;
    }

    public static int popCallee() {
        popCount = popCount + 1;
        return popCount;
    }

    public static int popCaller() {
        return popCallee();
    }
}
"#;
    compile_java_with_debug_info(&jdk_home, temp.path(), "JvmtiTarget.java", source)?;

    // Also compile redefined version of JvmtiTarget returning 999 from redefinable().
    let redef_dir = tempfile::tempdir()?;
    let redef_source = source.replace("return 111;", "return 999;");
    compile_java_with_debug_info(
        &jdk_home,
        redef_dir.path(),
        "JvmtiTarget.java",
        &redef_source,
    )?;
    let redef_bytes = std::fs::read(redef_dir.path().join("JvmtiTarget.class"))?;

    let config = ConfigurationBuilder::new()
        .java_version(DEFAULT_JAVA_VERSION)
        .class_path(ClassPath::from(&[temp.path()]))
        .interpreted(true)
        .build()?;
    let vm = VM::new(config).await?;

    let env = vm.jvmti_env();
    assert_eq!(env.phase(), JvmtiPhase::Live);
    assert!(env.version() > 0);
    env.add_capabilities(JvmtiCapabilities::potential())
        .map_err(|e| InternalError(format!("add_capabilities failed: {e}")))?;

    let target_class = vm.class("JvmtiTarget").await?;
    let boot = env
        .get_class_loader_classes(None)
        .await
        .map_err(|e| InternalError(format!("bootstrap classes: {e}")))?;
    assert!(boot.iter().any(|class| class.name() == "java/lang/Object"));
    assert!(boot.iter().all(|class| class.name() != "JvmtiTarget"));
    let helper_method = target_class
        .method("helper", "(II)I")
        .ok_or_else(|| InternalError("missing helper".to_owned()))?;

    // Locate the bytecode index of the second line inside helper (`int out = s * 2;`).
    let lines = JvmtiEnv::get_line_number_table(&helper_method)
        .map_err(|e| InternalError(format!("get_line_number_table: {e}")))?;
    assert!(
        lines.len() >= 2,
        "expected debug line numbers on helper: {lines:?}"
    );
    let &(bp_bci, bp_line) = lines
        .get(1)
        .ok_or_else(|| InternalError("missing second line entry".to_owned()))?;

    // Locate local variable slot for `s`.
    let locals_table = JvmtiEnv::get_local_variable_table(&target_class, &helper_method)
        .map_err(|e| InternalError(format!("get_local_variable_table: {e}")))?;
    let s_slot = locals_table
        .iter()
        .find(|e| e.name == "s")
        .and_then(|e| usize::try_from(e.slot).ok())
        .ok_or_else(|| InternalError(format!("missing local 's' in {locals_table:?}")))?;

    // Set breakpoint, field access watch, and field modification watch.
    env.set_breakpoint(&target_class, &helper_method, bp_bci)
        .map_err(|e| InternalError(format!("set_breakpoint: {e}")))?;
    env.set_field_access_watch(&target_class, "watchedField")
        .map_err(|e| InternalError(format!("set_field_access_watch: {e}")))?;
    env.set_field_modification_watch(&target_class, "watchedField")
        .map_err(|e| InternalError(format!("set_field_modification_watch: {e}")))?;

    let popped_helpers = Arc::new(AtomicUsize::new(0));
    let bp_hit = Arc::new(AtomicBool::new(false));
    let step_hits = Arc::new(AtomicUsize::new(0));
    let method_entries = Arc::new(Mutex::new(Vec::<String>::new()));
    let method_exits = Arc::new(Mutex::new(Vec::<(String, Option<Value>)>::new()));
    let field_access_seen = Arc::new(AtomicBool::new(false));
    let field_mod_observed = Arc::new(Mutex::new(None::<(Value, Value)>));
    let exception_seen = Arc::new(AtomicBool::new(false));
    let exception_catch_seen = Arc::new(AtomicBool::new(false));

    let bp_notify = Arc::new(tokio::sync::Notify::new());
    let bp_notify_cb = bp_notify.clone();
    let env_cb = env.clone();

    {
        let popped_helpers = popped_helpers.clone();
        let bp_hit = bp_hit.clone();
        let step_hits = step_hits.clone();
        let method_entries = method_entries.clone();
        let method_exits = method_exits.clone();
        let field_access_seen = field_access_seen.clone();
        let field_mod_observed = field_mod_observed.clone();
        let exception_seen = exception_seen.clone();
        let exception_catch_seen = exception_catch_seen.clone();

        env.set_event_callbacks(JvmtiEventCallbacks::with_handler(
            move |event| match event {
                JvmtiEventData::Breakpoint {
                    thread_id,
                    location,
                } => {
                    if location.class.name() == "JvmtiTarget" && location.method.name() == "helper"
                    {
                        bp_hit.store(true, Ordering::SeqCst);
                        let _ = env_cb.suspend_thread(*thread_id);
                        bp_notify_cb.notify_waiters();
                    }
                }
                JvmtiEventData::SingleStep { location, .. } => {
                    if location.class.name() == "JvmtiTarget" {
                        step_hits.fetch_add(1, Ordering::SeqCst);
                    }
                }
                JvmtiEventData::MethodEntry { class, method, .. } => {
                    if class.name() == "JvmtiTarget" {
                        method_entries.lock().push(method.name().to_owned());
                    }
                }
                JvmtiEventData::MethodExit {
                    class,
                    method,
                    return_value,
                    ..
                } => {
                    if class.name() == "JvmtiTarget" {
                        method_exits
                            .lock()
                            .push((method.name().to_owned(), return_value.clone()));
                    }
                }
                JvmtiEventData::FramePop {
                    class,
                    method,
                    was_popped_by_exception,
                    ..
                } if class.name() == "JvmtiTarget" && method.name() == "helper" => {
                    assert!(!was_popped_by_exception);
                    popped_helpers.fetch_add(1, Ordering::SeqCst);
                }
                JvmtiEventData::FieldAccess {
                    field_class,
                    field_name,
                    ..
                } => {
                    if field_class.name() == "JvmtiTarget" && field_name == "watchedField" {
                        field_access_seen.store(true, Ordering::SeqCst);
                    }
                }
                JvmtiEventData::FieldModification {
                    field_class,
                    field_name,
                    object,
                    new_value,
                    ..
                } => {
                    if field_class.name() == "JvmtiTarget" && field_name == "watchedField" {
                        let old_val = object
                            .as_ref()
                            .and_then(|o| o.as_object_ref().ok())
                            .and_then(|obj| obj.value("watchedField").ok())
                            .unwrap_or(Value::Int(-1));
                        *field_mod_observed.lock() = Some((old_val, new_value.clone()));
                    }
                }
                JvmtiEventData::Exception {
                    location,
                    catch_location,
                    ..
                } => {
                    if location.class.name() == "JvmtiTarget" && catch_location.is_some() {
                        exception_seen.store(true, Ordering::SeqCst);
                    }
                }
                JvmtiEventData::ExceptionCatch { location, .. }
                    if location.class.name() == "JvmtiTarget" =>
                {
                    exception_catch_seen.store(true, Ordering::SeqCst);
                }
                _ => {}
            },
        ));
    }

    for ev in [
        JvmtiEvent::Breakpoint,
        JvmtiEvent::FramePop,
        JvmtiEvent::SingleStep,
        JvmtiEvent::MethodEntry,
        JvmtiEvent::MethodExit,
        JvmtiEvent::FieldAccess,
        JvmtiEvent::FieldModification,
        JvmtiEvent::Exception,
        JvmtiEvent::ExceptionCatch,
    ] {
        env.set_event_notification_mode(true, ev, None)
            .map_err(|e| InternalError(format!("enable {ev:?}: {e}")))?;
    }

    // Create target instance and test object tagging.
    let instance = vm.object("JvmtiTarget", "", &[] as &[Value]).await?;
    env.set_tag(&instance, 9001)
        .map_err(|e| InternalError(format!("set_tag: {e}")))?;
    assert_eq!(env.get_tag(&instance), 9001);
    let tagged = env.get_objects_with_tags(&[9001]);
    assert_eq!(tagged.len(), 1);
    assert_eq!(tagged.first().map(|(tag, _)| *tag), Some(9001));

    // Run `instance.runAll()` on a spawned task so our debugger task can inspect it while suspended!
    let vm_run = vm.clone();
    let instance_run = instance.clone();
    let run_handle = tokio::spawn(async move {
        vm_run
            .try_invoke("JvmtiTarget", "runAll()I", &[instance_run])
            .await
    });

    // Wait for the breakpoint inside `helper` to hit and suspend thread 1.
    tokio::time::timeout(Duration::from_secs(10), async {
        while !bp_hit.load(Ordering::SeqCst) || !env.is_thread_parked(1) {
            tokio::select! {
                () = bp_notify.notified() => {}
                () = tokio::time::sleep(Duration::from_millis(5)) => {}
            }
        }
    })
    .await
    .map_err(|_| InternalError("Timed out waiting for JVMTI breakpoint".to_owned()))?;

    // Inspect stack trace, frame count, frame location, receiver `this`, and local variable `s`.
    let frame_count = env
        .get_frame_count(1)
        .await
        .map_err(|e| InternalError(format!("get_frame_count: {e}")))?;
    assert!(
        frame_count >= 2,
        "expected >=2 frames at helper breakpoint, got {frame_count}"
    );
    let trace = env
        .get_stack_trace(1, 0, 10)
        .await
        .map_err(|e| InternalError(format!("get_stack_trace: {e}")))?;
    let top_frame = trace
        .first()
        .ok_or_else(|| InternalError("missing top stack frame".to_owned()))?;
    let caller_frame = trace
        .get(1)
        .ok_or_else(|| InternalError("missing caller stack frame".to_owned()))?;
    assert_eq!(top_frame.method.name(), "helper");
    assert_eq!(top_frame.method.line_number(top_frame.location), bp_line);
    assert_eq!(caller_frame.method.name(), "runAll");

    let location = env
        .get_frame_location(1, 0)
        .await
        .map_err(|e| InternalError(format!("helper location: {e}")))?;
    assert_eq!(location.method.name(), "helper");
    assert_eq!(location.bci, bp_bci);
    let monitors = env
        .get_owned_monitor_info(1)
        .await
        .map_err(|e| InternalError(format!("owned monitors: {e}")))?;
    assert!(
        monitors
            .iter()
            .any(|(_, object, depth)| object == &instance && *depth == 0)
    );
    assert_eq!(env.get_current_contended_monitor(1).await, Ok(None));
    assert_eq!(
        env.notify_frame_pop(1, frame_count).await,
        Err(JvmtiError::NoMoreFrames)
    );
    env.notify_frame_pop(1, 0)
        .await
        .map_err(|e| InternalError(format!("request helper frame pop: {e}")))?;

    let this_val = env
        .get_local_instance(1, 0)
        .await
        .map_err(|e| InternalError(format!("get_local_instance: {e}")))?;
    assert_eq!(env.get_tag(&this_val), 9001);

    let s_val = env
        .get_local_value(1, 0, s_slot)
        .await
        .map_err(|e| InternalError(format!("get_local_value: {e}")))?;
    assert_eq!(s_val, Value::Int(7), "expected a + b = 3 + 4 = 7");

    // Mutate `s` from 7 -> 50 so `helper` returns 100 instead of 14!
    env.set_local_value(1, 0, s_slot, Value::Int(50))
        .await
        .map_err(|e| InternalError(format!("set_local_value: {e}")))?;

    // Arm a line step over and resume!
    env.set_step_request(1, StepSize::Line, StepDepth::Over)
        .await
        .map_err(|e| InternalError(format!("set_step_request: {e}")))?;
    env.resume_thread(1)
        .map_err(|e| InternalError(format!("resume_thread: {e}")))?;

    let final_val = tokio::time::timeout(Duration::from_secs(15), run_handle)
        .await
        .map_err(|_| InternalError("runAll timed out".to_owned()))?
        .map_err(|e| InternalError(format!("join error: {e}")))??;

    // r1 = 50*2 (100) + prev (10) + watchedField (42) + caughtVal (7) = 159.
    assert_eq!(final_val, Value::Int(159));
    assert_eq!(popped_helpers.load(Ordering::SeqCst), 1);
    assert!(step_hits.load(Ordering::SeqCst) > 0, "expected single-step");
    assert!(
        field_access_seen.load(Ordering::SeqCst),
        "expected FieldAccess event"
    );
    assert_eq!(
        *field_mod_observed.lock(),
        Some((Value::Int(10), Value::Int(42))),
        "expected FieldModification to see old value 10 before writing 42"
    );
    assert!(exception_seen.load(Ordering::SeqCst), "expected Exception");
    assert!(
        exception_catch_seen.load(Ordering::SeqCst),
        "expected ExceptionCatch"
    );
    assert!(
        method_entries.lock().iter().any(|m| m == "helper"),
        "expected MethodEntry for helper"
    );
    assert!(
        method_exits
            .lock()
            .iter()
            .any(|(m, rv)| m == "helper" && *rv == Some(Value::Int(100))),
        "expected MethodExit for helper returning 100"
    );

    // Clear breakpoint and watches.
    env.clear_breakpoint(&target_class, &helper_method, bp_bci)
        .map_err(|e| InternalError(format!("clear_breakpoint: {e}")))?;
    env.clear_field_access_watch(&target_class, "watchedField")
        .map_err(|e| InternalError(format!("clear_field_access_watch: {e}")))?;
    env.clear_field_modification_watch(&target_class, "watchedField")
        .map_err(|e| InternalError(format!("clear_field_modification_watch: {e}")))?;
    env.clear_step_request(1);

    // A rejected definition in a batch must leave the other classes unchanged.
    let peer_source = "public class RedefinitionPeer { public void run() {} }";
    compile_java_with_debug_info(&jdk_home, temp.path(), "RedefinitionPeer.java", peer_source)?;
    let peer = vm.class("RedefinitionPeer").await?;
    for (declaration, error) in [
        (
            "public void run() {} public void extra() {}",
            JvmtiError::UnsupportedRedefinitionMethodAdded,
        ),
        ("", JvmtiError::UnsupportedRedefinitionMethodDeleted),
        (
            "public synchronized void run() {}",
            JvmtiError::UnsupportedRedefinitionMethodModifiersChanged,
        ),
        (
            "public int field; public void run() {}",
            JvmtiError::UnsupportedRedefinitionSchemaChanged,
        ),
    ] {
        let source = peer_source.replace("public void run() {}", declaration);
        compile_java_with_debug_info(
            &jdk_home,
            redef_dir.path(),
            "RedefinitionPeer.java",
            &source,
        )?;
        let peer_bytes = std::fs::read(redef_dir.path().join("RedefinitionPeer.class"))?;
        assert_eq!(
            env.redefine_classes(vec![
                (target_class.clone(), redef_bytes.clone()),
                (peer.clone(), peer_bytes),
            ]),
            Err(error),
            "{declaration}"
        );
        assert_eq!(target_class.redefinition_version(), 0);
        assert_eq!(peer.redefinition_version(), 0);
    }
    let before_redef = vm
        .try_invoke("JvmtiTarget", "redefinable()I", &[] as &[Value])
        .await?;
    assert_eq!(before_redef, Value::Int(111));
    env.redefine_classes(vec![(target_class.clone(), redef_bytes)])
        .map_err(|e| InternalError(format!("redefine_classes: {e}")))?;
    let after_redef = vm
        .try_invoke("JvmtiTarget", "redefinable()I", &[] as &[Value])
        .await?;
    assert_eq!(after_redef, Value::Int(999));

    // Test ForceEarlyReturn!
    let early_method = target_class
        .method("earlyReturnTarget", "()I")
        .ok_or_else(|| InternalError("missing earlyReturnTarget".to_owned()))?;
    env.set_breakpoint(&target_class, &early_method, 0)
        .map_err(|e| InternalError(format!("set_breakpoint early: {e}")))?;
    let early_hit = Arc::new(AtomicBool::new(false));
    let early_hit_cb = early_hit.clone();
    let env_cb2 = env.clone();
    env.set_event_callbacks(JvmtiEventCallbacks::with_handler(move |event| {
        if let JvmtiEventData::Breakpoint {
            thread_id,
            location,
        } = event
            && location.method.name() == "earlyReturnTarget"
        {
            early_hit_cb.store(true, Ordering::SeqCst);
            let _ = env_cb2.suspend_thread(*thread_id);
        }
    }));

    let vm_early = vm.clone();
    let early_handle = tokio::spawn(async move {
        vm_early
            .try_invoke("JvmtiTarget", "earlyReturnTarget()I", &[] as &[Value])
            .await
    });
    tokio::time::timeout(Duration::from_secs(10), async {
        while !early_hit.load(Ordering::SeqCst) || !env.is_thread_parked(1) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .map_err(|_| InternalError("Timed out at earlyReturnTarget".to_owned()))?;

    env.force_early_return(1, Some(Value::Int(777)))
        .await
        .map_err(|e| InternalError(format!("force_early_return: {e}")))?;
    env.resume_thread(1)
        .map_err(|e| InternalError(format!("resume early: {e}")))?;
    let early_val = early_handle
        .await
        .map_err(|e| InternalError(format!("join early: {e}")))??;
    assert_eq!(early_val, Value::Int(777));
    env.clear_breakpoint(&target_class, &early_method, 0)
        .map_err(|e| InternalError(format!("clear early bp: {e}")))?;

    // Test PopFrame!
    let pop_method = target_class
        .method("popCallee", "()I")
        .ok_or_else(|| InternalError("missing popCallee".to_owned()))?;
    let pop_lines = JvmtiEnv::get_line_number_table(&pop_method)
        .map_err(|e| InternalError(format!("pop lines: {e}")))?;
    let pop_bp_bci = pop_lines.last().map_or(0, |&(pc, _)| pc);
    env.set_breakpoint(&target_class, &pop_method, pop_bp_bci)
        .map_err(|e| InternalError(format!("set_breakpoint pop: {e}")))?;
    let pop_hits = Arc::new(AtomicUsize::new(0));
    let pop_hits_cb = pop_hits.clone();
    let env_cb3 = env.clone();
    env.set_event_callbacks(JvmtiEventCallbacks::with_handler(move |event| {
        if let JvmtiEventData::Breakpoint {
            thread_id,
            location,
        } = event
            && location.method.name() == "popCallee"
        {
            let count = pop_hits_cb.fetch_add(1, Ordering::SeqCst) + 1;
            if count == 1 {
                let _ = env_cb3.suspend_thread(*thread_id);
            }
        }
    }));

    let vm_pop = vm.clone();
    let pop_handle = tokio::spawn(async move {
        vm_pop
            .try_invoke("JvmtiTarget", "popCaller()I", &[] as &[Value])
            .await
    });
    tokio::time::timeout(Duration::from_secs(10), async {
        while pop_hits.load(Ordering::SeqCst) < 1 || !env.is_thread_parked(1) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .map_err(|_| InternalError("Timed out at popCallee".to_owned()))?;

    env.pop_frame(1)
        .await
        .map_err(|e| InternalError(format!("pop_frame: {e}")))?;
    env.resume_thread(1)
        .map_err(|e| InternalError(format!("resume pop: {e}")))?;
    let pop_val = pop_handle
        .await
        .map_err(|e| InternalError(format!("join pop: {e}")))??;
    assert_eq!(
        pop_val,
        Value::Int(2),
        "expected popCallee to run twice after PopFrame"
    );

    env.dispose();
    Ok(())
}

// ===========================================================================
// 2. Direct JDWP Wire Protocol Integration Test
// ===========================================================================

struct TestJdwpClient {
    stream: TcpStream,
    next_id: u32,
}

impl TestJdwpClient {
    async fn connect(addr: std::net::SocketAddr) -> Result<Self> {
        let mut stream = TcpStream::connect(addr)
            .await
            .map_err(|e| InternalError(format!("TCP connect: {e}")))?;
        stream
            .write_all(JDWP_HANDSHAKE)
            .await
            .map_err(|e| InternalError(format!("handshake write: {e}")))?;
        let mut resp = [0u8; 14];
        stream
            .read_exact(&mut resp)
            .await
            .map_err(|e| InternalError(format!("handshake read: {e}")))?;
        assert_eq!(&resp, JDWP_HANDSHAKE);
        Ok(Self { stream, next_id: 1 })
    }

    async fn read_raw_packet(&mut self) -> Result<Vec<u8>> {
        let mut len_buf = [0u8; 4];
        self.stream
            .read_exact(&mut len_buf)
            .await
            .map_err(|e| InternalError(format!("read packet len: {e}")))?;
        let total = usize::try_from(u32::from_be_bytes(len_buf))
            .map_err(|_| InternalError("bad len".to_owned()))?;
        let mut buf = vec![0u8; total];
        if let Some(prefix) = buf.get_mut(..4) {
            prefix.copy_from_slice(&len_buf);
        }
        if let Some(rest) = buf.get_mut(4..) {
            self.stream
                .read_exact(rest)
                .await
                .map_err(|e| InternalError(format!("read packet body: {e}")))?;
        }
        Ok(buf)
    }

    async fn read_event(&mut self) -> Result<CommandPacket> {
        let raw = tokio::time::timeout(Duration::from_secs(15), self.read_raw_packet())
            .await
            .map_err(|_| InternalError("timed out waiting for JDWP event".to_owned()))??;
        let cmd = CommandPacket::decode(&raw)?;
        assert_eq!(cmd.command_set, command_set::EVENT);
        assert_eq!(cmd.command, 100);
        Ok(cmd)
    }

    async fn send_cmd(&mut self, set: u8, cmd: u8, data: Vec<u8>) -> Result<ReplyPacket> {
        let id = self.next_id;
        self.next_id += 1;
        let pkt = CommandPacket {
            id,
            flags: FLAGS_NONE,
            command_set: set,
            command: cmd,
            data,
        };
        self.stream
            .write_all(&pkt.encode())
            .await
            .map_err(|e| InternalError(format!("send cmd: {e}")))?;
        loop {
            let raw = tokio::time::timeout(Duration::from_secs(15), self.read_raw_packet())
                .await
                .map_err(|_| InternalError("timed out waiting for JDWP reply".to_owned()))??;
            if raw.get(8).copied() == Some(0x80) {
                let reply = ReplyPacket::decode(&raw)?;
                assert_eq!(reply.id, id);
                return Ok(reply);
            }
        }
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "end-to-end JDWP wire protocol verification across command sets"
)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn jdwp_wire_protocol_end_to_end() -> Result<()> {
    let jdk_home = jdk_home().await?;
    let temp = tempfile::tempdir()?;
    let source = r#"
public class JdwpWireTarget {
    public static int finalResult = 0;
    public int offset = 10;

    public String describe() {
        return "offset=" + offset;
    }

    public int work(int input) {
        int local = input + 5;
        int out = local + this.offset;
        return out;
    }

    public static void main(String[] args) {
        JdwpWireTarget t = new JdwpWireTarget();
        finalResult = t.work(7);
    }
}
"#;
    compile_java_with_debug_info(&jdk_home, temp.path(), "JdwpWireTarget.java", source)?;

    let jdwp_opts =
        JdwpOptions::parse("transport=dt_socket,server=y,suspend=y,address=127.0.0.1:0,quiet=y")?;
    let config = ConfigurationBuilder::new()
        .java_version(DEFAULT_JAVA_VERSION)
        .class_path(ClassPath::from(&[temp.path()]))
        .main_class("JdwpWireTarget")
        .jdwp(jdwp_opts)
        .build()?;
    let vm = VM::new(config).await?;
    let addr = vm
        .jdwp_address()
        .ok_or_else(|| InternalError("missing jdwp_address".to_owned()))?;

    let vm_main = vm.clone();
    let main_task = tokio::spawn(async move {
        vm_main.invoke_main(&[] as &[&str]).await?;
        vm_main.wait_for_non_daemon_threads().await
    });

    let mut client = TestJdwpClient::connect(addr).await?;

    // 1. Expect initial VM_START event (suspend_policy::ALL).
    let vm_start = client.read_event().await?;
    let mut r = PacketReader::new(&vm_start.data);
    assert_eq!(r.read_u8()?, suspend_policy::ALL);
    assert_eq!(r.read_i32()?, 1);
    assert_eq!(r.read_u8()?, event_kind::VM_START);
    assert_eq!(r.read_i32()?, 0);
    let main_thread_id = r.read_id()?;
    assert_ne!(main_thread_id, 0);

    // 2. IDSizes, Version, CapabilitiesNew, AllThreads, CreateString, StringReference.Value.
    let id_sizes = client
        .send_cmd(command_set::VIRTUAL_MACHINE, 7, Vec::new())
        .await?;
    assert_eq!(id_sizes.error_code, error_code::NONE);
    let mut r = PacketReader::new(&id_sizes.data);
    for _ in 0..5 {
        assert_eq!(r.read_i32()?, 8);
    }

    let version = client
        .send_cmd(command_set::VIRTUAL_MACHINE, 1, Vec::new())
        .await?;
    assert_eq!(version.error_code, error_code::NONE);
    let mut r = PacketReader::new(&version.data);
    let desc = r.read_string()?;
    assert!(desc.contains("Ristretto"));

    let caps = client
        .send_cmd(command_set::VIRTUAL_MACHINE, 17, Vec::new())
        .await?;
    assert_eq!(caps.error_code, error_code::NONE);
    assert_eq!(caps.data.len(), 32);

    let mut w = PacketWriter::new();
    w.write_string("hello-jdwp");
    let created = client
        .send_cmd(command_set::VIRTUAL_MACHINE, 11, w.into_bytes())
        .await?;
    assert_eq!(created.error_code, error_code::NONE);
    let str_id = PacketReader::new(&created.data).read_id()?;
    let mut w = PacketWriter::new();
    w.write_id(str_id);
    let str_val_reply = client
        .send_cmd(command_set::STRING_REFERENCE, 1, w.into_bytes())
        .await?;
    assert_eq!(str_val_reply.error_code, error_code::NONE);
    assert_eq!(
        PacketReader::new(&str_val_reply.data).read_string()?,
        "hello-jdwp"
    );

    // The debugger can keep a string alive while inspecting it, then release its ID.
    for cmd in [7, 9, 8] {
        let mut w = PacketWriter::new();
        w.write_id(str_id);
        let reply = client
            .send_cmd(command_set::OBJECT_REFERENCE, cmd, w.into_bytes())
            .await?;
        assert_eq!(reply.error_code, error_code::NONE);
        if cmd == 9 {
            assert_eq!(reply.data, [0], "the pinned string is still live");
        }
    }
    let mut w = PacketWriter::new();
    w.write_i32(1);
    w.write_id(str_id);
    w.write_i32(1);
    let disposed = client
        .send_cmd(command_set::VIRTUAL_MACHINE, 14, w.into_bytes())
        .await?;
    assert_eq!(disposed.error_code, error_code::NONE);
    let mut w = PacketWriter::new();
    w.write_id(str_id);
    let stale = client
        .send_cmd(command_set::STRING_REFERENCE, 1, w.into_bytes())
        .await?;
    assert_eq!(stale.error_code, error_code::INVALID_STRING);

    // 3. Test ArrayType.NewInstance + ArrayReference.{Length, SetValues, GetValues}.
    let mut w = PacketWriter::new();
    w.write_string("[I");
    let int_arr_cls_reply = client
        .send_cmd(command_set::VIRTUAL_MACHINE, 2, w.into_bytes())
        .await?;
    let mut r = PacketReader::new(&int_arr_cls_reply.data);
    let count = r.read_i32()?;
    if count > 0 {
        let _tt = r.read_u8()?;
        let arr_type_id = r.read_id()?;
        let mut w = PacketWriter::new();
        w.write_id(arr_type_id);
        w.write_i32(3);
        let new_arr = client
            .send_cmd(command_set::ARRAY_TYPE, 1, w.into_bytes())
            .await?;
        assert_eq!(new_arr.error_code, error_code::NONE);
        let mut r = PacketReader::new(&new_arr.data);
        assert_eq!(r.read_u8()?, tag::ARRAY);
        let arr_id = r.read_id()?;

        let mut w = PacketWriter::new();
        w.write_id(arr_id);
        w.write_i32(0);
        w.write_i32(3);
        w.write_i32(11);
        w.write_i32(22);
        w.write_i32(33);
        let set_res = client
            .send_cmd(command_set::ARRAY_REFERENCE, 3, w.into_bytes())
            .await?;
        assert_eq!(set_res.error_code, error_code::NONE);

        let mut w = PacketWriter::new();
        w.write_id(arr_id);
        w.write_i32(0);
        w.write_i32(3);
        let get_res = client
            .send_cmd(command_set::ARRAY_REFERENCE, 2, w.into_bytes())
            .await?;
        assert_eq!(get_res.error_code, error_code::NONE);
        let mut r = PacketReader::new(&get_res.data);
        assert_eq!(r.read_u8()?, tag::INT);
        assert_eq!(r.read_i32()?, 3);
        assert_eq!(r.read_i32()?, 11);
        assert_eq!(r.read_i32()?, 22);
        assert_eq!(r.read_i32()?, 33);
    }

    // 4. Register CLASS_PREPARE for JdwpWireTarget, resume VM, wait for CLASS_PREPARE.
    let mut w = PacketWriter::new();
    w.write_u8(event_kind::CLASS_PREPARE);
    w.write_u8(suspend_policy::ALL);
    w.write_i32(1);
    w.write_u8(modifier_kind::CLASS_MATCH);
    w.write_string("JdwpWireTarget");
    let cp_req = client
        .send_cmd(command_set::EVENT_REQUEST, 1, w.into_bytes())
        .await?;
    assert_eq!(cp_req.error_code, error_code::NONE);

    let resume = client
        .send_cmd(command_set::VIRTUAL_MACHINE, 9, Vec::new())
        .await?;
    assert_eq!(resume.error_code, error_code::NONE);

    let cp_event = client.read_event().await?;
    let mut r = PacketReader::new(&cp_event.data);
    assert_eq!(r.read_u8()?, suspend_policy::ALL);
    assert_eq!(r.read_i32()?, 1);
    assert_eq!(r.read_u8()?, event_kind::CLASS_PREPARE);
    let _req_id = r.read_i32()?;
    let _tid = r.read_id()?;
    let _type_tag = r.read_u8()?;
    let target_class_id = r.read_id()?;
    let sig = r.read_string()?;
    assert_eq!(sig, "LJdwpWireTarget;");

    // Redefine a prepared class over the debugger connection. The later invoke
    // must see the new method body on an instance of that same class.
    let replacement_dir = tempfile::tempdir()?;
    let replacement = source.replace("offset=", "updated offset=");
    compile_java_with_debug_info(
        &jdk_home,
        replacement_dir.path(),
        "JdwpWireTarget.java",
        &replacement,
    )?;
    let class_bytes = std::fs::read(replacement_dir.path().join("JdwpWireTarget.class"))?;
    let mut w = PacketWriter::new();
    w.write_i32(1);
    w.write_id(target_class_id);
    w.write_i32(i32::try_from(class_bytes.len())?);
    w.write_bytes(&class_bytes);
    let redefined = client
        .send_cmd(command_set::VIRTUAL_MACHINE, 18, w.into_bytes())
        .await?;
    assert_eq!(redefined.error_code, error_code::NONE);
    assert_eq!(redefined.data, [] as [u8; 0]);

    // 5. Inspect methods & fields of JdwpWireTarget.
    let mut w = PacketWriter::new();
    w.write_id(target_class_id);
    let methods_reply = client
        .send_cmd(command_set::REFERENCE_TYPE, 15, w.into_bytes())
        .await?;
    assert_eq!(methods_reply.error_code, error_code::NONE);
    let mut r = PacketReader::new(&methods_reply.data);
    let mcount = r.read_i32()?;
    let mut work_method_id = 0u64;
    let mut describe_method_id = 0u64;
    for _ in 0..mcount {
        let mid = r.read_id()?;
        let name = r.read_string()?;
        let _desc = r.read_string()?;
        let _gen = r.read_string()?;
        let _mods = r.read_i32()?;
        if name == "work" {
            work_method_id = mid;
        } else if name == "describe" {
            describe_method_id = mid;
        }
    }
    assert_ne!(work_method_id, 0);
    assert_ne!(describe_method_id, 0);

    let mut w = PacketWriter::new();
    w.write_id(target_class_id);
    let fields_reply = client
        .send_cmd(command_set::REFERENCE_TYPE, 14, w.into_bytes())
        .await?;
    let mut r = PacketReader::new(&fields_reply.data);
    let fcount = r.read_i32()?;
    let mut offset_field_id = 0u64;
    for _ in 0..fcount {
        let fid = r.read_id()?;
        let name = r.read_string()?;
        let _desc = r.read_string()?;
        let _gen = r.read_string()?;
        let _mods = r.read_i32()?;
        if name == "offset" {
            offset_field_id = fid;
        }
    }
    assert_ne!(offset_field_id, 0);

    // 6. Query LineTable & VariableTable for `work(int)`.
    let mut w = PacketWriter::new();
    w.write_id(target_class_id);
    w.write_id(work_method_id);
    let line_table = client
        .send_cmd(command_set::METHOD, 1, w.into_bytes())
        .await?;
    assert_eq!(line_table.error_code, error_code::NONE);
    let mut r = PacketReader::new(&line_table.data);
    let _start = r.read_i64()?;
    let _end = r.read_i64()?;
    let line_count = r.read_i32()?;
    assert!(line_count >= 2);
    let _first_pc = r.read_u64()?;
    let _first_line = r.read_i32()?;
    let second_pc = r.read_u64()?; // `int out = local + this.offset;`
    let _second_line = r.read_i32()?;

    let mut w = PacketWriter::new();
    w.write_id(target_class_id);
    w.write_id(work_method_id);
    let var_table = client
        .send_cmd(command_set::METHOD, 5, w.into_bytes())
        .await?;
    assert_eq!(var_table.error_code, error_code::NONE);
    let mut r = PacketReader::new(&var_table.data);
    let _arg_cnt = r.read_i32()?;
    let slot_cnt = r.read_i32()?;
    let mut local_slot = -1i32;
    for _ in 0..slot_cnt {
        let _code_idx = r.read_u64()?;
        let name = r.read_string()?;
        let _sig = r.read_string()?;
        let _gen = r.read_string()?;
        let _len = r.read_i32()?;
        let slot = r.read_i32()?;
        if name == "local" {
            local_slot = slot;
        }
    }
    assert!(local_slot >= 0);

    // 7. Set BREAKPOINT at second line of `work`, resume, wait for BREAKPOINT.
    let mut w = PacketWriter::new();
    w.write_u8(event_kind::BREAKPOINT);
    w.write_u8(suspend_policy::ALL);
    w.write_i32(1);
    w.write_u8(modifier_kind::LOCATION_ONLY);
    w.write_u8(1); // CLASS
    w.write_id(target_class_id);
    w.write_id(work_method_id);
    w.write_u64(second_pc);
    let bp_set = client
        .send_cmd(command_set::EVENT_REQUEST, 1, w.into_bytes())
        .await?;
    assert_eq!(bp_set.error_code, error_code::NONE);

    let _ = client
        .send_cmd(command_set::VIRTUAL_MACHINE, 9, Vec::new())
        .await?;

    let bp_ev = client.read_event().await?;
    let mut r = PacketReader::new(&bp_ev.data);
    assert_eq!(r.read_u8()?, suspend_policy::ALL);
    assert_eq!(r.read_i32()?, 1);
    assert_eq!(r.read_u8()?, event_kind::BREAKPOINT);
    let _req_id = r.read_i32()?;
    let hit_thread_id = r.read_id()?;
    assert_eq!(hit_thread_id, main_thread_id);

    // 8. Inspect top StackFrame, ThisObject, GetValues, SetValues, ObjectReference.SetValues & InvokeMethod!
    let mut w = PacketWriter::new();
    w.write_id(hit_thread_id);
    w.write_i32(0);
    w.write_i32(-1); // JDWP requests all remaining frames.
    let frames = client
        .send_cmd(command_set::THREAD_REFERENCE, 6, w.into_bytes())
        .await?;
    assert_eq!(frames.error_code, error_code::NONE);
    let mut r = PacketReader::new(&frames.data);
    let fcnt = r.read_i32()?;
    assert!(fcnt >= 2);
    let top_frame_id = r.read_id()?;

    let mut w = PacketWriter::new();
    w.write_id(hit_thread_id);
    w.write_id(top_frame_id);
    let this_reply = client
        .send_cmd(command_set::STACK_FRAME, 3, w.into_bytes())
        .await?;
    assert_eq!(this_reply.error_code, error_code::NONE);
    let mut r = PacketReader::new(&this_reply.data);
    assert_eq!(r.read_u8()?, tag::OBJECT);
    let this_obj_id = r.read_id()?;
    assert_ne!(this_obj_id, 0);

    // Read `local` (should be 7 + 5 = 12).
    let mut w = PacketWriter::new();
    w.write_id(hit_thread_id);
    w.write_id(top_frame_id);
    w.write_i32(1);
    w.write_i32(local_slot);
    w.write_u8(tag::INT);
    let get_loc = client
        .send_cmd(command_set::STACK_FRAME, 1, w.into_bytes())
        .await?;
    assert_eq!(get_loc.error_code, error_code::NONE);
    let mut r = PacketReader::new(&get_loc.data);
    assert_eq!(r.read_i32()?, 1);
    assert_eq!(r.read_u8()?, tag::INT);
    assert_eq!(r.read_i32()?, 12);

    // Mutate `local` -> 200 and `this.offset` -> 35!
    let mut w = PacketWriter::new();
    w.write_id(hit_thread_id);
    w.write_id(top_frame_id);
    w.write_i32(1);
    w.write_i32(local_slot);
    w.write_u8(tag::INT);
    w.write_i32(200);
    let set_loc = client
        .send_cmd(command_set::STACK_FRAME, 2, w.into_bytes())
        .await?;
    assert_eq!(set_loc.error_code, error_code::NONE);

    let mut w = PacketWriter::new();
    w.write_id(this_obj_id);
    w.write_i32(1);
    w.write_id(offset_field_id);
    w.write_i32(35);
    let set_fld = client
        .send_cmd(command_set::OBJECT_REFERENCE, 3, w.into_bytes())
        .await?;
    assert_eq!(set_fld.error_code, error_code::NONE);

    // Invoke `this.describe()` on the suspended thread -> should return `"updated offset=35"`!
    let mut w = PacketWriter::new();
    w.write_id(this_obj_id);
    w.write_id(hit_thread_id);
    w.write_id(target_class_id);
    w.write_id(describe_method_id);
    w.write_i32(0); // 0 args
    w.write_i32(1); // INVOKE_SINGLE_THREADED
    let inv = client
        .send_cmd(command_set::OBJECT_REFERENCE, 6, w.into_bytes())
        .await?;
    assert_eq!(inv.error_code, error_code::NONE);
    let mut r = PacketReader::new(&inv.data);
    assert_eq!(r.read_u8()?, tag::STRING);
    let desc_str_id = r.read_id()?;
    let _exc_tag = r.read_u8()?;
    assert_eq!(r.read_id()?, 0, "expected no exception from describe()");

    let mut w = PacketWriter::new();
    w.write_id(desc_str_id);
    let desc_val = client
        .send_cmd(command_set::STRING_REFERENCE, 1, w.into_bytes())
        .await?;
    assert_eq!(
        PacketReader::new(&desc_val.data).read_string()?,
        "updated offset=35"
    );

    // 9. Resume VM and expect VM_DEATH!
    let _ = client
        .send_cmd(command_set::VIRTUAL_MACHINE, 9, Vec::new())
        .await?;

    let death_ev = client.read_event().await?;
    let mut r = PacketReader::new(&death_ev.data);
    let _pol = r.read_u8()?;
    let ev_cnt = r.read_i32()?;
    assert!(ev_cnt >= 1);
    assert_eq!(r.read_u8()?, event_kind::VM_DEATH);

    main_task
        .await
        .map_err(|e| InternalError(format!("main join: {e}")))??;

    // Verify Java saw mutated local (200) + mutated offset (35) = 235!
    let target_cls = vm.class("JdwpWireTarget").await?;
    assert_eq!(target_cls.static_value("finalResult")?, Value::Int(235));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn jdwp_exit_at_vm_start_returns_requested_status_without_running_main() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let marker = temp.path().join("entered-main");
    let source = "
public class StartupExit {
    public static void main(String[] args) throws Exception {
        java.nio.file.Files.createFile(java.nio.file.Paths.get(args[0]));
    }
}
";
    compile_java_with_debug_info(&jdk_home().await?, temp.path(), "StartupExit.java", source)?;
    let options =
        JdwpOptions::parse("transport=dt_socket,server=y,suspend=y,address=127.0.0.1:0,quiet=y")?;
    let config = ConfigurationBuilder::new()
        .java_version(DEFAULT_JAVA_VERSION)
        .class_path(ClassPath::from(&[temp.path()]))
        .main_class("StartupExit")
        .jdwp(options)
        .build()?;
    let vm = VM::new(config).await?;
    let address = vm
        .jdwp_address()
        .ok_or_else(|| InternalError("missing JDWP address".into()))?;
    let task = tokio::spawn({
        let marker = marker.clone();
        async move { vm.invoke_main(&[marker]).await }
    });
    let mut client = TestJdwpClient::connect(address).await?;
    let start = client.read_event().await?;
    let mut event = PacketReader::new(&start.data);
    assert_eq!(event.read_u8()?, suspend_policy::ALL);
    assert_eq!(event.read_i32()?, 1);
    assert_eq!(event.read_u8()?, event_kind::VM_START);
    let reply = client
        .send_cmd(
            command_set::VIRTUAL_MACHINE,
            10,
            37i32.to_be_bytes().to_vec(),
        )
        .await?;
    assert_eq!(reply.error_code, error_code::NONE);
    let result = tokio::time::timeout(Duration::from_secs(15), task)
        .await
        .map_err(|_| InternalError("VM remained suspended after Exit".into()))?
        .map_err(|err| InternalError(err.to_string()))?;
    assert!(
        matches!(result, Err(ristretto_vm::Error::Exit(37))),
        "{result:?}"
    );
    assert!(!marker.exists());
    Ok(())
}

// ===========================================================================
// 3. Real OpenJDK `jdb` End-to-End Interop Test
// ===========================================================================

fn wait_for_output(
    buf: &Arc<Mutex<String>>,
    from_len: usize,
    needle: &str,
    timeout: Duration,
) -> Result<usize> {
    let deadline = Instant::now() + timeout;
    loop {
        {
            let guard = buf.lock();
            if let Some(tail) = guard.get(from_len..)
                && tail.contains(needle)
            {
                return Ok(guard.len());
            }
        }
        if Instant::now() >= deadline {
            let snapshot = buf.lock().clone();
            return Err(InternalError(format!(
                "Timed out waiting for jdb output containing {needle:?} after offset {from_len}.\nFull jdb output so far:\n{snapshot}"
            )));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "end-to-end interactive OpenJDK jdb session driving all major debugging commands"
)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn openjdk_jdb_real_interop() -> Result<()> {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .try_init();
    let jdk_home = jdk_home().await?;
    let jdb_path = jdk_home
        .join("bin")
        .join(format!("jdb{}", std::env::consts::EXE_SUFFIX));
    if !jdb_path.is_file() {
        return Ok(());
    }

    let temp = tempfile::tempdir()?;
    // Keep line numbers crystal clear (1-indexed lines):
    // Line  1: public class JdbTarget {
    // Line  2:     public static int finalAnswer = 0;
    // Line  3:     public int factor = 3;
    // Line  4:     public String toString() {
    // Line  5:         return "JdbTarget(factor=" + factor + ")";
    // Line  6:     }
    // Line  7:     public int addBonus(int val) {
    // Line  8:         int bonus = val + 7;
    // Line  9:         return bonus;
    // Line 10:     }
    // Line 11:     public int compute(int a, int b) {
    // Line 12:         int sum = a + b;
    // Line 13:         int doubled = sum * 2;
    // Line 14:         int total = addBonus(doubled);
    // Line 15:         return total + this.factor;
    // Line 16:     }
    // Line 17:     public static void main(String[] args) {
    // Line 18:         JdbTarget target = new JdbTarget();
    // Line 19:         finalAnswer = target.compute(4, 6);
    // Line 20:     }
    // Line 21: }
    let source = concat!(
        "public class JdbTarget {\n",
        "    public static int finalAnswer = 0;\n",
        "    public int factor = 3;\n",
        "    public String toString() {\n",
        "        return \"JdbTarget(factor=\" + factor + \")\";\n",
        "    }\n",
        "    public int addBonus(int val) {\n",
        "        int bonus = val + 7;\n",
        "        return bonus;\n",
        "    }\n",
        "    public int compute(int a, int b) {\n",
        "        int sum = a + b;\n",
        "        int doubled = sum * 2;\n",
        "        int total = addBonus(doubled);\n",
        "        return total + this.factor;\n",
        "    }\n",
        "    public static void main(String[] args) {\n",
        "        JdbTarget target = new JdbTarget();\n",
        "        finalAnswer = target.compute(4, 6);\n",
        "    }\n",
        "}\n",
    );
    compile_java_with_debug_info(&jdk_home, temp.path(), "JdbTarget.java", source)?;

    let jdwp_opts =
        JdwpOptions::parse("transport=dt_socket,server=y,suspend=y,address=127.0.0.1:0,quiet=y")?;
    let config = ConfigurationBuilder::new()
        .java_version(DEFAULT_JAVA_VERSION)
        .class_path(ClassPath::from(&[temp.path()]))
        .main_class("JdbTarget")
        .jdwp(jdwp_opts)
        .build()?;
    let vm = VM::new(config).await?;
    let addr = vm
        .jdwp_address()
        .ok_or_else(|| InternalError("missing jdwp_address".to_owned()))?;

    let vm_main = vm.clone();
    let main_task = tokio::spawn(async move {
        vm_main.invoke_main(&[] as &[&str]).await?;
        vm_main.wait_for_non_daemon_threads().await
    });

    // Drive real OpenJDK `jdb` on a blocking thread so async VM tasks run freely.
    let jdb_transcript = tokio::task::spawn_blocking(move || -> Result<String> {
        let mut child = common::java::command(&jdk_home, "jdb")
            .arg("-connect")
            .arg(format!(
                "com.sun.jdi.SocketAttach:hostname=127.0.0.1,port={}",
                addr.port()
            ))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;

        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| InternalError("missing jdb stdin".to_owned()))?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| InternalError("missing jdb stdout".to_owned()))?;
        let mut stderr = child
            .stderr
            .take()
            .ok_or_else(|| InternalError("missing jdb stderr".to_owned()))?;

        let shared_out = Arc::new(Mutex::new(String::new()));
        let out_stdout = shared_out.clone();
        let stdout_reader = std::thread::spawn(move || {
            let mut chunk = [0u8; 4096];
            while let Ok(n) = stdout.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                if let Some(slice) = chunk.get(..n) {
                    out_stdout.lock().push_str(&String::from_utf8_lossy(slice));
                }
            }
        });
        let out_stderr = shared_out.clone();
        let stderr_reader = std::thread::spawn(move || {
            let mut chunk = [0u8; 4096];
            while let Ok(n) = stderr.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                if let Some(slice) = chunk.get(..n) {
                    out_stderr.lock().push_str(&String::from_utf8_lossy(slice));
                }
            }
        });

        let wait_limit = Duration::from_secs(20);
        // jdb may select the main thread before printing its first prompt.
        let mut cursor = wait_for_output(&shared_out, 0, "VM Started:", wait_limit)?;

        let mut send = |cmd: &str| -> Result<()> {
            writeln!(stdin, "{cmd}")?;
            stdin.flush()?;
            Ok(())
        };

        // Deferred breakpoint at line 13 (`int doubled = sum * 2;`).
        send("stop at JdbTarget:13")?;
        cursor = wait_for_output(&shared_out, cursor, "Deferring breakpoint", wait_limit)?;

        send("cont")?;
        cursor = wait_for_output(&shared_out, cursor, "Breakpoint hit:", wait_limit)?;

        send("where")?;
        cursor = wait_for_output(&shared_out, cursor, "JdbTarget.compute", wait_limit)?;

        send("locals")?;
        cursor = wait_for_output(&shared_out, cursor, "sum = 10", wait_limit)?;

        send("print sum")?;
        cursor = wait_for_output(&shared_out, cursor, "sum = 10", wait_limit)?;

        // Mutate `sum` live from 10 -> 100!
        send("set sum = 100")?;
        cursor = wait_for_output(&shared_out, cursor, "sum = 100", wait_limit)?;

        // Line-step to line 14 (`int total = addBonus(doubled);`).
        send("next")?;
        cursor = wait_for_output(&shared_out, cursor, "line=14", wait_limit)?;

        // Confirm `doubled` used the mutated `sum = 100` -> `doubled = 200`!
        send("print doubled")?;
        cursor = wait_for_output(&shared_out, cursor, "doubled = 200", wait_limit)?;

        // Step into `addBonus(int val)` (line 8).
        send("step")?;
        cursor = wait_for_output(&shared_out, cursor, "JdbTarget.addBonus", wait_limit)?;

        send("where")?;
        cursor = wait_for_output(&shared_out, cursor, "JdbTarget.addBonus", wait_limit)?;

        // Evaluate expression `val + 5` (200 + 5 = 205).
        send("eval val + 5")?;
        cursor = wait_for_output(&shared_out, cursor, "val + 5 = 205", wait_limit)?;

        // Invoke `toString()` on `this` via `print this`!
        send("print this")?;
        cursor = wait_for_output(&shared_out, cursor, "JdbTarget(factor=3)", wait_limit)?;

        send("threads")?;
        cursor = wait_for_output(&shared_out, cursor, "main", wait_limit)?;

        send("classes")?;
        cursor = wait_for_output(&shared_out, cursor, "JdbTarget", wait_limit)?;

        // Resume to completion.
        send("cont")?;
        let _ = wait_for_output(&shared_out, cursor, "The application exited", wait_limit)?;
        drop(stdin);

        let status = child.wait()?;
        let _ = stdout_reader.join();
        let _ = stderr_reader.join();
        let full = shared_out.lock().clone();
        assert!(
            status.success(),
            "jdb exited with non-zero status {status:?}\nOutput:\n{full}"
        );
        Ok(full)
    })
    .await
    .map_err(|e| InternalError(format!("jdb driver join: {e}")))??;

    main_task
        .await
        .map_err(|e| InternalError(format!("main task join: {e}")))??;

    // sum was mutated to 100 -> doubled = 200 -> addBonus(200) = 207 -> + factor(3) = 210!
    let target_cls = vm.class("JdbTarget").await?;
    assert_eq!(
        target_cls.static_value("finalAnswer")?,
        Value::Int(210),
        "expected mutated JdbTarget.finalAnswer == 210.\njdb transcript:\n{jdb_transcript}"
    );
    Ok(())
}

// ===========================================================================
// 4. Native C-ABI `-agentpath` Shared Library Test (Unix)
// ===========================================================================

#[cfg(unix)]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end native C shared library compile, -agentpath load, JVMTI C-ABI checks, and Agent_OnUnload verification"
)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_agentpath_c_abi_agent() -> Result<()> {
    use ristretto_vm::JvmtiAgentSpec;
    use std::process::Command;

    // Check if `cc` compiler is available on the host.
    let cc_ok = Command::new("cc")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !cc_ok {
        return Ok(());
    }

    let jdk_home = jdk_home().await?;
    let include_dir = jdk_home.join("include");
    let platform_include = if cfg!(target_os = "macos") {
        include_dir.join("darwin")
    } else {
        include_dir.join("linux")
    };
    if !include_dir.join("jvmti.h").is_file() {
        return Ok(());
    }

    let temp = tempfile::tempdir()?;
    let c_path = temp.path().join("test_agent.c");
    let so_ext = if cfg!(target_os = "macos") {
        "dylib"
    } else {
        "so"
    };
    let so_path = temp.path().join(format!("libtest_agent.{so_ext}"));
    let marker_path = temp.path().join("agent_report.txt");

    let c_source = include_str!("fixtures/jvmti/agent.c");
    std::fs::write(&c_path, c_source)?;

    let compile_out = Command::new("cc")
        .arg("-shared")
        .arg("-fPIC")
        .arg("-I")
        .arg(&include_dir)
        .arg("-I")
        .arg(&platform_include)
        .arg(&c_path)
        .arg("-o")
        .arg(&so_path)
        .output()?;
    assert!(
        compile_out.status.success(),
        "cc failed: {}",
        String::from_utf8_lossy(&compile_out.stderr)
    );

    let reference_marker = temp.path().join("openjdk-report.txt");
    let reference = Command::new(jdk_home.join("bin/java"))
        .arg(format!(
            "-agentpath:{}={}",
            so_path.display(),
            reference_marker.display()
        ))
        .arg("-version")
        .output()?;
    assert!(
        reference.status.success(),
        "OpenJDK agent: {}",
        String::from_utf8_lossy(&reference.stderr)
    );
    let reference_report = std::fs::read_to_string(reference_marker)?;
    assert!(
        reference_report
            .lines()
            .any(|line| line == "LIVE services=0"),
        "{reference_report}"
    );

    let agent_spec = JvmtiAgentSpec::from_agentpath(
        PathBuf::from(&so_path),
        Some(marker_path.to_string_lossy().into_owned()),
    );
    let config = ConfigurationBuilder::new()
        .java_version(DEFAULT_JAVA_VERSION)
        .add_native_agent(agent_spec)
        .interpreted(true)
        .build()?;
    let vm = VM::new(config).await?;
    // Verify Agent_OnLoad already ran and set our system property.
    let prop = vm
        .jvmti_env()
        .get_system_property("ristretto.native.test")
        .map_err(|e| InternalError(format!("get_system_property: {e}")))?;
    assert_eq!(prop, "ok-from-c");

    // Shut down daemon threads and drop the VM so Agent_OnUnload runs cleanly.
    vm.wait_for_non_daemon_threads().await?;
    drop(vm);

    let report = std::fs::read_to_string(&marker_path)?;
    let error_names = |text: &str| -> Vec<String> {
        text.lines()
            .filter_map(|line| line.strip_prefix("ERROR_NAME ").map(str::to_owned))
            .collect()
    };
    let expected = error_names(&reference_report);
    assert!(expected.iter().any(|name| name == "0 JVMTI_ERROR_NONE"));
    assert_eq!(error_names(&report), expected);
    assert!(
        report.lines().any(|line| line == "LIVE services=0"),
        "{report}"
    );
    assert!(
        report.contains("ONLOAD rc=0 errs=0,0,0,0,0,0,0,0"),
        "unexpected ONLOAD report:\n{report}"
    );
    assert!(
        report.contains("phase=1"),
        "expected OnLoad phase (1) in report:\n{report}"
    );
    assert!(
        report.contains("prop=ok-from-c"),
        "expected property roundtrip in report:\n{report}"
    );
    assert!(
        report.contains("UNLOADED"),
        "expected Agent_OnUnload marker in report:\n{report}"
    );
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "end-to-end ristretto_jdb library session verification against live ristretto_vm JDWP"
)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ristretto_jdb_library_against_ristretto_vm() -> Result<()> {
    use ristretto_jdb::{
        DebugSession, JdwpClient, RequestStatus, SocketTransport, StepDepth, StepSize, TaggedValue,
        WatchKind,
    };

    let jdk_home = jdk_home().await?;
    let temp = tempfile::tempdir()?;
    compile_java(
        &jdk_home,
        temp.path(),
        "NoDebugInfo.java",
        "public class NoDebugInfo { public static int twice(int i) { return i * 2; } }",
        "-g:none",
    )?;
    let source = r#"
public class RistrettoJdbTarget {
    public static native void debuggerNative();
    public static long forcedResult;
    public static boolean reachedReturn;
    public static long debuggerReturn() {
        reachedReturn = true;
        return -1L;
    }
    public static int staticCounter = 10;
    public static int finalSum = 0;
    public static int finalCounter = 0;
    public static int finalScore0 = 0;
    public static boolean flag;
    public static byte octet;
    public static char letter;
    public static short small;
    public static int whole;
    public static long wide;
    public static float single;
    public static double precise;
    public static Object message;

    public static int twice(int value) { return value * 2; }

    public static String describeFields() {
        return flag + ":" + octet + ":" + (int) letter + ":" + small + ":" + whole
                + ":" + wide + ":" + single + ":" + precise + ":" + message;
    }
    public static final Object[] arrayKinds = {
        new boolean[0], new byte[0], new char[0], new short[0], new int[0],
        new long[0], new float[0], new double[0], new String[0]
    };

    public int counter = 1;
    public String label = "initial";
    public int[] scores = new int[] { 10, 20, 30 };

    public interface Calculation {
        int apply(long value, double factor);
        static long multiply(long x, int y) { return x * y; }
    }
    public static final long FACTOR = Calculation.multiply(2L, 3);
    public RistrettoJdbTarget() { }
    public RistrettoJdbTarget(int value) {
        if (value < 0) throw new IllegalArgumentException("negative counter");
        counter = value;
    }

    public int compute(int x, int y) {
        int base = x + y;
        return base * 2 + 3;
    }

    public int helper(int n) {
        int doubled = n * 2;
        return doubled + 5;
    }

    public synchronized void runWork(int a, int b) {
        int sum = a + b;
        int stepped = helper(sum); // LINE_BREAKPOINT
        this.counter = stepped;
        try {
            throw new IllegalArgumentException("boom");
        } catch (IllegalArgumentException e) {
            // caught
        }
        finalSum = sum;
        finalCounter = this.counter;
        finalScore0 = this.scores[0];
    }

    public static void main(String[] args) throws ClassNotFoundException {
        Class.forName("NoDebugInfo");
        forcedResult = debuggerReturn();
        RistrettoJdbTarget t = new RistrettoJdbTarget();
        t.runWork(5, 8);
    }
}
"#;
    compile_java_with_debug_info(&jdk_home, temp.path(), "RistrettoJdbTarget.java", source)?;
    let bp_line = source
        .lines()
        .enumerate()
        .find(|(_, line)| line.contains("LINE_BREAKPOINT"))
        .map(|(idx, _)| i32::try_from(idx + 1).expect("line fits i32"))
        .expect("LINE_BREAKPOINT marker");

    let mut reference = ristretto_jdb::LaunchConfig::new("RistrettoJdbTarget");
    reference.java_bin = Some(ristretto_test_util::jdk::tool_path(&jdk_home, "java"));
    reference.vm_options = vec!["-cp".into(), temp.path().to_string_lossy().into_owned()];
    let (transport, mut process) = ristretto_jdb::LaunchingConnector::launch(&reference)
        .map_err(|error| InternalError(error.to_string()))?;
    let check = (|| -> ristretto_jdb::Result<()> {
        let client = JdwpClient::connect(Box::new(transport))?;
        let mut session = DebugSession::new(client);
        session.wait_for_stop(Some(Duration::from_secs(15)))?;
        session.set_breakpoint_at_line("RistrettoJdbTarget", bp_line)?;
        debugger_metadata::force_return_before_method_body(&mut session)?;
        session.cont()?;
        session.wait_for_stop(Some(Duration::from_secs(15)))?;
        debugger_metadata::check_metadata(session.client())?;
        debugger_metadata::check_array_updates(session.client())?;
        debugger_metadata::check_suspended_invocations(&mut session)?;
        debugger_metadata::check_expressions(&mut session)?;
        session.client().vm_dispose()
    })();
    if check.is_err() {
        let _ = process.kill();
    }
    let (status, _, stderr) = process
        .wait_with_output()
        .map_err(|error| InternalError(error.to_string()))?;
    check.map_err(|error| InternalError(error.to_string()))?;
    assert!(
        status.success(),
        "OpenJDK debuggee: {}",
        String::from_utf8_lossy(&stderr)
    );

    let jdwp_opts =
        JdwpOptions::parse("transport=dt_socket,server=y,suspend=y,address=127.0.0.1:0,quiet=y")?;
    let config = ConfigurationBuilder::new()
        .java_version(DEFAULT_JAVA_VERSION)
        .class_path(ClassPath::from(&[temp.path()]))
        .main_class("RistrettoJdbTarget")
        .jdwp(jdwp_opts)
        .build()?;
    let vm = VM::new(config).await?;
    let addr = vm
        .jdwp_address()
        .ok_or_else(|| InternalError("missing jdwp_address".to_owned()))?;

    let vm_main = vm.clone();
    let main_task = tokio::spawn(async move {
        vm_main.invoke_main(&[] as &[&str]).await?;
        vm_main.wait_for_non_daemon_threads().await
    });

    let src_dir = temp.path().to_path_buf();
    let addr_str = addr.to_string();
    let jdb_result = tokio::task::spawn_blocking(move || -> ristretto_jdb::Result<()> {
        let transport = SocketTransport::attach(&addr_str)?;
        let client = JdwpClient::connect(Box::new(transport))?;

        let version = client.vm_version()?;
        assert!(version.vm_name.contains("Ristretto"));
        assert!(client.vm_capabilities()?.can_watch_field_modification);
        assert!(client.vm_capabilities_new()?.can_redefine_classes);
        assert_ne!(client.vm_all_classes_with_generic()?.len(), 0);
        assert_ne!(client.vm_all_threads()?.len(), 0);
        assert_ne!(client.vm_top_level_thread_groups()?.len(), 0);
        assert_ne!(client.vm_all_modules()?.len(), 0);

        let mut session = DebugSession::new(client);
        session.set_source_paths(vec![src_dir]);

        // Wait for VMStart (suspended).
        let start = session.wait_for_stop(Some(Duration::from_secs(15)))?;
        assert!(!start.vm_exited);

        // Set deferred line breakpoint (before RistrettoJdbTarget is loaded).
        let status = session.set_breakpoint_at_line("RistrettoJdbTarget", bp_line)?;
        assert_eq!(status, RequestStatus::Deferred);
        debugger_metadata::force_return_before_method_body(&mut session)?;

        // Resume and wait for breakpoint hit.
        session.cont()?;
        let hit = session.wait_for_stop(Some(Duration::from_secs(15)))?;
        assert!(
            hit.messages
                .iter()
                .any(|m| m.contains("Breakpoint hit") && m.contains("RistrettoJdbTarget")),
            "expected breakpoint hit, got: {:?}",
            hit.messages
        );

        debugger_metadata::check_metadata(session.client())?;
        debugger_metadata::check_array_updates(session.client())?;
        debugger_metadata::check_suspended_invocations(&mut session)?;
        debugger_metadata::check_expressions(&mut session)?;

        // Inspect locals, source listing, eval, dump, InvokeMethod, and mutation.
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
        assert_eq!(session.eval("this.scores.length")?, TaggedValue::Int(3));
        assert_eq!(session.eval("this.scores[1]")?, TaggedValue::Int(20));
        assert_eq!(
            session.eval("RistrettoJdbTarget.staticCounter")?,
            TaggedValue::Int(10)
        );
        assert_eq!(session.eval("this.compute(4, 5)")?, TaggedValue::Int(21));
        assert_eq!(session.eval("Math.max(7, 42)")?, TaggedValue::Int(42));
        let concat = session.eval("\"val=\" + this.label")?;
        assert_eq!(session.format_value(&concat), "\"val=initial\"");

        let this_val = session.eval("this")?;
        let dumped = session.dump_value(&this_val)?;
        assert!(dumped.contains("label: \"initial\""), "dump:\n{dumped}");

        session.set_expression("sum = 50")?;
        assert_eq!(session.eval("sum")?, TaggedValue::Int(50));
        session.set_expression("this.scores[0] = 555")?;
        assert_eq!(session.eval("this.scores[0]")?, TaggedValue::Int(555));

        // Step into helper(), verify arg n==50, step out, step over.
        session.step(StepSize::Line, StepDepth::Into)?;
        let step_in = session.wait_for_stop(Some(Duration::from_secs(15)))?;
        assert!(
            step_in
                .messages
                .iter()
                .any(|m| m.contains("RistrettoJdbTarget.helper()")),
            "expected step into helper(), got: {:?}",
            step_in.messages
        );
        assert_eq!(session.eval("n")?, TaggedValue::Int(50));

        session.step(StepSize::Line, StepDepth::Out)?;
        let step_out = session.wait_for_stop(Some(Duration::from_secs(15)))?;
        assert!(
            step_out
                .messages
                .iter()
                .any(|m| m.contains("RistrettoJdbTarget.runWork()")),
            "expected step out to runWork(), got: {:?}",
            step_out.messages
        );

        // Set field modification watchpoint on counter and catch IllegalArgumentException.
        assert_eq!(
            session.set_watchpoint("RistrettoJdbTarget", "counter", WatchKind::Modification)?,
            RequestStatus::Active
        );
        let _ = session.catch_exception("java.lang.IllegalArgumentException", true, true)?;

        session.cont()?;
        let wp_hit = session.wait_for_stop(Some(Duration::from_secs(15)))?;
        assert!(
            wp_hit
                .messages
                .iter()
                .any(|m| m.contains("RistrettoJdbTarget.counter") && m.contains("105")),
            "expected modification watchpoint counter=105, got: {:?}",
            wp_hit.messages
        );

        session.cont()?;
        let ex_hit = session.wait_for_stop(Some(Duration::from_secs(15)))?;
        assert!(
            ex_hit
                .messages
                .iter()
                .any(|m| m.contains("IllegalArgumentException")),
            "expected IllegalArgumentException event, got: {:?}",
            ex_hit.messages
        );

        // Resume to VM exit.
        session.cont()?;
        let death = session.wait_for_stop(Some(Duration::from_secs(15)))?;
        assert!(
            death.vm_exited,
            "expected VM exit, got: {:?}",
            death.messages
        );
        Ok(())
    })
    .await
    .map_err(|e| InternalError(format!("jdb task join: {e}")))?;
    jdb_result.map_err(|e| InternalError(format!("ristretto_jdb session failed: {e}")))?;

    main_task
        .await
        .map_err(|e| InternalError(format!("main task join: {e}")))??;

    // Verify the live mutations persisted into the debuggee's execution!
    let cls = vm.class("RistrettoJdbTarget").await?;
    assert_eq!(cls.static_value("finalSum")?.as_i32()?, 50);
    assert_eq!(cls.static_value("finalCounter")?.as_i32()?, 105);
    assert_eq!(cls.static_value("finalScore0")?.as_i32()?, 555);
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "end-to-end ristretto_jdb CLI verification against live ristretto_vm JDWP"
)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ristretto_jdb_cli_against_ristretto_vm() -> Result<()> {
    let jdk_home = jdk_home().await?;
    let temp = tempfile::tempdir()?;
    let source = "
public class RistrettoJdbCliTarget {
    public static int finalValue = 0;
    public int factor = 3;

    public int triple(int v) {
        return v * factor;
    }

    public void execute(int x) {
        int acc = x + 4;
        int res = triple(acc); // CLI_BP
        finalValue = res;
    }

    public static void main(String[] args) {
        new RistrettoJdbCliTarget().execute(6);
    }
}
";
    compile_java_with_debug_info(&jdk_home, temp.path(), "RistrettoJdbCliTarget.java", source)?;
    let bp_line = source
        .lines()
        .enumerate()
        .find(|(_, line)| line.contains("CLI_BP"))
        .map(|(idx, _)| idx + 1)
        .expect("CLI_BP marker");

    let jdwp_opts =
        JdwpOptions::parse("transport=dt_socket,server=y,suspend=y,address=127.0.0.1:0,quiet=y")?;
    let config = ConfigurationBuilder::new()
        .java_version(DEFAULT_JAVA_VERSION)
        .class_path(ClassPath::from(&[temp.path()]))
        .main_class("RistrettoJdbCliTarget")
        .jdwp(jdwp_opts)
        .build()?;
    let vm = VM::new(config).await?;
    let addr = vm
        .jdwp_address()
        .ok_or_else(|| InternalError("missing jdwp_address".to_owned()))?;

    let vm_main = vm.clone();
    let main_task = tokio::spawn(async move {
        vm_main.invoke_main(&[] as &[&str]).await?;
        vm_main.wait_for_non_daemon_threads().await
    });

    let script = format!(
        "stop at RistrettoJdbCliTarget:{bp_line}\n\
         cont\n\
         where\n\
         locals\n\
         list\n\
         print acc\n\
         dump this\n\
         set acc = 20\n\
         eval this.triple(acc)\n\
         threads\n\
         classes\n\
         methods RistrettoJdbCliTarget\n\
         fields RistrettoJdbCliTarget\n\
         next\n\
         cont\n"
    );
    let args = vec![
        "-attach".to_owned(),
        addr.to_string(),
        "-sourcepath".to_owned(),
        temp.path().to_string_lossy().into_owned(),
    ];

    let (code, stdout, stderr) = tokio::task::spawn_blocking(move || {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let cursor = std::io::Cursor::new(script.into_bytes());
        let code = ristretto_jdb::cli::run(&args, cursor, &mut out, &mut err);
        (
            code,
            String::from_utf8_lossy(&out).into_owned(),
            String::from_utf8_lossy(&err).into_owned(),
        )
    })
    .await
    .map_err(|e| InternalError(format!("cli task join: {e}")))?;

    main_task
        .await
        .map_err(|e| InternalError(format!("main task join: {e}")))??;

    assert_eq!(
        code, 0,
        "jdb CLI failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(stdout.contains("Breakpoint hit:"), "stdout:\n{stdout}");
    assert!(stdout.contains("acc = 10"), "stdout:\n{stdout}");
    assert!(stdout.contains("CLI_BP"), "stdout:\n{stdout}");
    assert!(stdout.contains("factor: 3"), "stdout:\n{stdout}");
    assert!(
        stdout.contains("this.triple(acc) = 60"),
        "stdout:\n{stdout}"
    );
    assert!(
        stdout.contains("RistrettoJdbCliTarget"),
        "stdout:\n{stdout}"
    );
    assert!(
        stdout.contains("The application exited"),
        "stdout:\n{stdout}"
    );

    let cls = vm.class("RistrettoJdbCliTarget").await?;
    assert_eq!(cls.static_value("finalValue")?.as_i32()?, 60);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ristretto_jdb_listen_reverse_connect_from_ristretto_vm() -> Result<()> {
    use ristretto_jdb::{DebugSession, JdwpClient, RequestStatus, SocketListener, TaggedValue};

    let jdk_home = jdk_home().await?;
    let temp = tempfile::tempdir()?;
    let source = "
public class ReverseTarget {
    public static int answer = 0;

    public static void main(String[] args) {
        int v = 21;
        answer = v * 2; // REV_BP
    }
}
";
    compile_java_with_debug_info(&jdk_home, temp.path(), "ReverseTarget.java", source)?;
    let bp_line = source
        .lines()
        .enumerate()
        .find(|(_, line)| line.contains("REV_BP"))
        .map(|(idx, _)| i32::try_from(idx + 1).expect("line fits i32"))
        .expect("REV_BP marker");

    let listener = SocketListener::bind("127.0.0.1:0")
        .map_err(|e| InternalError(format!("bind listener: {e}")))?;
    let listen_addr = listener
        .local_addr()
        .map_err(|e| InternalError(format!("local_addr: {e}")))?;

    let debugger_task = tokio::task::spawn_blocking(move || -> ristretto_jdb::Result<()> {
        let transport = listener.accept()?;
        let client = JdwpClient::connect(Box::new(transport))?;
        let mut session = DebugSession::new(client);
        let _start = session.wait_for_stop(Some(Duration::from_secs(15)))?;
        assert_eq!(
            session.set_breakpoint_at_line("ReverseTarget", bp_line)?,
            RequestStatus::Deferred
        );
        session.cont()?;
        let hit = session.wait_for_stop(Some(Duration::from_secs(15)))?;
        assert!(
            hit.messages.iter().any(|m| m.contains("Breakpoint hit")),
            "expected breakpoint hit: {:?}",
            hit.messages
        );
        assert_eq!(session.eval("v")?, TaggedValue::Int(21));
        session.set_expression("v = 50")?;
        session.cont()?;
        let death = session.wait_for_stop(Some(Duration::from_secs(15)))?;
        assert!(death.vm_exited);
        Ok(())
    });

    let jdwp_opts = JdwpOptions::parse(&format!(
        "transport=dt_socket,server=n,suspend=y,address={listen_addr},quiet=y"
    ))?;
    let config = ConfigurationBuilder::new()
        .java_version(DEFAULT_JAVA_VERSION)
        .class_path(ClassPath::from(&[temp.path()]))
        .main_class("ReverseTarget")
        .jdwp(jdwp_opts)
        .build()?;
    let vm = VM::new(config).await?;
    vm.invoke_main(&[] as &[&str]).await?;
    vm.wait_for_non_daemon_threads().await?;

    debugger_task
        .await
        .map_err(|e| InternalError(format!("debugger task join: {e}")))?
        .map_err(|e| InternalError(format!("reverse-connect session failed: {e}")))?;

    let cls = vm.class("ReverseTarget").await?;
    assert_eq!(cls.static_value("answer")?.as_i32()?, 100);
    Ok(())
}
