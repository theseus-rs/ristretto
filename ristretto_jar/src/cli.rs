//! `OpenJDK`-compatible `jar` command-line interface.

mod argfile;

use crate::archive::{
    Compression, ExtractOptions, HashModulesConfig, JarBuilder, UpdateOptions, extract_jar_bytes,
    list_jar_bytes, update_jar_bytes, validate_release_version,
};
use crate::error::{Error, Result};
use crate::index::generate_index;
use crate::manifest::Manifest;
use crate::module::{ModuleArchive, ModuleResolutionFlags, WarnIfResolved, path_to_file_url};
use crate::timestamp::JarTimestamp;
use crate::validate::{ValidationSeverity, validate_jar_bytes};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// `OpenJDK` `jar` exit code: success.
pub const EXIT_OK: u8 = 0;
/// `OpenJDK` `jar` exit code: error (bad CLI option, I/O error, or validation failure).
pub const EXIT_ERROR: u8 = 1;

const VERSION_TEXT: &str = "jar 25.0.0\n";

const SHORT_USAGE: &str = "\
Usage: jar [OPTION...] [ [--release VERSION] [-C dir] files] ...
Try `jar --help' for more information.
";

const HELP_TEXT: &str = "\
Usage: jar [OPTION...] [ [--release VERSION] [-C dir] files] ...
jar creates an archive for classes and resources, and can manipulate or
restore individual classes or resources from an archive.

 Examples:
 # Create an archive called classes.jar with two class files:
 jar --create --file classes.jar Foo.class Bar.class
 # Create an archive using an existing manifest, with all the files in foo/:
 jar --create --file classes.jar --manifest mymanifest -C foo/ .
 # Create a modular jar archive, where the module descriptor is located in
 # classes/module-info.class:
 jar --create --file foo.jar --main-class com.foo.Main --module-version 1.0
     -C foo/ classes resources
 # Update an existing non-modular jar to a modular jar:
 jar --update --file foo.jar --main-class com.foo.Main --module-version 1.0
     -C foo/ module-info.class
 # Create a multi-release jar, placing some files in the META-INF/versions/9 directory:
 jar --create --file mr.jar -C foo classes --release 9 -C foo9 classes

To shorten or simplify the jar command, you can specify arguments in a separate
text file and pass it to the jar command with the at sign (@) as a prefix.

 Examples:
 # Read additional options and list of class files from the file classes.list
 jar --create --file my.jar @classes.list


 Main operation mode:

  -c, --create               Create the archive. When the archive file name specified
                             by -f or --file contains a path, missing parent directories
                             will also be created
  -i, --generate-index=FILE  Generate index information for the specified jar
                             archives. This option is deprecated and may be
                             removed in a future release.
  -t, --list                 List the table of contents for the archive
  -u, --update               Update an existing jar archive
  -x, --extract              Extract named (or all) files from the archive.
                             If a file with the same name appears more than once in
                             the archive, each copy will be extracted, with later copies
                             overwriting (replacing) earlier copies unless -k is specified.
  -d, --describe-module      Print the module descriptor, or automatic module name
      --validate             Validate the contents of the jar archive. This option:
                             - Validates that the API exported by a multi-release
                             jar archive is consistent across all different release
                             versions.
                             - Issues a warning if there are invalid or duplicate file names

 Operation modifiers valid in any mode:

  -C DIR                     Change to the specified directory and include the
                             following file. When used in extract mode, extracts
                             the jar to the specified directory
  -f, --file=FILE            The archive file name. When omitted, either stdin or
                             stdout is used based on the operation
      --release VERSION      Places all following files in a versioned directory
                             of the jar (i.e. META-INF/versions/VERSION/)
  -v, --verbose              Generate verbose output on standard output

 Operation modifiers valid only in create and update mode:

  -e, --main-class=CLASSNAME The application entry point for stand-alone
                             applications bundled into a modular, or executable,
                             jar archive
  -m, --manifest=FILE        Include the manifest information from the given
                             manifest file
  -M, --no-manifest          Do not create a manifest file for the entries
      --module-version=VERSION    The module version, when creating a modular
                             jar, or updating a non-modular jar
      --hash-modules=PATTERN Compute and record the hashes of modules
                             matched by the given pattern and that depend upon
                             directly or indirectly on a modular jar being
                             created or a non-modular jar being updated
  -p, --module-path          Location of module dependence for generating
                             the hash

 Operation modifiers valid only in create, update, and generate-index mode:

  -0, --no-compress          Store only; use no ZIP compression
      --date=TIMESTAMP       The timestamp in ISO-8601 extended offset date-time with
                             optional time-zone format, to use for the timestamps of
                             entries, e.g. \"2022-02-12T12:30:00-05:00\"

 Operation modifiers valid only in extract mode:

  -k, --keep-old-files       Do not overwrite existing files.
                             If a Jar file entry with the same name exists in the target
                             directory, the existing file will not be overwritten.
                             As a result, if a file appears more than once in an
                             archive, later copies will not overwrite earlier copies.
                             Also note that some file system can be case insensitive.
  --dir                      Directory into which the jar will be extracted

 Other options:

  -?, -h, --help[:compat]    Give this, or optionally the compatibility, help
      --help-extra           Give help on extra options
      --version              Print program version

 An archive is a modular jar if a module descriptor, 'module-info.class', is
 located in the root of the given directories, or the root of the jar archive
 itself. The following operations are only valid when creating a modular jar,
 or updating an existing non-modular jar: '--module-version',
 '--hash-modules', and '--module-path'.

 Mandatory or optional arguments to long options are also mandatory or optional
 for any corresponding short options.
";

const HELP_EXTRA_TEXT: &str = "\
  Extra options:
      --do-not-resolve-by-default  Exclude from the default root set of modules
      --warn-if-resolved     Hint for a tool to issue a warning if the module
                             is resolved. One of deprecated, deprecated-for-removal,
                             or incubating
";

const HELP_COMPAT_TEXT: &str = "\
Compatibility Interface:
Usage: jar {ctxui}[vfmn0PMe] [jar-file] [manifest-file] [entry-point] [-C dir] files] ...
Options:
    -c  create new archive (including missing parent directories)
    -t  list table of contents for archive
    -x  extract named (or all) files from archive
    -u  update existing archive
    -v  generate verbose output on standard output
    -f  specify archive file name
    -m  include manifest information from specified manifest file
    -e  specify application entry point for stand-alone application
        bundled into an executable jar file
    -0  store only; use no ZIP compression
    -P  preserve leading '/' (absolute path) and \"..\" (parent directory) components from file names
    -M  do not create a manifest file for the entries
    -i  generate index information for the specified jar files
    -C  change to the specified directory and include the following file
If any file is a directory then it is processed recursively.
When used in extract mode, extracts the jar to the specified directory
The manifest file name, the archive file name and the entry point name are
specified in the same order as the 'm', 'f' and 'e' flags.

Example 1: to archive two class files into an archive called classes.jar:
       jar cvf classes.jar Foo.class Bar.class
Example 2: use an existing manifest file 'mymanifest' and archive all the
           files in the foo/ directory into 'classes.jar':
       jar cvfm classes.jar mymanifest -C foo/ .
";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Mode {
    Create,
    List,
    Extract,
    Update,
    GenerateIndex,
    DescribeModule,
    Validate,
    Help,
    HelpCompat,
    HelpExtra,
    Version,
}

#[derive(Clone, Debug)]
struct FileSpec {
    base_dir: Option<PathBuf>,
    path: PathBuf,
    release: Option<u16>,
}

#[derive(Debug, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "holds independent CLI flag states for the jar command"
)]
struct ParsedArgs {
    mode: Option<Mode>,
    file: Option<PathBuf>,
    manifest_file: Option<PathBuf>,
    no_manifest: bool,
    main_class: Option<String>,
    verbose: bool,
    no_compress: bool,
    preserve_paths: bool,
    keep_old_files: bool,
    extract_dir: Option<PathBuf>,
    extract_dir_count: usize,
    date: Option<JarTimestamp>,
    module_version: Option<String>,
    hash_modules: Option<String>,
    module_path: Vec<PathBuf>,
    module_resolution: ModuleResolutionFlags,
    release_for_describe: Option<u16>,
    files: Vec<FileSpec>,
    has_release_flag: bool,
}

/// Run the `OpenJDK`-compatible `jar` CLI with explicit arguments and I/O streams.
///
/// Supports streaming archives via `stdin`/`stdout` when `-f`/`--file` is omitted.
/// Returns `0` on success or `1` on error.
pub fn run<RIn: Read, WOut: Write, WErr: Write>(
    raw_args: &[String],
    stdin: &mut RIn,
    stdout: &mut WOut,
    stderr: &mut WErr,
) -> u8 {
    if raw_args.is_empty() {
        let _ = stderr.write_all(SHORT_USAGE.as_bytes());
        return EXIT_ERROR;
    }

    let expanded = match argfile::expand_args(raw_args) {
        Ok(args) => args,
        Err(error) => {
            let _ = writeln!(stderr, "{error}");
            return EXIT_ERROR;
        }
    };

    let parsed = match parse_args(&expanded) {
        Ok(parsed) => parsed,
        Err(ParseFailure::WithHint(message)) => {
            let _ = writeln!(stderr, "{message}");
            let _ = writeln!(stderr, "Try `jar --help' for more information.");
            return EXIT_ERROR;
        }
        Err(ParseFailure::Plain(message)) => {
            let _ = writeln!(stderr, "{message}");
            return EXIT_ERROR;
        }
    };

    let Some(mode) = parsed.mode else {
        let _ = writeln!(stderr, "One of options -{{ctxuid}} must be specified.");
        let _ = writeln!(stderr, "Try `jar --help' for more information.");
        return EXIT_ERROR;
    };

    match mode {
        Mode::Help => {
            let _ = stdout.write_all(HELP_TEXT.as_bytes());
            EXIT_OK
        }
        Mode::HelpCompat => {
            let _ = stdout.write_all(HELP_COMPAT_TEXT.as_bytes());
            EXIT_OK
        }
        Mode::HelpExtra => {
            let _ = stdout.write_all(HELP_TEXT.as_bytes());
            let _ = stdout.write_all(b"\n");
            let _ = stdout.write_all(HELP_EXTRA_TEXT.as_bytes());
            EXIT_OK
        }
        Mode::Version => {
            let _ = stdout.write_all(VERSION_TEXT.as_bytes());
            EXIT_OK
        }
        Mode::Create => run_create(&parsed, stdout, stderr),
        Mode::List => run_list(&parsed, stdin, stdout, stderr),
        Mode::Extract => run_extract(&parsed, stdin, stdout, stderr),
        Mode::Update => run_update(&parsed, stdin, stdout, stderr),
        Mode::GenerateIndex => run_generate_index(&parsed, stderr),
        Mode::DescribeModule => match write_module_description(&parsed, stdin, stdout, stderr) {
            Ok(()) => EXIT_OK,
            Err(error) => {
                let _ = writeln!(stderr, "{error}");
                EXIT_ERROR
            }
        },
        Mode::Validate => run_validate(&parsed, stdin, stdout, stderr),
    }
}

