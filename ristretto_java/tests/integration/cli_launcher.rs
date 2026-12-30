#![expect(
    clippy::panic_in_result_fn,
    reason = "integration tests assert CLI behavior in Result-returning tests"
)]

use ristretto_classloader::{JAVA_25_VERSION, runtime};
use std::error::Error;
use std::fs;
#[cfg(unix)]
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};

type TestResult = Result<(), Box<dyn Error>>;

fn command(executable: &Path, directory: &Path, version: &str) -> Command {
    let mut command = Command::new(executable);
    command.current_dir(directory).env("JAVA_VERSION", version);
    for variable in [
        "JAVA_HOME",
        "CLASSPATH",
        "RISTRETTO_LOG",
        "JDK_JAVA_OPTIONS",
        "JAVA_TOOL_OPTIONS",
        "_JAVA_OPTIONS",
    ] {
        command.env_remove(variable);
    }
    command
}

#[tokio::test]
async fn uncaught_main_exception_uses_the_thread_handler_and_preserves_cause_and_suppressed()
-> TestResult {
    let (jdk, _, _) = runtime::version_class_loader(JAVA_25_VERSION).await?;
    let directory = tempfile::tempdir()?;
    let source = directory.path().join("Failures.java");
    fs::write(
        &source,
        r#"public class Failures {
    static void fail() {
        IllegalStateException inner = new IllegalStateException();
        IllegalArgumentException outer = new IllegalArgumentException("outer", inner);
        outer.addSuppressed(new UnsupportedOperationException("suppressed"));
        throw outer;
    }
    public static void main(String[] args) {
        if (args.length > 0) {
            Thread.currentThread().setName("application");
            Thread.currentThread().setUncaughtExceptionHandler((thread, error) -> {
                if (args[0].equals("broken")) throw new IllegalStateException("handler failed");
                if (args[0].equals("exit")) System.exit(7);
                System.err.println(thread.getName() + ": " + error);
            });
        }
        fail();
    }
}"#,
    )?;
    let compiled = Command::new(jdk.join("bin/javac"))
        .args(["--release", "8", "-g"])
        .arg(&source)
        .output()?;
    assert!(
        compiled.status.success(),
        "{}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    for version in [ristretto_classloader::JAVA_8_VERSION, JAVA_25_VERSION] {
        let (home, _, _) = runtime::version_class_loader(version).await?;
        for handler in ["default", "custom", "broken", "exit"] {
            let mut reference = None;
            for executable in [home.join("bin/java"), env!("CARGO_BIN_EXE_java").into()] {
                let mut launch = command(&executable, directory.path(), version);
                launch.args(["-cp", ".", "Failures"]);
                if handler != "default" {
                    launch.arg(handler);
                }
                let output = launch.output()?;
                assert_eq!(
                    output.status.code(),
                    Some(if handler == "exit" { 7 } else { 1 })
                );
                assert_eq!(output.stdout.as_slice(), b"");
                let error = String::from_utf8(output.stderr)?.replace("\r\n", "\n");
                if let Some(expected) = &reference {
                    assert_eq!(&error, expected, "{version}, handler={handler}");
                } else {
                    match handler {
                        "custom" => assert_eq!(error.trim(), "application: java.lang.IllegalArgumentException: outer"),
                        "broken" => assert!(error.contains("java.lang.IllegalStateException thrown from the UncaughtExceptionHandler in thread \"application\""), "{error}"),
                        "exit" => assert!(error.is_empty(), "{error}"),
                        _ => {
                            assert!(error.contains("Suppressed: java.lang.UnsupportedOperationException: suppressed"), "{error}");
                            assert!(error.contains("Caused by: java.lang.IllegalStateException\n"), "{error}");
                        }
                    }
                    reference = Some(error);
                }
            }
        }
    }
    Ok(())
}

