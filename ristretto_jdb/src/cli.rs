//! `OpenJDK`-compatible `jdb` command-line interface and interactive debugger shell.

use crate::client::JdwpClient;
use crate::error::{Error, Result};
use crate::protocol::{
    StepDepth, StepSize, SuspendPolicy, class_name_to_signature, parse_method_signature,
    signature_to_type_name,
};
use crate::session::{
    BreakpointOptions, BreakpointTarget, DEFAULT_EXCLUDES, DebugSession, RequestStatus, WatchKind,
    is_thread_suspended,
};
use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::time::Duration;

#[cfg(not(target_family = "wasm"))]
use crate::transport::{LaunchConfig, LaunchedProcess, LaunchingConnector, SocketTransport};

/// `OpenJDK` `jdb` exit code: success.
pub const EXIT_OK: u8 = 0;
/// `OpenJDK` `jdb` exit code: runtime or debugger error.
pub const EXIT_ERROR: u8 = 1;
/// `OpenJDK` `jdb` exit code: invalid command-line option or missing argument.
pub const EXIT_CMDERR: u8 = 2;

const HELP_TEXT: &str = "\
Usage: jdb <options> <class> <arguments>

where options include:
    -? -h --help -help print this help message and exit
    -version          print version information and exit
    -sourcepath <directories separated by path separator>
                      directories in which to look for source files
    -attach <address>
                      attach to a running VM at the specified address using standard connector
    -listen <address>
                      wait for a running VM to connect at the specified address using standard connector
    -listenany
                      wait for a running VM to connect at any available address using standard connector
    -launch
                      launch VM immediately instead of waiting for 'run' command
    -listconnectors   list the connectors available in this VM
    -connect <connector-name>:<name1>=<value1>,...
                      connect to target VM using named connector with listed argument values
    -dbgtrace [flags] print info for debugging jdb
    -trackallthreads  Track all threads, including virtual threads.
    -tclient          run the application in the client compiler
    -tserver          run the application in the server compiler
    -R<option>        forward <option> to debuggee process if launched by jdb, otherwise ignored
    --java <path>     override the Java VM launcher executable path

options forwarded to debuggee process if launched by jdb (shorthand instead of using -R):
    -v -verbose[:class|gc|jni]
                      turn on verbose mode
    -D<name>=<value>  set a system property
    -classpath <directories>
    -cp <directories> list directories in which to look for classes
    -X<option>        non-standard target VM option

<class> is the name of the class to begin debugging
<arguments> are the arguments passed to the main() method of <class>

For command help type 'help' at jdb prompt
";

const CONNECTORS_TEXT: &str = "\n  Connector: com.sun.jdi.SocketAttach  Transport: dt_socket
    description: Attaches by socket to other VMs

    Argument: timeout (no default)
    description: Timeout while waiting to attach

    Argument: hostname Default value: localhost
    description: Machine name to which to attach for VM connections

    Argument: port (no default)
    description: Port number to which to attach for VM connections

  Connector: com.sun.jdi.SocketListen  Transport: dt_socket
    description: Accepts socket connections initiated by other VMs

    Argument: timeout (no default)
    description: Timeout while waiting for connection

    Argument: port (no default)
    description: Port number at which to listen for VM connections

    Argument: localAddress (no default)
    description: Local address that the listener binds to

  Connector: com.sun.jdi.CommandLineLaunch  Transport: dt_socket
    description: Launches target using Java VM command line and attaches to it

    Argument: home (no default)
    description: Home directory of the SDK or runtime environment used to launch the application

    Argument: options (no default)
    description: Launched VM options

    Required Argument: main (no default)
    description: Main class and arguments, or if -jar is an option, the main jar file and arguments

    Argument: suspend Default value: true
    description: All threads will be suspended before execution of main

    Required Argument: vmexec Default value: java
    description: Name of the Java VM launcher

    Argument: includevirtualthreads Default value: n
    description: List of all threads includes virtual threads as well as platform threads.

  Connector: com.sun.jdi.RawCommandLineLaunch  Transport: dt_socket
    description: Launches target using user-specified command line and attaches to it

    Required Argument: command (no default)
    description: Raw command to start the debugged application VM

    Required Argument: address (no default)
    description: Address from which to listen for a connection after the raw command is run
";

const INTERACTIVE_HELP_TEXT: &str = "\
** command list **
connectors                -- list available connectors and transports in this VM

run [class [args]]        -- start execution of application's main class

threads [threadgroup]     -- list threads in threadgroup. Use current threadgroup if none specified.
thread <thread id>        -- set default thread
suspend [thread id(s)]    -- suspend threads (default: all)
resume [thread id(s)]     -- resume threads (default: all)
where [<thread id> | all] -- dump a thread's stack
wherei [<thread id> | all]-- dump a thread's stack, with pc info
up [n frames]             -- move up a thread's stack
down [n frames]           -- move down a thread's stack
kill <thread id> <expr>   -- kill a thread with the given exception object
interrupt <thread id>     -- interrupt a thread

print <expr>              -- print value of expression
dump <expr>               -- print all object information
eval <expr>               -- evaluate expression (same as print)
set <lvalue> = <expr>     -- assign new value to field/variable/array element
locals                    -- print all local variables in current stack frame

classes                   -- list currently known classes
class <class id>          -- show details of named class
methods <class id>        -- list a class's methods
fields <class id>         -- list a class's fields

threadgroups              -- list threadgroups
threadgroup <name>        -- set current threadgroup to <name>
threadgroup               -- set current threadgroup back to the top level threadgroup

stop [go|thread] [<thread_id>] <at|in> <location>
                          -- set a breakpoint
clear <class id>.<method>[(argument_type,...)]
                          -- clear a breakpoint in a method
clear <class id>:<line>   -- clear a breakpoint at a line
clear                     -- list breakpoints
catch [uncaught|caught|all] <class id>|<class pattern>
                          -- break when specified exception occurs
ignore [uncaught|caught|all] <class id>|<class pattern>
                          -- cancel 'catch' for the specified exception
watch [access|all] <class id>.<field name>
                          -- watch access/modifications to a field
unwatch [access|all] <class id>.<field name>
                          -- discontinue watching access/modifications to a field
trace [go] methods [thread]
                          -- trace method entries and exits
trace [go] method exit | exits [thread]
                          -- trace method exits
untrace [methods]         -- stop tracing method entries and/or exits
step                      -- execute current line
step up                   -- execute until the current method returns to its caller
stepi                     -- execute current instruction
next                      -- step one line (step OVER calls)
cont                      -- continue execution from breakpoint

list [line number|method] -- print source code
use (or sourcepath) [source file path]
                          -- display or change the source path