fn run_create<WOut: Write, WErr: Write>(
    parsed: &ParsedArgs,
    stdout: &mut WOut,
    stderr: &mut WErr,
) -> u8 {
    let mut builder = JarBuilder::new()
        .no_manifest(parsed.no_manifest)
        .strict_main_class_conflict(true)
        .compression(if parsed.no_compress {
            Compression::Stored
        } else {
            Compression::Deflated
        })
        .maybe_timestamp(parsed.date)
        .module_resolution(parsed.module_resolution)
        .preserve_paths(parsed.preserve_paths);

    if let Some(mf_path) = &parsed.manifest_file {
        let mf_bytes = match fs::read(mf_path) {
            Ok(bytes) => bytes,
            Err(error) => {
                let _ = writeln!(stderr, "{}: {error}", mf_path.display());
                return EXIT_ERROR;
            }
        };
        let manifest = match Manifest::from_bytes(&mf_bytes) {
            Ok(mf) => mf,
            Err(error) => {
                let _ = writeln!(stderr, "{error}");
                return EXIT_ERROR;
            }
        };
        builder = builder.manifest(manifest);
    }

    if let Some(mc) = &parsed.main_class {
        builder = builder.main_class(mc.clone());
    }
    if let Some(ver) = &parsed.module_version {
        builder = builder.module_version(ver.clone());
    }
    if let Some(pattern) = &parsed.hash_modules {
        builder = builder.hash_modules(pattern.clone(), parsed.module_path.clone());
    }

    for spec in &parsed.files {
        if let Err(error) = builder.add_path(spec.base_dir.as_deref(), &spec.path, spec.release) {
            let _ = writeln!(stderr, "{}: {error}", spec.path.display());
            return EXIT_ERROR;
        }
    }

    let (bytes, events) = match builder.finish_bytes_with_events() {
        Ok(res) => res,
        Err(Error::ConflictingOptions(msg)) => {
            let _ = writeln!(stderr, "{msg}");
            let _ = writeln!(stderr, "Try `jar --help' for more information.");
            return EXIT_ERROR;
        }
        Err(error) => {
            let _ = writeln!(stderr, "{error}");
            return EXIT_ERROR;
        }
    };

    // Match OpenJDK 25: validate multi-release JARs on creation and abort if invalid.
    if parsed.has_release_flag
        && let Ok(report) = validate_jar_bytes(&bytes)
        && !report.is_valid()
    {
        for issue in &report.issues {
            let _ = writeln!(stderr, "{}", issue.message);
        }
        if let Some(file) = &parsed.file {
            let _ = writeln!(
                stderr,
                "invalid multi-release jar file {} deleted",
                file.display()
            );
        }
        return EXIT_ERROR;
    }

    if let Some(file) = &parsed.file {
        if let Some(parent) = file.parent()
            && !parent.as_os_str().is_empty()
            && let Err(error) = fs::create_dir_all(parent)
        {
            let _ = writeln!(stderr, "{error}");
            return EXIT_ERROR;
        }
        if let Err(error) = fs::write(file, &bytes) {
            let _ = writeln!(stderr, "{error}");
            return EXIT_ERROR;
        }
        if parsed.verbose {
            for event in events {
                let _ = writeln!(stdout, "{event}");
            }
        }
    } else {
        if let Err(error) = stdout.write_all(&bytes) {
            let _ = writeln!(stderr, "{error}");
            return EXIT_ERROR;
        }
        let _ = stdout.flush();
    }

    EXIT_OK
}