#[tokio::test]
async fn extra_help_uses_the_requested_stream_when_redirected() -> TestResult {
    let (jdk, _, _) = runtime::version_class_loader(JAVA_25_VERSION).await?;
    let directory = tempfile::tempdir()?;
    for executable in [jdk.join("bin/java"), env!("CARGO_BIN_EXE_java").into()] {
        let mut rendered = Vec::new();
        for flag in ["-X", "--help-extra"] {
            let result = command(&executable, directory.path(), JAVA_25_VERSION)
                .env("RISTRETTO_LOG", "warn")
                .arg(flag)
                .output()?;
            assert!(
                result.status.success(),
                "{flag}: {}",
                String::from_utf8_lossy(&result.stderr)
            );
            let (help, unused) = if flag == "-X" {
                (result.stderr, result.stdout)
            } else {
                (result.stdout, result.stderr)
            };
            assert!(unused.is_empty(), "{flag} wrote to both streams");
            let help = String::from_utf8(help)?;
            for option in ["-Xbatch", "-Xint", "-Xcomp"] {
                assert!(
                    help.lines()
                        .any(|line| line.split_whitespace().next() == Some(option)),
                    "missing {option} in {help}"
                );
            }
            rendered.push(help);
        }
        assert_eq!(rendered.first(), rendered.last());
    }
    Ok(())
}

