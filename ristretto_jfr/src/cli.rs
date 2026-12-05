//! OpenJDK-compatible `jfr` command-line interface.

use crate::chunk::Recording;
use crate::error::{Error, Result};
use crate::filter::{EventFilter, FilterAction, FilterTarget, ScrubFilter, parse_filter_list};
use crate::format::{OutputFormat, PrintOptions, format_events, format_summary};
use crate::jfc::{
    Configuration, ControlElement, built_in_default_jfc, built_in_profile_jfc, control_name,
};
use crate::metadata::{Metadata, format_metadata};
use crate::operations::{
    DisassembleOptions, assemble, default_scrub_output_path, disassemble, parse_byte_size, scrub,
    summarize,
};
use crate::view::{TruncateMode, ViewCategory, ViewOptions, available_views, render_view};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

/// Exit code indicating successful command execution.
pub const EXIT_SUCCESS: u8 = 0;

/// Exit code indicating a command-line or runtime error.
pub const EXIT_ERROR: u8 = 1;

/// Executes the `jfr` CLI with `args` (excluding `argv[0]`), reading interactive input from
/// `stdin` and writing output/diagnostics to `stdout` and `stderr`.
///
/// Returns `0` on success or `1` on error.
pub fn run<R: BufRead, W1: Write, W2: Write>(
    args: &[String],
    mut stdin: R,
    stdout: &mut W1,
    stderr: &mut W2,
) -> u8 {
    let Some((first, rest)) = args.split_first() else {
        let _ = write!(stdout, "{}", main_usage());
        return EXIT_SUCCESS;
    };

    let result = match first.as_str() {
        "print" => cmd_print(rest, stdout),
        "summary" => cmd_summary(rest, stdout),
        "metadata" => cmd_metadata(rest, stdout),
        "assemble" => cmd_assemble(rest, stdout),
        "disassemble" => cmd_disassemble(rest, stdout),
        "scrub" => cmd_scrub(rest, stdout),
        "view" => cmd_view(rest, stdout),
        "configure" => cmd_configure(rest, &mut stdin, stdout),
        "version" | "--version" | "-version" => {
            let _ = writeln!(stdout, "jfr (Ristretto {})", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        "help" | "--help" | "-h" | "-?" => cmd_help(rest, stdout),
        other => Err(Error::InvalidArgument(format!(
            "jfr: unknown command '{other}'\nRun 'jfr help' for usage."
        ))),
    };

    match result {
        Ok(()) => EXIT_SUCCESS,
        Err(err) => {
            let _ = writeln!(stderr, "{err}");
            EXIT_ERROR
        }
    }
}

fn cmd_help<W: Write>(args: &[String], stdout: &mut W) -> Result<()> {
    let Some(topic) = args.first() else {
        write!(stdout, "{}", main_usage())?;
        return Ok(());
    };
    let text = match topic.as_str() {
        "print" => PRINT_HELP.to_string(),
        "summary" => SUMMARY_HELP.to_string(),
        "metadata" => METADATA_HELP.to_string(),
        "assemble" => ASSEMBLE_HELP.to_string(),
        "disassemble" => DISASSEMBLE_HELP.to_string(),
        "scrub" => SCRUB_HELP.to_string(),
        "view" => view_help(),
        "configure" => CONFIGURE_HELP.to_string(),
        "version" => "Display version of the jfr tool\n\n jfr version\n".to_string(),
        "help" => "Display all available commands, or help about a specific command\n\n jfr help [<command>]\n".to_string(),
        other => {
            return Err(Error::InvalidArgument(format!(
                "jfr help: unknown command '{other}'"
            )));
        }
    };
    write!(stdout, "{text}")?;
    Ok(())
}

fn cmd_print<W: Write>(args: &[String], stdout: &mut W) -> Result<()> {
    let mut options = PrintOptions::default();
    let mut format_set = false;
    let mut file: Option<PathBuf> = None;

    let mut i = 0usize;
    while let Some(arg) = args.get(i) {
        if arg == "--xml" {
            if format_set && options.format != OutputFormat::Xml {
                return Err(Error::InvalidArgument(
                    "jfr print: only one output format (--xml, --json, --exact) may be specified"
                        .to_string(),
                ));
            }
            options.format = OutputFormat::Xml;
            format_set = true;
        } else if arg == "--json" {
            if format_set && options.format != OutputFormat::Json {
                return Err(Error::InvalidArgument(
                    "jfr print: only one output format (--xml, --json, --exact) may be specified"
                        .to_string(),
                ));
            }
            options.format = OutputFormat::Json;
            format_set = true;
        } else if arg == "--exact" {
            if format_set && options.format != OutputFormat::Text {
                return Err(Error::InvalidArgument(
                    "jfr print: --exact cannot be combined with --xml or --json".to_string(),
                ));
            }
            options.exact = true;
            format_set = true;
        } else if let Some(val) = take_opt_value(args, &mut i, "--events")? {
            options.filter.events.extend(parse_filter_list(&val));
        } else if let Some(val) = take_opt_value(args, &mut i, "--categories")? {
            options.filter.categories.extend(parse_filter_list(&val));
        } else if let Some(val) = take_opt_value(args, &mut i, "--stack-depth")? {
            options.stack_depth = val.parse::<usize>().map_err(|_| {
                Error::InvalidArgument(format!("jfr print: invalid --stack-depth '{val}'"))
            })?;
        } else if arg.starts_with('-') {
            return Err(Error::InvalidArgument(format!(
                "jfr print: unknown option '{arg}'"
            )));
        } else if file.is_none() {
            file = Some(PathBuf::from(arg));
        } else {
            return Err(Error::InvalidArgument(format!(
                "jfr print: unexpected argument '{arg}'"
            )));
        }
        i += 1;
    }

    let path = file.ok_or_else(|| Error::InvalidArgument("jfr print: missing file".to_string()))?;
    let recording = Recording::open(&path)?;
    let mut rendered = String::new();
    format_events(&recording, &options, &mut rendered)?;
    write!(stdout, "{rendered}")?;
    Ok(())
}

fn cmd_summary<W: Write>(args: &[String], stdout: &mut W) -> Result<()> {
    let Some(path) = args.first() else {
        return Err(Error::InvalidArgument(
            "jfr summary: missing file".to_string(),
        ));
    };
    if let Some(extra) = args.get(1) {
        return Err(Error::InvalidArgument(format!(
            "jfr summary: unexpected argument '{extra}'"
        )));
    }
    let recording = Recording::open(path)?;
    let summary = summarize(&recording)?;
    write!(stdout, "{}", format_summary(&summary))?;
    Ok(())
}

fn cmd_metadata<W: Write>(args: &[String], stdout: &mut W) -> Result<()> {
    let mut filter = EventFilter::default();
    let mut file: Option<PathBuf> = None;

    let mut i = 0usize;
    while let Some(arg) = args.get(i) {
        if let Some(val) = take_opt_value(args, &mut i, "--events")? {
            filter.events.extend(parse_filter_list(&val));
        } else if let Some(val) = take_opt_value(args, &mut i, "--categories")? {
            filter.categories.extend(parse_filter_list(&val));
        } else if arg.starts_with('-') {
            return Err(Error::InvalidArgument(format!(
                "jfr metadata: unknown option '{arg}'"
            )));
        } else if file.is_none() {
            file = Some(PathBuf::from(arg));
        } else {
            return Err(Error::InvalidArgument(format!(
                "jfr metadata: unexpected argument '{arg}'"
            )));
        }
        i += 1;
    }

    let metadata = if let Some(path) = file {
        let recording = Recording::open(&path)?;
        recording
            .metadata()
            .cloned()
            .unwrap_or_else(Metadata::built_in_default)
    } else {
        Metadata::built_in_default()
    };

    write!(stdout, "{}", format_metadata(&metadata, &filter))?;
    Ok(())
}

fn cmd_assemble<W: Write>(args: &[String], stdout: &mut W) -> Result<()> {
    let (Some(repo_arg), Some(out_arg)) = (args.first(), args.get(1)) else {
        return Err(Error::InvalidArgument(
            "jfr assemble: expected <repository> <file>".to_string(),
        ));
    };
    if let Some(extra) = args.get(2) {
        return Err(Error::InvalidArgument(format!(
            "jfr assemble: unexpected argument '{extra}'"
        )));
    }
    let repo = Path::new(repo_arg);
    let output = Path::new(out_arg);
    let result = assemble(repo, output)
        .map_err(|error| Error::InvalidArgument(format!("jfr assemble: {error}")))?;
    writeln!(stdout)?;
    writeln!(stdout, "Assembling files...")?;
    writeln!(stdout)?;
    for path in &result.source_files {
        writeln!(stdout, " {}", path.display())?;
    }
    writeln!(stdout)?;
    writeln!(stdout, "Finished.")?;
    Ok(())
}

fn cmd_disassemble<W: Write>(args: &[String], stdout: &mut W) -> Result<()> {
    let mut output_dir = PathBuf::from(".");
    let mut max_chunks: Option<usize> = None;
    let mut max_size: Option<u64> = None;
    let mut file: Option<PathBuf> = None;

    let mut i = 0usize;
    while let Some(arg) = args.get(i) {
        if let Some(val) = take_opt_value(args, &mut i, "--output")? {
            output_dir = PathBuf::from(val);
        } else if let Some(val) = take_opt_value(args, &mut i, "--max-chunks")? {
            max_chunks = Some(val.parse::<usize>().map_err(|_| {
                Error::InvalidArgument(format!("jfr disassemble: invalid --max-chunks '{val}'"))
            })?);
        } else if let Some(val) = take_opt_value(args, &mut i, "--max-size")? {
            max_size = Some(parse_byte_size(&val)?);
        } else if arg.starts_with('-') {
            return Err(Error::InvalidArgument(format!(
                "jfr disassemble: unknown option '{arg}'"
            )));
        } else if file.is_none() {
            file = Some(PathBuf::from(arg));
        } else {
            return Err(Error::InvalidArgument(format!(
                "jfr disassemble: unexpected argument '{arg}'"
            )));
        }
        i += 1;
    }

    let input = file.ok_or_else(|| {
        Error::InvalidArgument("jfr disassemble: missing recording file".to_string())
    })?;
    writeln!(stdout)?;
    writeln!(stdout, "Examining recording {} ...", input.display())?;

    let opts = DisassembleOptions {
        output_dir,
        max_chunks,
        max_size,
    };
    let result = disassemble(&input, &opts)
        .map_err(|err| Error::InvalidArgument(format!("jfr disassemble: {err}")))?;

    writeln!(stdout)?;
    writeln!(
        stdout,
        "File consists of {} chunks. The recording will be split into {} files",
        result.total_chunks,
        result.files.len()
    )?;
    writeln!(stdout)?;
    for f in &result.files {
        writeln!(stdout, "Writing {} ... {}", f.path.display(), f.size_bytes)?;
    }
    Ok(())
}

fn cmd_scrub<W: Write>(args: &[String], stdout: &mut W) -> Result<()> {
    let mut filter = ScrubFilter::default();
    let mut positionals: Vec<PathBuf> = Vec::new();

    let mut i = 0usize;
    while let Some(arg) = args.get(i) {
        if let Some(val) = take_opt_value(args, &mut i, "--include-events")? {
            filter.push(
                FilterAction::Include,
                FilterTarget::Event,
                parse_filter_list(&val),
            );
        } else if let Some(val) = take_opt_value(args, &mut i, "--exclude-events")? {
            filter.push(
                FilterAction::Exclude,
                FilterTarget::Event,
                parse_filter_list(&val),
            );
        } else if let Some(val) = take_opt_value(args, &mut i, "--include-categories")? {
            filter.push(
                FilterAction::Include,
                FilterTarget::Category,
                parse_filter_list(&val),
            );
        } else if let Some(val) = take_opt_value(args, &mut i, "--exclude-categories")? {
            filter.push(
                FilterAction::Exclude,
                FilterTarget::Category,
                parse_filter_list(&val),
            );
        } else if let Some(val) = take_opt_value(args, &mut i, "--include-threads")? {
            filter.push(
                FilterAction::Include,
                FilterTarget::Thread,
                parse_filter_list(&val),
            );
        } else if let Some(val) = take_opt_value(args, &mut i, "--exclude-threads")? {
            filter.push(
                FilterAction::Exclude,
                FilterTarget::Thread,
                parse_filter_list(&val),
            );
        } else if arg.starts_with('-') {
            return Err(Error::InvalidArgument(format!(
                "jfr scrub: unknown option '{arg}'"
            )));
        } else {
            positionals.push(PathBuf::from(arg));
        }
        i += 1;
    }

    let Some(input) = positionals.first() else {
        return Err(Error::InvalidArgument(
            "jfr scrub: missing input file".to_string(),
        ));
    };
    if let Some(extra) = positionals.get(2) {
        return Err(Error::InvalidArgument(format!(
            "jfr scrub: unexpected argument '{}'",
            extra.display()
        )));
    }
    let output = positionals
        .get(1)
        .cloned()
        .unwrap_or_else(|| default_scrub_output_path(input));

    let result = scrub(input, &output, &filter)?;
    writeln!(stdout, "Scrubbed recording file written to:")?;
    writeln!(stdout, "{}", output.display())?;
    writeln!(stdout, "Removed events:")?;
    for (name, (removed, total)) in &result.removed_by_type {
        writeln!(stdout, "{name} {removed}/{total}")?;
    }
    Ok(())
}

fn cmd_view<W: Write>(args: &[String], stdout: &mut W) -> Result<()> {
    let mut options = ViewOptions::default();
    let mut positionals: Vec<String> = Vec::new();

    let mut i = 0usize;
    while let Some(arg) = args.get(i) {
        if arg == "--verbose" {
            options.verbose = true;
        } else if let Some(val) = take_opt_value(args, &mut i, "--width")? {
            options.width = Some(val.parse::<usize>().map_err(|_| {
                Error::InvalidArgument(format!("jfr view: invalid --width '{val}'"))
            })?);
        } else if let Some(val) = take_opt_value(args, &mut i, "--cell-height")? {
            options.cell_height = Some(val.parse::<usize>().map_err(|_| {
                Error::InvalidArgument(format!("jfr view: invalid --cell-height '{val}'"))
            })?);
        } else if let Some(val) = take_opt_value(args, &mut i, "--truncate")? {
            options.truncate = match val.as_str() {
                "beginning" => TruncateMode::Beginning,
                "end" => TruncateMode::End,
                _ => {
                    return Err(Error::InvalidArgument(format!(
                        "jfr view: invalid --truncate '{val}' (expected 'beginning' or 'end')"
                    )));
                }
            };
        } else if arg.starts_with('-') {
            return Err(Error::InvalidArgument(format!(
                "jfr view: unknown option '{arg}'"
            )));
        } else {
            positionals.push(arg.clone());
        }
        i += 1;
    }

    let (Some(view_name), Some(file_path)) = (positionals.first(), positionals.get(1)) else {
        return Err(Error::InvalidArgument(
            "jfr view: expected <view> <file>".to_string(),
        ));
    };
    if let Some(extra) = positionals.get(2) {
        return Err(Error::InvalidArgument(format!(
            "jfr view: unexpected argument '{extra}'"
        )));
    }

    let recording = Recording::open(file_path)?;
    let rendered = render_view(&recording, view_name, &options)?;
    write!(stdout, "{rendered}")?;
    Ok(())
}

fn cmd_configure<R: BufRead, W: Write>(
    args: &[String],
    stdin: &mut R,
    stdout: &mut W,
) -> Result<()> {
    let mut interactive = false;
    let mut verbose = false;
    let mut inputs: Vec<String> = Vec::new();
    let mut output = PathBuf::from("custom.jfc");
    let mut assignments: Vec<String> = Vec::new();

    let mut i = 0usize;
    while let Some(arg) = args.get(i) {
        if arg == "--interactive" {
            interactive = true;
        } else if arg == "--verbose" {
            verbose = true;
        } else if let Some(val) = take_opt_value(args, &mut i, "--input")? {
            for part in val.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                inputs.push(part.to_string());
            }
        } else if let Some(val) = take_opt_value(args, &mut i, "--output")? {
            output = PathBuf::from(val);
        } else if arg.starts_with('-') {
            return Err(Error::InvalidArgument(format!(
                "jfr configure: unknown option '{arg}'"
            )));
        } else if arg.contains('=') {
            assignments.push(arg.clone());
        } else {
            return Err(Error::InvalidArgument(format!(
                "jfr configure: invalid argument '{arg}' (expected option=value or event#setting=value)"
            )));
        }
        i += 1;
    }

    let mut config = load_input_configurations(&inputs)?;
    config.label = "Custom".to_string();

    if interactive {
        run_interactive_wizard(&mut config, stdin, stdout)?;
    }

    for spec in &assignments {
        let Some((lhs, rhs)) = spec.split_once('=') else {
            return Err(Error::InvalidArgument(format!(
                "jfr configure: invalid assignment '{spec}'"
            )));
        };
        if let Some((event_part, setting_name)) = lhs.split_once('#') {
            let (allow_add, event_name) = event_part
                .strip_prefix('+')
                .map_or((false, event_part), |stripped| (true, stripped));
            let (ev, sn, old, new_val) =
                config.set_event_setting(event_name, setting_name, rhs, allow_add)?;
            if verbose {
                match old {
                    Some(prev) => writeln!(stdout, "{ev}#{sn} = {prev} -> {new_val}")?,
                    None => writeln!(stdout, "+{ev}#{sn} = {new_val}")?,
                }
            }
        } else {
            let changes = config.set_option(lhs, rhs)?;
            if verbose {
                for (ev, sn, old, new_val) in changes {
                    writeln!(stdout, "{ev}#{sn} = {old} -> {new_val}")?;
                }
            }
        }
    }

    config.write_to_file(&output)?;
    writeln!(stdout, "Configuration written successfully to:")?;
    writeln!(stdout, "{}", output.display())?;
    Ok(())
}

fn load_input_configurations(inputs: &[String]) -> Result<Configuration> {
    if inputs.is_empty() {
        return Ok(built_in_default_jfc());
    }
    if inputs.len() == 1
        && inputs
            .first()
            .is_some_and(|s| s.eq_ignore_ascii_case("none"))
    {
        return Ok(Configuration::empty());
    }

    let mut combined: Option<Configuration> = None;
    for item in inputs {
        let cfg = if item.eq_ignore_ascii_case("none") {
            Configuration::empty()
        } else {
            let path = Path::new(item);
            if path.exists() {
                Configuration::from_file(path)?
            } else if item == "default" || item == "default.jfc" {
                built_in_default_jfc()
            } else if item == "profile" || item == "profile.jfc" {
                built_in_profile_jfc()
            } else {
                return Err(Error::InvalidJfc(format!(
                    "could not find input configuration file '{item}'"
                )));
            }
        };
        match &mut combined {
            Some(base) => {
                let existing: std::collections::HashSet<_> =
                    base.controls.iter().map(control_name).collect();
                if let Some(name) = cfg
                    .controls
                    .iter()
                    .map(control_name)
                    .find(|name| existing.contains(name))
                {
                    return Err(Error::InvalidJfc(format!(
                        "control '{name}' is declared in multiple files"
                    )));
                }
                base.merge(cfg);
            }
            None => combined = Some(cfg),
        }
    }
    Ok(combined.unwrap_or_else(Configuration::empty))
}

fn run_interactive_wizard<R: BufRead, W: Write>(
    config: &mut Configuration,
    stdin: &mut R,
    stdout: &mut W,
) -> Result<()> {
    let mut updates: Vec<(String, String)> = Vec::new();
    for ctrl in &config.controls {
        match ctrl {
            ControlElement::Selection {
                name,
                selected,
                label,
                options,
            } => {
                let choices: Vec<&str> = options.iter().map(|o| o.name.as_str()).collect();
                write!(stdout, "{label} ({}) [{selected}]: ", choices.join("/"))?;
                stdout.flush()?;
                let mut line = String::new();
                let _ = stdin.read_line(&mut line)?;
                let trimmed = line.trim();
                if !trimmed.is_empty() {
                    updates.push((name.clone(), trimmed.to_string()));
                }
            }
            ControlElement::Flag { name, label, value } => {
                write!(stdout, "{label} (true/false) [{value}]: ")?;
                stdout.flush()?;
                let mut line = String::new();
                let _ = stdin.read_line(&mut line)?;
                let trimmed = line.trim();
                if !trimmed.is_empty() {
                    updates.push((name.clone(), trimmed.to_string()));
                }
            }
            ControlElement::Text {
                name, label, value, ..
            } => {
                write!(stdout, "{label} [{value}]: ")?;
                stdout.flush()?;
                let mut line = String::new();
                let _ = stdin.read_line(&mut line)?;
                let trimmed = line.trim();
                if !trimmed.is_empty() {
                    updates.push((name.clone(), trimmed.to_string()));
                }
            }
            ControlElement::Condition { .. } => {}
        }
    }
    for (name, val) in updates {
        let _ = config.set_option(&name, &val)?;
    }
    Ok(())
}

fn take_opt_value(args: &[String], index: &mut usize, flag: &str) -> Result<Option<String>> {
    let Some(arg) = args.get(*index) else {
        return Ok(None);
    };
    if arg == flag {
        let Some(next) = args.get(*index + 1) else {
            return Err(Error::InvalidArgument(format!(
                "missing value for option '{flag}'"
            )));
        };
        *index += 1;
        return Ok(Some(next.clone()));
    }
    if let Some(rest) = arg.strip_prefix(flag)
        && let Some(val) = rest.strip_prefix('=')
    {
        return Ok(Some(val.to_string()));
    }
    Ok(None)
}

fn main_usage() -> &'static str {
    "Tool for working with Flight Recorder files (.jfr)\n\
\n\
Before using this tool, you must have a recording file.\n\
A file can be created by starting a recording from command line:\n\
\n\
 java -XX:StartFlightRecording:filename=recording.jfr,duration=30s ...\n\
\n\
Commands:\n\
\n\
 print        Print contents of a recording file\n\
 view         Display event values in a recording file in predefined views\n\
 configure    Configure a .jfc recording configuration file\n\
 metadata     Display event metadata, such as labels, descriptions and field layout\n\
 summary      Display general information about a recording file (.jfr)\n\
 scrub        Scrub contents of a recording file\n\
 assemble     Assemble leftover chunks from a disk repository into a recording file\n\
 disassemble  Disassemble a recording file into smaller files/chunks\n\
 version      Display version of the jfr tool\n\
 help         Display all available commands, or help about a specific command\n\
\n\
For more information about a specific command, use 'jfr help <command>'\n"
}

