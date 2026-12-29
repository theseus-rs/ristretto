//! `OpenJDK`-compatible `jmod` command-line interface.

mod argfile;

use crate::module_info::encode_hex;
use crate::{
    CompressionLevel, CreateOptions, EntryTimestamp, Error, ExcludePattern, HashOptions,
    JmodArchive, WarnIfResolved, create_jmod, hash_modules, validate_module_version,
};
use std::io::Write;
use std::path::PathBuf;

/// `OpenJDK` `jmod` exit code: success.
pub const EXIT_OK: u8 = 0;
/// `OpenJDK` `jmod` exit code: processing or archive error.
pub const EXIT_ERROR: u8 = 1;
/// `OpenJDK` `jmod` exit code: bad command-line option or missing argument.
pub const EXIT_CMDERR: u8 = 2;
/// `OpenJDK` `jmod` exit code: system or output stream error.
pub const EXIT_SYSERR: u8 = 3;
/// `OpenJDK` `jmod` exit code: unexpected I/O or container error.
pub const EXIT_ABNORMAL: u8 = 4;

const JAVA_SPEC_VERSION: &str = "25.0.0";

const SHORT_USAGE: &str = "\
Usage: jmod (create|extract|list|describe|hash) <OPTIONS> <jmod-file>
use --help for a list of possible options
";

const HELP_TEXT: &str = "\
Usage: jmod (create|extract|list|describe|hash) <OPTIONS> <jmod-file>

Main operation modes:
  create    - Creates a new jmod archive
  extract   - Extracts all the files from the archive
  list      - Prints the names of all the entries
  describe  - Prints the module details
  hash      - Records hashes of tied modules.

 Option                              Description
 ------                              -----------
  -?, -h, --help                      Print this help message
  --class-path <path>                 Application jar files|dir containing
                                        classes
  --cmds <path>                       Location of native commands
  --compress <compress>               Compression to use when creating the
                                        JMOD archive. Accepted values are:
                                        zip-[0-9], where zip-0 provides no
                                        compression, and zip-9 provides the
                                        best compression. Default is zip-6.
  --config <path>                     Location of user-editable config files
  --date <date>                       Date and time for the timestamps of
                                        entries, specified in ISO-8601
                                        extended offset date-time with
                                        optional time-zone format, e.g.
                                        \"2022-02-12T12:30:00-05:00\"
  --dir <path>                        Target directory for extract
  --dry-run                           Dry run of hash mode
  --exclude <pattern-list>            Exclude files matching the supplied
                                        comma separated pattern list, each
                                        element using one the following
                                        forms: <glob-pattern>, glob:<glob-
                                        pattern> or regex:<regex-pattern>
  --hash-modules <regex-pattern>      Compute and record hashes to tie a
                                        packaged module with modules
                                        matching the given <regex-pattern>
                                        and depending upon it directly or
                                        indirectly. The hashes are recorded
                                        in the JMOD file being created, or a
                                        JMOD file or modular JAR on the
                                        module path specified the jmod hash
                                        command.
  --header-files <path>               Location of header files
  --help-extra                        Print help on extra options
  --legal-notices <path>              Location of legal notices
  --libs <path>                       Location of native libraries
  --main-class <String: class-name>   Main class
  --man-pages <path>                  Location of man pages
  --module-version <module-version>   Module version
  -p, --module-path <path>            Module path
  --target-platform <String: target-  Target platform
    platform>
  --version                           Version information
  @<filename>                         Read options from the specified file
";

const HELP_EXTRA_TEXT: &str = "\
Usage: jmod (create|extract|list|describe|hash) <OPTIONS> <jmod-file>