fn run_list<RIn: Read, WOut: Write, WErr: Write>(
    parsed: &ParsedArgs,
    stdin: &mut RIn,
    stdout: &mut WOut,
    stderr: &mut WErr,
) -> u8 {
    let bytes = match read_input_archive(parsed.file.as_deref(), stdin) {
        Ok(bytes) => bytes,
        Err(error) => {
            let _ = writeln!(stderr, "{error}");
            return EXIT_ERROR;
        }
    };

    let entries = match list_jar_bytes(&bytes) {
        Ok(entries) => entries,
        Err(error) => {
            let _ = writeln!(stderr, "{error}");
            return EXIT_ERROR;
        }
    };

    let filters: Vec<String> = parsed
        .files
        .iter()
        .map(|spec| spec.path.to_string_lossy().replace('\\', "/"))
        .collect();

    for entry in entries {
        if !filters.is_empty() && !matches_list_filter(&entry.name, &filters) {
            continue;
        }
        let result = if parsed.verbose {
            writeln!(stdout, "{}", entry.format_verbose())
        } else {
            writeln!(stdout, "{}", entry.name)
        };
        if let Err(error) = result {
            let _ = writeln!(stderr, "{error}");
            return EXIT_ERROR;
        }
    }

    EXIT_OK
}

fn run_extract<RIn: Read, WOut: Write, WErr: Write>(
    parsed: &ParsedArgs,
    stdin: &mut RIn,
    stdout: &mut WOut,
    stderr: &mut WErr,
) -> u8 {
    if parsed.extract_dir_count > 1 {
        let _ = writeln!(
            stderr,
            "You may not specify more than one '--dir' or '-C' option"
        );
        let _ = writeln!(stderr, "Try `jar --help' for more information.");
        return EXIT_ERROR;
    }

    let bytes = match read_input_archive(parsed.file.as_deref(), stdin) {
        Ok(bytes) => bytes,
        Err(error) => {
            let _ = writeln!(stderr, "{error}");
            return EXIT_ERROR;
        }
    };

    let target_dir = parsed
        .extract_dir
        .clone()
        .unwrap_or_else(|| PathBuf::from("."));
    let filter_files: Vec<String> = parsed
        .files
        .iter()
        .map(|spec| spec.path.to_string_lossy().replace('\\', "/"))
        .collect();

    if parsed.verbose {
        let display_dir = fs::canonicalize(&target_dir).unwrap_or_else(|_| target_dir.clone());
        let _ = writeln!(stdout, "extracting to directory: {}", display_dir.display());
    }

    let opts = ExtractOptions {
        target_dir,
        keep_old_files: parsed.keep_old_files,
        files: filter_files,
    };

    match extract_jar_bytes(&bytes, &opts) {
        Ok(events) => {
            if parsed.verbose {
                for event in events {
                    let _ = writeln!(stdout, "{event}");
                }
            }
            EXIT_OK
        }
        Err(error) => {
            let _ = writeln!(stderr, "{error}");
            EXIT_ERROR
        }
    }
}

