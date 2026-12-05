//! `OpenJDK`-compatible `jimage` command-line interface.

mod argfile;

use crate::{Error, Image, IncludeFilter, ListOptions, format_list};
use std::io::Write;
use std::path::Path;

/// `OpenJDK` `jimage` exit code: success.
pub const EXIT_OK: u8 = 0;
/// `OpenJDK` `jimage` exit code: execution or launcher error.
pub const EXIT_ERROR: u8 = 1;
/// `OpenJDK` `jimage` exit code: invalid command-line arguments or invalid jimage input.
pub const EXIT_CMDERR: u8 = 2;
/// `OpenJDK` `jimage` exit code: no arguments provided or unexpected fatal error.
pub const EXIT_ABNORMAL: u8 = 4;

const JAVA_SPEC_VERSION: &str = "25.0.0";
const FULL_VERSION: &str = concat!("25.0.0+ristretto-", env!("CARGO_PKG_VERSION"));

const SHORT_USAGE: &str = "\
Usage: jimage <extract | info | list | verify> <options> jimage...
use -h or --help for a list of possible options.
";

const HELP_TEXT: &str = "\
Usage: jimage <extract | info | list | verify> <options> jimage...

  extract  - Extract all jimage entries and place in a directory specified
             by the --dir=<directory> (default=.) option.

  info     - Prints detailed information contained in the jimage header.

  list     - Prints the names of all the entries in the jimage.  When used with
             --verbose, list will also print entry size and offset attributes.

  verify   - Reports on any .class entries that dont verify as classes.

Possible options include:
          --dir                        Target directory for extract directive
  -?, -h, --help                       Print this help message
          --include <pattern-list>     Pattern list for filtering entries.
          --verbose                    Listing prints entry size and offset
                                       attributes
          --version                    Print version information

For options requiring a <pattern-list>, the value will be a comma separated
list of elements each using one the following forms:
  <glob-pattern>
  glob:<glob-pattern>
  regex:<regex-pattern>
";

const HELP_EXTRACT: &str = concat!(
    "  extract  - Extract all jimage entries and place in a directory specified\n",
    "             by the --dir=<directory> (default=.) option.\n",
);

const HELP_INFO: &str =
    "  info     - Prints detailed information contained in the jimage header.\n";

const HELP_LIST: &str = concat!(
    "  list     - Prints the names of all the entries in the jimage.  When used with\n",
    "             --verbose, list will also print entry size and offset attributes.\n",
);

const HELP_VERIFY: &str =
    "  verify   - Reports errors on any .class entries that dont verify as classes.\n";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Task {
    Extract,
    Info,
    List,
    Verify,
}

impl Task {
    fn parse(raw: &str) -> Option<Self> {
        if raw.eq_ignore_ascii_case("extract") {
            Some(Self::Extract)
        } else if raw.eq_ignore_ascii_case("info") {
            Some(Self::Info)
        } else if raw.eq_ignore_ascii_case("list") {
            Some(Self::List)
        } else if raw.eq_ignore_ascii_case("verify") {
            Some(Self::Verify)
        } else {
            None
        }
    }