Main operation modes:
  create    - Creates a new jmod archive
  extract   - Extracts all the files from the archive
  list      - Prints the names of all the entries
  describe  - Prints the module details
  hash      - Records hashes of tied modules.

 Option                              Description
 ------                              -----------
  -?, -h, --help                      Print this help message
  --class-path <path>                 Application jar files|dir containing
                                        classes
  --cmds <path>                       Location of native commands
  --compress <compress>               Compression to use when creating the
                                        JMOD archive. Accepted values are:
                                        zip-[0-9], where zip-0 provides no
                                        compression, and zip-9 provides the
                                        best compression. Default is zip-6.
  --config <path>                     Location of user-editable config files
  --date <date>                       Date and time for the timestamps of
                                        entries, specified in ISO-8601
                                        extended offset date-time with
                                        optional time-zone format, e.g.
                                        \"2022-02-12T12:30:00-05:00\"
  --dir <path>                        Target directory for extract
  --do-not-resolve-by-default         Exclude from the default root set of
                                        modules
  --dry-run                           Dry run of hash mode
  --exclude <pattern-list>            Exclude files matching the supplied
                                        comma separated pattern list, each
                                        element using one the following
                                        forms: <glob-pattern>, glob:<glob-
                                        pattern> or regex:<regex-pattern>
  --hash-modules <regex-pattern>      Compute and record hashes to tie a
                                        packaged module with modules
                                        matching the given <regex-pattern>
                                        and depending upon it directly or
                                        indirectly. The hashes are recorded
                                        in the JMOD file being created, or a
                                        JMOD file or modular JAR on the
                                        module path specified the jmod hash
                                        command.
  --header-files <path>               Location of header files
  --help-extra                        Print help on extra options
  --legal-notices <path>              Location of legal notices
  --libs <path>                       Location of native libraries
  --main-class <String: class-name>   Main class
  --man-pages <path>                  Location of man pages
  --module-version <module-version>   Module version
  -p, --module-path <path>            Module path
  --target-platform <String: target-  Target platform
    platform>
  --version                           Version information
  --warn-if-resolved <reason>         Hint for a tool to issue a warning if
                                        the module is resolved. One of
                                        deprecated, deprecated-for-removal,
                                        or incubating
  @<filename>                         Read options from the specified file
";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Mode {
    Create,
    Extract,
    List,
    Describe,
    Hash,
}

#[derive(Debug)]
enum Action {
    Help,
    HelpExtra,
    Version,
    Execute(Box<ParsedCommand>),
}

#[derive(Debug)]
struct ParsedCommand {
    mode: Mode,
    jmod_file: Option<PathBuf>,
    dir: Option<PathBuf>,
    dry_run: bool,
    create: CreateOptions,
}

enum ParseFailure {
    WithUsage(String),
    Plain(String),
}

/// Run the `OpenJDK`-compatible `jmod` CLI with explicit arguments and output streams.
///
/// Returns an `OpenJDK` `jmod` process exit code (`0` = OK, `1` = error, `2` = CLI error, `3` =
/// system error, `4` = abnormal/container error).
pub fn run<WOut: Write, WErr: Write>(
    raw_args: &[String],
    stdout: &mut WOut,
    stderr: &mut WErr,
) -> u8 {
    if raw_args.is_empty() {
        let _ = writeln!(
            stderr,
            "Error: one of create, extract, list, describe, or hash must be specified"
        );
        let _ = stderr.write_all(SHORT_USAGE.as_bytes());
        return EXIT_CMDERR;
    }

    let expanded = match argfile::expand_args(raw_args) {
        Ok(args) => args,
        Err(error) => {
            let _ = writeln!(stderr, "Error: {error}");
            return EXIT_CMDERR;
        }
    };

    let action = match parse_args(&expanded) {
        Ok(action) => action,
        Err(ParseFailure::WithUsage(message)) => {
            let _ = writeln!(stderr, "Error: {message}");
            let _ = stderr.write_all(SHORT_USAGE.as_bytes());
            return EXIT_CMDERR;
        }
        Err(ParseFailure::Plain(message)) => {
            let _ = writeln!(stderr, "Error: {message}");
            return EXIT_CMDERR;
        }
    };

    match action {
        Action::Help => write_stdout(stdout, stderr, HELP_TEXT.as_bytes()),
        Action::HelpExtra => write_stdout(stdout, stderr, HELP_EXTRA_TEXT.as_bytes()),
        Action::Version => {
            let line = format!("{JAVA_SPEC_VERSION}\n");
            write_stdout(stdout, stderr, line.as_bytes())
        }
        Action::Execute(cmd) => execute_command(&cmd, stdout, stderr),
    }
}

fn write_stdout<WOut: Write, WErr: Write>(
    stdout: &mut WOut,
    stderr: &mut WErr,
    bytes: &[u8],
) -> u8 {
    if let Err(io_err) = stdout.write_all(bytes) {
        let _ = writeln!(stderr, "Error: {io_err}");
        return EXIT_SYSERR;
    }
    EXIT_OK
}