fn run_update<RIn: Read, WOut: Write, WErr: Write>(
    parsed: &ParsedArgs,
    stdin: &mut RIn,
    stdout: &mut WOut,
    stderr: &mut WErr,
) -> u8 {
    let has_any_update = parsed.manifest_file.is_some()
        || parsed.main_class.is_some()
        || parsed.module_version.is_some()
        || parsed.hash_modules.is_some()
        || !parsed.module_resolution.is_empty()
        || parsed.no_manifest
        || !parsed.files.is_empty();

    if !has_any_update {
        let _ = writeln!(
            stderr,
            "'u' flag requires manifest, 'e' flag or input files to be specified!"
        );
        let _ = writeln!(stderr, "Try `jar --help' for more information.");
        return EXIT_ERROR;
    }

    let existing_bytes = match read_input_archive(parsed.file.as_deref(), stdin) {
        Ok(bytes) => bytes,
        Err(error) => {
            let _ = writeln!(stderr, "{error}");
            return EXIT_ERROR;
        }
    };

    let mut options = UpdateOptions::new();
    options.no_manifest = parsed.no_manifest;
    options.main_class.clone_from(&parsed.main_class);
    options.strict_main_class_conflict = true;
    options.compression = parsed.no_compress.then_some(Compression::Stored);
    options.timestamp = parsed.date;
    options.module_version.clone_from(&parsed.module_version);
    options.module_resolution = parsed.module_resolution;
    options.hash_modules = parsed
        .hash_modules
        .as_ref()
        .map(|pattern| HashModulesConfig {
            pattern: pattern.clone(),
            module_path: parsed.module_path.clone(),
        });
    options.preserve_paths = parsed.preserve_paths;

    if let Some(mf_path) = &parsed.manifest_file {
        let mf_bytes = match fs::read(mf_path) {
            Ok(bytes) => bytes,
            Err(error) => {
                let _ = writeln!(stderr, "{}: {error}", mf_path.display());
                return EXIT_ERROR;
            }
        };
        match Manifest::from_bytes(&mf_bytes) {
            Ok(mf) => options.manifest = Some(mf),
            Err(error) => {
                let _ = writeln!(stderr, "{error}");
                return EXIT_ERROR;
            }
        }
    }

    for spec in &parsed.files {
        if let Err(error) = options.add_path(spec.base_dir.as_deref(), &spec.path, spec.release) {
            let _ = writeln!(stderr, "{}: {error}", spec.path.display());
            return EXIT_ERROR;
        }
    }

    let (updated_bytes, events) = match update_jar_bytes(&existing_bytes, options) {
        Ok(res) => res,
        Err(Error::ConflictingOptions(msg)) => {
            let _ = writeln!(stderr, "{msg}");
            let _ = writeln!(stderr, "Try `jar --help' for more information.");
            return EXIT_ERROR;
        }
        Err(error) => {
            let _ = writeln!(stderr, "{error}");
            return EXIT_ERROR;
        }
    };

    if let Some(file) = &parsed.file {
        if let Err(error) = fs::write(file, &updated_bytes) {
            let _ = writeln!(stderr, "{error}");
            return EXIT_ERROR;
        }
        if parsed.verbose {
            for event in events {
                let _ = writeln!(stdout, "{event}");
            }
        }
    } else {
        if let Err(error) = stdout.write_all(&updated_bytes) {
            let _ = writeln!(stderr, "{error}");
            return EXIT_ERROR;
        }
        let _ = stdout.flush();
    }

    EXIT_OK
}

