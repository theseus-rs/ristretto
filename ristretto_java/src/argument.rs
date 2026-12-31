use anstyle::{AnsiColor, Style};
use ristretto_vm::{
    AssertionConfiguration, JavaAgent, JdwpOptions, JvmtiAgentSpec, ShareMode, parse_memory_size,
};
use std::env;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;

const CYAN: Style = AnsiColor::Cyan.on_default();
const GREEN_BOLD: Style = AnsiColor::Green.on_default().bold();
const RED_BOLD: Style = AnsiColor::Red.on_default().bold();

/// Error returned when command-line arguments cannot be parsed or validated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    message: String,
}

impl ParseError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    /// Prints the diagnostic to stderr and exits the process with code `2`.
    #[expect(
        clippy::print_stderr,
        reason = "CLI argument parse errors are reported on stderr"
    )]
    pub fn exit(&self) -> ! {
        let is_terminal = io::stderr().is_terminal();
        let error_style = if is_terminal { RED_BOLD } else { Style::new() };
        eprintln!(
            "{}error:{} {}",
            error_style.render(),
            error_style.render_reset(),
            self.message
        );
        std::process::exit(2)
    }
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ParseError {}

/// Verification mode for class files.
///
/// This corresponds to the `-Xverify` JVM options:
/// - `-Xverify:all` - Verify all classes
/// - `-Xverify:remote` - Verify only classes loaded from network (default)
/// - `-Xverify:none` - Skip verification entirely
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VerifyMode {
    /// Verify all classes.
    All,
    /// Verify only remote/untrusted classes (default).
    #[default]
    Remote,
    /// Skip verification entirely.
    None,
}

impl VerifyMode {
    fn parse(value: &str) -> Result<Self, ParseError> {
        match value {
            "all" => Ok(Self::All),
            "remote" => Ok(Self::Remote),
            "none" => Ok(Self::None),
            other => Err(ParseError::new(format!(
                "Invalid -Xverify mode '{other}' (expected 'all', 'remote', or 'none')"
            ))),
        }
    }
}

/// Finalization mode (JEP 421 `--finalization=enabled|disabled`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FinalizationMode {
    /// Enable object finalization (default).
    #[default]
    Enabled,
    /// Disable object finalization.
    Disabled,
}

impl FinalizationMode {
    fn parse(value: &str) -> Result<Self, ParseError> {
        match value {
            "enabled" => Ok(Self::Enabled),
            "disabled" => Ok(Self::Disabled),
            other => Err(ParseError::new(format!(
                "Invalid value '{other}' for '--finalization' (expected 'enabled' or 'disabled')"
            ))),
        }
    }
}

/// Native access enforcement mode (JEP 472 `--illegal-native-access=allow|warn|deny`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IllegalNativeAccessMode {
    /// Allow restricted native access without warning.
    Allow,
    /// Allow restricted native access with a warning (default on Java 24+).
    Warn,
    /// Throw `IllegalCallerException` on restricted native access.
    Deny,
}

impl IllegalNativeAccessMode {
    fn parse(value: &str) -> Result<Self, ParseError> {
        match value {
            "allow" => Ok(Self::Allow),
            "warn" => Ok(Self::Warn),
            "deny" => Ok(Self::Deny),
            other => Err(ParseError::new(format!(
                "Invalid value '{other}' for '--illegal-native-access' (expected 'allow', 'warn', or 'deny')"
            ))),
        }
    }
}

/// Extra (`-X`) JVM options.
#[expect(clippy::struct_excessive_bools)]
#[derive(Debug)]
pub struct XOptions {
    pub x_help: bool,
    pub help_extra: bool,
    pub batch_compilation: bool,
    pub compilation: bool,
    pub debug: bool,
    pub interpreted: bool,
    pub check_jni: bool,
    pub verify: VerifyMode,
    pub share: Option<String>,
    pub start_on_first_thread: bool,
}

impl Default for XOptions {
    fn default() -> Self {
        Self {
            x_help: false,
            help_extra: false,
            batch_compilation: true,
            compilation: false,
            debug: false,
            interpreted: false,
            check_jni: false,
            verify: VerifyMode::Remote,
            share: None,
            start_on_first_thread: false,
        }
    }
}

/// Parsed command-line arguments for the `java` launcher.
#[derive(Debug, Default)]
pub struct Arguments {
    pub mainclass: Option<String>,
    pub source: Option<String>,
    pub jar: Option<OsString>,
    pub module: Option<String>,
    pub classpath: Option<OsString>,
    pub module_path: Option<Vec<OsString>>,
    pub upgrade_module_path: Option<Vec<OsString>>,
    pub add_modules: Option<Vec<String>>,
    pub limit_modules: Option<Vec<String>>,
    pub add_reads: Option<Vec<String>>,
    pub add_exports: Option<Vec<String>>,
    pub add_opens: Option<Vec<String>>,
    pub patch_module: Option<Vec<String>>,
    pub properties: Option<Vec<String>>,
    pub parameters: Option<Vec<String>>,
    pub enable_preview: bool,
    pub finalization: FinalizationMode,
    pub enable_native_access: Option<Vec<String>>,
    pub illegal_native_access: Vec<IllegalNativeAccessMode>,
    pub version: bool,
    pub help: bool,
    pub x_options: XOptions,
    pub assertions: AssertionConfiguration,
    pub java_agents: Vec<JavaAgent>,
    pub jdwp: Option<JdwpOptions>,
    pub native_agents: Vec<JvmtiAgentSpec>,
    pub vm_args: Vec<String>,
    pub max_heap_size: Option<usize>,
    pub initial_heap_size: Option<usize>,
    pub stack_size: Option<usize>,
    pub max_metaspace_size: Option<usize>,
    pub shared_archive_file: Option<PathBuf>,
}

impl Arguments {
    /// Parses process arguments from [`env::args_os()`], exiting with code `2` on error.
    pub fn parse() -> Self {
        Self::try_parse_args(env::args_os()).unwrap_or_else(|error| error.exit())
    }