fn execute_command<WOut: Write, WErr: Write>(
    cmd: &ParsedCommand,
    stdout: &mut WOut,
    stderr: &mut WErr,
) -> u8 {
    match cmd.mode {
        Mode::List => execute_list(cmd, stdout, stderr),
        Mode::Describe => execute_describe(cmd, stdout, stderr),
        Mode::Extract => execute_extract(cmd, stderr),
        Mode::Create => execute_create(cmd, stderr),
        Mode::Hash => execute_hash(cmd, stdout, stderr),
    }
}

fn execute_list<WOut: Write, WErr: Write>(
    cmd: &ParsedCommand,
    stdout: &mut WOut,
    stderr: &mut WErr,
) -> u8 {
    let Some(path) = &cmd.jmod_file else {
        let _ = writeln!(stderr, "Error: jmod-file must be specified");
        let _ = stderr.write_all(SHORT_USAGE.as_bytes());
        return EXIT_CMDERR;
    };
    if !path.exists() {
        let _ = writeln!(stderr, "Error: no jmod file found: {}", path.display());
        return EXIT_CMDERR;
    }
    let archive = match JmodArchive::open(path) {
        Ok(archive) => archive,
        Err(err) => return report_runtime_error(stderr, &err),
    };
    let names = match archive.entry_names() {
        Ok(names) => names,
        Err(err) => return report_runtime_error(stderr, &err),
    };
    let mut buf = String::new();
    for name in names {
        buf.push_str(&name);
        buf.push('\n');
    }
    write_stdout(stdout, stderr, buf.as_bytes())
}

fn execute_describe<WOut: Write, WErr: Write>(
    cmd: &ParsedCommand,
    stdout: &mut WOut,
    stderr: &mut WErr,
) -> u8 {
    let Some(path) = &cmd.jmod_file else {
        let _ = writeln!(stderr, "Error: jmod-file must be specified");
        let _ = stderr.write_all(SHORT_USAGE.as_bytes());
        return EXIT_CMDERR;
    };
    if !path.exists() {
        let _ = writeln!(stderr, "Error: no jmod file found: {}", path.display());
        return EXIT_CMDERR;
    }
    let mut archive = match JmodArchive::open(path) {
        Ok(archive) => archive,
        Err(err) => return report_runtime_error(stderr, &err),
    };
    let described = match archive.describe() {
        Ok(desc) => desc,
        Err(err) => return report_runtime_error(stderr, &err),
    };
    // OpenJDK JmodTask.describeModule calls `out.println(sb.toString())` where `sb` already ends
    // with `\n`, producing the trailing blank line.
    let output = format!("{described}\n");
    write_stdout(stdout, stderr, output.as_bytes())
}

fn execute_extract<WErr: Write>(cmd: &ParsedCommand, stderr: &mut WErr) -> u8 {
    let Some(path) = &cmd.jmod_file else {
        let _ = writeln!(stderr, "Error: jmod-file must be specified");
        let _ = stderr.write_all(SHORT_USAGE.as_bytes());
        return EXIT_CMDERR;
    };
    if !path.exists() {
        let _ = writeln!(stderr, "Error: no jmod file found: {}", path.display());
        return EXIT_CMDERR;
    }
    let mut archive = match JmodArchive::open(path) {
        Ok(archive) => archive,
        Err(err) => return report_runtime_error(stderr, &err),
    };
    let target_dir = cmd.dir.clone().unwrap_or_else(|| PathBuf::from("."));
    match archive.extract_to(&target_dir) {
        Ok(_) => EXIT_OK,
        Err(err) => report_runtime_error(stderr, &err),
    }
}

fn execute_create<WErr: Write>(cmd: &ParsedCommand, stderr: &mut WErr) -> u8 {
    let Some(path) = &cmd.jmod_file else {
        let _ = writeln!(stderr, "Error: jmod-file must be specified");
        let _ = stderr.write_all(SHORT_USAGE.as_bytes());
        return EXIT_CMDERR;
    };
    match create_jmod(path, &cmd.create) {
        Ok(report) => {
            for warning in report.warnings {
                let _ = writeln!(stderr, "Warning: {warning}");
            }
            EXIT_OK
        }
        Err(err) => report_runtime_error(stderr, &err),
    }
}

