use anstyle::{AnsiColor, Style};
use clap::builder::Styles;
use clap::{ArgAction, ArgGroup, Parser, ValueEnum};
use ristretto_vm::{
    AssertionConfiguration, JavaAgent, JdwpOptions, JvmtiAgentSpec, ShareMode, parse_memory_size,
};
use std::env;
use std::ffi::{OsStr, OsString};
use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;

const CYAN: Style = AnsiColor::Cyan.on_default();
const GREEN: Style = AnsiColor::Green.on_default();
const GREEN_BOLD: Style = AnsiColor::Green.on_default().bold();
const RED_BOLD: Style = AnsiColor::Red.on_default().bold();
const YELLOW: Style = AnsiColor::Yellow.on_default();
const STYLES: Styles = Styles::styled()
    .header(GREEN_BOLD)
    .usage(GREEN_BOLD)
    .literal(CYAN)
    .placeholder(CYAN)
    .error(RED_BOLD)
    .valid(GREEN)
    .invalid(YELLOW);

/// Verification mode for class files.
///
/// This corresponds to the `-Xverify` JVM options:
/// - `-Xverify:all` - Verify all classes
/// - `-Xverify:remote` - Verify only classes loaded from network (default)
/// - `-Xverify:none` - Skip verification entirely
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum VerifyMode {
    /// Verify all classes.
    All,
    /// Verify only remote/untrusted classes (default).
    #[default]
    Remote,
    /// Skip verification entirely.
    None,
}

/// Finalization mode (JEP 421 `--finalization=enabled|disabled`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum FinalizationMode {
    /// Enable object finalization (default).
    #[default]
    Enabled,
    /// Disable object finalization.
    Disabled,
}

/// Native access enforcement mode (JEP 472 `--illegal-native-access=allow|warn|deny`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum IllegalNativeAccessMode {
    /// Allow restricted native access without warning.
    Allow,
    /// Allow restricted native access with a warning (default on Java 24+).
    Warn,
    /// Throw `IllegalCallerException` on restricted native access.
    Deny,
}

#[expect(clippy::struct_excessive_bools)]
#[derive(Debug, Parser)]
pub struct XOptions {
    #[arg(short = 'X', help = "print help on extra options to the error stream")]
    pub x_help: bool,

    #[arg(
        long = "help-extra",
        help = "print help on extra options to the output stream"
    )]
    pub help_extra: bool,

    #[arg(long = "Xbatch", hide = true, action = ArgAction::SetFalse)]
    pub batch_compilation: bool,

    #[arg(long = "Xcomp", hide = true)]
    pub compilation: bool,

    #[arg(long = "Xdebug", hide = true)]
    pub debug: bool,

    #[arg(long = "Xint", hide = true)]
    pub interpreted: bool,

    #[arg(long = "Xcheck-jni", hide = true, overrides_with = "check_jni")]
    pub check_jni: bool,

    #[arg(long = "Xverify", hide = true, default_value = "remote", value_enum)]
    pub verify: VerifyMode,

    #[arg(long = "Xshare", hide = true)]
    pub share: Option<String>,

    #[arg(
        long = "XstartOnFirstThread",
        hide = true,
        overrides_with = "start_on_first_thread"
    )]
    pub start_on_first_thread: bool,
}

#[derive(Debug, Parser)]
#[command(
    name = "java",
    about = "Ristretto JVM",
    help_expected = false,
    trailing_var_arg = true,
    disable_help_flag = true,
    after_help = "Assertion Options:\n  -ea[:<packagename>...|:<classname>]\n  -enableassertions[:<packagename>...|:<classname>]\n      enable assertions with specified granularity\n  -da[:<packagename>...|:<classname>]\n  -disableassertions[:<packagename>...|:<classname>]\n      disable assertions with specified granularity\n  -esa | -enablesystemassertions\n      enable system assertions\n  -dsa | -disablesystemassertions\n      disable system assertions"
)]
#[command(group(
    ArgGroup::new("execution")
        .args(&["mainclass", "jar", "module"])
))]
#[clap(styles=STYLES)]
pub struct Arguments {
    #[arg(help = "the main class or Java source file to execute")]
    pub mainclass: Option<String>,

    #[arg(
        long = "source",
        help = "launch a source file using the specified Java release",
        requires = "mainclass",
        conflicts_with_all = ["jar", "module"]
    )]
    pub source: Option<String>,

    #[arg(
        long = "jar",
        help = "execute a jar file",
        conflicts_with = "mainclass"
    )]
    pub jar: Option<OsString>,

    #[arg(
        short = 'm',
        long = "module",
        help = "execute module[/mainclass]",
        conflicts_with_all = ["mainclass", "jar"]
    )]
    pub module: Option<String>,

    #[arg(
        long = "classpath",
        visible_aliases = ["cp", "class-path"],
        help = "class search path of directories and zip/jar files"
    )]
    pub classpath: Option<OsString>,

    #[arg(
        short = 'p',
        long = "module-path",
        help = "module path for modular JARs",
        value_delimiter = if cfg!(windows) { ';' } else { ':' }
    )]
    pub module_path: Option<Vec<OsString>>,

    #[arg(
        long = "upgrade-module-path",
        help = "upgrade module path",
        value_delimiter = if cfg!(windows) { ';' } else { ':' }
    )]
    pub upgrade_module_path: Option<Vec<OsString>>,

    #[arg(
        long = "add-modules",
        help = "additional root modules (e.g., ALL-DEFAULT, ALL-SYSTEM, or module names)",
        value_delimiter = ','
    )]
    pub add_modules: Option<Vec<String>>,

    #[arg(
        long = "limit-modules",
        help = "limit observable modules",
        value_delimiter = ','
    )]
    pub limit_modules: Option<Vec<String>>,

    #[arg(long = "add-reads", help = "add read edges (SOURCE=TARGET,...)")]
    pub add_reads: Option<Vec<String>>,

    #[arg(long = "add-exports", help = "add exports (SOURCE/PACKAGE=TARGET,...)")]
    pub add_exports: Option<Vec<String>>,

    #[arg(long = "add-opens", help = "add opens (SOURCE/PACKAGE=TARGET,...)")]
    pub add_opens: Option<Vec<String>>,

    #[arg(long = "patch-module", help = "patch module (MODULE=PATH)")]
    pub patch_module: Option<Vec<String>>,

    #[arg(short = 'D', help = "define a system property")]
    pub properties: Option<Vec<String>>,

    #[arg(
        help = "additional parameters to pass to the main class",
        allow_hyphen_values = true
    )]
    pub parameters: Option<Vec<String>>,

    #[arg(
        long = "enable-preview",
        help = "allow classes to depend on preview features of this release"
    )]
    pub enable_preview: bool,

    #[arg(
        long = "finalization",
        default_value = "enabled",
        value_enum,
        help = "enable or disable object finalization (JEP 421)"
    )]
    pub finalization: FinalizationMode,

    #[arg(
        long = "enable-native-access",
        value_parser = clap::builder::NonEmptyStringValueParser::new(),
        help = "allow code in modules (or ALL-UNNAMED) to perform restricted native operations"
    )]
    pub enable_native_access: Option<Vec<String>>,

    #[arg(
        long = "illegal-native-access",
        value_enum,
        action = ArgAction::Append,
        help = "configure handling of restricted native access (JEP 472)"
    )]
    pub illegal_native_access: Vec<IllegalNativeAccessMode>,

    #[arg(long = "version", help = "display the version of this tool")]
    pub version: bool,

    #[arg(short = 'h', long = "help", help = "print help information")]
    pub help: bool,

    #[command(flatten)]
    pub x_options: XOptions,

    #[arg(skip)]
    pub assertions: AssertionConfiguration,

    #[arg(skip)]
    pub java_agents: Vec<JavaAgent>,

    #[arg(skip)]
    pub jdwp: Option<JdwpOptions>,

    #[arg(skip)]
    pub native_agents: Vec<JvmtiAgentSpec>,

    #[arg(skip)]
    pub vm_args: Vec<String>,

    #[arg(skip)]
    pub max_heap_size: Option<usize>,

    #[arg(skip)]
    pub initial_heap_size: Option<usize>,

    #[arg(skip)]
    pub stack_size: Option<usize>,

    #[arg(skip)]
    pub max_metaspace_size: Option<usize>,

    #[arg(skip)]
    pub shared_archive_file: Option<PathBuf>,
}

