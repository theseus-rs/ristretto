//! `OpenJDK`-compatible `jlink` command-line interface.

mod argfile;

use crate::error::{Error, Result};
use crate::linker::ImageLinker;
use crate::options::{CompressionSpec, JlinkBuilder, LauncherSpec, parse_endian};
use crate::pattern::PatternList;
use crate::plugin::format_plugin_list;
use crate::resolver::suggest_providers;
use crate::source::discover_modules;
use std::collections::BTreeSet;
use std::env;
use std::io::Write;
use std::path::PathBuf;

/// `OpenJDK` `jlink` exit code: success.
pub const EXIT_OK: u8 = 0;
/// `OpenJDK` `jlink` exit code: linker or I/O failure.
pub const EXIT_ERROR: u8 = 1;
/// `OpenJDK` `jlink` exit code: bad command-line option or missing required argument.
pub const EXIT_CMDERR: u8 = 2;

const JAVA_SPEC_VERSION: &str = "25.0.0";

const SHORT_USAGE: &str = "\
Usage: jlink <options> --module-path <modulepath> --add-modules <module>[,<module>...]
Use --help for a list of possible options
";

const HELP_TEXT: &str = "\
Usage: jlink <options> --module-path <modulepath> --add-modules <module>[,<module>...]
Possible options include:
      --add-modules <mod>[,<mod>...]    Root modules to resolve in addition to the
                                        initial modules. <mod> can also be ALL-MODULE-PATH.
      --bind-services                   Link in service provider modules and
                                        their dependences
      --compress <compress>             Compression to use in compressing resources:
                                        Accepted values are:
                                        zip-[0-9], where zip-0 provides no compression,
                                        and zip-9 provides the best compression.
                                        Default is zip-6.
                                        Deprecated values to be removed in a future release:
                                        0:  No compression. Equivalent to zip-0.
                                        1:  Constant String Sharing
                                        2:  Equivalent to zip-6.
      --disable-plugin <pluginname>     Disable the plugin mentioned
      --endian <little|big>             Byte order of generated jimage
                                        (default:native)
  -h, --help, -?                        Print this help message
      --ignore-signing-information      Suppress a fatal error when signed
                                        modular JARs are linked in the image.
                                        The signature related files of the
                                        signed modular JARs are not copied to
                                        the runtime image.
      --launcher <name>=<module>[/<mainclass>]
                                        Add a launcher command of the given
                                        name for the module and the main class
                                        if specified
      --limit-modules <mod>[,<mod>...]  Limit the universe of observable
                                        modules
      --list-plugins                    List available plugins
  -p, --module-path <path>              Module path.
                                        If not specified, the JDKs jmods directory
                                        will be used, if it exists. If specified,
                                        but it does not contain the java.base module,
                                        the JDKs jmods directory will be added,
                                        if it exists.
      --no-header-files                 Exclude include header files
      --no-man-pages                    Exclude man pages
      --output <path>                   Location of output path
      --save-opts <filename>            Save jlink options in the given file
  -G, --strip-debug                     Strip debug information
      --suggest-providers [<name>,...]  Suggest providers that implement the
                                        given service types from the module path
  -v, --verbose                         Enable verbose tracing
      --version                         Version information
      @<filename>                       Read options from file
";

#[derive(Debug)]
enum CliAction {
    Help,
    Version,
    ListPlugins,
    SuggestProviders {
        module_paths: Vec<PathBuf>,
        services: Vec<String>,
        add_modules: Vec<String>,
        limit_modules: Vec<String>,
    },
    Link {
        builder: Box<JlinkBuilder>,
        module_paths: Vec<PathBuf>,
        verbose: bool,
    },
}