exclude [<class pattern>, ... | \"none\"]
                          -- do not report step or method events for specified classes
classpath                 -- print classpath info from target VM

monitor <command>         -- execute command each time the program stops
monitor                   -- list monitors
unmonitor <monitor#>      -- delete a monitor
read <filename>           -- read and execute a command file

lock <expr>               -- print lock info for an object
threadlocks [thread id]   -- print lock info for a thread

pop                       -- pop the stack through and including the current frame
reenter                   -- same as pop, but current frame is reentered
redefine <class id> <class file name>
                          -- redefine the code for a class

disablegc <expr>          -- prevent garbage collection of an object
enablegc <expr>           -- permit garbage collection of an object

!!                        -- repeat last command
<n> <command>             -- repeat command n times
repeat                    -- show whether empty command repetition is enabled
repeat <on|off>           -- enable/disable empty command repetition
# <command>               -- discard (no-op)
help (or ?)               -- list commands
dbgtrace [flag]           -- same as dbgtrace command line option
version                   -- print version information
exit (or quit)            -- exit debugger
";

/// Selected connection strategy parsed from CLI options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectMode {
    /// Launch a target JVM (immediately if `launch_immediately` is true, else on `run`).
    Launch {
        /// Whether `-launch` was specified.
        launch_immediately: bool,
        /// Suspend VM at startup (`suspend=y`).
        suspend: bool,
    },
    /// Attach to a listening JVM over `dt_socket`.
    Attach {
        /// Target `host:port` or `port`.
        address: String,
        /// Optional connection timeout in milliseconds.
        timeout_ms: Option<u64>,
    },
    /// Listen for an incoming JVM connection over `dt_socket`.
    Listen {
        /// Bind address (`host:port`, `*:port`, `port`, or empty for `-listenany`).
        address: String,
        /// Optional accept timeout in milliseconds.
        timeout_ms: Option<u64>,
    },
}

/// Top-level CLI action determined by command-line flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CliAction {
    /// Start an interactive debugging session.
    #[default]
    Debug,
    /// Print help text and exit.
    Help,
    /// Print version string and exit.
    Version,
    /// Print available connectors and exit.
    ListConnectors,
}

/// Parsed `jdb` command-line options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliOptions {
    /// Top-level CLI action.
    pub action: CliAction,
    /// Connection mode.
    pub mode: ConnectMode,
    /// Optional `-sourcepath` string.
    pub sourcepath: Option<String>,
    /// Optional `--java` override binary path.
    pub java_bin: Option<PathBuf>,
    /// Debug trace flag mask (`-dbgtrace`).
    pub dbgtrace: u32,
    /// Track virtual threads (`-trackallthreads`).
    pub track_all_threads: bool,
    /// JVM options forwarded when launching a target VM.
    pub vm_options: Vec<String>,
    /// Main class to launch (if any).
    pub main_class: Option<String>,
    /// Arguments passed to `main(String[])`.
    pub main_args: Vec<String>,
}

impl Default for CliOptions {
    fn default() -> Self {
        Self {
            action: CliAction::Debug,
            mode: ConnectMode::Launch {
                launch_immediately: false,
                suspend: true,
            },
            sourcepath: None,
            java_bin: None,
            dbgtrace: 0,
            track_all_threads: false,
            vm_options: Vec::new(),
            main_class: None,
            main_args: Vec::new(),
        }
    }
}

/// Parses `OpenJDK`-compatible `jdb` CLI arguments (excluding `argv[0]`).
///
/// # Errors
/// Returns [`Error::InvalidOption`] if an unknown flag or missing option value is encountered.
pub fn parse_args(args: &[String]) -> Result<CliOptions> {
    let mut opts = CliOptions::default();
    let mut i = 0usize;

    while let Some(arg) = args.get(i) {
        if !arg.starts_with('-') {
            opts.main_class = Some(arg.clone());
            if let Some(rest) = args.get(i + 1..) {
                opts.main_args = rest.to_vec();
            }
            break;
        }
        if parse_single_option(arg, args, &mut i, &mut opts)? {
            return Ok(opts);
        }
        i += 1;
    }

    Ok(opts)
}

fn parse_single_option(
    arg: &str,
    args: &[String],
    i: &mut usize,
    opts: &mut CliOptions,
) -> Result<bool> {
    match arg {
        "-?" | "-h" | "-help" | "--help" => {
            opts.action = CliAction::Help;
            return Ok(true);
        }
        "-version" | "--version" => {
            opts.action = CliAction::Version;
            return Ok(true);
        }
        "-listconnectors" => {
            opts.action = CliAction::ListConnectors;
            return Ok(true);
        }
        "-sourcepath" => opts.sourcepath = Some(next_arg(args, i, "-sourcepath")?),
        "-attach" => {
            opts.mode = ConnectMode::Attach {
                address: next_arg(args, i, "-attach")?,
                timeout_ms: None,
            };
        }
        "-listen" => {
            opts.mode = ConnectMode::Listen {
                address: next_arg(args, i, "-listen")?,
                timeout_ms: None,
            };
        }
        "-listenany" => {
            opts.mode = ConnectMode::Listen {
                address: String::new(),
                timeout_ms: None,
            };
        }
        "-launch" => {
            opts.mode = ConnectMode::Launch {
                launch_immediately: true,
                suspend: true,
            };
        }
        "-connect" => {
            let spec = next_arg(args, i, "-connect")?;
            apply_connect_spec(&spec, opts)?;
        }
        "-dbgtrace" => {
            if let Some(next) = args.get(*i + 1)
                && let Ok(flags) = parse_u32_flag(next)
            {
                opts.dbgtrace = flags;
                *i += 1;
            } else {
                opts.dbgtrace = 1;
            }
        }
        "-trackallthreads" => opts.track_all_threads = true,
        "-tclient" => opts.vm_options.push("-client".to_string()),
        "-tserver" => opts.vm_options.push("-server".to_string()),
        "-classpath" | "-cp" => {
            let cp = next_arg(args, i, arg)?;
            opts.vm_options.push("-classpath".to_string());
            opts.vm_options.push(cp);
        }
        "-v" | "-verbose" => opts.vm_options.push("-verbose".to_string()),
        "--java" => opts.java_bin = Some(PathBuf::from(next_arg(args, i, "--java")?)),
        other
            if other.starts_with("-verbose:")
                || other.starts_with("-D")
                || other.starts_with("-X") =>
        {
            opts.vm_options.push(other.to_string());
        }
        other if let Some(forwarded) = other.strip_prefix("-R") => {
            if forwarded.is_empty() {
                return Err(Error::InvalidOption(
                    "-R requires a forwarded VM option".to_string(),
                ));
            }
            opts.vm_options.push(forwarded.to_string());
        }
        other => {
            return Err(Error::InvalidOption(format!("invalid option: {other}")));
        }
    }
    Ok(false)
}

fn next_arg(args: &[String], index: &mut usize, flag: &str) -> Result<String> {
    *index += 1;
    args.get(*index)
        .cloned()
        .ok_or_else(|| Error::InvalidOption(format!("option {flag} requires an argument")))
}

fn parse_u32_flag(s: &str) -> std::result::Result<u32, std::num::ParseIntError> {
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16)
    } else {
        s.parse::<u32>()
    }
}