struct PreprocessedArgs {
    clap_args: Vec<OsString>,
    trailing: Option<Vec<String>>,
    assertions: AssertionConfiguration,
    java_agents: Vec<JavaAgent>,
    jdwp: Option<JdwpOptions>,
    native_agents: Vec<JvmtiAgentSpec>,
    vm_args: Vec<String>,
    max_heap_size: Option<usize>,
    initial_heap_size: Option<usize>,
    stack_size: Option<usize>,
    max_metaspace_size: Option<usize>,
    shared_archive_file: Option<PathBuf>,
}

impl Arguments {
    pub fn parse() -> Self {
        Self::try_parse_args(env::args_os()).unwrap_or_else(|error| error.exit())
    }

    /// Parses command line arguments using Java launcher option normalization and trailing
    /// program-argument semantics for main classes, `-jar`, and `-m`/`--module`.
    pub fn try_parse_args<I, T>(arguments: I) -> Result<Self, clap::Error>
    where
        I: IntoIterator<Item = T>,
        T: Into<OsString>,
    {
        let raw: Vec<OsString> = arguments.into_iter().map(Into::into).collect();
        if let Some(fast) = Self::try_parse_fast(&raw) {
            return Ok(fast);
        }
        Self::try_parse_with_clap(raw)
    }

    fn try_parse_with_clap(raw: Vec<OsString>) -> Result<Self, clap::Error> {
        let preprocessed = Self::preprocess_and_split_args(raw)?;
        if let (Some(initial), Some(max)) =
            (preprocessed.initial_heap_size, preprocessed.max_heap_size)
            && max > 0
            && initial > max
        {
            return Err(clap::Error::raw(
                clap::error::ErrorKind::ValueValidation,
                format!("Initial heap size ({initial}) exceeds maximum heap size ({max})\n"),
            ));
        }
        let mut cli = Self::try_parse_from(preprocessed.clap_args)?;
        cli.assertions = preprocessed.assertions;
        cli.java_agents = preprocessed.java_agents;
        cli.jdwp = preprocessed.jdwp;
        cli.native_agents = preprocessed.native_agents;
        cli.vm_args = preprocessed.vm_args;
        cli.max_heap_size = preprocessed.max_heap_size;
        cli.initial_heap_size = preprocessed.initial_heap_size;
        cli.stack_size = preprocessed.stack_size;
        cli.max_metaspace_size = preprocessed.max_metaspace_size;
        cli.shared_archive_file = preprocessed.shared_archive_file;
        if let Some(trailing) = preprocessed.trailing
            && !trailing.is_empty()
        {
            cli.parameters.get_or_insert_with(Vec::new).extend(trailing);
        }
        Ok(cli)
    }

