//! `OpenJDK` 25 compatible `jnativescan` command-line interface.

mod argfile;
mod loader;

use crate::error::Error;
use crate::formatter::{write_diagnostics, write_native_access, write_report};
use crate::model::ScanOptions;
use crate::release::{DEFAULT_RELEASE, ReleaseVersion};
use crate::scanner::Scanner;
use std::io::Write;
use std::path::PathBuf;

/// `OpenJDK` `jnativescan` exit code: success.
pub const EXIT_OK: u8 = 0;

/// `OpenJDK` `jnativescan` exit code: error (invalid invocation, missing module, or fatal failure).
pub const EXIT_ERROR: u8 = 1;

/// Java specification version reported by `--version`.
const JAVA_SPEC_VERSION: &str = "25.0.0";

/// Exact message printed to `stdout` when invoked with no arguments.
const USAGE_TEXT: &str = "Use 'jnativescan --help' for help\n";

/// Exact `OpenJDK` 25 `jnativescan --help` text.
const HELP_TEXT: &str = "\
The jnativescan tool can be used to find methods that may access native functionality when
run. This includes restricted method calls and 'native' method declarations.

Option                  Description                                            
------                  -----------                                            
-?, -h, --help          help                                                   
--add-modules <String>  List of root modules to scan                           
--class-path <Path>     The class path as used at runtime                      
--module-path <Path>    The module path as used at runtime                     
--print-native-access   print a comma separated list of modules that may       
                          perform native access operations. ALL-UNNAMED is used
                          to indicate unnamed modules.                         
--release <Version>     The runtime version that will run the application      
--version               Print version information and exit                     
";

/// Platform path-list separator (`;` on Windows, `:` on Unix and WASI).
const PATH_LIST_SEPARATOR: char = if cfg!(windows) { ';' } else { ':' };

#[derive(Debug, Default)]
struct ParsedArgs {
    help: bool,
    version: bool,
    print_native_access: bool,
    class_paths: Vec<PathBuf>,
    module_paths: Option<Vec<PathBuf>>,
    add_modules: Option<Vec<String>>,
    releases: Vec<String>,
    positional: Vec<String>,
}

/// Run the `OpenJDK` 25 compatible `jnativescan` CLI with explicit arguments and output streams.
///
/// Returns `0` ([`EXIT_OK`]) on success or `1` ([`EXIT_ERROR`]) on usage, option, or scan errors.
pub fn run<WOut: Write, WErr: Write>(
    raw_args: &[String],
    stdout: &mut WOut,
    stderr: &mut WErr,
) -> u8 {
    if raw_args.is_empty() {
        let _ = stdout.write_all(USAGE_TEXT.as_bytes());
        return EXIT_ERROR;
    }

    let expanded = match argfile::expand_args(raw_args) {
        Ok(args) => args,
        Err(err) => {
            print_error(stderr, &err.to_string());
            return EXIT_ERROR;
        }
    };

    let parsed = match parse_args(&expanded) {
        Ok(parsed) => parsed,
        Err(message) => {
            print_error(stderr, &message);
            return EXIT_ERROR;
        }
    };

    if !parsed.positional.is_empty() {
        print_error(stderr, "jnativescan does not accept positional arguments");
        return EXIT_ERROR;
    }

    if parsed.help {
        if let Err(err) = stdout.write_all(HELP_TEXT.as_bytes()) {
            print_error(stderr, &err.to_string());
            return EXIT_ERROR;
        }
        return EXIT_OK;
    }

    if parsed.version {
        if let Err(err) = writeln!(stdout, "{JAVA_SPEC_VERSION}") {
            print_error(stderr, &err.to_string());
            return EXIT_ERROR;
        }
        return EXIT_OK;
    }

    if parsed.releases.len() > 1 {
        print_error(
            stderr,
            "Found multiple arguments for option release, but you asked for only one",
        );
        return EXIT_ERROR;
    }

    let release = match parsed.releases.first() {
        Some(raw) => match ReleaseVersion::parse_supported(raw) {
            Ok(ver) => match ver.validated_release() {
                Ok(rel) => rel,
                Err(err) => {
                    print_error(stderr, &err.to_string());
                    return EXIT_ERROR;
                }
            },
            Err(err) => {
                print_error(stderr, &err.to_string());
                return EXIT_ERROR;
            }
        },
        None => DEFAULT_RELEASE,
    };

    match execute_scan(&parsed, release, stdout, stderr) {
        Ok(()) => EXIT_OK,
        Err(err) => {
            print_error(stderr, &err.to_string());
            EXIT_ERROR
        }
    }
}

fn execute_scan<WOut: Write, WErr: Write>(
    parsed: &ParsedArgs,
    release: u16,
    stdout: &mut WOut,
    stderr: &mut WErr,
) -> Result<(), Error> {
    let sources = loader::load_sources(
        &parsed.class_paths,
        parsed.module_paths.as_deref().unwrap_or(&[]),
        parsed.add_modules.as_deref().unwrap_or(&[]),
        release,
    )?;

    let options =
        ScanOptions::for_release(release).with_print_native_access(parsed.print_native_access);
    let scanner = Scanner::new(options)?;
    let report = scanner.scan_sources(&sources)?;

    if parsed.print_native_access {
        write_native_access(&report, stdout)?;
    } else {
        write_report(&report, stdout)?;
        let _ = write_diagnostics(&report, stderr);
    }

    Ok(())
}