fn view_help() -> String {
    use std::fmt::Write as _;
    let mut out = String::from(
        "Display event values in a recording file (.jfr) in predefined views\n\
\n\
 jfr view [--verbose]\n\
          [--width <integer>]\n\
          [--truncate <mode>]\n\
          [--cell-height <integer>]\n\
          <view>\n\
          <file>\n\
\n\
  --verbose               Displays the query that makes up the view\n\
  --width <integer>       The width of the view in characters\n\
  --truncate <mode>       How to truncate content ('beginning' or 'end')\n\
  --cell-height <integer> Maximum number of rows in a table cell\n\
  <view>                  Name of the view, event type, 'types', 'all-views', or 'all-events'\n\
  <file>                  Location of the recording file (.jfr)\n\n",
    );

    let sections = [
        ("Java virtual machine views:", ViewCategory::Jvm),
        ("Environment views:", ViewCategory::Environment),
        ("Application views:", ViewCategory::Application),
    ];
    for (title, cat) in sections {
        let _ = writeln!(out, "{title}");
        let names: Vec<&str> = available_views()
            .iter()
            .filter(|v| v.category == cat)
            .map(|v| v.name)
            .collect();
        for chunk in names.chunks(3) {
            out.push(' ');
            for name in chunk {
                let _ = write!(out, "{name:<28}");
            }
            out.push('\n');
        }
        out.push('\n');
    }
    out
}