fn run_generate_index<WErr: Write>(parsed: &ParsedArgs, stderr: &mut WErr) -> u8 {
    let _ = writeln!(
        stderr,
        "The JAR index (META-INF/INDEX.LIST) is ignored at run-time since JDK 18"
    );
    let _ = writeln!(
        stderr,
        "Warning: The --generate-index/-i option is deprecated, and may be ignored or removed in a future release"
    );

    let Some(file) = &parsed.file else {
        let _ = writeln!(stderr, "'i' flag requires a jar file to be specified!");
        let _ = writeln!(stderr, "Try `jar --help' for more information.");
        return EXIT_ERROR;
    };

    match generate_index(file, parsed.date, parsed.no_compress) {
        Ok(()) => EXIT_OK,
        Err(error) => {
            let _ = writeln!(stderr, "{error}");
            EXIT_ERROR
        }
    }
}

fn write_module_description<RIn: Read, WOut: Write, WErr: Write>(
    parsed: &ParsedArgs,
    stdin: &mut RIn,
    stdout: &mut WOut,
    stderr: &mut WErr,
) -> Result<()> {
    let file = parsed.file.as_deref();
    let bytes = read_input_archive(file, stdin)?;
    let mut archive = ModuleArchive::open(&bytes)?;
    let releases: Vec<_> = archive
        .releases()
        .map(|release| release.to_string())
        .collect();
    if !releases.is_empty() {
        writeln!(stdout, "releases: {}\n", releases.join(" "))?;
    }
    let release = parsed.release_for_describe;
    if archive.descriptor_index(release).is_none() {
        if !releases.is_empty() {
            if let Some(release) = release {
                writeln!(stdout, "No operative descriptor for release: {release}")?;
                writeln!(stderr, "Module descriptor not found")?;
            } else {
                writeln!(stdout, "No root module descriptor, specify --release")?;
            }
            return Ok(());
        }
        if file.is_none() {
            writeln!(stderr, "Module descriptor not found")?;
            return Ok(());
        }
    }
    let file_url = file.map(path_to_file_url);
    let filename = file
        .and_then(Path::file_name)
        .and_then(|name| name.to_str());
    let desc = archive.describe(file_url.as_deref(), filename, release)?;
    stdout.write_all(desc.format_openjdk().as_bytes())?;
    Ok(())
}

