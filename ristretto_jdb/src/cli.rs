//! `OpenJDK`-compatible `jdb` command-line interface and interactive debugger shell.

mod args;
mod commands;
mod help;
mod inspect;
mod parse;

pub use args::{CliAction, CliOptions, ConnectMode, parse_args};

use crate::client::JdwpClient;
use crate::error::{Error, Result};
use crate::session::{
    BreakpointOptions, BreakpointTarget, DEFAULT_EXCLUDES, DebugSession, RequestStatus, WatchKind,
};
use help::{CONNECTORS_TEXT, HELP_TEXT, INTERACTIVE_HELP_TEXT};
use parse::split_first_word;
use std::collections::BTreeMap;
use std::io::{BufRead, Write};
use std::time::Duration;

#[cfg(not(target_family = "wasm"))]
use crate::transport::{LaunchConfig, LaunchedProcess, LaunchingConnector, SocketTransport};

/// `OpenJDK` `jdb` exit code: success.
pub const EXIT_OK: u8 = 0;
/// `OpenJDK` `jdb` exit code: runtime or debugger error.
pub const EXIT_ERROR: u8 = 1;
/// `OpenJDK` `jdb` exit code: invalid command-line option or missing argument.
pub const EXIT_CMDERR: u8 = 2;

/// Runs the `jdb` CLI with the supplied arguments and I/O streams, returning an `OpenJDK`-style
/// exit status code (`0` = OK, `1` = error, `2` = bad CLI option).
pub fn run<R: BufRead, W1: Write, W2: Write>(
    args: &[String],
    stdin: R,
    stdout: &mut W1,
    stderr: &mut W2,
) -> u8 {
    let opts = match parse_args(args) {
        Ok(o) => o,
        Err(err) => {
            let _ = writeln!(stderr, "{err}");
            let _ = write!(stderr, "{HELP_TEXT}");
            return EXIT_CMDERR;
        }
    };

    match opts.action {
        CliAction::Help => {
            let _ = write!(stdout, "{HELP_TEXT}");
            return EXIT_OK;
        }
        CliAction::Version => {
            let _ = writeln!(stdout, "{}", version_string());
            return EXIT_OK;
        }
        CliAction::ListConnectors => {
            let _ = write!(stdout, "{CONNECTORS_TEXT}");
            return EXIT_OK;
        }
        CliAction::Debug => {}
    }

    let mut shell = InteractiveShell::new(opts);
    match shell.start(stdout, stderr) {
        Ok(()) => {}
        Err(err) => {
            let _ = writeln!(stderr, "Unable to connect to target VM: {err}");
            return EXIT_ERROR;
        }
    }

    shell.repl_loop(stdin, stdout, stderr)
}

/// Runs the interactive `jdb` command loop directly against an existing [`DebugSession`].
///
/// Works on all targets including `wasm32-wasip3` (e.g. with [`crate::InMemoryTransport`]).
pub fn run_with_session<R: BufRead, W1: Write, W2: Write>(
    session: DebugSession,
    stdin: R,
    stdout: &mut W1,
    stderr: &mut W2,
) -> u8 {
    let mut shell = InteractiveShell::from_session(session);
    shell.repl_loop(stdin, stdout, stderr)
}

/// Returns the formatted `jdb -version` string.
#[must_use]
pub fn version_string() -> String {
    format!(
        "This is jdb version {} (Ristretto jdb)",
        env!("CARGO_PKG_VERSION")
    )
}

struct InteractiveShell {
    opts: CliOptions,
    session: Option<DebugSession>,
    #[cfg(not(target_family = "wasm"))]
    launched_process: Option<LaunchedProcess>,
    launched_by_jdb: bool,
    pending_breakpoints: Vec<(BreakpointTarget, BreakpointOptions)>,
    pending_watchpoints: Vec<(String, String, WatchKind)>,
    pending_catches: Vec<(String, bool, bool)>,
    excludes: Vec<String>,
    monitors: BTreeMap<usize, String>,
    next_monitor_id: usize,
    last_command: Option<String>,
    repeat_enabled: bool,
    should_exit: bool,
    exit_code: u8,
}