const PRINT_HELP: &str = "\
Print contents of a recording file

 jfr print [--xml|--json|--exact]
           [--categories <filter>]
           [--events <filter>]
           [--stack-depth <depth>]
           <file>

  --xml                   Print recording in XML format
  --json                  Print recording in JSON format
  --exact                 Pretty-print numbers without rounding
  --categories <filter>   Select events matching a category name
  --events <filter>       Select events matching an event name
  --stack-depth <depth>   Number of frames in stack traces, by default 5
  <file>                  Location of the recording file (.jfr)
";

const SUMMARY_HELP: &str = "\
Display general information about a recording file (.jfr)

 jfr summary <file>

  <file>   Location of the recording file (.jfr)
";

const METADATA_HELP: &str = "\
Display event metadata, such as labels, descriptions and field layout

 jfr metadata [--categories <filter>]
              [--events <filter>]
              [<file>]

  --categories <filter>   Select events matching a category name
  --events <filter>       Select events matching an event name
  <file>                  Location of the recording file (.jfr)
";

const ASSEMBLE_HELP: &str = "\
Assemble leftover chunks from a disk repository into a recording file

 jfr assemble <repository> <file>

  <repository>   Directory where the repository is located
  <file>         Name of the recording file (.jfr) to create
";

const DISASSEMBLE_HELP: &str = "\
Disassemble a recording file into smaller files/chunks

 jfr disassemble [--output <directory>]
                 [--max-chunks <chunks>]
                 [--max-size <size>]
                 <file>

  --output <directory>    Location to write disassembled files (default '.')
  --max-chunks <chunks>   Maximum number of chunks per file (default 5)
  --max-size <size>       Maximum number of bytes per file
  <file>                  Location of the recording file (.jfr)