fn run_validate<RIn: Read, WOut: Write, WErr: Write>(
    parsed: &ParsedArgs,
    stdin: &mut RIn,
    stdout: &mut WOut,
    stderr: &mut WErr,
) -> u8 {
    let bytes = match read_input_archive(parsed.file.as_deref(), stdin) {
        Ok(bytes) => bytes,
        Err(error) => {
            let _ = writeln!(stderr, "{error}");
            return EXIT_ERROR;
        }
    };

    let report = match validate_jar_bytes(&bytes) {
        Ok(report) => report,
        Err(error) => {
            let _ = writeln!(stderr, "{error}");
            return EXIT_ERROR;
        }
    };

    for issue in &report.issues {
        match issue.severity {
            ValidationSeverity::Warning => {
                let _ = writeln!(stdout, "{}", issue.message);
            }
            ValidationSeverity::Error => {
                let _ = writeln!(stderr, "{}", issue.message);
            }
        }
    }

    if report.is_valid() {
        EXIT_OK
    } else {
        EXIT_ERROR
    }
}

fn read_input_archive<RIn: Read>(file: Option<&Path>, stdin: &mut RIn) -> Result<Vec<u8>> {
    if let Some(path) = file {
        Ok(fs::read(path)?)
    } else {
        let mut bytes = Vec::new();
        stdin.read_to_end(&mut bytes)?;
        Ok(bytes)
    }
}

fn matches_list_filter(entry_name: &str, filters: &[String]) -> bool {
    let trimmed = entry_name.trim_end_matches('/');
    filters.iter().any(|filter| {
        let tf = filter.trim_end_matches('/');
        trimmed == tf || entry_name == filter || entry_name.starts_with(&format!("{tf}/"))
    })
}

enum ParseFailure {
    WithHint(String),
    Plain(String),
}

fn set_mode(parsed: &mut ParsedArgs, new_mode: Mode) -> std::result::Result<(), ParseFailure> {
    if matches!(
        new_mode,
        Mode::Help | Mode::HelpCompat | Mode::HelpExtra | Mode::Version
    ) {
        parsed.mode = Some(new_mode);
        return Ok(());
    }
    if let Some(existing) = parsed.mode {
        if existing != new_mode
            && !matches!(
                existing,
                Mode::Help | Mode::HelpCompat | Mode::HelpExtra | Mode::Version
            )
        {
            return Err(ParseFailure::WithHint(
                "You may not specify more than one '-cuxtid' options".to_string(),
            ));
        }
    } else {
        parsed.mode = Some(new_mode);
    }
    Ok(())
}

/// Return `true` if `cluster` is a legacy/POSIX bundled short flag string (e.g. `cvf`, `tvf`,
/// `cvfme`, `xvkf`).
fn is_short_flag_cluster(cluster: &str) -> bool {
    !cluster.is_empty()
        && cluster.chars().all(|ch| {
            matches!(
                ch,
                'c' | 't'
                    | 'x'
                    | 'u'
                    | 'i'
                    | 'd'
                    | 'v'
                    | 'f'
                    | 'm'
                    | 'e'
                    | '0'
                    | 'P'
                    | 'M'
                    | 'k'
                    | 'p'
                    | 'h'
                    | '?'
            )
        })
}