    /// Parses command-line arguments using Java launcher option semantics and trailing
    /// program-argument preservation for main classes, `-jar`, and `-m`/`--module`.
    ///
    /// # Errors
    ///
    /// Returns a [`ParseError`] if an option is unrecognized, missing a required value, has an
    /// invalid value, contains non-UTF-8 text where UTF-8 is required, or violates option
    /// constraints (such as `--source` without a source file or `-Xms` exceeding `-Xmx`).
    pub fn try_parse_args<I, T>(arguments: I) -> Result<Self, ParseError>
    where
        I: IntoIterator<Item = T>,
        T: Into<OsString>,
    {
        let raw: Vec<OsString> = arguments.into_iter().map(Into::into).collect();
        let mut cli = Self::default();
        let mut index = 1;

        while let Some(raw_arg) = raw.get(index) {
            if raw_arg == "--" {
                if let Some(target) = raw.get(index + 1) {
                    let mainclass = require_utf8(target, "main class")?;
                    cli.mainclass = Some(mainclass.to_owned());
                    cli.parameters = collect_trailing(&raw, index + 2)?;
                }
                break;
            }

            let Some(text) = raw_arg.to_str() else {
                return Err(ParseError::new(format!(
                    "Invalid UTF-8 in argument '{}'",
                    raw_arg.to_string_lossy()
                )));
            };

            if !text.starts_with('-') {
                cli.mainclass = Some(text.to_owned());
                cli.parameters = collect_trailing(&raw, index + 1)?;
                break;
            }

            if let Some(next_index) = cli.try_parse_target_option(text, &raw, index)? {
                cli.parameters = collect_trailing(&raw, next_index)?;
                break;
            }

            index = cli.parse_option(text, &raw, index)?;
        }

        cli.validate()?;
        Ok(cli)
    }

    /// Handles target-selecting options (`-jar`, `-m`, `--module`) whose argument terminates
    /// launcher option parsing and treats all remaining arguments as application parameters.
    fn try_parse_target_option(
        &mut self,
        text: &str,
        raw: &[OsString],
        index: usize,
    ) -> Result<Option<usize>, ParseError> {
        if matches!(text, "-jar" | "--jar") {
            let target = next_os_value(raw, index, text)?;
            self.jar = Some(target.clone());
            return Ok(Some(index + 2));
        }
        if let Some(target) = text
            .strip_prefix("-jar=")
            .or_else(|| text.strip_prefix("--jar="))
        {
            self.jar = Some(OsString::from(target));
            return Ok(Some(index + 1));
        }
        if matches!(text, "-m" | "--module") {
            let target = next_utf8_value(raw, index, text)?;
            self.module = Some(target.to_owned());
            return Ok(Some(index + 2));
        }
        if let Some(target) = text
            .strip_prefix("--module=")
            .or_else(|| text.strip_prefix("-m="))
        {
            self.module = Some(target.to_owned());
            return Ok(Some(index + 1));
        }
        if let Some(target) = text.strip_prefix("-m")
            && !target.is_empty()
        {
            self.module = Some(target.to_owned());
            return Ok(Some(index + 1));
        }
        Ok(None)
    }