/// Run the `OpenJDK`-compatible `jlink` CLI with `args` (excluding `argv[0]`), writing normal
/// output to `stdout` and diagnostics to `stderr`.
///
/// Returns an `OpenJDK`-compatible process exit code ([`EXIT_OK`], [`EXIT_ERROR`], or
/// [`EXIT_CMDERR`]).
pub fn run<W1: Write, W2: Write>(args: &[String], stdout: &mut W1, stderr: &mut W2) -> u8 {
    let expanded = match argfile::expand_args(args) {
        Ok(expanded) => expanded,
        Err(err) => {
            let _ = writeln!(stderr, "Error: {err}");
            return EXIT_CMDERR;
        }
    };

    let action = match parse_cli(&expanded) {
        Ok(action) => action,
        Err(err) => {
            let _ = writeln!(stderr, "Error: {err}");
            let _ = write!(stderr, "{SHORT_USAGE}");
            return EXIT_CMDERR;
        }
    };

    match action {
        CliAction::Help => {
            let _ = write!(stdout, "{HELP_TEXT}");
            EXIT_OK
        }
        CliAction::Version => {
            let _ = writeln!(stdout, "{JAVA_SPEC_VERSION}");
            EXIT_OK
        }
        CliAction::ListPlugins => {
            let _ = write!(stdout, "{}", format_plugin_list());
            EXIT_OK
        }
        CliAction::SuggestProviders {
            module_paths,
            services,
            add_modules,
            limit_modules,
        } => execute_suggest_providers(
            &module_paths,
            &services,
            &add_modules,
            &limit_modules,
            stdout,
            stderr,
        ),
        CliAction::Link {
            builder,
            module_paths,
            verbose,
        } => {
            let resolved_paths = resolve_default_module_paths(&module_paths);
            let options = match builder.module_paths(resolved_paths).build() {
                Ok(opts) => opts,
                Err(Error::MissingOutput) => {
                    let _ = writeln!(stderr, "Error: --output must be specified");
                    let _ = write!(stderr, "{SHORT_USAGE}");
                    return EXIT_CMDERR;
                }
                Err(err) => {
                    let _ = writeln!(stderr, "Error: {err}");
                    return EXIT_CMDERR;
                }
            };

            match ImageLinker::new(options).link() {
                Ok(report) => {
                    for warning in &report.warnings {
                        let _ = writeln!(stderr, "{warning}");
                    }
                    if verbose {
                        for src in &report.module_sources {
                            let _ = writeln!(stdout, "{} {}", src.name, src.location_uri());
                        }
                        if !report.service_bindings.is_empty() {
                            let _ = writeln!(stdout, "\nProviders:");
                            for binding in &report.service_bindings {
                                let _ = writeln!(
                                    stdout,
                                    "  {} provides {} used by {}",
                                    binding.provider_module,
                                    binding.service,
                                    binding.used_by.join(" ")
                                );
                            }
                        }
                    }
                    EXIT_OK
                }
                Err(err) => {
                    let _ = writeln!(stderr, "Error: {err}");
                    EXIT_ERROR
                }
            }
        }
    }
}

fn execute_suggest_providers<W1: Write, W2: Write>(
    module_paths: &[PathBuf],
    services: &[String],
    add_modules: &[String],
    limit_modules: &[String],
    stdout: &mut W1,
    stderr: &mut W2,
) -> u8 {
    let paths = resolve_default_module_paths(module_paths);
    let discovery = match discover_modules(&paths) {
        Ok(d) => d,
        Err(err) => {
            let _ = writeln!(stderr, "Error: {err}");
            return EXIT_ERROR;
        }
    };

    let suggestions = suggest_providers(&discovery, services, add_modules, limit_modules);
    let mut missing: BTreeSet<_> = services.iter().map(String::as_str).collect();
    for provider in &suggestions {
        missing.remove(provider.service.as_str());
    }
    if !missing.is_empty() {
        let names = missing.into_iter().collect::<Vec<_>>().join(",");
        let _ = writeln!(
            stdout,
            "No provider found for service specified to --suggest-providers: {names}"
        );
        if suggestions.is_empty() {
            return EXIT_OK;
        }
    }
    let _ = writeln!(stdout, "\nSuggested providers:");
    for item in suggestions {
        if item.used_by.is_empty() {
            let _ = writeln!(
                stdout,
                "  {} provides {} not used by any observable module",
                item.provider_module, item.service
            );
        } else {
            let _ = writeln!(
                stdout,
                "  {} provides {} used by {}",
                item.provider_module,
                item.service,
                item.used_by.join(" ")
            );
        }
    }
    EXIT_OK
}