    /// Fast zero-`clap` parser for standard `java` invocations (`-version`, `-cp`, `-Xint`,
    /// `-Xshare:*`, `-XX:SharedArchiveFile=*`, `-Xmx`/`-Xms`/`-Xss`, `-D*`, `<MainClass> ...`).
    ///
    /// Returns `None` for any uncommon, duplicate, malformed, help, module, JAR, or agent flag so
    /// `clap` handles full validation and error formatting identically.
    #[expect(
        clippy::too_many_lines,
        reason = "single-pass zero-clap fast path covering common JVM launcher flags"
    )]
    fn try_parse_fast(raw: &[OsString]) -> Option<Self> {
        if raw.len() <= 1 {
            return None;
        }
        let mut cli = Self {
            mainclass: None,
            source: None,
            jar: None,
            module: None,
            classpath: None,
            module_path: None,
            upgrade_module_path: None,
            add_modules: None,
            limit_modules: None,
            add_reads: None,
            add_exports: None,
            add_opens: None,
            patch_module: None,
            properties: None,
            parameters: None,
            enable_preview: false,
            finalization: FinalizationMode::Enabled,
            enable_native_access: None,
            illegal_native_access: Vec::new(),
            version: false,
            help: false,
            x_options: XOptions {
                x_help: false,
                help_extra: false,
                batch_compilation: true,
                compilation: false,
                debug: false,
                interpreted: false,
                check_jni: false,
                start_on_first_thread: false,
                verify: VerifyMode::Remote,
                share: None,
            },
            assertions: AssertionConfiguration::new(),
            java_agents: Vec::new(),
            jdwp: None,
            native_agents: Vec::new(),
            vm_args: Vec::new(),
            max_heap_size: None,
            initial_heap_size: None,
            stack_size: None,
            max_metaspace_size: None,
            shared_archive_file: None,
        };
        let mut seen_verify = false;
        let mut seen_batch = false;
        let mut index = 1;
        while let Some(raw_arg) = raw.get(index) {
            let text = raw_arg.to_str()?;
            if !text.starts_with('-') {
                if text.is_empty() {
                    return None;
                }
                // Fall back to clap if any trailing argument is non-UTF-8 so both parser paths
                // behave identically on Unix non-UTF-8 arguments after `<MainClass>`.
                if raw
                    .get(index + 1..)
                    .is_some_and(|slice| slice.iter().any(|arg| arg.to_str().is_none()))
                {
                    return None;
                }
                cli.mainclass = Some(text.to_owned());
                cli.parameters = Self::collect_trailing(raw, index + 1);
                break;
            }
            match text {
                "-version" | "--version" => {
                    if cli.version {
                        return None;
                    }
                    cli.version = true;
                    cli.vm_args.push(text.to_owned());
                }
                "-Xint" | "--Xint" => {
                    if cli.x_options.interpreted {
                        return None;
                    }
                    cli.x_options.interpreted = true;
                    cli.vm_args.push(text.to_owned());
                }
                "-Xbatch" | "--Xbatch" => {
                    if seen_batch {
                        return None;
                    }
                    seen_batch = true;
                    cli.x_options.batch_compilation = false;
                    cli.vm_args.push(text.to_owned());
                }
                "-Xcomp" | "--Xcomp" => {
                    if cli.x_options.compilation {
                        return None;
                    }
                    cli.x_options.compilation = true;
                    cli.vm_args.push(text.to_owned());
                }
                "-Xdebug" | "--Xdebug" => {
                    if cli.x_options.debug {
                        return None;
                    }
                    cli.x_options.debug = true;
                    cli.vm_args.push(text.to_owned());
                }
                "-Xcheck:jni" | "--Xcheck-jni" => {
                    cli.x_options.check_jni = true;
                    cli.vm_args.push(text.to_owned());
                }
                "-Xverify" | "-Xverify:remote" | "--Xverify=remote" => {
                    if seen_verify {
                        return None;
                    }
                    seen_verify = true;
                    cli.x_options.verify = VerifyMode::Remote;
                    cli.vm_args.push(text.to_owned());
                }
                "-Xverify:all" | "--Xverify=all" => {
                    if seen_verify {
                        return None;
                    }
                    seen_verify = true;
                    cli.x_options.verify = VerifyMode::All;
                    cli.vm_args.push(text.to_owned());
                }
                "-Xverify:none" | "--Xverify=none" => {
                    if seen_verify {
                        return None;
                    }
                    seen_verify = true;
                    cli.x_options.verify = VerifyMode::None;
                    cli.vm_args.push(text.to_owned());
                }
                "-Xshare:off" | "-Xshare:auto" | "-Xshare:on" | "-Xshare:dump" => {
                    if cli.x_options.share.is_some() {
                        return None;
                    }
                    let mode = text.strip_prefix("-Xshare:")?;
                    cli.x_options.share = Some(mode.to_owned());
                    cli.vm_args.push(text.to_owned());
                }
                "-cp" | "--cp" | "-classpath" | "--classpath" | "-class-path" | "--class-path" => {
                    if cli.classpath.is_some() {
                        return None;
                    }
                    let val = raw.get(index + 1)?;
                    if val.to_str().is_some_and(|s| s.starts_with('-')) {
                        return None;
                    }
                    cli.classpath = Some(val.clone());
                    cli.vm_args.push(text.to_owned());
                    cli.vm_args.push(val.to_string_lossy().into_owned());
                    index += 2;
                    continue;
                }
                _ => {
                    if let Some(cp_val) = text
                        .strip_prefix("-cp=")
                        .or_else(|| text.strip_prefix("--cp="))
                        .or_else(|| text.strip_prefix("-classpath="))
                        .or_else(|| text.strip_prefix("--classpath="))
                        .or_else(|| text.strip_prefix("-class-path="))
                        .or_else(|| text.strip_prefix("--class-path="))
                    {
                        if cli.classpath.is_some() {
                            return None;
                        }
                        cli.classpath = Some(OsString::from(cp_val));
                        cli.vm_args.push(text.to_owned());
                    } else if let Some(spec) = text.strip_prefix("-XX:SharedArchiveFile=") {
                        if spec.is_empty() {
                            return None;
                        }
                        cli.shared_archive_file = Some(PathBuf::from(spec));
                        cli.vm_args.push(text.to_owned());
                    } else if let Some(spec) = text.strip_prefix("-Xmx") {
                        let bytes = parse_memory_size(spec).ok()?;
                        cli.max_heap_size = Some(bytes);
                        cli.vm_args.push(text.to_owned());
                    } else if let Some(spec) = text.strip_prefix("-Xms") {
                        let bytes = parse_memory_size(spec).ok()?;
                        cli.initial_heap_size = Some(bytes);
                        cli.vm_args.push(text.to_owned());
                    } else if let Some(spec) = text.strip_prefix("-Xss") {
                        let bytes = parse_memory_size(spec).ok()?;
                        cli.stack_size = Some(bytes);
                        cli.vm_args.push(text.to_owned());
                    } else if let Some(spec) = text.strip_prefix("-XX:MaxMetaspaceSize=") {
                        let bytes = parse_memory_size(spec).ok()?;
                        cli.max_metaspace_size = Some(bytes);
                        cli.vm_args.push(text.to_owned());
                    } else if let Some(prop) = text.strip_prefix("-D")
                        && !prop.is_empty()
                        && !prop.starts_with('=')
                    {
                        cli.properties
                            .get_or_insert_with(Vec::new)
                            .push(prop.to_owned());
                        cli.vm_args.push(text.to_owned());
                    } else {
                        return None;
                    }
                }
            }
            index += 1;
        }
        if let (Some(initial), Some(max)) = (cli.initial_heap_size, cli.max_heap_size)
            && max > 0
            && initial > max
        {
            return None;
        }
        Some(cli)
    }

    fn collect_trailing(arguments: &[OsString], start: usize) -> Option<Vec<String>> {
        arguments
            .get(start..)
            .filter(|s| !s.is_empty())
            .map(|slice| {
                slice
                    .iter()
                    .map(|arg| arg.to_string_lossy().into_owned())
                    .collect()
            })
    }

    /// Returns `true` if a normalized launcher option expects a separate following value token.
    fn option_takes_value(option: &str) -> bool {
        matches!(
            option,
            "--source"
                | "--jar"
                | "-m"
                | "--module"
                | "--classpath"
                | "--cp"
                | "--class-path"
                | "-p"
                | "--module-path"
                | "--upgrade-module-path"
                | "--add-modules"
                | "--limit-modules"
                | "--add-reads"
                | "--add-exports"
                | "--add-opens"
                | "--patch-module"
                | "-D"
                | "--finalization"
                | "--enable-native-access"
                | "--illegal-native-access"
                | "--Xverify"
                | "--Xshare"
        )
    }

    /// Preprocesses the command line arguments to replace short options with long options,
    /// capture raw JVM runtime arguments, `-javaagent` specs, and ordered assertion directives,
    /// and split off trailing application arguments after `-jar` or `-m`/`--module`.
    #[expect(
        clippy::too_many_lines,
        reason = "single-pass launcher argument normalizer handling assertions, javaagents, and target splitting"
    )]
    fn preprocess_and_split_args(
        arguments: Vec<OsString>,
    ) -> Result<PreprocessedArgs, clap::Error> {
        let mut assertions = AssertionConfiguration::new();
        let mut java_agents = Vec::new();
        let mut jdwp = None;
        let mut native_agents = Vec::new();
        let mut vm_args = Vec::new();
        let mut max_heap_size = None;
        let mut initial_heap_size = None;
        let mut stack_size = None;
        let mut max_metaspace_size = None;
        let mut shared_archive_file = None;
        let Some(program) = arguments.first() else {
            return Ok(PreprocessedArgs {
                clap_args: arguments,
                trailing: None,
                assertions,
                java_agents,
                jdwp,
                native_agents,
                vm_args,
                max_heap_size,
                initial_heap_size,
                stack_size,
                max_metaspace_size,
                shared_archive_file,
            });
        };

        let mut clap_args = Vec::with_capacity(arguments.len() + 1);
        clap_args.push(program.clone());
        let mut option_value = false;
        let mut index = 1;

        while let Some(raw_arg) = arguments.get(index) {
            if option_value {
                vm_args.push(raw_arg.to_string_lossy().into_owned());
                clap_args.push(raw_arg.clone());
                option_value = false;
                index += 1;
                continue;
            }
            if raw_arg == "--" {
                if let Some(rest) = arguments.get(index..) {
                    clap_args.extend_from_slice(rest);
                }
                break;
            }
            if !raw_arg.to_string_lossy().starts_with('-') {
                // Stop clap from consuming recognized options belonging to the program.
                clap_args.push(OsString::from("--"));
                if let Some(rest) = arguments.get(index..) {
                    clap_args.extend_from_slice(rest);
                }
                break;
            }
            if let Some(flag) = raw_arg.to_str()
                && assertions.apply_cli_flag(flag)
            {
                vm_args.push(flag.to_owned());
                index += 1;
                continue;
            }
            if let Some(flag) = raw_arg.to_str()
                && let Some(spec) = flag.strip_prefix("-javaagent:")
            {
                let (jar_path, options) = match spec.split_once('=') {
                    Some((jar, opts)) => (jar, Some(opts.to_owned())),
                    None => (spec, None),
                };
                if !jar_path.is_empty() {
                    java_agents.push(JavaAgent::new(PathBuf::from(jar_path), options));
                }
                vm_args.push(flag.to_owned());
                index += 1;
                continue;
            }
            if let Some(flag) = raw_arg.to_str()
                && let Some(spec) = flag.strip_prefix("-agentlib:")
            {
                let (lib_name, opts) = match spec.split_once('=') {
                    Some((name, opts)) => (name, Some(opts)),
                    None => (spec, None),
                };
                if lib_name == "jdwp" {
                    let parsed = JdwpOptions::parse(opts.unwrap_or("")).map_err(|error| {
                        clap::Error::raw(
                            clap::error::ErrorKind::ValueValidation,
                            format!("{error}\n"),
                        )
                    })?;
                    jdwp = Some(parsed);
                } else {
                    let agent = JvmtiAgentSpec::parse_agentlib(spec).map_err(|error| {
                        clap::Error::raw(
                            clap::error::ErrorKind::ValueValidation,
                            format!("{error}\n"),
                        )
                    })?;
                    native_agents.push(agent);
                }
                vm_args.push(flag.to_owned());
                index += 1;
                continue;
            }
            if let Some(flag) = raw_arg.to_str()
                && let Some(spec) = flag.strip_prefix("-agentpath:")
            {
                let agent = JvmtiAgentSpec::parse_agentpath(spec).map_err(|error| {
                    clap::Error::raw(
                        clap::error::ErrorKind::ValueValidation,
                        format!("{error}\n"),
                    )
                })?;
                native_agents.push(agent);
                vm_args.push(flag.to_owned());
                index += 1;
                continue;
            }
            if let Some(flag) = raw_arg.to_str()
                && let Some(spec) = flag.strip_prefix("-Xrunjdwp:")
            {
                let parsed = JdwpOptions::parse(spec).map_err(|error| {
                    clap::Error::raw(
                        clap::error::ErrorKind::ValueValidation,
                        format!("{error}\n"),
                    )
                })?;
                jdwp = Some(parsed);
                vm_args.push(flag.to_owned());
                index += 1;
                continue;
            }
            if let Some(flag) = raw_arg.to_str()
                && let Some(spec) = flag.strip_prefix("-Xmx")
            {
                let bytes = parse_memory_size(spec).map_err(|error| {
                    clap::Error::raw(
                        clap::error::ErrorKind::ValueValidation,
                        format!("Invalid maximum heap size '{flag}': {error}\n"),
                    )
                })?;
                max_heap_size = Some(bytes);
                vm_args.push(flag.to_owned());
                index += 1;
                continue;
            }
            if let Some(flag) = raw_arg.to_str()
                && let Some(spec) = flag.strip_prefix("-Xms")
            {
                let bytes = parse_memory_size(spec).map_err(|error| {
                    clap::Error::raw(
                        clap::error::ErrorKind::ValueValidation,
                        format!("Invalid initial heap size '{flag}': {error}\n"),
                    )
                })?;
                initial_heap_size = Some(bytes);
                vm_args.push(flag.to_owned());
                index += 1;
                continue;
            }
            if let Some(flag) = raw_arg.to_str()
                && let Some(spec) = flag.strip_prefix("-Xss")
            {
                let bytes = parse_memory_size(spec).map_err(|error| {
                    clap::Error::raw(
                        clap::error::ErrorKind::ValueValidation,
                        format!("Invalid thread stack size '{flag}': {error}\n"),
                    )
                })?;
                stack_size = Some(bytes);
                vm_args.push(flag.to_owned());
                index += 1;
                continue;
            }
            if let Some(flag) = raw_arg.to_str()
                && let Some(spec) = flag.strip_prefix("-XX:MaxMetaspaceSize=")
            {
                let bytes = parse_memory_size(spec).map_err(|error| {
                    clap::Error::raw(
                        clap::error::ErrorKind::ValueValidation,
                        format!("Invalid maximum metaspace size '{flag}': {error}\n"),
                    )
                })?;
                max_metaspace_size = Some(bytes);
                vm_args.push(flag.to_owned());
                index += 1;
                continue;
            }
            if let Some(flag) = raw_arg.to_str()
                && let Some(spec) = flag.strip_prefix("-XX:SharedArchiveFile=")
            {
                if spec.is_empty() {
                    return Err(clap::Error::raw(
                        clap::error::ErrorKind::ValueValidation,
                        "Empty path for -XX:SharedArchiveFile=\n",
                    ));
                }
                shared_archive_file = Some(PathBuf::from(spec));
                vm_args.push(flag.to_owned());
                index += 1;
                continue;
            }
            if let Some(flag) = raw_arg.to_str()
                && let Some(prop) = flag.strip_prefix("-D")
                && prop.starts_with('=')
            {
                return Err(clap::Error::raw(
                    clap::error::ErrorKind::ValueValidation,
                    format!("Invalid system property '{flag}': empty property key\n"),
                ));
            }

            let raw_text = raw_arg.to_string_lossy().into_owned();
            let mut normalized = raw_arg.clone();
            Self::normalize_option(&mut normalized);

            // Everything after the launch target belongs to the Java application.
            if let Some(option) = normalized.to_str() {
                if matches!(option, "--jar" | "-m" | "--module") {
                    clap_args.push(normalized);
                    if let Some(target) = arguments.get(index + 1) {
                        clap_args.push(target.clone());
                    }
                    let trailing = Self::collect_trailing(&arguments, index + 2);
                    return Ok(PreprocessedArgs {
                        clap_args,
                        trailing,
                        assertions,
                        java_agents,
                        jdwp,
                        native_agents,
                        vm_args,
                        max_heap_size,
                        initial_heap_size,
                        stack_size,
                        max_metaspace_size,
                        shared_archive_file,
                    });
                }
                if option.starts_with("--jar=")
                    || option.starts_with("--module=")
                    || option.starts_with("-m=")
                    || (option.starts_with("-m") && option.len() > 2)
                {
                    clap_args.push(normalized);
                    let trailing = Self::collect_trailing(&arguments, index + 1);
                    return Ok(PreprocessedArgs {
                        clap_args,
                        trailing,
                        assertions,
                        java_agents,
                        jdwp,
                        native_agents,
                        vm_args,
                        max_heap_size,
                        initial_heap_size,
                        stack_size,
                        max_metaspace_size,
                        shared_archive_file,
                    });
                }
                option_value = Self::option_takes_value(option);
            }

            vm_args.push(raw_text);
            clap_args.push(normalized);
            index += 1;
        }

        Ok(PreprocessedArgs {
            clap_args,
            trailing: None,
            assertions,
            java_agents,
            jdwp,
            native_agents,
            vm_args,
            max_heap_size,
            initial_heap_size,
            stack_size,
            max_metaspace_size,
            shared_archive_file,
        })
    }

    fn normalize_option(argument: &mut OsString) {
        match argument.as_os_str() {
            s if s == OsStr::new("-help") => *argument = OsString::from("-h"),
            s if s == OsStr::new("-cp") => *argument = OsString::from("--cp"),
            s if s == OsStr::new("-classpath") => *argument = OsString::from("--classpath"),
            s if s == OsStr::new("-class-path") => *argument = OsString::from("--class-path"),
            s if s == OsStr::new("-jar") => *argument = OsString::from("--jar"),
            s if s == OsStr::new("-version") => *argument = OsString::from("--version"),
            s if s == OsStr::new("-Xbatch") => *argument = OsString::from("--Xbatch"),
            s if s == OsStr::new("-Xcomp") => *argument = OsString::from("--Xcomp"),
            s if s == OsStr::new("-Xdebug") => *argument = OsString::from("--Xdebug"),
            s if s == OsStr::new("-Xint") => *argument = OsString::from("--Xint"),
            s if s == OsStr::new("-Xcheck:jni") => *argument = OsString::from("--Xcheck-jni"),
            s if s == OsStr::new("-Xverify") || s == OsStr::new("-Xverify:remote") => {
                *argument = OsString::from("--Xverify=remote");
            }
            s if s == OsStr::new("-Xverify:all") => *argument = OsString::from("--Xverify=all"),
            s if s == OsStr::new("-Xverify:none") => {
                *argument = OsString::from("--Xverify=none");
            }
            s if s == OsStr::new("-Xshare:off") => *argument = OsString::from("--Xshare=off"),
            s if s == OsStr::new("-Xshare:auto") => *argument = OsString::from("--Xshare=auto"),
            s if s == OsStr::new("-Xshare:on") => *argument = OsString::from("--Xshare=on"),
            s if s == OsStr::new("-Xshare:dump") => *argument = OsString::from("--Xshare=dump"),
            s if s == OsStr::new("-XstartOnFirstThread") => {
                *argument = OsString::from("--XstartOnFirstThread");
            }
            _ => {
                // Rewrite single-dash `=` forms (`-jar=app.jar`, `-classpath=a:b`, etc.).
                if let Some(text) = argument.to_str() {
                    for prefix in ["-jar=", "-classpath=", "-class-path=", "-cp="] {
                        if text.starts_with(prefix) {
                            *argument = OsString::from(format!("-{text}"));
                            break;
                        }
                    }
                }
            }
        }
    }
    /// Resolves the configured `-Xshare:{off,auto,on,dump}` option to a [`ShareMode`].
    #[must_use]
    pub fn share_mode(&self) -> Option<ShareMode> {
        match self.x_options.share.as_deref() {
            Some("off") => Some(ShareMode::Off),
            Some("auto") => Some(ShareMode::Auto),
            Some("on") => Some(ShareMode::On),
            Some("dump") => Some(ShareMode::Dump),
            _ => None,
        }
    }
}

