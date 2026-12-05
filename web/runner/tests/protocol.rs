#![cfg(not(target_family = "wasm"))]
#![expect(
    clippy::panic_in_result_fn,
    reason = "integration tests assert observable process behavior"
)]

use serde_json::{Value, json};
use std::error::Error;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

struct Response {
    code: Option<i32>,
    events: Vec<Value>,
}

fn invoke(workspace: &Path, java_home: &Path) -> Result<Response, Box<dyn Error>> {
    let output = Command::new(env!("CARGO_BIN_EXE_ristretto_playground"))
        .env("RISTRETTO_PLAYGROUND_JAVA_HOME", java_home)
        .env("RISTRETTO_PLAYGROUND_WORKSPACE", workspace)
        .output()?;
    assert!(
        output.stderr.is_empty(),
        "runner wrote outside the JSON protocol: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let events = String::from_utf8(output.stdout)?
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<Vec<Value>, _>>()?;
    assert!(!events.is_empty(), "runner emitted no events");
    Ok(Response {
        code: output.status.code(),
        events,
    })
}

fn output(events: &[Value], stream: &str) -> Result<String, Box<dyn Error>> {
    let mut bytes = Vec::new();
    for event in events {
        if event["type"] == "output" && event["stream"] == stream {
            bytes.extend(serde_json::from_value::<Vec<u8>>(event["bytes"].clone())?);
        }
    }
    Ok(String::from_utf8(bytes)?)
}

fn request(
    workspace: &Path,
    java_home: &Path,
    version: u16,
    action: &str,
    source: &str,
) -> Result<Response, Box<dyn Error>> {
    fs::write(
        workspace.join("request.json"),
        serde_json::to_vec(&json!({
            "id": 42,
            "action": action,
            "javaVersion": version,
            "className": "example.Main",
            "source": source,
        }))?,
    )?;
    invoke(workspace, java_home)
}

fn request_errors(workspace: &Path, java_home: &Path) -> Result<(), Box<dyn Error>> {
    // Missing and malformed requests must still produce a usable protocol error.
    for malformed in [None, Some("{")] {
        if let Some(text) = malformed {
            fs::write(workspace.join("request.json"), text)?;
        }
        let response = invoke(workspace, java_home)?;
        assert_eq!(Some(0), response.code);
        assert_eq!(1, response.events.len());
        let event = response.events.first().ok_or("missing request error")?;
        assert_eq!(0, event["id"]);
        assert_eq!("error", event["type"]);
    }

    let response = request(workspace, java_home, 9, "compile", "")?;
    assert_eq!(1, response.events.len());
    let event = response.events.first().ok_or("missing version error")?;
    assert_eq!(42, event["id"]);
    assert_eq!("Unsupported Java version", event["message"]);
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn uncaught_exceptions_are_reported_once_and_remain_failures() -> Result<(), Box<dyn Error>> {
    let (java_home, _, _) = ristretto_classloader::runtime::default_class_loader().await?;
    let directory = tempfile::tempdir()?;
    for (body, diagnostic) in [
        (
            "throw new RuntimeException(\"x\");",
            "Exception in thread \"main\" java.lang.RuntimeException: x\n\tat example.Main.main(Main.java:4)\n",
        ),
        (
            "Thread.currentThread().setName(\"renamed\"); throw new RuntimeException(\"x\");",
            "Exception in thread \"renamed\" java.lang.RuntimeException: x\n\tat example.Main.main(Main.java:4)\n",
        ),
        (
            "Thread.currentThread().setUncaughtExceptionHandler((thread, error) -> System.err.println(\"handled: \" + error.getMessage())); throw new RuntimeException(\"x\");",
            "handled: x\n",
        ),
    ] {
        let source = format!(
            "package example;\npublic class Main {{\n    public static void main(String[] args) {{\n        {body}\n    }}\n}}"
        );
        let response = request(directory.path(), &java_home, 25, "run", &source)?;
        assert_eq!(Some(0), response.code);
        // Java uses platform-specific line endings when printing exception reports.
        assert_eq!(
            diagnostic,
            output(&response.events, "stderr")?.replace("\r\n", "\n")
        );
        assert_eq!("", output(&response.events, "stdout")?);
        let error_count = response
            .events
            .iter()
            .filter(|event| event["type"] == "error")
            .count();
        assert_eq!(1, error_count);
        let result = response.events.last().ok_or("missing error")?;
        assert_eq!("error", result["type"]);
        assert_eq!(42, result["id"]);
        assert_eq!(true, result["reported"]);
        assert!(!response.events.iter().any(|event| event["type"] == "done"));
    }

    // Reporting failures and VM errors still need a visible protocol diagnostic.
    for source in [
        "package example; public class Main { public static void main(String[] args) { Thread.currentThread().setUncaughtExceptionHandler((thread, error) -> { throw new IllegalStateException(\"handler failed\"); }); throw new RuntimeException(\"x\"); } }",
        "package example; public class Main {}",
    ] {
        let response = request(directory.path(), &java_home, 25, "run", source)?;
        let result = response.events.last().ok_or("missing error")?;
        assert_eq!("error", result["type"]);
        assert_ne!(Some(true), result["reported"].as_bool());
        assert_ne!(result["message"].as_str().ok_or("missing message")?, "");
    }
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn runner_protocol_covers_requests_compilation_execution_and_limits()
-> Result<(), Box<dyn Error>> {
    let (java_home, _, _) = ristretto_classloader::runtime::default_class_loader().await?;
    let directory = tempfile::tempdir()?;
    let workspace = directory.path();
    request_errors(workspace, &java_home)?;

    let source = r#"package example;
public class Main {
    static class Nested {}
    public static void main(String[] args) throws Exception {
        System.out.print("☕😀 args=" + args.length + " stdin=" + System.in.read());
        System.err.print("diagnostic");
        System.out.flush();
    }
}"#;
    for action in ["compile", "run"] {
        let response = request(workspace, &java_home, 25, action, source)?;
        assert_eq!(Some(0), response.code);
        assert!(response.events.iter().all(|event| event["id"] == 42));
        assert_eq!(
            "compiling",
            response.events.first().ok_or("missing compilation phase")?["phase"]
        );
        assert!(
            response
                .events
                .iter()
                .any(|event| { event["type"] == "compiled" && event["classes"] == 2 })
        );
        assert_eq!(
            "done",
            response.events.last().ok_or("missing result")?["type"]
        );
        if action == "run" {
            assert!(
                response
                    .events
                    .iter()
                    .any(|event| event["phase"] == "running")
            );
            assert_eq!("☕😀 args=0 stdin=-1", output(&response.events, "stdout")?);
            assert_eq!("diagnostic", output(&response.events, "stderr")?);
        } else {
            assert_eq!(3, response.events.len());
        }
    }

    // These paths previously risked formatting a throwable after its VM heap was dropped.
    for (source, diagnostic) in [
        (
            "package example; public class Main { invalid Java; }",
            "Main.java:1:",
        ),
        (
            "package example; public class Main { public static void main(String[] args) { throw new RuntimeException(\"boom\"); } }",
            "example.Main.main(Main.java:1)",
        ),
        (
            "package example; public class Main { static class Broken { static int value = fail(); static int fail() { throw new IllegalStateException(\"initialization cause\"); } } public static void main(String[] args) { System.out.println(Broken.value); } }",
            "Caused by: java.lang.IllegalStateException: initialization cause",
        ),
        (
            "package example; public class Main { static class Broken { static int value = fail(); static int fail() { throw new AssertionError(\"original error\"); } } public static void main(String[] args) { System.out.println(Broken.value); } }",
            "java.lang.AssertionError: original error",
        ),
    ] {
        let response = request(workspace, &java_home, 25, "run", source)?;
        assert_eq!(Some(0), response.code);
        let result = response.events.last().ok_or("missing error")?;
        assert_eq!("error", result["type"]);
        assert_ne!(result["message"].as_str().ok_or("missing message")?, "");
        assert!(output(&response.events, "stderr")?.contains(diagnostic));
    }

    let response = request(
        workspace,
        &java_home,
        25,
        "run",
        "package example; public class Main { public static void main(String[] args) { System.out.print(\"x\".repeat(1048577)); } }",
    )?;
    assert_eq!(Some(1), response.code);
    let result = response.events.last().ok_or("missing limit error")?;
    assert_eq!("error", result["type"]);
    assert_eq!(
        "Output exceeded 1 MiB; execution stopped.",
        result["message"]
    );
    assert!(output(&response.events, "stdout")?.len() <= 1024 * 1024);
    Ok(())
}

fn run_interactive(
    workspace: &Path,
    java_home: &Path,
    requests: &[Value],
) -> Result<Vec<Value>, Box<dyn Error>> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_ristretto_playground"))
        .arg("--interactive")
        .env("RISTRETTO_PLAYGROUND_JAVA_HOME", java_home)
        .env("RISTRETTO_PLAYGROUND_WORKSPACE", workspace)
        .env(
            "RISTRETTO_PLAYGROUND_LANGUAGES",
            workspace.join("languages"),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    {
        let mut stdin = child.stdin.take().ok_or("missing child stdin")?;
        for req in requests {
            serde_json::to_writer(&mut stdin, req)?;
            stdin.write_all(b"\n")?;
        }
        stdin.flush()?;
    }
    let child_output = child.wait_with_output()?;
    assert!(
        child_output.stderr.is_empty(),
        "runner wrote outside the JSON protocol: {}",
        String::from_utf8_lossy(&child_output.stderr)
    );
    assert_eq!(Some(0), child_output.status.code());
    Ok(String::from_utf8(child_output.stdout)?
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<Vec<Value>, _>>()?)
}

#[tokio::test(flavor = "current_thread")]
async fn script_protocol_dispatches_check_and_run_to_the_selected_bridge()
-> Result<(), Box<dyn Error>> {
    let (jdk, _, _) = ristretto_classloader::runtime::default_class_loader().await?;
    let directory = tempfile::tempdir()?;
    let workspace = directory.path();
    fs::create_dir_all(workspace.join("languages"))?;
    let request = |id, action, version, scala| {
        json!({
            "id": id, "action": action, "javaVersion": version, "className": "Main",
            "language": "scala", "scalaVersion": scala, "source": "source from editor"
        })
    };
    let invalid = [
        (
            request(1, "run", 21, "3"),
            "Scripts require the bundled Java 25 runtime",
        ),
        (
            request(2, "compile", 25, "3"),
            "Scripts support Check and Run",
        ),
        (request(3, "run", 25, "2.12"), "Unsupported Scala version"),
        (request(4, "run", 25, "3"), "Missing script runtime assets"),
    ];
    let requests = invalid
        .iter()
        .map(|(req, _)| req.clone())
        .collect::<Vec<_>>();
    let events = run_interactive(workspace, &jdk, &requests)?;
    assert_eq!(events.len(), invalid.len());
    for (event, (req, message)) in events.iter().zip(invalid) {
        assert_eq!(event.get("id"), req.get("id"));
        assert_eq!(event["type"], "error");
        assert_eq!(event["message"], message);
    }

    // The bridge records the method, source, and Scala version chosen by the runner.
    fs::write(
        workspace.join("ScalaScript.java"),
        r#"
        public class ScalaScript {
            public static void check(String source) { System.out.print("check:" + source); }
            public static void run(String source) {
                System.out.print(System.getProperty("ristretto.scala.version") + ":" + source);
            }
        }
    "#,
    )?;
    for (tool, args) in [
        ("javac", &["ScalaScript.java"][..]),
        (
            "jar",
            &["cf", "languages/bridge.jar", "ScalaScript.class"][..],
        ),
    ] {
        let output = Command::new(ristretto_test_util::jdk::tool_path(&jdk, tool))
            .current_dir(workspace)
            .args(args)
            .output()?;
        assert!(
            output.status.success(),
            "{tool}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let events = run_interactive(
        workspace,
        &jdk,
        &[request(5, "check", 25, "3"), request(6, "run", 25, "2.13")],
    )?;
    for (id, phase, stdout, checked) in [
        (5, "checking", "check:source from editor", true),
        (6, "running", "2.13:source from editor", false),
    ] {
        let matching: Vec<_> = events
            .iter()
            .filter(|event| event["id"] == id)
            .cloned()
            .collect();
        let first = matching.first().ok_or("missing phase")?;
        assert_eq!(first["type"], "phase");
        assert_eq!(first["phase"], phase);
        assert_eq!(output(&matching, "stdout")?, stdout);
        assert_eq!(
            matching.iter().any(|event| event["type"] == "checked"),
            checked
        );
        assert_eq!(matching.last().ok_or("missing completion")?["type"], "done");
    }
    assert!(workspace.join("classes").is_dir());
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn multi_file_bytecode_and_warm_compiler_reuse() -> Result<(), Box<dyn Error>> {
    let (java_home, _, _) = ristretto_classloader::runtime::default_class_loader().await?;
    let directory = tempfile::tempdir()?;
    let requests = [
        // 1. Intentional syntax error to verify warm compiler recovers for subsequent requests.
        json!({
            "id": 1,
            "action": "compile",
            "javaVersion": 25,
            "className": "Main",
            "source": "public class Main { broken; }",
        }),
        // 2. Multi-file compilation with bytecode disassembly enabled.
        json!({
            "id": 2,
            "action": "run",
            "javaVersion": 25,
            "className": "example.Main",
            "source": "",
            "includeBytecode": true,
            "files": [
                {
                    "className": "example.Main",
                    "source": "package example;\npublic class Main {\n    public static void main(String[] args) {\n        System.out.print(Greeter.greet(\"Ristretto\"));\n    }\n}\n",
                },
                {
                    "className": "example.Greeter",
                    "source": "package example;\npublic class Greeter {\n    public static String greet(String name) {\n        return \"Hello, \" + name + \"!\";\n    }\n}\n",
                }
            ],
        }),
        // 3. Follow-up compile on the same warm compiler session with modified source.
        json!({
            "id": 3,
            "action": "run",
            "javaVersion": 25,
            "className": "Main",
            "source": "public class Main { public static void main(String[] args) { System.out.print(\"warm-ok\"); } }",
            "includeBytecode": true,
        }),
    ];

    let events = run_interactive(directory.path(), &java_home, &requests)?;
    let for_id = |id: u64| {
        events
            .iter()
            .filter(|event| event["id"] == id)
            .cloned()
            .collect::<Vec<_>>()
    };

    let first = for_id(1);
    assert_eq!(
        "error",
        first.last().ok_or("missing first terminal")?["type"]
    );
    assert!(output(&first, "stderr")?.contains("Main.java:1:"));

    let second = for_id(2);
    assert_eq!(
        "done",
        second.last().ok_or("missing second terminal")?["type"]
    );
    assert_eq!("Hello, Ristretto!", output(&second, "stdout")?);
    let bytecode = second
        .iter()
        .find(|event| event["type"] == "bytecode")
        .ok_or("missing bytecode event")?;
    let classes = bytecode["classes"]
        .as_array()
        .ok_or("bytecode classes not array")?;
    assert_eq!(2, classes.len());
    let names = classes
        .iter()
        .filter_map(|entry| entry["name"].as_str())
        .collect::<Vec<_>>();
    assert!(names.contains(&"example.Main"));
    assert!(names.contains(&"example.Greeter"));
    for entry in classes {
        assert!(entry["size"].as_u64().unwrap_or(0) > 0);
        let disassembly = entry["disassembly"].as_str().ok_or("missing disassembly")?;
        assert!(disassembly.contains("Classfile example/"));
        assert!(disassembly.contains("SHA-256 checksum "));
        assert!(disassembly.contains("Compiled from \""));
        assert!(disassembly.contains("Constant pool:"));
        assert!(disassembly.contains("major version:"));
        assert!(disassembly.contains("args_size="));
        assert!(disassembly.contains("LineNumberTable:"));
        assert!(disassembly.contains("LocalVariableTable:"));
    }

    let third = for_id(3);
    assert_eq!(
        "done",
        third.last().ok_or("missing third terminal")?["type"]
    );
    assert_eq!("warm-ok", output(&third, "stdout")?);
    assert!(third.iter().any(|event| event["type"] == "bytecode"));
    Ok(())
}

fn decode_base64(input: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    let val = |byte: u8| -> Result<u8, Box<dyn Error>> {
        match byte {
            b'A'..=b'Z' => Ok(byte - b'A'),
            b'a'..=b'z' => Ok(byte - b'a' + 26),
            b'0'..=b'9' => Ok(byte - b'0' + 52),
            b'+' => Ok(62),
            b'/' => Ok(63),
            _ => Err(format!("invalid base64 byte: {byte}").into()),
        }
    };
    let bytes = input.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        return Err("invalid base64 length".into());
    }
    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    for &[c0, c1, c2, c3] in bytes.as_chunks::<4>().0 {
        let a = val(c0)?;
        let b = val(c1)?;
        out.push((a << 2) | (b >> 4));
        if c2 != b'=' {
            let c = val(c2)?;
            out.push((b << 4) | (c >> 2));
            if c3 != b'=' {
                let d = val(c3)?;
                out.push((c << 6) | d);
            }
        }
    }
    Ok(out)
}

#[tokio::test(flavor = "current_thread")]
async fn compile_with_include_jar_emits_valid_runnable_jar() -> Result<(), Box<dyn Error>> {
    let (java_home, _, _) = ristretto_classloader::runtime::default_class_loader().await?;
    let directory = tempfile::tempdir()?;
    let requests = [json!({
        "id": 9,
        "action": "compile",
        "javaVersion": 25,
        "className": "example.Main",
        "source": "package example;\npublic class Main {\n    public static void main(String[] args) {\n        System.out.println(\"jar-ok\");\n    }\n}\n",
        "includeJar": true,
    })];

    let events = run_interactive(directory.path(), &java_home, &requests)?;
    assert_eq!("done", events.last().ok_or("missing done event")?["type"]);
    let jar_event = events
        .iter()
        .find(|event| event["type"] == "jar")
        .ok_or("missing jar event")?;
    assert_eq!("Main.jar", jar_event["filename"]);
    let size = usize::try_from(jar_event["size"].as_u64().ok_or("missing jar size")?)?;
    assert!(size > 0);
    let entries = jar_event["entries"]
        .as_array()
        .ok_or("jar entries not array")?
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>();
    assert!(entries.contains(&"META-INF/MANIFEST.MF"));
    assert!(entries.contains(&"example/Main.class"));

    let b64 = jar_event["base64"].as_str().ok_or("missing jar base64")?;
    let jar_bytes = decode_base64(b64)?;
    assert_eq!(size, jar_bytes.len());

    let listed = ristretto_jar::list_jar_bytes(&jar_bytes)?;
    assert!(listed.iter().any(|e| e.name == "example/Main.class"));
    let report = ristretto_jar::validate_jar_bytes(&jar_bytes)?;
    assert!(
        report.is_valid(),
        "unexpected jar issues: {:?}",
        report.issues
    );
    let desc = ristretto_jar::describe_module_bytes(&jar_bytes, None, Some("Main.jar"), None)?;
    assert_eq!(desc.main_class.as_deref(), Some("example.Main"));
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn compile_with_include_dependencies_emits_jdeps_event() -> Result<(), Box<dyn Error>> {
    let (java_home, _, _) = ristretto_classloader::runtime::default_class_loader().await?;
    let directory = tempfile::tempdir()?;
    let requests = [
        json!({
            "id": 10,
            "action": "compile",
            "javaVersion": 25,
            "className": "example.Main",
            "source": "",
            "includeDependencies": true,
            "files": [
                {
                    "className": "example.Main",
                    "source": "package example;\nimport java.util.logging.Logger;\npublic class Main {\n    public static Logger log() { return Logger.getLogger(\"demo\"); }\n    public static void main(String[] args) { Helper.run(); }\n}\n",
                },
                {
                    "className": "example.Helper",
                    "source": "package example;\npublic class Helper {\n    public static void run() { System.out.println(\"ok\"); }\n}\n",
                }
            ],
        }),
        json!({
            "id": 11,
            "action": "compile",
            "javaVersion": 25,
            "className": "Main",
            "source": "public class Main {}",
        }),
    ];

    let events = run_interactive(directory.path(), &java_home, &requests)?;
    let with_deps: Vec<_> = events.iter().filter(|e| e["id"] == 10).collect();
    assert_eq!(
        "done",
        with_deps.last().ok_or("missing terminal event")?["type"]
    );
    let dep_event = with_deps
        .iter()
        .find(|e| e["type"] == "dependencies")
        .ok_or("missing dependencies event")?;
    let summary = dep_event["summary"].as_str().ok_or("missing summary")?;
    assert!(summary.contains("playground -> java.base"));
    assert!(summary.contains("playground -> java.logging"));
    let modules = dep_event["modules"]
        .as_array()
        .ok_or("modules not array")?
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>();
    assert!(modules.contains(&"java.base"));
    assert!(modules.contains(&"java.logging"));
    let classes = dep_event["classes"].as_array().ok_or("classes not array")?;
    assert_eq!(2, classes.len());
    let main_entry = classes
        .iter()
        .find(|entry| entry["name"] == "example.Main")
        .ok_or("missing example.Main entry")?;
    let main_deps = main_entry["dependencies"]
        .as_array()
        .ok_or("missing dependencies array")?;
    assert!(
        main_deps
            .iter()
            .any(|d| d["target"] == "java.util.logging.Logger" && d["location"] == "java.logging")
    );
    assert!(
        main_deps
            .iter()
            .any(|d| d["target"] == "example.Helper" && d["location"] == "playground")
    );
    assert_eq!(
        0,
        dep_event["jdkInternals"]
            .as_array()
            .ok_or("jdkInternals not array")?
            .len()
    );

    // Backwards compatibility: omitting `includeDependencies` does not emit a dependencies event.
    let without_deps: Vec<_> = events.iter().filter(|e| e["id"] == 11).collect();
    assert_eq!(
        "done",
        without_deps.last().ok_or("missing terminal event")?["type"]
    );
    assert!(!without_deps.iter().any(|e| e["type"] == "dependencies"));
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn jshell_reload_preserves_live_snippets_and_drops() -> Result<(), Box<dyn Error>> {
    let (jdk, _, _) = ristretto_classloader::runtime::default_class_loader().await?;
    let directory = tempfile::tempdir()?;
    let workspace = directory.path();
    fs::create_dir_all(workspace.join("classes"))?;
    fs::write(
        workspace.join("BrowserJShell.java"),
        include_bytes!("../java/BrowserJShell.java"),
    )?;
    // Package the real browser bridge against its Java 11 API and run it in a linked JShell image.
    for (tool, args) in [
        (
            "javac",
            &["--release", "11", "-d", "classes", "BrowserJShell.java"][..],
        ),
        (
            "jlink",
            &[
                "--add-modules",
                "jdk.jshell,jdk.zipfs",
                "--output",
                "runtime",
            ],
        ),
        (
            "jar",
            &[
                "--create",
                "--file",
                "runtime/browser-jshell.jar",
                "-C",
                "classes",
                ".",
            ],
        ),
    ] {
        let build = Command::new(ristretto_test_util::jdk::tool_path(&jdk, tool))
            .current_dir(workspace)
            .args(args)
            .output()?;
        assert!(
            build.status.success(),
            "{tool} failed: {}{}",
            String::from_utf8_lossy(&build.stdout),
            String::from_utf8_lossy(&build.stderr)
        );
    }

    let operations = [
        ("input", "int answer = 21;"),
        ("input", "int removed = 1;"),
        ("input", "/drop removed"),
        ("input", "if (true) {"),
        ("cancel", ""),
        ("complete", "/relo"),
        ("input", "/reload"),
        ("input", "answer * 2"),
        ("input", "/vars"),
        ("input", "/exit"),
    ];
    let requests: Vec<_> = operations
        .iter()
        .enumerate()
        .map(|(id, (op, source))| {
            json!({"id": id, "action": "jshell", "javaVersion": 25, "className": "Main",
               "source": source, "operation": op, "cursor": source.len()})
        })
        .collect();
    let events = run_interactive(workspace, &workspace.join("runtime"), &requests)?;
    let for_id = |id: usize| {
        events
            .iter()
            .filter(|event| event["id"] == id)
            .cloned()
            .collect::<Vec<_>>()
    };
    for (id, (op, _)) in operations.iter().enumerate() {
        let responses = for_id(id);
        assert_eq!(output(&responses, "stderr")?, "");
        let last = responses.last().ok_or("missing shell response")?;
        if *op == "complete" {
            assert_eq!(last["type"], "completions");
            assert_eq!(last["anchor"], 0);
            assert_eq!(last["suggestions"], json!(["/reload"]));
        } else {
            assert_eq!(last["type"], "ready", "{last}");
            assert_eq!(last["continuation"], id == 3);
            assert_eq!(last["closed"], id == 9);
        }
    }
    assert!(output(&for_id(7), "stdout")?.contains("==> 42"));
    let variables = output(&for_id(8), "stdout")?;
    assert!(variables.contains("int answer = 21"));
    assert!(!variables.contains("removed"));
    Ok(())
}