impl InteractiveShell {
    fn new(opts: CliOptions) -> Self {
        Self {
            opts,
            session: None,
            #[cfg(not(target_family = "wasm"))]
            launched_process: None,
            launched_by_jdb: false,
            pending_breakpoints: Vec::new(),
            pending_watchpoints: Vec::new(),
            pending_catches: Vec::new(),
            excludes: DEFAULT_EXCLUDES.iter().map(|s| (*s).to_string()).collect(),
            monitors: BTreeMap::new(),
            next_monitor_id: 1,
            last_command: None,
            repeat_enabled: false,
            should_exit: false,
            exit_code: EXIT_OK,
        }
    }

    fn from_session(session: DebugSession) -> Self {
        let excludes = session.exclude_patterns().to_vec();
        Self {
            opts: CliOptions::default(),
            session: Some(session),
            #[cfg(not(target_family = "wasm"))]
            launched_process: None,
            launched_by_jdb: false,
            pending_breakpoints: Vec::new(),
            pending_watchpoints: Vec::new(),
            pending_catches: Vec::new(),
            excludes,
            monitors: BTreeMap::new(),
            next_monitor_id: 1,
            last_command: None,
            repeat_enabled: false,
            should_exit: false,
            exit_code: EXIT_OK,
        }
    }

    fn start<W1: Write, W2: Write>(&mut self, stdout: &mut W1, _stderr: &mut W2) -> Result<()> {
        let _ = writeln!(stdout, "Initializing jdb ...");
        let _ = stdout.flush();

        match self.opts.mode.clone() {
            ConnectMode::Attach {
                address,
                timeout_ms,
            } => {
                #[cfg(not(target_family = "wasm"))]
                {
                    let timeout = timeout_ms.map(Duration::from_millis);
                    let transport = SocketTransport::attach_with_timeout(&address, timeout)?;
                    let client = JdwpClient::connect(Box::new(transport))?;
                    self.attach_client(client, false, stdout);
                    Ok(())
                }
                #[cfg(target_family = "wasm")]
                {
                    let _ = (address, timeout_ms);
                    Err(Error::Unsupported(
                        "socket attach is not supported on wasm targets".to_string(),
                    ))
                }
            }
            ConnectMode::Listen {
                address,
                timeout_ms,
            } => {
                #[cfg(not(target_family = "wasm"))]
                {
                    let listener = SocketTransport::listen(&address)?;
                    let local = listener.local_addr()?;
                    let _ = writeln!(stdout, "Listening at address: {local}");
                    let _ = stdout.flush();
                    let timeout = timeout_ms.map(Duration::from_millis);
                    let transport = listener.accept_with_timeout(timeout)?;
                    let client = JdwpClient::connect(Box::new(transport))?;
                    self.attach_client(client, false, stdout);
                    Ok(())
                }
                #[cfg(target_family = "wasm")]
                {
                    let _ = (address, timeout_ms);
                    Err(Error::Unsupported(
                        "socket listen is not supported on wasm targets".to_string(),
                    ))
                }
            }
            ConnectMode::Launch {
                launch_immediately,
                suspend,
            } => {
                if launch_immediately {
                    self.launch_target(None, Vec::new(), suspend, stdout)?;
                }
                Ok(())
            }
        }
    }

    fn attach_client<W1: Write>(&mut self, client: JdwpClient, launched: bool, stdout: &mut W1) {
        client.set_dbgtrace(self.opts.dbgtrace);
        let mut session = DebugSession::new(client);
        if let Some(sp) = &self.opts.sourcepath {
            session.set_source_path_str(sp);
        }
        session.set_exclude_patterns(self.excludes.clone());
        self.launched_by_jdb = launched;

        // Wait briefly for an initial VM_START if the target started suspended.
        let wait_window = if launched {
            Duration::from_secs(5)
        } else {
            Duration::from_millis(100)
        };
        if let Ok(processed) = session.wait_for_stop(Some(wait_window)) {
            for msg in processed.messages {
                let _ = writeln!(stdout, "{msg}");
            }
        }
        self.session = Some(session);
        self.install_pending_requests(stdout);
    }

