//! Typed configuration options for running `jshell`.

use std::ffi::{OsStr, OsString};
use std::fmt::{Display, Formatter};
use std::path::PathBuf;

/// Default execution engine specification passed to `jshell` when none is provided.
///
/// Using `"local"` runs snippets in-process inside the hosting Ristretto VM without spawning a
/// remote JDWP agent subprocess.
pub const DEFAULT_EXECUTION_SPEC: &str = "local";

/// Initial feedback mode for `jshell` (`--feedback <mode>`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FeedbackMode {
    /// Standard interactive feedback (`normal`).
    Normal,
    /// Concise feedback (`concise`, equivalent to `-q`).
    Concise,
    /// Detailed verbose feedback (`verbose`, equivalent to `-v`).
    Verbose,
    /// Minimal silent feedback (`silent`, equivalent to `-s`).
    Silent,
    /// A user-defined custom feedback mode name.
    Custom(String),
}

impl FeedbackMode {
    /// Return the `OpenJDK` `jshell --feedback` mode name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Normal => "normal",
            Self::Concise => "concise",
            Self::Verbose => "verbose",
            Self::Silent => "silent",
            Self::Custom(name) => name.as_str(),
        }
    }
}

impl Display for FeedbackMode {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Typed options for configuring a `jshell` invocation.
#[expect(clippy::struct_excessive_bools)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JShellOptions {
    /// Entries for `--class-path`.
    pub class_path: Vec<PathBuf>,
    /// Entries for `--module-path`.
    pub module_path: Vec<PathBuf>,
    /// Modules for `--add-modules`.
    pub add_modules: Vec<String>,
    /// `<module>/<package>` directives for `--add-exports`.
    pub add_exports: Vec<String>,
    /// Whether to pass `--enable-native-access`.
    pub enable_native_access: bool,
    /// Whether to pass `--enable-preview`.
    pub enable_preview: bool,
    /// Initial feedback mode (`--feedback <mode>`).
    pub feedback: Option<FeedbackMode>,
    /// Startup scripts or predefined names (`DEFAULT`, `PRINTING`, `TOOLING`, `JAVASE`).
    pub startup: Vec<String>,
    /// Whether to pass `--no-startup`.
    pub no_startup: bool,
    /// Execution engine spec (`--execution <spec>`). Defaults to `Some("local")`.
    pub execution: Option<String>,
    /// Compiler flags forwarded as `-C<flag>`.
    pub compiler_options: Vec<String>,
    /// Remote execution flags forwarded as `-R<flag>`.
    pub remote_options: Vec<String>,
    /// Optional interactive terminal override applied via `JavaShellToolBuilder.interactiveTerminal`.
    pub interactive_terminal: Option<bool>,
    /// Optional `(columns, rows)` window size applied via `JavaShellToolBuilder.windowSize`.
    pub window_size: Option<(u16, u16)>,
    /// Whether to pass `--show-version`.
    pub show_version: bool,
    /// Load files, predefined names, or `"-"` for non-interactive standard input.
    pub scripts: Vec<String>,
    /// Additional raw command-line arguments appended before `scripts`.
    pub extra_args: Vec<String>,
}

impl Default for JShellOptions {
    fn default() -> Self {
        Self {
            class_path: Vec::new(),
            module_path: Vec::new(),
            add_modules: Vec::new(),
            add_exports: Vec::new(),
            enable_native_access: false,
            enable_preview: false,
            feedback: None,
            startup: Vec::new(),
            no_startup: false,
            execution: Some(DEFAULT_EXECUTION_SPEC.to_string()),
            compiler_options: Vec::new(),
            remote_options: Vec::new(),
            interactive_terminal: None,
            window_size: None,
            show_version: false,
            scripts: Vec::new(),
            extra_args: Vec::new(),
        }
    }
}