fn apply_connect_spec(spec: &str, opts: &mut CliOptions) -> Result<()> {
    let (connector, raw_kv) = spec.split_once(':').unwrap_or((spec, ""));
    let kv = parse_connector_kv(raw_kv);
    let timeout_ms = kv.get("timeout").and_then(|v| v.parse::<u64>().ok());

    match connector {
        "com.sun.jdi.SocketAttach" => {
            let host = kv.get("hostname").map_or("localhost", String::as_str);
            let port = kv.get("port").ok_or_else(|| {
                Error::InvalidOption("com.sun.jdi.SocketAttach requires port=<port>".to_string())
            })?;
            opts.mode = ConnectMode::Attach {
                address: format!("{host}:{port}"),
                timeout_ms,
            };
        }
        "com.sun.jdi.SocketListen" => {
            let host = kv.get("localAddress").map_or("", String::as_str);
            let port = kv.get("port").map_or("0", String::as_str);
            let address = if host.is_empty() {
                port.to_string()
            } else {
                format!("{host}:{port}")
            };
            opts.mode = ConnectMode::Listen {
                address,
                timeout_ms,
            };
        }
        "com.sun.jdi.CommandLineLaunch" => {
            if let Some(options_str) = kv.get("options") {
                opts.vm_options.extend(split_shell_words(options_str));
            }
            if let Some(main_str) = kv.get("main") {
                let mut words = split_shell_words(main_str).into_iter();
                if let Some(main_cls) = words.next() {
                    opts.main_class = Some(main_cls);
                    opts.main_args = words.collect();
                }
            }
            if let Some(home) = kv.get("home") {
                let vmexec = kv.get("vmexec").map_or("java", String::as_str);
                opts.java_bin = Some(PathBuf::from(home).join("bin").join(vmexec));
            } else if let Some(vmexec) = kv.get("vmexec") {
                opts.java_bin = Some(PathBuf::from(vmexec));
            }
            let suspend = kv
                .get("suspend")
                .is_none_or(|v| !matches!(v.as_str(), "false" | "n" | "no" | "0"));
            if let Some(v) = kv.get("includevirtualthreads")
                && matches!(v.as_str(), "y" | "yes" | "true")
            {
                opts.track_all_threads = true;
            }
            opts.mode = ConnectMode::Launch {
                launch_immediately: true,
                suspend,
            };
        }
        other => {
            return Err(Error::InvalidOption(format!(
                "unsupported connector '{other}'"
            )));
        }
    }
    Ok(())
}

