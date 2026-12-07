//! `OpenJDK` 25 compatible `serialver` command-line interface.

mod loader;

pub use loader::ClasspathProvider;

use crate::error::Error;
use crate::resolver::{ClassProvider, SerialVerResolver};
use std::io::Write;
use std::path::Path;

/// `OpenJDK` `serialver` exit code: all requested classes resolved successfully.
pub const EXIT_OK: u8 = 0;
/// `OpenJDK` `serialver` exit code: invalid invocation, missing class, or non-serializable class.
pub const EXIT_ERROR: u8 = 1;

const USAGE: &str = "use: serialver [-classpath classpath] [classname...]";

#[derive(Debug)]
struct ParsedArgs {
    classpath: Option<String>,
    class_names: Vec<String>,
}

/// Runs the `OpenJDK` 25 compatible `serialver` CLI with explicit arguments and output streams.
///
/// Returns `0` ([`EXIT_OK`]) when every requested class is serializable and resolved cleanly, or
/// `1` ([`EXIT_ERROR`]) on invalid flags, missing arguments, missing classes, or non-serializable
/// classes.
pub fn run<WOut: Write, WErr: Write>(
    raw_args: &[String],
    stdout: &mut WOut,
    stderr: &mut WErr,
) -> u8 {
    let Some(parsed) = parse_args(raw_args, stderr) else {
        return EXIT_ERROR;
    };
    let provider = ClasspathProvider::from_classpath(parsed.classpath.as_deref());
    execute_with_provider(&parsed.class_names, provider, stdout, stderr)
}

/// Runs the `serialver` CLI using an explicit optional JDK system home directory instead of
/// auto-discovery.
pub fn run_with_system_home<WOut: Write, WErr: Write>(
    raw_args: &[String],
    system_home: Option<&Path>,
    stdout: &mut WOut,
    stderr: &mut WErr,
) -> u8 {
    let Some(parsed) = parse_args(raw_args, stderr) else {
        return EXIT_ERROR;
    };
    let provider = ClasspathProvider::with_system_home(parsed.classpath.as_deref(), system_home);
    execute_with_provider(&parsed.class_names, provider, stdout, stderr)
}

fn parse_args<WErr: Write>(raw_args: &[String], stderr: &mut WErr) -> Option<ParsedArgs> {
    // OpenJDK's native tool launcher strips `-J<flag>` VM passthrough options before `main()`.
    let mut args = Vec::with_capacity(raw_args.len());
    for arg in raw_args {
        if arg == "-J" {
            let _ = writeln!(
                stderr,
                "Error: The -J option should not be followed by a space."
            );
            return None;
        }
        if arg.starts_with("-J") {
            continue;
        }
        args.push(arg.clone());
    }

    if args.is_empty() {
        let _ = writeln!(stderr, "{USAGE}");
        return None;
    }

    let mut classpath: Option<String> = None;
    let mut idx = 0usize;
    while let Some(arg) = args.get(idx) {
        if arg == "-classpath" {
            match args.get(idx + 1) {
                Some(value) if !value.starts_with('-') => {
                    classpath = Some(value.clone());
                    idx += 2;
                }
                _ => {
                    let _ = writeln!(stderr, "Missing argument for -classpath option");
                    let _ = writeln!(stderr, "{USAGE}");
                    return None;
                }
            }
        } else if arg.starts_with('-') {
            let _ = writeln!(stderr, "Invalid flag {arg}.");
            let _ = writeln!(stderr, "{USAGE}");
            return None;
        } else {
            break;
        }
    }

    let class_names = args.get(idx..).unwrap_or_default().to_vec();
    if class_names.is_empty() {
        let _ = writeln!(stderr, "{USAGE}");
        return None;
    }

    Some(ParsedArgs {
        classpath,
        class_names,
    })
}

fn execute_with_provider<P: ClassProvider, WOut: Write, WErr: Write>(
    class_names: &[String],
    provider: P,
    stdout: &mut WOut,
    stderr: &mut WErr,
) -> u8 {
    let resolver = SerialVerResolver::new(provider);
    let mut had_error = false;

    for class_name in class_names {
        match resolver.resolve(class_name) {
            Ok(info) => {
                if let Err(io_err) = writeln!(stdout, "{}", info.format_output()) {
                    let _ = writeln!(stderr, "{io_err}");
                    return EXIT_ERROR;
                }
            }
            Err(Error::NotSerializable(_)) => {
                let _ = writeln!(stderr, "Class {class_name} is not Serializable.");
                had_error = true;
            }
            Err(Error::ClassNotFound(_)) => {
                let _ = writeln!(stderr, "Class {class_name} not found.");
                had_error = true;
            }
            Err(error) => {
                let _ = writeln!(stderr, "{error}");
                had_error = true;
            }
        }
    }

    if had_error { EXIT_ERROR } else { EXIT_OK }
}
