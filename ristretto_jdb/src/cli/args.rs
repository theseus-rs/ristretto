//! `OpenJDK`-compatible `jdb` command-line option types and argument parser.

use crate::error::{Error, Result};
use std::collections::HashMap;
use std::path::PathBuf;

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

pub(super) fn parse_u32_flag(s: &str) -> std::result::Result<u32, std::num::ParseIntError> {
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

pub(super) fn split_shell_words(input: &str) -> Vec<String> {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn vec_s(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn test_parse_args_all_flags_and_connector_edge_cases() {
        let o = parse_args(&vec_s(&[
            "-dbgtrace",
            "-tclient",
            "-tserver",
            "-v",
            "-verbose",
            "-verbose:gc",
            "--java",
            "/opt/jdk/bin/java",
            "Main",
        ]))
        .expect("flags");
        assert_eq!(o.dbgtrace, 1);
        assert_eq!(o.java_bin, Some(PathBuf::from("/opt/jdk/bin/java")));
        assert_eq!(o.main_class.as_deref(), Some("Main"));
        assert_eq!(o.main_args, Vec::<String>::new());
        assert!(o.vm_options.contains(&"-client".to_string()));
        assert!(o.vm_options.contains(&"-server".to_string()));
        assert!(o.vm_options.contains(&"-verbose".to_string()));
        assert!(o.vm_options.contains(&"-verbose:gc".to_string()));

        assert!(parse_args(&vec_s(&["-R"])).is_err());
        assert!(parse_args(&vec_s(&["-sourcepath"])).is_err());
        assert!(parse_args(&vec_s(&["-listen"])).is_err());
        assert!(parse_args(&vec_s(&["-connect"])).is_err());
        assert!(parse_args(&vec_s(&["-cp"])).is_err());

        assert_eq!(parse_u32_flag("0x10").expect("hex"), 16);
        assert_eq!(parse_u32_flag("0X1A").expect("HEX"), 26);

        let launch_vmexec = parse_args(&vec_s(&[
            "-connect",
            "com.sun.jdi.CommandLineLaunch:vmexec=/custom/java,options=\"-ea,-Xmx32m\",main=,includevirtualthreads=n",
        ]))
        .expect("vmexec only");
        assert_eq!(launch_vmexec.java_bin, Some(PathBuf::from("/custom/java")));
        assert_eq!(launch_vmexec.vm_options, vec!["-ea,-Xmx32m"]);
        assert_eq!(launch_vmexec.main_class, None);
        assert!(!launch_vmexec.track_all_threads);

        let listen_kv = parse_args(&vec_s(&[
            "-connect",
            "com.sun.jdi.SocketListen:ignored_no_eq,port=5005",
        ]))
        .expect("listen kv");
        assert_eq!(
            listen_kv.mode,
            ConnectMode::Listen {
                address: "5005".to_string(),
                timeout_ms: None,
            }
        );

        assert_eq!(
            split_shell_words("a   b  'c d'  \"e f\""),
            vec!["a", "b", "c d", "e f"]
        );
    }
}