    /// Parses a single launcher option starting at `index` and returns the next argument index.
    #[expect(
        clippy::too_many_lines,
        reason = "flat dispatch over JVM launcher flags keeps option handling easy to audit"
    )]
    fn parse_option(
        &mut self,
        text: &str,
        raw: &[OsString],
        index: usize,
    ) -> Result<usize, ParseError> {
        if self.assertions.apply_cli_flag(text) {
            self.vm_args.push(text.to_owned());
            return Ok(index + 1);
        }

        if let Some(next_index) = self.try_parse_agent_option(text, index)? {
            return Ok(next_index);
        }

        if let Some(next_index) = self.try_parse_x_option(text, raw, index)? {
            return Ok(next_index);
        }

        match text {
            "-version" | "--version" => {
                self.version = true;
                self.vm_args.push(text.to_owned());
                Ok(index + 1)
            }
            "-h" | "-help" | "--help" | "-?" => {
                self.help = true;
                self.vm_args.push(text.to_owned());
                Ok(index + 1)
            }
            "--enable-preview" => {
                self.enable_preview = true;
                self.vm_args.push(text.to_owned());
                Ok(index + 1)
            }
            "-cp" | "--cp" | "-classpath" | "--classpath" | "-class-path" | "--class-path" => {
                let value = next_os_value(raw, index, text)?;
                self.classpath = Some(value.clone());
                self.vm_args.push(text.to_owned());
                self.vm_args.push(value.to_string_lossy().into_owned());
                Ok(index + 2)
            }
            "--source" => {
                let value = next_utf8_value(raw, index, text)?;
                self.source = Some(value.to_owned());
                self.vm_args.push(text.to_owned());
                self.vm_args.push(value.to_owned());
                Ok(index + 2)
            }
            "-p" | "--module-path" => {
                let value = next_os_value(raw, index, text)?;
                extend_os_paths(&mut self.module_path, value);
                self.vm_args.push(text.to_owned());
                self.vm_args.push(value.to_string_lossy().into_owned());
                Ok(index + 2)
            }
            "--upgrade-module-path" => {
                let value = next_os_value(raw, index, text)?;
                extend_os_paths(&mut self.upgrade_module_path, value);
                self.vm_args.push(text.to_owned());
                self.vm_args.push(value.to_string_lossy().into_owned());
                Ok(index + 2)
            }
            "--add-modules" => {
                let value = next_utf8_value(raw, index, text)?;
                extend_csv(&mut self.add_modules, value);
                self.vm_args.push(text.to_owned());
                self.vm_args.push(value.to_owned());
                Ok(index + 2)
            }
            "--limit-modules" => {
                let value = next_utf8_value(raw, index, text)?;
                extend_csv(&mut self.limit_modules, value);
                self.vm_args.push(text.to_owned());
                self.vm_args.push(value.to_owned());
                Ok(index + 2)
            }
            "--add-reads" => {
                let value = next_utf8_value(raw, index, text)?;
                push_opt(&mut self.add_reads, value.to_owned());
                self.vm_args.push(text.to_owned());
                self.vm_args.push(value.to_owned());
                Ok(index + 2)
            }
            "--add-exports" => {
                let value = next_utf8_value(raw, index, text)?;
                push_opt(&mut self.add_exports, value.to_owned());
                self.vm_args.push(text.to_owned());
                self.vm_args.push(value.to_owned());
                Ok(index + 2)
            }
            "--add-opens" => {
                let value = next_utf8_value(raw, index, text)?;
                push_opt(&mut self.add_opens, value.to_owned());
                self.vm_args.push(text.to_owned());
                self.vm_args.push(value.to_owned());
                Ok(index + 2)
            }
            "--patch-module" => {
                let value = next_utf8_value(raw, index, text)?;
                push_opt(&mut self.patch_module, value.to_owned());
                self.vm_args.push(text.to_owned());
                self.vm_args.push(value.to_owned());
                Ok(index + 2)
            }
            "-D" => {
                let value = next_utf8_value(raw, index, text)?;
                validate_system_property(value, text)?;
                push_opt(&mut self.properties, value.to_owned());
                self.vm_args.push(text.to_owned());
                self.vm_args.push(value.to_owned());
                Ok(index + 2)
            }
            "--finalization" => {
                let value = next_utf8_value(raw, index, text)?;
                self.finalization = FinalizationMode::parse(value)?;
                self.vm_args.push(text.to_owned());
                self.vm_args.push(value.to_owned());
                Ok(index + 2)
            }
            "--enable-native-access" => {
                let value = next_utf8_value(raw, index, text)?;
                if value.is_empty() {
                    return Err(ParseError::new("Empty value for '--enable-native-access'"));
                }
                push_opt(&mut self.enable_native_access, value.to_owned());
                self.vm_args.push(text.to_owned());
                self.vm_args.push(value.to_owned());
                Ok(index + 2)
            }
            "--illegal-native-access" => {
                let value = next_utf8_value(raw, index, text)?;
                self.illegal_native_access
                    .push(IllegalNativeAccessMode::parse(value)?);
                self.vm_args.push(text.to_owned());
                self.vm_args.push(value.to_owned());
                Ok(index + 2)
            }
            _ => self.parse_inline_value_option(text, index),
        }
    }

    /// Parses `-javaagent:`, `-agentlib:`, `-agentpath:`, and `-Xrunjdwp:` flags.
    fn try_parse_agent_option(
        &mut self,
        text: &str,
        index: usize,
    ) -> Result<Option<usize>, ParseError> {
        if let Some(spec) = text.strip_prefix("-javaagent:") {
            let (jar_path, options) = match spec.split_once('=') {
                Some((jar, opts)) => (jar, Some(opts.to_owned())),
                None => (spec, None),
            };
            if !jar_path.is_empty() {
                self.java_agents
                    .push(JavaAgent::new(PathBuf::from(jar_path), options));
            }
            self.vm_args.push(text.to_owned());
            return Ok(Some(index + 1));
        }

        if let Some(spec) = text.strip_prefix("-agentlib:") {
            let (lib_name, opts) = match spec.split_once('=') {
                Some((name, opts)) => (name, Some(opts)),
                None => (spec, None),
            };
            if lib_name == "jdwp" {
                let parsed = JdwpOptions::parse(opts.unwrap_or(""))
                    .map_err(|error| ParseError::new(error.to_string()))?;
                self.jdwp = Some(parsed);
            } else {
                let agent = JvmtiAgentSpec::parse_agentlib(spec)
                    .map_err(|error| ParseError::new(error.to_string()))?;
                self.native_agents.push(agent);
            }
            self.vm_args.push(text.to_owned());
            return Ok(Some(index + 1));
        }

        if let Some(spec) = text.strip_prefix("-agentpath:") {
            let agent = JvmtiAgentSpec::parse_agentpath(spec)
                .map_err(|error| ParseError::new(error.to_string()))?;
            self.native_agents.push(agent);
            self.vm_args.push(text.to_owned());
            return Ok(Some(index + 1));
        }

        if let Some(spec) = text.strip_prefix("-Xrunjdwp:") {
            let parsed =
                JdwpOptions::parse(spec).map_err(|error| ParseError::new(error.to_string()))?;
            self.jdwp = Some(parsed);
            self.vm_args.push(text.to_owned());
            return Ok(Some(index + 1));
        }

        Ok(None)
    }

    /// Parses `-X*`, `--X*`, `--help-extra`, and `-XX:*` JVM options.
    #[expect(
        clippy::too_many_lines,
        reason = "single match covering all -X and -XX options"
    )]
    fn try_parse_x_option(
        &mut self,
        text: &str,
        raw: &[OsString],
        index: usize,
    ) -> Result<Option<usize>, ParseError> {
        match text {
            "-X" => {
                self.x_options.x_help = true;
                self.vm_args.push(text.to_owned());
                return Ok(Some(index + 1));
            }
            "--help-extra" => {
                self.x_options.help_extra = true;
                self.vm_args.push(text.to_owned());
                return Ok(Some(index + 1));
            }
            "-Xbatch" | "--Xbatch" => {
                self.x_options.batch_compilation = false;
                self.vm_args.push(text.to_owned());
                return Ok(Some(index + 1));
            }
            "-Xcomp" | "--Xcomp" => {
                self.x_options.compilation = true;
                self.vm_args.push(text.to_owned());
                return Ok(Some(index + 1));
            }
            "-Xdebug" | "--Xdebug" => {
                self.x_options.debug = true;
                self.vm_args.push(text.to_owned());
                return Ok(Some(index + 1));
            }
            "-Xint" | "--Xint" => {
                self.x_options.interpreted = true;
                self.vm_args.push(text.to_owned());
                return Ok(Some(index + 1));
            }
            "-Xcheck:jni" | "--Xcheck-jni" => {
                self.x_options.check_jni = true;
                self.vm_args.push(text.to_owned());
                return Ok(Some(index + 1));
            }
            "-XstartOnFirstThread" | "--XstartOnFirstThread" => {
                self.x_options.start_on_first_thread = true;
                self.vm_args.push(text.to_owned());
                return Ok(Some(index + 1));
            }
            "-Xverify" => {
                self.x_options.verify = VerifyMode::Remote;
                self.vm_args.push(text.to_owned());
                return Ok(Some(index + 1));
            }
            "--Xverify" => {
                let value = next_utf8_value(raw, index, text)?;
                self.x_options.verify = VerifyMode::parse(value)?;
                self.vm_args.push(text.to_owned());
                self.vm_args.push(value.to_owned());
                return Ok(Some(index + 2));
            }
            "--Xshare" => {
                let value = next_utf8_value(raw, index, text)?;
                self.set_share_mode(value)?;
                self.vm_args.push(text.to_owned());
                self.vm_args.push(value.to_owned());
                return Ok(Some(index + 2));
            }
            _ => {}
        }

        if let Some(mode) = text
            .strip_prefix("-Xverify:")
            .or_else(|| text.strip_prefix("--Xverify="))
        {
            self.x_options.verify = VerifyMode::parse(mode)?;
            self.vm_args.push(text.to_owned());
            return Ok(Some(index + 1));
        }

        if let Some(mode) = text
            .strip_prefix("-Xshare:")
            .or_else(|| text.strip_prefix("--Xshare="))
        {
            self.set_share_mode(mode)?;
            self.vm_args.push(text.to_owned());
            return Ok(Some(index + 1));
        }

        if let Some(spec) = text.strip_prefix("-Xmx") {
            let bytes = parse_memory_size(spec).map_err(|error| {
                ParseError::new(format!("Invalid maximum heap size '{text}': {error}"))
            })?;
            self.max_heap_size = Some(bytes);
            self.vm_args.push(text.to_owned());
            return Ok(Some(index + 1));
        }

        if let Some(spec) = text.strip_prefix("-Xms") {
            let bytes = parse_memory_size(spec).map_err(|error| {
                ParseError::new(format!("Invalid initial heap size '{text}': {error}"))
            })?;
            self.initial_heap_size = Some(bytes);
            self.vm_args.push(text.to_owned());
            return Ok(Some(index + 1));
        }

        if let Some(spec) = text.strip_prefix("-Xss") {
            let bytes = parse_memory_size(spec).map_err(|error| {
                ParseError::new(format!("Invalid thread stack size '{text}': {error}"))
            })?;
            self.stack_size = Some(bytes);
            self.vm_args.push(text.to_owned());
            return Ok(Some(index + 1));
        }

        if let Some(spec) = text.strip_prefix("-XX:MaxMetaspaceSize=") {
            let bytes = parse_memory_size(spec).map_err(|error| {
                ParseError::new(format!("Invalid maximum metaspace size '{text}': {error}"))
            })?;
            self.max_metaspace_size = Some(bytes);
            self.vm_args.push(text.to_owned());
            return Ok(Some(index + 1));
        }

        if let Some(spec) = text.strip_prefix("-XX:SharedArchiveFile=") {
            if spec.is_empty() {
                return Err(ParseError::new("Empty path for -XX:SharedArchiveFile="));
            }
            self.shared_archive_file = Some(PathBuf::from(spec));
            self.vm_args.push(text.to_owned());
            return Ok(Some(index + 1));
        }

        Ok(None)
    }

    /// Parses inline `option=value`, `-D<prop>`, and `-p<path>` option forms.
    fn parse_inline_value_option(&mut self, text: &str, index: usize) -> Result<usize, ParseError> {
        if let Some(value) = text
            .strip_prefix("-cp=")
            .or_else(|| text.strip_prefix("--cp="))
            .or_else(|| text.strip_prefix("-classpath="))
            .or_else(|| text.strip_prefix("--classpath="))
            .or_else(|| text.strip_prefix("-class-path="))
            .or_else(|| text.strip_prefix("--class-path="))
        {
            self.classpath = Some(OsString::from(value));
            self.vm_args.push(text.to_owned());
            return Ok(index + 1);
        }

        if let Some(value) = text.strip_prefix("--source=") {
            self.source = Some(value.to_owned());
            self.vm_args.push(text.to_owned());
            return Ok(index + 1);
        }

        if let Some(value) = text
            .strip_prefix("--module-path=")
            .or_else(|| text.strip_prefix("-p="))
        {
            extend_os_paths(&mut self.module_path, OsStr::new(value));
            self.vm_args.push(text.to_owned());
            return Ok(index + 1);
        }

        if let Some(value) = text.strip_prefix("-p")
            && !value.is_empty()
        {
            extend_os_paths(&mut self.module_path, OsStr::new(value));
            self.vm_args.push(text.to_owned());
            return Ok(index + 1);
        }

        if let Some(value) = text.strip_prefix("--upgrade-module-path=") {
            extend_os_paths(&mut self.upgrade_module_path, OsStr::new(value));
            self.vm_args.push(text.to_owned());
            return Ok(index + 1);
        }

        if let Some(value) = text.strip_prefix("--add-modules=") {
            extend_csv(&mut self.add_modules, value);
            self.vm_args.push(text.to_owned());
            return Ok(index + 1);
        }

        if let Some(value) = text.strip_prefix("--limit-modules=") {
            extend_csv(&mut self.limit_modules, value);
            self.vm_args.push(text.to_owned());
            return Ok(index + 1);
        }

        if let Some(value) = text.strip_prefix("--add-reads=") {
            push_opt(&mut self.add_reads, value.to_owned());
            self.vm_args.push(text.to_owned());
            return Ok(index + 1);
        }

        if let Some(value) = text.strip_prefix("--add-exports=") {
            push_opt(&mut self.add_exports, value.to_owned());
            self.vm_args.push(text.to_owned());
            return Ok(index + 1);
        }

        if let Some(value) = text.strip_prefix("--add-opens=") {
            push_opt(&mut self.add_opens, value.to_owned());
            self.vm_args.push(text.to_owned());
            return Ok(index + 1);
        }

        if let Some(value) = text.strip_prefix("--patch-module=") {
            push_opt(&mut self.patch_module, value.to_owned());
            self.vm_args.push(text.to_owned());
            return Ok(index + 1);
        }

        if let Some(prop) = text.strip_prefix("-D") {
            validate_system_property(prop, text)?;
            push_opt(&mut self.properties, prop.to_owned());
            self.vm_args.push(text.to_owned());
            return Ok(index + 1);
        }

        if let Some(value) = text.strip_prefix("--finalization=") {
            self.finalization = FinalizationMode::parse(value)?;
            self.vm_args.push(text.to_owned());
            return Ok(index + 1);
        }

        if let Some(value) = text.strip_prefix("--enable-native-access=") {
            if value.is_empty() {
                return Err(ParseError::new("Empty value for '--enable-native-access'"));
            }
            push_opt(&mut self.enable_native_access, value.to_owned());
            self.vm_args.push(text.to_owned());
            return Ok(index + 1);
        }

        if let Some(value) = text.strip_prefix("--illegal-native-access=") {
            self.illegal_native_access
                .push(IllegalNativeAccessMode::parse(value)?);
            self.vm_args.push(text.to_owned());
            return Ok(index + 1);
        }

        Err(ParseError::new(format!("Unrecognized option: '{text}'")))
    }

    fn set_share_mode(&mut self, mode: &str) -> Result<(), ParseError> {
        match mode {
            "off" | "auto" | "on" | "dump" => {
                self.x_options.share = Some(mode.to_owned());
                Ok(())
            }
            other => Err(ParseError::new(format!(
                "Invalid -Xshare mode '{other}' (expected 'off', 'auto', 'on', or 'dump')"
            ))),
        }
    }

    fn validate(&self) -> Result<(), ParseError> {
        if let (Some(initial), Some(max)) = (self.initial_heap_size, self.max_heap_size)
            && max > 0
            && initial > max
        {
            return Err(ParseError::new(format!(
                "Initial heap size ({initial}) exceeds maximum heap size ({max})"
            )));
        }
        if self.source.is_some() {
            if self.jar.is_some() {
                return Err(ParseError::new("'--source' cannot be used with '-jar'"));
            }
            if self.module.is_some() {
                return Err(ParseError::new(
                    "'--source' cannot be used with '-m'/'--module'",
                ));
            }
            if self.mainclass.is_none() {
                return Err(ParseError::new("'--source' requires a Java source file"));
            }
        }
        Ok(())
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

fn require_utf8<'a>(value: &'a OsStr, context: &str) -> Result<&'a str, ParseError> {
    value.to_str().ok_or_else(|| {
        ParseError::new(format!(
            "Invalid UTF-8 in {context}: '{}'",
            value.to_string_lossy()
        ))
    })
}