fn parse_connector_kv(input: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut parts = Vec::new();
    for ch in input.chars() {
        match ch {
            '"' => in_quotes = !in_quotes,
            ',' if !in_quotes => {
                parts.push(std::mem::take(&mut cur));
            }
            _ => cur.push(ch),
        }
    }
    if !cur.is_empty() {
        parts.push(cur);
    }
    for part in parts {
        if let Some((k, v)) = part.split_once('=') {
            map.insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    map
}

fn split_shell_words(input: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    for ch in input.chars() {
        match (quote, ch) {
            (Some(q), c) if c == q => quote = None,
            (None, '"' | '\'') => quote = Some(ch),
            (None, c) if c.is_whitespace() => {
                if !current.is_empty() {
                    words.push(std::mem::take(&mut current));
                }
            }
            (_, c) => current.push(c),
        }
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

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
/// Works on all targets including `wasm32-wasip2` (e.g. with [`crate::InMemoryTransport`]).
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
    monitors: Vec<String>,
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
            monitors: Vec::new(),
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
            monitors: Vec::new(),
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
            reason = "native launch installs the target process and writes its startup messages"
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
            reason = "native shutdown forwards the child process output to this writer"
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
            let cmds = self.monitors.clone();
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

    fn cmd_repeat<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        match rest.trim() {
            "" => {
                let state = if self.repeat_enabled { "on" } else { "off" };
                let _ = writeln!(stdout, "Repeat is {state}.");
            }
            "on" => {
                self.repeat_enabled = true;
                let _ = writeln!(stdout, "Repeat is on.");
            }
            "off" => {
                self.repeat_enabled = false;
                let _ = writeln!(stdout, "Repeat is off.");
            }
            other => {
                return Err(Error::InvalidCommand(format!(
                    "Usage: repeat [on|off], got '{other}'"
                )));
            }
        }
        Ok(())
    }

    fn cmd_dbgtrace<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let flags = if rest.trim().is_empty() {
            0
        } else {
            parse_u32_flag(rest.trim())
                .map_err(|_| Error::InvalidCommand(format!("invalid dbgtrace flags '{rest}'")))?
        };
        self.opts.dbgtrace = flags;
        if let Some(session) = &self.session {
            session.client().set_dbgtrace(flags);
        }
        let _ = writeln!(stdout, "dbgtrace flags set to {flags}");
        Ok(())
    }

    fn cmd_sourcepath<W1: Write>(&mut self, rest: &str, stdout: &mut W1) {
        if rest.trim().is_empty() {
            if let Some(session) = &self.session {
                let joined = std::env::join_paths(session.source_paths())
                    .map_or_default(|s| s.to_string_lossy().into_owned());
                let _ = writeln!(stdout, "{joined}");
            } else {
                let _ = writeln!(stdout, "{}", self.opts.sourcepath.as_deref().unwrap_or(""));
            }
        } else {
            self.opts.sourcepath = Some(rest.trim().to_string());
            if let Some(session) = self.session.as_mut() {
                session.set_source_path_str(rest.trim());
            }
        }
    }

    fn cmd_exclude<W1: Write>(&mut self, rest: &str, stdout: &mut W1) {
        let trimmed = rest.trim();
        if trimmed.is_empty() {
            let _ = writeln!(stdout, "{}", self.excludes.join(", "));
            return;
        }
        let new_excludes = if trimmed.eq_ignore_ascii_case("none") || trimmed == "\"none\"" {
            Vec::new()
        } else {
            trimmed
                .split([',', ' '])
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .collect()
        };
        self.excludes.clone_from(&new_excludes);
        if let Some(session) = self.session.as_mut() {
            session.set_exclude_patterns(new_excludes);
        }
    }

    fn cmd_monitor<W1: Write>(&mut self, rest: &str, stdout: &mut W1) {
        if rest.trim().is_empty() {
            for (idx, cmd) in self.monitors.iter().enumerate() {
                let _ = writeln!(stdout, "{}: {cmd}", idx + 1);
            }
        } else {
            self.monitors.push(rest.trim().to_string());
        }
    }

    fn cmd_unmonitor<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let num = rest
            .trim()
            .parse::<usize>()
            .map_err(|_| Error::InvalidCommand("Usage: unmonitor <monitor#>".to_string()))?;
        if num == 0 || num > self.monitors.len() {
            return Err(Error::NotFound(format!("monitor #{num} not found")));
        }
        let removed = self.monitors.remove(num - 1);
        let _ = writeln!(stdout, "Unmonitoring {num}: {removed}");
        Ok(())
    }

    fn cmd_read<W1: Write, W2: Write>(
        &mut self,
        rest: &str,
        stdout: &mut W1,
        stderr: &mut W2,
    ) -> Result<()> {
        let path = rest.trim();
        if path.is_empty() {
            return Err(Error::InvalidCommand("Usage: read <filename>".to_string()));
        }
        let content = std::fs::read_to_string(path)?;
        for line in content.lines() {
            if self.should_exit {
                break;
            }
            self.execute_line(line, stdout, stderr);
        }
        Ok(())
    }

    fn cmd_run<W1: Write, W2: Write>(
        &mut self,
        rest: &str,
        stdout: &mut W1,
        stderr: &mut W2,
    ) -> Result<()> {
        if self.session.is_none() {
            let mut words = split_shell_words(rest).into_iter();
            let override_class = words.next();
            let override_args: Vec<String> = words.collect();
            let display_class = override_class
                .as_deref()
                .or(self.opts.main_class.as_deref())
                .unwrap_or("");
            let _ = writeln!(stdout, "run {display_class}");
            self.launch_target(override_class, override_args, true, stdout)?;
        }
        {
            let session = self.require_session_mut()?;
            session.cont()?;
        }
        self.wait_and_run_monitors(stdout, stderr)
    }

    fn cmd_cont<W1: Write, W2: Write>(&mut self, stdout: &mut W1, stderr: &mut W2) -> Result<()> {
        {
            let session = self.require_session_mut()?;
            session.cont()?;
        }
        self.wait_and_run_monitors(stdout, stderr)
    }

    fn cmd_step<W1: Write, W2: Write>(
        &mut self,
        rest: &str,
        stdout: &mut W1,
        stderr: &mut W2,
    ) -> Result<()> {
        let depth = match rest.trim() {
            "" => StepDepth::Into,
            "up" => StepDepth::Out,
            other => {
                return Err(Error::InvalidCommand(format!(
                    "Usage: step [up], got '{other}'"
                )));
            }
        };
        {
            let session = self.require_session_mut()?;
            session.step(StepSize::Line, depth)?;
        }
        self.wait_and_run_monitors(stdout, stderr)
    }

    fn cmd_stepi<W1: Write, W2: Write>(&mut self, stdout: &mut W1, stderr: &mut W2) -> Result<()> {
        {
            let session = self.require_session_mut()?;
            session.step(StepSize::Min, StepDepth::Into)?;
        }
        self.wait_and_run_monitors(stdout, stderr)
    }

    fn cmd_next<W1: Write, W2: Write>(&mut self, stdout: &mut W1, stderr: &mut W2) -> Result<()> {
        {
            let session = self.require_session_mut()?;
            session.step(StepSize::Line, StepDepth::Over)?;
        }
        self.wait_and_run_monitors(stdout, stderr)
    }

    fn cmd_pop<W1: Write>(&mut self, stdout: &mut W1) -> Result<()> {
        let session = self.require_session_mut()?;
        let (tid, frame) = session.current_frame()?;
        session
            .client()
            .stack_frame_pop_frames(tid, frame.frame_id)?;
        let _ = writeln!(stdout, "Popped frame.");
        Ok(())
    }

    fn cmd_suspend<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let session = self.require_session_mut()?;
        if rest.trim().is_empty() {
            session.client().vm_suspend()?;
            let _ = writeln!(stdout, "All threads suspended.");
        } else {
            for tok in rest.split_whitespace() {
                let tid = parse_id_token(tok)?;
                session.client().thread_suspend(tid)?;
            }
        }
        Ok(())
    }

    fn cmd_resume<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let session = self.require_session_mut()?;
        if rest.trim().is_empty() {
            session.client().vm_resume()?;
            let _ = writeln!(stdout, "All threads resumed.");
        } else {
            for tok in rest.split_whitespace() {
                let tid = parse_id_token(tok)?;
                session.client().thread_resume(tid)?;
            }
        }
        Ok(())
    }

    fn cmd_kill<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let (tid_str, expr_str) = split_first_word(rest)
            .ok_or_else(|| Error::InvalidCommand("Usage: kill <thread id> <expr>".to_string()))?;
        if expr_str.is_empty() {
            return Err(Error::InvalidCommand(
                "Usage: kill <thread id> <expr>".to_string(),
            ));
        }
        let tid = parse_id_token(tid_str)?;
        let session = self.require_session_mut()?;
        let val = session.eval(expr_str)?;
        let exc_id = val.as_object_id().filter(|&id| id != 0).ok_or_else(|| {
            Error::Evaluation("kill expression must evaluate to a Throwable object".to_string())
        })?;
        session.client().thread_stop(tid, exc_id)?;
        let _ = writeln!(stdout, "killed thread 0x{tid:x}");
        Ok(())
    }

    fn cmd_interrupt<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let tid = parse_id_token(rest.trim())?;
        let session = self.require_session_mut()?;
        session.client().thread_interrupt(tid)?;
        let _ = writeln!(stdout, "Interrupted thread 0x{tid:x}");
        Ok(())
    }

    fn cmd_stop<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let trimmed = rest.trim();
        if trimmed.is_empty() {
            self.list_breakpoints(stdout);
            return Ok(());
        }
        let (target, options) = parse_stop_spec(trimmed)?;
        if let Some(session) = self.session.as_mut() {
            match session.set_breakpoint(target.clone(), options)? {
                RequestStatus::Active => {
                    let _ = writeln!(stdout, "Set breakpoint {target}");
                }
                RequestStatus::Deferred => {
                    let _ = writeln!(
                        stdout,
                        "Deferring breakpoint {target}.\nIt will be set after the class is loaded."
                    );
                }
            }
        } else {
            self.pending_breakpoints.push((target.clone(), options));
            let _ = writeln!(
                stdout,
                "Deferring breakpoint {target}.\nIt will be set after the class is loaded."
            );
        }
        Ok(())
    }

    fn cmd_clear<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let trimmed = rest.trim();
        if trimmed.is_empty() {
            self.list_breakpoints(stdout);
            return Ok(());
        }
        let target = parse_breakpoint_target(trimmed)?;
        if let Some(session) = self.session.as_mut() {
            session.clear_breakpoint(&target)?;
            let _ = writeln!(stdout, "Removed: breakpoint {target}");
        } else if let Some(idx) = self
            .pending_breakpoints
            .iter()
            .position(|(t, _)| t == &target)
        {
            self.pending_breakpoints.remove(idx);
            let _ = writeln!(stdout, "Removed: breakpoint {target}");
        } else {
            return Err(Error::NotFound(format!("Not found: breakpoint {target}")));
        }
        Ok(())
    }

    fn list_breakpoints<W1: Write>(&self, stdout: &mut W1) {
        let mut any = false;
        if let Some(session) = &self.session {
            if !session.breakpoints().is_empty() {
                let _ = writeln!(stdout, "Breakpoints set:");
                for bp in session.breakpoints() {
                    let _ = writeln!(stdout, "\tbreakpoint {}", bp.target);
                }
                any = true;
            }
        } else if !self.pending_breakpoints.is_empty() {
            let _ = writeln!(stdout, "Breakpoints set:");
            for (target, _) in &self.pending_breakpoints {
                let _ = writeln!(stdout, "\tbreakpoint {target}");
            }
            any = true;
        }
        if !any {
            let _ = writeln!(stdout, "No breakpoints set.");
        }
    }

    fn cmd_catch<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let (caught, uncaught, pattern) = parse_catch_args(rest)?;
        if let Some(session) = self.session.as_mut() {
            match session.catch_exception(&pattern, caught, uncaught)? {
                RequestStatus::Active => {
                    let _ = writeln!(stdout, "Set catch {pattern}");
                }
                RequestStatus::Deferred => {
                    let _ = writeln!(
                        stdout,
                        "Deferring exception catch {pattern}.\nIt will be set after the class is loaded."
                    );
                }
            }
        } else {
            self.pending_catches
                .push((pattern.clone(), caught, uncaught));
            let _ = writeln!(
                stdout,
                "Deferring exception catch {pattern}.\nIt will be set after the class is loaded."
            );
        }
        Ok(())
    }

    fn cmd_ignore<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let (_, _, pattern) = parse_catch_args(rest)?;
        if let Some(session) = self.session.as_mut() {
            session.ignore_exception(&pattern)?;
            let _ = writeln!(stdout, "Removed: exception catch {pattern}");
        } else if let Some(idx) = self
            .pending_catches
            .iter()
            .position(|(p, _, _)| p == &pattern)
        {
            self.pending_catches.remove(idx);
            let _ = writeln!(stdout, "Removed: exception catch {pattern}");
        } else {
            return Err(Error::NotFound(format!(
                "Not found: exception catch {pattern}"
            )));
        }
        Ok(())
    }

    fn cmd_watch<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let (kind, class_name, field_name) = parse_watch_args(rest)?;
        if let Some(session) = self.session.as_mut() {
            match session.set_watchpoint(&class_name, &field_name, kind)? {
                RequestStatus::Active => {
                    let _ = writeln!(stdout, "Set watchpoint {class_name}.{field_name}");
                }
                RequestStatus::Deferred => {
                    let _ = writeln!(
                        stdout,
                        "Deferring watchpoint {class_name}.{field_name}.\nIt will be set after the class is loaded."
                    );
                }
            }
        } else {
            self.pending_watchpoints
                .push((class_name.clone(), field_name.clone(), kind));
            let _ = writeln!(
                stdout,
                "Deferring watchpoint {class_name}.{field_name}.\nIt will be set after the class is loaded."
            );
        }
        Ok(())
    }

    fn cmd_unwatch<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let (kind, class_name, field_name) = parse_watch_args(rest)?;
        if let Some(session) = self.session.as_mut() {
            session.clear_watchpoint(&class_name, &field_name, kind)?;
            let _ = writeln!(stdout, "Removed: watchpoint {class_name}.{field_name}");
        } else if let Some(idx) = self
            .pending_watchpoints
            .iter()
            .position(|(c, f, _)| c == &class_name && f == &field_name)
        {
            self.pending_watchpoints.remove(idx);
            let _ = writeln!(stdout, "Removed: watchpoint {class_name}.{field_name}");
        } else {
            return Err(Error::NotFound(format!(
                "Not found: watchpoint {class_name}.{field_name}"
            )));
        }
        Ok(())
    }

    fn cmd_trace<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let mut tokens: Vec<&str> = rest.split_whitespace().collect();
        let mut policy = SuspendPolicy::All;
        if tokens.first().copied() == Some("go") {
            policy = SuspendPolicy::None;
            tokens.remove(0);
        }
        let mut exits_only = false;
        let mut thread_id = None;
        match tokens.as_slice() {
            ["methods"] => {}
            ["methods", tid] => thread_id = Some(parse_id_token(tid)?),
            ["method", "exit" | "exits"] => exits_only = true,
            ["method", "exit" | "exits", tid] => {
                exits_only = true;
                thread_id = Some(parse_id_token(tid)?);
            }
            _ => {
                return Err(Error::InvalidCommand(
                    "Usage: trace [go] methods [thread] | trace [go] method exit|exits [thread]"
                        .to_string(),
                ));
            }
        }
        let session = self.require_session_mut()?;
        session.trace_methods(policy, thread_id, exits_only)?;
        let _ = writeln!(stdout, "Method tracing enabled.");
        Ok(())
    }

    fn cmd_untrace<W1: Write>(&mut self, stdout: &mut W1) -> Result<()> {
        let session = self.require_session_mut()?;
        session.untrace_methods();
        let _ = writeln!(stdout, "Method tracing disabled.");
        Ok(())
    }

    fn cmd_threads<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let session = self.require_session_mut()?;
        let filter_group = rest.trim();
        let top_groups = if filter_group.is_empty() {
            if let Some(gid) = session.current_thread_group() {
                vec![gid]
            } else {
                session.client().vm_top_level_thread_groups()?
            }
        } else {
            let all = collect_all_thread_groups(session.client())?;
            all.into_iter()
                .filter(|&gid| {
                    session
                        .client()
                        .thread_group_name(gid)
                        .is_ok_and(|n| n == filter_group)
                })
                .collect()
        };
        for gid in top_groups {
            print_thread_group_recursive(session.client(), gid, stdout)?;
        }
        Ok(())
    }

    fn cmd_thread<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let tid = parse_id_token(rest.trim())?;
        let session = self.require_session_mut()?;
        let all = session.client().vm_all_threads()?;
        if !all.contains(&tid) {
            return Err(Error::NotFound(format!("Thread 0x{tid:x} not found")));
        }
        session.set_current_thread(tid);
        let name = session
            .client()
            .thread_name(tid)
            .unwrap_or_else(|_| format!("0x{tid:x}"));
        let _ = writeln!(stdout, "Current thread set to \"{name}\" (0x{tid:x})");
        Ok(())
    }

    fn cmd_threadgroups<W1: Write>(&mut self, stdout: &mut W1) -> Result<()> {
        let session = self.require_session_mut()?;
        let groups = collect_all_thread_groups(session.client())?;
        for (idx, gid) in groups.into_iter().enumerate() {
            let name = session
                .client()
                .thread_group_name(gid)
                .unwrap_or_else(|_| format!("0x{gid:x}"));
            let _ = writeln!(
                stdout,
                "{}. (java.lang.ThreadGroup)0x{gid:x} {name}",
                idx + 1
            );
        }
        Ok(())
    }

    fn cmd_threadgroup<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let name = rest.trim();
        let session = self.require_session_mut()?;
        if name.is_empty() {
            session.set_current_thread_group(None);
            let _ = writeln!(stdout, "Current threadgroup reset to top-level.");
            return Ok(());
        }
        let groups = collect_all_thread_groups(session.client())?;
        for gid in groups {
            if session
                .client()
                .thread_group_name(gid)
                .is_ok_and(|n| n == name)
            {
                session.set_current_thread_group(Some(gid));
                let _ = writeln!(stdout, "Current threadgroup set to {name}");
                return Ok(());
            }
        }
        Err(Error::NotFound(format!("ThreadGroup '{name}' not found")))
    }

    fn cmd_where<W1: Write>(
        &mut self,
        rest: &str,
        include_bci: bool,
        stdout: &mut W1,
    ) -> Result<()> {
        let target = rest.trim();
        let session = self.require_session_mut()?;
        if target == "all" {
            let threads = session.client().vm_all_threads()?;
            for tid in threads {
                let tname = session
                    .client()
                    .thread_name(tid)
                    .unwrap_or_else(|_| format!("0x{tid:x}"));
                let _ = writeln!(stdout, "{tname}:");
                if let Ok(frames) = session.client().thread_frames(tid, 0, -1) {
                    for (idx, frame) in frames.iter().enumerate() {
                        let line = session.format_stack_frame(idx, frame.location, include_bci);
                        let _ = writeln!(stdout, "{line}");
                    }
                }
            }
            return Ok(());
        }
        let tid = if target.is_empty() {
            session.require_current_thread()?
        } else {
            parse_id_token(target)?
        };
        let frames = session.client().thread_frames(tid, 0, -1)?;
        for (idx, frame) in frames.iter().enumerate() {
            let line = session.format_stack_frame(idx, frame.location, include_bci);
            let _ = writeln!(stdout, "{line}");
        }
        Ok(())
    }

    fn cmd_up_down<W1: Write>(&mut self, rest: &str, up: bool, stdout: &mut W1) -> Result<()> {
        let count = if rest.trim().is_empty() {
            1
        } else {
            rest.trim()
                .parse::<usize>()
                .map_err(|_| Error::InvalidCommand(format!("invalid frame count '{rest}'")))?
        };
        let session = self.require_session_mut()?;
        let new_idx = if up {
            session.frame_up(count)?
        } else {
            session.frame_down(count)?
        };
        if let Ok((_, frame)) = session.current_frame() {
            let formatted = session.format_stack_frame(new_idx, frame.location, false);
            let _ = writeln!(stdout, "{formatted}");
        }
        Ok(())
    }

    fn cmd_locals<W1: Write>(&mut self, stdout: &mut W1) -> Result<()> {
        let session = self.require_session_mut()?;
        let locals = session.locals()?;
        let mut args_printed = false;
        let mut vars_printed = false;
        for local in &locals {
            if local.is_arg {
                if !args_printed {
                    let _ = writeln!(stdout, "Method arguments:");
                    args_printed = true;
                }
                let val_str = session.format_value(&local.value);
                let _ = writeln!(stdout, "{} = {val_str}", local.name);
            }
        }
        for local in &locals {
            if !local.is_arg {
                if !vars_printed {
                    let _ = writeln!(stdout, "Local variables:");
                    vars_printed = true;
                }
                let val_str = session.format_value(&local.value);
                let _ = writeln!(stdout, "{} = {val_str}", local.name);
            }
        }
        if !args_printed && !vars_printed {
            let _ = writeln!(stdout, "No local variables");
        }
        Ok(())
    }

    fn cmd_threadlocks<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let session = self.require_session_mut()?;
        let tid = if rest.trim().is_empty() {
            session.require_current_thread()?
        } else {
            parse_id_token(rest.trim())?
        };
        let tname = session
            .client()
            .thread_name(tid)
            .unwrap_or_else(|_| format!("0x{tid:x}"));
        let _ = writeln!(stdout, "Monitor information for thread {tname}:");
        let owned = session.client().thread_owned_monitors(tid)?;
        if owned.is_empty() {
            let _ = writeln!(stdout, "  Owned monitor: None");
        } else {
            for mon in owned {
                let val_str =
                    session.format_value(&crate::protocol::TaggedValue::Object(mon.object_id));
                let _ = writeln!(stdout, "  Owned monitor: {val_str}");
            }
        }
        let contended = session.client().thread_current_contended_monitor(tid)?;
        if contended.is_null() {
            let _ = writeln!(stdout, "  Not waiting for a monitor");
        } else {
            let val_str =
                session.format_value(&crate::protocol::TaggedValue::Object(contended.object_id));
            let _ = writeln!(stdout, "  Waiting for monitor: {val_str}");
        }
        Ok(())
    }

    fn cmd_lock<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let expr = rest.trim();
        if expr.is_empty() {
            return Err(Error::InvalidCommand("Usage: lock <expr>".to_string()));
        }
        let session = self.require_session_mut()?;
        let val = session.eval(expr)?;
        let oid = val.as_object_id().filter(|&id| id != 0).ok_or_else(|| {
            Error::Evaluation("lock target must be a non-null object".to_string())
        })?;
        let info = session.client().object_monitor_info(oid)?;
        let obj_str = session.format_value(&val);
        let _ = writeln!(stdout, "Monitor information for {obj_str}:");
        if info.owner == 0 {
            let _ = writeln!(stdout, "  Not owned");
        } else {
            let owner_name = session
                .client()
                .thread_name(info.owner)
                .unwrap_or_else(|_| format!("0x{:x}", info.owner));
            let _ = writeln!(
                stdout,
                "  Owned by: {owner_name}, entry count: {}",
                info.entry_count
            );
        }
        if info.waiters.is_empty() {
            let _ = writeln!(stdout, "  No waiters");
        } else {
            for w in info.waiters {
                let wname = session
                    .client()
                    .thread_name(w)
                    .unwrap_or_else(|_| format!("0x{w:x}"));
                let _ = writeln!(stdout, "  Waiting thread: {wname}");
            }
        }
        Ok(())
    }

    fn cmd_print<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let expr = rest.trim();
        if expr.is_empty() {
            return Err(Error::InvalidCommand("Usage: print <expr>".to_string()));
        }
        let session = self.require_session_mut()?;
        let val = session.eval(expr)?;
        let formatted = session.format_value(&val);
        let _ = writeln!(stdout, " {expr} = {formatted}");
        Ok(())
    }

    fn cmd_dump<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let expr = rest.trim();
        if expr.is_empty() {
            return Err(Error::InvalidCommand("Usage: dump <expr>".to_string()));
        }
        let session = self.require_session_mut()?;
        let val = session.eval(expr)?;
        let dumped = session.dump_value(&val)?;
        let _ = writeln!(stdout, " {expr} = {dumped}");
        Ok(())
    }

    fn cmd_set<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let expr = rest.trim();
        if expr.is_empty() {
            return Err(Error::InvalidCommand(
                "Usage: set <lvalue> = <expr>".to_string(),
            ));
        }
        let session = self.require_session_mut()?;
        let val = session.set_expression(expr)?;
        let formatted = session.format_value(&val);
        let lhs = expr.split_once('=').map_or(expr, |(l, _)| l.trim());
        let _ = writeln!(stdout, " {lhs} = {formatted}");
        Ok(())
    }

    fn cmd_classes<W1: Write>(&mut self, stdout: &mut W1) -> Result<()> {
        let session = self.require_session_mut()?;
        let classes = session.client().vm_all_classes()?;
        let mut names: Vec<String> = classes
            .into_iter()
            .map(|c| signature_to_type_name(&c.signature))
            .collect();
        names.sort();
        let _ = writeln!(stdout, "** classes list **");
        for name in names {
            let _ = writeln!(stdout, "{name}");
        }
        Ok(())
    }

    fn cmd_class<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let name = rest.trim();
        if name.is_empty() {
            return Err(Error::InvalidCommand("Usage: class <class id>".to_string()));
        }
        let session = self.require_session_mut()?;
        let (_, class_id) = session.find_loaded_class(name)?.ok_or_else(|| {
            Error::NotFound(format!("\"{name}\" is not a valid id or class name."))
        })?;
        let full_name = session.class_name(class_id)?;
        let _ = writeln!(stdout, "Class: {full_name}");
        let mut cur = class_id;
        while let Ok(sup) = session.client().class_superclass(cur)
            && sup != 0
        {
            let sup_name = session.class_name(sup)?;
            let _ = writeln!(stdout, "extends: {sup_name}");
            cur = sup;
        }
        if let Ok(ifaces) = session.client().ref_type_interfaces(class_id) {
            for iface in ifaces {
                if let Ok(inm) = session.class_name(iface) {
                    let _ = writeln!(stdout, "implements: {inm}");
                }
            }
        }
        if let Ok(nested) = session.client().ref_type_nested_types(class_id) {
            for nt in nested {
                if let Ok(nnm) = session.class_name(nt.type_id) {
                    let _ = writeln!(stdout, "nested: {nnm}");
                }
            }
        }
        Ok(())
    }

    fn cmd_methods<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let name = rest.trim();
        if name.is_empty() {
            return Err(Error::InvalidCommand(
                "Usage: methods <class id>".to_string(),
            ));
        }
        let session = self.require_session_mut()?;
        let (_, class_id) = session.find_loaded_class(name)?.ok_or_else(|| {
            Error::NotFound(format!("\"{name}\" is not a valid id or class name."))
        })?;
        let mut cur = class_id;
        let mut visited = Vec::new();
        let _ = writeln!(stdout, "** methods list **");
        while cur != 0 && !visited.contains(&cur) {
            visited.push(cur);
            let cname = session.class_name(cur)?;
            let methods = session.methods_for_class(cur)?;
            for m in methods {
                let params = parse_method_signature(&m.signature)
                    .map_or_else(String::new, |(ps, _)| ps.join(", "));
                let _ = writeln!(stdout, "{cname} {}({params})", m.name);
            }
            cur = session.client().class_superclass(cur).unwrap_or(0);
        }
        Ok(())
    }

    fn cmd_fields<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let name = rest.trim();
        if name.is_empty() {
            return Err(Error::InvalidCommand(
                "Usage: fields <class id>".to_string(),
            ));
        }
        let session = self.require_session_mut()?;
        let (_, class_id) = session.find_loaded_class(name)?.ok_or_else(|| {
            Error::NotFound(format!("\"{name}\" is not a valid id or class name."))
        })?;
        let fields = session.all_fields_for_class(class_id)?;
        let _ = writeln!(stdout, "** fields list **");
        for (decl_cid, field) in fields {
            let ty = signature_to_type_name(&field.signature);
            if decl_cid == class_id {
                let _ = writeln!(stdout, "{ty} {}", field.name);
            } else {
                let owner = session.class_name(decl_cid).unwrap_or_default();
                let _ = writeln!(stdout, "{ty} {} (inherited from {owner})", field.name);
            }
        }
        Ok(())
    }

    fn cmd_list<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let arg = rest.trim();
        let session = self.require_session_mut()?;
        let target_line = if arg.is_empty() {
            None
        } else if let Ok(line_no) = arg.parse::<i32>() {
            Some(line_no)
        } else {
            // Method name inside current class.
            let (_, frame) = session.current_frame()?;
            let methods = session.methods_for_class(frame.location.class_id)?;
            let found = methods
                .into_iter()
                .find(|m| m.name == arg)
                .ok_or_else(|| Error::NotFound(format!("method '{arg}' not found")))?;
            session
                .line_table(frame.location.class_id, found.method_id)
                .and_then(|t| t.lines.first().map(|l| l.line_number))
        };
        let listing = session.list_source(target_line, 4)?;
        let _ = write!(stdout, "{listing}");
        Ok(())
    }

    fn cmd_classpath<W1: Write>(&mut self, stdout: &mut W1) -> Result<()> {
        let session = self.require_session_mut()?;
        let cp = session.client().vm_class_paths()?;
        let _ = writeln!(stdout, "base directory: {}", cp.base_dir);
        let _ = writeln!(stdout, "classpath: [{}]", cp.classpaths.join(", "));
        let _ = writeln!(stdout, "bootclasspath: [{}]", cp.boot_classpaths.join(", "));
        Ok(())
    }

    fn cmd_redefine<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let (class_name, file_path) = split_first_word(rest).ok_or_else(|| {
            Error::InvalidCommand("Usage: redefine <class id> <class file name>".to_string())
        })?;
        if file_path.is_empty() {
            return Err(Error::InvalidCommand(
                "Usage: redefine <class id> <class file name>".to_string(),
            ));
        }
        let bytes = std::fs::read(file_path.trim())?;
        let session = self.require_session_mut()?;
        let sig = class_name_to_signature(class_name);
        let matches = session.client().vm_classes_by_signature(&sig)?;
        let class_id = matches
            .first()
            .map(|c| c.type_id)
            .ok_or_else(|| Error::NotFound(format!("class '{class_name}' is not loaded")))?;
        session
            .client()
            .vm_redefine_classes(&[(class_id, bytes.as_slice())])?;
        session.invalidate_class_cache(class_id);
        let _ = writeln!(stdout, "Redefined class {class_name}");
        Ok(())
    }

    fn cmd_gc_toggle<W1: Write>(
        &mut self,
        rest: &str,
        disable: bool,
        stdout: &mut W1,
    ) -> Result<()> {
        let expr = rest.trim();
        if expr.is_empty() {
            let name = if disable { "disablegc" } else { "enablegc" };
            return Err(Error::InvalidCommand(format!("Usage: {name} <expr>")));
        }
        let session = self.require_session_mut()?;
        let val = session.eval(expr)?;
        let oid = val
            .as_object_id()
            .filter(|&id| id != 0)
            .ok_or_else(|| Error::Evaluation("target must be a non-null object".to_string()))?;
        if disable {
            session.client().object_disable_collection(oid)?;
            let _ = writeln!(stdout, "GC Disabled for {expr}:");
        } else {
            session.client().object_enable_collection(oid)?;
            let _ = writeln!(stdout, "GC Enabled for {expr}:");
        }
        Ok(())
    }
}