/// Prints help for the X options.
pub fn print_x_help(output: impl Write + IsTerminal) -> io::Result<()> {
    let is_terminal = output.is_terminal();
    write_x_help(output, is_terminal)
}

fn write_x_help(mut output: impl Write, is_terminal: bool) -> io::Result<()> {
    let literal_style = if is_terminal {
        *STYLES.get_literal()
    } else {
        Style::new()
    };

    // Use literal style for option names to match clap's styling
    writeln!(
        output,
        "    {}-Xbatch{}           disable background compilation",
        literal_style.render(),
        literal_style.render_reset()
    )?;
    writeln!(
        output,
        "    {}-Xcheck:jni{}       perform additional checks for JNI functions",
        literal_style.render(),
        literal_style.render_reset()
    )?;
    writeln!(
        output,
        "    {}-Xcomp{}            forces compilation of methods on first invocation",
        literal_style.render(),
        literal_style.render_reset()
    )?;
    writeln!(
        output,
        "    {}-Xdebug{}           does nothing. provided for backward compatibility.",
        literal_style.render(),
        literal_style.render_reset()
    )?;
    writeln!(
        output,
        "    {}-Xint{}             interpreted mode execution only",
        literal_style.render(),
        literal_style.render_reset()
    )?;
    writeln!(
        output,
        "    {}-Xms<size>{}        set initial Java heap size",
        literal_style.render(),
        literal_style.render_reset()
    )?;
    writeln!(
        output,
        "    {}-Xmx<size>{}        set maximum Java heap size (0 = unlimited)",
        literal_style.render(),
        literal_style.render_reset()
    )?;
    writeln!(
        output,
        "    {}-Xss<size>{}        set Java thread stack size",
        literal_style.render(),
        literal_style.render_reset()
    )?;
    writeln!(
        output,
        "    {}-XstartOnFirstThread{} run the main() method on the first (AppKit) thread",
        literal_style.render(),
        literal_style.render_reset()
    )?;
    writeln!(
        output,
        "    {}-Xverify{}          sets the mode of the bytecode verifier",
        literal_style.render(),
        literal_style.render_reset()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;
    use ristretto_classfile::JAVA_25;

    #[test]
    fn preserve_source_program_arguments() -> Result<(), clap::Error> {
        let source_version = JAVA_25.java().to_string();
        let arguments = [
            "java",
            "-cp",
            "libs",
            "-Xint",
            "--source",
            source_version.as_str(),
            "Hello.java",
            "--version",
            "-version",
            "-cp",
            "a b",
        ]
        .map(OsString::from)
        .to_vec();
        let cli = Arguments::try_parse_args(arguments)?;
        assert_eq!(Some("Hello.java"), cli.mainclass.as_deref());
        assert_eq!(Some(source_version.as_str()), cli.source.as_deref());
        assert!(cli.x_options.interpreted);
        assert_eq!(
            Some(vec![
                "--version".into(),
                "-version".into(),
                "-cp".into(),
                "a b".into()
            ]),
            cli.parameters
        );
        Ok(())
    }

    #[test]
    fn parse_short_jar_and_preserve_program_arguments() -> Result<(), clap::Error> {
        let cli = Arguments::try_parse_args([
            "java",
            "-Dfoo=bar",
            "-Xint",
            "-jar",
            "app.jar",
            "--port=8080",
            "-version",
            "-jar",
            "ignored.jar",
        ])?;
        assert_eq!(Some(OsStr::new("app.jar")), cli.jar.as_deref());
        assert!(cli.mainclass.is_none());
        assert!(cli.x_options.interpreted);
        assert_eq!(Some(vec!["foo=bar".to_owned()]), cli.properties);
        assert_eq!(
            Some(vec![
                "--port=8080".to_owned(),
                "-version".to_owned(),
                "-jar".to_owned(),
                "ignored.jar".to_owned(),
            ]),
            cli.parameters
        );
        Ok(())
    }

    #[test]
    fn single_dash_jar_and_classpath_with_shielded_app_flags() -> Result<(), clap::Error> {
        let cli = Arguments::try_parse_args([
            "java",
            "-classpath",
            "lib/a.jar",
            "-jar",
            "app.jar",
            "--version",
            "-h",
            "-Dapp.flag=1",
            "-jar",
            "nested.jar",
        ])?;
        assert_eq!(Some(OsStr::new("lib/a.jar")), cli.classpath.as_deref());
        assert_eq!(Some(OsStr::new("app.jar")), cli.jar.as_deref());
        assert!(cli.mainclass.is_none());
        assert!(!cli.version);
        assert!(!cli.help);
        assert!(cli.properties.is_none());
        assert_eq!(
            Some(vec![
                "--version".into(),
                "-h".into(),
                "-Dapp.flag=1".into(),
                "-jar".into(),
                "nested.jar".into(),
            ]),
            cli.parameters
        );

        let cli_eq =
            Arguments::try_parse_args(["java", "-class-path", "out", "-jar=app.jar", "--version"])?;
        assert_eq!(Some(OsStr::new("out")), cli_eq.classpath.as_deref());
        assert_eq!(Some(OsStr::new("app.jar")), cli_eq.jar.as_deref());
        assert!(!cli_eq.version);
        assert_eq!(Some(vec!["--version".into()]), cli_eq.parameters);
        Ok(())
    }

    #[test]
    fn parse_module_and_preserve_program_arguments() -> Result<(), clap::Error> {
        let cli = Arguments::try_parse_args([
            "java",
            "-classpath",
            "libs",
            "-m",
            "my.mod/com.example.Main",
            "--flag=1",
            "-h",
        ])?;
        assert_eq!(Some(OsStr::new("libs")), cli.classpath.as_deref());
        assert_eq!(Some("my.mod/com.example.Main"), cli.module.as_deref());
        assert!(cli.mainclass.is_none());
        assert_eq!(
            Some(vec!["--flag=1".to_owned(), "-h".to_owned()]),
            cli.parameters
        );
        Ok(())
    }

    #[test]
    fn parse_equals_jar_and_preserve_program_arguments() -> Result<(), clap::Error> {
        let cli = Arguments::try_parse_args(["java", "--jar=app.jar", "--flag", "value"])?;
        assert_eq!(Some(OsStr::new("app.jar")), cli.jar.as_deref());
        assert_eq!(
            Some(vec!["--flag".to_owned(), "value".to_owned()]),
            cli.parameters
        );
        Ok(())
    }

    #[test]
    fn module_target_shields_trailing_program_flags() -> Result<(), clap::Error> {
        for argv in [
            vec!["java", "-m", "my.mod/com.Main", "--version", "-h", "arg1"],
            vec![
                "java",
                "--module",
                "my.mod/com.Main",
                "--version",
                "-h",
                "arg1",
            ],
            vec![
                "java",
                "--module=my.mod/com.Main",
                "--version",
                "-h",
                "arg1",
            ],
        ] {
            let cli = Arguments::try_parse_args(argv)?;
            assert_eq!(Some("my.mod/com.Main"), cli.module.as_deref());
            assert!(cli.mainclass.is_none());
            assert!(!cli.version);
            assert!(!cli.help);
            assert_eq!(
                Some(vec!["--version".into(), "-h".into(), "arg1".into()]),
                cli.parameters
            );
        }
        Ok(())
    }

    #[test]
    fn launcher_rejects_research_heap_options() -> Result<(), clap::Error> {
        for option in [
            "--canonical-native=Caller.enter=Target.run",
            "--canonical-class=Node",
        ] {
            assert!(Arguments::try_parse_from(["java", option, "Caller"]).is_err());
            let cli = Arguments::try_parse_from(["java", "Caller", option])?;
            assert_eq!(
                cli.parameters.as_deref(),
                Some([option.to_owned()].as_slice())
            );
        }
        Ok(())
    }

    #[test]
    fn parse_assertion_flags_in_order_and_capture_runtime_arguments() -> Result<(), clap::Error> {
        let cli = Arguments::try_parse_args([
            "java",
            "-Dfoo=bar",
            "-ea:com.example...",
            "-da:com.example.sub...",
            "-enableassertions:com.example.sub.Special",
            "-ea:...",
            "-esa",
            "-Xint",
            "com.example.Main",
            "-da",
            "-dsa",
        ])?;
        assert_eq!(Some("com.example.Main"), cli.mainclass.as_deref());
        assert!(cli.x_options.interpreted);
        assert_eq!(
            cli.vm_args,
            vec![
                "-Dfoo=bar",
                "-ea:com.example...",
                "-da:com.example.sub...",
                "-enableassertions:com.example.sub.Special",
                "-ea:...",
                "-esa",
                "-Xint",
            ]
        );
        assert_eq!(
            cli.parameters,
            Some(vec!["-da".to_owned(), "-dsa".to_owned()])
        );
        assert!(cli.assertions.system_default());
        assert!(!cli.assertions.user_default());
        assert!(
            cli.assertions
                .desired_assertion_status("com/example/App", false)
        );
        assert!(
            !cli.assertions
                .desired_assertion_status("com/example/sub/Plain", false)
        );
        assert!(
            cli.assertions
                .desired_assertion_status("com/example/sub/Special", false)
        );
        assert!(cli.assertions.desired_assertion_status("TopLevel", false));
        assert!(
            cli.assertions
                .desired_assertion_status("java/lang/String", true)
        );
        Ok(())
    }

    #[test]
    fn capture_runtime_arguments_before_jar_and_module_targets() -> Result<(), clap::Error> {
        let jar_cli =
            Arguments::try_parse_args(["java", "-Dkey=val", "-ea", "-jar", "app.jar", "-da"])?;
        assert_eq!(jar_cli.vm_args, vec!["-Dkey=val", "-ea"]);
        assert!(jar_cli.assertions.user_default());
        assert_eq!(jar_cli.parameters, Some(vec!["-da".to_owned()]));

        let mod_cli = Arguments::try_parse_args([
            "java",
            "-cp",
            "libs",
            "-dsa",
            "-m",
            "my.mod/com.example.Main",
            "-ea",
        ])?;
        assert_eq!(mod_cli.vm_args, vec!["-cp", "libs", "-dsa"]);
        assert!(!mod_cli.assertions.user_default());
        assert_eq!(mod_cli.parameters, Some(vec!["-ea".to_owned()]));
        Ok(())
    }

    #[test]
    fn parse_jdwp_and_native_agent_flags() -> Result<(), clap::Error> {
        let cli = Arguments::try_parse_args([
            "java",
            "-agentlib:jdwp=transport=dt_socket,server=y,suspend=y,address=127.0.0.1:5005",
            "-agentlib:profiler=depth=10",
            "-agentpath:/opt/libtest.so=verbose",
            "com.example.Main",
            "-agentlib:ignored",
        ])?;
        assert_eq!(Some("com.example.Main"), cli.mainclass.as_deref());
        let jdwp = cli.jdwp.expect("jdwp options");
        assert!(jdwp.server);
        assert!(jdwp.suspend);
        assert_eq!(jdwp.address.as_deref(), Some("127.0.0.1:5005"));
        assert_eq!(cli.native_agents.len(), 2);
        let first = cli.native_agents.first().expect("first agent");
        let second = cli.native_agents.get(1).expect("second agent");
        assert_eq!(first.library_name(), Some("profiler"));
        assert_eq!(first.options(), Some("depth=10"));
        assert_eq!(
            second.library_path(),
            Some(std::path::Path::new("/opt/libtest.so"))
        );
        assert_eq!(second.options(), Some("verbose"));
        assert_eq!(cli.parameters, Some(vec!["-agentlib:ignored".to_owned()]));
        assert_eq!(cli.vm_args.len(), 3);
        Ok(())
    }

    #[test]
    fn parse_xdebug_and_xrunjdwp() -> Result<(), clap::Error> {
        let cli = Arguments::try_parse_args([
            "java",
            "-Xdebug",
            "-Xrunjdwp:transport=dt_socket,server=n,suspend=y,address=localhost:8000",
            "Main",
        ])?;
        assert!(cli.x_options.debug);
        let jdwp = cli.jdwp.expect("jdwp options");
        assert!(!jdwp.server);
        assert!(jdwp.suspend);
        assert_eq!(jdwp.address.as_deref(), Some("localhost:8000"));
        assert_eq!(cli.mainclass.as_deref(), Some("Main"));
        Ok(())
    }

    #[test]
    fn reject_invalid_jdwp_options() {
        assert!(Arguments::try_parse_args(["java", "-agentlib:jdwp=server=y", "Main"]).is_err());
        assert!(
            Arguments::try_parse_args(["java", "-Xrunjdwp:transport=invalid", "Main"]).is_err()
        );
    }

    #[test]
    fn parse_memory_and_stack_flags() -> Result<(), clap::Error> {
        let cli = Arguments::try_parse_args([
            "java",
            "-Xms8m",
            "-Xmx32m",
            "-Xss512k",
            "-XX:MaxMetaspaceSize=16m",
            "Main",
        ])?;
        assert_eq!(cli.initial_heap_size, Some(8 * 1024 * 1024));
        assert_eq!(cli.max_heap_size, Some(32 * 1024 * 1024));
        assert_eq!(cli.stack_size, Some(512 * 1024));
        assert_eq!(cli.max_metaspace_size, Some(16 * 1024 * 1024));
        assert_eq!(
            cli.vm_args,
            vec!["-Xms8m", "-Xmx32m", "-Xss512k", "-XX:MaxMetaspaceSize=16m"]
        );

        // Last-wins and zero = unlimited for -Xmx and -XX:MaxMetaspaceSize.
        let unlimited = Arguments::try_parse_args([
            "java",
            "-Xms32m",
            "-Xmx16m",
            "-Xmx0",
            "-XX:MaxMetaspaceSize=16m",
            "-XX:MaxMetaspaceSize=0",
            "Main",
        ])?;
        assert_eq!(unlimited.initial_heap_size, Some(32 * 1024 * 1024));
        assert_eq!(unlimited.max_heap_size, Some(0));
        assert_eq!(unlimited.max_metaspace_size, Some(0));
        Ok(())
    }

    #[test]
    fn reject_invalid_memory_and_stack_flags() {
        for argv in [
            vec!["java", "-Xmx", "Main"],
            vec!["java", "-Xmx-1m", "Main"],
            vec!["java", "-Xmx16mb", "Main"],
            vec!["java", "-Xmsabc", "Main"],
            vec!["java", "-Xss", "Main"],
            vec!["java", "-XX:MaxMetaspaceSize=bad", "Main"],
            vec!["java", "-Xms32m", "-Xmx16m", "Main"],
        ] {
            assert!(
                Arguments::try_parse_args(argv.clone()).is_err(),
                "expected invalid args {argv:?} to fail"
            );
        }
    }

    #[test]
    fn parse_check_jni_and_native_access_flags() -> Result<(), clap::Error> {
        let cli = Arguments::try_parse_args([
            "java",
            "-Xcheck:jni",
            "--enable-native-access=ALL-UNNAMED",
            "--illegal-native-access=warn",
            "--illegal-native-access=deny",
            "Main",
        ])?;
        assert!(cli.x_options.check_jni);
        assert_eq!(
            cli.enable_native_access,
            Some(vec!["ALL-UNNAMED".to_owned()])
        );
        assert_eq!(
            cli.illegal_native_access,
            vec![IllegalNativeAccessMode::Warn, IllegalNativeAccessMode::Deny]
        );
        assert_eq!(
            cli.vm_args,
            vec![
                "-Xcheck:jni",
                "--enable-native-access=ALL-UNNAMED",
                "--illegal-native-access=warn",
                "--illegal-native-access=deny",
            ]
        );
        Ok(())
    }

    #[test]
    fn reject_invalid_illegal_native_access_mode() {
        assert!(
            Arguments::try_parse_args(["java", "--illegal-native-access=bogus", "Main"]).is_err()
        );
        assert!(
            Arguments::try_parse_args(["java", "--illegal-native-access", "invalid", "Main"])
                .is_err()
        );
    }

    #[test]
    fn repeated_check_jni_succeeds_and_empty_enable_native_access_rejected()
    -> Result<(), clap::Error> {
        let cli = Arguments::try_parse_args(["java", "-Xcheck:jni", "-Xcheck:jni", "Main"])?;
        assert!(cli.x_options.check_jni);
        assert!(Arguments::try_parse_args(["java", "--enable-native-access=", "Main"]).is_err());
        Ok(())
    }

    #[test]
    fn parse_cds_share_and_archive_flags() -> Result<(), clap::Error> {
        let cli = Arguments::try_parse_args([
            "java",
            "-Xshare:on",
            "-XX:SharedArchiveFile=/tmp/app.rcds",
            "Main",
        ])?;
        assert_eq!(cli.share_mode(), Some(ShareMode::On));
        assert_eq!(
            cli.shared_archive_file,
            Some(PathBuf::from("/tmp/app.rcds"))
        );

        let dump = Arguments::try_parse_args([
            "java",
            "-Xshare:dump",
            "-XX:SharedArchiveFile=classes.rcds",
        ])?;
        assert_eq!(dump.share_mode(), Some(ShareMode::Dump));
        assert_eq!(
            dump.shared_archive_file,
            Some(PathBuf::from("classes.rcds"))
        );

        let off = Arguments::try_parse_args(["java", "-Xshare:off", "Main"])?;
        assert_eq!(off.share_mode(), Some(ShareMode::Off));
        let auto = Arguments::try_parse_args(["java", "-Xshare:auto", "Main"])?;
        assert_eq!(auto.share_mode(), Some(ShareMode::Auto));
        let default = Arguments::try_parse_args(["java", "Main"])?;
        assert_eq!(default.share_mode(), None);

        assert!(Arguments::try_parse_args(["java", "-XX:SharedArchiveFile=", "Main"]).is_err());
        Ok(())
    }

    #[test]
    fn parse_start_on_first_thread_flag() -> Result<(), clap::Error> {
        let cli = Arguments::try_parse_args([
            "java",
            "-XstartOnFirstThread",
            "-XstartOnFirstThread",
            "Main",
            "--demo",
        ])?;
        assert!(cli.x_options.start_on_first_thread);
        assert_eq!(
            cli.vm_args,
            vec!["-XstartOnFirstThread", "-XstartOnFirstThread"]
        );
        assert_eq!(cli.mainclass.as_deref(), Some("Main"));
        assert_eq!(cli.parameters, Some(vec!["--demo".to_owned()]));

        // Flag after the main class belongs to the application, not the JVM.
        let app_arg = Arguments::try_parse_args(["java", "Main", "-XstartOnFirstThread"])?;
        assert!(!app_arg.x_options.start_on_first_thread);
        assert_eq!(
            app_arg.parameters,
            Some(vec!["-XstartOnFirstThread".to_owned()])
        );
        Ok(())
    }

    #[test]
    fn fast_parser_matches_clap_and_option_table_is_complete() -> Result<(), clap::Error> {
        let command = Arguments::command();
        for arg in command.get_arguments() {
            let takes = arg.get_action().takes_values();
            if let Some(long) = arg.get_long() {
                assert_eq!(
                    Arguments::option_takes_value(&format!("--{long}")),
                    takes,
                    "mismatch for --{long}"
                );
            }
            if let Some(aliases) = arg.get_all_aliases() {
                for alias in aliases {
                    assert_eq!(
                        Arguments::option_takes_value(&format!("--{alias}")),
                        takes,
                        "mismatch for --{alias}"
                    );
                }
            }
            if let Some(short) = arg.get_short() {
                assert_eq!(
                    Arguments::option_takes_value(&format!("-{short}")),
                    takes,
                    "mismatch for -{short}"
                );
            }
        }

        let cases: &[&[&str]] = &[
            &["java", "--version"],
            &["java", "-version"],
            &["java", "-Xint", "-cp", "classes", "HelloWorld"],
            &[
                "java",
                "-Xint",
                "-Xshare:on",
                "-XX:SharedArchiveFile=/tmp/hw.rcds",
                "-cp",
                "classes",
                "HelloWorld",
                "--arg1",
                "-v",
            ],
            &[
                "java",
                "-Xms8m",
                "-Xmx64m",
                "-Xss512k",
                "-XX:MaxMetaspaceSize=32m",
                "-Dfoo=bar",
                "-Dbaz=1",
                "-Xbatch",
                "-Xverify:none",
                "-classpath=a;b",
                "Main",
                "p1",
            ],
        ];
        for argv in cases {
            let raw: Vec<OsString> = argv.iter().map(OsString::from).collect();
            let fast = Arguments::try_parse_fast(&raw).expect("expected fast path hit");
            let clap = Arguments::try_parse_with_clap(raw)?;
            assert_eq!(format!("{fast:?}"), format!("{clap:?}"), "case {argv:?}");
        }
        Ok(())
    }

    #[test]
    fn fast_parser_covers_all_flags_and_fallbacks() -> Result<(), clap::Error> {
        let fast_cases: &[&[&str]] = &[
            &["java", "-Xcomp", "-Xdebug", "-Xcheck:jni", "Main"],
            &["java", "--Xcomp", "--Xdebug", "--Xcheck-jni", "Main"],
            &["java", "-Xverify", "Main"],
            &["java", "-Xverify:remote", "Main"],
            &["java", "--Xverify=remote", "Main"],
            &["java", "-Xverify:all", "Main"],
            &["java", "--Xverify=all", "Main"],
            &["java", "--Xverify=none", "Main"],
            &["java", "-Xshare:off", "Main"],
            &["java", "-Xshare:auto", "Main"],
            &["java", "-Xshare:dump", "Main"],
            &["java", "--cp", "a", "Main"],
            &["java", "-classpath", "a", "Main"],
            &["java", "--classpath", "a", "Main"],
            &["java", "-class-path", "a", "Main"],
            &["java", "--class-path", "a", "Main"],
            &["java", "-cp=a", "Main"],
            &["java", "--cp=a", "Main"],
            &["java", "--classpath=a", "Main"],
            &["java", "-class-path=a", "Main"],
            &["java", "--class-path=a", "Main"],
            &["java", "--Xint", "--Xbatch", "Main"],
        ];
        for argv in fast_cases {
            let raw: Vec<OsString> = argv.iter().map(OsString::from).collect();
            let fast = Arguments::try_parse_fast(&raw).expect("expected fast path hit");
            let clap = Arguments::try_parse_with_clap(raw)?;
            assert_eq!(format!("{fast:?}"), format!("{clap:?}"), "case {argv:?}");
        }

        let fallback_cases: &[&[&str]] = &[
            &[],
            &["java", ""],
            &["java", "-version", "-version"],
            &["java", "-Xint", "-Xint", "Main"],
            &["java", "-Xbatch", "-Xbatch", "Main"],
            &["java", "-Xcomp", "-Xcomp", "Main"],
            &["java", "-Xdebug", "-Xdebug", "Main"],
            &["java", "-Xverify", "-Xverify:all", "Main"],
            &["java", "-Xverify:all", "-Xverify:none", "Main"],
            &["java", "-Xverify:none", "-Xverify", "Main"],
            &["java", "-Xshare:off", "-Xshare:on", "Main"],
            &["java", "-cp", "a", "-cp", "b", "Main"],
            &["java", "-cp", "-Xint", "Main"],
            &["java", "-cp=a", "-cp=b", "Main"],
            &["java", "-XX:SharedArchiveFile=", "Main"],
            &["java", "-Xmxnotanumber", "Main"],
            &["java", "-Xmsnotanumber", "Main"],
            &["java", "-Xssnotanumber", "Main"],
            &["java", "-XX:MaxMetaspaceSize=bad", "Main"],
            &["java", "-D", "Main"],
            &["java", "-D=value", "Main"],
            &["java", "-Xms64m", "-Xmx32m", "Main"],
            &["java", "-ea", "Main"],
        ];
        for argv in fallback_cases {
            let raw: Vec<OsString> = argv.iter().map(OsString::from).collect();
            assert!(
                Arguments::try_parse_fast(&raw).is_none(),
                "expected fast parser fallback for {argv:?}"
            );
        }
        assert!(Arguments::try_parse_args(["java", "-D=value", "Main"]).is_err());
        assert!(Arguments::try_parse_args(["java", "-ea", "-D=value", "Main"]).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            let raw = vec![
                OsString::from("java"),
                OsString::from("Main"),
                OsString::from_vec(vec![0xFF, 0xFE]),
            ];
            assert!(Arguments::try_parse_fast(&raw).is_none());
            assert!(Arguments::try_parse_args(raw).is_err());
        }
        Ok(())
    }

    #[test]
    fn preprocess_edge_cases_agents_and_double_dash() -> Result<(), clap::Error> {
        // Empty arguments vec
        let empty = Arguments::preprocess_and_split_args(Vec::new())?;
        assert_eq!(empty.clap_args, Vec::<OsString>::new());

        // Double dash `--` stops option parsing
        let dd = Arguments::try_parse_args(["java", "--", "Main", "-version"])?;
        assert_eq!(dd.mainclass.as_deref(), Some("Main"));
        assert_eq!(dd.parameters, Some(vec!["-version".to_owned()]));

        // `-javaagent` with `=options` and with empty jar path
        let agent = Arguments::try_parse_args([
            "java",
            "-javaagent:agent.jar=key=val",
            "-javaagent:",
            "-agentlib:profiler",
            "Main",
        ])?;
        assert_eq!(agent.java_agents.len(), 1);
        let ja = agent.java_agents.first().expect("java agent");
        assert_eq!(ja.jar_path(), std::path::Path::new("agent.jar"));
        assert_eq!(ja.options(), Some("key=val"));
        assert_eq!(agent.native_agents.len(), 1);
        assert_eq!(
            agent.native_agents.first().expect("native agent").options(),
            None
        );

        // Invalid `-agentlib:` and `-agentpath:` specs
        assert!(Arguments::try_parse_args(["java", "-agentlib:", "Main"]).is_err());
        assert!(Arguments::try_parse_args(["java", "-agentpath:", "Main"]).is_err());

        // Missing value after `-jar` / `-m`
        assert!(Arguments::try_parse_args(["java", "-jar"]).is_err());
        assert!(Arguments::try_parse_args(["java", "-m"]).is_err());

        // `-help` normalization and `-cp=` / `-classpath=` / `-class-path=` through clap path
        let help = Arguments::try_parse_args(["java", "-help"])?;
        assert!(help.help);
        let cp_eq =
            Arguments::try_parse_with_clap(["java", "-cp=a", "Main"].map(OsString::from).to_vec())?;
        assert_eq!(cp_eq.classpath.as_deref(), Some(OsStr::new("a")));
        let unknown_eq = Arguments::try_parse_with_clap(
            ["java", "-ea", "-unknown=1", "Main"]
                .map(OsString::from)
                .to_vec(),
        );
        assert!(unknown_eq.is_err());

        // Non-UTF-8 option starting with `-`
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            let raw = vec![
                OsString::from("java"),
                OsString::from_vec(vec![b'-', 0xFF]),
                OsString::from("Main"),
            ];
            assert!(Arguments::try_parse_args(raw).is_err());
        }

        Ok(())
    }

    #[test]
    fn print_x_help_terminal_styling_and_write_errors() {
        struct FakeWriter {
            fail_on_write: Option<usize>,
            writes: usize,
            buf: Vec<u8>,
        }

        impl Write for FakeWriter {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                let current = self.writes;
                self.writes += 1;
                if self.fail_on_write == Some(current) {
                    return Err(io::Error::other("simulated terminal write error"));
                }
                self.buf.extend_from_slice(buf);
                Ok(buf.len())
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        // Public print_x_help with a real File (implements Write + IsTerminal)
        #[cfg(target_family = "wasm")]
        let dir = tempfile::tempdir_in(env::var("TMPDIR").unwrap_or_else(|_| "/tmp".to_string()))
            .expect("tempdir");
        #[cfg(not(target_family = "wasm"))]
        let dir = tempfile::tempdir().expect("tempdir");
        let help_path = dir.path().join("xhelp.txt");
        let file = std::fs::File::create(&help_path).expect("create file");
        print_x_help(file).expect("print_x_help to file");
        assert!(
            std::fs::read_to_string(&help_path)
                .expect("read file")
                .contains("-Xbatch")
        );

        // Terminal output uses ANSI styling
        let mut tty = FakeWriter {
            fail_on_write: None,
            writes: 0,
            buf: Vec::new(),
        };
        write_x_help(&mut tty, true).expect("tty x help");
        let rendered = String::from_utf8(tty.buf).expect("utf8");
        assert!(rendered.contains("-Xbatch"));
        assert!(rendered.contains("-Xverify"));
        let total_writes = tty.writes;

        // Failing at every write call propagates IO error cleanly across every writeln!
        for fail_idx in 0..total_writes {
            let mut failing = FakeWriter {
                fail_on_write: Some(fail_idx),
                writes: 0,
                buf: Vec::new(),
            };
            assert!(
                write_x_help(&mut failing, true).is_err(),
                "expected failure at write {fail_idx}"
            );
        }
    }
}
