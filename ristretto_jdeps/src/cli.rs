//! `OpenJDK`-compatible `jdeps` command-line interface.

mod argfile;
mod loader;

use crate::analyzer::Analyzer;
use crate::error::Error;
use crate::formatter::{
    format_dot_archive, format_dot_summary, format_missing_deps_error, write_report,
};
use crate::model::{AnalysisMode, AnalysisOptions, FilterScope, Verbosity};
use loader::{LoaderConfig, MultiReleaseOption, load_environment};
use ristretto_classfile::{JAVA_9, JAVA_25};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

/// `OpenJDK` `jdeps` exit code: success.
pub const EXIT_OK: u8 = 0;
/// `OpenJDK` `jdeps` exit code: analysis or missing-dependency error.
pub const EXIT_ERROR: u8 = 1;
/// `OpenJDK` `jdeps` exit code: bad command-line option or conflicting option combination.
pub const EXIT_CMDERR: u8 = 2;
/// `OpenJDK` `jdeps` exit code: system or unexpected I/O error.
pub const EXIT_SYSERR: u8 = 3;

const HELP_TEXT: &str = "\
Usage: jdeps <options> <path ...>]
<path> can be a pathname to a .class file, a directory, a JAR file.

Possible options include:
  -h -? --help                  Print this help message
  -dotoutput <dir>
  --dot-output <dir>            Destination directory for DOT file output
  -s       -summary             Print dependency summary only.
  -v       -verbose             Print all class level dependences
                                Equivalent to -verbose:class -filter:none.
  -verbose:package              Print package-level dependences excluding
                                dependences within the same package by default
  -verbose:class                Print class-level dependences excluding
                                dependences within the same package by default
  -P       -profile             Show profile or the file containing a package
  -apionly
  --api-only                    Restrict analysis to APIs i.e. dependences
                                from the signature of public and protected
                                members of public classes including field
                                type, method parameter types, returned type,
                                checked exception types etc.
  -jdkinternals
  --jdk-internals               Finds class-level dependences on JDK internal
                                APIs. By default, it analyzes all classes
                                on --class-path and input files unless -include
                                option is specified. This option cannot be
                                used with -p, -e and -s options.
                                WARNING: JDK internal APIs are inaccessible.
  -cp <path>
  -classpath <path>
  --class-path <path>           Specify where to find class files
  --module-path <module path>   Specify module path
  --upgrade-module-path <module path>  Specify upgrade module path
  --system <java-home>          Specify an alternate system module path
  --add-modules <module-name>[,<module-name>...]
                                Adds modules to the root set for analysis
  --multi-release <version>     Specifies the version when processing
                                multi-release jar files.  <version> should
                                be integer >= 9 or base.
  -q       -quiet               Suppress warning messages
  -version --version            Version information

Module dependence analysis options:
  -m <module-name>
  --module <module-name>        Specify the root module for analysis
  --generate-module-info <dir>  Generate module-info.java under the specified
                                directory. The specified JAR files will be
                                analyzed. This option cannot be used with
                                --dot-output or --class-path. Use
                                --generate-open-module option for open modules.
  --generate-open-module <dir>  Generate module-info.java for the specified
                                JAR files under the specified directory as
                                open modules. This option cannot be used with
                                --dot-output or --class-path.
  --check <module-name>[,<module-name>...]
                                Analyze the dependence of the specified modules
                                It prints the module descriptor, the resulting
                                module dependences after analysis and the
                                graph after transition reduction.  It also
                                identifies any unused qualified exports.
  --list-deps                   Lists the module dependences.  It also prints
                                any internal API packages if referenced.
                                This option transitively analyzes libraries on
                                class path and module path if referenced.
                                Use --no-recursive option for non-transitive
                                dependency analysis.
  --list-reduced-deps           Same as --list-deps with not listing
                                the implied reads edges from the module graph.
                                If module M1 reads M2, and M2 requires
                                transitive on M3, then M1 reading M3 is implied
                                and is not shown in the graph.
  --print-module-deps           Same as --list-reduced-deps with printing
                                a comma-separated list of module dependences.
                                This output can be used by jlink --add-modules
                                in order to create a custom image containing
                                those modules and their transitive dependences.
  --ignore-missing-deps         Ignore missing dependences.