fn split_first_word(s: &str) -> Option<(&str, &str)> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return None;
    }
    match trimmed.find(char::is_whitespace) {
        Some(idx) => {
            let first = trimmed.get(..idx)?;
            let rest = trimmed.get(idx..)?.trim();
            Some((first, rest))
        }
        None => Some((trimmed, "")),
    }
}

fn parse_id_token(token: &str) -> Result<u64> {
    let trimmed = token.trim();
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        u64::from_str_radix(hex, 16)
            .map_err(|_| Error::InvalidCommand(format!("invalid hex id '{trimmed}'")))
    } else {
        trimmed
            .parse::<u64>()
            .map_err(|_| Error::InvalidCommand(format!("invalid numeric id '{trimmed}'")))
    }
}

fn parse_stop_spec(rest: &str) -> Result<(BreakpointTarget, BreakpointOptions)> {
    let mut options = BreakpointOptions::default();
    let mut remaining = rest.trim();

    loop {
        let Some((word, after)) = split_first_word(remaining) else {
            return Err(Error::InvalidCommand(
                "Usage: stop [go|thread] [<thread_id>] <at|in> <location>".to_string(),
            ));
        };
        match word {
            "go" => {
                options.suspend_policy = SuspendPolicy::None;
                remaining = after;
            }
            "thread" => {
                options.suspend_policy = SuspendPolicy::EventThread;
                remaining = after;
            }
            "at" | "in" => {
                let target = parse_breakpoint_target(after)?;
                return Ok((target, options));
            }
            other if parse_id_token(other).is_ok() => {
                options.thread_id = Some(parse_id_token(other)?);
                remaining = after;
            }
            _ => {
                return Err(Error::InvalidCommand(
                    "Usage: stop [go|thread] [<thread_id>] <at|in> <location>".to_string(),
                ));
            }
        }
    }
}