#[tokio::test]
async fn module_path_roots_match_the_jdk_launcher() -> TestResult {
    let (jdk, _, _) = runtime::version_class_loader(JAVA_25_VERSION).await?;
    let dir = tempfile::tempdir()?;
    let path = dir.path();
    fs::create_dir_all(path.join("src/example.library/api"))?;
    fs::write(
        path.join("src/example.library/module-info.java"),
        "module example.library { exports api; }",
    )?;
    fs::write(
        path.join("src/example.library/api/Sample.java"),
        "package api; public class Sample {}",
    )?;
    fs::write(
        path.join("Probe.java"),
        "
public class Probe {
    public static void main(String[] args) {
        for (String name : args)
            System.out.println(ModuleLayer.boot().findModule(name).isPresent());
    }
}
",
    )?;
    for args in [
        &[
            "--module-source-path",
            "src",
            "-d",
            "modules",
            "-m",
            "example.library",
        ][..],
        &["Probe.java"],
    ] {
        let result = Command::new(jdk.join("bin/javac"))
            .current_dir(path)
            .args(args)
            .output()?;
        assert!(
            result.status.success(),
            "javac: {}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
    for executable in [jdk.join("bin/java"), env!("CARGO_BIN_EXE_java").into()] {
        for (path_option, modules, expected) in [
            ("--module-path", None, [false, true, false]),
            ("--module-path", Some("ALL-DEFAULT"), [false, true, false]),
            (
                "--module-path",
                Some("ALL-MODULE-PATH"),
                [true, true, false],
            ),
            ("--module-path", Some("ALL-SYSTEM"), [false, true, true]),
            ("--upgrade-module-path", None, [true, true, false]),
        ] {
            let mut launcher = command(&executable, path, JAVA_25_VERSION);
            launcher.args([path_option, "modules"]);
            if let Some(modules) = modules {
                launcher.args(["--add-modules", modules]);
            }
            let result = launcher
                .args([
                    "-cp",
                    ".",
                    "Probe",
                    "example.library",
                    "java.logging",
                    "jdk.incubator.vector",
                ])
                .output()?;
            assert!(
                result.status.success(),
                "{}: {}",
                executable.display(),
                String::from_utf8_lossy(&result.stderr)
            );
            let stdout = String::from_utf8(result.stdout)?;
            assert_eq!(
                stdout.lines().collect::<Vec<_>>(),
                expected.map(|present| present.to_string()),
                "{} {path_option} {modules:?}",
                executable.display()
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn jar_option_forwards_dashed_arguments_and_bare_system_properties() -> TestResult {
    let directory = tempfile::tempdir()?;
    let source = r#"
public class App {
    public static void main(String[] args) {
        System.out.println("bare=" + System.getProperty("test.bare", "MISSING"));
        System.out.println("valued=" + System.getProperty("test.valued", "MISSING"));
        System.out.println("argc=" + args.length);
        for (int i = 0; i < args.length; i++) {
            System.out.println("arg[" + i + "]=" + args[i]);
        }
    }
}
"#;
    fs::write(directory.path().join("App.java"), source)?;
    let (java_home, _, _) = runtime::version_class_loader(JAVA_25_VERSION).await?;

    let javac = Command::new(java_home.join("bin/javac"))
        .current_dir(directory.path())
        .arg("App.java")
        .output()?;
    assert!(
        javac.status.success(),
        "javac failed: {}",
        String::from_utf8_lossy(&javac.stderr)
    );

    let jar = Command::new(java_home.join("bin/jar"))
        .current_dir(directory.path())
        .args(["cfe", "app.jar", "App", "App.class"])
        .output()?;
    assert!(
        jar.status.success(),
        "jar failed: {}",
        String::from_utf8_lossy(&jar.stderr)
    );

    let expected = "bare=\nvalued=ok\nargc=3\narg[0]=--httpPort=8080\narg[1]=-v\narg[2]=--flag\n";
    for executable in [
        java_home.join("bin/java"),
        env!("CARGO_BIN_EXE_java").into(),
    ] {
        let output = command(&executable, directory.path(), JAVA_25_VERSION)
            .args([
                "-Dtest.bare",
                "-Dtest.valued=ok",
                "-jar",
                "app.jar",
                "--httpPort=8080",
                "-v",
                "--flag",
            ])
            .output()?;
        assert!(
            output.status.success(),
            "{}: {}",
            executable.display(),
            String::from_utf8_lossy(&output.stderr)
        );
        let actual = String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n");
        assert_eq!(actual, expected, "{}", executable.display());
    }
    Ok(())
}

#[tokio::test]
async fn agent_manifest_dependencies_resolve_relative_to_the_installed_jar() -> TestResult {
    let (jdk, _, _) = runtime::version_class_loader(JAVA_25_VERSION).await?;
    let directory = tempfile::tempdir()?;
    let root = directory.path();
    for subdir in ["compiled", "agents", "empty"] {
        fs::create_dir_all(root.join(subdir))?;
    }
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/AgentApp.java");
    let compiled = Command::new(jdk.join("bin/javac"))
        .current_dir(root)
        .args(["--release", "8", "-d", "compiled"])
        .arg(fixture)
        .output()?;
    assert!(
        compiled.status.success(),
        "{}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    fs::write(
        root.join("agent.mf"),
        "Manifest-Version: 1.0\nMain-Class: AgentApp\nPremain-Class: AgentApp\nLauncher-Agent-Class: AgentApp\nBoot-Class-Path: boot.jar\nClass-Path: app.jar\n",
    )?;
    for arguments in [
        &[
            "cf",
            "agents/boot.jar",
            "-C",
            "compiled",
            "BootCompanion.class",
        ][..],
        &[
            "cf",
            "agents/app.jar",
            "-C",
            "compiled",
            "AppCompanion.class",
        ],
        &[
            "cfm",
            "agents/agent.jar",
            "agent.mf",
            "-C",
            "compiled",
            "AgentApp.class",
        ],
    ] {
        let archive = Command::new(jdk.join("bin/jar"))
            .current_dir(root)
            .args(arguments)
            .output()?;
        assert!(
            archive.status.success(),
            "{}",
            String::from_utf8_lossy(&archive.stderr)
        );
    }
    for version in [ristretto_classloader::JAVA_8_VERSION, JAVA_25_VERSION] {
        let (home, _, _) = runtime::version_class_loader(version).await?;
        let startup = &["-javaagent:agents/agent.jar", "-cp", "empty", "AgentApp"][..];
        let mut launches = vec![("premain", startup)];
        if version == JAVA_25_VERSION {
            launches.push(("agentmain", &["-jar", "agents/agent.jar"]));
        }
        for (entry, arguments) in launches {
            for executable in [home.join("bin/java"), env!("CARGO_BIN_EXE_java").into()] {
                let output = command(&executable, root, version)
                    .args(arguments)
                    .output()?;
                assert!(
                    output.status.success(),
                    "{} {entry}: {}",
                    executable.display(),
                    String::from_utf8_lossy(&output.stderr)
                );
                assert_eq!(
                    String::from_utf8(output.stdout)?.trim_end(),
                    format!("{entry}:boot=true:system=true")
                );
            }
        }
    }
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn sigterm_invokes_java_shutdown_hooks() -> TestResult {
    let directory = tempfile::tempdir()?;
    let source = r#"
public class HookApp {
    public static void main(String[] args) {
        Runtime.getRuntime().addShutdownHook(new Thread(() -> {
            System.out.println("HOOK_RAN");
            System.out.flush();
        }));
        Thread worker = new Thread(() -> {
            System.out.println("READY");
            System.out.flush();
            try {
                Thread.sleep(60_000);
            } catch (InterruptedException ignored) {
            }
        });
        worker.setDaemon(false);
        worker.start();
    }
}
"#;
    fs::write(directory.path().join("HookApp.java"), source)?;
    let (java_home, _, _) = runtime::version_class_loader(JAVA_25_VERSION).await?;

    let javac = Command::new(java_home.join("bin/javac"))
        .current_dir(directory.path())
        .arg("HookApp.java")
        .output()?;
    assert!(
        javac.status.success(),
        "javac failed: {}",
        String::from_utf8_lossy(&javac.stderr)
    );

    let mut child = command(
        Path::new(env!("CARGO_BIN_EXE_java")),
        directory.path(),
        JAVA_25_VERSION,
    )
    .args(["-cp", ".", "HookApp"])
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()?;

    let pid = child.id();
    let stdout_pipe = child
        .stdout
        .take()
        .ok_or("child stdout pipe not captured")?;
    let mut reader = BufReader::new(stdout_pipe);
    let mut first_line = String::new();
    reader.read_line(&mut first_line)?;
    assert_eq!(first_line.trim(), "READY");

    let kill_status = Command::new("kill")
        .args(["-TERM", &pid.to_string()])
        .status()?;
    assert!(kill_status.success(), "failed to send SIGTERM");

    let mut rest = String::new();
    let mut line = String::new();
    while reader.read_line(&mut line)? > 0 {
        rest.push_str(&line);
        line.clear();
    }
    let status = child.wait()?;
    assert!(
        rest.contains("HOOK_RAN"),
        "expected shutdown hook output, got: {rest:?} (status={status:?})"
    );
    assert_eq!(status.code(), Some(143));
    Ok(())
}

#[tokio::test]
async fn jar_manifest_add_opens_and_add_exports_apply_to_unnamed_module() -> TestResult {
    let directory = tempfile::tempdir()?;
    let source = r#"
import java.lang.reflect.Field;
import java.util.Collections;

public class ManifestOpensApp {
    public static void main(String[] args) throws Exception {
        Module base = Object.class.getModule();
        Module unnamed = ManifestOpensApp.class.getModule();
        System.out.println("util_open=" + base.isOpen("java.util", unnamed));
        System.out.println("internal_exported=" + base.isExported("jdk.internal.misc", unnamed));

        Class<?> unmod = Collections.unmodifiableList(Collections.emptyList()).getClass().getSuperclass();
        Field f = unmod.getDeclaredField("serialVersionUID");
        f.setAccessible(true);
        System.out.println("field_accessible=" + (f.getLong(null) != 0));
    }
}
"#;
    fs::write(directory.path().join("ManifestOpensApp.java"), source)?;
    let manifest = "Manifest-Version: 1.0\nMain-Class: ManifestOpensApp\nAdd-Opens: java.base/java.util\nAdd-Exports: java.base/jdk.internal.misc\n";
    fs::write(directory.path().join("MANIFEST.MF"), manifest)?;
    let (java_home, _, _) = runtime::version_class_loader(JAVA_25_VERSION).await?;

    let javac = Command::new(java_home.join("bin/javac"))
        .current_dir(directory.path())
        .arg("ManifestOpensApp.java")
        .output()?;
    assert!(
        javac.status.success(),
        "javac failed: {}",
        String::from_utf8_lossy(&javac.stderr)
    );

    let jar = Command::new(java_home.join("bin/jar"))
        .current_dir(directory.path())
        .args(["cfm", "opens.jar", "MANIFEST.MF", "ManifestOpensApp.class"])
        .output()?;
    assert!(
        jar.status.success(),
        "jar failed: {}",
        String::from_utf8_lossy(&jar.stderr)
    );

    let expected = "util_open=true\ninternal_exported=true\nfield_accessible=true\n";
    for executable in [
        java_home.join("bin/java"),
        env!("CARGO_BIN_EXE_java").into(),
    ] {
        let output = command(&executable, directory.path(), JAVA_25_VERSION)
            .args(["-jar", "opens.jar"])
            .output()?;
        assert!(
            output.status.success(),
            "{}: {}",
            executable.display(),
            String::from_utf8_lossy(&output.stderr)
        );
        let actual = String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n");
        assert_eq!(actual, expected, "{}", executable.display());
    }
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn inherited_channel_reflects_the_socket_on_standard_input() -> TestResult {
    use std::net::{TcpListener, TcpStream, UdpSocket};
    use std::os::fd::OwnedFd;
    use std::os::unix::net::{UnixListener, UnixStream};

    let directory = tempfile::tempdir()?;
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/InheritedSocket.java");
    let (java_home, _, _) = runtime::version_class_loader(JAVA_25_VERSION).await?;
    let javac = Command::new(java_home.join("bin/javac"))
        .arg("-d")
        .arg(directory.path())
        .arg(source)
        .output()?;
    assert!(
        javac.status.success(),
        "{}",
        String::from_utf8_lossy(&javac.stderr)
    );

    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let address = listener.local_addr()?;
    let stream = TcpStream::connect(address)?;
    let datagram = UdpSocket::bind(("127.0.0.1", 0))?;
    let datagram_address = datagram.local_addr()?;
    let socket_path = directory.path().join("socket");
    let unix_listener = UnixListener::bind(&socket_path)?;
    let unix_stream = UnixStream::connect(&socket_path)?;
    let cases: [(OwnedFd, String); 6] = [
        (tempfile::tempfile()?.into(), "none".to_string()),
        (listener.into(), format!("listening {address}")),
        (stream.into(), format!("connected {address}")),
        (datagram.into(), format!("datagram {datagram_address}")),
        (
            unix_listener.into(),
            format!("listening {}", socket_path.display()),
        ),
        (
            unix_stream.into(),
            format!("connected {}", socket_path.display()),
        ),
    ];

    for executable in [
        java_home.join("bin/java"),
        env!("CARGO_BIN_EXE_java").into(),
    ] {
        for (fd, expected) in &cases {
            let report = tempfile::NamedTempFile::new_in(directory.path())?;
            let output = command(&executable, directory.path(), JAVA_25_VERSION)
                .args(["-cp", ".", "InheritedSocket"])
                .arg(report.path())
                .stdin(Stdio::from(fd.try_clone()?))
                .output()?;
            assert!(
                output.status.success(),
                "{} ({expected}): {}",
                executable.display(),
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(
                expected,
                &fs::read_to_string(report.path())?,
                "{}",
                executable.display()
            );
        }
    }
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn cups_server_options_and_printer_capabilities() -> TestResult {
    let (jdk, _, _) = runtime::version_class_loader(JAVA_25_VERSION).await?;
    let directory = tempfile::tempdir()?;
    let root = directory.path();
    let ppd = root.join("ppd");
    fs::create_dir_all(&ppd)?;
    fs::write(
        ppd.join("Office.ppd"),
        r#"*PPD-Adobe: "4.3"
*DefaultPageSize: A4
*PageSize Letter/US Letter: ""
*PageSize A4: ""
*PaperDimension Letter: "612 792"
*PaperDimension A4: "595 842"
*ImageableArea Letter: "12 12 600 780"
*ImageableArea A4: "10 10 585 832"
*OutputBin Upper/Top Tray: ""
*DefaultResolution: 600dpi
*Resolution 300x600dpi: ""
*Resolution 600dpi: ""
"#,
    )?;
    fs::write(root.join("lpoptions"), "Default Office\nDest Photo/draft\n")?;
    let source =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/CupsPrinterConfiguration.java");
    let compile = Command::new(jdk.join("bin/javac"))
        .arg("-d")
        .arg(root)
        .arg(source)
        .output()?;
    assert!(
        compile.status.success(),
        "{}",
        String::from_utf8_lossy(&compile.stderr)
    );
    let java = Path::new(env!("CARGO_BIN_EXE_java"));
    for (executable, server, ip_port, host, port, capabilities) in [
        (
            jdk.join("bin/java"),
            "[::1]:17631",
            Some("16310"),
            "[::1]",
            "17631",
            false,
        ),
        (
            java.to_owned(),
            "[::1]:17631",
            Some("16310"),
            "[::1]",
            "17631",
            false,
        ),
        (
            java.to_owned(),
            "localhost",
            Some("18631"),
            "localhost",
            "18631",
            true,
        ),
    ] {
        let mut run = command(&executable, root, JAVA_25_VERSION);
        run.env("JAVA_HOME", &jdk)
            .env("CUPS_SERVERROOT", root)
            .env("CUPS_SERVER", server)
            .env("HOME", root)
            .env_remove("LPDEST")
            .env_remove("PRINTER")
            .env_remove("IPP_PORT");
        if let Some(override_port) = ip_port {
            run.env("IPP_PORT", override_port);
        }
        run.args([
            "--add-opens",
            "java.desktop/sun.print=ALL-UNNAMED",
            "-cp",
            ".",
            "CupsPrinterConfiguration",
            host,
            port,
        ]);
        if capabilities {
            run.arg("capabilities");
        }
        let output = run.output()?;
        assert!(
            output.status.success(),
            "{} {server}: {}",
            executable.display(),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(())
}

#[tokio::test]
async fn flight_recorder_logs_each_event_line_with_its_severity() -> TestResult {
    let (jdk, _, _) = runtime::version_class_loader(JAVA_25_VERSION).await?;
    let directory = tempfile::tempdir()?;
    let root = directory.path();
    let exports = "jdk.jfr/jdk.jfr.internal=ALL-UNNAMED";
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/JfrLogLevels.java");
    let compile = Command::new(jdk.join("bin/javac"))
        .args(["--add-exports", exports, "-d"])
        .arg(root)
        .arg(source)
        .output()?;
    assert!(
        compile.status.success(),
        "{}",
        String::from_utf8_lossy(&compile.stderr)
    );
    for (executable, ristretto) in [
        (jdk.join("bin/java"), false),
        (env!("CARGO_BIN_EXE_java").into(), true),
    ] {
        let mut run = command(&executable, root, JAVA_25_VERSION);
        if ristretto {
            run.env("RISTRETTO_LOG", "jfr=trace");
        } else {
            run.arg("-Xlog:jfr*=trace:stdout");
        }
        let output = run
            .args(["--add-exports", exports, "-cp", ".", "JfrLogLevels"])
            .output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let log = String::from_utf8(output.stdout)?.to_ascii_lowercase();
        let mut lines = log.lines();
        for (level, severity) in (1..=5).zip(["trace", "debug", "info", "warn", "error"]) {
            let system = level % 2 == 0;
            for message in [
                format!("fixture level {level}"),
                format!("event {level} first"),
                format!("event {level} last"),
            ] {
                let line = lines
                    .find(|line| line.contains(&message))
                    .ok_or_else(|| format!("missing {message} in {log}"))?;
                assert!(line.contains(severity), "missing {severity} in {line}");
                if message.starts_with("event") {
                    assert_eq!(
                        line.contains("system=true") || line.contains("jfr,system,event"),
                        system,
                        "{line}"
                    );
                }
            }
        }
        if ristretto {
            assert!(
                log.lines()
                    .any(|line| line.contains("thread=recorder-probe")
                        && line.contains("exception=java/lang/illegalstateexception")),
                "{log}"
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn cds_dump_and_reload_cli_flags_work_end_to_end() -> TestResult {
    let (jdk, _, _) = runtime::version_class_loader(JAVA_25_VERSION).await?;
    let directory = tempfile::tempdir()?;
    let root = directory.path();
    let archive = root.join("cli.rcds");
    fs::write(
        root.join("HelloCds.java"),
        "public class HelloCds { public static void main(String[] args) { System.out.println(\"cds-ok\"); } }\n",
    )?;
    let compile = Command::new(jdk.join("bin/javac"))
        .current_dir(root)
        .arg("HelloCds.java")
        .output()?;
    assert!(
        compile.status.success(),
        "{}",
        String::from_utf8_lossy(&compile.stderr)
    );

    let archive_arg = format!("-XX:SharedArchiveFile={}", archive.display());
    let ristretto = Path::new(env!("CARGO_BIN_EXE_java"));

    let dump = command(ristretto, root, JAVA_25_VERSION)
        .args(["-Xint", "-Xshare:dump", &archive_arg])
        .output()?;
    assert!(
        dump.status.success(),
        "CDS dump failed: {}",
        String::from_utf8_lossy(&dump.stderr)
    );
    assert!(archive.is_file(), "expected CDS archive to be created");

    let run = command(ristretto, root, JAVA_25_VERSION)
        .args(["-Xint", "-Xshare:on", &archive_arg, "-cp", ".", "HelloCds"])
        .output()?;
    assert!(
        run.status.success(),
        "CDS reload failed: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), "cds-ok");
    Ok(())
}

#[tokio::test]
async fn jit_multi_thread_volatile_spin_wait_completes_without_deadlock() -> TestResult {
    let (jdk, _, _) = runtime::version_class_loader(JAVA_25_VERSION).await?;
    let directory = tempfile::tempdir()?;
    let root = directory.path();
    fs::write(
        root.join("JitSpinSync.java"),
        r#"public class JitSpinSync {
    static volatile boolean started = false;
    static volatile boolean ready = false;
    static volatile boolean done = false;

    static int spinUntilReady() {
        int spins = 0;
        while (!ready) {
            spins++;
        }
        return spins;
    }

    public static void main(String[] args) throws Exception {
        // Warm up `spinUntilReady()` so it compiles under the default JIT before threads start.
        ready = true;
        int warm = 0;
        for (int i = 0; i < 2000; i++) {
            warm += spinUntilReady();
        }
        ready = false;

        Thread spinner = new Thread(() -> {
            started = true;
            spinUntilReady();
            done = true;
        }, "jit-spinner");

        Thread releaser = new Thread(() -> {
            while (!started) {
                Thread.onSpinWait();
            }
            ready = true;
        }, "jit-releaser");

        spinner.start();
        Thread.sleep(50);
        releaser.start();

        spinner.join();
        releaser.join();
        System.out.println("spin-sync-ok:" + warm + ":" + done);
    }
}
"#,
    )?;
    let compile = Command::new(jdk.join("bin/javac"))
        .current_dir(root)
        .arg("JitSpinSync.java")
        .output()?;
    assert!(
        compile.status.success(),
        "{}",
        String::from_utf8_lossy(&compile.stderr)
    );

    let ristretto = Path::new(env!("CARGO_BIN_EXE_java"));
    let mut child = command(ristretto, root, JAVA_25_VERSION)
        .args(["-cp", ".", "JitSpinSync"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        if child.try_wait()?.is_some() {
            break;
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let output = child.wait_with_output()?;
            panic!(
                "CLI timed out waiting for JIT volatile spin-wait threads to synchronize (stdout={}, stderr={})",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }

    let output = child.wait_with_output()?;
    assert!(
        output.status.success(),
        "JitSpinSync failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "spin-sync-ok:0:true"
    );
    Ok(())
}

#[tokio::test]
async fn info_flags_and_exit_codes_from_main_and_worker() -> TestResult {
    let (jdk, _, _) = runtime::version_class_loader(JAVA_25_VERSION).await?;
    let directory = tempfile::tempdir()?;
    let root = directory.path();
    let ristretto = Path::new(env!("CARGO_BIN_EXE_java"));

    let help = command(ristretto, root, JAVA_25_VERSION)
        .arg("-h")
        .output()?;
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("Usage:"));

    let version = command(ristretto, root, JAVA_25_VERSION)
        .arg("-version")
        .output()?;
    assert!(version.status.success());
    assert_ne!(String::from_utf8_lossy(&version.stdout).trim(), "");

    let invalid = command(ristretto, root, JAVA_25_VERSION)
        .arg("--unrecognized-flag")
        .output()?;
    assert_eq!(invalid.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("error:"));

    fs::write(
        root.join("ExitApp.java"),
        r#"public class ExitApp {
    public static void main(String[] args) {
        if (args[0].equals("main-exit")) {
            System.exit(42);
        } else {
            Thread t = new Thread(() -> System.exit(43));
            t.setDaemon(false);
            t.start();
        }
    }
}
"#,
    )?;
    let compile = Command::new(jdk.join("bin/javac"))
        .current_dir(root)
        .arg("ExitApp.java")
        .output()?;
    assert!(
        compile.status.success(),
        "{}",
        String::from_utf8_lossy(&compile.stderr)
    );

    let main_exit = command(ristretto, root, JAVA_25_VERSION)
        .args(["-Xint", "-cp", ".", "ExitApp", "main-exit"])
        .output()?;
    assert_eq!(main_exit.status.code(), Some(42));

    let worker_exit = command(ristretto, root, JAVA_25_VERSION)
        .args(["-Xint", "-cp", ".", "ExitApp", "worker-exit"])
        .output()?;
    assert_eq!(worker_exit.status.code(), Some(43));
    Ok(())
}

#[tokio::test]
async fn cds_dump_with_main_and_sigterm_during_main() -> TestResult {
    let (jdk, _, _) = runtime::version_class_loader(JAVA_25_VERSION).await?;
    let directory = tempfile::tempdir()?;
    let root = directory.path();
    let ristretto = Path::new(env!("CARGO_BIN_EXE_java"));

    fs::write(
        root.join("CdsAndSignal.java"),
        r#"public class CdsAndSignal {
    public static void main(String[] args) throws Exception {
        if (args.length > 0 && args[0].equals("sleep-main")) {
            Runtime.getRuntime().addShutdownHook(new Thread(() -> {
                System.out.println("MAIN_HOOK_RAN");
                System.out.flush();
            }));
            System.out.println("SLEEPING");
            System.out.flush();
            Thread.sleep(60_000);
        } else {
            System.out.println("main-cds-ok");
        }
    }
}
"#,
    )?;
    let compile = Command::new(jdk.join("bin/javac"))
        .current_dir(root)
        .arg("CdsAndSignal.java")
        .output()?;
    assert!(
        compile.status.success(),
        "{}",
        String::from_utf8_lossy(&compile.stderr)
    );

    let archive = root.join("after_main.rcds");
    let archive_arg = format!("-XX:SharedArchiveFile={}", archive.display());
    let dump_with_main = command(ristretto, root, JAVA_25_VERSION)
        .args([
            "-Xint",
            "-Xshare:dump",
            &archive_arg,
            "-cp",
            ".",
            "CdsAndSignal",
        ])
        .output()?;
    assert!(
        dump_with_main.status.success(),
        "{}",
        String::from_utf8_lossy(&dump_with_main.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&dump_with_main.stdout).trim(),
        "main-cds-ok"
    );
    assert!(archive.is_file());

    #[cfg(unix)]
    {
        let mut child = command(ristretto, root, JAVA_25_VERSION)
            .args(["-Xint", "-cp", ".", "CdsAndSignal", "sleep-main"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let pid = child.id();
        let stdout_pipe = child
            .stdout
            .take()
            .ok_or("child stdout pipe not captured")?;
        let mut reader = BufReader::new(stdout_pipe);
        let mut first_line = String::new();
        reader.read_line(&mut first_line)?;
        assert_eq!(first_line.trim(), "SLEEPING");

        let kill_status = Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .status()?;
        assert!(kill_status.success());

        let mut rest = String::new();
        let mut line = String::new();
        while reader.read_line(&mut line)? > 0 {
            rest.push_str(&line);
            line.clear();
        }
        let status = child.wait()?;
        assert!(rest.contains("MAIN_HOOK_RAN"), "rest={rest:?}");
        assert_eq!(status.code(), Some(143));
    }

    Ok(())
}