Options to filter dependences:
  -p <pkg>
  -package <pkg>
  --package <pkg>               Finds dependences matching the given package
                                name (may be given multiple times).
  -e <regex>
  -regex <regex>
  --regex <regex>               Finds dependences matching the given pattern.
  --require <module-name>       Finds dependences matching the given module
                                name (may be given multiple times). --package,
                                --regex, --require are mutual exclusive.
  -f <regex> -filter <regex>    Filter dependences matching the given
                                pattern. If given multiple times, the last
                                one will be used.
  -filter:package               Filter dependences within the same package.
                                This is the default.
  -filter:archive               Filter dependences within the same archive.
  -filter:module                Filter dependences within the same module.
  -filter:none                  No -filter:package and -filter:archive
                                filtering.  Filtering specified via the
                                -filter option still applies.
  --missing-deps                Finds missing dependences.  This option
                                cannot be used with -p, -e and -s options.

Options to filter classes to be analyzed:
  -include <regex>              Restrict analysis to classes matching pattern
                                This option filters the list of classes to
                                be analyzed.  It can be used together with
                                -p and -e which apply pattern to the dependences
  -R
  --recursive                   Recursively traverse all run-time dependences.
                                The -R option implies -filter:none.  If -p,
                                -e, -f option is specified, only the matching
                                dependences are analyzed.
  --no-recursive                Do not recursively traverse dependences.
  -I
  --inverse                     Analyzes the dependences per other given options
                                and then find all artifacts that directly
                                and indirectly depend on the matching nodes.
                                This is equivalent to the inverse of
                                compile-time view analysis and print
                                dependency summary.  This option must use
                                with --require, --package or --regex option.
  --compile-time                Compile-time view of transitive dependences
                                i.e. compile-time view of -R option.
                                Analyzes the dependences per other given options
                                If a dependence is found from a directory,
                                a JAR file or a module, all classes in that
                                containing archive are analyzed.
";

const SHORT_USAGE: &str = "\
Usage: jdeps <options> <path ...>]
use --help for a list of possible options
";

const JAVA_SPEC_VERSION: &str = "25.0.0";
const FULL_VERSION: &str = concat!("25.0.0+ristretto-", env!("CARGO_PKG_VERSION"));

#[derive(Debug)]
enum ActionMode {
    Analyze,
    Help,
    Version,
    FullVersion,
}

#[derive(Debug)]
struct ParsedArgs {
    action: ActionMode,
    options: AnalysisOptions,
    loader: LoaderConfig,
    targets: Vec<String>,
    dot_output_dir: Option<PathBuf>,
    generate_dir: Option<PathBuf>,
}

