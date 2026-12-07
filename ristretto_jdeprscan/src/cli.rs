//! `OpenJDK` 25 compatible `jdeprscan` command-line interface.

mod loader;

use crate::catalog::DeprecatedCatalog;
use crate::descriptor::binary_to_internal;
use crate::formatter::{write_list, write_report};
use crate::hierarchy::HierarchyResolver;
use crate::model::{
    DEFAULT_RELEASE, MAX_RELEASE, MIN_FOR_REMOVAL_RELEASE, MIN_RELEASE, MultiReleaseMode,
    ScanOptions, ScanReport, TargetHeader,
};
use crate::scanner::Scanner;
use loader::{ClasspathProvider, is_zip_file, load_directory_classes, load_jar_classes};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

/// `OpenJDK` `jdeprscan` exit code: success.
pub const EXIT_OK: u8 = 0;
/// `OpenJDK` `jdeprscan` exit code: error or invalid command-line usage.
pub const EXIT_ERROR: u8 = 1;

const SHORT_USAGE: &str = "\
Usage: jdeprscan [options] {dir|jar|class} ...

options:
        --class-path PATH
        --for-removal
        --full-version
  -? -h --help
  -l    --list
        --release 8|9|10|11|12|13|14|15|16|17|18|19|20|21|22|23|24|25
  -v    --verbose
        --version
";

const HELP_TEXT: &str = "\
Usage: jdeprscan [options] {dir|jar|class} ...

options:
        --class-path PATH
        --for-removal
        --full-version
  -? -h --help
  -l    --list
        --release 8|9|10|11|12|13|14|15|16|17|18|19|20|21|22|23|24|25
  -v    --verbose
        --version

Scans each argument for usages of deprecated APIs. An argument
may be a directory specifying the root of a package hierarchy,
a JAR file, a class file, or a class name. The class name must be
specified using a fully qualified class name using the $ separator
character for nested classes, for example,

    java.lang.Thread$State

The --class-path option provides a search path for resolution
of dependent classes.

The --for-removal option limits scanning or listing to APIs that are
deprecated for removal. Cannot be used with a release value of 6, 7, or 8.

The --full-version option prints out the full version string of the tool.

The --help (-? -h) option prints out a full help message.

The --list (-l) option prints out the set of deprecated APIs. No scanning is done,
so no directory, jar, or class arguments should be provided.

The --release option specifies the Java SE release that provides the set
of deprecated APIs for scanning.

The --verbose (-v) option enables additional message output during processing.

The --version option prints out the abbreviated version string of the tool.
";

const JAVA_SPEC_VERSION: &str = "25.0.0";
const FULL_VERSION: &str = concat!("25.0.0+ristretto-", env!("CARGO_PKG_VERSION"));

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ActionMode {
    Scan,
    List,
    Help,
    Version,
    FullVersion,
}

#[derive(Debug)]
struct ParsedArgs {
    action: ActionMode,
    options: ScanOptions,
    class_path: Vec<PathBuf>,
    targets: Vec<String>,
}