fn execute_hash<WOut: Write, WErr: Write>(
    cmd: &ParsedCommand,
    stdout: &mut WOut,
    stderr: &mut WErr,
) -> u8 {
    let Some(pattern) = &cmd.create.hash_modules else {
        let _ = writeln!(
            stderr,
            "Error: --hash-modules must be specified when hashing modules"
        );
        let _ = stderr.write_all(SHORT_USAGE.as_bytes());
        return EXIT_CMDERR;
    };
    if cmd.create.module_path.is_empty() {
        let _ = writeln!(
            stderr,
            "Error: --module-path must be specified when hashing modules"
        );
        let _ = stderr.write_all(SHORT_USAGE.as_bytes());
        return EXIT_CMDERR;
    }

    let options = HashOptions {
        module_path: cmd.create.module_path.clone(),
        hash_modules: pattern.clone(),
        dry_run: cmd.dry_run,
    };

    if cmd.dry_run
        && let Err(io_err) = writeln!(stdout, "Dry run:")
    {
        let _ = writeln!(stderr, "Error: {io_err}");
        return EXIT_SYSERR;
    }

    let result = match hash_modules(&options) {
        Ok(res) => res,
        Err(err) => return report_runtime_error(stderr, &err),
    };

    let mut out = String::new();
    for (base_name, hashes) in &result.recorded {
        if cmd.dry_run {
            out.push_str(base_name);
            out.push('\n');
            for (target, digest) in &hashes.hashes {
                out.push_str("  hashes ");
                out.push_str(target);
                out.push(' ');
                out.push_str(&hashes.algorithm);
                out.push(' ');
                out.push_str(&encode_hex(digest));
                out.push('\n');
            }
        } else {
            out.push_str("Hashes are recorded in module ");
            out.push_str(base_name);
            out.push('\n');
        }
    }
    write_stdout(stdout, stderr, out.as_bytes())
}