fn parse_breakpoint_target(spec: &str) -> Result<BreakpointTarget> {
    let spec = spec.trim();
    if spec.is_empty() {
        return Err(Error::InvalidCommand(
            "missing breakpoint location".to_string(),
        ));
    }
    if let Some((class_name, line_str)) = spec.rsplit_once(':') {
        let line = line_str
            .trim()
            .parse::<i32>()
            .map_err(|_| Error::InvalidCommand(format!("invalid line number '{line_str}'")))?;
        if class_name.trim().is_empty() {
            return Err(Error::InvalidCommand(
                "missing class name in line breakpoint".to_string(),
            ));
        }
        return Ok(BreakpointTarget::Line {
            class_name: class_name.trim().to_string(),
            line,
        });
    }

    let (base, arg_types) = if let Some(lparen) = spec.find('(') {
        let rparen = spec
            .rfind(')')
            .ok_or_else(|| Error::InvalidCommand("missing ')' in method breakpoint".to_string()))?;
        let args_inner = spec
            .get(lparen + 1..rparen)
            .ok_or_else(|| Error::InvalidCommand("invalid method signature".to_string()))?
            .trim();
        let parsed_args = if args_inner.is_empty() {
            Vec::new()
        } else {
            args_inner
                .split(',')
                .map(|s| s.trim().to_string())
                .collect()
        };
        let prefix = spec
            .get(..lparen)
            .ok_or_else(|| Error::InvalidCommand("invalid method prefix".to_string()))?;
        (prefix.trim(), Some(parsed_args))
    } else {
        (spec, None)
    };

    let (class_name, method_name) = base.rsplit_once('.').ok_or_else(|| {
        Error::InvalidCommand(format!(
            "invalid breakpoint location '{spec}'; expected <class>:<line> or <class>.<method>"
        ))
    })?;
    if class_name.is_empty() || method_name.is_empty() {
        return Err(Error::InvalidCommand(format!(
            "invalid method breakpoint '{spec}'"
        )));
    }
    Ok(BreakpointTarget::Method {
        class_name: class_name.to_string(),
        method_name: method_name.to_string(),
        arg_types,
    })
}