fn next_os_value<'a>(
    raw: &'a [OsString],
    index: usize,
    option: &str,
) -> Result<&'a OsString, ParseError> {
    raw.get(index + 1)
        .ok_or_else(|| ParseError::new(format!("Option '{option}' requires a value")))
}

fn next_utf8_value<'a>(
    raw: &'a [OsString],
    index: usize,
    option: &str,
) -> Result<&'a str, ParseError> {
    let value = next_os_value(raw, index, option)?;
    require_utf8(value, option)
}

fn collect_trailing(
    arguments: &[OsString],
    start: usize,
) -> Result<Option<Vec<String>>, ParseError> {
    let Some(slice) = arguments.get(start..) else {
        return Ok(None);
    };
    if slice.is_empty() {
        return Ok(None);
    }
    let mut values = Vec::with_capacity(slice.len());
    for arg in slice {
        values.push(require_utf8(arg, "program argument")?.to_owned());
    }
    Ok(Some(values))
}

fn validate_system_property(prop: &str, flag: &str) -> Result<(), ParseError> {
    if prop.is_empty() || prop.starts_with('=') {
        return Err(ParseError::new(format!(
            "Invalid system property '{flag}': empty property key"
        )));
    }
    Ok(())
}

fn push_opt<T>(slot: &mut Option<Vec<T>>, value: T) {
    slot.get_or_insert_with(Vec::new).push(value);
}