impl JShellOptions {
    /// Create default `JShellOptions` configured with `--execution local`.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Replace the `--class-path` entries.
    #[must_use]
    pub fn with_class_path<I, P>(mut self, paths: I) -> Self
    where
        I: IntoIterator<Item = P>,
        P: Into<PathBuf>,
    {
        self.class_path = paths.into_iter().map(Into::into).collect();
        self
    }

    /// Append a single entry to `--class-path`.
    #[must_use]
    pub fn add_class_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.class_path.push(path.into());
        self
    }

    /// Replace the `--module-path` entries.
    #[must_use]
    pub fn with_module_path<I, P>(mut self, paths: I) -> Self
    where
        I: IntoIterator<Item = P>,
        P: Into<PathBuf>,
    {
        self.module_path = paths.into_iter().map(Into::into).collect();
        self
    }

    /// Append a single entry to `--module-path`.
    #[must_use]
    pub fn add_module_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.module_path.push(path.into());
        self
    }

    /// Add a module name to `--add-modules`.
    #[must_use]
    pub fn with_add_module(mut self, module: impl Into<String>) -> Self {
        self.add_modules.push(module.into());
        self
    }

    /// Add a `<module>/<package>` directive to `--add-exports`.
    #[must_use]
    pub fn with_add_export(mut self, export: impl Into<String>) -> Self {
        self.add_exports.push(export.into());
        self
    }

    /// Enable or disable `--enable-native-access`.
    #[must_use]
    pub fn with_enable_native_access(mut self, enabled: bool) -> Self {
        self.enable_native_access = enabled;
        self
    }

    /// Enable or disable `--enable-preview`.
    #[must_use]
    pub fn with_enable_preview(mut self, enabled: bool) -> Self {
        self.enable_preview = enabled;
        self
    }

    /// Set the initial feedback mode (`--feedback <mode>`).
    #[must_use]
    pub fn with_feedback(mut self, feedback: FeedbackMode) -> Self {
        self.feedback = Some(feedback);
        self
    }

    /// Add a `--startup` file or predefined startup name (`DEFAULT`, `PRINTING`, `TOOLING`, `JAVASE`).
    #[must_use]
    pub fn with_startup(mut self, startup: impl Into<String>) -> Self {
        self.startup.push(startup.into());
        self
    }

    /// Enable or disable `--no-startup`.
    #[must_use]
    pub fn with_no_startup(mut self, no_startup: bool) -> Self {
        self.no_startup = no_startup;
        self
    }

    /// Set the `--execution <spec>` engine specification.
    #[must_use]
    pub fn with_execution(mut self, execution: impl Into<String>) -> Self {
        self.execution = Some(execution.into());
        self
    }

    /// Append a compiler flag forwarded as `-C<flag>`.
    #[must_use]
    pub fn with_compiler_option(mut self, option: impl Into<String>) -> Self {
        self.compiler_options.push(option.into());
        self
    }

    /// Append a remote runtime flag forwarded as `-R<flag>`.
    #[must_use]
    pub fn with_remote_option(mut self, option: impl Into<String>) -> Self {
        self.remote_options.push(option.into());
        self
    }

    /// Configure `JavaShellToolBuilder.interactiveTerminal(boolean)`.
    #[must_use]
    pub fn with_interactive_terminal(mut self, interactive: bool) -> Self {
        self.interactive_terminal = Some(interactive);
        self
    }

    /// Configure `JavaShellToolBuilder.windowSize(columns, rows)`.
    #[must_use]
    pub fn with_window_size(mut self, columns: u16, rows: u16) -> Self {
        self.window_size = Some((columns, rows));
        self
    }

    /// Enable or disable `--show-version`.
    #[must_use]
    pub fn with_show_version(mut self, show_version: bool) -> Self {
        self.show_version = show_version;
        self
    }

    /// Add a load file, predefined script name, or `"-"`.
    #[must_use]
    pub fn with_script(mut self, script: impl Into<String>) -> Self {
        self.scripts.push(script.into());
        self
    }

    /// Append an extra raw CLI argument.
    #[must_use]
    pub fn with_extra_arg(mut self, arg: impl Into<String>) -> Self {
        self.extra_args.push(arg.into());
        self
    }

    /// Render these options into `OpenJDK` `jshell` CLI arguments.
    #[must_use]
    pub fn to_arguments(&self) -> Vec<String> {
        let mut args = Vec::new();
        let path_separator = if cfg!(windows) { ";" } else { ":" };

        if let Some(execution) = &self.execution {
            args.push("--execution".to_string());
            args.push(execution.clone());
        }
        if !self.class_path.is_empty() {
            let joined = self
                .class_path
                .iter()
                .map(|path| path.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join(path_separator);
            args.push("--class-path".to_string());
            args.push(joined);
        }
        if !self.module_path.is_empty() {
            let joined = self
                .module_path
                .iter()
                .map(|path| path.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join(path_separator);
            args.push("--module-path".to_string());
            args.push(joined);
        }
        if !self.add_modules.is_empty() {
            args.push("--add-modules".to_string());
            args.push(self.add_modules.join(","));
        }
        for export in &self.add_exports {
            args.push("--add-exports".to_string());
            args.push(export.clone());
        }
        if self.enable_native_access {
            args.push("--enable-native-access".to_string());
        }
        if self.enable_preview {
            args.push("--enable-preview".to_string());
        }
        if let Some(feedback) = &self.feedback {
            args.push("--feedback".to_string());
            args.push(feedback.as_str().to_string());
        }
        if self.no_startup {
            args.push("--no-startup".to_string());
        } else {
            for startup in &self.startup {
                args.push("--startup".to_string());
                args.push(startup.clone());
            }
        }
        for compiler_option in &self.compiler_options {
            args.push(format!("-C{compiler_option}"));
        }
        for remote_option in &self.remote_options {
            args.push(format!("-R{remote_option}"));
        }
        if self.show_version {
            args.push("--show-version".to_string());
        }
        args.extend(self.extra_args.iter().cloned());
        args.extend(self.scripts.iter().cloned());
        args
    }
}

/// Returns `true` if `arguments` already includes an explicit `--execution` option before `--`.
#[must_use]
pub fn has_execution_option<S: AsRef<OsStr>>(arguments: &[S]) -> bool {
    for arg in arguments {
        let text = arg.as_ref().to_string_lossy();
        if text == "--" {
            break;
        }
        if text == "--execution" || text.starts_with("--execution=") {
            return true;
        }
    }
    false
}

/// Prepends `["--execution", "local"]` unless an explicit `--execution` option is already present.
#[must_use]
pub fn ensure_default_execution<S: AsRef<OsStr>>(arguments: &[S]) -> Vec<OsString> {
    if has_execution_option(arguments) {
        return arguments
            .iter()
            .map(|arg| arg.as_ref().to_os_string())
            .collect();
    }
    let mut result = Vec::with_capacity(arguments.len().saturating_add(2));
    result.push(OsString::from("--execution"));
    result.push(OsString::from(DEFAULT_EXECUTION_SPEC));
    result.extend(arguments.iter().map(|arg| arg.as_ref().to_os_string()));
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_options_inject_local_execution() {
        let options = JShellOptions::default();
        assert_eq!(vec!["--execution", "local"], options.to_arguments());
    }

    #[test]
    fn builder_methods_render_all_flags() {
        let options = JShellOptions::new()
            .add_class_path("a.jar")
            .add_class_path("b.jar")
            .add_module_path("mods")
            .with_add_module("java.sql")
            .with_add_module("java.logging")
            .with_add_export("java.base/sun.misc")
            .with_enable_native_access(true)
            .with_enable_preview(true)
            .with_feedback(FeedbackMode::Concise)
            .with_startup("PRINTING")
            .with_compiler_option("-Xlint")
            .with_remote_option("-Dfoo=bar")
            .with_interactive_terminal(true)
            .with_window_size(120, 40)
            .with_show_version(true)
            .with_extra_arg("--help-extra")
            .with_script("init.jsh");

        let sep = if cfg!(windows) { ";" } else { ":" };
        let expected_cp = format!("a.jar{sep}b.jar");
        assert_eq!(
            vec![
                "--execution",
                "local",
                "--class-path",
                expected_cp.as_str(),
                "--module-path",
                "mods",
                "--add-modules",
                "java.sql,java.logging",
                "--add-exports",
                "java.base/sun.misc",
                "--enable-native-access",
                "--enable-preview",
                "--feedback",
                "concise",
                "--startup",
                "PRINTING",
                "-C-Xlint",
                "-R-Dfoo=bar",
                "--show-version",
                "--help-extra",
                "init.jsh",
            ],
            options.to_arguments()
        );
        assert_eq!(Some(true), options.interactive_terminal);
        assert_eq!(Some((120, 40)), options.window_size);
    }

    #[test]
    fn no_startup_overrides_startup_entries() {
        let options = JShellOptions::new()
            .with_startup("PRINTING")
            .with_no_startup(true);
        let args = options.to_arguments();
        assert!(args.contains(&"--no-startup".to_string()));
        assert!(!args.contains(&"--startup".to_string()));
    }

    #[test]
    fn ensure_default_execution_injects_when_missing() {
        let args = ensure_default_execution(&["-q", "--no-startup"]);
        assert_eq!(
            vec![
                OsString::from("--execution"),
                OsString::from("local"),
                OsString::from("-q"),
                OsString::from("--no-startup"),
            ],
            args
        );
    }

    #[test]
    fn ensure_default_execution_respects_explicit_flag() {
        let separate = ensure_default_execution(&["--execution", "failover:0(local)"]);
        assert_eq!(
            vec![
                OsString::from("--execution"),
                OsString::from("failover:0(local)"),
            ],
            separate
        );

        let equals = ensure_default_execution(&["--execution=direct", "-s"]);
        assert_eq!(
            vec![OsString::from("--execution=direct"), OsString::from("-s")],
            equals
        );
    }

    #[test]
    fn execution_after_double_dash_is_not_treated_as_option() {
        assert!(!has_execution_option(&["--", "--execution", "local"]));
        let args = ensure_default_execution(&["--", "--execution"]);
        assert_eq!(OsString::from("--execution"), args[0]);
        assert_eq!(OsString::from("local"), args[1]);
    }

    #[test]
    fn feedback_mode_display_and_custom() {
        assert_eq!("normal", FeedbackMode::Normal.to_string());
        assert_eq!("concise", FeedbackMode::Concise.to_string());
        assert_eq!("verbose", FeedbackMode::Verbose.to_string());
        assert_eq!("silent", FeedbackMode::Silent.to_string());
        assert_eq!(
            "custom_mode",
            FeedbackMode::Custom("custom_mode".into()).to_string()
        );
    }

    #[test]
    fn with_class_path_module_path_execution_and_none_execution() {
        let sep = if cfg!(windows) { ";" } else { ":" };
        let options = JShellOptions::new()
            .add_class_path("old.jar")
            .with_class_path(["first.jar", "second.jar"])
            .add_module_path("old_mod")
            .with_module_path(["mod_a", "mod_b"])
            .with_execution("direct");
        let expected_class_path = format!("first.jar{sep}second.jar");
        let expected_module_path = format!("mod_a{sep}mod_b");
        assert_eq!(
            vec![
                "--execution",
                "direct",
                "--class-path",
                expected_class_path.as_str(),
                "--module-path",
                expected_module_path.as_str(),
            ],
            options.to_arguments()
        );

        let mut no_execution = JShellOptions::new();
        no_execution.execution = None;
        assert_eq!(Vec::<String>::new(), no_execution.to_arguments());
    }
}