";

const SCRUB_HELP: &str = "\
Scrub contents of a recording file

 jfr scrub [--include-events <filter>]
           [--exclude-events <filter>]
           [--include-categories <filter>]
           [--exclude-categories <filter>]
           [--include-threads <filter>]
           [--exclude-threads <filter>]
           <input-file>
           [<output-file>]

  --include-events <filter>       Select events matching an event name
  --exclude-events <filter>       Exclude events matching an event name
  --include-categories <filter>   Select events matching a category name
  --exclude-categories <filter>   Exclude events matching a category name
  --include-threads <filter>      Select events matching a thread name
  --exclude-threads <filter>      Exclude events matching a thread name
  <input-file>                    The input file to read events from
  <output-file>                   Output path (default: <stem>-scrubbed.jfr)
";

const CONFIGURE_HELP: &str = "\
Configures a .jfc file

 jfr configure [--interactive] [--verbose]
               [--input <files>] [--output <file>]
               [option=value]* [event-setting=value]*

  --interactive           Interactive wizard mode
  --verbose               Displays the modified settings
  --input <files>         Comma-separated .jfc input files, or 'none' (default: default.jfc)
  --output <file>         Generated output filename (default: custom.jfc)
  option=value            Control option value to modify (e.g., gc=high)
  event-setting=value     Event setting in form [+]<event>#<setting>=<value>
";