    const fn help_text(self) -> &'static str {
        match self {
            Self::Extract => HELP_EXTRACT,
            Self::Info => HELP_INFO,
            Self::List => HELP_LIST,
            Self::Verify => HELP_VERIFY,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum VersionMode {
    None,
    Short,
    Full,
}

#[derive(Debug)]
struct ParsedArgs {
    task: Option<Task>,
    dir: String,
    include: String,
    verbose: bool,
    help: bool,
    version: VersionMode,
    jimages: Vec<String>,
}

struct BadArgs {
    message: String,
    show_usage: bool,
}

/// Runs the `OpenJDK`-compatible `jimage` CLI with explicit arguments and output streams.
///
/// Returns an `OpenJDK` `jimage` exit code (`0` = OK, `1` = error, `2` = command/argument error,
/// `4` = missing arguments or unexpected fatal error).
pub fn run<W1: Write, W2: Write>(args: &[String], stdout: &mut W1, stderr: &mut W2) -> u8 {
    let expanded = match argfile::expand_args(args) {
        Ok(expanded) => expanded,
        Err(error) => {
            let _ = writeln!(stderr, "Error: {}", error.message);
            return EXIT_ERROR;
        }
    };

    // Strip JVM launcher `-J<vm-option>` arguments before passing to jimage option parsing.
    let filtered_args: Vec<String> = expanded
        .into_iter()
        .filter(|arg| !(arg.starts_with("-J") && arg.len() > 2))
        .collect();

    if filtered_args.is_empty() {
        if let Err(io_err) = stdout.write_all(SHORT_USAGE.as_bytes()) {
            let _ = writeln!(stderr, "Error: {io_err}");
            return EXIT_ABNORMAL;
        }
        return EXIT_ABNORMAL;
    }

    let parsed = match parse_args(&filtered_args) {
        Ok(parsed) => parsed,
        Err(bad) => {
            return report_bad_args(&bad, stdout, stderr);
        }
    };

    if parsed.task.is_none() && !parsed.help && parsed.version == VersionMode::None {
        let bad = BadArgs {
            message: "task must be one of <extract | info | list | verify>: <unspecified>"
                .to_string(),
            show_usage: false,
        };
        return report_bad_args(&bad, stdout, stderr);
    }

    if parsed.help {
        let text = parsed.task.map_or(HELP_TEXT, Task::help_text);
        if let Err(io_err) = stdout.write_all(text.as_bytes()) {
            let _ = writeln!(stderr, "Error: {io_err}");
            return EXIT_ABNORMAL;
        }
        return EXIT_OK;
    }

    if parsed.version != VersionMode::None {
        if parsed.task.is_none() && !parsed.jimages.is_empty() {
            let joined = filtered_args.join(" ");
            let bad = BadArgs {
                message: format!("task must be one of <extract | info | list | verify>: {joined}"),
                show_usage: false,
            };
            return report_bad_args(&bad, stdout, stderr);
        }
        let version_str = match parsed.version {
            VersionMode::Full => FULL_VERSION,
            VersionMode::Short | VersionMode::None => JAVA_SPEC_VERSION,
        };
        if let Err(io_err) = writeln!(stdout, "{version_str}") {
            let _ = writeln!(stderr, "Error: {io_err}");
            return EXIT_ABNORMAL;
        }
        if parsed.jimages.is_empty() {
            return EXIT_OK;
        }
    }

    let Some(task) = parsed.task else {
        let bad = BadArgs {
            message: "task must be one of <extract | info | list | verify>: <unspecified>"
                .to_string(),
            show_usage: true,
        };
        return report_bad_args(&bad, stdout, stderr);
    };

    let filter = if parsed.include.is_empty() {
        None
    } else {
        match IncludeFilter::parse(&parsed.include) {
            Ok(filter) => Some(filter),
            Err(err) => {
                let bad = BadArgs {
                    message: err.to_string(),
                    show_usage: false,
                };
                return report_bad_args(&bad, stdout, stderr);
            }
        }
    };

    execute_task(task, &parsed, filter.as_ref(), stdout, stderr)
}

fn execute_task<W1: Write, W2: Write>(
    task: Task,
    parsed: &ParsedArgs,
    filter: Option<&IncludeFilter>,
    stdout: &mut W1,
    stderr: &mut W2,
) -> u8 {
    if parsed.jimages.is_empty() {
        let bad = BadArgs {
            message: "no jimage provided".to_string(),
            show_usage: false,
        };
        return report_bad_args(&bad, stdout, stderr);
    }

    for file_arg in &parsed.jimages {
        let code = execute_single_image(task, file_arg, parsed, filter, stdout, stderr);
        if code != EXIT_OK {
            return code;
        }
    }

    EXIT_OK
}

fn execute_single_image<W1: Write, W2: Write>(
    task: Task,
    file_arg: &str,
    parsed: &ParsedArgs,
    filter: Option<&IncludeFilter>,
    stdout: &mut W1,
    stderr: &mut W2,
) -> u8 {
    let path = Path::new(file_arg);
    if !path.exists() || !path.is_file() {
        let bad = BadArgs {
            message: format!("not a jimage file: {file_arg}"),
            show_usage: false,
        };
        return report_bad_args(&bad, stdout, stderr);
    }

    let image = match Image::from_file(path) {
        Ok(image) => image,
        Err(Error::InvalidMagicBytes(_)) => {
            let bad = BadArgs {
                message: format!("Unable to open {file_arg}: \"{file_arg}\" is not an image file"),
                show_usage: false,
            };
            return report_bad_args(&bad, stdout, stderr);
        }
        Err(error) => {
            let bad = BadArgs {
                message: format!("Unable to open {file_arg}: {error}"),
                show_usage: false,
            };
            return report_bad_args(&bad, stdout, stderr);
        }
    };

    match task {
        Task::Info => {
            if let Err(io_err) = writeln!(stdout, "{}", image.info()) {
                let _ = writeln!(stderr, "Error: {io_err}");
                return EXIT_ABNORMAL;
            }
        }
        Task::List => {
            let entries = match image.list(filter) {
                Ok(entries) => entries,
                Err(error) => {
                    let bad = BadArgs {
                        message: format!("Unable to open {file_arg}: {error}"),
                        show_usage: false,
                    };
                    return report_bad_args(&bad, stdout, stderr);
                }
            };
            let options = ListOptions {
                verbose: parsed.verbose,
            };
            if let Err(io_err) = format_list(stdout, Some(file_arg), &entries, &options) {
                let _ = writeln!(stderr, "Error: {io_err}");
                return EXIT_ABNORMAL;
            }
        }
        Task::Extract => {
            let target_dir = Path::new(&parsed.dir);
            if let Err(error) = image.extract(target_dir, filter) {
                let message = match error {
                    Error::CannotCreateDirectory(dir) => format!("cannot create directory {dir}"),
                    Error::PathTraversal(entry) => {
                        format!("Path traversal detected in resource: {entry}")
                    }
                    other => format!("Unable to open {file_arg}: {other}"),
                };
                let bad = BadArgs {
                    message,
                    show_usage: false,
                };
                return report_bad_args(&bad, stdout, stderr);
            }
        }
        Task::Verify => {
            if let Err(io_err) = writeln!(stdout, "jimage: {file_arg}") {
                let _ = writeln!(stderr, "Error: {io_err}");
                return EXIT_ABNORMAL;
            }
            let report = match image.verify(filter) {
                Ok(report) => report,
                Err(error) => {
                    let bad = BadArgs {
                        message: format!("Unable to open {file_arg}: {error}"),
                        show_usage: false,
                    };
                    return report_bad_args(&bad, stdout, stderr);
                }
            };
            for failure in report.failures() {
                if let Err(io_err) = writeln!(stdout, "Error(s) in Class: {}", failure.entry()) {
                    let _ = writeln!(stderr, "Error: {io_err}");
                    return EXIT_ABNORMAL;
                }
            }
        }
    }

    EXIT_OK
}

fn report_bad_args<W1: Write, W2: Write>(bad: &BadArgs, stdout: &mut W1, stderr: &mut W2) -> u8 {
    if let Err(io_err) = writeln!(stdout, "Error: {}", bad.message) {
        let _ = writeln!(stderr, "Error: {io_err}");
        return EXIT_ABNORMAL;
    }
    if bad.show_usage
        && let Err(io_err) = stdout.write_all(SHORT_USAGE.as_bytes())
    {
        let _ = writeln!(stderr, "Error: {io_err}");
        return EXIT_ABNORMAL;
    }
    EXIT_CMDERR
}

fn parse_args(args: &[String]) -> Result<ParsedArgs, BadArgs> {
    let first = args.first().map_or_default(String::as_str);
    let (task, rest) = if let Some(task) = Task::parse(first) {
        (Some(task), args.get(1..).unwrap_or_default())
    } else {
        (None, args)
    };

    let mut dir = ".".to_string();
    let mut include = String::new();
    let mut verbose = false;
    let mut help = false;
    let mut version = VersionMode::None;
    let mut jimages = Vec::new();

    let mut idx = 0usize;
    while idx < rest.len() {
        let Some(arg) = rest.get(idx) else {
            break;
        };
        if !arg.starts_with('-') {
            // java.io.File prints image paths with the native separator, including
            // when the caller used forward slashes on Windows.
            jimages.extend(
                rest.get(idx..)
                    .unwrap_or_default()
                    .iter()
                    .map(|path| path.replace('/', std::path::MAIN_SEPARATOR_STR)),
            );
            break;
        }
        idx += 1;

        if arg == "--dir" || arg.starts_with("--dir=") {
            dir = take_option_value(arg, rest, &mut idx)?;
        } else if arg == "--include" || arg.starts_with("--include=") {
            include = take_option_value(arg, rest, &mut idx)?;
        } else if arg == "--verbose" {
            verbose = true;
        } else if arg == "--help" || arg == "-h" || arg == "-?" {
            help = true;
        } else if arg == "--version" {
            if version == VersionMode::None {
                version = VersionMode::Short;
            }
        } else if arg == "--full-version" {
            version = VersionMode::Full;
        } else {
            return Err(BadArgs {
                message: format!("unknown option: {arg}"),
                show_usage: true,
            });
        }
    }

    Ok(ParsedArgs {
        task,
        dir,
        include,
        verbose,
        help,
        version,
        jimages,
    })
}

fn take_option_value(arg: &str, rest: &[String], idx: &mut usize) -> Result<String, BadArgs> {
    let (value, from_next) = if let Some((_, inline)) = arg.split_once('=') {
        (Some(inline), false)
    } else if let Some(next) = rest.get(*idx) {
        *idx += 1;
        (Some(next.as_str()), true)
    } else {
        (None, false)
    };

    let Some(val) = value else {
        return Err(BadArgs {
            message: format!("no value given for {arg}"),
            show_usage: true,
        });
    };
    if val.is_empty() {
        return Err(BadArgs {
            message: format!("no value given for {arg}"),
            show_usage: true,
        });
    }
    if from_next && val.starts_with("--") {
        return Err(BadArgs {
            message: format!(
                "value for option {arg} starts with \"--\" should use {arg}=<value> format"
            ),
            show_usage: false,
        });
    }
    Ok(val.to_string())
}