/// Run the `OpenJDK`-compatible `jdeps` CLI with explicit arguments and output streams.
///
/// Returns an `OpenJDK` `jdeps` process exit code (`0` = OK, `1` = error, `2` = CLI error, `3` =
/// system/I/O error).
#[expect(
    clippy::too_many_lines,
    reason = "top-level CLI runner dispatching help, version, loading, analysis, and output modes"
)]
pub fn run<WOut: Write, WErr: Write>(
    raw_args: &[String],
    stdout: &mut WOut,
    stderr: &mut WErr,
) -> u8 {
    if raw_args.is_empty() {
        let _ = stdout.write_all(HELP_TEXT.as_bytes());
        return EXIT_CMDERR;
    }

    let expanded = match argfile::expand_args(raw_args) {
        Ok(args) => args,
        Err(error) => {
            let _ = writeln!(stderr, "Error: {error}");
            return EXIT_CMDERR;
        }
    };

    let parsed = match parse_args(&expanded) {
        Ok(parsed) => parsed,
        Err(ParseFailure::WithUsage(message)) => {
            let _ = writeln!(stderr, "Error: {message}");
            let _ = stdout.write_all(SHORT_USAGE.as_bytes());
            return EXIT_CMDERR;
        }
        Err(ParseFailure::Plain(message)) => {
            let _ = writeln!(stderr, "Error: {message}");
            return EXIT_CMDERR;
        }
    };

    match parsed.action {
        ActionMode::Help => {
            let _ = stdout.write_all(HELP_TEXT.as_bytes());
            return EXIT_OK;
        }
        ActionMode::Version => {
            let _ = writeln!(stdout, "{JAVA_SPEC_VERSION}");
            return EXIT_OK;
        }
        ActionMode::FullVersion => {
            let _ = writeln!(stdout, "{FULL_VERSION}");
            return EXIT_OK;
        }
        ActionMode::Analyze => {}
    }

    let env = match load_environment(&parsed.loader, &parsed.targets) {
        Ok(env) => env,
        Err(Error::InvalidOption(msg)) => {
            let _ = writeln!(stderr, "Error: {msg}");
            return EXIT_CMDERR;
        }
        Err(Error::MultiReleaseRequired(name)) => {
            let _ = writeln!(
                stderr,
                "Error: {name} is a multi-release jar file but --multi-release option is not set"
            );
            return EXIT_CMDERR;
        }
        Err(error) => {
            let _ = writeln!(stderr, "Error: {error}");
            return EXIT_ERROR;
        }
    };

    for warning in &env.warnings {
        let _ = writeln!(stderr, "{warning}");
    }

    if env.archives.is_empty()
        && !matches!(
            parsed.options.mode,
            AnalysisMode::Inverse | AnalysisMode::Check
        )
    {
        return EXIT_OK;
    }

    let analyzer = Analyzer::with_module_index(parsed.options.clone(), env.module_index);
    let report = match analyzer.analyze(&env.archives) {
        Ok(report) => report,
        Err(error) => {
            let _ = writeln!(stderr, "Error: {error}");
            return EXIT_ERROR;
        }
    };

    // Enforce missing-dependencies check for module-list modes unless `--ignore-missing-deps`.
    if matches!(
        parsed.options.mode,
        AnalysisMode::ListDeps | AnalysisMode::ListReducedDeps | AnalysisMode::PrintModuleDeps
    ) && report.has_missing_dependencies()
        && !parsed.options.ignore_missing_deps
    {
        let msg = format_missing_deps_error(&report);
        let _ = stderr.write_all(msg.as_bytes());
        return EXIT_ERROR;
    }

    // Handle `--generate-module-info` / `--generate-open-module`.
    if let Some(gen_dir) = &parsed.generate_dir {
        match write_generated_module_infos(gen_dir, &report.module_suggestions, stdout) {
            Ok(()) => return EXIT_OK,
            Err(error) => {
                let _ = writeln!(stderr, "Error: {error}");
                return EXIT_SYSERR;
            }
        }
    }

    // Handle `-dotoutput` / `--dot-output`.
    if let Some(dot_dir) = &parsed.dot_output_dir {
        match write_dot_outputs(dot_dir, &report, &parsed.options) {
            Ok(()) => return EXIT_OK,
            Err(error) => {
                let _ = writeln!(stderr, "Error: {error}");
                return EXIT_SYSERR;
            }
        }
    }

    let mut buffer = String::new();
    if let Err(error) = write_report(&mut buffer, &report, &parsed.options) {
        let _ = writeln!(stderr, "Error: {error}");
        return EXIT_ERROR;
    }

    if let Err(io_err) = stdout.write_all(buffer.as_bytes()) {
        let _ = writeln!(stderr, "Error: {io_err}");
        return EXIT_SYSERR;
    }

    EXIT_OK
}

fn write_dot_outputs(
    dir: &Path,
    report: &crate::model::DependencyReport,
    options: &AnalysisOptions,
) -> Result<(), Error> {
    fs::create_dir_all(dir)?;
    for archive in &report.archives {
        let dot = format_dot_archive(archive, options);
        let file_path = dir.join(format!("{}.dot", sanitize_dot_filename(&archive.name)));
        fs::write(file_path, dot)?;
    }
    let summary_dot = format_dot_summary(report);
    fs::write(dir.join("summary.dot"), summary_dot)?;
    Ok(())
}

fn sanitize_dot_filename(name: &str) -> String {
    name.replace(['/', '\\'], "_")
}