    fn install_pending_requests<W1: Write>(&mut self, stdout: &mut W1) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        for (target, options) in self.pending_breakpoints.drain(..) {
            match session.set_breakpoint(target.clone(), options) {
                Ok(RequestStatus::Active) => {
                    let _ = writeln!(stdout, "Set breakpoint {target}");
                }
                Ok(RequestStatus::Deferred) => {
                    let _ = writeln!(
                        stdout,
                        "Deferring breakpoint {target}.\nIt will be set after the class is loaded."
                    );
                }
                Err(err) => {
                    let _ = writeln!(stdout, "Unable to set breakpoint {target}: {err}");
                }
            }
        }
        for (cls, field, kind) in self.pending_watchpoints.drain(..) {
            match session.set_watchpoint(&cls, &field, kind) {
                Ok(RequestStatus::Active) => {
                    let _ = writeln!(stdout, "Set watchpoint {cls}.{field}");
                }
                Ok(RequestStatus::Deferred) => {
                    let _ = writeln!(
                        stdout,
                        "Deferring watchpoint {cls}.{field}.\nIt will be set after the class is loaded."
                    );
                }
                Err(err) => {
                    let _ = writeln!(stdout, "Unable to set watchpoint {cls}.{field}: {err}");
                }
            }
        }
        for (pat, caught, uncaught) in self.pending_catches.drain(..) {
            match session.catch_exception(&pat, caught, uncaught) {
                Ok(RequestStatus::Active) => {
                    let _ = writeln!(stdout, "Set catch {pat}");
                }
                Ok(RequestStatus::Deferred) => {
                    let _ = writeln!(
                        stdout,
                        "Deferring exception catch {pat}.\nIt will be set after the class is loaded."
                    );
                }
                Err(err) => {
                    let _ = writeln!(stdout, "Unable to set exception catch {pat}: {err}");
                }
            }
        }
    }

    #[cfg_attr(
        target_family = "wasm",
        expect(
            clippy::unused_self,
            clippy::needless_pass_by_ref_mut,
            reason = "process launch mutates shell state on native targets"
        )
    )]
    fn launch_target<W1: Write>(
        &mut self,
        override_class: Option<String>,
        override_args: Vec<String>,
        suspend: bool,
        stdout: &mut W1,
    ) -> Result<()> {
        #[cfg(not(target_family = "wasm"))]
        {
            let main_class = override_class
                .or_else(|| self.opts.main_class.clone())
                .unwrap_or_default();
            let args = if override_args.is_empty() {
                self.opts.main_args.clone()
            } else {
                override_args
            };
            if main_class.is_empty() && !self.opts.vm_options.iter().any(|o| o == "-jar") {
                return Err(Error::InvalidCommand(
                    "Nothing suspended. Specify a main class to run.".to_string(),
                ));
            }
            let mut config = LaunchConfig::new(main_class);
            config.java_bin.clone_from(&self.opts.java_bin);
            config.vm_options.clone_from(&self.opts.vm_options);
            config.args = args;
            config.suspend = suspend;
            config.include_virtual_threads = self.opts.track_all_threads;

            let (transport, proc_handle) = LaunchingConnector::launch(&config)?;
            self.launched_process = Some(proc_handle);
            let client = JdwpClient::connect(Box::new(transport))?;
            self.attach_client(client, true, stdout);
            Ok(())
        }
        #[cfg(target_family = "wasm")]
        {
            let _ = (override_class, override_args, suspend, stdout);
            Err(Error::Unsupported(
                "launching a target JVM is not supported on wasm targets".to_string(),
            ))
        }
    }

    fn prompt(&self) -> String {
        if let Some(session) = &self.session
            && let Some(tid) = session.current_thread()
        {
            let name = session
                .client()
                .thread_name(tid)
                .unwrap_or_else(|_| format!("0x{tid:x}"));
            let frame_num = session.current_frame_index() + 1;
            return format!("{name}[{frame_num}] ");
        }
        "> ".to_string()
    }

    fn repl_loop<R: BufRead, W1: Write, W2: Write>(
        &mut self,
        mut stdin: R,
        stdout: &mut W1,
        stderr: &mut W2,
    ) -> u8 {
        let mut line = String::new();
        while !self.should_exit {
            if let Some(session) = self.session.as_mut() {
                let drained = session.drain_pending_events();
                for msg in drained.messages {
                    let _ = writeln!(stdout, "{msg}");
                }
                if drained.vm_exited || session.is_vm_dead() {
                    break;
                }
            }

            let prompt = self.prompt();
            let _ = write!(stdout, "{prompt}");
            let _ = stdout.flush();

            line.clear();
            match stdin.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => {
                    self.execute_line(&line, stdout, stderr);
                }
                Err(err) => {
                    let _ = writeln!(stderr, "I/O error reading command: {err}");
                    self.exit_code = EXIT_ERROR;
                    break;
                }
            }
        }
        self.shutdown(stdout);
        self.exit_code
    }

    #[cfg_attr(
        target_family = "wasm",
        expect(
            clippy::needless_pass_by_ref_mut,
            reason = "flushes captured child output on native targets"
        )
    )]
    fn shutdown<W1: Write>(&mut self, stdout: &mut W1) {
        if let Some(session) = self.session.take()
            && !session.is_vm_dead()
        {
            if self.launched_by_jdb {
                let _ = session.client().vm_exit(0);
            } else {
                let _ = session.client().vm_dispose();
            }
        }
        #[cfg(not(target_family = "wasm"))]
        if let Some(proc_handle) = self.launched_process.take()
            && let Ok((_, out_bytes, err_bytes)) = proc_handle.wait_with_output()
        {
            if !out_bytes.is_empty() {
                let _ = stdout.write_all(&out_bytes);
            }
            if !err_bytes.is_empty() {
                let _ = stdout.write_all(&err_bytes);
            }
            let _ = stdout.flush();
        }
        #[cfg(target_family = "wasm")]
        {
            let _ = stdout;
        }
    }

    fn execute_line<W1: Write, W2: Write>(
        &mut self,
        raw_line: &str,
        stdout: &mut W1,
        stderr: &mut W2,
    ) {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            if self.repeat_enabled
                && let Some(prev) = self.last_command.clone()
            {
                self.dispatch_command(&prev, stdout, stderr);
            }
            return;
        }
        if trimmed.starts_with('#') {
            return;
        }
        if trimmed == "!!" {
            if let Some(prev) = self.last_command.clone() {
                let _ = writeln!(stdout, "{prev}");
                self.dispatch_command(&prev, stdout, stderr);
            } else {
                let _ = writeln!(stdout, "No previous command to repeat.");
            }
            return;
        }

        // Check `<n> <command>` repetition prefix.
        if let Some((first, rest)) = split_first_word(trimmed)
            && !rest.is_empty()
            && let Ok(count) = first.parse::<usize>()
        {
            self.last_command = Some(trimmed.to_string());
            for _ in 0..count {
                if self.should_exit {
                    break;
                }
                self.dispatch_command(rest, stdout, stderr);
            }
            return;
        }

        self.last_command = Some(trimmed.to_string());
        self.dispatch_command(trimmed, stdout, stderr);
    }

    fn dispatch_command<W1: Write, W2: Write>(
        &mut self,
        line: &str,
        stdout: &mut W1,
        stderr: &mut W2,
    ) {
        let Some((cmd, rest)) = split_first_word(line) else {
            return;
        };
        let res = match cmd {
            "help" | "?" => {
                let _ = write!(stdout, "{INTERACTIVE_HELP_TEXT}");
                Ok(())
            }
            "version" => {
                let _ = writeln!(stdout, "{}", version_string());
                Ok(())
            }
            "connectors" => {
                let _ = write!(stdout, "{CONNECTORS_TEXT}");
                Ok(())
            }
            "quit" | "exit" => {
                self.should_exit = true;
                Ok(())
            }
            "repeat" => self.cmd_repeat(rest, stdout),
            "dbgtrace" => self.cmd_dbgtrace(rest, stdout),
            "use" | "sourcepath" => {
                self.cmd_sourcepath(rest, stdout);
                Ok(())
            }
            "exclude" => {
                self.cmd_exclude(rest, stdout);
                Ok(())
            }
            "monitor" => {
                self.cmd_monitor(rest, stdout);
                Ok(())
            }
            "unmonitor" => self.cmd_unmonitor(rest, stdout),
            "read" => self.cmd_read(rest, stdout, stderr),
            "run" => self.cmd_run(rest, stdout, stderr),
            "cont" => self.cmd_cont(stdout, stderr),
            "step" => self.cmd_step(rest, stdout, stderr),
            "stepi" => self.cmd_stepi(stdout, stderr),
            "next" => self.cmd_next(stdout, stderr),
            "pop" | "reenter" => self.cmd_pop(stdout),
            "suspend" => self.cmd_suspend(rest, stdout),
            "resume" => self.cmd_resume(rest, stdout),
            "kill" => self.cmd_kill(rest, stdout),
            "interrupt" => self.cmd_interrupt(rest, stdout),
            "stop" => self.cmd_stop(rest, stdout),
            "clear" => self.cmd_clear(rest, stdout),
            "catch" => self.cmd_catch(rest, stdout),
            "ignore" => self.cmd_ignore(rest, stdout),
            "watch" => self.cmd_watch(rest, stdout),
            "unwatch" => self.cmd_unwatch(rest, stdout),
            "trace" => self.cmd_trace(rest, stdout),
            "untrace" => self.cmd_untrace(stdout),
            "threads" => self.cmd_threads(rest, stdout),
            "thread" => self.cmd_thread(rest, stdout),
            "threadgroups" => self.cmd_threadgroups(stdout),
            "threadgroup" => self.cmd_threadgroup(rest, stdout),
            "where" => self.cmd_where(rest, false, stdout),
            "wherei" => self.cmd_where(rest, true, stdout),
            "up" => self.cmd_up_down(rest, true, stdout),
            "down" => self.cmd_up_down(rest, false, stdout),
            "locals" => self.cmd_locals(stdout),
            "threadlocks" => self.cmd_threadlocks(rest, stdout),
            "lock" => self.cmd_lock(rest, stdout),
            "print" | "eval" => self.cmd_print(rest, stdout),
            "dump" => self.cmd_dump(rest, stdout),
            "set" => self.cmd_set(rest, stdout),
            "classes" => self.cmd_classes(stdout),
            "class" => self.cmd_class(rest, stdout),
            "methods" => self.cmd_methods(rest, stdout),
            "fields" => self.cmd_fields(rest, stdout),
            "list" => self.cmd_list(rest, stdout),
            "classpath" => self.cmd_classpath(stdout),
            "redefine" => self.cmd_redefine(rest, stdout),
            "disablegc" => self.cmd_gc_toggle(rest, true, stdout),
            "enablegc" => self.cmd_gc_toggle(rest, false, stdout),
            other => Err(Error::InvalidCommand(format!(
                "Unrecognized command: '{other}'.  Try help..."
            ))),
        };
        if let Err(err) = res {
            let _ = writeln!(stdout, "{err}");
        }
        let _ = stdout.flush();
    }

    fn wait_and_run_monitors<W1: Write, W2: Write>(
        &mut self,
        stdout: &mut W1,
        stderr: &mut W2,
    ) -> Result<()> {
        let processed = {
            let session = self.require_session_mut()?;
            session.wait_for_stop(None)?
        };
        for msg in processed.messages {
            let _ = writeln!(stdout, "{msg}");
        }
        if processed.vm_exited {
            self.should_exit = true;
            return Ok(());
        }
        if processed.stopped {
            let cmds: Vec<_> = self.monitors.values().cloned().collect();
            for mon in cmds {
                self.dispatch_command(&mon, stdout, stderr);
            }
        }
        Ok(())
    }

    fn require_session_mut(&mut self) -> Result<&mut DebugSession> {
        self.session.as_mut().ok_or_else(|| {
            Error::InvalidCommand(
                "Command is not valid until the VM is started with the 'run' command".to_string(),
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::parse::{parse_stop_spec, parse_watch_args};
    use super::*;
    use crate::protocol::SuspendPolicy;
    use std::io::Cursor;
    use std::path::PathBuf;

    fn vec_s(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn test_parse_cli_options() {
        let o = parse_args(&vec_s(&["-attach", "localhost:5005"])).expect("attach");
        assert_eq!(
            o.mode,
            ConnectMode::Attach {
                address: "localhost:5005".to_string(),
                timeout_ms: None
            }
        );

        let o = parse_args(&vec_s(&["-listen", "8000"])).expect("listen");
        assert_eq!(
            o.mode,
            ConnectMode::Listen {
                address: "8000".to_string(),
                timeout_ms: None
            }
        );

        let o = parse_args(&vec_s(&["-listenany"])).expect("listenany");
        assert_eq!(
            o.mode,
            ConnectMode::Listen {
                address: String::new(),
                timeout_ms: None
            }
        );

        let o = parse_args(&vec_s(&[
            "-launch",
            "-sourcepath",
            "src",
            "-cp",
            "build",
            "-Dfoo=bar",
            "-Xmx256m",
            "-R-ea",
            "-trackallthreads",
            "-dbgtrace",
            "3",
            "com.example.Main",
            "-arg1",
            "val2",
        ]))
        .expect("launch");
        assert_eq!(
            o.mode,
            ConnectMode::Launch {
                launch_immediately: true,
                suspend: true
            }
        );
        assert_eq!(o.sourcepath.as_deref(), Some("src"));
        assert_eq!(o.dbgtrace, 3);
        assert!(o.track_all_threads);
        assert_eq!(o.main_class.as_deref(), Some("com.example.Main"));
        assert_eq!(o.main_args, vec!["-arg1", "val2"]);
        assert!(o.vm_options.contains(&"-ea".to_string()));
        assert!(o.vm_options.contains(&"-Dfoo=bar".to_string()));

        let o = parse_args(&vec_s(&[
            "-connect",
            "com.sun.jdi.SocketAttach:hostname=127.0.0.1,port=5005,timeout=3000",
        ]))
        .expect("connect");
        assert_eq!(
            o.mode,
            ConnectMode::Attach {
                address: "127.0.0.1:5005".to_string(),
                timeout_ms: Some(3000)
            }
        );

        assert!(parse_args(&vec_s(&["-unknownflag"])).is_err());
        assert!(parse_args(&vec_s(&["-attach"])).is_err());
    }

    #[test]
    fn connector_arguments_preserve_target_arguments_and_vm_options() {
        let launch = parse_args(&vec_s(&[
            "-connect",
            "com.sun.jdi.CommandLineLaunch:home=/local/jdk,vmexec=java-debug,main=Example 'two words',options=-ea '-Dtitle=first second',suspend=n,includevirtualthreads=y",
        ])).expect("parse launch connector");
        assert_eq!(launch.main_class.as_deref(), Some("Example"));
        assert_eq!(launch.main_args, ["two words"]);
        assert_eq!(launch.vm_options, ["-ea", "-Dtitle=first second"]);
        assert_eq!(
            launch.java_bin,
            Some(PathBuf::from("/local/jdk").join("bin").join("java-debug"))
        );
        assert_eq!(
            launch.mode,
            ConnectMode::Launch {
                launch_immediately: true,
                suspend: false
            }
        );
        assert!(launch.track_all_threads);
        for (connector, address, timeout_ms) in [
            ("com.sun.jdi.SocketListen:", "0", None),
            (
                "com.sun.jdi.SocketListen:port=8001,localAddress=localhost,timeout=250",
                "localhost:8001",
                Some(250),
            ),
        ] {
            let opts =
                parse_args(&vec_s(&["-connect", connector])).expect("parse listen connector");
            assert_eq!(
                opts.mode,
                ConnectMode::Listen {
                    address: address.to_string(),
                    timeout_ms
                }
            );
        }
        for connector in [
            "com.sun.jdi.SocketAttach:hostname=localhost",
            "unknown.Connector:port=1234",
        ] {
            assert!(
                parse_args(&vec_s(&["-connect", connector])).is_err(),
                "{connector}"
            );
        }
    }

    #[test]
    fn test_cli_help_version_connectors() {
        let mut out = Vec::new();
        let mut err = Vec::new();
        assert_eq!(
            run(&vec_s(&["-help"]), Cursor::new(""), &mut out, &mut err),
            EXIT_OK
        );
        assert!(String::from_utf8_lossy(&out).contains("Usage: jdb"));

        out.clear();
        assert_eq!(
            run(&vec_s(&["-version"]), Cursor::new(""), &mut out, &mut err),
            EXIT_OK
        );
        assert!(String::from_utf8_lossy(&out).contains("This is jdb version"));

        out.clear();
        assert_eq!(
            run(
                &vec_s(&["-listconnectors"]),
                Cursor::new(""),
                &mut out,
                &mut err
            ),
            EXIT_OK
        );
        assert!(String::from_utf8_lossy(&out).contains("com.sun.jdi.SocketAttach"));
    }

    #[test]
    fn test_parse_stop_and_watch_specs() {
        let (target, opts) = parse_stop_spec("go at com.example.App:42").expect("stop line");
        assert_eq!(
            target,
            BreakpointTarget::Line {
                class_name: "com.example.App".to_string(),
                line: 42
            }
        );
        assert_eq!(opts.suspend_policy, SuspendPolicy::None);

        let (target, opts) =
            parse_stop_spec("thread 0x10 in com.example.App.compute(int, String)").expect("stop m");
        assert_eq!(opts.suspend_policy, SuspendPolicy::EventThread);
        assert_eq!(opts.thread_id, Some(0x10));
        assert_eq!(
            target,
            BreakpointTarget::Method {
                class_name: "com.example.App".to_string(),
                method_name: "compute".to_string(),
                arg_types: Some(vec!["int".to_string(), "String".to_string()])
            }
        );

        let (kind, cls, fld) = parse_watch_args("all com.example.App.count").expect("watch");
        assert_eq!(kind, WatchKind::All);
        assert_eq!(cls, "com.example.App");
        assert_eq!(fld, "count");
    }
}