#[expect(
    clippy::too_many_lines,
    reason = "sequential argument parser handling both modern GNU/POSIX and legacy compatibility jar flags"
)]
fn parse_args(args: &[String]) -> std::result::Result<ParsedArgs, ParseFailure> {
    let mut parsed = ParsedArgs::default();
    let mut current_release: Option<u16> = None;
    let mut pending_c_dir: Option<PathBuf> = None;
    let mut literal_only = false;
    let mut seen_first_non_jvm = false;
    let mut idx = 0usize;

    while idx < args.len() {
        let Some(arg) = args.get(idx) else {
            break;
        };
        idx += 1;

        if literal_only {
            push_file_arg(&mut parsed, arg, &mut pending_c_dir, current_release);
            continue;
        }

        if arg == "--" {
            literal_only = true;
            continue;
        }

        // Ignore `-J<vm-option>` for OpenJDK compatibility.
        if arg.starts_with("-J") {
            if arg.len() == 2 {
                return Err(ParseFailure::WithHint(
                    "invalid use of option: -J".to_string(),
                ));
            }
            continue;
        }

        // Handle legacy compatibility mode where the very first option has no leading `-`
        // (e.g. `jar cvf out.jar ...`, `jar tf out.jar`, `jar cvfme out.jar mf Main ...`).
        if !seen_first_non_jvm && !arg.starts_with('-') {
            seen_first_non_jvm = true;
            if is_short_flag_cluster(arg) {
                parse_short_cluster(&mut parsed, arg, args, &mut idx)?;
                continue;
            }
            return Err(ParseFailure::WithHint(format!(
                "unrecognized option : {arg}"
            )));
        }
        seen_first_non_jvm = true;

        if !arg.starts_with('-') || arg == "-" {
            push_file_arg(&mut parsed, arg, &mut pending_c_dir, current_release);
            continue;
        }

        // Split GNU-style `--opt=val`.
        let (opt_name, inline_value): (&str, Option<&str>) = if arg.starts_with("--") {
            match arg.split_once('=') {
                Some((name, val)) => (name, Some(val)),
                None => (arg.as_str(), None),
            }
        } else {
            (arg.as_str(), None)
        };

        // Single-dash multi-letter short option cluster (e.g. `-cvf`, `-tvf`, `-xvkf`, `-cf0`).
        if !opt_name.starts_with("--")
            && opt_name.len() > 2
            && opt_name != "-C"
            && let Some(cluster) = opt_name.strip_prefix('-')
        {
            if is_short_flag_cluster(cluster) {
                parse_short_cluster(&mut parsed, cluster, args, &mut idx)?;
                continue;
            }
            return Err(ParseFailure::WithHint(format!(
                "unrecognized option : {arg}"
            )));
        }

        match opt_name {
            "-c" | "--create" => {
                reject_value(opt_name, inline_value)?;
                set_mode(&mut parsed, Mode::Create)?;
            }
            "-t" | "--list" => {
                reject_value(opt_name, inline_value)?;
                set_mode(&mut parsed, Mode::List)?;
            }
            "-x" | "--extract" => {
                reject_value(opt_name, inline_value)?;
                set_mode(&mut parsed, Mode::Extract)?;
            }
            "-u" | "--update" => {
                reject_value(opt_name, inline_value)?;
                set_mode(&mut parsed, Mode::Update)?;
            }
            "-i" | "--generate-index" => {
                set_mode(&mut parsed, Mode::GenerateIndex)?;
                let val = take_value(opt_name, inline_value, args, &mut idx)?;
                parsed.file = Some(PathBuf::from(val));
            }
            "-d" | "--describe-module" => {
                reject_value(opt_name, inline_value)?;
                set_mode(&mut parsed, Mode::DescribeModule)?;
            }
            "--validate" => {
                reject_value(opt_name, inline_value)?;
                set_mode(&mut parsed, Mode::Validate)?;
            }
            "-f" | "--file" => {
                let val = take_value(opt_name, inline_value, args, &mut idx)?;
                parsed.file = Some(PathBuf::from(val));
            }
            "-v" | "--verbose" => {
                reject_value(opt_name, inline_value)?;
                parsed.verbose = true;
            }
            "-e" | "--main-class" => {
                let val = take_value(opt_name, inline_value, args, &mut idx)?;
                parsed.main_class = Some(val);
            }
            "-m" | "--manifest" => {
                let val = take_value(opt_name, inline_value, args, &mut idx)?;
                parsed.manifest_file = Some(PathBuf::from(val));
            }
            "-M" | "--no-manifest" => {
                reject_value(opt_name, inline_value)?;
                parsed.no_manifest = true;
            }
            "-0" | "--no-compress" => {
                reject_value(opt_name, inline_value)?;
                parsed.no_compress = true;
            }
            "-P" => {
                parsed.preserve_paths = true;
            }
            "-k" | "--keep-old-files" => {
                reject_value(opt_name, inline_value)?;
                parsed.keep_old_files = true;
            }
            "--dir" => {
                let val = take_value(opt_name, inline_value, args, &mut idx)?;
                parsed.extract_dir = Some(PathBuf::from(val));
                parsed.extract_dir_count += 1;
            }
            "-C" => {
                let dir = take_value(opt_name, inline_value, args, &mut idx)?;
                if parsed.mode == Some(Mode::Extract) {
                    parsed.extract_dir = Some(PathBuf::from(dir));
                    parsed.extract_dir_count += 1;
                } else {
                    pending_c_dir = Some(PathBuf::from(dir));
                }
            }
            "--release" => {
                let val = take_value(opt_name, inline_value, args, &mut idx)?;
                let version = val
                    .parse::<u16>()
                    .map_err(|_| ParseFailure::Plain(format!("release {val} not valid")))?;
                validate_release_version(version)
                    .map_err(|err| ParseFailure::Plain(err.to_string()))?;
                current_release = Some(version);
                parsed.release_for_describe = Some(version);
                parsed.has_release_flag = true;
            }
            "--date" => {
                let val = take_value(opt_name, inline_value, args, &mut idx)?;
                let ts = JarTimestamp::parse_iso8601(&val)
                    .map_err(|err| ParseFailure::Plain(err.to_string()))?;
                parsed.date = Some(ts);
            }
            "--module-version" => {
                let val = take_value(opt_name, inline_value, args, &mut idx)?;
                parsed.module_version = Some(val);
            }
            "--hash-modules" => {
                let val = take_value(opt_name, inline_value, args, &mut idx)?;
                parsed.hash_modules = Some(val);
            }
            "-p" | "--module-path" => {
                let val = take_value(opt_name, inline_value, args, &mut idx)?;
                parsed.module_path.extend(split_path_list(&val));
            }
            "--do-not-resolve-by-default" => {
                reject_value(opt_name, inline_value)?;
                parsed.module_resolution.do_not_resolve_by_default = true;
            }
            "--warn-if-resolved" => {
                let val = take_value(opt_name, inline_value, args, &mut idx)?;
                let warn = WarnIfResolved::parse(&val)
                    .map_err(|err| ParseFailure::WithHint(err.to_string()))?;
                parsed.module_resolution.warn_if_resolved = Some(warn);
            }
            "-h" | "-?" | "--help" => {
                reject_value(opt_name, inline_value)?;
                set_mode(&mut parsed, Mode::Help)?;
            }
            "--help:compat" => {
                reject_value(opt_name, inline_value)?;
                set_mode(&mut parsed, Mode::HelpCompat)?;
            }
            "--help-extra" => {
                reject_value(opt_name, inline_value)?;
                set_mode(&mut parsed, Mode::HelpExtra)?;
            }
            "--version" => {
                reject_value(opt_name, inline_value)?;
                set_mode(&mut parsed, Mode::Version)?;
            }
            _ => {
                return Err(ParseFailure::WithHint(format!(
                    "unrecognized option : {arg}"
                )));
            }
        }
    }

    // If `-C dir` was given before `-x` appeared (unusual ordering), treat a dangling `-C` in
    // extract mode as extract_dir, otherwise error on missing file after `-C`.
    if let Some(dangling) = pending_c_dir {
        if parsed.mode == Some(Mode::Extract) {
            parsed.extract_dir = Some(dangling);
            parsed.extract_dir_count += 1;
        } else if !matches!(
            parsed.mode,
            Some(Mode::Help | Mode::HelpCompat | Mode::HelpExtra | Mode::Version)
        ) {
            return Err(ParseFailure::WithHint(
                "-C requires a directory and file argument".to_string(),
            ));
        }
    }

    Ok(parsed)
}