fn write_generated_module_infos<WOut: Write>(
    dir: &Path,
    suggestions: &[crate::model::ModuleInfoSuggestion],
    stdout: &mut WOut,
) -> Result<(), Error> {
    for suggestion in suggestions {
        let mod_dir = dir.join(&suggestion.module_name);
        fs::create_dir_all(&mod_dir)?;
        let out_file = mod_dir.join("module-info.java");
        writeln!(stdout, "writing to {}", out_file.display())?;
        fs::write(&out_file, suggestion.to_java_source())?;
    }
    Ok(())
}

enum ParseFailure {
    WithUsage(String),
    Plain(String),
}

#[expect(
    clippy::too_many_lines,
    reason = "sequential option dispatch matching every OpenJDK 25 jdeps flag and conflict rule"
)]
fn parse_args(args: &[String]) -> Result<ParsedArgs, ParseFailure> {
    let mut action = ActionMode::Analyze;
    let mut options = AnalysisOptions::default();
    let mut loader = LoaderConfig::default();
    let mut targets = Vec::new();
    let mut dot_output_dir: Option<PathBuf> = None;
    let mut generate_dir: Option<PathBuf> = None;

    let mut saw_summary = false;
    let mut saw_verbose = false;
    let mut saw_filter_scope = false;
    let mut saw_list_deps = false;
    let mut saw_list_reduced = false;
    let mut saw_print_module_deps = false;
    let mut saw_jdkinternals = false;
    let mut saw_missing_deps = false;
    let mut saw_classpath = false;
    let mut literal_only = false;

    let mut idx = 0usize;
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

        let (opt_name, inline_value): (&str, Option<&str>) = if arg.starts_with("--") {
            match arg.split_once('=') {
                Some((name, val)) => (name, Some(val)),
                None => (arg.as_str(), None),
            }
        } else {
            (arg.as_str(), None)
        };

        // Ignore `-J<vm-option>` passthrough flags for OpenJDK CLI parity.
        if opt_name.starts_with("-J") {
            if opt_name.len() == 2 {
                return Err(ParseFailure::WithUsage(
                    "invalid use of option: -J".to_string(),
                ));
            }
            continue;
        }

        match opt_name {
            "-h" | "-?" | "-help" | "--help" => {
                reject_unexpected_value(opt_name, inline_value)?;
                action = ActionMode::Help;
            }
            "-version" | "--version" => {
                reject_unexpected_value(opt_name, inline_value)?;
                if !matches!(action, ActionMode::Help) {
                    action = ActionMode::Version;
                }
            }
            "-fullversion" => {
                if !matches!(action, ActionMode::Help | ActionMode::Version) {
                    action = ActionMode::FullVersion;
                }
            }
            "-s" | "-summary" | "--summary" => {
                reject_unexpected_value(opt_name, inline_value)?;
                saw_summary = true;
                options.verbosity = Verbosity::Summary;
            }
            "-v" | "-verbose" | "--verbose" => {
                reject_unexpected_value(opt_name, inline_value)?;
                saw_verbose = true;
                options.verbosity = Verbosity::Verbose;
                if !saw_filter_scope {
                    options.filter_scope = FilterScope::None;
                }
            }
            "-verbose:package" => {
                saw_verbose = true;
                options.verbosity = Verbosity::Package;
            }
            "-verbose:class" => {
                saw_verbose = true;
                options.verbosity = Verbosity::Class;
            }
            "-P" | "-profile" => {
                options.show_profile = true;
            }
            "-R" | "-recursive" | "--recursive" => {
                reject_unexpected_value(opt_name, inline_value)?;
                options.recursive = true;
                if !saw_filter_scope {
                    options.filter_scope = FilterScope::None;
                }
            }
            "--no-recursive" => {
                reject_unexpected_value(opt_name, inline_value)?;
                options.no_recursive = true;
            }
            "--compile-time" => {
                reject_unexpected_value(opt_name, inline_value)?;
                options.compile_time = true;
            }
            "-apionly" | "--api-only" => {
                reject_unexpected_value(opt_name, inline_value)?;
                options.api_only = true;
            }
            "-jdkinternals" | "--jdk-internals" => {
                reject_unexpected_value(opt_name, inline_value)?;
                saw_jdkinternals = true;
                options.mode = AnalysisMode::JdkInternals;
            }
            "-missing-deps" | "--missing-deps" => {
                reject_unexpected_value(opt_name, inline_value)?;
                saw_missing_deps = true;
                options.mode = AnalysisMode::MissingDeps;
            }
            "--ignore-missing-deps" => {
                reject_unexpected_value(opt_name, inline_value)?;
                options.ignore_missing_deps = true;
            }
            "--list-deps" => {
                reject_unexpected_value(opt_name, inline_value)?;
                saw_list_deps = true;
                options.mode = AnalysisMode::ListDeps;
            }
            "--list-reduced-deps" => {
                reject_unexpected_value(opt_name, inline_value)?;
                saw_list_reduced = true;
                options.mode = AnalysisMode::ListReducedDeps;
            }
            "--print-module-deps" => {
                reject_unexpected_value(opt_name, inline_value)?;
                saw_print_module_deps = true;
                options.mode = AnalysisMode::PrintModuleDeps;
            }
            "-q" | "-quiet" => {
                options.quiet = true;
                loader.quiet = true;
            }
            "-I" | "--inverse" => {
                reject_unexpected_value(opt_name, inline_value)?;
                options.mode = AnalysisMode::Inverse;
            }
            "-cp" | "-classpath" | "-class-path" | "--class-path" => {
                let value = take_value(opt_name, inline_value, args, &mut idx)?;
                saw_classpath = true;
                loader.class_path.extend(split_path_list(&value));
            }
            "--module-path" => {
                let value = take_value(opt_name, inline_value, args, &mut idx)?;
                loader.module_path.extend(split_path_list(&value));
            }
            "--upgrade-module-path" => {
                let value = take_value(opt_name, inline_value, args, &mut idx)?;
                loader.upgrade_module_path.extend(split_path_list(&value));
            }
            "--system" => {
                let value = take_value(opt_name, inline_value, args, &mut idx)?;
                loader.system = Some(value);
            }
            "--add-modules" => {
                let value = take_value(opt_name, inline_value, args, &mut idx)?;
                for item in value.split(',').filter(|s| !s.is_empty()) {
                    loader.add_modules.push(item.to_string());
                }
            }
            "-m" | "--module" => {
                let value = take_value(opt_name, inline_value, args, &mut idx)?;
                loader.root_module = Some(value);
            }
            "--multi-release" => {
                let value = take_value(opt_name, inline_value, args, &mut idx)?;
                loader.multi_release = parse_multi_release(&value)?;
            }
            "-p" | "-package" | "--package" => {
                let value = take_value(opt_name, inline_value, args, &mut idx)?;
                options.filter_packages.push(value);
            }
            "-e" | "-regex" | "--regex" => {
                let value = take_value(opt_name, inline_value, args, &mut idx)?;
                options.filter_regex = Some(value);
            }
            "--require" => {
                let value = take_value(opt_name, inline_value, args, &mut idx)?;
                options.filter_requires.push(value);
            }
            "-f" | "-filter" | "--filter" => {
                let value = take_value(opt_name, inline_value, args, &mut idx)?;
                options.exclude_regex = Some(value);
            }
            "-filter:package" => {
                saw_filter_scope = true;
                options.filter_scope = FilterScope::Package;
            }
            "-filter:archive" => {
                saw_filter_scope = true;
                options.filter_scope = FilterScope::Archive;
            }
            "-filter:module" => {
                saw_filter_scope = true;
                options.filter_scope = FilterScope::Module;
            }
            "-filter:none" => {
                saw_filter_scope = true;
                options.filter_scope = FilterScope::None;
            }
            "-include" | "--include" => {
                let value = take_value(opt_name, inline_value, args, &mut idx)?;
                options.include_regex = Some(value);
            }
            "-dotoutput" | "--dot-output" => {
                let value = take_value(opt_name, inline_value, args, &mut idx)?;
                dot_output_dir = Some(PathBuf::from(value));
            }
            "--generate-module-info" => {
                let value = take_value(opt_name, inline_value, args, &mut idx)?;
                generate_dir = Some(PathBuf::from(value));
                options.mode = AnalysisMode::GenerateModuleInfo;
            }
            "--generate-open-module" => {
                let value = take_value(opt_name, inline_value, args, &mut idx)?;
                generate_dir = Some(PathBuf::from(value));
                options.mode = AnalysisMode::GenerateOpenModule;
            }
            "--check" => {
                let value = take_value(opt_name, inline_value, args, &mut idx)?;
                for item in value.split(',').filter(|s| !s.is_empty()) {
                    loader.check_modules.push(item.to_string());
                }
                options.mode = AnalysisMode::Check;
            }
            _ => {
                return Err(ParseFailure::WithUsage(format!("unknown option: {arg}")));
            }
        }
    }

    if !matches!(action, ActionMode::Analyze) {
        return Ok(ParsedArgs {
            action,
            options,
            loader,
            targets,
            dot_output_dir,
            generate_dir,
        });
    }

    // Validate OpenJDK 25 option conflicts.
    if saw_summary && saw_verbose {
        return Err(ParseFailure::Plain(
            "-v, -verbose cannot be used with -s, -summary option".to_string(),
        ));
    }

    if saw_jdkinternals {
        if saw_summary || saw_verbose {
            return Err(ParseFailure::Plain(
                "-summary or -verbose cannot be used with -jdkinternals option".to_string(),
            ));
        }
        if options.has_target_filter() {
            return Err(ParseFailure::Plain(
                "--package, --regex, --require cannot be used with -jdkinternals option"
                    .to_string(),
            ));
        }
    }

    if saw_missing_deps {
        if saw_summary {
            return Err(ParseFailure::Plain(
                "-summary cannot be used with --missing-deps option".to_string(),
            ));
        }
        if options.has_target_filter() {
            return Err(ParseFailure::Plain(
                "--package, --regex, --require cannot be used with --missing-deps option"
                    .to_string(),
            ));
        }
    }

    let target_filter_kinds = usize::from(!options.filter_packages.is_empty())
        + usize::from(options.filter_regex.is_some())
        + usize::from(!options.filter_requires.is_empty());
    if target_filter_kinds > 1 {
        return Err(ParseFailure::Plain(
            "--package, --regex, --require are mutually exclusive".to_string(),
        ));
    }

    let list_mode_count = usize::from(saw_list_deps)
        + usize::from(saw_list_reduced)
        + usize::from(saw_print_module_deps);
    if list_mode_count > 1 {
        return Err(ParseFailure::Plain(
            "--list-deps and --list-reduced-deps options are specified.".to_string(),
        ));
    }

    if matches!(
        options.mode,
        AnalysisMode::GenerateModuleInfo | AnalysisMode::GenerateOpenModule
    ) {
        if saw_classpath {
            return Err(ParseFailure::Plain(
                "-classpath cannot be used with --generate-module-info option".to_string(),
            ));
        }
        if dot_output_dir.is_some() {
            return Err(ParseFailure::Plain(
                "--dot-output cannot be used with --generate-module-info option".to_string(),
            ));
        }
    }

    if options.mode == AnalysisMode::Inverse && !options.has_target_filter() {
        return Err(ParseFailure::Plain(
            "--package (-p), --regex (-e), --require option must be specified".to_string(),
        ));
    }

    Ok(ParsedArgs {
        action,
        options,
        loader,
        targets,
        dot_output_dir,
        generate_dir,
    })
}

fn reject_unexpected_value(opt_name: &str, inline_value: Option<&str>) -> Result<(), ParseFailure> {
    if inline_value.is_some() {
        return Err(ParseFailure::WithUsage(format!(
            "invalid use of option: {opt_name}"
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
            "no value given for {opt_name}"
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

fn parse_multi_release(value: &str) -> Result<MultiReleaseOption, ParseFailure> {
    if value.eq_ignore_ascii_case("base") {
        return Ok(MultiReleaseOption::Base);
    }
    if value.eq_ignore_ascii_case("runtime") {
        return Ok(MultiReleaseOption::Version(JAVA_25.java()));
    }
    if let Ok(ver) = value.parse::<u16>()
        && ver >= JAVA_9.java()
    {
        return Ok(MultiReleaseOption::Version(ver));
    }
    Err(ParseFailure::Plain(format!(
        "invalid argument for option: {value}"
    )))
}