/// Append `$JAVA_HOME/jmods` when `--module-path` is omitted or does not contain `java.base`,
/// matching `OpenJDK` `jlink` behavior.
fn resolve_default_module_paths(explicit: &[PathBuf]) -> Vec<PathBuf> {
    let mut paths = explicit.to_vec();
    let Some(java_home) = env::var_os("JAVA_HOME") else {
        return paths;
    };
    let jdk_jmods = PathBuf::from(java_home).join("jmods");
    if !jdk_jmods.is_dir() {
        return paths;
    }

    if paths.is_empty() {
        paths.push(jdk_jmods);
        return paths;
    }

    let has_java_base = discover_modules(&paths).is_ok_and(|d| d.modules.contains_key("java.base"));
    if !has_java_base && !paths.contains(&jdk_jmods) {
        paths.push(jdk_jmods);
    }
    paths
}

#[expect(clippy::too_many_lines)]
fn parse_cli(args: &[String]) -> Result<CliAction> {
    let mut builder = JlinkBuilder::new().saved_args(args.to_vec());
    let mut module_paths: Vec<PathBuf> = Vec::new();
    let mut add_modules: Vec<String> = Vec::new();
    let mut limit_modules: Vec<String> = Vec::new();
    let mut suggest_services: Option<Vec<String>> = None;
    let mut verbose = false;
    let mut has_output = false;

    let mut idx = 0usize;
    while let Some(arg) = args.get(idx) {
        idx += 1;

        match arg.as_str() {
            "-h" | "--help" | "-?" => return Ok(CliAction::Help),
            "--version" => return Ok(CliAction::Version),
            "--list-plugins" => return Ok(CliAction::ListPlugins),
            "-v" | "--verbose" => {
                verbose = true;
                continue;
            }
            "--bind-services" => {
                builder = builder.bind_services(true);
                continue;
            }
            "-G" | "--strip-debug" | "--strip-java-debug-attributes" => {
                builder = builder.strip_debug(true);
                continue;
            }
            "--no-header-files" => {
                builder = builder.no_header_files(true);
                continue;
            }
            "--no-man-pages" => {
                builder = builder.no_man_pages(true);
                continue;
            }
            "--strip-native-commands" => {
                builder = builder.strip_native_commands(true);
                continue;
            }
            "--ignore-signing-information" => {
                builder = builder.ignore_signing_information(true);
                continue;
            }
            "--dedup-legal-notices" => {
                let mut error_on_diff = false;
                if let Some(next) = args.get(idx)
                    && next == "error-if-not-same-content"
                {
                    error_on_diff = true;
                    idx += 1;
                }
                builder = builder.dedup_legal_notices(true, error_on_diff);
                continue;
            }
            "--suggest-providers" => {
                let list = suggest_services.get_or_insert_with(Vec::new);
                if let Some(next) = args.get(idx)
                    && !next.starts_with('-')
                {
                    for item in next.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                        list.push(item.to_string());
                    }
                    idx += 1;
                }
                continue;
            }
            _ => {}
        }

        // Split `--option=value` or consume next token for value-bearing options.
        let (opt, inline_val) = split_option_arg(arg);
        match opt {
            "-p" | "--module-path" => {
                let val = take_value(opt, inline_val, args, &mut idx)?;
                module_paths.extend(split_module_paths(val));
            }
            "--add-modules" => {
                let val = take_value(opt, inline_val, args, &mut idx)?;
                let parsed = split_csv_non_empty(opt, val)?;
                for m in parsed {
                    add_modules.push(m.clone());
                    builder = builder.add_module(m);
                }
            }
            "--limit-modules" => {
                let val = take_value(opt, inline_val, args, &mut idx)?;
                let parsed = split_csv_non_empty(opt, val)?;
                for m in parsed {
                    limit_modules.push(m.clone());
                    builder = builder.limit_module(m);
                }
            }
            "--output" => {
                let val = take_value(opt, inline_val, args, &mut idx)?;
                builder = builder.output(PathBuf::from(val));
                has_output = true;
            }
            "--endian" => {
                let val = take_value(opt, inline_val, args, &mut idx)?;
                builder = builder.endian(parse_endian(val)?);
            }
            "--launcher" => {
                let val = take_value(opt, inline_val, args, &mut idx)?;
                builder = builder.launcher(LauncherSpec::parse(val)?);
            }
            "--compress" => {
                let val = take_value(opt, inline_val, args, &mut idx)?;
                builder = builder.compression_spec(CompressionSpec::parse(val)?);
            }
            "--exclude-jmod-section" => {
                let val = take_value(opt, inline_val, args, &mut idx)?;
                match val {
                    "headers" => builder = builder.no_header_files(true),
                    "man" => builder = builder.no_man_pages(true),
                    other => {
                        return Err(Error::InvalidOption(format!(
                            "invalid --exclude-jmod-section value: {other} (expected 'headers' or 'man')"
                        )));
                    }
                }
            }
            "--exclude-files" => {
                let val = take_value(opt, inline_val, args, &mut idx)?;
                builder = builder.exclude_files(PatternList::parse(val)?);
            }
            "--exclude-resources" => {
                let val = take_value(opt, inline_val, args, &mut idx)?;
                builder = builder.exclude_resources(PatternList::parse(val)?);
            }
            "--include-locales" => {
                let val = take_value(opt, inline_val, args, &mut idx)?;
                let tags = split_csv_non_empty(opt, val)?;
                builder = builder.include_locales(tags);
            }
            "--add-options" => {
                let val = take_value(opt, inline_val, args, &mut idx)?;
                builder = builder.add_options(val);
            }
            "--vendor-version" => {
                let val = take_value(opt, inline_val, args, &mut idx)?;
                builder = builder.vendor_version(val);
            }
            "--vendor-bug-url" => {
                let val = take_value(opt, inline_val, args, &mut idx)?;
                builder = builder.vendor_bug_url(val);
            }
            "--vendor-vm-bug-url" => {
                let val = take_value(opt, inline_val, args, &mut idx)?;
                builder = builder.vendor_vm_bug_url(val);
            }
            "--dedup-legal-notices" => {
                let val = take_value(opt, inline_val, args, &mut idx)?;
                if val == "error-if-not-same-content" {
                    builder = builder.dedup_legal_notices(true, true);
                } else {
                    return Err(Error::InvalidOption(format!(
                        "invalid argument for --dedup-legal-notices: {val}"
                    )));
                }
            }
            "--disable-plugin" => {
                let val = take_value(opt, inline_val, args, &mut idx)?;
                builder = builder.disable_plugin(val);
            }
            "--save-opts" => {
                let val = take_value(opt, inline_val, args, &mut idx)?;
                builder = builder.save_opts(PathBuf::from(val));
            }
            "--suggest-providers" => {
                let val = take_value(opt, inline_val, args, &mut idx)?;
                let list = suggest_services.get_or_insert_with(Vec::new);
                for item in val.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    list.push(item.to_string());
                }
            }
            unknown => {
                return Err(Error::InvalidOption(format!("unknown option: {unknown}")));
            }
        }
    }

    if let Some(services) = suggest_services {
        return Ok(CliAction::SuggestProviders {
            module_paths,
            services,
            add_modules,
            limit_modules,
        });
    }

    if !has_output {
        return Err(Error::MissingOutput);
    }

    Ok(CliAction::Link {
        builder: Box::new(builder),
        module_paths,
        verbose,
    })
}