fn parse_catch_args(rest: &str) -> Result<(bool, bool, String)> {
    let trimmed = rest.trim();
    if trimmed.is_empty() {
        return Err(Error::InvalidCommand(
            "Usage: catch [uncaught|caught|all] <class id>|<class pattern>".to_string(),
        ));
    }
    if let Some((first, after)) = split_first_word(trimmed)
        && !after.is_empty()
    {
        match first {
            "caught" => return Ok((true, false, after.to_string())),
            "uncaught" => return Ok((false, true, after.to_string())),
            "all" => return Ok((true, true, after.to_string())),
            _ => {}
        }
    }
    Ok((true, true, trimmed.to_string()))
}

fn parse_watch_args(rest: &str) -> Result<(WatchKind, String, String)> {
    let trimmed = rest.trim();
    let (kind, spec) = if let Some((first, after)) = split_first_word(trimmed)
        && !after.is_empty()
    {
        match first {
            "access" => (WatchKind::Access, after),
            "all" => (WatchKind::All, after),
            _ => (WatchKind::Modification, trimmed),
        }
    } else {
        (WatchKind::Modification, trimmed)
    };
    let (class_name, field_name) = spec.rsplit_once('.').ok_or_else(|| {
        Error::InvalidCommand("Usage: watch [access|all] <class id>.<field name>".to_string())
    })?;
    if class_name.is_empty() || field_name.is_empty() {
        return Err(Error::InvalidCommand(format!(
            "invalid watch target '{spec}'"
        )));
    }
    Ok((kind, class_name.to_string(), field_name.to_string()))
}