fn parse_short_cluster(
    parsed: &mut ParsedArgs,
    cluster: &str,
    args: &[String],
    idx: &mut usize,
) -> std::result::Result<(), ParseFailure> {
    let mut deferred_values: Vec<char> = Vec::new();
    for ch in cluster.chars() {
        match ch {
            'c' => set_mode(parsed, Mode::Create)?,
            't' => set_mode(parsed, Mode::List)?,
            'x' => set_mode(parsed, Mode::Extract)?,
            'u' => set_mode(parsed, Mode::Update)?,
            'd' => set_mode(parsed, Mode::DescribeModule)?,
            'i' => {
                set_mode(parsed, Mode::GenerateIndex)?;
                deferred_values.push('i');
            }
            'v' => parsed.verbose = true,
            '0' => parsed.no_compress = true,
            'P' => parsed.preserve_paths = true,
            'M' => parsed.no_manifest = true,
            'k' => parsed.keep_old_files = true,
            'h' | '?' => set_mode(parsed, Mode::Help)?,
            'f' | 'm' | 'e' | 'p' => deferred_values.push(ch),
            other => {
                return Err(ParseFailure::WithHint(format!(
                    "unrecognized option : -{other}"
                )));
            }
        }
    }

    // Consume arguments in the exact order that value-taking flags appeared in the cluster
    // (e.g. `jar cvfme out.jar my.mf com.Main`).
    for flag in deferred_values {
        let Some(val) = args.get(*idx) else {
            return Err(ParseFailure::WithHint(format!(
                "option -{flag} requires an argument"
            )));
        };
        *idx += 1;
        match flag {
            'f' | 'i' => parsed.file = Some(PathBuf::from(val)),
            'm' => parsed.manifest_file = Some(PathBuf::from(val)),
            'e' => parsed.main_class = Some(val.clone()),
            'p' => parsed.module_path.extend(split_path_list(val)),
            _ => {}
        }
    }
    Ok(())
}

fn push_file_arg(
    parsed: &mut ParsedArgs,
    arg: &str,
    pending_c_dir: &mut Option<PathBuf>,
    current_release: Option<u16>,
) {
    parsed.files.push(FileSpec {
        base_dir: pending_c_dir.take(),
        path: PathBuf::from(arg),
        release: current_release,
    });
}

fn reject_value(
    opt_name: &str,
    inline_value: Option<&str>,
) -> std::result::Result<(), ParseFailure> {
    if inline_value.is_some() {
        return Err(ParseFailure::WithHint(format!(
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
) -> std::result::Result<String, ParseFailure> {
    if let Some(val) = inline_value {
        return Ok(val.to_string());
    }
    let Some(next) = args.get(*idx) else {
        return Err(ParseFailure::WithHint(format!(
            "option {opt_name} requires an argument"
        )));
    };
    *idx += 1;
    Ok(next.clone())
}

fn split_path_list(value: &str) -> Vec<PathBuf> {
    let sep = if cfg!(windows) { ';' } else { ':' };
    value
        .split(sep)
        .filter(|entry| !entry.is_empty())
        .map(PathBuf::from)
        .collect()
}