fn report_runtime_error<WErr: Write>(stderr: &mut WErr, error: &Error) -> u8 {
    let _ = writeln!(stderr, "Error: {error}");
    match error {
        Error::FileAlreadyExists(_)
        | Error::InvalidOption(_)
        | Error::InvalidPattern(_)
        | Error::NoHashesRecorded(_) => EXIT_CMDERR,
        Error::InvalidMagic | Error::UnsupportedVersion { .. } | Error::Zip(_) | Error::Io(_) => {
            EXIT_ABNORMAL
        }
        _ => EXIT_ERROR,
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "sequential CLI flag parsing matching all OpenJDK 25 jmod modes and options"
)]
fn parse_args(args: &[String]) -> Result<Action, ParseFailure> {
    // Check for help/version flags before requiring a valid mode so `jmod --help`,
    // `jmod --help-extra`, and `jmod --version` succeed cleanly.
    for arg in args {
        if arg == "--" {
            break;
        }
        match arg.as_str() {
            "--help" | "-h" | "-?" => return Ok(Action::Help),
            "--help-extra" => return Ok(Action::HelpExtra),
            "--version" => return Ok(Action::Version),
            _ => {}
        }
    }

    let Some(first) = args.first() else {
        return Err(ParseFailure::WithUsage(
            "one of create, extract, list, describe, or hash must be specified".to_string(),
        ));
    };

    if first.starts_with('-') {
        return Err(ParseFailure::WithUsage(
            "one of create, extract, list, describe, or hash must be specified".to_string(),
        ));
    }

    let mode = match first.as_str() {
        "create" => Mode::Create,
        "extract" => Mode::Extract,
        "list" => Mode::List,
        "describe" => Mode::Describe,
        "hash" => Mode::Hash,
        other => {
            return Err(ParseFailure::WithUsage(format!(
                "mode must be one of create, extract, list, describe, or hash: {other}"
            )));
        }
    };

    let mut create = CreateOptions::default();
    let mut dir: Option<PathBuf> = None;
    let mut dry_run = false;
    let mut positionals: Vec<String> = Vec::new();
    let mut used_create_opt: Option<&'static str> = None;
    let mut used_dir = false;
    let mut used_dry_run = false;
    let mut used_hash_opt = false;
    let mut literal_only = false;

    let mut idx = 1usize;
    while idx < args.len() {
        let Some(arg) = args.get(idx) else {
            break;
        };
        idx += 1;

        if literal_only || !arg.starts_with('-') || arg == "-" {
            positionals.push(arg.clone());
            continue;
        }
        if arg == "--" {
            literal_only = true;
            continue;
        }

        // Ignore JVM launcher `-J<opt>` pass-through flags for tool compatibility.
        if let Some(rest) = arg.strip_prefix("-J") {
            if rest.is_empty() {
                return Err(ParseFailure::WithUsage(
                    "invalid use of option: -J".to_string(),
                ));
            }
            continue;
        }

        let (opt_name, inline_value): (&str, Option<&str>) = match arg.split_once('=') {
            Some((name, val)) if name.starts_with("--") || name == "-p" => (name, Some(val)),
            _ => (arg.as_str(), None),
        };

        match opt_name {
            "--class-path" => {
                used_create_opt = Some("--class-path");
                let val = take_value(opt_name, inline_value, args, &mut idx)?;
                create.class_path.extend(split_path_list(&val));
            }
            "--cmds" => {
                used_create_opt = Some("--cmds");
                let val = take_value(opt_name, inline_value, args, &mut idx)?;
                create.cmds.extend(split_path_list(&val));
            }
            "--config" => {
                used_create_opt = Some("--config");
                let val = take_value(opt_name, inline_value, args, &mut idx)?;
                create.config.extend(split_path_list(&val));
            }
            "--header-files" => {
                used_create_opt = Some("--header-files");
                let val = take_value(opt_name, inline_value, args, &mut idx)?;
                create.header_files.extend(split_path_list(&val));
            }
            "--legal-notices" => {
                used_create_opt = Some("--legal-notices");
                let val = take_value(opt_name, inline_value, args, &mut idx)?;
                create.legal_notices.extend(split_path_list(&val));
            }
            "--libs" => {
                used_create_opt = Some("--libs");
                let val = take_value(opt_name, inline_value, args, &mut idx)?;
                create.libs.extend(split_path_list(&val));
            }
            "--man-pages" => {
                used_create_opt = Some("--man-pages");
                let val = take_value(opt_name, inline_value, args, &mut idx)?;
                create.man_pages.extend(split_path_list(&val));
            }
            "--main-class" => {
                used_create_opt = Some("--main-class");
                let val = take_value(opt_name, inline_value, args, &mut idx)?;
                create.main_class = Some(val);
            }
            "--module-version" => {
                used_create_opt = Some("--module-version");
                let val = take_value(opt_name, inline_value, args, &mut idx)?;
                validate_module_version(&val)
                    .map_err(|err| ParseFailure::Plain(err.to_string()))?;
                create.module_version = Some(val);
            }
            "--target-platform" => {
                used_create_opt = Some("--target-platform");
                let val = take_value(opt_name, inline_value, args, &mut idx)?;
                create.target_platform = Some(val);
            }
            "--do-not-resolve-by-default" => {
                reject_unexpected_value(opt_name, inline_value)?;
                used_create_opt = Some("--do-not-resolve-by-default");
                create.do_not_resolve_by_default = true;
            }
            "--warn-if-resolved" => {
                used_create_opt = Some("--warn-if-resolved");
                let val = take_value(opt_name, inline_value, args, &mut idx)?;
                let reason = val
                    .parse::<WarnIfResolved>()
                    .map_err(|err| ParseFailure::Plain(err.to_string()))?;
                create.warn_if_resolved = Some(reason);
            }
            "--exclude" => {
                used_create_opt = Some("--exclude");
                let val = take_value(opt_name, inline_value, args, &mut idx)?;
                let patterns = ExcludePattern::parse_list(&val)
                    .map_err(|err| ParseFailure::Plain(err.to_string()))?;
                create.excludes.extend(patterns);
            }
            "--compress" => {
                used_create_opt = Some("--compress");
                let val = take_value(opt_name, inline_value, args, &mut idx)?;
                let level = val
                    .parse::<CompressionLevel>()
                    .map_err(|err| ParseFailure::Plain(err.to_string()))?;
                create.compress = level;
            }
            "--date" => {
                used_create_opt = Some("--date");
                let val = take_value(opt_name, inline_value, args, &mut idx)?;
                let ts = EntryTimestamp::parse_iso8601(&val)
                    .map_err(|err| ParseFailure::Plain(err.to_string()))?;
                create.date = Some(ts);
            }
            "--module-path" | "-p" => {
                used_hash_opt = true;
                let val = take_value(opt_name, inline_value, args, &mut idx)?;
                create.module_path.extend(split_path_list(&val));
            }
            "--hash-modules" => {
                used_hash_opt = true;
                let val = take_value(opt_name, inline_value, args, &mut idx)?;
                create.hash_modules = Some(val);
            }
            "--dir" => {
                used_dir = true;
                let val = take_value(opt_name, inline_value, args, &mut idx)?;
                dir = Some(PathBuf::from(val));
            }
            "--dry-run" => {
                reject_unexpected_value(opt_name, inline_value)?;
                used_dry_run = true;
                dry_run = true;
            }
            _ => {
                let display_name = opt_name.trim_start_matches('-');
                return Err(ParseFailure::Plain(format!(
                    "{display_name} is not a recognized option"
                )));
            }
        }
    }

    // Validate option-to-mode compatibility.
    if let Some(opt) = used_create_opt
        && mode != Mode::Create
    {
        return Err(ParseFailure::WithUsage(format!(
            "{opt} is only valid in create mode"
        )));
    }
    if used_dir && mode != Mode::Extract {
        return Err(ParseFailure::WithUsage(
            "--dir is only valid in extract mode".to_string(),
        ));
    }
    if used_dry_run && mode != Mode::Hash {
        return Err(ParseFailure::WithUsage(
            "--dry-run is only valid in hash mode".to_string(),
        ));
    }
    if used_hash_opt && !matches!(mode, Mode::Create | Mode::Hash) {
        return Err(ParseFailure::WithUsage(
            "--module-path and --hash-modules are only valid in create or hash mode".to_string(),
        ));
    }

    let jmod_file = if mode == Mode::Hash {
        if !positionals.is_empty() {
            return Err(ParseFailure::WithUsage(format!(
                "too many arguments: {}",
                positionals.join(" ")
            )));
        }
        None
    } else {
        if positionals.is_empty() {
            return Err(ParseFailure::WithUsage(
                "jmod-file must be specified".to_string(),
            ));
        }
        if positionals.len() > 1 {
            return Err(ParseFailure::WithUsage(format!(
                "too many arguments: {}",
                positionals.join(" ")
            )));
        }
        positionals.into_iter().next().map(PathBuf::from)
    };

    Ok(Action::Execute(Box::new(ParsedCommand {
        mode,
        jmod_file,
        dir,
        dry_run,
        create,
    })))
}