fn extend_csv(slot: &mut Option<Vec<String>>, value: &str) {
    let target = slot.get_or_insert_with(Vec::new);
    target.extend(value.split(',').map(str::to_owned));
}

fn extend_os_paths(slot: &mut Option<Vec<OsString>>, value: &OsStr) {
    let target = slot.get_or_insert_with(Vec::new);
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        for part in value.as_bytes().split(|&byte| byte == b':') {
            target.push(OsStr::from_bytes(part).to_os_string());
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        let wide: Vec<u16> = value.encode_wide().collect();
        for part in wide.split(|&unit| unit == u16::from(b';')) {
            target.push(OsString::from_wide(part));
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        for part in value.to_string_lossy().split(':') {
            target.push(OsString::from(part));
        }
    }
}

/// Prints standard launcher usage and option help.
///
/// # Errors
///
/// Returns an [`io::Error`] if writing to `output` fails.
pub fn print_help(output: impl Write + IsTerminal) -> io::Result<()> {
    let is_terminal = output.is_terminal();
    write_help(output, is_terminal)
}

const HELP_OPTIONS: &[(&str, &str)] = &[
    (
        "-cp, -classpath, --class-path <path>",
        "class search path of directories and zip/jar files",
    ),
    ("-p, --module-path <path>", "module path for modular JARs"),
    ("--upgrade-module-path <path>", "upgrade module path"),
    (
        "--add-modules <module>[,...]",
        "additional root modules (e.g., ALL-DEFAULT, ALL-SYSTEM, or module names)",
    ),
    ("--limit-modules <module>[,...]", "limit observable modules"),
    (
        "--add-reads <source>=<target>[,...]",
        "add read edges between modules",
    ),
    (
        "--add-exports <module>/<package>=<target>[,...]",
        "add package exports",
    ),
    (
        "--add-opens <module>/<package>=<target>[,...]",
        "add package opens for deep reflection",
    ),
    (
        "--patch-module <module>=<path>",
        "override or augment a module with classes and resources",
    ),
    ("-D<name>=<value>", "define a system property"),
    ("-jar <jarfile>", "execute a jar file"),
    ("-m, --module <module>[/<mainclass>]", "execute a module"),
    (
        "--source <version>",
        "launch a source file using the specified Java release",
    ),
    (
        "--enable-preview",
        "allow classes to depend on preview features of this release",
    ),
    (
        "--finalization <enabled|disabled>",
        "enable or disable object finalization (JEP 421)",
    ),
    (
        "--enable-native-access <module>",
        "allow code in modules (or ALL-UNNAMED) to perform restricted native operations",
    ),
    (
        "--illegal-native-access <allow|warn|deny>",
        "configure handling of restricted native access (JEP 472)",
    ),
    ("-version, --version", "display the version of this tool"),
    ("-h, -help, --help, -?", "print help information"),
    ("-X", "print help on extra options to the error stream"),
    (
        "--help-extra",
        "print help on extra options to the output stream",
    ),
];

fn write_help(mut output: impl Write, is_terminal: bool) -> io::Result<()> {
    let header = if is_terminal {
        GREEN_BOLD
    } else {
        Style::new()
    };
    let literal = if is_terminal { CYAN } else { Style::new() };
    let h = header.render();
    let hr = header.render_reset();
    let l = literal.render();
    let lr = literal.render_reset();

    writeln!(output, "Ristretto JVM\n")?;
    writeln!(
        output,
        "{h}Usage:{hr} {l}java{lr} [options] <mainclass> [args...]"
    )?;
    writeln!(
        output,
        "   or  {l}java{lr} [options] {l}-jar{lr} <jarfile> [args...]"
    )?;
    writeln!(
        output,
        "   or  {l}java{lr} [options] {l}-m{lr} <module>[/<mainclass>] [args...]"
    )?;
    writeln!(
        output,
        "   or  {l}java{lr} [options] <sourcefile> [args...]\n"
    )?;
    writeln!(output, "{h}Options:{hr}")?;
    for (option, description) in HELP_OPTIONS {
        writeln!(output, "  {l}{option}{lr}")?;
        writeln!(output, "      {description}")?;
    }
    writeln!(output, "\n{h}Assertion Options:{hr}")?;
    writeln!(output, "  {l}-ea[:<packagename>...|:<classname>]{lr}")?;
    writeln!(
        output,
        "  {l}-enableassertions[:<packagename>...|:<classname>]{lr}"
    )?;
    writeln!(output, "      enable assertions with specified granularity")?;
    writeln!(output, "  {l}-da[:<packagename>...|:<classname>]{lr}")?;
    writeln!(
        output,
        "  {l}-disableassertions[:<packagename>...|:<classname>]{lr}"
    )?;
    writeln!(
        output,
        "      disable assertions with specified granularity"
    )?;
    writeln!(output, "  {l}-esa | -enablesystemassertions{lr}")?;
    writeln!(output, "      enable system assertions")?;
    writeln!(output, "  {l}-dsa | -disablesystemassertions{lr}")?;
    writeln!(output, "      disable system assertions")
}

/// Prints help for the extra (`-X`) JVM options.
///
/// # Errors
///
/// Returns an [`io::Error`] if writing to `output` fails.
pub fn print_x_help(output: impl Write + IsTerminal) -> io::Result<()> {
    let is_terminal = output.is_terminal();
    write_x_help(output, is_terminal)
}

fn write_x_help(mut output: impl Write, is_terminal: bool) -> io::Result<()> {
    let literal_style = if is_terminal { CYAN } else { Style::new() };
    let l = literal_style.render();
    let lr = literal_style.render_reset();

    for (option, description) in [
        ("-Xbatch          ", "disable background compilation"),
        (
            "-Xcheck:jni      ",
            "perform additional checks for JNI functions",
        ),
        (
            "-Xcomp           ",
            "forces compilation of methods on first invocation",
        ),
        (
            "-Xdebug          ",
            "does nothing. provided for backward compatibility.",
        ),
        ("-Xint            ", "interpreted mode execution only"),
        ("-Xms<size>       ", "set initial Java heap size"),
        (
            "-Xmx<size>       ",
            "set maximum Java heap size (0 = unlimited)",
        ),
        ("-Xss<size>       ", "set Java thread stack size"),
        (
            "-XstartOnFirstThread",
            "run the main() method on the first (AppKit) thread",
        ),
        (
            "-Xverify         ",
            "sets the mode of the bytecode verifier",
        ),
    ] {
        writeln!(output, "    {l}{option}{lr} {description}")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classfile::JAVA_25;

    #[test]
    fn preserve_source_program_arguments() -> Result<(), ParseError> {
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
    fn parse_short_jar_and_preserve_program_arguments() -> Result<(), ParseError> {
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
    fn single_dash_jar_and_classpath_with_shielded_app_flags() -> Result<(), ParseError> {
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
    fn parse_module_and_preserve_program_arguments() -> Result<(), ParseError> {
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
    fn parse_equals_jar_and_preserve_program_arguments() -> Result<(), ParseError> {
        let cli = Arguments::try_parse_args(["java", "--jar=app.jar", "--flag", "value"])?;
        assert_eq!(Some(OsStr::new("app.jar")), cli.jar.as_deref());
        assert_eq!(
            Some(vec!["--flag".to_owned(), "value".to_owned()]),
            cli.parameters
        );
        Ok(())
    }

    #[test]
    fn module_target_shields_trailing_program_flags() -> Result<(), ParseError> {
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
            vec!["java", "-m=my.mod/com.Main", "--version", "-h", "arg1"],
            vec!["java", "-mmy.mod/com.Main", "--version", "-h", "arg1"],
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
    fn launcher_rejects_research_heap_options() -> Result<(), ParseError> {
        for option in [
            "--canonical-native=Caller.enter=Target.run",
            "--canonical-class=Node",
        ] {
            assert!(Arguments::try_parse_args(["java", option, "Caller"]).is_err());
            let cli = Arguments::try_parse_args(["java", "Caller", option])?;
            assert_eq!(
                cli.parameters.as_deref(),
                Some([option.to_owned()].as_slice())
            );
        }
        Ok(())
    }

    #[test]
    fn parse_assertion_flags_in_order_and_capture_runtime_arguments() -> Result<(), ParseError> {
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
    fn capture_runtime_arguments_before_jar_and_module_targets() -> Result<(), ParseError> {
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
    fn parse_jdwp_and_native_agent_flags() -> Result<(), ParseError> {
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
    fn parse_xdebug_and_xrunjdwp() -> Result<(), ParseError> {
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
    fn parse_memory_and_stack_flags() -> Result<(), ParseError> {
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
    fn parse_check_jni_and_native_access_flags() -> Result<(), ParseError> {
        let cli = Arguments::try_parse_args([
            "java",
            "-Xcheck:jni",
            "--enable-native-access=ALL-UNNAMED",
            "--enable-native-access",
            "my.mod",
            "--illegal-native-access=allow",
            "--illegal-native-access=warn",
            "--illegal-native-access",
            "deny",
            "Main",
        ])?;
        assert!(cli.x_options.check_jni);
        assert_eq!(
            cli.enable_native_access,
            Some(vec!["ALL-UNNAMED".to_owned(), "my.mod".to_owned()])
        );
        assert_eq!(
            cli.illegal_native_access,
            vec![
                IllegalNativeAccessMode::Allow,
                IllegalNativeAccessMode::Warn,
                IllegalNativeAccessMode::Deny,
            ]
        );
        Ok(())
    }

    #[test]
    fn reject_invalid_native_access_and_finalization_modes() {
        for argv in [
            vec!["java", "--illegal-native-access=bogus", "Main"],
            vec!["java", "--illegal-native-access", "invalid", "Main"],
            vec!["java", "--enable-native-access=", "Main"],
            vec!["java", "--enable-native-access", "", "Main"],
            vec!["java", "--finalization=invalid", "Main"],
            vec!["java", "--finalization", "nope", "Main"],
            vec!["java", "-Xverify:bogus", "Main"],
            vec!["java", "--Xverify", "bogus", "Main"],
            vec!["java", "-Xshare:bogus", "Main"],
            vec!["java", "--Xshare", "bogus", "Main"],
        ] {
            let err = Arguments::try_parse_args(argv.clone())
                .expect_err(&format!("expected failure for {argv:?}"));
            assert_ne!(err.to_string(), "");
        }
    }

    #[test]
    fn parse_finalization_and_source_validation() -> Result<(), ParseError> {
        let enabled = Arguments::try_parse_args(["java", "--finalization", "enabled", "Main"])?;
        assert_eq!(enabled.finalization, FinalizationMode::Enabled);
        let disabled = Arguments::try_parse_args(["java", "--finalization=disabled", "Main"])?;
        assert_eq!(disabled.finalization, FinalizationMode::Disabled);

        let src_eq = Arguments::try_parse_args(["java", "--source=25", "Hello.java"])?;
        assert_eq!(src_eq.source.as_deref(), Some("25"));
        assert_eq!(src_eq.mainclass.as_deref(), Some("Hello.java"));

        assert!(Arguments::try_parse_args(["java", "--source", "25"]).is_err());
        assert!(Arguments::try_parse_args(["java", "--source", "25", "-jar", "a.jar"]).is_err());
        assert!(Arguments::try_parse_args(["java", "--source", "25", "-m", "m/Main"]).is_err());
        Ok(())
    }

    #[test]
    fn parse_cds_share_and_archive_flags() -> Result<(), ParseError> {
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

        let off = Arguments::try_parse_args(["java", "--Xshare=off", "Main"])?;
        assert_eq!(off.share_mode(), Some(ShareMode::Off));
        let auto = Arguments::try_parse_args(["java", "--Xshare", "auto", "Main"])?;
        assert_eq!(auto.share_mode(), Some(ShareMode::Auto));
        let default = Arguments::try_parse_args(["java", "Main"])?;
        assert_eq!(default.share_mode(), None);

        assert!(Arguments::try_parse_args(["java", "-XX:SharedArchiveFile=", "Main"]).is_err());
        Ok(())
    }

    #[test]
    fn parse_start_on_first_thread_flag() -> Result<(), ParseError> {
        let cli = Arguments::try_parse_args([
            "java",
            "-XstartOnFirstThread",
            "--XstartOnFirstThread",
            "Main",
            "--demo",
        ])?;
        assert!(cli.x_options.start_on_first_thread);
        assert_eq!(
            cli.vm_args,
            vec!["-XstartOnFirstThread", "--XstartOnFirstThread"]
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
    fn parse_all_x_classpath_module_and_inline_variants() -> Result<(), ParseError> {
        let cli = Arguments::try_parse_args([
            "java",
            "-Xbatch",
            "-Xcomp",
            "-Xdebug",
            "-Xint",
            "-Xcheck:jni",
            "--Xcheck-jni",
            "-Xverify",
            "-Xverify:remote",
            "--Xverify=all",
            "--Xverify",
            "none",
            "-cp=a",
            "--cp=b",
            "-classpath=c",
            "--classpath=d",
            "-class-path=e",
            "--class-path=f",
            "-p",
            "m1",
            "-p=m2",
            "-pm3",
            "--module-path=m4",
            "--upgrade-module-path=u1",
            "--add-modules=mod1,mod2",
            "--limit-modules=java.base,java.sql",
            "--add-reads=a=b",
            "--add-exports=a/p=b",
            "--add-opens=a/p=b",
            "--patch-module=a=dir",
            "-D",
            "k1=v1",
            "-Dk2=v2",
            "--enable-preview",
            "-version",
            "-help",
            "-?",
            "-X",
            "--help-extra",
            "Main",
        ])?;
        assert!(!cli.x_options.batch_compilation);
        assert!(cli.x_options.compilation);
        assert!(cli.x_options.debug);
        assert!(cli.x_options.interpreted);
        assert!(cli.x_options.check_jni);
        assert_eq!(cli.x_options.verify, VerifyMode::None);
        assert_eq!(cli.classpath.as_deref(), Some(OsStr::new("f")));
        assert_eq!(
            cli.module_path,
            Some(vec![
                OsString::from("m1"),
                OsString::from("m2"),
                OsString::from("m3"),
                OsString::from("m4"),
            ])
        );
        assert_eq!(cli.upgrade_module_path, Some(vec![OsString::from("u1")]));
        assert_eq!(cli.add_modules, Some(vec!["mod1".into(), "mod2".into()]));
        assert_eq!(
            cli.limit_modules,
            Some(vec!["java.base".into(), "java.sql".into()])
        );
        assert_eq!(cli.add_reads, Some(vec!["a=b".into()]));
        assert_eq!(cli.add_exports, Some(vec!["a/p=b".into()]));
        assert_eq!(cli.add_opens, Some(vec!["a/p=b".into()]));
        assert_eq!(cli.patch_module, Some(vec!["a=dir".into()]));
        assert_eq!(cli.properties, Some(vec!["k1=v1".into(), "k2=v2".into()]));
        assert!(cli.enable_preview);
        assert!(cli.version);
        assert!(cli.help);
        assert!(cli.x_options.x_help);
        assert!(cli.x_options.help_extra);
        assert_eq!(cli.mainclass.as_deref(), Some("Main"));
        Ok(())
    }

    #[test]
    fn edge_cases_agents_double_dash_missing_values_and_utf8() -> Result<(), ParseError> {
        // Empty arguments vec
        let empty = Arguments::try_parse_args(Vec::<OsString>::new())?;
        assert!(empty.mainclass.is_none());

        // Double dash `--` stops option parsing (with and without target)
        let dd = Arguments::try_parse_args(["java", "--", "Main", "-version"])?;
        assert_eq!(dd.mainclass.as_deref(), Some("Main"));
        assert_eq!(dd.parameters, Some(vec!["-version".to_owned()]));
        let dd_empty = Arguments::try_parse_args(["java", "--"])?;
        assert!(dd_empty.mainclass.is_none());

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

        // Invalid `-agentlib:`, `-agentpath:`, `-D`, missing values, unknown flags
        for argv in [
            vec!["java", "-agentlib:", "Main"],
            vec!["java", "-agentpath:", "Main"],
            vec!["java", "-jar"],
            vec!["java", "-m"],
            vec!["java", "-cp"],
            vec!["java", "-D"],
            vec!["java", "-D=value", "Main"],
            vec!["java", "-D", "=value", "Main"],
            vec!["java", "-ea", "-unknown=1", "Main"],
        ] {
            assert!(
                Arguments::try_parse_args(argv.clone()).is_err(),
                "expected error for {argv:?}"
            );
        }

        // Non-UTF-8 option and trailing program argument
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            let raw_opt = vec![
                OsString::from("java"),
                OsString::from_vec(vec![b'-', 0xFF]),
                OsString::from("Main"),
            ];
            assert!(Arguments::try_parse_args(raw_opt).is_err());

            let raw_param = vec![
                OsString::from("java"),
                OsString::from("Main"),
                OsString::from_vec(vec![0xFF, 0xFE]),
            ];
            assert!(Arguments::try_parse_args(raw_param).is_err());
        }

        Ok(())
    }

    #[test]
    fn print_help_and_x_help_terminal_styling_and_write_errors() {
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

        #[cfg(target_family = "wasm")]
        let dir = tempfile::tempdir_in(env::var("TMPDIR").unwrap_or_else(|_| "/tmp".to_string()))
            .expect("tempdir");
        #[cfg(not(target_family = "wasm"))]
        let dir = tempfile::tempdir().expect("tempdir");

        let help_path = dir.path().join("help.txt");
        print_help(std::fs::File::create(&help_path).expect("create help")).expect("print_help");
        let help_text = std::fs::read_to_string(&help_path).expect("read help");
        assert!(help_text.contains("Usage:"));
        assert!(help_text.contains("-jar <jarfile>"));

        let xhelp_path = dir.path().join("xhelp.txt");
        print_x_help(std::fs::File::create(&xhelp_path).expect("create xhelp"))
            .expect("print_x_help");
        assert!(
            std::fs::read_to_string(&xhelp_path)
                .expect("read xhelp")
                .contains("-Xbatch")
        );

        for is_tty in [false, true] {
            let mut help_buf = FakeWriter {
                fail_on_write: None,
                writes: 0,
                buf: Vec::new(),
            };
            write_help(&mut help_buf, is_tty).expect("write_help");
            let rendered = String::from_utf8(help_buf.buf).expect("utf8");
            assert!(rendered.contains("Usage:"));
            assert!(rendered.contains("-enableassertions"));

            let mut x_buf = FakeWriter {
                fail_on_write: None,
                writes: 0,
                buf: Vec::new(),
            };
            write_x_help(&mut x_buf, is_tty).expect("write_x_help");
            let x_rendered = String::from_utf8(x_buf.buf).expect("utf8");
            assert!(x_rendered.contains("-Xbatch"));
            assert!(x_rendered.contains("-Xverify"));
            if is_tty {
                for fail_idx in 0..x_buf.writes {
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
    }
}