fn collect_all_thread_groups(client: &JdwpClient) -> Result<Vec<u64>> {
    let top = client.vm_top_level_thread_groups()?;
    let mut out = Vec::new();
    let mut stack = top;
    while let Some(gid) = stack.first().copied() {
        stack.remove(0);
        if out.contains(&gid) {
            continue;
        }
        out.push(gid);
        if let Ok(children) = client.thread_group_children(gid) {
            stack.extend(children.child_groups);
        }
    }
    Ok(out)
}

fn print_thread_group_recursive<W1: Write>(
    client: &JdwpClient,
    group_id: u64,
    stdout: &mut W1,
) -> Result<()> {
    let gname = client
        .thread_group_name(group_id)
        .unwrap_or_else(|_| format!("0x{group_id:x}"));
    let _ = writeln!(stdout, "Group {gname}:");
    let children = client.thread_group_children(group_id)?;
    for tid in children.child_threads {
        let tname = client
            .thread_name(tid)
            .unwrap_or_else(|_| format!("0x{tid:x}"));
        let status_str = client.thread_status(tid).map_or_else(
            |_| "unknown".to_string(),
            |info| {
                if is_thread_suspended(info.suspend_status) {
                    format!("{} (suspended)", info.thread_status)
                } else {
                    info.thread_status.to_string()
                }
            },
        );
        let _ = writeln!(
            stdout,
            "  (java.lang.Thread)0x{tid:x} {tname:<24} {status_str}"
        );
    }
    for sub in children.child_groups {
        print_thread_group_recursive(client, sub, stdout)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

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