/// Run the `OpenJDK` 25 compatible `jdeprscan` CLI with explicit arguments and output streams.
///
/// Returns `0` ([`EXIT_OK`]) on success or `1` ([`EXIT_ERROR`]) on command-line, target lookup,
/// archive, or I/O errors.
#[expect(
    clippy::too_many_lines,
    reason = "top-level CLI runner dispatching help, version, --list, and target scanning"
)]
pub fn run<WOut: Write, WErr: Write>(
    raw_args: &[String],
    stdout: &mut WOut,
    stderr: &mut WErr,
) -> u8 {
    let Ok(parsed) = parse_args(raw_args) else {
        let _ = stderr.write_all(SHORT_USAGE.as_bytes());
        return EXIT_ERROR;
    };

    match parsed.action {
        ActionMode::Help => {
            if let Err(io_err) = stdout.write_all(HELP_TEXT.as_bytes()) {
                let _ = writeln!(stderr, "error: {io_err}");
                return EXIT_ERROR;
            }
            return EXIT_OK;
        }
        ActionMode::Version => {
            if let Err(io_err) = writeln!(stdout, "{JAVA_SPEC_VERSION}") {
                let _ = writeln!(stderr, "error: {io_err}");
                return EXIT_ERROR;
            }
            return EXIT_OK;
        }
        ActionMode::FullVersion => {
            if let Err(io_err) = writeln!(stdout, "{FULL_VERSION}") {
                let _ = writeln!(stderr, "error: {io_err}");
                return EXIT_ERROR;
            }
            return EXIT_OK;
        }
        ActionMode::List => {
            let Ok(catalog) = DeprecatedCatalog::for_release_filtered(
                parsed.options.release,
                parsed.options.for_removal,
            ) else {
                let _ = stderr.write_all(SHORT_USAGE.as_bytes());
                return EXIT_ERROR;
            };
            let entries = catalog.entries(parsed.options.for_removal);
            let mut buffer = String::new();
            if let Err(err) = write_list(&mut buffer, &entries) {
                let _ = writeln!(stderr, "error: {err}");
                return EXIT_ERROR;
            }
            if let Err(io_err) = stdout.write_all(buffer.as_bytes()) {
                let _ = writeln!(stderr, "error: {io_err}");
                return EXIT_ERROR;
            }
            return EXIT_OK;
        }
        ActionMode::Scan => {}
    }

    let Ok(catalog) = DeprecatedCatalog::for_release(parsed.options.release) else {
        let _ = stderr.write_all(SHORT_USAGE.as_bytes());
        return EXIT_ERROR;
    };

    // Build initial classpath + system JDK provider, adding any target directories/JARs upfront
    // so classes in those targets can resolve each other cleanly.
    let mut provider = ClasspathProvider::new(&parsed.class_path, parsed.options.release);
    for target in &parsed.targets {
        let path = Path::new(target);
        if path.is_dir() || (path.is_file() && (is_jar_arg(target) || is_zip_file(path))) {
            provider.add_path(path);
        }
    }

    let resolver = HierarchyResolver::with_provider(Box::new(provider));
    let mut scanner = Scanner::with_resolver(&catalog, &parsed.options, resolver);

    // Separate read-only provider for resolving explicit class-name targets.
    let class_lookup = ClasspathProvider::new(&parsed.class_path, parsed.options.release);

    let mut had_error = false;
    let mut report = ScanReport::default();

    for target in &parsed.targets {
        let path = Path::new(target);
        if path.is_dir() {
            match load_directory_classes(path) {
                Ok(class_buffers) => {
                    let slices: Vec<&[u8]> = class_buffers.iter().map(Vec::as_slice).collect();
                    match scanner
                        .scan_class_bytes_batch(TargetHeader::Directory(target.clone()), &slices)
                    {
                        Ok(result) => {
                            emit_missing_classes(&result.missing_classes, stderr);
                            report.targets.push(result);
                        }
                        Err(err) => {
                            let _ = writeln!(stderr, "error: {err}");
                            had_error = true;
                        }
                    }
                }
                Err(err) => {
                    let _ = writeln!(stderr, "error: {err}");
                    had_error = true;
                }
            }
        } else if is_jar_arg(target) || (path.is_file() && is_zip_file(path)) {
            if !path.is_file() {
                let _ = writeln!(stderr, "error: cannot find file {target}");
                had_error = true;
                continue;
            }
            match load_jar_classes(path, parsed.options.multi_release) {
                Ok(class_buffers) => {
                    let slices: Vec<&[u8]> = class_buffers.iter().map(Vec::as_slice).collect();
                    match scanner
                        .scan_class_bytes_batch(TargetHeader::JarFile(target.clone()), &slices)
                    {
                        Ok(result) => {
                            emit_missing_classes(&result.missing_classes, stderr);
                            report.targets.push(result);
                        }
                        Err(err) => {
                            let _ = writeln!(stderr, "error: {err}");
                            had_error = true;
                        }
                    }
                }
                Err(err) => {
                    let _ = writeln!(stderr, "error: {err}");
                    had_error = true;
                }
            }
        } else if is_class_file_arg(target) {
            if !path.is_file() {
                let _ = writeln!(stderr, "error: cannot find file {target}");
                had_error = true;
                continue;
            }
            match fs::read(path) {
                Ok(bytes) => {
                    match scanner.scan_class_bytes_batch(TargetHeader::None, &[bytes.as_slice()]) {
                        Ok(result) => {
                            emit_missing_classes(&result.missing_classes, stderr);
                            report.targets.push(result);
                        }
                        Err(err) => {
                            let _ = writeln!(stderr, "error: {err}");
                            had_error = true;
                        }
                    }
                }
                Err(err) => {
                    let _ = writeln!(stderr, "error: {err}");
                    had_error = true;
                }
            }
        } else {
            // Fully qualified class name (using `$` for nested classes).
            let internal_name = binary_to_internal(target);
            let Some(bytes) = class_lookup.load_class_bytes(&internal_name) else {
                let _ = writeln!(stderr, "error: cannot find class {internal_name}");
                had_error = true;
                continue;
            };
            match scanner.scan_class_bytes_batch(TargetHeader::None, &[bytes.as_slice()]) {
                Ok(result) => {
                    emit_missing_classes(&result.missing_classes, stderr);
                    report.targets.push(result);
                }
                Err(err) => {
                    let _ = writeln!(stderr, "error: {err}");
                    had_error = true;
                }
            }
        }
    }

    let mut buffer = String::new();
    if let Err(err) = write_report(&mut buffer, &report, parsed.options.verbose) {
        let _ = writeln!(stderr, "error: {err}");
        return EXIT_ERROR;
    }
    if let Err(io_err) = stdout.write_all(buffer.as_bytes()) {
        let _ = writeln!(stderr, "error: {io_err}");
        return EXIT_ERROR;
    }

    if had_error { EXIT_ERROR } else { EXIT_OK }
}