fn reject_unexpected_value(opt_name: &str, inline_value: Option<&str>) -> Result<(), ParseFailure> {
    if inline_value.is_some() {
        return Err(ParseFailure::WithUsage(format!(
            "option {opt_name} does not accept an argument"
        )));
    }
    Ok(())
}

fn take_value(
    opt_name: &str,
    inline_value: Option<&str>,
    args: &[String],
    idx: &mut usize,
) -> Result<String, ParseFailure> {
    if let Some(val) = inline_value {
        return Ok(val.to_string());
    }
    let Some(next) = args.get(*idx) else {
        return Err(ParseFailure::WithUsage(format!(
            "option {opt_name} requires an argument"
        )));
    };
    *idx += 1;
    Ok(next.clone())
}

fn split_path_list(value: &str) -> Vec<PathBuf> {
    if value.is_empty() {
        return Vec::new();
    }
    let sep = if cfg!(windows) { ';' } else { ':' };
    value
        .split(sep)
        .filter(|entry| !entry.is_empty())
        .map(PathBuf::from)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn execute_helpers_report_missing_jmod_file() {
        for mode in [Mode::List, Mode::Describe, Mode::Extract, Mode::Create] {
            let cmd = ParsedCommand {
                mode,
                jmod_file: None,
                dir: None,
                dry_run: false,
                create: CreateOptions::default(),
            };
            let mut stdout = Vec::new();
            let mut stderr = Vec::new();
            let code = execute_command(&cmd, &mut stdout, &mut stderr);
            assert_eq!(code, EXIT_CMDERR, "mode={mode:?}");
            assert!(String::from_utf8_lossy(&stderr).contains("jmod-file must be specified"));
        }
    }
}