fn split_option_arg(arg: &str) -> (&str, Option<&str>) {
    if arg.starts_with("--")
        && let Some((opt, val)) = arg.split_once('=')
    {
        return (opt, Some(val));
    }
    (arg, None)
}

fn take_value<'a>(
    opt: &str,
    inline_val: Option<&'a str>,
    args: &'a [String],
    idx: &mut usize,
) -> Result<&'a str> {
    if let Some(val) = inline_val {
        return Ok(val);
    }
    let Some(next) = args.get(*idx) else {
        return Err(Error::InvalidOption(format!("no value given for {opt}")));
    };
    *idx += 1;
    Ok(next.as_str())
}

fn split_csv_non_empty(opt: &str, value: &str) -> Result<Vec<String>> {
    let items: Vec<String> = value
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    if items.is_empty() {
        return Err(Error::InvalidOption(format!(
            "empty module or tag list for {opt}"
        )));
    }
    Ok(items)
}

fn split_module_paths(val: &str) -> Vec<PathBuf> {
    #[cfg(target_family = "wasm")]
    {
        val.split(':')
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .collect()
    }
    #[cfg(not(target_family = "wasm"))]
    {
        env::split_paths(val)
            .filter(|path| !path.as_os_str().is_empty())
            .collect()
    }
}