fn emit_missing_classes<WErr: Write>(missing: &[String], stderr: &mut WErr) {
    for cls in missing {
        let _ = writeln!(stderr, "error: cannot find class {cls}");
    }
}

fn is_jar_arg(arg: &str) -> bool {
    Path::new(arg)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("jar"))
}

fn is_class_file_arg(arg: &str) -> bool {
    Path::new(arg)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("class"))
}

#[expect(
    clippy::too_many_lines,
    reason = "sequential CLI flag parsing matching all OpenJDK 25 jdeprscan options"
)]
fn parse_args(args: &[String]) -> Result<ParsedArgs, ()> {
    if args.is_empty() {
        return Err(());
    }

    let mut action = ActionMode::Scan;
    let mut release = DEFAULT_RELEASE;
    let mut for_removal = false;
    let mut verbose = false;
    let mut list = false;
    let mut class_path = Vec::new();
    let mut targets = Vec::new();

    let mut idx = 0usize;
    let mut literal_only = false;
    while idx < args.len() {
        let Some(arg) = args.get(idx) else {
            break;
        };
        idx += 1;

        if literal_only || !arg.starts_with('-') || arg == "-" {
            targets.push(arg.clone());
            continue;
        }
        if arg == "--" {
            literal_only = true;
            continue;
        }
        if arg.starts_with("-J") {
            if arg.len() == 2 {
                return Err(());
            }
            continue;
        }

        match arg.as_str() {
            "-?" | "-h" | "--help" => {
                action = ActionMode::Help;
                break;
            }
            "--version" => {
                action = ActionMode::Version;
                break;
            }
            "--full-version" => {
                action = ActionMode::FullVersion;
                break;
            }
            "--class-path" => {
                let value = args.get(idx).ok_or(())?;
                idx += 1;
                class_path.extend(split_path_list(value));
            }
            "--for-removal" => {
                for_removal = true;
            }
            "-l" | "--list" => {
                list = true;
            }
            "--release" => {
                let value = args.get(idx).ok_or(())?;
                idx += 1;
                let parsed_rel: u16 = value.parse().map_err(|_| ())?;
                if !(MIN_RELEASE..=MAX_RELEASE).contains(&parsed_rel) {
                    return Err(());
                }
                release = parsed_rel;
            }
            "-v" | "--verbose" => {
                verbose = true;
            }
            _ => return Err(()),
        }
    }

    if matches!(
        action,
        ActionMode::Help | ActionMode::Version | ActionMode::FullVersion
    ) {
        return Ok(ParsedArgs {
            action,
            options: ScanOptions::default(),
            class_path,
            targets,
        });
    }

    if for_removal && release < MIN_FOR_REMOVAL_RELEASE {
        return Err(());
    }

    if list {
        if !targets.is_empty() {
            return Err(());
        }
        action = ActionMode::List;
    } else if targets.is_empty() {
        return Err(());
    }

    let options = ScanOptions {
        release,
        for_removal,
        verbose,
        include_extended_references: false,
        multi_release: MultiReleaseMode::AllEntries,
    };

    Ok(ParsedArgs {
        action,
        options,
        class_path,
        targets,
    })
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