fn print_error<WErr: Write>(stderr: &mut WErr, message: &str) {
    let _ = writeln!(stderr, "ERROR: {message}");
}

fn parse_args(args: &[String]) -> Result<ParsedArgs, String> {
    let mut parsed = ParsedArgs::default();
    let mut index = 0;
    let mut after_double_dash = false;

    while let Some(arg) = args.get(index) {
        index += 1;

        if after_double_dash {
            parsed.positional.push(arg.clone());
            continue;
        }

        if arg == "--" {
            after_double_dash = true;
            continue;
        }

        if matches!(arg.as_str(), "-?" | "-h" | "--help") {
            parsed.help = true;
            continue;
        }

        if arg == "--version" {
            parsed.version = true;
            continue;
        }

        if arg == "--print-native-access" {
            parsed.print_native_access = true;
            continue;
        }

        if let Some(val) = consume_option_value(arg, "--class-path", args, &mut index)? {
            push_path_list(&val, &mut parsed.class_paths);
            continue;
        }

        if let Some(val) = consume_option_value(arg, "--module-path", args, &mut index)? {
            let paths = parsed.module_paths.get_or_insert_with(Vec::new);
            push_path_list(&val, paths);
            continue;
        }

        if let Some(val) = consume_option_value(arg, "--add-modules", args, &mut index)? {
            let modules = parsed.add_modules.get_or_insert_with(Vec::new);
            push_comma_list(&val, modules);
            continue;
        }

        if let Some(val) = consume_option_value(arg, "--release", args, &mut index)? {
            // Validate syntax eagerly during option parsing, matching joptsimple ValueConverter.
            if let Err(err) = ReleaseVersion::parse(&val) {
                return Err(err.to_string());
            }
            parsed.releases.push(val);
            continue;
        }

        if let Some(rest) = arg.strip_prefix("--") {
            let name = rest.split_once('=').map_or(rest, |(n, _)| n);
            return Err(format!(
                "Parsing options failed: {name} is not a recognized option"
            ));
        }

        if let Some(rest) = arg.strip_prefix('-')
            && !rest.is_empty()
        {
            return Err(format!(
                "Parsing options failed: {rest} is not a recognized option"
            ));
        }

        parsed.positional.push(arg.clone());
    }

    if !parsed.help && parsed.module_paths.is_some() && parsed.add_modules.is_none() {
        return Err("Parsing options failed: Missing required option(s) [add-modules]".to_string());
    }

    Ok(parsed)
}

fn consume_option_value(
    arg: &str,
    long_flag: &str,
    args: &[String],
    index: &mut usize,
) -> Result<Option<String>, String> {
    let bare_name = long_flag.trim_start_matches('-');
    if arg == long_flag {
        if let Some(next) = args.get(*index) {
            *index += 1;
            return Ok(Some(next.clone()));
        }
        return Err(format!(
            "Parsing options failed: Option {bare_name} requires an argument"
        ));
    }

    if let Some(rest) = arg.strip_prefix(long_flag)
        && let Some(val) = rest.strip_prefix('=')
    {
        return Ok(Some(val.to_string()));
    }

    Ok(None)
}

fn push_path_list(raw: &str, out: &mut Vec<PathBuf>) {
    for part in raw.split(PATH_LIST_SEPARATOR) {
        if !part.is_empty() {
            out.push(normalize_cli_path(part));
        }
    }
}

/// Convert a CLI or manifest path string into a [`PathBuf`] normalized for the host platform,
/// matching `java.nio.file.Path.of()` separator rendering on Windows.
pub(crate) fn normalize_cli_path(raw: &str) -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(normalize_windows_path(raw))
    } else {
        PathBuf::from(raw)
    }
}

fn normalize_windows_path(raw: &str) -> String {
    let replaced = raw.replace('/', "\\");
    let is_unc = replaced.starts_with("\\\\");
    let mut out = String::with_capacity(replaced.len());
    let mut prev_sep = false;

    for (idx, ch) in replaced.chars().enumerate() {
        if ch == '\\' {
            if (idx < 2 && is_unc) || !prev_sep {
                out.push(ch);
                prev_sep = true;
            }
        } else {
            out.push(ch);
            prev_sep = false;
        }
    }

    let is_drive_root =
        matches!(out.as_bytes(), [drive, b':', b'\\'] if drive.is_ascii_alphabetic());
    if out.len() > 1 && !is_drive_root && !(is_unc && out.len() == 2) && out.ends_with('\\') {
        out.pop();
    }

    out
}

fn push_comma_list(raw: &str, out: &mut Vec<String>) {
    for part in raw.split(',') {
        if !part.is_empty() {
            out.push(part.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::normalize_windows_path;

    #[test]
    fn test_normalize_windows_path() {
        assert_eq!(
            normalize_windows_path("/nonexistent/no-such.jar"),
            r"\nonexistent\no-such.jar"
        );
        assert_eq!(normalize_windows_path("/"), r"\");
        assert_eq!(normalize_windows_path("C:/"), r"C:\");
        assert_eq!(normalize_windows_path("C://foo//bar/"), r"C:\foo\bar");
        assert_eq!(
            normalize_windows_path("//server/share/dir/app.jar"),
            r"\\server\share\dir\app.jar"
        );
        assert_eq!(normalize_windows_path("lib/dep.jar"), r"lib\dep.jar");
        assert_eq!(normalize_windows_path(""), "");
    }
}
