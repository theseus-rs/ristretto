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

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn test_shell_without_session_meta_pending_and_errors() {
        struct FailingBufRead;
        impl std::io::Read for FailingBufRead {
            fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("stdin broken"))
            }
        }
        impl BufRead for FailingBufRead {
            fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
                Err(std::io::Error::other("stdin broken"))
            }
            fn consume(&mut self, _amt: usize) {}
        }

        // run() with failing -attach returns EXIT_ERROR
        let ephemeral = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("bind");
        let closed_port = ephemeral.local_addr().expect("addr").port();
        drop(ephemeral);
        let mut out = Vec::new();
        let mut err = Vec::new();
        assert_eq!(
            run(
                &vec_s(&["-attach", &format!("127.0.0.1:{closed_port}")]),
                Cursor::new(""),
                &mut out,
                &mut err,
            ),
            EXIT_ERROR
        );
        assert!(String::from_utf8_lossy(&err).contains("Unable to connect"));

        // InteractiveShell without a session
        let mut shell = InteractiveShell::new(CliOptions::default());
        out.clear();
        err.clear();
        shell.install_pending_requests(&mut out); // early return when session is None
        shell.dispatch_command("", &mut out, &mut err); // empty command

        let dir = tempfile::TempDir::new().expect("tempdir");
        let script_file = dir.path().join("cmds.jdb");
        std::fs::write(&script_file, "version\nquit\nversion\n").expect("write script");

        for cmd in [
            "!!",
            "# a comment",
            "   ",
            "repeat",
            "repeat on",
            "repeat",
            "repeat bad",
            "version",
            "!!",
            "   ",
            "repeat off",
            "2 version",
            "dbgtrace",
            "dbgtrace 0x3",
            "dbgtrace nope",
            "use",
            "use /src/a",
            "use",
            "exclude",
            "exclude none",
            "exclude com.foo.*",
            "monitor",
            "monitor where",
            "monitor",
            "unmonitor bad",
            "unmonitor 99",
            "unmonitor 1",
            "read",
            "stop",
            "stop at Main:10",
            "stop",
            "clear Main:99",
            "clear Main:10",
            "catch caught Ex1",
            "ignore Ex2",
            "ignore Ex1",
            "watch all Foo.a",
            "watch access Bar.b",
            "unwatch access Foo.a",
            "unwatch Foo.a",
            "unwatch Foo.a",
            "threads",
            "boguscmd",
            "run",
        ] {
            shell.execute_line(cmd, &mut out, &mut err);
        }
        // launch_target with override_args and nonexistent java binary
        shell.opts.java_bin = Some(dir.path().join("missing-java"));
        shell.execute_line("run App arg1 arg2", &mut out, &mut err);

        // read script containing quit stops early
        shell.execute_line(
            &format!("read {}", script_file.display()),
            &mut out,
            &mut err,
        );
        assert!(shell.should_exit);

        // <n> quit breaks on should_exit
        shell.should_exit = false;
        shell.execute_line("3 quit", &mut out, &mut err);
        assert!(shell.should_exit);

        // Failing BufRead in repl_loop sets EXIT_ERROR
        let mut shell_io = InteractiveShell::new(CliOptions::default());
        assert_eq!(
            shell_io.repl_loop(FailingBufRead, &mut out, &mut err),
            EXIT_ERROR
        );
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "covers install_pending_requests, repl_loop, and active-session commands"
    )]
    fn test_shell_active_session_commands_and_pending_install() {
        use crate::protocol::{
            ClassStatus, CompositeEvent, ErrorCode, Event, EventKind, IdSizes, Location,
            PacketReader, PacketWriter, TypeTag,
        };
        use crate::session::test_mock::{
            push_event, read_u64, start_mock_client, write_i32, write_u64,
        };
        use std::sync::Arc;
        use std::sync::atomic::{AtomicI32, Ordering};

        let next_req = Arc::new(AtomicI32::new(1));
        let nr_srv = Arc::clone(&next_req);
        let (client, srv_w) = start_mock_client(move |cs, cmd, data| {
            let mut w = PacketWriter::new(IdSizes::default());
            match (cs, cmd) {
                (1, 2) => {
                    let mut r = PacketReader::new(data, IdSizes::default());
                    let sig = r.read_string().expect("sig");
                    if sig == "LLoaded;" || sig == "LFailEx;" {
                        w.write_i32(1);
                        w.write_u8(TypeTag::Class.as_u8());
                        w.write_reference_type_id(if sig == "LLoaded;" { 10 } else { 99 })
                            .expect("c");
                        w.write_u32(ClassStatus::PREPARED);
                    } else {
                        w.write_i32(0);
                    }
                    Ok(w.into_bytes())
                }
                (1, 6 | 8 | 9) | (11, 2 | 3 | 10 | 11) | (15, 2) | (16, 4) => Ok(Vec::new()),
                (2, 14) => {
                    let cid = read_u64(data);
                    if cid == 10 {
                        w.write_i32(1);
                        w.write_field_id(1).expect("f");
                        w.write_string("x").expect("n");
                        w.write_string("I").expect("s");
                        w.write_string("").expect("g");
                        w.write_u32(0);
                    } else {
                        w.write_i32(0);
                    }
                    Ok(w.into_bytes())
                }
                (2, 15) => {
                    let cid = read_u64(data);
                    if cid == 10 {
                        w.write_i32(1);
                        w.write_method_id(1).expect("m");
                        w.write_string("m").expect("n");
                        w.write_string("()V").expect("s");
                        w.write_string("").expect("g");
                        w.write_u32(0);
                    } else {
                        w.write_i32(0);
                    }
                    Ok(w.into_bytes())
                }
                (2, 10) => Ok(write_i32(0)),
                (3, 1) => Ok(write_u64(0)),
                (6, 1) => {
                    w.write_i64(0);
                    w.write_i64(10);
                    w.write_i32(1);
                    w.write_i64(0);
                    w.write_i32(10);
                    Ok(w.into_bytes())
                }
                (6, 5) => {
                    w.write_i32(0);
                    w.write_i32(1);
                    w.write_u64(0);
                    w.write_string("exc").expect("n");
                    w.write_string("Ljava/lang/Throwable;").expect("s");
                    w.write_string("").expect("g");
                    w.write_u32(100);
                    w.write_i32(0);
                    Ok(w.into_bytes())
                }
                (11, 1) => Err(ErrorCode::InvalidThread), // forces prompt fallback `0x1[1] `
                (11, 6) => {
                    w.write_i32(1);
                    w.write_frame_id(5).expect("f");
                    w.write_location(Location {
                        type_tag: TypeTag::Class,
                        class_id: 10,
                        method_id: 1,
                        index: 0,
                    })
                    .expect("loc");
                    Ok(w.into_bytes())
                }
                (15, 1) => {
                    let kind = data.first().copied().unwrap_or(0);
                    // Fail Exception set for class 99 (FailEx)
                    if kind == EventKind::Exception.as_u8() && data.len() >= 15 {
                        let cid = u64::from_be_bytes([
                            *data.get(7).unwrap_or(&0),
                            *data.get(8).unwrap_or(&0),
                            *data.get(9).unwrap_or(&0),
                            *data.get(10).unwrap_or(&0),
                            *data.get(11).unwrap_or(&0),
                            *data.get(12).unwrap_or(&0),
                            *data.get(13).unwrap_or(&0),
                            *data.get(14).unwrap_or(&0),
                        ]);
                        if cid == 99 {
                            return Err(ErrorCode::InvalidClass);
                        }
                    }
                    Ok(write_i32(nr_srv.fetch_add(1, Ordering::Relaxed)))
                }
                (16, 1) => {
                    w.write_i32(1);
                    w.write_tagged_value(&crate::TaggedValue::Object(500))
                        .expect("exc");
                    Ok(w.into_bytes())
                }
                _ => Err(ErrorCode::NotImplemented),
            }
        });

        push_event(
            &srv_w,
            &CompositeEvent {
                suspend_policy: SuspendPolicy::All,
                events: vec![Event::VmStart {
                    request_id: 0,
                    thread: 1,
                }],
            },
        );

        let opts = CliOptions {
            sourcepath: Some("/tmp".to_string()),
            ..CliOptions::default()
        };
        let mut shell = InteractiveShell::new(opts);
        shell.pending_breakpoints.push((
            BreakpointTarget::Line {
                class_name: "Loaded".to_string(),
                line: 10,
            },
            BreakpointOptions::default(),
        ));
        shell.pending_breakpoints.push((
            BreakpointTarget::Line {
                class_name: "Later".to_string(),
                line: 5,
            },
            BreakpointOptions::default(),
        ));
        shell.pending_breakpoints.push((
            BreakpointTarget::Line {
                class_name: "Loaded".to_string(),
                line: 999,
            },
            BreakpointOptions::default(),
        ));
        shell
            .pending_watchpoints
            .push(("Loaded".to_string(), "x".to_string(), WatchKind::Access));
        shell
            .pending_watchpoints
            .push(("Later".to_string(), "y".to_string(), WatchKind::Access));
        shell.pending_watchpoints.push((
            "Loaded".to_string(),
            "missing".to_string(),
            WatchKind::Access,
        ));
        shell.pending_catches.push(("*".to_string(), true, true));
        shell
            .pending_catches
            .push(("LaterEx".to_string(), true, true));
        shell
            .pending_catches
            .push(("FailEx".to_string(), true, true));

        let mut out = Vec::new();
        let mut err = Vec::new();
        shell.attach_client(client, false, &mut out);
        let attached_text = String::from_utf8_lossy(&out);
        assert!(attached_text.contains("Set breakpoint Loaded:10"));
        assert!(attached_text.contains("Unable to set breakpoint Loaded:999"));
        assert!(attached_text.contains("Set watchpoint Loaded.x"));
        assert!(attached_text.contains("Unable to set watchpoint Loaded.missing"));
        assert!(attached_text.contains("Set catch *"));
        assert!(attached_text.contains("Unable to set exception catch FailEx"));

        if let Some(session) = shell.session.as_mut() {
            session.set_current_thread(1);
        }
        assert_eq!(shell.prompt(), "0x1[1] ");

        for cmd in [
            "dbgtrace 2",
            "use /tmp",
            "exclude java.*",
            "step bad",
            "pop",
            "suspend",
            "suspend 0x1",
            "resume",
            "resume 0x1",
            "interrupt 0x1",
            "kill",
            "kill 0x1",
            "kill 0x1 42",
            "kill 0x1 exc",
            "catch DeferredEx",
            "watch DeferredCls.f",
            "trace methods",
            "trace go methods 0x1",
            "trace method exits 0x1",
            "trace bogus",
            "untrace",
        ] {
            shell.execute_line(cmd, &mut out, &mut err);
        }

        // `run` with active session pushes a stop event and invokes wait_and_run_monitors
        let loc = Location {
            type_tag: TypeTag::Class,
            class_id: 10,
            method_id: 1,
            index: 0,
        };
        push_event(
            &srv_w,
            &CompositeEvent {
                suspend_policy: SuspendPolicy::All,
                events: vec![Event::Breakpoint {
                    request_id: 1,
                    thread: 1,
                    location: loc,
                }],
            },
        );
        shell.execute_line("run", &mut out, &mut err);

        // Run repl_loop with EOF -> triggers shutdown() with vm_dispose()
        assert_eq!(
            shell.repl_loop(Cursor::new(""), &mut out, &mut err),
            EXIT_OK
        );

        // Second session: queued VmDeath in run_with_session drains and exits repl_loop
        let (client2, srv_w2) = start_mock_client(|cs, cmd, _| match (cs, cmd) {
            (1, 6) => Ok(Vec::new()),
            _ => Err(ErrorCode::NotImplemented),
        });
        push_event(
            &srv_w2,
            &CompositeEvent {
                suspend_policy: SuspendPolicy::None,
                events: vec![
                    Event::ThreadStart {
                        request_id: 0,
                        thread: 1,
                    },
                    Event::VmDeath { request_id: 0 },
                ],
            },
        );
        std::thread::sleep(Duration::from_millis(30));
        let mut out2 = Vec::new();
        let mut err2 = Vec::new();
        assert_eq!(
            run_with_session(
                DebugSession::new(client2),
                Cursor::new(""),
                &mut out2,
                &mut err2,
            ),
            EXIT_OK
        );
        assert!(String::from_utf8_lossy(&out2).contains("The application exited"));
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "exercises all cli/inspect.rs commands and error/fallback paths against one mock VM"
    )]
    fn test_shell_inspect_commands_exhaustive() {
        use crate::protocol::{
            ClassStatus, ErrorCode, IdSizes, Location, PacketReader, PacketWriter, Tag,
            TaggedObjectId, TaggedValue, TypeTag,
        };
        use crate::session::test_mock::{
            read_u64, start_mock_client, write_i32, write_str, write_u64,
        };

        let dir = tempfile::TempDir::new().expect("dir");
        let src_path = dir.path().join("Sub.java");
        std::fs::write(
            &src_path,
            "class Sub {\n  void work() {}\n  void two() {}\n}\n",
        )
        .expect("write src");
        let class_file = dir.path().join("Sub.class");
        std::fs::write(&class_file, b"\xCA\xFE\xBA\xBE").expect("write class");

        let (client, _w) = start_mock_client(move |cs, cmd, data| {
            let mut w = PacketWriter::new(IdSizes::default());
            match (cs, cmd) {
                (1, 2) => {
                    let mut r = PacketReader::new(data, IdSizes::default());
                    let sig = r.read_string().expect("sig");
                    if sig == "LSub;" {
                        w.write_i32(1);
                        w.write_u8(TypeTag::Class.as_u8());
                        w.write_reference_type_id(10).expect("c");
                        w.write_u32(ClassStatus::PREPARED);
                    } else {
                        w.write_i32(0);
                    }
                    Ok(w.into_bytes())
                }
                (1, 3) => {
                    w.write_i32(1);
                    w.write_u8(TypeTag::Class.as_u8());
                    w.write_reference_type_id(10).expect("c");
                    w.write_string("LSub;").expect("s");
                    w.write_u32(ClassStatus::PREPARED);
                    Ok(w.into_bytes())
                }
                (1, 4) => {
                    w.write_i32(2);
                    w.write_object_id(1).expect("t1");
                    w.write_object_id(2).expect("t2");
                    Ok(w.into_bytes())
                }
                (1, 5) => {
                    // Top-level groups: 100 ("main") and 101 ("workers") -> diamond via 100->101
                    w.write_i32(2);
                    w.write_object_id(100).expect("g100");
                    w.write_object_id(101).expect("g101");
                    Ok(w.into_bytes())
                }
                (1, 6 | 18) | (9, 7 | 8) => Ok(Vec::new()),
                (1, 13) => {
                    w.write_string("/base").expect("b");
                    w.write_i32(1);
                    w.write_string("a.jar").expect("cp");
                    w.write_i32(0);
                    Ok(w.into_bytes())
                }
                (2, 1) => match read_u64(data) {
                    10 => Ok(write_str("LSub;")),
                    11 => Ok(write_str("LBase;")),
                    12 => Ok(write_str("LIface;")),
                    13 => Ok(write_str("LSub$Inner;")),
                    _ => Err(ErrorCode::InvalidObject),
                },
                (2, 7) => Ok(write_str("Sub.java")),
                (2, 8) => {
                    // NestedTypes: Sub -> [Sub$Inner (13)]
                    if read_u64(data) == 10 {
                        w.write_i32(1);
                        w.write_u8(TypeTag::Class.as_u8());
                        w.write_reference_type_id(13).expect("inner");
                    } else {
                        w.write_i32(0);
                    }
                    Ok(w.into_bytes())
                }
                (2, 10) => {
                    // Interfaces: Sub -> [Iface (12)]
                    if read_u64(data) == 10 {
                        w.write_i32(1);
                        w.write_reference_type_id(12).expect("iface");
                    } else {
                        w.write_i32(0);
                    }
                    Ok(w.into_bytes())
                }
                (2, 14) => {
                    match read_u64(data) {
                        10 => {
                            w.write_i32(1);
                            w.write_field_id(1).expect("f");
                            w.write_string("own").expect("n");
                            w.write_string("I").expect("s");
                            w.write_string("").expect("g");
                            w.write_u32(0);
                        }
                        11 => {
                            w.write_i32(1);
                            w.write_field_id(2).expect("f");
                            w.write_string("inherited").expect("n");
                            w.write_string("I").expect("s");
                            w.write_string("").expect("g");
                            w.write_u32(0);
                        }
                        _ => w.write_i32(0),
                    }
                    Ok(w.into_bytes())
                }
                (2, 15) => {
                    if read_u64(data) == 10 {
                        w.write_i32(1);
                        w.write_method_id(1).expect("m");
                        w.write_string("work").expect("n");
                        w.write_string("()V").expect("s");
                        w.write_string("").expect("g");
                        w.write_u32(0);
                    } else {
                        w.write_i32(0);
                    }
                    Ok(w.into_bytes())
                }
                (3, 1) => Ok(write_u64(if read_u64(data) == 10 { 11 } else { 0 })),
                (6, 1) => {
                    w.write_i64(0);
                    w.write_i64(10);
                    w.write_i32(1);
                    w.write_i64(0);
                    w.write_i32(2);
                    Ok(w.into_bytes())
                }
                (6, 5) => {
                    // Variable table: for method 1 (tid 1), empty; for method 2 (tid 2), locals
                    let mut r = PacketReader::new(data, IdSizes::default());
                    let _cid = r.read_reference_type_id().expect("c");
                    let mid = r.read_method_id().expect("m");
                    if mid == 1 {
                        w.write_i32(1);
                        w.write_i32(2);
                        w.write_u64(0);
                        w.write_string("freeObj").expect("n");
                        w.write_string("Ljava/lang/Object;").expect("s");
                        w.write_string("").expect("g");
                        w.write_u32(100);
                        w.write_i32(0);
                        w.write_u64(0);
                        w.write_string("busyObj").expect("n");
                        w.write_string("Ljava/lang/Object;").expect("s");
                        w.write_string("").expect("g");
                        w.write_u32(100);
                        w.write_i32(1);
                    } else {
                        w.write_i32(0);
                        w.write_i32(0);
                    }
                    Ok(w.into_bytes())
                }
                (9, 1) => {
                    w.write_u8(TypeTag::Class.as_u8());
                    w.write_reference_type_id(10).expect("c");
                    Ok(w.into_bytes())
                }
                (9, 5) => {
                    // MonitorInfo: 500 -> free, 501 -> owned by thread 2 (name fails), waiter 2
                    if read_u64(data) == 500 {
                        w.write_object_id(0).expect("owner");
                        w.write_i32(0);
                        w.write_i32(0);
                    } else {
                        w.write_object_id(2).expect("owner");
                        w.write_i32(1);
                        w.write_i32(1);
                        w.write_object_id(2).expect("waiter");
                    }
                    Ok(w.into_bytes())
                }
                (11, 1) => {
                    if read_u64(data) == 1 {
                        Ok(write_str("main"))
                    } else {
                        Err(ErrorCode::InvalidThread) // tid 2 name fails -> fallback 0x2
                    }
                }
                (11, 4) => {
                    // ThreadStatus: tid 1 running (unsuspended), tid 2 fails -> "unknown"
                    if read_u64(data) == 1 {
                        w.write_i32(1);
                        w.write_u32(0);
                        Ok(w.into_bytes())
                    } else {
                        Err(ErrorCode::InvalidThread)
                    }
                }
                (11, 6) => {
                    let tid = read_u64(data);
                    if tid == 1 {
                        w.write_i32(2);
                        for (fid, mid) in [(1, 1), (2, 2)] {
                            w.write_frame_id(fid).expect("fid");
                            w.write_location(Location {
                                type_tag: TypeTag::Class,
                                class_id: 10,
                                method_id: mid,
                                index: 0,
                            })
                            .expect("loc");
                        }
                        Ok(w.into_bytes())
                    } else {
                        Err(ErrorCode::ThreadNotSuspended)
                    }
                }
                (11, 7) => Ok(write_i32(2)),
                (11, 8) => Ok(write_i32(0)), // OwnedMonitors empty
                (11, 9) => {
                    // ContendedMonitor: non-null object 501
                    w.write_tagged_object_id(TaggedObjectId {
                        tag: Tag::Object,
                        object_id: 501,
                    })
                    .expect("mon");
                    Ok(w.into_bytes())
                }
                (12, 1) => match read_u64(data) {
                    100 => Ok(write_str("main")),
                    101 => Ok(write_str("workers")),
                    _ => Err(ErrorCode::InvalidObject), // group 102 name fails -> fallback 0x66
                },
                (12, 3) => {
                    // Group 100 -> threads [1], groups [101, 102]; 101 -> threads [2], groups []; 102 -> empty
                    match read_u64(data) {
                        100 => {
                            w.write_i32(1);
                            w.write_object_id(1).expect("t1");
                            w.write_i32(2);
                            w.write_object_id(101).expect("g101");
                            w.write_object_id(102).expect("g102");
                        }
                        101 => {
                            w.write_i32(1);
                            w.write_object_id(2).expect("t2");
                            w.write_i32(0);
                        }
                        _ => {
                            w.write_i32(0);
                            w.write_i32(0);
                        }
                    }
                    Ok(w.into_bytes())
                }
                (16, 1) => {
                    let mut r = PacketReader::new(data, IdSizes::default());
                    let _tid = r.read_object_id().expect("t");
                    let _fid = r.read_frame_id().expect("f");
                    let cnt = r.read_count().expect("c");
                    w.write_count(cnt).expect("c");
                    for _ in 0..cnt {
                        let slot = r.read_i32().expect("s");
                        let _tag = r.read_u8().expect("t");
                        let oid = if slot == 0 { 500 } else { 501 };
                        w.write_tagged_value(&TaggedValue::Object(oid)).expect("v");
                    }
                    Ok(w.into_bytes())
                }
                _ => Err(ErrorCode::NotImplemented),
            }
        });

        let mut session = DebugSession::new(client);
        session.set_current_thread(1);
        session.set_source_paths(vec![dir.path().to_path_buf()]);
        let mut shell = InteractiveShell::from_session(session);
        let mut out = Vec::new();
        let mut err = Vec::new();

        for cmd in [
            "threads",
            "threads workers",
            "threadgroups",
            "threadgroup workers",
            "threads",
            "threadgroup missing",
            "threadgroup",
            "thread 0x999",
            "thread 0x2",
            "up",
            "up bad",
            "thread 0x1",
            "where all",
            "where 0x1",
            "wherei 0x1",
            "up",
            "locals",
            "down 1",
            "locals",
            "threadlocks 0x2",
            "lock",
            "lock 42",
            "lock freeObj",
            "lock busyObj",
            "print",
            "dump",
            "set",
            "classes",
            "class",
            "class Missing",
            "class Sub",
            "methods",
            "methods Missing",
            "methods Sub",
            "fields",
            "fields Missing",
            "fields Sub",
            "list 2",
            "list work",
            "list noMethod",
            "classpath",
            "redefine",
            "redefine Sub",
            &format!("redefine Missing {}", class_file.display()),
            &format!("redefine Sub {}", class_file.display()),
            "disablegc",
            "disablegc 42",
            "disablegc freeObj",
            "enablegc",
            "enablegc 42",
            "enablegc freeObj",
        ] {
            shell.execute_line(cmd, &mut out, &mut err);
        }

        let text = String::from_utf8_lossy(&out);
        assert!(text.contains("implements: Iface"));
        assert!(text.contains("nested: Sub$Inner"));
        assert!(text.contains("inherited from Base"));
        assert!(text.contains("No local variables"));
        assert!(text.contains("Waiting for monitor:"));
        assert!(text.contains("Not owned"));
        assert!(text.contains("No waiters"));
        assert!(text.contains("Redefined class Sub"));
        assert!(text.contains("GC Disabled for freeObj"));
        assert!(text.contains("GC Enabled for freeObj"));
    }
}
